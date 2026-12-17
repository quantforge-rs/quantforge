//! A replacement's writes: each one unit, holding the operation as it
//! moves, the new order's record, and the event that tells of the move.

use super::super::{ExecutionLedger, LedgerError};
use crate::model::execution::{
    Change, EventKey, EventKind, ExecutionUnit, OperationRecord, OrderRecord, OrderRef,
    OrderRefusal, OutboxEvent, Record, Replacement, SpotReplaceState, Stored,
};
use crate::model::{ExchangeOrder, ModelError};

/// What a replacement places, recorded before any request.
pub(super) enum NewLeg<'a> {
    /// A new order, under this client ID.
    Order(&'a str),
    /// Nothing: the original's fills meet the change, and what is left of
    /// it is cancelled. The original is named in the new order's place: it
    /// stands, reduced to its fills.
    CancelOnly,
}

/// What became of the new order, as its record keeps it.
enum Leg<'a> {
    /// Placed, as the venue reported it.
    Placed(&'a ExchangeOrder),
    /// Not placed: refused, or never sent.
    Refused(&'a str, &'a str),
    /// Sent, with no answer that says what became of it.
    Unknown,
    /// Nothing to write.
    Unchanged,
}

fn invalid(reason: impl Into<String>) -> LedgerError {
    LedgerError::Model(ModelError::InvalidRecord {
        record: "ledger write",
        reason: reason.into(),
    })
}

/// The replacement the operation carries.
fn replacement_of(operation: &Stored<OperationRecord>) -> Result<&Replacement, LedgerError> {
    operation.record.replacement().ok_or_else(|| {
        invalid(format!(
            "operation {} is no replacement",
            operation.record.id()
        ))
    })
}

