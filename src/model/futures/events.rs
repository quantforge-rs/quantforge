//! What an account's private stream reports (ADR 0002 §11). Streams have no
//! order across each other: one venue numbers its events, the other stamps
//! them with event times. A gap is filled from REST snapshots, and nothing
//! here is evidence that a position is flat.
//!
//! An event says what its venue said, and no more. An order, a fill and a
//! stop come whole, as a query reports them. A position, a wallet and an
//! instrument's settings come as updates: a field the venue left out is
//! unknown, and what an update does not name has not been said to change.

use super::{FuturesFill, FuturesOrder, MarginMode, PositionMode, PositionUpdate, StopOrder};
use crate::model::{InstrumentId, Leverage, Money, TimestampMs};
use serde::{Deserialize, Serialize};

/// When and in which order an event arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventMeta {
    pub received_at_ms: TimestampMs,
    pub venue_time_ms: Option<TimestampMs>,
    /// The venue's sequence number, where it numbers events.
    pub sequence: Option<u64>,
}

/// The stream's connection: losing it and getting it back are both
/// notified, and a restored connection is reconciled before entries resume.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ConnectionChange {
    Connected,
    Lost,
    Restored,
}

/// The venue's warning that positions are near liquidation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarginCall {
    pub instruments: Vec<InstrumentId>,
}

/// Why a wallet's balance moved, as far as the venue says.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WalletCause {
    /// An order traded: the fills and their fees are the orders' to tell.
    Trade,
    /// Funding was settled, on this instrument where the venue names one.
    /// The payment itself is an entry of the account's ledger.
    Funding(Option<InstrumentId>),
    /// Anything else, with the venue's own word for it.
    Other(String),
}

/// One asset's wallet as a private stream reports it: sparse, as a
/// [`PositionUpdate`] is. What an account may still use is read from a
/// snapshot of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalletUpdate {
    /// The wallet's balance after the change.
    pub balance: Money,
    /// What is free to use, where the event says.
    pub available: Option<Money>,
    /// What moved the balance beside a trade's PnL and its fee, where the
    /// event says: a funding payment or a transfer, received as a positive
    /// amount and paid as a negative one.
    pub change: Option<Money>,
    pub cause: WalletCause,
}

/// Settings as a private stream reports a change of them: sparse. One of an
/// instrument names it; one of the account as a whole names none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsUpdate {
    pub instrument: Option<InstrumentId>,
    pub leverage: Option<Leverage>,
    pub margin_mode: Option<MarginMode>,
    pub position_mode: Option<PositionMode>,
    /// Whether the account's collateral is pooled across assets, where the
    /// venue has that mode.
    pub multi_asset_margin: Option<bool>,
}

/// The venue refused a conditional order as it triggered. Which stop that
/// was, and what its position is left with, is read back: the event names
/// the order in the venue's own way, which need not be a stop's reference.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerRejected {
    pub instrument: InstrumentId,
    /// The venue's ID for what it refused, as the event gives it.
    pub venue_id: String,
    /// The venue's reason, in its own words.
    pub reason: String,
}

/// One private event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PrivateEventKind {
    Order(Box<FuturesOrder>),
    Fill(Box<FuturesFill>),
    Position(Box<PositionUpdate>),
    Stop(Box<StopOrder>),
    Wallet(Box<WalletUpdate>),
    /// Settings changed, such as an instrument's leverage.
    Config(Box<SettingsUpdate>),
    TriggerRejected(Box<TriggerRejected>),
    MarginCall(MarginCall),
    Connection(ConnectionChange),
}

/// An event with when and in which order it arrived.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivateEvent {
    pub meta: EventMeta,
    pub kind: PrivateEventKind,
}

/// Whether a private stream's connection is up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StreamState {
    /// No connection has been opened yet.
    Unopened,
    Connected,
    /// The connection was lost, and is not back yet.
    Lost,
}

/// Why a private stream's connection was lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StreamLoss {
    /// The connector ended it before the venue would, at the end of the
    /// life a venue gives one connection.
    Rotation,
    /// The venue ended the subscription the connection was opened under.
    SubscriptionEnded,
    /// The venue closed the connection.
    Closed,
    /// It broke off, or nothing came on it for longer than the venue keeps
    /// one quiet.
    Broken,
    /// It brought something that could not be read, so what it said is not
    /// known.
    Unreadable,
}

