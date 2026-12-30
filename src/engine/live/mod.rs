//! Polling live/dry-run trading engine: public surface and the run
//! lifecycle. The work is split across private sibling modules — `runner`
//! owns the poll loop, `execution` places orders and `submit` sends each
//! live one, `follow` follows a live run's account beside the loop and
//! `account` is what the two tell each other, `reconcile` compares a run's
//! journal with what its exchange holds, `book` turns a filled order into
//! the run's record and `record` writes that until the store takes it,
//! `orders` writes each order's lifecycle into the order journal, `state`
//! owns run-state identity and resume checks. Only [`LiveTradeConfig`],
//! [`LiveTradeEngine`], [`LiveTradeSummary`], [`FillJournal`] and
//! [`OrderJournal`], which `trade close` and the `monitor` commands that
//! send orders write through too, and [`Reconciler`], by which `monitor
//! status` says where a run stands, leave this namespace.
//!
//! A live run polls for its bars, and is told of its orders. Where the
//! exchange pushes an account's orders and balances
//! ([`AccountConnector::stream_user_data`](crate::AccountConnector::stream_user_data)),
//! the run follows them from before its first order: a fill reaches the
//! order journal and the run's account log as the exchange reports it, not
//! at the next poll. A stream that is lost is made up for by the run's own
//! requests until it is back. A dry run, whose orders no exchange sees,
//! follows none.
//!
//! A live run acts on a position its exchange agrees with. Its journal is
//! compared with what the exchange holds as it starts, and again once the
//! stream is back after the run went on without it, or an order of the run
//! executed that it did not send: always before its strategy is asked
//! anything more. What can mean one thing only is mended, and anything else
//! ends the run ([`EngineError::Drifted`]).
//!
//! The engine drives whatever [`Strategy`] its caller hands it
//! ([`LiveTradeEngine::run_with_strategy`]), such as the one that answers
//! from a worker process, as a Python strategy does. It asks the strategy
//! for a decision on each closed bar and acts on what it answers, and
//! nothing else of the strategy reaches it: what a run
//! records of its strategy is the caller's to say
//! ([`LiveTradeConfig::strategy`]).
//!
//! What stops a run is the caller's to say too: the run checks the
//! [`Interrupts`] it was handed ([`LiveTradeEngine::with_interrupts`]), as
//! `trade run` hands it the Ctrl-C and SIGTERM it hears.
//!
//! So is whether a poll for bars that fails ends the run. It does, unless
//! the caller says the bars are waited for
//! ([`LiveTradeEngine::waiting_out_bars`]), as `trade run` says of the bars
//! of another instance's server, which may be started again under the run.

mod account;
mod book;
mod execution;
mod follow;
mod orders;
mod reconcile;
mod record;
mod runner;
mod state;
mod submit;

pub use orders::OrderJournal;
pub use reconcile::{AccountView, Reconciler};
pub use record::FillJournal;

use self::account::RunAccount;
use crate::engine::{EngineError, Interrupts};
use crate::{
    BotRunState, CandleStore, ExecutionMode, MarketDataConnector, MarketId, ReconciliationTrigger,
    RunIdentity, RunJournalStore, RunStatus, RunStrategy, SignedConnectors, Strategy, now_utc_ms,
};
use rust_decimal::Decimal;
use std::time::Duration;
use tracing::warn;

#[derive(Clone, Debug)]
pub struct LiveTradeConfig {
    pub market: MarketId,
    /// What the run records of the strategy that drives it: a new run is
    /// recorded with this name and configuration, and a resumed one must
    /// have been.
    pub strategy: RunStrategy,
    pub execution_mode: ExecutionMode,
    /// The identity a new run records, and the one a resumed run must
    /// have been recorded with: the store's environment and, in live
    /// mode, the account behind the credentials.
    pub identity: RunIdentity,
    pub quote_order_qty: Decimal,
    pub poll_interval: Duration,
    pub bootstrap_bars: usize,
    pub bootstrap_enter: bool,
    pub batch_limit: u16,
    pub run_id: Option<String>,
    pub max_loops: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveTradeSummary {
    pub run_id: String,
    pub processed_bars: usize,
    pub submitted_orders: usize,
    pub closed_trades: usize,
    pub last_processed_open_time_ms: Option<i64>,
}

pub struct LiveTradeEngine<'a> {
    market_data: &'a dyn MarketDataConnector,
    candle_store: &'a dyn CandleStore,
    journal_store: &'a dyn RunJournalStore,
    signed: Option<SignedConnectors<'a>>,
    interrupts: Interrupts,
    /// Whether a poll for bars that fails in a way that passes is waited
    /// out, where it otherwise fails the run.
    waits_out_bars: bool,
}

