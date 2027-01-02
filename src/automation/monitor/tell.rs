//! What a monitor tells the outbox of its own: what it heard on the
//! stream that no write of the ledger's states, and what two readings in a
//! row found out of step. What a reading itself made true, a cycle closed
//! or a fill by hand kept, is told by the reading, in its own write
//! ([`ExecutionLedger::read_back`]).
//!
//! An event is told once under its key, and a monitor that could not tell
//! one goes on: a notification lost is no reason to stop reading an
//! account.
//!
//! [`ExecutionLedger::read_back`]: crate::automation::ExecutionLedger::read_back

use tracing::warn;

use super::Monitor;
use crate::automation::ledger::Reconciled;
use crate::model::execution::{
    Change, Commit, EventKey, EventKind, ExecutionScope, ExecutionUnit, OutboxEvent, Record,
};
use crate::model::futures::{
    EventMeta, MarginCall, ProfileId, SettingsUpdate, StreamHealth, StreamLoss,
};
use crate::model::{InstrumentId, TimestampMs};

/// What names the account as a whole in an event's key, where an event is
/// of no one instrument.
const ACCOUNT: &str = "account";

/// The time an event of the stream is known by: its venue's, where the
/// venue states one, so that the same event come twice is told once.
const fn heard_at(meta: &EventMeta) -> TimestampMs {
    match meta.venue_time_ms {
        Some(venue_time_ms) => venue_time_ms,
        None => meta.received_at_ms,
    }
}

/// The profile's stream was lost at `at_ms`: `health` is the stream's
/// own word on why.
pub(super) fn stream_lost(
    scope: &ExecutionScope,
    profile: &ProfileId,
    at_ms: TimestampMs,
    health: &StreamHealth,
) -> OutboxEvent {
    let key = EventKey::of_monitor(profile, "stream_lost", ACCOUNT, at_ms);
    let event = OutboxEvent::pending(scope.clone(), key, EventKind::StreamLost, at_ms)
        .with("at_ms", at_ms)
        .with("losses", health.losses);
    match health.last_loss {
        Some(loss) => event.with("loss", StreamLoss::as_str(loss)),
        None => event,
    }
}

/// The profile's stream is back at `at_ms`, after a loss at `lost_at_ms`
/// where this process saw it go.
pub(super) fn stream_restored(
    scope: &ExecutionScope,
    profile: &ProfileId,
    at_ms: TimestampMs,
    lost_at_ms: Option<TimestampMs>,
) -> OutboxEvent {
    let key = EventKey::of_monitor(profile, "stream_restored", ACCOUNT, at_ms);
    let event = OutboxEvent::pending(scope.clone(), key, EventKind::StreamRestored, at_ms)
        .with("at_ms", at_ms);
    match lost_at_ms {
        Some(lost_at_ms) => event
            .with("lost_at_ms", lost_at_ms)
            .with("down_ms", at_ms.saturating_sub(lost_at_ms)),
        None => event,
    }
}

/// Settings changed on the venue: each one the event names, and nothing
/// of those it left out.
pub(super) fn settings(
    scope: &ExecutionScope,
    profile: &ProfileId,
    meta: &EventMeta,
    update: &SettingsUpdate,
) -> OutboxEvent {
    let about = update
        .instrument
        .as_ref()
        .map_or(ACCOUNT, |instrument| instrument.symbol.as_str());
    let key = EventKey::of_monitor(profile, "settings_changed", about, heard_at(meta));
    let mut event = OutboxEvent::pending(
        scope.clone(),
        key,
        EventKind::SettingsChanged,
        meta.received_at_ms,
    );
    if let Some(instrument) = &update.instrument {
        event = event.on(instrument);
    }
    if let Some(leverage) = update.leverage {
        event = event.with("leverage", leverage);
    }
    if let Some(mode) = update.margin_mode {
        event = event.with("margin_mode", mode.as_str());
    }
    if let Some(mode) = update.position_mode {
        event = event.with("position_mode", mode.as_str());
    }
    if let Some(pooled) = update.multi_asset_margin {
        event = event.with("multi_asset_margin", pooled);
    }
    event
}

/// The venue warned that positions are near liquidation.
pub(super) fn margin_call(
    scope: &ExecutionScope,
    profile: &ProfileId,
    meta: &EventMeta,
    call: &MarginCall,
) -> OutboxEvent {
    let key = EventKey::of_monitor(profile, "margin_call", ACCOUNT, heard_at(meta));
    let symbols: Vec<&str> = call
        .instruments
        .iter()
        .map(|instrument| instrument.symbol.as_str())
        .collect();
    OutboxEvent::pending(
        scope.clone(),
        key,
        EventKind::MarginCall,
        meta.received_at_ms,
    )
    .with("instruments", symbols.join(","))
}

/// Two readings in a row found `instrument`'s position out of step, the
/// first at `since_ms`: what differs, and what the account holds there.
pub(super) fn differs(
    scope: &ExecutionScope,
    profile: &ProfileId,
    instrument: &InstrumentId,
    since_ms: TimestampMs,
    read: &Reconciled,
) -> OutboxEvent {
    let symbol = instrument.symbol.as_str();
    let key = EventKey::of_monitor(profile, "position_differs", symbol, since_ms);
    let differences: Vec<&str> = read
        .differences
        .iter()
        .filter(|difference| difference.holds_entries())
        .map(|difference| difference.as_str())
        .collect();
    let event = OutboxEvent::pending(
        scope.clone(),
        key,
        EventKind::PositionDiffers,
        read.read_at_ms,
    )
    .on(instrument)
    .with("differences", differences.join(","))
    .with("since_ms", since_ms);
    let event = match read.cycle {
        Some(cycle) => event.of_cycle(cycle),
        None => event,
    };
    match read.held {
        Some(held) => event
            .with("side", held.side.as_str())
            .with("size", held.size.value())
            .with("unit", held.size.unit()),
        None => event,
    }
}

/// A reading found `instrument`'s position in step again, after it was
/// told to differ since `since_ms`.
pub(super) fn in_step(
    scope: &ExecutionScope,
    profile: &ProfileId,
    instrument: &InstrumentId,
    since_ms: TimestampMs,
    read_at_ms: TimestampMs,
) -> OutboxEvent {
    let symbol = instrument.symbol.as_str();
    let key = EventKey::of_monitor(profile, "position_in_step", symbol, since_ms);
    OutboxEvent::pending(scope.clone(), key, EventKind::PositionInStep, read_at_ms)
        .on(instrument)
        .with("since_ms", since_ms)
}

impl Monitor<'_> {
    /// Writes `event` to the outbox unless it is there already. A store
    /// that could not take it is warned of, and the monitor goes on.
    pub(super) fn tell(&self, event: OutboxEvent) {
        let (kind, key) = (event.kind(), event.key().clone());
        let told = self.store.event(&self.scope, &key).and_then(|held| {
            if held.is_some() {
                return Ok(Commit::Applied);
            }
            let unit =
                ExecutionUnit::at(self.clock.now_ms()).with(Change::new(Record::Event(event)));
            self.store.commit(&unit)
        });
        match told {
            // Another writer told it first: it is told.
            Ok(Commit::Applied | Commit::Stale(_)) => {}
            Ok(other) => warn!(
                profile = %self.identity.id(),
                %kind,
                %key,
                answer = ?other,
                "the outbox did not take what the monitor tells"
            ),
            Err(error) => warn!(
                profile = %self.identity.id(),
                %kind,
                %key,
                error_kind = %error.kind(),
                %error,
                "the outbox could not be told what the monitor saw"
            ),
        }
    }
}
