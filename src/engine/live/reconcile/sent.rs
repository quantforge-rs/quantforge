//! The orders a run sent, as its journal and the exchange have them
//! ([`Record`]): the order journal's rows, what the exchange has of the
//! orders the journal has as open, and the run's order events, which go back
//! to before the order journal and carry the fills.

use std::collections::HashSet;

use rust_decimal::Decimal;

use super::orders::Pending;
use crate::engine::live::submit::fills_of;
use crate::{
    AccountTrade, ClosedTrade, DriftOrder, ExchangeOrder, Fill, OrderTransition, Side, SymbolRules,
    TimestampMs, VenueOrderId,
};

/// An order of the run that executed something.
#[derive(Clone, Debug)]
pub(super) struct Own {
    pub(super) client_order_id: Option<String>,
    pub(super) venue_order_id: Option<VenueOrderId>,
    pub(super) side: Side,
    /// How much it executed in all, in the base asset.
    pub(super) executed: Decimal,
    /// When its request was recorded, where the order journal holds it.
    pub(super) requested_at_ms: Option<TimestampMs>,
    /// The order as the exchange has it, where the journal had it as open.
    pub(super) report: Option<ExchangeOrder>,
    /// Its order event, with its fills where one has them.
    pub(super) event: Option<ExchangeOrder>,
    /// Whether an event of it was recorded without them, as where the
    /// position it entered took all that it executed.
    pub(super) unread: bool,
    /// The last row the order journal has under the exchange's ID for it.
    row: Option<OrderTransition>,
}

/// What a run's journal holds of the orders it sent.
pub(super) struct Record {
    /// The ones that executed something, the oldest first.
    pub(super) own: Vec<Own>,
    closed: Vec<ClosedTrade>,
}

impl Own {
    fn journaled(row: &OrderTransition, requested_at_ms: TimestampMs) -> Self {
        Self {
            client_order_id: Some(row.subject.client_order_id.clone()),
            venue_order_id: row.venue_order_id.clone(),
            side: row.subject.side,
            executed: row.executed_qty,
            requested_at_ms: Some(requested_at_ms),
            report: None,
            event: None,
            unread: false,
            row: Some(row.clone()),
        }
    }

    fn reported(order: &ExchangeOrder, pending: &OrderTransition) -> Self {
        Self {
            client_order_id: Some(pending.subject.client_order_id.clone()),
            venue_order_id: order.order_id.clone(),
            side: pending.subject.side,
            executed: order.executed_qty.unwrap_or(Decimal::ZERO),
            requested_at_ms: Some(pending.recorded_at_ms),
            report: Some(order.clone()),
            event: None,
            unread: false,
            row: None,
        }
    }

    fn recorded(event: ExchangeOrder) -> Self {
        Self {
            client_order_id: event.client_order_id.clone(),
            venue_order_id: event.order_id.clone(),
            side: event.side,
            executed: event.executed_qty.unwrap_or(Decimal::ZERO),
            requested_at_ms: None,
            report: None,
            unread: event.fills.is_none(),
            event: Some(event),
            row: None,
        }
    }

    /// Whether it is the order `pending` is of.
    pub(super) fn is_of(&self, pending: &Pending) -> bool {
        self.report.is_some()
            && self.client_order_id.as_ref() == Some(&pending.row.subject.client_order_id)
    }

    /// Whether `event` is of this order: by the exchange's ID for it, or by
    /// its client ID where one of the two lacks the other.
    fn has(&self, event: &ExchangeOrder) -> bool {
        match (&self.venue_order_id, &event.order_id) {
            (Some(ours), Some(theirs)) => ours == theirs,
            _ => self.client_order_id.is_some() && self.client_order_id == event.client_order_id,
        }
    }

    /// Takes `event`, unless it holds one that says as much.
    fn take(&mut self, event: ExchangeOrder) {
        let fills = |order: &ExchangeOrder| order.fills.is_some();
        self.unread |= !fills(&event);
        if self
            .event
            .as_ref()
            .is_none_or(|held| !fills(held) && fills(&event))
        {
            self.event = Some(event);
        }
    }

    /// The order's fills: its event's, or else those of `trades`, the
    /// account's, where they add up to all it executed.
    fn fills(&self, trades: &[AccountTrade]) -> Option<Vec<Fill>> {
        let recorded = self.event.as_ref().and_then(|event| event.fills.clone());
        recorded.or_else(|| {
            let id = self.venue_order_id.as_ref()?;
            let ours = trades.iter().filter(|trade| trade.order_id == *id);
            fills_of(self.executed, ours.cloned().collect())
        })
    }

    /// What it left of `rules`' base asset once a fee paid in that came off
    /// it, where its fills are known.
    pub(super) fn net(&self, trades: &[AccountTrade], rules: &SymbolRules) -> Option<Decimal> {
        self.with_fills(trades)?
            .net_base_qty_after_base_fees(&rules.base_asset)
    }

    /// The order as its event has it, or the exchange, or else the order
    /// journal, with its fills where those are known.
    pub(super) fn with_fills(&self, trades: &[AccountTrade]) -> Option<ExchangeOrder> {
        let fills = Some(self.fills(trades)?);
        let told = self.event.as_ref().or(self.report.as_ref()).cloned();
        let order = told.or_else(|| self.row.as_ref().map(as_journaled))?;
        Some(ExchangeOrder { fills, ..order })
    }

