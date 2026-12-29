//! The shapes of the events an account's stream brings, under the letters
//! Binance writes them in. Each is read for the fields an event of the
//! shared contract takes, and nothing else of it.

use serde::Deserialize;
use serde_json::Value;

use super::super::wire::Exact;
use crate::model::TimestampMs;

/// What every event states: its name, and Binance's time for it.
#[derive(Debug, Deserialize)]
pub(super) struct Named {
    pub(super) e: String,
    #[serde(rename = "E")]
    pub(super) event_time: Option<TimestampMs>,
}

/// The account an event is of, `i`, which COIN-M's events of an order, of
/// the account and of a margin call name. Other events use the letter for
/// other things, so it is read of those three alone.
#[derive(Debug, Deserialize)]
pub(super) struct Owned {
    pub(super) i: Option<String>,
}

/// An order's event, `o` of `ORDER_TRADE_UPDATE`.
#[derive(Debug, Deserialize)]
pub(super) struct OrderEvent {
    pub(super) s: String,
    pub(super) c: String,
    #[serde(rename = "S")]
    pub(super) side: String,
    #[serde(rename = "x")]
    pub(super) execution: String,
    #[serde(rename = "X")]
    pub(super) status: String,
    pub(super) i: u64,
    pub(super) q: Exact,
    pub(super) z: Exact,
    pub(super) ap: Option<Exact>,
    #[serde(rename = "R")]
    pub(super) reduce_only: bool,
    pub(super) ps: String,
    #[serde(rename = "T")]
    pub(super) time: TimestampMs,
    /// The trade the event reports, where it reports one.
    pub(super) t: Option<u64>,
    pub(super) l: Option<Exact>,
    #[serde(rename = "L")]
    pub(super) last_price: Option<Exact>,
    pub(super) n: Option<Exact>,
    #[serde(rename = "N")]
    pub(super) commission_asset: Option<String>,
    pub(super) rp: Option<Exact>,
    /// The margin asset, which COIN-M's events state.
    pub(super) ma: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct Ordered {
    pub(super) o: OrderEvent,
}

/// `a` of `ACCOUNT_UPDATE`.
#[derive(Debug, Deserialize)]
pub(super) struct AccountEvent {
    pub(super) m: String,
    #[serde(rename = "B")]
    pub(super) balances: Option<Vec<Balance>>,
    #[serde(rename = "P")]
    pub(super) positions: Option<Vec<Held>>,
    /// The symbol funding was settled on.
    #[serde(rename = "S")]
    pub(super) symbol: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct Accounted {
    pub(super) a: AccountEvent,
}

#[derive(Debug, Deserialize)]
pub(super) struct Balance {
    pub(super) a: String,
    pub(super) wb: Exact,
    pub(super) bc: Option<Exact>,
}

#[derive(Debug, Deserialize)]
pub(super) struct Held {
    pub(super) s: String,
    pub(super) pa: Exact,
    pub(super) ep: Option<Exact>,
    pub(super) up: Option<Exact>,
    pub(super) mt: Option<String>,
    pub(super) ps: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct Configured {
    pub(super) ac: Option<LeverageOf>,
    pub(super) ai: Option<AccountModes>,
}

#[derive(Debug, Deserialize)]
pub(super) struct LeverageOf {
    pub(super) s: String,
    pub(super) l: u64,
}

#[derive(Debug, Deserialize)]
pub(super) struct AccountModes {
    pub(super) j: bool,
}

/// An algo order's event, `o` of `ALGO_UPDATE`, under the letters it uses
/// for what a query's row names in full.
#[derive(Debug, Deserialize)]
pub(super) struct AlgoKind {
    pub(super) s: String,
    pub(super) aid: u64,
    pub(super) caid: String,
    pub(super) at: String,
    pub(super) o: String,
    pub(super) cp: bool,
    #[serde(rename = "R")]
    pub(super) reduce_only: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct AlgoStated {
    #[serde(rename = "S")]
    pub(super) side: String,
    pub(super) ps: String,
    #[serde(rename = "X")]
    pub(super) status: String,
    pub(super) q: Option<Value>,
    pub(super) tp: Exact,
    pub(super) wt: Option<String>,
    #[serde(rename = "pP")]
    pub(super) price_protect: bool,
    pub(super) ai: Option<Value>,
}

#[derive(Debug, Deserialize)]
pub(super) struct Timed {
    #[serde(rename = "T")]
    pub(super) time: TimestampMs,
    pub(super) o: Value,
}

#[derive(Debug, Deserialize)]
pub(super) struct Rejected {
    pub(super) or: RejectedOrder,
}

#[derive(Debug, Deserialize)]
pub(super) struct RejectedOrder {
    pub(super) s: String,
    pub(super) i: Value,
    pub(super) r: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct Called {
    pub(super) p: Vec<CalledPosition>,
}

#[derive(Debug, Deserialize)]
pub(super) struct CalledPosition {
    pub(super) s: String,
}
