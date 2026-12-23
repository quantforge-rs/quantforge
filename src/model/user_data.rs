//! What an exchange pushes of an account as it happens ([`UserDataEvent`]),
//! and what a live run keeps of it (ALG-691): the account log, one
//! [`AccountRecord`] a row, beside the run's order events and closed trades.
//!
//! - **Each fill once.** A fill's row is keyed by the exchange's own IDs for
//!   the order and the trade that filled it, so a fill the stream pushed,
//!   pushed again, or that was read back from the account's trades after an
//!   outage leaves one row, whichever came first.
//! - **Balances as they stand.** A balance row holds what the account had
//!   after a change, never the change: the newest row is what the run knows.
//! - **What fed the run, and when.** A stream row marks each change: the
//!   stream live and what was made up for, the stream lost and why, with
//!   the run polling meanwhile, and the end of the run.
//! - **What was compared.** A reconciliation row says where the run's
//!   journal and the exchange differed, and what was done about it
//!   ([`super::reconciliation`]).
//!
//! The order a report moves is the order journal's to record
//! ([`super::OrderTransition`]), under the source `stream`.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    AccountTrade, AssetBalance, ExchangeOrder, ModelError, Reconciliation, TimestampMs,
    TransitionSource,
};

/// One update an exchange pushed of the account a stream follows, in the
/// order things happened.
#[derive(Clone, Debug, PartialEq)]
pub enum UserDataEvent {
    /// An order moved, or filled some more.
    Order(Box<OrderUpdate>),
    /// Balances that changed, as they stand after the change: the assets it
    /// may have touched, and no other.
    Balances {
        balances: Vec<AssetBalance>,
        /// The exchange's time of the change, by the clock that dates a
        /// trade ([`AccountTrade::time_ms`]).
        time_ms: TimestampMs,
    },
    /// Funds of `asset` moved outside trading, by a deposit, a withdrawal, a
    /// transfer or a lock. The event says by how much, not what is left:
    /// what the account holds is to be read again.
    Moved { asset: String, time_ms: TimestampMs },
}

/// An order as a report the exchange pushed has it.
#[derive(Clone, Debug, PartialEq)]
pub struct OrderUpdate {
    /// The order as it stands after the update. It lists no fills: `fills`
    /// is `None`, and [`OrderUpdate::trade`] is the one that moved it.
    pub order: ExchangeOrder,
    /// The trade that filled some of it, where one did.
    pub trade: Option<AccountTrade>,
}

/// One entry of a run's account log.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum AccountEvent {
    /// One trade of the account on the run's market.
    Fill {
        /// Whether the stream pushed it, or a read of the account's trades
        /// found it.
        source: TransitionSource,
        trade: AccountTrade,
    },
    /// The account's balances of the run's base and quote assets, as they
    /// stand.
    Balances {
        /// Whether the stream pushed them, or a read of the account did.
        source: TransitionSource,
        balances: Vec<AssetBalance>,
    },
    /// What feeds the run from here on.
    Feed(AccountFeed),
    /// The run's journal compared with what the exchange holds.
    Reconciliation(Reconciliation),
}

/// What tells a run of its orders and balances.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AccountFeed {
    /// The exchange's stream, subscribed to and reconciled with what the
    /// exchange holds.
    Live {
        /// Which of the connections this run has made since it started it
        /// is, from 1.
        connection: u64,
        /// The exchange's own name for the subscription on it.
        subscription: String,
        /// How many of the market's orders had moved while nothing was
        /// pushed.
        orders: u64,
        /// How many of its fills were read back from the account's trades.
        fills: u64,
        /// Whether every read of the account's trades since the run was
        /// started or resumed reached back to what its log held, and none
        /// listed less than an order had executed twice in a row: a `false`
        /// says that fills may be missing from the log for good.
        complete: bool,
    },
    /// The run's own requests, at each poll, while no stream is up: why,
    /// with the kind and the code of the exchange error where one ended the
    /// stream or kept it from opening. The reason never holds a credential
    /// or a signature.
    Polling {
        reason: String,
        kind: Option<String>,
        code: Option<i64>,
    },
    /// Nothing: the run ended.
    Ended,
}

/// What a row of the account log is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AccountEventKind {
    Fill,
    Balances,
    Feed,
    Reconciliation,
}

impl AccountEventKind {
    pub const ALL: [Self; 4] = [Self::Fill, Self::Balances, Self::Feed, Self::Reconciliation];