    pub(super) fn named(&self) -> DriftOrder {
        let reported = self.report.as_ref().or(self.event.as_ref());
        DriftOrder {
            client_order_id: self.client_order_id.clone(),
            venue_order_id: self.venue_order_id.clone(),
            side: self.side,
            status: reported.map(|order| order.status),
            executed_qty: Some(self.executed),
        }
    }
}

impl Record {
    /// What the journal of run `run_id` holds of its orders: `rows` of the
    /// order journal, the oldest first, `pending`, the orders among them
    /// that it has as open, and the run's newest order `events` and `closed`
    /// trades, each the newest first.
    pub(super) fn of(
        run_id: &str,
        rows: &[OrderTransition],
        pending: &[Pending],
        events: Vec<ExchangeOrder>,
        closed: Vec<ClosedTrade>,
    ) -> Self {
        let rows: Vec<&OrderTransition> = rows
            .iter()
            .filter(|row| row.subject.run_id.as_deref() == Some(run_id))
            .collect();
        // Each with the place of its request, by which they are in the order
        // the run asked for them: 0 for one asked for before any of the rows.
        let mut own: Vec<(usize, Own)> = Vec::new();
        for (at, row) in rows.iter().enumerate() {
            let Some(id) = &row.venue_order_id else {
                continue;
            };
            let held = own
                .iter_mut()
                .find(|(_, held)| held.venue_order_id.as_ref() == Some(id));
            if let Some((_, held)) = held {
                held.executed = held.executed.max(row.executed_qty);
                held.row = Some(OrderTransition::clone(row));
                continue;
            }
            let asked = rows[..at].iter().rposition(|asked| {
                asked.venue_order_id.is_none()
                    && asked.subject.client_order_id == row.subject.client_order_id
            });
            let asked = asked.unwrap_or(at);
            own.push((asked + 1, Own::journaled(row, rows[asked].recorded_at_ms)));
        }
        for order in pending.iter().filter(|order| order.own) {
            let Some(report) = order.ended() else {
                continue;
            };
            let held = own.iter_mut().find(|(_, held)| {
                held.venue_order_id.is_some() && held.venue_order_id == report.order_id
            });
            let now = Own::reported(report, &order.row);
            match held {
                Some((_, held)) => {
                    held.executed = held.executed.max(now.executed);
                    held.report = now.report;
                }
                None => {
                    let key = order.row.key();
                    let at = rows.iter().position(|row| row.key() == key);
                    own.push((at.map_or(0, |at| at + 1), now));
                }
            }
        }
        own.sort_by_key(|(at, _)| *at);
        let mut own: Vec<Own> = own.into_iter().map(|(_, own)| own).collect();

        // An event whose order has no row is older than all of them.
        let mut older: Vec<Own> = Vec::new();
        for event in events.into_iter().rev() {
            let held = own.iter_mut().chain(&mut older).find(|own| own.has(&event));
            match held {
                Some(own) => own.take(event),
                None => older.push(Own::recorded(event)),
            }
        }
        older.append(&mut own);
        older.retain(|own| own.executed > Decimal::ZERO);
        Self { own: older, closed }
    }

    /// The IDs the exchange gave the orders this record, `rows` and
    /// `pending` are of.
    pub(super) fn venue_ids<'r>(
        &'r self,
        rows: &'r [OrderTransition],
        pending: &'r [Pending],
    ) -> HashSet<&'r VenueOrderId> {
        let own = self.own.iter().map(|own| own.venue_order_id.as_ref());
        let journaled = rows.iter().map(|row| row.venue_order_id.as_ref());
        let found = pending
            .iter()
            .map(|order| order.found.as_ref()?.order_id.as_ref());
        own.chain(journaled).chain(found).flatten().collect()
    }

    /// Whether a closed trade of the run was entered by the order the
    /// exchange calls `id`.
    pub(super) fn entered_by(&self, id: Option<&VenueOrderId>) -> bool {
        id.is_some()
            && self
                .closed
                .iter()
                .any(|trade| trade.entry_order_id.as_ref() == id)
    }

    /// Whether a closed trade of the run was closed by the order the
    /// exchange calls `id`.
    pub(super) fn exited_by(&self, id: Option<&VenueOrderId>) -> bool {
        id.is_some()
            && self
                .closed
                .iter()
                .any(|trade| trade.exit_order_id.as_ref() == id)
    }
}

/// The order `row` is of, as far as the order journal has it.
fn as_journaled(row: &OrderTransition) -> ExchangeOrder {
    ExchangeOrder {
        symbol: row.subject.symbol.clone(),
        side: row.subject.side,
        order_type: row.subject.order_type.clone(),
        status: row.to,
        order_id: row.venue_order_id.clone(),
        client_order_id: Some(row.subject.client_order_id.clone()),
        requested_qty: None,
        requested_quote_qty: None,
        executed_qty: Some(row.executed_qty),
        cumulative_quote_qty: row.cumulative_quote_qty,
        avg_price: row.average_price,
        transact_time_ms: row.venue_time_ms,
        fills: None,
        raw: serde_json::Value::Null,
    }
}
