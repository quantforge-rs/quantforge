//! An ordinary order, its acknowledgement and a trade as Binance's futures
//! report them, read into the shared contract.
//!
//! - **An acknowledgement is the order's name and nothing else.** What
//!   Binance answers as it takes an order, or a cancel, names the order:
//!   its symbol, its client ID and Binance's own ID. Since 2026-06-30 it
//!   states no average price and no cumulative value on either line, and
//!   the quantities it still states are those of the moment the order was
//!   taken. None of them is read here, so none can pass for a fill: what an
//!   order filled comes from the order read back and from the account's
//!   trades.
//! - **An order read back** says what was asked and what was filled, in its
//!   line's unit: base asset on USDⓈ-M, whole contracts on COIN-M. Its
//!   average price is `avgPrice`, which Binance writes as 0 until something
//!   fills: a 0, or none at all, is no price, and never a fill at a price
//!   of zero. `positionSide` stays here: `BOTH` is one-way mode, and an
//!   order of one side is a hedge-mode account's, which is refused.
//! - **A status** is one of the seven USDⓈ-M's page lists, of which
//!   COIN-M's lists five; all seven are read on either line, since one back
//!   end has served both since the integration. `EXPIRED_IN_MATCH`, an
//!   order that self-trade prevention ended, is expired. Binance does not
//!   say who cancelled an order. Any other word is an answer that cannot be
//!   read, and so is a status that says something filled beside a filled
//!   quantity of zero.
//! - **A trade** names its order by Binance's ID alone: it carries no
//!   client ID, and does not say who placed its order. The order does, by
//!   its client ID, which Binance writes itself where it liquidates
//!   (`autoclose-…`) or deleverages (`adl_autoclose`) a position. A fee is
//!   in the asset the row names, and the realized PnL in the row's margin
//!   asset, which must be the instrument's settlement asset.
//! - **An event of the account's stream is read as a row is.** What
//!   [`super::event_wire`] reads of an order's event it hands here as the
//!   row a query would have given ([`order_of`], [`trade_of`]), so an order
//!   and a trade are held to the same rules whichever way they came.

use serde::Deserialize;
use serde_json::Value;

use super::wire::{self, Exact, unreadable};
use crate::ExchangeError;
use crate::model::futures::{
    CancelAttribution, ClientOrderId, FuturesFill, FuturesOrder, FuturesOrderStatus, OrderAck,
    OrderOrigin, RecordSource,
};
use crate::model::{InstrumentId, Price, Quantity, Side, TimestampMs, VenueOrderId, VenueTradeId};

/// The `positionSide` of an order in one-way mode.
pub(super) const ONE_WAY: &str = "BOTH";

/// How Binance begins the client ID of an order it places to liquidate a
/// position.
const LIQUIDATION_PREFIX: &str = "autoclose-";

/// How Binance begins the client ID of an order it places to deleverage
/// one.
const ADL_PREFIX: &str = "adl_autoclose";

/// The order an acknowledgement names.
#[derive(Debug, Deserialize)]
struct Named {
    symbol: String,
    #[serde(rename = "orderId")]
    order_id: u64,
    #[serde(rename = "clientOrderId")]
    client_order_id: String,
}

/// An order as `GET …/order` and `GET …/openOrders` report it.
#[derive(Debug, Deserialize)]
pub(super) struct OrderRow {
    pub(super) symbol: String,
    #[serde(rename = "orderId")]
    pub(super) order_id: u64,
    #[serde(rename = "clientOrderId")]
    pub(super) client_order_id: String,
    pub(super) side: String,
    #[serde(rename = "positionSide")]
    pub(super) position_side: String,
    pub(super) status: String,
    #[serde(rename = "origQty")]
    pub(super) orig_qty: Exact,
    #[serde(rename = "executedQty")]
    pub(super) executed_qty: Exact,
    /// 0 until something fills; an answer without it reports none.
    #[serde(rename = "avgPrice")]
    pub(super) avg_price: Option<Exact>,
    #[serde(rename = "reduceOnly")]
    pub(super) reduce_only: bool,
    #[serde(rename = "updateTime")]
    pub(super) update_time: TimestampMs,
}

