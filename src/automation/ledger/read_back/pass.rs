//! One position read back: see [`super`].

use rust_decimal::Decimal;

use super::roles::{Role, Roles};
use super::stops::{client_id, covering, current, newer, protect, venue_id};
use super::{
    Accounting, Booking, Difference, PositionReaders, Reconciled, Recorded, entries_of, events,
    history, invalid,
};
use crate::automation::ledger::{ExecutionLedger, LedgerError};
use crate::model::execution::{
    Change, CycleRecord, ExecutionScope, ExecutionUnit, Fence, FillRecord, OperationKind,
    OrderEvidence, OrderRecord, Record, Stored,
};
use crate::model::futures::{
    ClientOrderId, CycleAccounting, CycleFills, FuturesFill, FuturesOrder, HistoryRead,
    PositionSnapshot, StopLookup, StopOrder,
};
use crate::model::{PositionSide, Side};

/// What a pass read of the position before it looks at its cycle.
struct Seen<'s> {
    snapshot: &'s PositionSnapshot,
    /// The open orders recorded under no client ID of the store's.
    unrecorded: &'s [&'s FuturesOrder],
    /// The open stops the store recorded, and the ones it did not.
    ours: &'s [&'s StopOrder],
    others: &'s [&'s StopOrder],
    /// Those of the store's whose listing is no older than what the store
    /// holds of them: the ones a position may be covered by.
    fresh: &'s [&'s StopOrder],
}

/// What a snapshot shows held, counted in a cycle's own direction: above
/// nothing on its side, below on the other.
fn signed(side: PositionSide, snapshot: &PositionSnapshot) -> Decimal {
    match snapshot.exposure {
        Some(exposure) if exposure.side == side => exposure.size.value(),
        Some(exposure) => -exposure.size.value(),
        None => Decimal::ZERO,
    }
}

const fn opening(side: PositionSide) -> Side {
    match side {
        PositionSide::Long => Side::Buy,
        PositionSide::Short => Side::Sell,
    }
}