impl StreamLoss {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rotation => "rotation",
            Self::SubscriptionEnded => "subscription_ended",
            Self::Closed => "closed",
            Self::Broken => "broken",
            Self::Unreadable => "unreadable",
        }
    }
}

/// How a private stream stands, as its connector last knew it: what a
/// caller judges by whether the account it follows may have moved unseen.
/// Every time is by the connector's clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamHealth {
    pub state: StreamState,
    /// Since when it has been in that state.
    pub since_ms: TimestampMs,
    /// When anything last came on the connection, a venue's keepalive
    /// among it.
    pub last_frame_ms: Option<TimestampMs>,
    /// When an event of the account last came.
    pub last_event_ms: Option<TimestampMs>,
    /// Until when the venue keeps the subscription without another
    /// renewal, where it ends one by itself.
    pub subscription_until_ms: Option<TimestampMs>,
    /// How often the connection was lost.
    pub losses: u64,
    pub last_loss: Option<StreamLoss>,
}

impl StreamHealth {
    /// A stream no connection was opened for yet, as of `now_ms`.
    pub const fn unopened(now_ms: TimestampMs) -> Self {
        Self {
            state: StreamState::Unopened,
            since_ms: now_ms,
            last_frame_ms: None,
            last_event_ms: None,
            subscription_until_ms: None,
            losses: 0,
            last_loss: None,
        }
    }

    /// Whether the account may have moved unseen at `now_ms`: the
    /// connection is not up, its subscription has run out, or nothing has
    /// come on it for longer than `quiet_ms`.
    pub fn is_stale(&self, now_ms: TimestampMs, quiet_ms: i64) -> bool {
        if self.state != StreamState::Connected {
            return true;
        }
        if self
            .subscription_until_ms
            .is_some_and(|until_ms| until_ms <= now_ms)
        {
            return true;
        }
        let heard_ms = self.last_frame_ms.unwrap_or(self.since_ms);
        now_ms.saturating_sub(heard_ms) > quiet_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected(since_ms: TimestampMs) -> StreamHealth {
        StreamHealth {
            state: StreamState::Connected,
            ..StreamHealth::unopened(since_ms)
        }
    }

    #[test]
    fn a_stream_is_stale_unless_it_is_connected_subscribed_and_heard_from() {
        let quiet_ms = 540_000;
        assert!(StreamHealth::unopened(0).is_stale(0, quiet_ms));
        let lost = StreamHealth {
            state: StreamState::Lost,
            ..connected(0)
        };
        assert!(lost.is_stale(1, quiet_ms));

        // Heard from at its opening, and for as long as the venue keeps a
        // connection quiet after that.
        let up = connected(1_000);
        assert!(!up.is_stale(1_000 + quiet_ms, quiet_ms));
        assert!(up.is_stale(1_001 + quiet_ms, quiet_ms));
        let heard = StreamHealth {
            last_frame_ms: Some(600_000),
            ..up
        };
        assert!(!heard.is_stale(600_000 + quiet_ms, quiet_ms));
        assert!(heard.is_stale(600_001 + quiet_ms, quiet_ms));

        // A subscription the venue no longer keeps brings nothing, however
        // lately something came.
        let ending = StreamHealth {
            subscription_until_ms: Some(700_000),
            ..heard
        };
        assert!(!ending.is_stale(699_999, quiet_ms));
        assert!(ending.is_stale(700_000, quiet_ms));
    }

    #[test]
    fn a_loss_has_the_word_a_report_says_it_by() {
        let words = [
            StreamLoss::Rotation,
            StreamLoss::SubscriptionEnded,
            StreamLoss::Closed,
            StreamLoss::Broken,
            StreamLoss::Unreadable,
        ]
        .map(StreamLoss::as_str);
        assert_eq!(
            words,
            [
                "rotation",
                "subscription_ended",
                "closed",
                "broken",
                "unreadable"
            ]
        );
    }
}