/// A row of `GET …/userTrades`.
#[derive(Debug, Deserialize)]
pub(super) struct TradeRow {
    pub(super) symbol: String,
    pub(super) id: u64,
    #[serde(rename = "orderId")]
    pub(super) order_id: u64,
    pub(super) side: String,
    #[serde(rename = "positionSide")]
    pub(super) position_side: String,
    pub(super) price: Exact,
    pub(super) qty: Exact,
    pub(super) commission: Exact,
    #[serde(rename = "commissionAsset")]
    pub(super) commission_asset: String,
    #[serde(rename = "realizedPnl")]
    pub(super) realized_pnl: Exact,
    #[serde(rename = "marginAsset")]
    pub(super) margin_asset: String,
    pub(super) time: TimestampMs,
}

/// One trade read: when it was made and Binance's number for it, which a
/// list of trades is ordered by, and the fill itself.
#[derive(Debug)]
pub(super) struct Trade {
    pub(super) time_ms: TimestampMs,
    pub(super) id: u64,
    pub(super) fill: FuturesFill,
}

/// What `answer` acknowledges, which must be the order sent as `id` on
/// `symbol`: the order's IDs, acknowledged at `at_ms`. `Err` says why the
/// answer is none that can be read.
pub(super) fn acknowledged(
    answer: Value,
    symbol: &str,
    id: &ClientOrderId,
    at_ms: TimestampMs,
) -> Result<OrderAck, String> {
    let named: Named = serde_json::from_value(answer).map_err(|err| err.to_string())?;
    let sent = id.to_string();
    if named.symbol != symbol || named.client_order_id != sent {
        return Err(format!(
            "it names the order {} of {}, and {sent} of {symbol} was sent",
            named.client_order_id, named.symbol
        ));
    }
    let venue_order_id = VenueOrderId::new(named.order_id.to_string())
        .map_err(|err| format!("it names no order id: {err}"))?;
    Ok(OrderAck {
        client_order_id: id.clone(),
        venue_order_id: Some(venue_order_id),
        acknowledged_at_ms: at_ms,
    })
}

fn side(word: &str, what: &str) -> Result<Side, ExchangeError> {
    match word {
        "BUY" => Ok(Side::Buy),
        "SELL" => Ok(Side::Sell),
        other => Err(unreadable(format!(
            "binance gave {what} the side {other:?}"
        ))),
    }
}

/// Refuses what only an account in hedge mode has: an order, a stop or a
/// trade of one position side.
pub(super) fn one_way(position_side: &str, what: &str) -> Result<(), ExchangeError> {
    if position_side == ONE_WAY {
        return Ok(());
    }
    Err(unreadable(format!(
        "binance reports {what} on the {position_side} position side, which only an account in \
         hedge mode has: QuantForge trades one-way mode alone, and never switches the mode itself"
    )))
}

/// Who placed the order that carries `client_id`.
fn origin(client_id: &str) -> OrderOrigin {
    if client_id.starts_with(LIQUIDATION_PREFIX) {
        OrderOrigin::Liquidation
    } else if client_id.starts_with(ADL_PREFIX) {
        OrderOrigin::Adl
    } else {
        OrderOrigin::Client
    }
}

fn status(word: &str, symbol: &str) -> Result<FuturesOrderStatus, ExchangeError> {
    Ok(match word {
        "NEW" => FuturesOrderStatus::New,
        "PARTIALLY_FILLED" => FuturesOrderStatus::PartiallyFilled,
        "FILLED" => FuturesOrderStatus::Filled,
        "CANCELED" => FuturesOrderStatus::Canceled(CancelAttribution::Unattributed),
        "REJECTED" => FuturesOrderStatus::Rejected,
        "EXPIRED" | "EXPIRED_IN_MATCH" => FuturesOrderStatus::Expired,
        other => {
            return Err(unreadable(format!(
                "binance gave an order of {symbol} the status {other:?}, which neither line's \
                 documentation lists"
            )));
        }
    })
}

/// An order of `instrument` as Binance reports it in `row`.
pub(super) fn order(instrument: &InstrumentId, row: Value) -> Result<FuturesOrder, ExchangeError> {
    order_of(instrument, wire::decode(row, "order")?, RecordSource::Query)
}