    /// `fill`, `balances`, `feed` or `reconciliation`, as the log's column
    /// has it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fill => "fill",
            Self::Balances => "balances",
            Self::Feed => "feed",
            Self::Reconciliation => "reconciliation",
        }
    }
}

impl fmt::Display for AccountEventKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AccountEventKind {
    type Err = ModelError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.as_str() == value)
            .ok_or_else(|| ModelError::InvalidIdentifier {
                what: "account event kind",
                value: value.to_string(),
                rule: "fill, balances, feed or reconciliation",
            })
    }
}

impl AccountEvent {
    pub const fn kind(&self) -> AccountEventKind {
        match self {
            Self::Fill { .. } => AccountEventKind::Fill,
            Self::Balances { .. } => AccountEventKind::Balances,
            Self::Feed(_) => AccountEventKind::Feed,
            Self::Reconciliation(_) => AccountEventKind::Reconciliation,
        }
    }
}

/// One row of a run's account log.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountRecord {
    pub run_id: String,
    /// What tells the row from every other of the run's, so that one
    /// appended again is kept once.
    pub key: String,
    pub event: AccountEvent,
    /// When the exchange says it took place, where it said.
    pub venue_time_ms: Option<TimestampMs>,
    pub recorded_at_ms: TimestampMs,
}

