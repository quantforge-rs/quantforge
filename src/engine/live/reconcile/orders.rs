//! The orders of a comparison: what became of each order the order journal
//! has as open, and the orders open at the exchange that the journal does
//! not hold.
//!
//! An order of the run's own is waited for until it can fill no more, or
//! has had the time an order may take to reach the books
//! ([`Lookup::PROPAGATION`]): a lookup that finds nothing before then proves
//! nothing. One the exchange still does not know was never placed, and its
//! row stays as it is. An operator's order rests as long as it likes, and
//! only what became of it is recorded.

use std::time::Duration;

use tokio::time::Instant;

use super::sent::Record;
use super::{Compared, Reconciler};
use crate::engine::live::orders::{is_of, lookup};
use crate::engine::{EngineError, Interrupts};
use crate::{
    Drift, DriftAction, DriftClass, DriftOrder, ExchangeErrorKind, ExchangeOrder, Lookup,
    ModelError, OrderLifecycle, OrderReport, OrderScope, OrderTransition, Side, StorageError,
    TimestampMs, TransitionSource, ms_to_rfc3339, now_utc_ms,
};
use rust_decimal::Decimal;

/// How many orders a comparison names of those that the journal does not
/// hold.
pub(super) const NAMED: usize = 10;

/// An order the journal has as open, and what the exchange has of it.
pub(super) struct Pending {
    /// Its last row in the order journal.
    pub(super) row: OrderTransition,
    /// Whether the run sent it, or a close of the run's position did.
    pub(super) own: bool,
    /// The order as the exchange has it, or `None` where it knows none.
    pub(super) found: Option<ExchangeOrder>,
    /// Whether it has had the time an order may take to reach the books,
    /// and a market order to end.
    pub(super) due: bool,
}

impl Pending {
    fn new(row: OrderTransition, own: bool, found: Option<ExchangeOrder>) -> Self {
        let due = time_left(&row, now_utc_ms()).is_zero();
        Self {
            row,
            own,
            found,
            due,
        }
    }

    /// The order as the exchange has it, once it can fill no more.
    pub(super) fn ended(&self) -> Option<&ExchangeOrder> {
        self.found
            .as_ref()
            .filter(|order| order.status.is_terminal())
    }

    /// Where the journal's rows leave the order.
    pub(super) fn lifecycle(&self) -> Option<OrderLifecycle> {
        let rows = std::slice::from_ref(&self.row);
        OrderLifecycle::resumed(rows, self.row.venue_order_id.as_ref())
            .map(|(lifecycle, _)| lifecycle)
    }

    /// Why the order's rows cannot take what the exchange has of it, where
    /// they cannot: it contradicts them, or itself.
    pub(super) fn refusal(&self) -> Option<ModelError> {
        let report = OrderReport::of(self.found.as_ref()?);
        self.lifecycle()?
            .apply(&report, TransitionSource::Query, now_utc_ms())
            .err()
    }

    /// Whether it is an order of the run's own of which it is not known what
    /// it leaves: the exchange has it, and it can fill more, or what the
    /// exchange has of it cannot be right.
    pub(super) fn holds_up(&self) -> bool {
        self.own && self.found.is_some() && (self.ended().is_none() || self.refusal().is_some())
    }