/// An order of `instrument` as `row` states it, which came from `source`.
pub(super) fn order_of(
    instrument: &InstrumentId,
    row: OrderRow,
    source: RecordSource,
) -> Result<FuturesOrder, ExchangeError> {
    let symbol = instrument.symbol.as_str();
    if row.symbol != symbol {
        return Err(unreadable(format!(
            "binance answered with an order of {}, and {symbol}'s was asked for",
            row.symbol
        )));
    }
    let what = format!("the order {} of {symbol}", row.order_id);
    one_way(&row.position_side, &what)?;
    let status = status(&row.status, symbol)?;
    let quantity = |amount: Exact| Quantity::for_category(instrument.category(), amount.0);
    let filled = quantity(row.executed_qty)?;
    let says_filled = matches!(
        status,
        FuturesOrderStatus::PartiallyFilled | FuturesOrderStatus::Filled
    );
    if says_filled && filled.is_zero() {
        return Err(unreadable(format!(
            "binance reports {what} as {} with nothing filled",
            row.status
        )));
    }
    let average_price = match row.avg_price {
        Some(price) if !price.0.is_zero() => Some(Price::new(price.0).map_err(|_| {
            unreadable(format!(
                "binance gave {what} an average price of {}",
                price.0
            ))
        })?),
        _ => None,
    };
    Ok(FuturesOrder {
        instrument: instrument.clone(),
        venue_order_id: VenueOrderId::new(row.order_id.to_string())?,
        origin: origin(&row.client_order_id),
        client_id: Some(row.client_order_id).filter(|id| !id.is_empty()),
        side: side(&row.side, &what)?,
        reduce_only: row.reduce_only,
        status,
        requested: quantity(row.orig_qty)?,
        filled,
        average_price,
        source,
        updated_at_ms: row.update_time,
    })
}

/// A trade of `instrument` as Binance reports it in `row`.
pub(super) fn trade(instrument: &InstrumentId, row: Value) -> Result<Trade, ExchangeError> {
    trade_of(instrument, wire::decode(row, "trade")?, None)
}

/// A trade of `instrument` as `row` states it. One that an event of the
/// account's stream reported comes with `stream`, the client ID of its
/// order, which says who placed that; a row of the account's trades says
/// neither.
pub(super) fn trade_of(
    instrument: &InstrumentId,
    row: TradeRow,
    stream: Option<&str>,
) -> Result<Trade, ExchangeError> {
    let symbol = instrument.symbol.as_str();
    if row.symbol != symbol {
        return Err(unreadable(format!(
            "binance answered with a trade of {}, and {symbol}'s were asked for",
            row.symbol
        )));
    }
    let what = format!("the trade {} of {symbol}", row.id);
    one_way(&row.position_side, &what)?;
    let settle = wire::asset(&row.margin_asset)?;
    if settle != instrument.settle {
        return Err(ExchangeError::InvalidRequest {
            message: format!(
                "binance margins {symbol} in {settle}, and the instrument is held as settled in {}",
                instrument.settle
            ),
        });
    }
    let price = Price::new(row.price.0)
        .map_err(|_| unreadable(format!("binance gave {what} a price of {}", row.price.0)))?;
    let quantity = Quantity::for_category(instrument.category(), row.qty.0)?;
    if quantity.is_zero() {
        return Err(unreadable(format!("binance reports {what} of nothing")));
    }
    let fill = FuturesFill {
        trade_id: VenueTradeId::new(row.id.to_string())?,
        venue_order_id: VenueOrderId::new(row.order_id.to_string())?,
        client_id: stream.filter(|id| !id.is_empty()).map(str::to_string),
        instrument: instrument.clone(),
        origin: stream.map_or(OrderOrigin::Client, origin),
        side: side(&row.side, &what)?,
        price,
        quantity,
        fee: row.commission.of(&wire::asset(&row.commission_asset)?),
        realized_pnl: Some(row.realized_pnl.of(&settle)),
        time_ms: row.time,
        source: if stream.is_some() {
            RecordSource::Stream
        } else {
            RecordSource::Query
        },
    };
    Ok(Trade {
        time_ms: row.time,
        id: row.id,
        fill,
    })
}
