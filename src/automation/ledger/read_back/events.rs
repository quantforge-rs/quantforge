//! What a reading tells the outbox, each event written in the unit that
//! makes it true: a fill by hand that a cycle keeps, a held cycle's
//! protection that moved, a cycle that closed, and what it made once
//! that is final. An amount is the exact text its record holds, and a
//! figure nobody knows is left out, never written as nothing.

use super::Difference;
use crate::model::TimestampMs;
use crate::model::execution::{EventKey, EventKind, ExecutionScope, OutboxEvent};
use crate::model::futures::{
    AccountingStatus, CloseReason, FuturesFill, PositionCycle, ProtectionState, RealizedPnl,
};

fn of(
    scope: &ExecutionScope,
    cycle: &PositionCycle,
    key: EventKey,
    kind: EventKind,
    at_ms: TimestampMs,
) -> OutboxEvent {
    OutboxEvent::pending(scope.clone(), key, kind, at_ms)
        .on(cycle.key().instrument())
        .of_cycle(cycle.id())
}

/// `event`, with what `pnl` states: its settlement asset, and each figure
/// that is known.
fn with_pnl(event: OutboxEvent, pnl: &RealizedPnl) -> OutboxEvent {
    let figures = [
        ("gross", pnl.gross()),
        ("fees", pnl.fees()),
        ("funding", pnl.funding()),
        ("net", pnl.net()),
    ];
    figures.into_iter().fold(
        event
            .with("settle", pnl.settle())
            .with("accounting", pnl.status().as_str()),
        |event, (name, figure)| match figure {
            Some(figure) => event.with(name, figure.amount.amount()),
            None => event,
        },
    )
}

/// A fill of no order of the store's that `cycle` keeps: `change` is
/// [`Difference::ManualIncrease`] or [`Difference::ManualReduction`]. It
/// is told once, with the fill's own record, by the venue's ID for its
/// trade.
pub(super) fn changed(
    scope: &ExecutionScope,
    cycle: &PositionCycle,
    fill: &FuturesFill,
    change: Difference,
    at_ms: TimestampMs,
) -> OutboxEvent {
    let key = EventKey::of_trade(&fill.instrument, fill.trade_id.as_str(), change.as_str());
    of(scope, cycle, key, EventKind::PositionChanged, at_ms)
        .with("change", change.as_str())
        .with("trade_id", fill.trade_id.as_str())
        .with("side", fill.side.as_str())
        .with("quantity", fill.quantity.value())
        .with("unit", fill.quantity.unit())
        .with("price", fill.price)
        .with("time_ms", fill.time_ms)
}

/// A held cycle's protection moved from `from` to `to` on the stops read
/// back with its position.
pub(super) fn protection(
    scope: &ExecutionScope,
    cycle: &PositionCycle,
    from: ProtectionState,
    to: ProtectionState,
    at_ms: TimestampMs,
) -> OutboxEvent {
    // A cycle can come to the same state again, so the reading's time
    // tells one move from the next.
    let word = format!("protection/{}/{at_ms}", to.as_str());
    let key = EventKey::of_cycle(cycle.id(), &word);
    of(scope, cycle, key, EventKind::ProtectionChanged, at_ms)
        .with("from", from.as_str())
        .with("to", to.as_str())
}

/// `cycle` closed for `reason`, with what it made as far as that is
/// known: a cycle closes once.
pub(super) fn closed(
    scope: &ExecutionScope,
    cycle: &PositionCycle,
    reason: CloseReason,
    at_ms: TimestampMs,
) -> OutboxEvent {
    let key = EventKey::of_cycle(cycle.id(), "closed");
    let event = of(scope, cycle, key, EventKind::CycleClosed, at_ms)
        .with("reason", reason)
        .with("side", cycle.side().as_str());
    let event = match cycle.closed_at_ms() {
        Some(closed_at_ms) => event.with("closed_at_ms", closed_at_ms),
        None => event,
    };
    match cycle.pnl() {
        Some(pnl) => with_pnl(event, pnl),
        None => event,
    }
}

/// What `cycle` made is final: told once, since a final figure is never
/// replaced.
pub(super) fn settled(
    scope: &ExecutionScope,
    cycle: &PositionCycle,
    pnl: &RealizedPnl,
    at_ms: TimestampMs,
) -> OutboxEvent {
    let key = EventKey::of_cycle(cycle.id(), "accounting_final");
    let event = of(scope, cycle, key, EventKind::AccountingFinal, at_ms);
    with_pnl(event, pnl)
}

/// Whether a write that takes a cycle's PnL from `was` to `made` is the
/// one that makes it final.
pub(super) fn becomes_final(was: Option<&RealizedPnl>, made: &RealizedPnl) -> bool {
    made.status() == AccountingStatus::Final
        && was.is_none_or(|was| was.status() != AccountingStatus::Final)
}
