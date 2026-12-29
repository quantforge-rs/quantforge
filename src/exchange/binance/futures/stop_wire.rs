//! A conditional order as Binance's algo order API reports one, read into
//! the shared contract's stop.
//!
//! - **An acknowledgement is the stop's name and nothing else.** What
//!   Binance answers as it takes a stop names it: its symbol, the client ID
//!   it was sent under and Binance's own ID for it. The status it states is
//!   not read, so an answer never passes for a stop that stands: only the
//!   stop read back does. A cancel's answer names both IDs alone.
//! - **A stop is a stop-market order that can only close.** Of an account's
//!   conditional orders, a position's stops are those of type `STOP_MARKET`
//!   that close all of it (`closePosition`) or reduce it by a quantity
//!   (`reduceOnly`). A take-profit, a stop with a limit price, a trailing
//!   stop and a stop-market that may open exposure protect no position: none
//!   is read as a stop, so none is ever taken for protection, and none is
//!   QuantForge's to cancel.
//! - **Its side** is the side of the position it closes: a `SELL` closes a
//!   LONG, and a `BUY` a SHORT. `positionSide` stays here: `BOTH` is one-way
//!   mode, and a stop of one side is a hedge-mode account's, which is
//!   refused.
//! - **What it closes.** A stop with `closePosition` closes whatever its
//!   position holds as it triggers, and the quantity it states is not read:
//!   it can state none. Any other closes its `quantity`, in its line's unit.
//! - **Its trigger.** `workingType` says what triggers it: `MARK_PRICE` the
//!   mark price, and `CONTRACT_PRICE` the last traded one. A stop that
//!   states none reports none, and covers nothing. `priceProtect` is read as
//!   it is stated.
//! - **Its status** is one of the seven its page lists. `NEW` is a stop that
//!   waits. `TRIGGERING` and `TRIGGERED` are one that triggered, whose order
//!   is on its way to the book or in it. `FINISHED` says that order ended,
//!   filled or not: what it filled is read from the order and the account's
//!   trades. `CANCELED` is a cancel the account asked for, by whichever
//!   interface, QuantForge's own among them, and `EXPIRED` one that
//!   Binance's system made, as after the position closed. `REJECTED` is a
//!   stop Binance refused as it triggered. Any other word is an answer that
//!   cannot be read.
//! - **The order it became** is `actualOrderId`, empty until it triggers. A
//!   `0` there names no order either.

use serde::Deserialize;
use serde_json::Value;

use super::order_wire::one_way;
use super::wire::{self, Exact, unreadable};
use crate::ExchangeError;
use crate::model::futures::{
    CancelAttribution, ClientOrderId, PriceProtection, StopOrder, StopRef, StopScope, StopStatus,
    TriggerBasis,
};
use crate::model::{InstrumentId, PositionSide, Quantity, TimestampMs, VenueAlgoId, VenueOrderId};

/// The one kind of algo order Binance's futures have.
pub(super) const CONDITIONAL: &str = "CONDITIONAL";

/// The type of a position's stop.
pub(super) const STOP_MARKET: &str = "STOP_MARKET";

/// The `workingType` of a stop the mark price triggers.
pub(super) const MARK_PRICE: &str = "MARK_PRICE";

/// The `workingType` of a stop the last traded price triggers.
const CONTRACT_PRICE: &str = "CONTRACT_PRICE";

/// The stop an acknowledgement of a placement names.
#[derive(Debug, Deserialize)]
struct Placed {
    symbol: String,
    #[serde(rename = "algoId")]
    algo_id: u64,
    #[serde(rename = "clientAlgoId")]
    client_algo_id: String,
}

/// The stop an acknowledgement of a cancel names, with the word it says of
/// the cancel: `"200"`, in text or as a number.
#[derive(Debug, Deserialize)]
struct Cancelled {
    #[serde(rename = "algoId")]
    algo_id: u64,
    #[serde(rename = "clientAlgoId")]
    client_algo_id: String,
    code: Option<Value>,
}

