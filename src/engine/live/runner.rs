//! The poll loop: bootstrap replay, bar fetching, closed-bar detection,
//! and the per-bar strategy evaluation cadence. A strategy is handed each
//! closed bar once, in order: the warm-up replays bars the run decided on
//! before, or would have, and the loop every bar after them. An
//! interrupted run stops at its next check, before the next bar it would
//! hand over or a poll's next request: the bar in hand is finished first.
//! A live run that may have missed something of its account is compared
//! with its exchange again before its strategy starts, before the next bar
//! or order, and at each poll ([`super::reconcile`]). Where it is asked to
//! stop while its order waits for that, the bar in hand is left as one it
//! was never handed, for the run to decide on as it starts again.
//!
//! A poll whose bars cannot be read fails the run, unless the run waits its
//! bars out ([`LiveTradeEngine::waiting_out_bars`]): it then decides on no
//! bar at that poll, and goes on to its next, which asks for the same bars
//! again, from the one after the last it decided on, or, where it has
//! decided on none yet, from where the poll that failed began.

use std::time::Duration;

use super::account::RunAccount;
use super::state::current_target;
use super::{LiveTradeConfig, LiveTradeEngine, LiveTradeSummary};
use crate::EngineError;
use crate::engine::backoff::{Backoff, chain, passes, random};
use crate::engine::data_sync::sync_market_range;
use crate::{
    BotRunState, Candle, CandleQuery, ExchangeError, RunStatus, Strategy, StrategyContext,
    TimestampMs, now_utc_ms,
};
use rust_decimal::Decimal;
use tracing::{info, warn};

