//! The poll loop: bootstrap replay, bar fetching, closed-bar detection,
//! and the per-bar strategy evaluation cadence. A strategy is handed each
//! closed bar once, in order: the warm-up replays bars the run decided on
//! before, or would have, and the loop every bar after them. An
//! interrupted run stops at its next check, before the next bar it would
//! hand over or a poll's next request: the bar in hand is finished first.

use super::state::current_target;
use super::{LiveTradeConfig, LiveTradeEngine, LiveTradeSummary};
use crate::EngineError;
use crate::engine::data_sync::sync_market_range;
use crate::{
    BotRunState, Candle, CandleQuery, RunStatus, Strategy, StrategyContext, SymbolRules, now_utc_ms,
};
use rust_decimal::Decimal;

impl<'a> LiveTradeEngine<'a> {
    pub(super) async fn run_inner(
        &self,
        cfg: &LiveTradeConfig,
        rules: &SymbolRules,
        run_state: &mut BotRunState,
        strategy: &mut dyn Strategy,
        summary: &mut LiveTradeSummary,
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

            if cfg.bootstrap_enter && last_bootstrap_target != current_target(&run_state.position) {
                if let Some(reference_bar) = closed_bootstrap.last() {
                    self.execute_target(
                        cfg,
                        rules,
                        run_state,
                        last_bootstrap_target,
                        reference_bar,
                        summary,
                    )
                    .await?;
                }
            }
            self.journal_store.save_run_state(run_state)?;
        }

        let mut loops = 0usize;
        // Checked before each poll's requests and before each bar: a bar's
        // decision, its order and its record are never cut apart.
        while !self.interrupts.asked() {
            let end_ms = now_utc_ms();
            let start_ms = run_state
                .last_processed_open_time_ms
                .map(|value| value + cfg.market.interval.step_ms())
                .unwrap_or_else(|| end_ms - cfg.market.interval.step_ms());

            if start_ms <= end_ms {
                sync_market_range(
                    self.market_data,
                    self.candle_store,
                    &cfg.market,
                    start_ms,
                    end_ms,
                    cfg.batch_limit,
                    &self.interrupts,
                )
                .await?;
            }

            let new_candles = self.candle_store.load_candles(
                &cfg.market,
                CandleQuery {
                    start_time_ms: run_state
                        .last_processed_open_time_ms
                        .map(|value| value + cfg.market.interval.step_ms()),
                    end_time_ms: None,
                    limit: None,
                },
            )?;
            let closed_new_candles = filter_closed_candles(new_candles);

            for candle in closed_new_candles {
                if run_state
                    .last_processed_open_time_ms
                    .map(|value| candle.open_time_ms <= value)
                    .unwrap_or(false)
                {
                    continue;
                }
                if self.interrupts.asked() {
                    break;
                }

                ctx.now_ms = candle.close_time_ms;
                ctx.position_qty = run_state.position.qty;

                let desired = strategy
                    .on_bar(&ctx, &candle)?
                    .unwrap_or_else(|| current_target(&run_state.position));

                if desired != current_target(&run_state.position) {
                    self.execute_target(cfg, rules, run_state, desired, &candle, summary)
                        .await?;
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
            if self.interrupts.sleep(cfg.poll_interval).await {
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
    /// The bars a run's strategy is warmed up on: the newest
    /// `bootstrap_bars` the store holds, or, for a run that is resumed, the
    /// newest that many it holds up to the last bar the run decided on. The
    /// bars that came in while it was stopped are not among them: the loop
    /// hands the strategy each of those once, as it decides on it. Warmed
    /// up on them too, a strategy would be handed them twice, and decide on
    /// each from indicators that had already seen the bars after it.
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
        let Some(last_processed) = run_state.last_processed_open_time_ms else {
            return Ok(self
                .candle_store
                .load_recent_candles(&cfg.market, cfg.bootstrap_bars)?);
        };
        // Read from a span of the market's time that ends at the cursor: no
        // read holds a bar from after it, however many came in while the
        // run was stopped and whatever another writer stores meanwhile. A
        // store can lack bars, so a span as long as the warm-up can hold
        // fewer: it is then made twice as long, until one holds the whole
        // warm-up or the store holds no bar before it. A span is read whole
        // and its newest bars kept, so one made longer over a stretch the
        // store lacks costs a read of every bar it holds beyond the stretch:
        // the port has no read of the newest bars up to a time, which would
        // hold the warm-up and no more.
        let step = cfg.market.interval.step_ms();
        let mut bars = i64::try_from(cfg.bootstrap_bars).ok();
        loop {
            // The open time of the first of that many bars, or none where
            // it is before any time there is: every bar up to the cursor.
            let start = bars
                .and_then(|bars| bars.checked_sub(1))
                .and_then(|before| before.checked_mul(step))
                .and_then(|back| last_processed.checked_sub(back));
            let mut candles = self.candle_store.load_candles(
                &cfg.market,
                CandleQuery {
                    start_time_ms: start,
                    end_time_ms: Some(last_processed),
                    limit: None,
                },
            )?;
            let whole = candles.len() >= cfg.bootstrap_bars
                || match start.map(|start| start.checked_sub(1)) {
                    Some(Some(before)) => self
                        .candle_store
                        .load_candles(
                            &cfg.market,
                            CandleQuery {
                                start_time_ms: None,
                                end_time_ms: Some(before),
                                limit: Some(1),
                            },
                        )?
                        .is_empty(),
                    _ => true,
                };
            if whole {
                // The newest of them, where a span held more.
                let more = candles.len().saturating_sub(cfg.bootstrap_bars);
                candles.drain(..more);
                return Ok(candles);
            }
            bars = bars.and_then(|bars| bars.checked_mul(2));
        }
    }
}

fn filter_closed_candles(candles: Vec<Candle>) -> Vec<Candle> {
    let now_ms = now_utc_ms();
    candles
        .into_iter()
        .filter(|candle| candle.close_time_ms <= now_ms)
        .collect()
}
