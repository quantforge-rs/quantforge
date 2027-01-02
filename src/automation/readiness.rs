//! What an account's private stream asks for, and whether entries may go
//! on a position (ADR 0002 §11).
//!
//! **An event records nothing.** Streams have no order across each other
//! or against a query, an event can come twice or late, and one that never
//! came leaves no trace: so an event only says what is to be read back
//! ([`prompt_of`]), and what a store holds of a position is what a query
//! made after the event answered ([`ExecutionLedger::read_back`]). An
//! event that comes again asks for the same read again, which finds
//! nothing new.
//!
//! **Entries wait for a reading.** [`Readiness`] holds a position's
//! entries back while the stream is down, until the position was read back
//! after the stream came up and after the last event that asked for it,
//! and while that reading found the account and the store out of step.
//!
//! [`ExecutionLedger::read_back`]: crate::automation::ExecutionLedger::read_back

use std::collections::HashMap;

use crate::automation::ledger::Reconciled;
use crate::model::futures::{ConnectionChange, PrivateEvent, PrivateEventKind, WalletCause};
use crate::model::{InstrumentId, TimestampMs};

/// What one event of an account's stream asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Prompt {
    /// These positions are to be read back.
    Positions(Vec<InstrumentId>),
    /// Every position of the account is: the stream came up, so anything
    /// may have happened unseen, or the event names no instrument.
    Account,
    /// The account's own modes changed, which it was proven with: it is to
    /// be proven again before anything is sent on it.
    Settings,
}

/// What `event` asks for, or `None` where it asks for nothing: a lost
/// connection, which only holds entries back, and a wallet moved by a
/// trade or a transfer, whose trade the order's own events tell of.
pub fn prompt_of(event: &PrivateEventKind) -> Option<Prompt> {
    let one = |instrument: &InstrumentId| Some(Prompt::Positions(vec![instrument.clone()]));
    match event {
        PrivateEventKind::Connection(ConnectionChange::Lost) => None,
        PrivateEventKind::Connection(_) => Some(Prompt::Account),
        PrivateEventKind::Order(order) => one(&order.instrument),
        PrivateEventKind::Fill(fill) => one(&fill.instrument),
        PrivateEventKind::Position(position) => one(&position.instrument),
        PrivateEventKind::Stop(stop) => one(&stop.instrument),
        PrivateEventKind::TriggerRejected(rejected) => one(&rejected.instrument),
        PrivateEventKind::MarginCall(call) => Some(Prompt::Positions(call.instruments.clone())),
        PrivateEventKind::Wallet(wallet) => match &wallet.cause {
            WalletCause::Funding(Some(instrument)) => one(instrument),
            WalletCause::Funding(None) => Some(Prompt::Account),
            WalletCause::Trade | WalletCause::Other(_) => None,
        },
        // A leverage or a margin mode is its instrument's; the modes of
        // the account are what it was proven with.
        PrivateEventKind::Config(settings) => match &settings.instrument {
            Some(instrument)
                if settings.position_mode.is_none() && settings.multi_asset_margin.is_none() =>
            {
                one(instrument)
            }
            _ => Some(Prompt::Settings),
        },
    }
}

/// Why a position's entries are held back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Hold {
    /// The account's stream is not connected.
    StreamDown,
    /// The stream is up, and went quiet or lost its subscription. Whoever
    /// follows it answers this, by its health: a [`Readiness`] does not.
    StreamStale,
    /// The account's modes changed since it was proven.
    SettingsChanged,
    /// The position was not read back since the stream came up, or since
    /// the last event that asked for it.
    Unreconciled,
    /// Its last reading found the account and the store out of step.
    Differs,
}