impl ExecutionLedger<'_> {
    /// Records what the replacement places, before any request for it: the
    /// operation names it, and a new order is recorded under its client ID
    /// with the event that tells of it.
    pub(super) fn record_leg(
        &self,
        operation: &Stored<OperationRecord>,
        leg: NewLeg<'_>,
    ) -> Result<Stored<OperationRecord>, LedgerError> {
        let now_ms = self.clock.now_ms();
        let held = &operation.record;
        let replacement = replacement_of(operation)?;
        let named = match leg {
            NewLeg::Order(id) => OrderRef::new(Some(id.to_string()), None)?,
            NewLeg::CancelOnly => replacement.original().clone(),
        };
        let next = held.with_replacement(replacement.replaced_by(named))?;
        let mut unit = ExecutionUnit::at(now_ms).with(Change::replace(
            Record::Operation(next.clone()),
            operation.revision,
        ));
        if let NewLeg::Order(id) = leg {
            let order = OrderRecord::recorded(
                held.scope().clone(),
                held.id(),
                id,
                held.instrument().clone(),
                now_ms,
            )?;
            let event = OutboxEvent::pending(
                held.scope().clone(),
                EventKey::of_operation(held.id(), "submitted"),
                EventKind::OrderSubmitted,
                now_ms,
            )
            .on(held.instrument())
            .of_operation(held.id())
            .with("client_order_id", id)
            .with("replaces", replacement.original().to_string());
            unit = unit
                .with(Change::new(Record::Order(order)))
                .with(Change::new(Record::Event(event)));
        }
        self.apply(&unit)?;
        Ok(Stored {
            record: next,
            revision: operation.revision + 1,
        })
    }

    /// The replacement of unknown outcome: some request of it ended with no
    /// answer. Its new order is recorded as that too.
    pub(super) fn mark_unknown(
        &self,
        operation: &Stored<OperationRecord>,
    ) -> Result<Stored<OperationRecord>, LedgerError> {
        self.move_to(
            operation,
            SpotReplaceState::OutcomeUnknown,
            Leg::Unknown,
            None,
        )
    }

    /// Both halves took effect: the original cancelled, and `placed`, where
    /// the change placed an order, resting in its stead.
    pub(super) fn accept(
        &self,
        operation: &Stored<OperationRecord>,
        placed: Option<&ExchangeOrder>,
    ) -> Result<Stored<OperationRecord>, LedgerError> {
        let leg = placed.map_or(Leg::Unchanged, Leg::Placed);
        self.move_to(operation, SpotReplaceState::Accepted, leg, None)
    }

    /// The change was met by the original's fills: what was left of it was
    /// cancelled, and the new order, where one was recorded, was never sent.
    pub(super) fn accept_filled(
        &self,
        operation: &Stored<OperationRecord>,
    ) -> Result<Stored<OperationRecord>, LedgerError> {
        let leg = Leg::Refused(
            "not_sent",
            "the order's fills met the new quantity, so nothing was placed",
        );
        self.move_to(operation, SpotReplaceState::Accepted, leg, None)
    }

    /// The cancel took effect and the new order did not: refused as `kind`,
    /// or never sent, as `note` says.
    pub(super) fn partially_applied(
        &self,
        operation: &Stored<OperationRecord>,
        kind: &str,
        note: &str,
    ) -> Result<Stored<OperationRecord>, LedgerError> {
        let leg = Leg::Refused(kind, note);
        self.move_to(
            operation,
            SpotReplaceState::PartiallyApplied,
            leg,
            Some(note),
        )
    }

    /// The new order took effect and the cancel did not.
    pub(super) fn partially_applied_with(
        &self,
        operation: &Stored<OperationRecord>,
        placed: &ExchangeOrder,
        note: &str,
    ) -> Result<Stored<OperationRecord>, LedgerError> {
        let leg = Leg::Placed(placed);
        self.move_to(
            operation,
            SpotReplaceState::PartiallyApplied,
            leg,
            Some(note),
        )
    }

    /// Neither half took effect.
    pub(super) fn reject(
        &self,
        operation: &Stored<OperationRecord>,
        kind: &str,
        note: &str,
    ) -> Result<Stored<OperationRecord>, LedgerError> {
        let leg = Leg::Refused(kind, note);
        self.move_to(operation, SpotReplaceState::Rejected, leg, Some(note))
    }

    /// Moves the operation to `to` with what became of its new order, in
    /// one unit with the event that tells of it. A move to where it already
    /// stands writes nothing.
    fn move_to(
        &self,
        operation: &Stored<OperationRecord>,
        to: SpotReplaceState,
        leg: Leg<'_>,
        note: Option<&str>,
    ) -> Result<Stored<OperationRecord>, LedgerError> {
        let held = &operation.record;
        let replacement = replacement_of(operation)?;
        if replacement.state() == to {
            return Ok(operation.clone());
        }
        let now_ms = self.clock.now_ms();
        let mut next = replacement.moved_to(to)?;
        let mut unit = ExecutionUnit::at(now_ms);
        // The new order's record, where the change recorded one.
        let ordered = next
            .replacement()
            .filter(|named| *named != next.original())
            .and_then(OrderRef::client_order_id)
            .map(str::to_string);
        if let Some(id) = ordered {
            let order = self.store.order(held.scope(), &id)?.ok_or_else(|| {
                invalid(format!(
                    "no order was recorded as {id}, and an order is recorded before it is sent"
                ))
            })?;
            let changed = match leg {
                Leg::Placed(placed) => {
                    let venue = placed.order_id.clone().ok_or_else(|| {
                        invalid(format!("the venue reported order {id} with no order id"))
                    })?;
                    next = next.replaced_by(OrderRef::new(Some(id.clone()), Some(venue.clone()))?);
                    Some(order.record.acknowledged(venue.as_str())?)
                }
                Leg::Refused(kind, message) => Some(order.record.refused(OrderRefusal {
                    kind: kind.to_string(),
                    message: message.to_string(),
                })?),
                Leg::Unknown => Some(order.record.unknown()?),
                Leg::Unchanged => None,
            };
            if let Some(changed) = changed.filter(|changed| *changed != order.record) {
                unit = unit.with(Change::replace(Record::Order(changed), order.revision));
            }
        }
        let record = held.with_replacement(next.clone())?;
        let (word, kind) = match to {
            SpotReplaceState::OutcomeUnknown => ("unknown", EventKind::OutcomeUnknown),
            _ => ("settled", EventKind::OrderSettled),
        };
        let mut event = OutboxEvent::pending(
            held.scope().clone(),
            EventKey::of_operation(held.id(), word),
            kind,
            now_ms,
        )
        .on(held.instrument())
        .of_operation(held.id())
        .with("replacement_state", to)
        .with("replaces", next.original().to_string());
        if let Some(named) = next.replacement() {
            event = event.with("replaced_by", named.to_string());
        }
        if let Some(note) = note {
            event = event.with("note", note);
        }
        unit = unit
            .with(Change::replace(
                Record::Operation(record.clone()),
                operation.revision,
            ))
            .with(Change::new(Record::Event(event)));
        self.apply(&unit)?;
        Ok(Stored {
            record,
            revision: operation.revision + 1,
        })
    }
}