impl ExecutionLedger<'_> {
    /// The order the store holds recorded under `client_id`.
    fn recorded(
        &self,
        scope: &ExecutionScope,
        client_id: Option<&str>,
    ) -> Result<Option<Stored<OrderRecord>>, LedgerError> {
        match client_id {
            Some(id) => Ok(self.store.order(scope, id)?),
            None => Ok(None),
        }
    }

    /// Reads the position `fence` is the lease of back from its venue, and
    /// records what the venue holds of it, in one write. `scope` is the
    /// profile's on that position. **It sends and cancels nothing.**
    ///
    /// Where the store holds no open cycle on the position, the pass says
    /// what the account holds there all the same: a position no cycle is
    /// of, or a stop of the store's left open, holds entries back.
    ///
    /// A cycle is closed, and its protection judged, on what `venue`
    /// answers: readers that hand on an answer another was given a moment
    /// ago, as a venue's monitoring reads may, give a snapshot older than
    /// it says, which the fills then contradict.
    pub async fn read_back(
        &self,
        fence: &Fence,
        scope: &ExecutionScope,
        venue: PositionReaders<'_>,
    ) -> Result<Reconciled, LedgerError> {
        let key = &fence.key;
        if !scope.covers(key) {
            return Err(invalid("the scope is not of the position that is read"));
        }
        let mut told = Reconciled::nothing(self.clock.now_ms());
        if self.unsettled(key)? {
            told.differences.push(Difference::UnsettledIntent);
            return Ok(told);
        }
        let instrument = key.instrument();
        let open = self.store.open_cycle(key)?;
        let snapshot = venue.account.position(instrument).await?;
        let open_orders = venue.orders.open_orders(instrument).await?;
        let stops = venue.protection.stops(instrument).await?;
        told.held = snapshot
            .exposure
            .filter(|exposure| !exposure.size.is_zero());
        told.snapshot = Some(snapshot.clone());
        (told.open_orders, told.open_stops) = (open_orders.len(), stops.len());
        let mut unrecorded = Vec::new();
        for order in &open_orders {
            if self.recorded(scope, order.client_id.as_deref())?.is_none() {
                unrecorded.push(order);
            }
        }
        told.unowned_orders = unrecorded.len();
        let (mut ours, mut others, mut fresh) = (Vec::new(), Vec::new(), Vec::new());
        for stop in &stops {
            let Some(held) = self.recorded(scope, client_id(stop))? else {
                others.push(stop);
                continue;
            };
            ours.push(stop);
            // A listing older than what the store holds of a stop is no
            // news of it: the stop it shows waiting may have ended since.
            if current(held.record.evidence(), stop) {
                fresh.push(stop);
            }
        }
        told.unowned_stops = others.len();
        let Some(open) = open else {
            if told.held.is_some() {
                told.differences.push(Difference::UnownedPosition);
                // Shown, and nothing more: a position no cycle is of has
                // no protection of the store's to judge.
                told.stop = covering(&others, &snapshot).cloned();
            }
            if !ours.is_empty() {
                told.differences.push(Difference::StopLeftOpen);
            }
            return Ok(told);
        };
        let seen = Seen {
            snapshot: &snapshot,
            unrecorded: &unrecorded,
            ours: &ours,
            others: &others,
            fresh: &fresh,
        };
        self.read_cycle(fence, scope, venue, open, seen, told).await
    }

    /// The rest of a pass over an open cycle: its stops that are not among
    /// the open ones, its history, and the one write.
    async fn read_cycle(
        &self,
        fence: &Fence,
        scope: &ExecutionScope,
        venue: PositionReaders<'_>,
        open: Stored<CycleRecord>,
        seen: Seen<'_>,
        mut told: Reconciled,
    ) -> Result<Reconciled, LedgerError> {
        let Seen {
            snapshot,
            unrecorded,
            ours,
            others,
            fresh,
        } = seen;
        let now_ms = self.clock.now_ms();
        let cycle = open.record.cycle();
        let (id, side) = (cycle.id(), cycle.side());
        let instrument = cycle.key().instrument();
        told.cycle = Some(id);
        let (stored, mut entries) = self.held_of(id)?;
        let first = CycleFills::walk(side, &stored)?
            .taken
            .first()
            .copied()
            .cloned()
            .ok_or_else(|| {
                invalid(format!(
                    "cycle {} has no fill, and a cycle is opened by its entry's first",
                    id.get()
                ))
            })?;
        let capabilities = venue.orders.capabilities();
        let (window, whole) = history(
            cycle.opened_at_ms().min(first.time_ms),
            now_ms,
            capabilities.history_kept_ms,
        )?;

        // What became of each stop of the cycle's that had not ended, and
        // whose order every fill of the cycle's operations is.
        let mut roles = Roles::default();
        let mut reports: Vec<(Stored<OrderRecord>, StopOrder)> = Vec::new();
        for operation in self.store.cycle_operations(id)? {
            for order in self.store.orders(operation.record.id())? {
                let ended = order.record.evidence().is_some_and(OrderEvidence::is_final);
                if operation.record.kind() != OperationKind::Stop || ended {
                    roles.learn(&operation.record, &order.record, None);
                    continue;
                }
                let sent_as = order.record.client_order_id();
                let among = ours.iter().find(|stop| client_id(stop) == Some(sent_as));
                let found = match (among, ClientOrderId::parse_ours(sent_as)) {
                    (Some(stop), _) => Some((**stop).clone()),
                    (None, Some(sent_as)) => {
                        match venue.protection.stop_sent_as(instrument, &sent_as).await? {
                            StopLookup::Found(stop) => Some(*stop),
                            StopLookup::NotFound { .. } => None,
                        }
                    }
                    (None, None) => None,
                };
                // A report older than the store's own is no news: it neither
                // replaces the record, nor says which order the stop became.
                let found = found.filter(|stop| newer(order.record.evidence(), stop));
                roles.learn(&operation.record, &order.record, found.as_ref());
                if let Some(stop) = found {
                    reports.push((order, stop));
                }
            }
        }
        // The order a stop of the cycle's became is the cycle's own, under
        // whatever client ID its venue gave it.
        told.unowned_orders = unrecorded
            .iter()
            .filter(|order| !roles.knows(&order.venue_order_id))
            .count();
        let read = venue.orders.fills(instrument, window).await?;
        let forced = venue.orders.forced_orders(instrument, window).await?;
        let booked = entries_of(venue.orders.ledger(instrument, window).await?);

        // Everything is read: from here on the write is put together.
        let mut unit = ExecutionUnit::at(now_ms).under(fence.clone());
        let mut recorded = Recorded::default();
        for (order, stop) in reports {
            // A stop whose answer was lost is first known by this read: its
            // record takes the venue's name for it with the report.
            let named = match (order.record.venue_order_id(), venue_id(&stop)) {
                (None, Some(id)) => order.record.acknowledged(id)?,
                _ => order.record.clone(),
            };
            let next = named.reported(OrderEvidence::Stop(Box::new(stop)))?;
            unit.changes
                .push(Change::replace(Record::Order(next), order.revision));
            recorded.orders += 1;
        }
        // The cycle's fills: the store's, and those read that it lacks,
        // from its first until the position is back at nothing.
        let mut merged = stored.clone();
        for fill in read {
            let before = CycleFills::order_of(&fill) < CycleFills::order_of(&first);
            let known = merged.iter().any(|held| held.trade_id == fill.trade_id);
            if !before && !known {
                merged.push(fill.told_by(&forced));
            }
        }
        let walked = CycleFills::walk(side, &merged)?;
        for fill in &walked.taken {
            if stored.iter().any(|held| held.trade_id == fill.trade_id) {
                continue;
            }
            let (operation, role) = roles.of(fill);
            let record = FillRecord::new(scope.clone(), (*fill).clone(), operation, Some(id))?;
            unit.changes.push(Change::new(Record::Fill(record)));
            recorded.fills += 1;
            let closing = walked
                .last
                .is_some_and(|last| last.trade_id == fill.trade_id);
            if role == Role::Operator && !closing {
                let word = if fill.side == opening(side) {
                    Difference::ManualIncrease
                } else {
                    Difference::ManualReduction
                };
                if !told.differences.contains(&word) {
                    told.differences.push(word);
                }
                let event = events::changed(scope, cycle, fill, word, now_ms);
                unit.changes.push(Change::new(Record::Event(event)));
            }
        }
        let settle_ms = capabilities.ledger_settle_ms;
        let of = Booking {
            scope,
            cycle: id,
            fills: &walked,
            settle_ms,
        };
        recorded.ledger = self.book(&mut unit, &of, &mut entries, booked)?;
        told.recorded = recorded;

        let mut next = cycle.clone();
        let held_side = snapshot.side();
        let agree = walked.after == signed(side, snapshot);
        if !agree {
            // The snapshot is older than the fills, or the fills are: the
            // cycle stays as it is until they agree.
            told.differences.push(Difference::PositionMismatch);
        } else if let Some(last) = walked.last {
            if held_side == Some(side) {
                // Its fills ended it, and a position of its side is held
                // again: no snapshot shows the cycle's own gone, so it is
                // closed by none.
                told.differences.push(Difference::UnownedPosition);
            } else {
                let reason = roles.of(last).1.close_reason();
                next.close(snapshot, reason)?;
                told.closed = Some(reason);
                if held_side.is_some() {
                    // Sold or bought through flat: what is left is no
                    // cycle's, and is shown with the stop that covers it,
                    // as a position no cycle is of is.
                    told.differences.push(Difference::UnownedPosition);
                    told.stop = covering(others, snapshot).cloned();
                }
                if !ours.is_empty() {
                    told.differences.push(Difference::StopLeftOpen);
                }
            }
        }
        if agree && walked.last.is_none() && held_side == Some(side) {
            // Held, and the snapshot and the fills agree on how much: its
            // protection is judged on the stops read back with it. Where
            // they differ, one of them is the older, and nothing is judged
            // on a snapshot the fills contradict: a stop for a quantity
            // covers one size and not the other.
            let (coverage, stop) = protect(&mut next, fresh, others, snapshot)?;
            told.coverage = Some(coverage);
            told.stop = stop.cloned();
        }
        let taken: Vec<FuturesFill> = walked.taken.iter().map(|fill| (*fill).clone()).collect();
        let read = HistoryRead {
            window,
            at_ms: now_ms,
            whole,
        };
        let made = CycleAccounting::derive(
            instrument,
            side,
            &taken,
            &entries,
            next.close_reason().is_some(),
            Some(&read),
            settle_ms,
        )?;
        next.set_pnl(made.pnl.clone())?;
        told.accounting = Some(Accounting::of(&made));
        told.protection = Some(next.protection());
        // What the write makes true is told in it: a close, a protection
        // that moved while the cycle is held, and a figure that is final.
        let mut tells = Vec::new();
        if let Some(reason) = told.closed {
            tells.push(events::closed(scope, &next, reason, now_ms));
        } else if next.protection() != cycle.protection() {
            let (from, to) = (cycle.protection(), next.protection());
            tells.push(events::protection(scope, cycle, from, to, now_ms));
        }
        if events::becomes_final(cycle.pnl(), &made.pnl) {
            tells.push(events::settled(scope, cycle, &made.pnl, now_ms));
        }
        if &next != cycle {
            unit.changes.push(Change::replace(
                Record::Cycle(open.record.with_cycle(next)?),
                open.revision,
            ));
            let tells = tells.into_iter().map(Record::Event).map(Change::new);
            unit.changes.extend(tells);
        }
        if !unit.changes.is_empty() {
            self.apply(&unit)?;
        }
        Ok(told)
    }
}