impl Hold {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StreamDown => "stream_down",
            Self::StreamStale => "stream_stale",
            Self::SettingsChanged => "settings_changed",
            Self::Unreconciled => "unreconciled",
            Self::Differs => "differs",
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Read {
    prompted_ms: Option<TimestampMs>,
    /// When its last reading began, and whether it found all in step.
    read: Option<(TimestampMs, bool)>,
}

/// Whether entries may go on the positions of one account, as far as its
/// stream and their last readings say. It is told every event, and every
/// reading back.
#[derive(Clone, Debug, Default)]
pub struct Readiness {
    connected_ms: Option<TimestampMs>,
    /// When an event last asked for every position.
    account_ms: Option<TimestampMs>,
    settings_changed: bool,
    positions: HashMap<InstrumentId, Read>,
}

impl Readiness {
    /// Nothing is ready before its stream is up and it was read back.
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes one event of the account's stream, by when it was received.
    pub fn told(&mut self, event: &PrivateEvent) {
        let at_ms = event.meta.received_at_ms;
        if let PrivateEventKind::Connection(change) = &event.kind {
            // A reading counts from when the stream came up: every
            // position is asked for by that alone.
            self.connected_ms = (*change != ConnectionChange::Lost).then_some(at_ms);
            return;
        }
        match prompt_of(&event.kind) {
            Some(Prompt::Settings) => self.settings_changed = true,
            Some(Prompt::Account) => self.account_ms = Some(at_ms),
            Some(Prompt::Positions(instruments)) => {
                for instrument in instruments {
                    self.positions.entry(instrument).or_default().prompted_ms = Some(at_ms);
                }
            }
            None => {}
        }
    }

    /// Takes a reading back of `instrument`'s position, unless one that
    /// began later was taken already: readings can end out of their order,
    /// and the one that began last read the account last.
    pub fn reconciled(&mut self, instrument: &InstrumentId, told: &Reconciled) {
        let seen = self.positions.entry(instrument.clone()).or_default();
        if Some(told.read_at_ms) >= seen.read.map(|(began_ms, _)| began_ms) {
            seen.read = Some((told.read_at_ms, told.in_step()));
        }
    }

    /// The account was proven again, after its modes changed.
    pub fn proven(&mut self) {
        self.settings_changed = false;
    }

