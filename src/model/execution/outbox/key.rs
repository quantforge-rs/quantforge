//! What an event is told once under: its key, unique within its account
//! and product line, built from what caused it.

use crate::model::futures::{PositionCycleId, ProfileId, SignalId};
use crate::model::identity::text_id;
use crate::model::{InstrumentId, OperationId, TimestampMs};

text_id!(
    /// What makes an event the same one when its cause is seen again:
    /// unique within its account and product line, so one cause is told
    /// once however often it is reached.
    EventKey,
    "event key",
    "1 to 400 characters without control characters",
    |text| !text.is_empty() && text.chars().count() <= 400 && !text.chars().any(char::is_control)
);

impl EventKey {
    /// The key of what `word` says of `profile`'s `signal`. Only the
    /// signal's ID is free text, and it comes last, so two profiles'
    /// signals never share a key, nor two signals of one profile.
    pub fn of_signal(profile: &ProfileId, word: &str, signal: &SignalId) -> Self {
        Self(format!("sig/{profile}/{word}/{signal}"))
    }

    /// The key of what `word` says of `operation`, which its store
    /// numbered.
    pub fn of_operation(operation: OperationId, word: &str) -> Self {
        Self(format!("op/{operation}/{word}"))
    }

    /// The key of what `word` says of `cycle`, which its store numbered.
    pub fn of_cycle(cycle: PositionCycleId, word: &str) -> Self {
        Self(format!("cycle/{}/{word}", cycle.get()))
    }

    /// The key of what `word` says of the trade a venue numbered `trade`
    /// on `instrument`: a venue's trade IDs are unique within a symbol.
    pub fn of_trade(instrument: &InstrumentId, trade: &str, word: &str) -> Self {
        Self(format!("trade/{}/{trade}/{word}", instrument.symbol))
    }

    /// The key of what `word` says `profile`'s monitor saw at `at_ms`, of
    /// `about`: an instrument's symbol, or the account as a whole. A
    /// profile's monitor follows one stream, so what it tells twice in
    /// one millisecond of one thing is one event.
    pub fn of_monitor(profile: &ProfileId, word: &str, about: &str, at_ms: TimestampMs) -> Self {
        Self(format!("monitor/{profile}/{word}/{about}/{at_ms}"))
    }
}