impl AccountRecord {
    /// `event` as run `run_id` records it at `recorded_at_ms`. A fill is
    /// keyed by its market and the exchange's IDs for its order and its
    /// trade, which any two reports of it share; the order's tells apart
    /// the two fills of a trade between two orders of one account. Any
    /// other row is keyed by an ID of its own.
    pub fn new(
        run_id: &str,
        event: AccountEvent,
        venue_time_ms: Option<TimestampMs>,
        recorded_at_ms: TimestampMs,
    ) -> Self {
        let kind = event.kind();
        let key = match &event {
            AccountEvent::Fill { trade, .. } => {
                format!(
                    "{kind}|{}|{}|{}",
                    trade.symbol, trade.order_id, trade.trade_id
                )
            }
            AccountEvent::Balances { .. }
            | AccountEvent::Feed(_)
            | AccountEvent::Reconciliation(_) => {
                format!("{kind}|{}", Uuid::new_v4().simple())
            }
        };
        Self {
            run_id: run_id.to_string(),
            key,
            event,
            venue_time_ms,
            recorded_at_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        Drift, DriftAction, DriftClass, DriftOrder, OrderStatus, ReconciliationTrigger, Side,
        Symbol, VenueOrderId, VenueTradeId,
    };
    use rust_decimal::Decimal;

    fn decimal(text: &str) -> Decimal {
        text.parse().expect("a decimal")
    }

    fn trade(symbol: &str, order: &str, id: &str) -> AccountTrade {
        AccountTrade {
            symbol: Symbol::new(symbol).expect("a symbol"),
            trade_id: VenueTradeId::new(id).expect("a trade id"),
            order_id: VenueOrderId::new(order).expect("an order id"),
            side: Side::Buy,
            price: decimal("9990.00000000"),
            qty: decimal("0.01000000"),
            quote_qty: decimal("99.90000000"),
            commission: decimal("0.00001000"),
            commission_asset: Some("BTC".to_string()),
            time_ms: 1_767_225_600_123,
        }
    }

    fn fill(source: TransitionSource, trade: AccountTrade) -> AccountRecord {
        AccountRecord::new("qf-1", AccountEvent::Fill { source, trade }, None, 1)
    }

    #[test]
    fn a_fill_has_one_key_whichever_report_brought_it_and_every_other_row_its_own() {
        let pushed = fill(TransitionSource::Stream, trade("BTCUSDT", "99", "7"));
        let read = fill(TransitionSource::Query, trade("BTCUSDT", "99", "7"));
        assert_eq!(pushed.key, "fill|BTCUSDT|99|7");
        assert_eq!(pushed.key, read.key);
        // A venue numbers the trades of each market from its own start, and
        // a trade between two of the account's orders fills each of them.
        for other in [trade("ETHUSDT", "99", "7"), trade("BTCUSDT", "98", "7")] {
            assert_ne!(pushed.key, fill(TransitionSource::Stream, other).key);
        }

        let ended = || AccountRecord::new("qf-1", AccountEvent::Feed(AccountFeed::Ended), None, 1);
        assert_ne!(ended().key, ended().key);
        assert!(ended().key.starts_with("feed|"), "{}", ended().key);
    }

    // The stored form: a change here strands every log written before it.
    #[test]
    fn an_event_is_stored_as_this_json_and_reads_back_exactly() {
        for (event, json) in [
            (
                AccountEvent::Fill {
                    source: TransitionSource::Stream,
                    trade: trade("BTCUSDT", "99", "28457"),
                },
                r#"{"Fill":{"source":"Stream","trade":{"symbol":"BTCUSDT","trade_id":"28457","order_id":"99","side":"Buy","price":"9990.00000000","qty":"0.01000000","quote_qty":"99.90000000","commission":"0.00001000","commission_asset":"BTC","time_ms":1767225600123}}}"#,
            ),
            (
                AccountEvent::Balances {
                    source: TransitionSource::Query,
                    balances: vec![AssetBalance {
                        asset: "USDT".to_string(),
                        free: decimal("900.10000000"),
                        locked: decimal("0.00000000"),
                    }],
                },
                r#"{"Balances":{"source":"Query","balances":[{"asset":"USDT","free":"900.10000000","locked":"0.00000000"}]}}"#,
            ),
            (
                AccountEvent::Feed(AccountFeed::Live {
                    connection: 2,
                    subscription: "0".to_string(),
                    orders: 1,
                    fills: 3,
                    complete: true,
                }),
                r#"{"Feed":{"Live":{"connection":2,"subscription":"0","orders":1,"fills":3,"complete":true}}}"#,
            ),
            (
                AccountEvent::Feed(AccountFeed::Polling {
                    reason: "the exchange closed the connection".to_string(),
                    kind: None,
                    code: Some(-2015),
                }),
                r#"{"Feed":{"Polling":{"reason":"the exchange closed the connection","kind":null,"code":-2015}}}"#,
            ),
            (
                AccountEvent::Feed(AccountFeed::Ended),
                r#"{"Feed":"Ended"}"#,
            ),
            (
                AccountEvent::Reconciliation(Reconciliation {
                    trigger: ReconciliationTrigger::Start,
                    position_qty: decimal("0.00999000"),
                    drifts: vec![
                        Drift {
                            class: DriftClass::OrderMissing,
                            action: DriftAction::Adopt,
                            order: Some(DriftOrder {
                                client_order_id: Some("qf-entry-1".to_string()),
                                venue_order_id: Some(VenueOrderId::new("99").expect("an order id")),
                                side: Side::Buy,
                                status: Some(OrderStatus::Filled),
                                executed_qty: Some(decimal("0.01000000")),
                            }),
                            detail: "it filled".to_string(),
                            remedy: None,
                        },
                        Drift {
                            class: DriftClass::PositionMismatch,
                            action: DriftAction::Halt,
                            order: None,
                            detail: "the account holds less".to_string(),
                            remedy: Some("settle it".to_string()),
                        },
                    ],
                }),
                r#"{"Reconciliation":{"trigger":"Start","position_qty":"0.00999000","drifts":[{"class":"OrderMissing","action":"Adopt","order":{"client_order_id":"qf-entry-1","venue_order_id":"99","side":"Buy","status":"Filled","executed_qty":"0.01000000"},"detail":"it filled","remedy":null},{"class":"PositionMismatch","action":"Halt","order":null,"detail":"the account holds less","remedy":"settle it"}]}}"#,
            ),
        ] {
            let stored = serde_json::to_string(&event).expect("an event's json");
            assert_eq!(stored, json);
            let read: AccountEvent = serde_json::from_str(json).expect("an event");
            assert_eq!(read, event);
            // Decimals compare by value: their text shows the scale is kept.
            assert_eq!(serde_json::to_string(&read).expect("json"), json);
        }
    }

    #[test]
    fn a_kind_reads_back_from_the_text_its_column_holds_and_from_nothing_else() {
        for kind in AccountEventKind::ALL {
            assert_eq!(kind.to_string(), kind.as_str());
            assert_eq!(
                kind.as_str().parse::<AccountEventKind>().expect("a kind"),
                kind
            );
        }
        let refused = "Fill".parse::<AccountEventKind>().expect_err("refused");
        assert_eq!(
            refused.to_string(),
            "invalid account event kind \"Fill\": fill, balances, feed or reconciliation"
        );
    }
}