    /// Why entries on `instrument` are held back, or `None` where they may
    /// go. A reading counts only where it began after the stream came up
    /// and after every event that asked for it: one that an event
    /// overtook is no reading of what the event told of.
    pub fn hold(&self, instrument: &InstrumentId) -> Option<Hold> {
        let Some(connected_ms) = self.connected_ms else {
            return Some(Hold::StreamDown);
        };
        if self.settings_changed {
            return Some(Hold::SettingsChanged);
        }
        let seen = self.positions.get(instrument).copied().unwrap_or_default();
        let Some((read_ms, in_step)) = seen.read else {
            return Some(Hold::Unreconciled);
        };
        let prompted_ms = seen.prompted_ms.max(self.account_ms);
        if read_ms < connected_ms || prompted_ms.is_some_and(|at| read_ms <= at) {
            return Some(Hold::Unreconciled);
        }
        (!in_step).then_some(Hold::Differs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::ledger::Difference;
    use crate::model::futures::{
        EventMeta, MarginCall, PositionMode, PositionUpdate, SettingsUpdate, WalletUpdate,
    };
    use crate::model::{Asset, ExchangeId, Leverage, Money, Symbol};
    use rust_decimal::Decimal;

    fn instrument(symbol: &str) -> InstrumentId {
        InstrumentId::new(
            ExchangeId::BinanceLinear,
            Symbol::new(symbol).expect("a symbol"),
            Asset::new("USDT").expect("an asset"),
        )
    }

    fn at(received_at_ms: TimestampMs, kind: PrivateEventKind) -> PrivateEvent {
        PrivateEvent {
            meta: EventMeta {
                received_at_ms,
                venue_time_ms: None,
                sequence: None,
            },
            kind,
        }
    }

    fn moved(symbol: &str) -> PrivateEventKind {
        PrivateEventKind::Position(Box::new(PositionUpdate {
            instrument: instrument(symbol),
            side: None,
            size: None,
            entry_price: None,
            unrealized_pnl: None,
        }))
    }

    fn wallet(cause: WalletCause) -> PrivateEventKind {
        PrivateEventKind::Wallet(Box::new(WalletUpdate {
            balance: Money::new(Decimal::ONE, Asset::new("USDT").expect("an asset")),
            available: None,
            change: None,
            cause,
        }))
    }

    fn settings(update: SettingsUpdate) -> PrivateEventKind {
        PrivateEventKind::Config(Box::new(update))
    }

    fn read(read_at_ms: TimestampMs, differences: Vec<Difference>) -> Reconciled {
        Reconciled {
            differences,
            ..Reconciled::nothing(read_at_ms)
        }
    }

    fn link(at_ms: TimestampMs, change: ConnectionChange) -> PrivateEvent {
        at(at_ms, PrivateEventKind::Connection(change))
    }

    #[test]
    fn entries_wait_for_the_stream_and_for_a_reading_that_began_after_it_came_up() {
        let sol = instrument("SOLUSDT");
        let mut ready = Readiness::new();
        assert_eq!(ready.hold(&sol), Some(Hold::StreamDown));
        // A reading from before the stream was up is no reading of what
        // happened while it was down.
        ready.reconciled(&sol, &read(900, Vec::new()));
        ready.told(&link(1_000, ConnectionChange::Connected));
        assert_eq!(ready.hold(&sol), Some(Hold::Unreconciled));
        ready.reconciled(&sol, &read(1_000, Vec::new()));
        assert_eq!(ready.hold(&sol), None);
        // Another position of the account was never read.
        assert_eq!(ready.hold(&instrument("BTCUSDT")), Some(Hold::Unreconciled));
        ready.told(&link(2_000, ConnectionChange::Lost));
        assert_eq!(ready.hold(&sol), Some(Hold::StreamDown));
        ready.told(&link(3_000, ConnectionChange::Restored));
        assert_eq!(ready.hold(&sol), Some(Hold::Unreconciled));
    }

    #[test]
    fn a_reading_that_began_before_the_one_held_replaces_neither_its_start_nor_what_it_found() {
        let sol = instrument("SOLUSDT");
        let mut ready = Readiness::new();
        ready.told(&link(1_000, ConnectionChange::Connected));
        ready.told(&at(2_000, moved("SOLUSDT")));
        ready.reconciled(&sol, &read(2_100, vec![Difference::PositionMismatch]));
        // One that began before the event ends after the one that began
        // after it: it read the account earlier, and says nothing newer.
        ready.reconciled(&sol, &read(1_900, Vec::new()));
        assert_eq!(ready.hold(&sol), Some(Hold::Differs));
        ready.reconciled(&sol, &read(2_200, Vec::new()));
        ready.reconciled(&sol, &read(2_150, vec![Difference::PositionMismatch]));
        assert_eq!(ready.hold(&sol), None);
    }

    #[test]
    fn a_reading_an_event_overtook_is_no_reading_of_what_the_event_told() {
        let sol = instrument("SOLUSDT");
        let mut ready = Readiness::new();
        ready.told(&link(1_000, ConnectionChange::Connected));
        ready.reconciled(&sol, &read(1_500, Vec::new()));
        assert_eq!(ready.hold(&sol), None);
        // Received while a reading that began at the same moment ran, and
        // after one that began before.
        ready.told(&at(2_000, moved("SOLUSDT")));
        assert_eq!(ready.hold(&sol), Some(Hold::Unreconciled));
        ready.reconciled(&sol, &read(2_000, Vec::new()));
        assert_eq!(ready.hold(&sol), Some(Hold::Unreconciled));
        ready.reconciled(&sol, &read(2_001, Vec::new()));
        assert_eq!(ready.hold(&sol), None);
        // The same event again asks for the same reading again.
        ready.told(&at(2_500, moved("SOLUSDT")));
        assert_eq!(ready.hold(&sol), Some(Hold::Unreconciled));
        // An event of another position asks for nothing of this one.
        ready.reconciled(&sol, &read(2_600, Vec::new()));
        ready.told(&at(2_700, moved("BTCUSDT")));
        assert_eq!(ready.hold(&sol), None);
        // Funding that names no instrument is any position's.
        ready.told(&at(2_800, wallet(WalletCause::Funding(None))));
        assert_eq!(ready.hold(&sol), Some(Hold::Unreconciled));
        ready.reconciled(&sol, &read(2_900, Vec::new()));
        ready.told(&at(3_000, wallet(WalletCause::Trade)));
        assert_eq!(ready.hold(&sol), None);
    }

    #[test]
    fn a_reading_that_found_a_difference_holds_entries_unless_it_is_a_change_it_recorded() {
        let sol = instrument("SOLUSDT");
        let mut ready = Readiness::new();
        ready.told(&link(1_000, ConnectionChange::Connected));
        for held_back in [
            Difference::UnsettledIntent,
            Difference::PositionMismatch,
            Difference::UnownedPosition,
            Difference::StopLeftOpen,
        ] {
            ready.reconciled(&sol, &read(1_500, vec![held_back]));
            assert_eq!(ready.hold(&sol), Some(Hold::Differs), "{held_back:?}");
        }
        let by_hand = vec![Difference::ManualIncrease, Difference::ManualReduction];
        ready.reconciled(&sol, &read(1_600, by_hand));
        assert_eq!(ready.hold(&sol), None);
    }

    #[test]
    fn a_change_of_the_accounts_modes_holds_every_entry_until_the_account_is_proven_again() {
        let sol = instrument("SOLUSDT");
        let quiet = SettingsUpdate {
            instrument: None,
            leverage: None,
            margin_mode: None,
            position_mode: None,
            multi_asset_margin: None,
        };
        let mut ready = Readiness::new();
        ready.told(&link(1_000, ConnectionChange::Connected));
        ready.reconciled(&sol, &read(1_500, Vec::new()));
        // A leverage is its instrument's: the position is read again.
        let leverage = SettingsUpdate {
            instrument: Some(sol.clone()),
            leverage: Some(Leverage::new(Decimal::TEN).expect("a leverage")),
            ..quiet.clone()
        };
        assert_eq!(
            prompt_of(&settings(leverage.clone())),
            Some(Prompt::Positions(vec![sol.clone()]))
        );
        ready.told(&at(2_000, settings(leverage)));
        assert_eq!(ready.hold(&sol), Some(Hold::Unreconciled));
        ready.reconciled(&sol, &read(2_100, Vec::new()));
        assert_eq!(ready.hold(&sol), None);
        // The account's own modes are what it was proven with.
        for modes in [
            SettingsUpdate {
                multi_asset_margin: Some(true),
                ..quiet.clone()
            },
            SettingsUpdate {
                position_mode: Some(PositionMode::Hedge),
                ..quiet.clone()
            },
        ] {
            assert_eq!(prompt_of(&settings(modes.clone())), Some(Prompt::Settings));
            ready.told(&at(3_000, settings(modes)));
            assert_eq!(ready.hold(&sol), Some(Hold::SettingsChanged));
            ready.reconciled(&sol, &read(3_100, Vec::new()));
            assert_eq!(ready.hold(&sol), Some(Hold::SettingsChanged));
            ready.proven();
            assert_eq!(ready.hold(&sol), None);
        }
    }

    #[test]
    fn a_margin_call_asks_for_every_position_it_names_and_a_lost_connection_for_none() {
        let named = vec![instrument("SOLUSDT"), instrument("BTCUSDT")];
        let call = PrivateEventKind::MarginCall(MarginCall {
            instruments: named.clone(),
        });
        assert_eq!(prompt_of(&call), Some(Prompt::Positions(named)));
        let lost = PrivateEventKind::Connection(ConnectionChange::Lost);
        assert_eq!(prompt_of(&lost), None);
        let back = PrivateEventKind::Connection(ConnectionChange::Restored);
        assert_eq!(prompt_of(&back), Some(Prompt::Account));
        let holds = [
            Hold::StreamDown,
            Hold::StreamStale,
            Hold::SettingsChanged,
            Hold::Unreconciled,
            Hold::Differs,
        ];
        let words = "stream_down stream_stale settings_changed unreconciled differs";
        assert_eq!(holds.map(Hold::as_str).join(" "), words);
    }
}