/// What says whether a conditional order is a stop of its position.
#[derive(Debug, Deserialize)]
struct Kind {
    symbol: String,
    #[serde(rename = "algoId")]
    algo_id: u64,
    #[serde(rename = "clientAlgoId")]
    client_algo_id: String,
    #[serde(rename = "algoType")]
    algo_type: String,
    #[serde(rename = "orderType")]
    order_type: String,
    #[serde(rename = "closePosition")]
    close_position: bool,
    #[serde(rename = "reduceOnly")]
    reduce_only: bool,
}

/// What else a stop states.
#[derive(Debug, Deserialize)]
struct Stated {
    side: String,
    #[serde(rename = "positionSide")]
    position_side: String,
    #[serde(rename = "algoStatus")]
    algo_status: String,
    /// Read of a stop for a quantity alone: a close-all may state none.
    quantity: Option<Value>,
    #[serde(rename = "triggerPrice")]
    trigger_price: Exact,
    #[serde(rename = "workingType")]
    working_type: Option<String>,
    #[serde(rename = "priceProtect")]
    price_protect: bool,
    /// Empty until the stop triggers.
    #[serde(rename = "actualOrderId")]
    actual_order_id: Option<Value>,
    #[serde(rename = "updateTime")]
    update_time: TimestampMs,
}

fn algo_id(number: u64) -> Result<VenueAlgoId, String> {
    VenueAlgoId::new(number.to_string()).map_err(|err| format!("it names no algo id: {err}"))
}

/// The stop `answer` acknowledges, which must be the one sent as `id` on
/// `symbol`. `Err` says why the answer is none that can be read.
pub(super) fn placed(answer: Value, symbol: &str, id: &ClientOrderId) -> Result<StopRef, String> {
    let named: Placed = serde_json::from_value(answer).map_err(|err| err.to_string())?;
    let sent = id.to_string();
    if named.symbol != symbol || named.client_algo_id != sent {
        return Err(format!(
            "it names the stop {} of {}, and {sent} of {symbol} was sent",
            named.client_algo_id, named.symbol
        ));
    }
    Ok(StopRef::Algo {
        algo_id: algo_id(named.algo_id)?,
        client_id: Some(sent),
    })
}

/// Whether `answer` acknowledges the cancel of the stop Binance holds as
/// `held` under the client ID `id`. `Err` says why it is none that can be
/// read.
pub(super) fn cancelled(answer: Value, id: &str, held: &VenueAlgoId) -> Result<(), String> {
    let named: Cancelled = serde_json::from_value(answer).map_err(|err| err.to_string())?;
    let done = match &named.code {
        None => true,
        Some(Value::String(code)) => code == "200",
        Some(code) => code.as_u64() == Some(200),
    };
    if !done {
        return Err(format!(
            "it says {} of the cancel",
            named.code.unwrap_or_default()
        ));
    }
    let number = algo_id(named.algo_id)?;
    if named.client_algo_id != id || number != *held {
        return Err(format!(
            "it names the stop {} ({number}), and {id} ({held}) was to be cancelled",
            named.client_algo_id
        ));
    }
    Ok(())
}

fn status(word: &str, what: &str) -> Result<StopStatus, ExchangeError> {
    Ok(match word {
        "NEW" => StopStatus::Active,
        "TRIGGERING" | "TRIGGERED" => StopStatus::Triggered,
        "FINISHED" => StopStatus::Finished,
        "CANCELED" => StopStatus::Canceled(CancelAttribution::ByUser),
        "REJECTED" => StopStatus::Rejected,
        "EXPIRED" => StopStatus::Expired,
        other => {
            return Err(unreadable(format!(
                "binance gave {what} the status {other:?}, which its documentation does not list"
            )));
        }
    })
}

