//! What a comparison comes to for the run that is driven: what can be
//! mended is, the comparison goes into the run's account log, and a run left
//! with a difference for an operator to settle fails, before its strategy is
//! asked anything more and with nothing sent.
//!
//! The fills of the entry of what the run holds are kept first, where its
//! record lacks them: they say what fee comes off the position. One that
//! takes an order is saved before anything else of that is written, as a
//! filled order's is ([`super::super::book`]). What became of an order is
//! recorded even where the run then halts, since it is a fact either way:
//! but for one whose being open in the journal is all that has the run halt
//! over it at its next start too. An order is never sent again, and none is
//! cancelled.

use std::time::Duration;

use rust_decimal::Decimal;
use tokio::time::Instant;
use tracing::{info, warn};

use super::orders::{PAUSE, Pending};
use super::position::{Judged, sent_elsewhere};
use super::sent::Own;
use super::{Compared, Found, NEWEST, Reconciler, scope_of};
use crate::EngineError;
use crate::engine::live::account::RunAccount;
use crate::engine::live::book::{Settled, Undated};
use crate::engine::live::orders::OrderJournal;
use crate::engine::live::record::FillJournal;
use crate::engine::live::submit::with_fills;
use crate::engine::live::{LiveTradeConfig, LiveTradeEngine, LiveTradeSummary};
use crate::{
    AccountEvent, AccountRecord, BotRunState, Drift, DriftAction, ExchangeOrder, ExecutionMode,
    OrderLifecycle, OrderQueryRequest, OrderScope, PositionState, Reconciliation,
    ReconciliationTrigger, SignedConnectors, SymbolRules, TimestampMs, TransitionSource,
    now_utc_ms,
};

/// How long after an order's request whoever sent it is left to record what
/// it left, before the run does: a `trade close` that has its answer by then
/// writes it within moments.
const RECORDING: Duration = Duration::from_secs(5);

/// How many things in a row a comparison may mend, each compared again
/// after: an exit the run never recorded and the fee of its entry are two.
const MENDS: usize = 4;

/// The parts of a run every step of its comparison needs.
struct Healed<'h> {
    cfg: &'h LiveTradeConfig,
    venue: SignedConnectors<'h>,
    scope: OrderScope,
    rules: &'h SymbolRules,
    trigger: ReconciliationTrigger,
    account: &'h RunAccount,
}