impl<'a> LiveTradeEngine<'a> {
    pub(super) async fn run_inner(
        &self,
        cfg: &LiveTradeConfig,
        run_state: &mut BotRunState,
        strategy: &mut dyn Strategy,
        summary: &mut LiveTradeSummary,
        account: &RunAccount,
    ) -> Result<(), EngineError> {
        self.journal_store.save_run_state(run_state)?;

        let now = now_utc_ms();
        let bootstrap_start = match run_state.last_processed_open_time_ms {
            Some(value) => Some(value + cfg.market.interval.step_ms()),
            None => {
                let bars = i64::try_from(cfg.bootstrap_bars).map_err(|_| {
                    EngineError::InvalidConfig(format!(
                        "bootstrap_bars {} does not fit into the timestamp range",
                        cfg.bootstrap_bars
                    ))
                })?;
                let window_start = cfg
                    .market
                    .interval
                    .step_ms()
                    .checked_mul(bars)
                    .and_then(|window_ms| now.checked_sub(window_ms))
                    .ok_or_else(|| {
                        EngineError::InvalidConfig(format!(
                            "bootstrap window overflows: {} bars of {}",
                            cfg.bootstrap_bars, cfg.market.interval
                        ))
                    })?;
                Some(window_start)
            }
        };

        if let Some(start_ms) = bootstrap_start {
            sync_market_range(
                self.market_data,
                self.candle_store,
                &cfg.market,
                start_ms,
                now,
                cfg.batch_limit,
                &self.interrupts,
            )
            .await?;
        }

        // What follows the account has come up since the run was compared as
        // it started, and may have found an order of the run that executed.
        if !self
            .reconcile_if_due(cfg, run_state, summary, account)
            .await?
        {
            return Ok(());
        }
        let mut ctx = StrategyContext {
            market: cfg.market.clone(),
            now_ms: now_utc_ms(),
            // Live trading does not track quote-asset cash: `ctx.cash` is
            // always zero here, while the backtest context reports real cash.
            // Cash-based position sizing is a backtest-only feature today;
            // live sizing comes from `LiveTradeConfig::quote_order_qty`.
            cash: Decimal::ZERO,
            position_qty: run_state.position.qty,
        };
        strategy.on_start(&ctx)?;

        let closed_bootstrap = filter_closed_candles(self.warm_up_candles(cfg, run_state)?);

        let mut last_bootstrap_target = current_target(&run_state.position);
        for candle in &closed_bootstrap {
            if self.interrupts.asked() {
                break;
            }
            ctx.now_ms = candle.close_time_ms;
            ctx.position_qty = run_state.position.qty;
            if let Some(target) = strategy.on_bar(&ctx, candle)? {
                last_bootstrap_target = target;
            }
        }

        // A new run interrupted before it decided on its first bar enters
        // nothing and records no bar: resumed, it starts as a new run does.
        if run_state.last_processed_open_time_ms.is_none() && !self.interrupts.asked() {
            run_state.last_processed_open_time_ms = closed_bootstrap.last().map(|c| c.open_time_ms);
            run_state.status = RunStatus::Running;
            run_state.updated_at_ms = now_utc_ms();

            if cfg.bootstrap_enter
                && last_bootstrap_target != current_target(&run_state.position)
                && let Some(reference_bar) = closed_bootstrap.last()
                && !self
                    .execute_target(
                        cfg,
                        run_state,
                        last_bootstrap_target,
                        reference_bar,
                        summary,
                        account,
                    )
                    .await?
            {
                run_state.last_processed_open_time_ms = None;
            }
            self.journal_store.save_run_state(run_state)?;
        }

        let mut loops = 0usize;
        let mut bars = Bars::default();
        // Checked before each poll's requests and before each bar: a bar's
        // decision, its order and its record are never cut apart.
        while !self.interrupts.asked() {
            let end_ms = now_utc_ms();
            let start_ms = run_state
                .last_processed_open_time_ms
                .map(|value| value + cfg.market.interval.step_ms())
                .unwrap_or_else(|| bars.unread_from(end_ms - cfg.market.interval.step_ms()));

            let mut wait = cfg.poll_interval;
            // Whether the bars up to now were asked for, and answered.
            let mut read = true;
            if start_ms <= end_ms {
                let polled = sync_market_range(
                    self.market_data,
                    self.candle_store,
                    &cfg.market,
                    start_ms,
                    end_ms,
                    cfg.batch_limit,
                    &self.interrupts,
                )
                .await;
                match self.waited_out(polled.map(drop))? {
                    None => bars.read(run_state),
                    Some(failure) => {
                        wait = bars.lost(run_state, &failure, wait, start_ms);
                        read = false;
                    }
                }
            }

            // No bar is decided on at a poll that failed. The store may
            // hold bars from after the one the poll did not bring, of the
            // poll's own pages or of another writer of the store: decided
            // on now, they would move the run past a bar it never decided
            // on. Its next poll reads them all, in order.
            let new_candles = if read {
                self.candle_store.load_candles(
                    &cfg.market,
                    CandleQuery {
                        start_time_ms: run_state
                            .last_processed_open_time_ms
                            .map(|value| value + cfg.market.interval.step_ms()),
                        end_time_ms: None,
                        limit: None,
                    },
                )?
            } else {
                Vec::new()
            };
            let closed_new_candles = filter_closed_candles(new_candles);

            // At a poll with no new bar too: what came of an outage is said
            // when it is over, and not when the next bar closes.
            self.reconcile_if_due(cfg, run_state, summary, account)
                .await?;
            for candle in closed_new_candles {
                if run_state
                    .last_processed_open_time_ms
                    .map(|value| candle.open_time_ms <= value)
                    .unwrap_or(false)
                {
                    continue;
                }
                // The bar before it may have taken a while, its order above
                // all.
                self.reconcile_if_due(cfg, run_state, summary, account)
                    .await?;
                if self.interrupts.asked() {
                    break;
                }

                ctx.now_ms = candle.close_time_ms;
                ctx.position_qty = run_state.position.qty;

                let desired = strategy
                    .on_bar(&ctx, &candle)?
                    .unwrap_or_else(|| current_target(&run_state.position));

                if desired != current_target(&run_state.position)
                    && !self
                        .execute_target(cfg, run_state, desired, &candle, summary, account)
                        .await?
                {
                    break;
                }

                run_state.last_processed_open_time_ms = Some(candle.open_time_ms);
                run_state.status = RunStatus::Running;
                run_state.updated_at_ms = now_utc_ms();
                self.journal_store.save_run_state(run_state)?;
                summary.processed_bars += 1;
                summary.last_processed_open_time_ms = run_state.last_processed_open_time_ms;
            }

            loops += 1;
            if cfg.max_loops.map(|max| loops >= max).unwrap_or(false) {
                break;
            }
            if self.interrupts.sleep(wait).await {
                break;
            }
        }

        // The position as the run leaves it: the last bar's order came
        // after the context that bar was decided in.
        ctx.position_qty = run_state.position.qty;
        strategy.on_finish(&ctx)?;
        Ok(())
    }
}