/// The order a stop became, where it states one: Binance's ID for it, which
/// its page writes as text and its orders as a whole number. No order has
/// the number 0, so a stop that states it has become none.
fn triggered(stated: Option<Value>, what: &str) -> Result<Option<VenueOrderId>, ExchangeError> {
    let id = match stated {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(id)) if id.is_empty() || id == "0" => return Ok(None),
        Some(Value::Number(id)) if id.as_u64() == Some(0) => return Ok(None),
        Some(Value::String(id)) => id,
        Some(Value::Number(id)) if id.is_u64() => id.to_string(),
        Some(other) => {
            return Err(unreadable(format!(
                "binance gave {what} the order {other}, which is no order id"
            )));
        }
    };
    Ok(Some(VenueOrderId::new(id)?))
}

/// The quantity a stop that is no close-all reduces its position by.
fn reduces_by(
    instrument: &InstrumentId,
    stated: Option<&Value>,
    what: &str,
) -> Result<Quantity, ExchangeError> {
    let no_quantity = |found: &dyn std::fmt::Display| {
        unreadable(format!(
            "binance gave {what}, which is no close-all, the quantity {found}"
        ))
    };
    let Some(Value::String(text)) = stated else {
        let found = stated.map_or_else(|| "it states none".to_string(), Value::to_string);
        return Err(no_quantity(&found));
    };
    let amount = wire::decimal(text).map_err(|why| no_quantity(&why))?;
    let quantity = Quantity::for_category(instrument.category(), amount)?;
    if quantity.is_zero() {
        return Err(no_quantity(text));
    }
    Ok(quantity)
}

/// A conditional order of `instrument` as Binance reports it in `row`: the
/// stop it is, or `None` where it is no stop of the position.
pub(super) fn stop(
    instrument: &InstrumentId,
    row: Value,
) -> Result<Option<StopOrder>, ExchangeError> {
    let kind: Kind = wire::decode(row.clone(), "conditional order")?;
    let symbol = instrument.symbol.as_str();
    if kind.symbol != symbol {
        return Err(unreadable(format!(
            "binance answered with a conditional order of {}, and {symbol}'s were asked for",
            kind.symbol
        )));
    }
    let closes = kind.close_position || kind.reduce_only;
    if kind.algo_type != CONDITIONAL || kind.order_type != STOP_MARKET || !closes {
        return Ok(None);
    }
    let stated: Stated = wire::decode(row, "stop")?;
    let what = format!("the stop {} of {symbol}", kind.algo_id);
    one_way(&stated.position_side, &what)?;
    let position_side = match stated.side.as_str() {
        "SELL" => PositionSide::Long,
        "BUY" => PositionSide::Short,
        other => {
            return Err(unreadable(format!(
                "binance gave {what} the side {other:?}"
            )));
        }
    };
    let trigger_price = stated.trigger_price.price().ok_or_else(|| {
        unreadable(format!(
            "binance gave {what} a trigger price of {}",
            stated.trigger_price.0
        ))
    })?;
    let basis = match stated.working_type.as_deref() {
        None => None,
        Some(MARK_PRICE) => Some(TriggerBasis::Mark),
        Some(CONTRACT_PRICE) => Some(TriggerBasis::Last),
        Some(other) => {
            return Err(unreadable(format!(
                "binance gave {what} the working type {other:?}, which its documentation does \
                 not list"
            )));
        }
    };
    let scope = if kind.close_position {
        StopScope::WholePosition
    } else {
        StopScope::Quantity(reduces_by(instrument, stated.quantity.as_ref(), &what)?)
    };
    Ok(Some(StopOrder {
        stop: StopRef::Algo {
            algo_id: VenueAlgoId::new(kind.algo_id.to_string())?,
            client_id: Some(kind.client_algo_id).filter(|id| !id.is_empty()),
        },
        instrument: instrument.clone(),
        position_side,
        trigger_price,
        basis,
        price_protection: if stated.price_protect {
            PriceProtection::Enabled
        } else {
            PriceProtection::Disabled
        },
        scope,
        status: status(&stated.algo_status, &what)?,
        triggered_order: triggered(stated.actual_order_id, &what)?,
        updated_at_ms: stated.update_time,
    }))
}