impl<'a> std::fmt::Debug for LiveTradeEngine<'a> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveTradeEngine").finish_non_exhaustive()
    }
}

impl<'a> LiveTradeEngine<'a> {
    pub fn new(
        market_data: &'a dyn MarketDataConnector,
        candle_store: &'a dyn CandleStore,
        journal_store: &'a dyn RunJournalStore,
        signed: Option<SignedConnectors<'a>>,
    ) -> Self {
        Self {
            market_data,
            candle_store,
            journal_store,
            signed,
            interrupts: Interrupts::new(),
            waits_out_bars: false,
        }
    }

    /// Keeps a run going through a poll for its bars that fails in a way
    /// that passes by itself: a source that could not be reached, was busy,
    /// answered nothing it vouches for, or asked for a pause, as another
    /// instance's server is while it is started again. Such a poll is
    /// logged and counts as one, and the run waits before its next: a
    /// second after the first failure in a row, twice as long after each
    /// one more, up to a minute, each wait cut at random to between half of
    /// that and all of it, and never less than `poll_interval`.
    ///
    /// The run decides on no bar at a poll that failed, whatever its store
    /// holds by then: a bar is decided on only once a poll has read the
    /// bars up to it, so that none is decided on before an earlier one the
    /// poll did not bring. The next poll asks from the bar after the last
    /// the run decided on, so every bar that closed meanwhile is handed to
    /// the strategy once it is read, each once and in the order they
    /// opened, and what the strategy answers on each is carried out then,
    /// as a resumed run carries out what it decides on the bars that closed
    /// while it was stopped. A run that has decided on no bar yet, as one
    /// that started where its source held none, asks from where its first
    /// failed poll began, until it has a bar to ask on from.
    ///
    /// Nothing else is waited out. A poll that fails in any other way, as
    /// on an answer that cannot be read or a symbol the source does not
    /// know, fails the run; so does the read of the bars a run starts on,
    /// before its strategy is started, whatever it fails with; and so does
    /// anything the exchange is asked beside the bars. Without this a poll
    /// that fails fails its run, however it failed.
    pub fn waiting_out_bars(mut self) -> Self {
        self.waits_out_bars = true;
        self
    }

    /// Stops a run once `interrupts` are asked, at its next check: before
    /// the next bar it would hand its strategy, the warm-up's among them,
    /// before a poll's next request, and in its sleep, which they cut
    /// short. The bar in hand is finished first, with its order and its
    /// record, but for an order that waits for the run to be compared with
    /// its exchange: it is not sent, and its bar is left for the run to
    /// decide on as it starts again. The strategy is then asked to finish,
    /// and the run is recorded as stopped, as when `max_loops` polls have
    /// run: where the store does not take that, the run has failed
    /// ([`LiveTradeEngine::run_with_strategy`]). A run asked before its
    /// first bar was decided enters nothing and records no bar, and a live
    /// one asked before its first comparison is done never starts its
    /// strategy. The wait for a store that cannot take what a filled order
    /// left ends on one asked while it waits, and the run then fails naming
    /// the order ([`FillJournal::with_interrupts`]). A run waiting for its
    /// account's stream to open, or for the fills of its last order once it
    /// ended, waits no longer once asked. Without them a run stops only after
    /// `max_loops` polls, or on a failure.
    pub fn with_interrupts(mut self, interrupts: &Interrupts) -> Self {
        self.interrupts = interrupts.clone();
        self
    }