impl<'a> LiveTradeEngine<'a> {
    /// The failure of a poll for bars that the run waits out, or the one
    /// that ends it: every failure, where the run does not wait its bars
    /// out, and otherwise any but its source's that passes by itself.
    fn waited_out(
        &self,
        polled: Result<(), EngineError>,
    ) -> Result<Option<ExchangeError>, EngineError> {
        match polled {
            Ok(()) => Ok(None),
            Err(EngineError::Exchange(failure)) if self.waits_out_bars && passes(&failure) => {
                Ok(Some(failure))
            }
            Err(failure) => Err(failure),
        }
    }

    /// The bars a run's strategy is warmed up on: the newest
    /// `bootstrap_bars` the store holds, or, for a run that is resumed, the
    /// newest that many it holds up to the last bar the run decided on. The
    /// bars that came in while it was stopped are not among them: the loop
    /// hands the strategy each of those once, as it decides on it. Warmed
    /// up on them too, a strategy would be handed them twice, and decide on
    /// each from indicators that had already seen the bars after it.
    ///
    /// Either way it is one read of `bootstrap_bars` bars at most, however
    /// long a stretch before the last of them the store lacks.
    ///
    /// They are read from the store as it is when the run resumes: a run
    /// keeps the open time of the last bar it decided on, and no list of
    /// the bars. One that another writer stored meanwhile where the store
    /// lacked it, before that time, is among them, though the run never
    /// decided on it.
    fn warm_up_candles(
        &self,
        cfg: &LiveTradeConfig,
        run_state: &BotRunState,
    ) -> Result<Vec<Candle>, EngineError> {
        let candles = match run_state.last_processed_open_time_ms {
            None => self
                .candle_store
                .load_recent_candles(&cfg.market, cfg.bootstrap_bars)?,
            // Read back from the cursor: no bar from after it is among
            // them, however many came in while the run was stopped and
            // whatever another writer stores meanwhile.
            Some(last_processed) => self.candle_store.load_recent_candles_up_to(
                &cfg.market,
                last_processed,
                cfg.bootstrap_bars,
            )?,
        };
        Ok(candles)
    }
}

/// How a run that waits its bars out stands with their source: the polls
/// that failed in a row, the waits they earn, and where the first of them
/// began.
#[derive(Default)]
struct Bars {
    backoff: Backoff,
    lost: bool,
    /// The start of the first poll that failed. A run that has decided on
    /// no bar yet has no bar to ask on from, and asks for the newest
    /// interval alone at each poll: after a poll that failed it would so
    /// leave out what closed while its bars could not be read.
    unread_from_ms: Option<TimestampMs>,
}

impl Bars {
    /// Where a run that has decided on no bar yet asks from: `newest_ms`,
    /// the start of the newest interval, or where its first failed poll
    /// began, for as long as it has no bar to ask on from.
    fn unread_from(&self, newest_ms: TimestampMs) -> TimestampMs {
        self.unread_from_ms.unwrap_or(newest_ms)
    }

    /// A poll that began at `start_ms` failed with `failure`, which
    /// passes: says so, and returns the wait before the next, which is the
    /// one the failure earns and never less than `poll_interval`.
    fn lost(
        &mut self,
        run_state: &BotRunState,
        failure: &ExchangeError,
        poll_interval: Duration,
        start_ms: TimestampMs,
    ) -> Duration {
        let wait = self.backoff.failed(random()).max(poll_interval);
        self.lost = true;
        self.unread_from_ms.get_or_insert(start_ms);
        warn!(
            run_id = %run_state.run_id,
            error = %chain(failure),
            wait_ms = wait.as_millis(),
            "the run could not read its bars; it asks again after the wait, and decides then on \
             every bar that closed since the last it decided on"
        );
        wait
    }

    /// A poll read the bars: says so where the one before it failed.
    fn read(&mut self, run_state: &BotRunState) {
        if std::mem::take(&mut self.lost) {
            info!(run_id = %run_state.run_id, "the run reads its bars again");
        }
        self.backoff.reset();
    }
}

fn filter_closed_candles(candles: Vec<Candle>) -> Vec<Candle> {
    let now_ms = now_utc_ms();
    candles
        .into_iter()
        .filter(|candle| candle.close_time_ms <= now_ms)
        .collect()
}