impl LiveTradeEngine<'_> {
    /// Compares the run of `run_state` again where `account` has something
    /// it is due for, and says whether the run may act on its position: not
    /// where it was asked to stop before that was done.
    pub(in crate::engine::live) async fn reconcile_if_due(
        &self,
        cfg: &LiveTradeConfig,
        run_state: &mut BotRunState,
        summary: &mut LiveTradeSummary,
        account: &RunAccount,
    ) -> Result<bool, EngineError> {
        let Some(trigger) = account.take_due() else {
            return Ok(true);
        };
        let rules = self
            .market_data
            .fetch_symbol_rules(&cfg.market.symbol)
            .await?;
        self.reconcile(cfg, run_state, &rules, summary, trigger, account)
            .await
    }

    /// Compares the journal of the run of `run_state` with what its exchange
    /// holds, and mends the one by the other. It fails with
    /// [`EngineError::Drifted`] where they differ in a way that is an
    /// operator's to settle, and with the exchange's or the store's error
    /// where either cannot say. It answers whether the run may go on by its
    /// position: a dry run, whose orders no exchange has, may, and is not
    /// compared.
    ///
    /// A run asked to stop before this is done may not: it asks its strategy
    /// nothing more of what it holds, sends no order that waits for this, and
    /// is compared as it starts again. One asked by now is not compared, and
    /// a wait in here ends on one asked meanwhile. A request on its way is not
    /// cut short: what the comparison comes to after it is booked and logged.
    pub(in crate::engine::live) async fn reconcile(
        &self,
        cfg: &LiveTradeConfig,
        run_state: &mut BotRunState,
        rules: &SymbolRules,
        summary: &mut LiveTradeSummary,
        trigger: ReconciliationTrigger,
        account: &RunAccount,
    ) -> Result<bool, EngineError> {
        let live = cfg.execution_mode == ExecutionMode::Live;
        let Some(venue) = self.signed.filter(|_| live) else {
            return Ok(true);
        };
        if self.interrupts.asked() {
            return Ok(false);
        }
        let healed = Healed {
            cfg,
            venue,
            scope: scope_of(&cfg.market, &cfg.identity),
            rules,
            trigger,
            account,
        };
        let mended = self.mend(&healed, run_state, summary).await?;
        let Some(drifts) = mended else {
            return Ok(false);
        };
        let made = Reconciliation {
            trigger,
            position_qty: run_state.position.qty,
            drifts,
        };
        self.log_reconciliation(&run_state.run_id, &made);
        match made.halts() {
            true => Err(EngineError::Drifted(Box::new(made))),
            false => Ok(!self.interrupts.asked()),
        }
    }

    /// Where the run and its exchange differed, once what can be mended is;
    /// `None` where the operator stopped the run while it waited.
    async fn mend(
        &self,
        healed: &Healed<'_>,
        run_state: &mut BotRunState,
        summary: &mut LiveTradeSummary,
    ) -> Result<Option<Vec<Drift>>, EngineError> {
        let (venue, scope) = (healed.venue, &healed.scope);
        let reconciler = Reconciler::new(venue, self.journal_store);
        let read = Instant::now();
        let mut open = venue.trading.open_orders(Some(&scope.symbol)).await?;
        let mut pending = reconciler.pending(scope, &run_state.run_id, &open).await?;
        let mut drifts = Vec::new();
        for order in pending.iter_mut().filter(|order| order.own) {
            // This process never sent it, so there is none to wait for: one
            // that is there all the same is another's, and waited for.
            let id = &order.row.subject.client_order_id;
            order.due |= order.found.is_none() && healed.account.has_kept_back(id);
            if !reconciler.settle(order, &self.interrupts).await? {
                return Ok(None);
            }
        }
        for _ in 0..MENDS {
            let found = self.look(&reconciler, healed, run_state, &pending).await?;
            let Some(found) = found else {
                return Ok(None);
            };
            drifts.extend(found.drifts);
            // Before the position changes, since the account's trades list
            // them for so long only: a run killed after them is mended as it
            // starts again, where one that had saved its position alone would
            // be left with a quantity that nothing explains. Should the store
            // not take them, no order that the position lacks is lost by it:
            // the next start finds that as this one did.
            if let Some(entry) = &found.newly_read {
                self.keep_fills(&run_state.run_id, entry).await?;
            }
            match &found.mend {
                Some(Judged::Lacks(own)) => {
                    if !self.adopt(healed, run_state, summary, own).await? {
                        return Ok(None);
                    }
                    // Since it started the run records what it sends itself.
                    if healed.trigger != ReconciliationTrigger::Start {
                        drifts.push(sent_elsewhere(own));
                    }
                }
                Some(Judged::Overstates { entry, left, .. }) => {
                    self.take_fee(run_state, entry, *left).await?;
                }
                _ => {}
            }
            self.record(healed, &run_state.run_id, &pending, &found.settled)
                .await?;
            if found.mend.is_none() {
                // Somebody may have placed another while an order was waited
                // for.
                if read.elapsed() >= PAUSE {
                    open = venue.trading.open_orders(Some(&scope.symbol)).await?;
                }
                let mut told = reconciler.unknown_orders(scope, &open)?;
                told.append(&mut drifts);
                return Ok(Some(told));
            }
            // Recorded, and told of: the next look is at what the mend left.
            pending.clear();
        }
        Err(EngineError::InvalidState(format!(
            "the position of run {} did not come to what its orders left, however often it was \
             mended by them",
            run_state.run_id
        )))
    }

    /// One look at where the run and its exchange differ. What halts the run
    /// for an amount is looked at once more, a moment later: the exchange
    /// may have listed a trade or a balance late. `None` where the operator
    /// stopped the run meanwhile.
    async fn look(
        &self,
        reconciler: &Reconciler<'_>,
        healed: &Healed<'_>,
        run_state: &BotRunState,
        pending: &[Pending],
    ) -> Result<Option<Found>, EngineError> {
        let account = healed.venue.account;
        let symbol = &healed.scope.symbol;
        let run = Compared {
            state: run_state,
            scope: &healed.scope,
            rules: healed.rules,
        };
        let mut again = true;
        loop {
            // A run that holds nothing has nothing for the account to cover.
            let (balances, trades) = match run_state.position.is_open() {
                true => (
                    account.account_balances().await?,
                    account.recent_trades(symbol, Reconciler::TRADES).await?,
                ),
                false => (Vec::new(), Vec::new()),
            };
            let found = reconciler.compare(run, pending, &balances, &trades).await?;
            if !(found.unsure && again) {
                return Ok(Some(found));
            }
            again = false;
            if self.interrupts.sleep(PAUSE).await {
                return Ok(None);
            }
        }
    }

    /// Books `own`, an order of the run that its record lacks, as the run
    /// books one it has just sent: `false` where the operator stopped the
    /// run before that. What its record does hold of the order is not
    /// written again.
    async fn adopt(
        &self,
        healed: &Healed<'_>,
        run_state: &mut BotRunState,
        summary: &mut LiveTradeSummary,
        own: &Own,
    ) -> Result<bool, EngineError> {
        let requested_at_ms = own.requested_at_ms.unwrap_or_else(now_utc_ms);
        let left = RECORDING.saturating_sub(since(requested_at_ms));
        if !left.is_zero() && self.interrupts.sleep(left).await {
            return Ok(false);
        }
        let symbol = &healed.scope.symbol;
        let order = match &own.report {
            Some(order) => order.clone(),
            None => {
                let query = OrderQueryRequest {
                    symbol: symbol.clone(),
                    order_id: own.venue_order_id.clone(),
                    client_order_id: None,
                };
                healed.venue.trading.query_order(&query).await?
            }
        };
        let order = with_fills(healed.venue.account, order).await;
        let rows = match &own.client_order_id {
            Some(id) => self
                .journal_store
                .list_order_transitions(&healed.scope.order(id))?,
            None => Vec::new(),
        };
        let resumed = OrderLifecycle::resumed(&rows, order.order_id.as_ref());
        let (mut lifecycle, _) = resumed.ok_or_else(|| {
            EngineError::InvalidState(format!(
                "the order journal does not hold order {}, whose execution the run lacks",
                own.client_order_id.as_deref().unwrap_or("without an ID")
            ))
        })?;
        let settled = Settled {
            order: &order,
            source: TransitionSource::Query,
            lifecycle: &mut lifecycle,
            undated: Undated::at(requested_at_ms),
            found: true,
        };
        self.book(healed.cfg, run_state, healed.rules, settled, summary)
            .await?;
        Ok(true)
    }

    /// Keeps the fills of `entry`, the entry of what run `run_id` holds, as an
    /// order event: they say what fee came off the position, and the
    /// account's trades list them for so long only.
    async fn keep_fills(&self, run_id: &str, entry: &ExchangeOrder) -> Result<(), EngineError> {
        let fills = FillJournal::new(self.journal_store).with_interrupts(&self.interrupts);
        let first = fills.try_order_event(run_id, entry);
        fills.append_order_event(run_id, entry, first).await
    }

    /// Takes the fee off the position that `entry`, its entry, paid in what
    /// it bought: `left` is what it is then.
    async fn take_fee(
        &self,
        run_state: &mut BotRunState,
        entry: &ExchangeOrder,
        left: Decimal,
    ) -> Result<(), EngineError> {
        run_state.position = match left.is_zero() {
            true => PositionState::flat(),
            false => PositionState {
                qty: left,
                ..run_state.position.clone()
            },
        };
        run_state.updated_at_ms = now_utc_ms();
        let fills = FillJournal::new(self.journal_store).with_interrupts(&self.interrupts);
        fills.save_state(run_state, entry).await
    }

    /// Records what became of the orders the journal had as open, but for
    /// those `settled`, the one the run's position took, which is booked, and
    /// those an operator is to settle first: the order event of one of the
    /// run's own, where its journal has none, with the fills that say what
    /// fee it paid, since the account's trades list them for so long; and the
    /// row it moved by.
    ///
    /// As a run starts nothing has followed its account yet, so the account
    /// log is owed the fills of an order found executed: the exchange may
    /// list them a moment later. After that, what follows the account finds
    /// such an order itself, or its stream brings the fills.
    async fn record(
        &self,
        healed: &Healed<'_>,
        run_id: &str,
        pending: &[Pending],
        settled: &[Own],
    ) -> Result<(), EngineError> {
        let orders = OrderJournal::new(self.journal_store).with_interrupts(&self.interrupts);
        let fills = FillJournal::new(self.journal_store).with_interrupts(&self.interrupts);
        for order in pending {
            let (Some(report), Some(mut lifecycle)) = (&order.found, order.lifecycle()) else {
                continue;
            };
            if settled.iter().any(|own| own.is_of(order)) || order.refusal().is_some() {
                continue;
            }
            let ended = order.own && order.ended().is_some();
            if ended && !fills.holds_event(run_id, report, NEWEST)? {
                let event = with_fills(healed.venue.account, report.clone()).await;
                let first = fills.try_order_event(run_id, &event);
                fills.append_order_event(run_id, &event, first).await?;
            }
            let before = lifecycle.executed_qty();
            orders
                .report(&mut lifecycle, report, TransitionSource::Query)
                .await?;
            let after = lifecycle.executed_qty();
            if healed.trigger == ReconciliationTrigger::Start
                && after > before
                && let (Some(id), Some(executed)) = (&report.order_id, after)
            {
                healed.account.owe(id.clone(), executed);
            }
        }
        Ok(())
    }

    /// Puts `made` into the run's account log, and says it: what an operator
    /// has to know of at once as a warning. The log rests on nothing and
    /// nothing rests on it, so a store that does not take the row costs the
    /// run nothing.
    fn log_reconciliation(&self, run_id: &str, made: &Reconciliation) {
        let trigger = made.trigger;
        for drift in &made.drifts {
            let (class, action) = (drift.class, drift.action);
            match action {
                DriftAction::Halt | DriftAction::Adopt => {
                    warn!(run_id, %trigger, %class, %action, "{drift}");
                }
                DriftAction::Record | DriftAction::Note => {
                    info!(run_id, %trigger, %class, %action, "{drift}");
                }
            }
        }
        if made.drifts.is_empty() {
            info!(
                run_id,
                %trigger,
                position_qty = %made.position_qty,
                "the run's journal and its exchange agree"
            );
        }
        let event = AccountEvent::Reconciliation(made.clone());
        let row = AccountRecord::new(run_id, event, None, now_utc_ms());
        if let Err(error) = self.journal_store.append_account_event(&row) {
            warn!(
                run_id,
                %error,
                "the store did not take what the run's reconciliation came to"
            );
        }
    }
}

/// How long ago `at_ms` was; no time, where a clock was set back since.
fn since(at_ms: TimestampMs) -> Duration {
    let age_ms = now_utc_ms().saturating_sub(at_ms);
    Duration::from_millis(u64::try_from(age_ms).unwrap_or(0))
}