    /// What the journal has wrong of the order, where it has, but for one
    /// whose execution the run's position is to take. `stands` is the run's
    /// record, where its position has what its other orders executed, and
    /// `last` says whether this is the last one the run asked for.
    pub(super) fn drift(
        &self,
        run: Compared<'_>,
        stands: Option<&Record>,
        last: bool,
    ) -> Option<Drift> {
        let Some(order) = &self.found else {
            return (self.own && self.due && last).then(|| self.never_placed());
        };
        if let Some(refusal) = self.refusal() {
            return Some(self.contradicted(run, order, &refusal));
        }
        if self.ended().is_none() {
            return (self.own && self.due).then(|| self.unsettled(run, order));
        }
        let named = DriftOrder::reported(order);
        let executed = order.executed_qty.unwrap_or(Decimal::ZERO);
        let held_by = stands.filter(|_| self.own && !executed.is_zero());
        let mut detail = format!("{named} is {} at the exchange with ", order.status);
        match executed.is_zero() {
            true => detail.push_str("nothing executed"),
            false => detail.push_str(&format!("{executed} {} executed", run.rules.base_asset)),
        }
        if held_by.is_some() {
            detail.push_str(", as the run's position has it");
        }
        detail.push_str(&format!(", and the order journal had it {}", self.row.to));
        // What it sold is off the position, so nothing else will say so.
        if let Some(record) = held_by
            && order.side == Side::Sell
            && !record.exited_by(order.order_id.as_ref())
        {
            detail.push_str("; the run's closed trades do not hold what it closed");
        }
        Some(Drift {
            class: DriftClass::OrderMissing,
            action: DriftAction::Record,
            order: Some(named),
            detail,
            remedy: None,
        })
    }

    fn never_placed(&self) -> Drift {
        let named = DriftOrder::journaled(&self.row);
        let detail = format!(
            "the exchange knows no {named}, requested at {}: it was never placed",
            ms_to_rfc3339(self.row.recorded_at_ms)
        );
        Drift {
            class: DriftClass::OrderMissing,
            action: DriftAction::Note,
            order: Some(named),
            detail,
            remedy: None,
        }
    }

    fn unsettled(&self, run: Compared<'_>, order: &ExchangeOrder) -> Drift {
        let named = DriftOrder::reported(order);
        let detail = format!(
            "{named} is still {} at the exchange, long after it was sent",
            order.status
        );
        let remedy = format!(
            "wait until it has ended, or cancel it with `monitor cancel-order --symbol {} {} \
             --yes`, and start the run again",
            run.scope.symbol,
            order_flag(order)
        );
        Drift {
            class: DriftClass::OrderUnsettled,
            action: DriftAction::Halt,
            order: Some(named),
            detail,
            remedy: Some(remedy),
        }
    }

    /// An operator's order that is so is none of the run's business.
    fn contradicted(
        &self,
        run: Compared<'_>,
        order: &ExchangeOrder,
        refusal: &ModelError,
    ) -> Drift {
        let remedy = format!(
            "compare the two with `monitor order-history --symbol {} {}`, and start the run \
             again once they agree",
            run.scope.symbol,
            order_flag(order)
        );
        Drift {
            class: DriftClass::OrderUnsettled,
            action: match self.own {
                true => DriftAction::Halt,
                false => DriftAction::Note,
            },
            order: Some(DriftOrder::reported(order)),
            detail: refusal.to_string(),
            remedy: self.own.then_some(remedy),
        }
    }
}