    /// Runs `strategy` on `cfg.market` until the loop ends: the run created
    /// or resumed under what `cfg` records of it, the strategy warmed up on
    /// the bars it was handed before, then asked on each bar that closes,
    /// and what it answers carried out in `cfg.execution_mode`. The
    /// strategy is the caller's, built before the run is recorded: the
    /// engine never learns how.
    ///
    /// That `cfg.strategy` describes `strategy` is the caller's to see to
    /// as well. A resumed run is compared with what `cfg` records of its
    /// strategy, never with the strategy handed over: a caller that pairs
    /// one strategy with another's record resumes that run, and the
    /// position it holds, under other logic. Build both from one source,
    /// as `trade run` does.
    ///
    /// A run that fails, by its strategy, its exchange or its store, ends
    /// where it stands, recorded as failed in the failure's words: from its
    /// first request on, the market's rules, whatever fails is the run's
    /// failure. The engine sends nothing more for it, and never an exit to
    /// flatten what it holds: a live run that fails with a position open
    /// says so in a warning that names the run, the quantity and the
    /// command that sells it, and the position stays, at the venue and in
    /// the run's record, until it is sold (`trade close`) or the run is
    /// resumed. A run that halted because its journal and its exchange
    /// differ ([`EngineError::Drifted`]) names the difference and what
    /// settles it, and the warning points to `monitor status` instead, since
    /// a resume would halt again. Where the store does not take the failure,
    /// the record is the one of before it, and of before a fill the store
    /// did not take: the warning then names neither a close nor a resume,
    /// and sends the operator to the run's own `monitor status --run-id` to
    /// reconcile the record first. A run that is refused before it is
    /// created or taken up, by a resume check, is left as it was.
    ///
    /// An entry size the market's rules refuse is the run's failure too. A
    /// run that holds nothing is refused one right after it reads the
    /// rules, before any other request; any other run, at its next entry.
    /// Every order meets the rules as they stand, kept a while by the
    /// connector, and is fitted to them before it is sent.
    ///
    /// A run that stops, by its interrupts or after `cfg.max_loops` polls,
    /// is recorded as stopped. Where the store does not take that record,
    /// its refusal is the run's failure, and the run ends as a failed run
    /// does: recorded as failed where the store takes that, and with the
    /// same warning of what a live run holds. Either way its record holds
    /// every fill it made, each recorded before the run went on.
    pub async fn run_with_strategy(
        &self,
        cfg: &LiveTradeConfig,
        strategy: &mut dyn Strategy,
    ) -> Result<LiveTradeSummary, EngineError> {
        let mut summary = LiveTradeSummary::default();
        let mut run_state = self.load_or_create_run_state(cfg)?;
        let ran = self
            .run_from_rules(cfg, &mut run_state, strategy, &mut summary)
            .await;
        // The record of a stop is the run's last write: where the store
        // does not take it, that is the run's failure, as any other is.
        let result = ran.and_then(|()| {
            run_state.status = RunStatus::Stopped;
            run_state.updated_at_ms = now_utc_ms();
            run_state.stopped_at_ms = Some(run_state.updated_at_ms);
            self.journal_store
                .save_run_state(&run_state)
                .map_err(EngineError::from)
        });

        match result {
            Ok(()) => {
                summary.run_id = run_state.run_id.clone();
                summary.last_processed_open_time_ms = run_state.last_processed_open_time_ms;
                Ok(summary)
            }
            Err(err) => {
                run_state.status = RunStatus::Failed;
                run_state.updated_at_ms = now_utc_ms();
                run_state.last_error = Some(err.to_string());
                run_state.stopped_at_ms = Some(run_state.updated_at_ms);
                // The run's own failure is what the operator must read: one
                // that names an order the journal does not hold above all.
                let recorded = match self.journal_store.save_run_state(&run_state) {
                    Ok(()) => true,
                    Err(failure) => {
                        warn!(
                            run_id = %run_state.run_id,
                            error = %failure,
                            "the store did not take the run's failure either"
                        );
                        false
                    }
                };
                // A failed run sends nothing more, an exit least of all:
                // what it holds is the operator's to sell or to keep.
                if cfg.execution_mode == ExecutionMode::Live && run_state.position.is_open() {
                    warn_of_held(&run_state, &err, recorded);
                }
                Err(err)
            }
        }
    }