impl Reconciler<'_> {
    /// The orders open at the exchange, of `open`, that the order journal
    /// does not hold: someone trades on the account's market beside what the
    /// journal knows of.
    pub(super) fn unknown_orders(
        &self,
        scope: &OrderScope,
        open: &[ExchangeOrder],
    ) -> Result<Vec<Drift>, StorageError> {
        let symbol = &scope.symbol;
        let mut drifts = Vec::new();
        let mut unnamed = 0;
        for order in open {
            if self.holds(scope, order)? {
                continue;
            }
            if drifts.len() == NAMED {
                unnamed += 1;
                continue;
            }
            let named = DriftOrder::reported(order);
            let flag = order_flag(order);
            drifts.push(Drift {
                class: DriftClass::OrderUnknown,
                action: DriftAction::Halt,
                detail: format!(
                    "{named} is open at the exchange, and the order journal does not hold it"
                ),
                remedy: Some(format!(
                    "cancel it with `monitor cancel-order --symbol {symbol} {flag} --yes`, or \
                     have the journal hold it, as one to leave alone, with `monitor \
                     order-history --symbol {symbol} {flag}`"
                )),
                order: Some(named),
            });
        }
        if unnamed > 0 {
            drifts.push(Drift {
                class: DriftClass::OrderUnknown,
                action: DriftAction::Halt,
                order: None,
                detail: format!(
                    "{unnamed} more orders are open at the exchange that the order journal does \
                     not hold"
                ),
                remedy: Some(format!("`monitor orders --symbol {symbol}` lists them")),
            });
        }
        Ok(drifts)
    }

    /// Whether the order journal holds `order`, or a request that nothing
    /// has answered under its client ID.
    pub(super) fn holds(
        &self,
        scope: &OrderScope,
        order: &ExchangeOrder,
    ) -> Result<bool, StorageError> {
        let Some(client_order_id) = &order.client_order_id else {
            return Ok(false);
        };
        let rows = self
            .journal
            .list_order_transitions(&scope.order(client_order_id))?;
        Ok(OrderLifecycle::resumed(&rows, order.order_id.as_ref()).is_some())
    }

    /// The orders of run `run_id` and of operators that the journal has as
    /// open, each as the exchange has it: one of `open`, the orders open
    /// there, or else as a lookup finds it. Another run's are that run's to
    /// settle. Where the journal has none, nothing is asked.
    pub(super) async fn pending(
        &self,
        scope: &OrderScope,
        run_id: &str,
        open: &[ExchangeOrder],
    ) -> Result<Vec<Pending>, EngineError> {
        let mut pending = Vec::new();
        for row in self.journal.unsettled_orders(scope)? {
            let own = match &row.subject.run_id {
                None => false,
                Some(sender) if sender == run_id => true,
                Some(_) => continue,
            };
            let found = match open.iter().find(|order| is_of(&row, order)) {
                Some(order) => Some(order.clone()),
                None => self.look_up(&row).await?,
            };
            pending.push(Pending::new(row, own, found));
        }
        Ok(pending)
    }

    /// Asks for `pending`, an order of the run's own, until it can fill no
    /// more, or it has had its time: `false` where the operator stopped the
    /// run meanwhile.
    pub(super) async fn settle(
        &self,
        pending: &mut Pending,
        interrupts: &Interrupts,
    ) -> Result<bool, EngineError> {
        // The clock the rows are dated by is read once: from there on the
        // wait is measured by one that nobody sets.
        let deadline = Instant::now() + time_left(&pending.row, now_utc_ms());
        while !pending.due && pending.ended().is_none() {
            if interrupts.sleep(PAUSE).await {
                return Ok(false);
            }
            // Before the lookup, so that the last one is made after it.
            pending.due = Instant::now() >= deadline;
            pending.found = self.look_up(&pending.row).await?;
        }
        Ok(true)
    }

    /// The order `row` is of, as the exchange has it, or `None` where it
    /// knows no such order.
    async fn look_up(&self, row: &OrderTransition) -> Result<Option<ExchangeOrder>, EngineError> {
        match self.venue.trading.query_order(&lookup(row)).await {
            Ok(order) => Ok(Some(order)),
            Err(error) if error.kind() == ExchangeErrorKind::UnknownOrder => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

/// The pause between two reads of what the exchange has of an order, or of
/// what the account holds.
pub(super) const PAUSE: Duration = Duration::from_millis(Lookup::PROPAGATION.pause_ms);

/// How much of the time an order may take to reach the books `row`'s has
/// left at `now_ms`. A row dated after that has all of it: a clock was set
/// back.
fn time_left(row: &OrderTransition, now_ms: TimestampMs) -> Duration {
    let window_ms = Lookup::PROPAGATION.window_ms;
    let age_ms = u64::try_from(now_ms.saturating_sub(row.recorded_at_ms)).unwrap_or(0);
    Duration::from_millis(window_ms.saturating_sub(age_ms))
}

/// The flag by which a command names `order`.
pub(super) fn order_flag(order: &ExchangeOrder) -> String {
    match (&order.order_id, &order.client_order_id) {
        (Some(id), _) => format!("--order-id {id}"),
        (None, Some(id)) => format!("--client-order-id {id}"),
        (None, None) => "--order-id ID".to_string(),
    }
}