    /// The run from its first request on: the market's rules, read afresh
    /// past any copy the connector keeps, then the loop, with the account
    /// followed beside it where the run is live and its exchange pushes
    /// one's. A failure here, the rules' among them, is the run's, but for
    /// the follower's, which are none.
    ///
    /// A run that holds nothing enters next, so its entry size is held to
    /// the rules before it asks for anything else: one they refuse fails
    /// the run now, naming the rule and the smallest size the market takes,
    /// and not at the bar it would first have entered on. A run that holds
    /// a position meets the check at its next entry, so that the rules
    /// never keep it from selling what it holds.
    ///
    /// A live run's journal is then compared with what its exchange holds,
    /// before anything of its strategy runs: a run killed between an order's
    /// request and its record has the order's fill in its position by the
    /// time it decides on that bar again, and sends no second one. One
    /// stopped before that is done never starts its strategy.
    async fn run_from_rules(
        &self,
        cfg: &LiveTradeConfig,
        run_state: &mut BotRunState,
        strategy: &mut dyn Strategy,
        summary: &mut LiveTradeSummary,
    ) -> Result<(), EngineError> {
        let rules = self
            .market_data
            .refresh_symbol_rules(&cfg.market.symbol)
            .await?;
        if rules.effective_market_step_size().is_none() {
            warn!(
                symbol = %cfg.market.symbol,
                "exchange reported no lot-size step; quantity rounding is disabled"
            );
        }
        if rules.min_notional.is_none() {
            warn!(
                symbol = %cfg.market.symbol,
                "exchange reported no min-notional rule; the notional pre-trade check is disabled"
            );
        }
        if !run_state.position.is_open() {
            execution::entry_size(&rules, cfg.quote_order_qty)?;
        }
        let account = RunAccount::default();
        let follower = self.follower(cfg, run_state, &rules, &account);
        let start = ReconciliationTrigger::Start;
        let compared = self.reconcile(cfg, run_state, &rules, summary, start, &account);
        if !compared.await? {
            return Ok(());
        }
        let run = self.run_inner(cfg, run_state, strategy, summary, &account);
        match follower {
            Some(follower) => follower.beside(run).await,
            None => run.await,
        }
    }
}

/// Warns of the position the live run of `state` holds as it ends with
/// `failure`, and of what sells it. `recorded` says whether the store took
/// the run as it failed.
fn warn_of_held(state: &BotRunState, failure: &EngineError, recorded: bool) {
    let (run_id, symbol) = (&state.run_id, &state.market.symbol);
    let position_qty = state.position.qty;
    if !recorded {
        // `trade close` and a resume act on the record, which is the one of
        // before the failure, and of before a fill the store did not take:
        // neither is named. The status is, by the run's ID, which a run of
        // the strategy started since does not hide.
        warn!(
            %run_id,
            %symbol,
            %position_qty,
            "the run failed with a position open, and sends no further order, but the store did \
             not take the run as it failed: its record may not hold this position, so reconcile \
             the two with `monitor status --symbol {symbol} --run-id {run_id}` before `trade \
             close` or a resume acts on the record"
        );
    } else if matches!(failure, EngineError::Drifted(_)) {
        // Resumed as things stand, the run would halt again; and what a
        // close sells may not be the run's.
        warn!(
            %run_id,
            %symbol,
            %position_qty,
            "the run halted with a position open, and sends no further order: settle first what \
             its journal and the exchange differ in, which `monitor status --symbol {symbol} \
             --run-id {run_id}` lists as it stands"
        );
    } else {
        warn!(
            %run_id,
            %symbol,
            %position_qty,
            "the run failed with a position open, and sends no further order: the position stays \
             as it is until `trade close --symbol {symbol} --run-id {run_id}` sells it or the \
             run is resumed"
        );
    }
}
