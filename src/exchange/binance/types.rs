//! Binance wire DTOs: the exact shapes the REST API returns, and the frames
//! of its market streams and of its WebSocket API. Field names are camelCase
//! on the wire, single letters in an event, and always bridged with
//! `#[serde(rename)]`; the mapping onto domain types lives in
//! [`super::convert`], and an account event's in [`super::user_data`].

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Deserialize)]
pub(super) struct BinanceApiError {
    pub(super) code: i64,
    pub(super) msg: String,
}

/// A cancel-replace's halves: each one's result, `SUCCESS`, `FAILURE` or
/// `NOT_ATTEMPTED`, with its order, its error, or nothing.
#[derive(Debug, Deserialize)]
pub(super) struct BinanceCancelReplace {
    #[serde(rename = "cancelResult")]
    pub(super) cancel_result: String,
    #[serde(rename = "newOrderResult")]
    pub(super) new_order_result: String,
    #[serde(rename = "cancelResponse")]
    pub(super) cancel_response: Option<Value>,
    #[serde(rename = "newOrderResponse")]
    pub(super) new_order_response: Option<Value>,
}

/// A symbol's best bid and ask, as `ticker/bookTicker` reports them.
#[derive(Debug, Deserialize)]
pub(super) struct BinanceBookTicker {
    pub(super) symbol: String,
    #[serde(rename = "bidPrice")]
    pub(super) bid_price: String,
    #[serde(rename = "bidQty")]
    pub(super) bid_qty: String,
    #[serde(rename = "askPrice")]
    pub(super) ask_price: String,
    #[serde(rename = "askQty")]
    pub(super) ask_qty: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct BinanceExchangeInfoResponse {
    pub(super) symbols: Vec<BinanceSymbolInfo>,
}

#[derive(Debug, Deserialize)]
pub(super) struct BinanceSymbolInfo {
    pub(super) symbol: String,
    #[serde(rename = "baseAsset")]
    pub(super) base_asset: String,
    #[serde(rename = "quoteAsset")]
    pub(super) quote_asset: String,
    pub(super) filters: Vec<Value>,
}

#[derive(Debug, Deserialize)]
pub(super) struct BinanceAccountResponse {
    pub(super) balances: Vec<BinanceBalance>,
}

#[derive(Debug, Deserialize)]
pub(super) struct BinanceBalance {
    pub(super) asset: String,
    pub(super) free: String,
    pub(super) locked: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct BinanceAccountTrade {
    pub(super) symbol: String,
    pub(super) id: i64,
    #[serde(rename = "orderId")]
    pub(super) order_id: i64,
    pub(super) price: String,
    pub(super) qty: String,
    #[serde(rename = "quoteQty")]
    pub(super) quote_qty: String,
    pub(super) commission: String,
    #[serde(rename = "commissionAsset")]
    pub(super) commission_asset: String,
    pub(super) time: i64,
    #[serde(rename = "isBuyer")]
    pub(super) is_buyer: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct BinanceFill {
    pub(super) price: String,
    pub(super) qty: String,
    pub(super) commission: String,
    #[serde(rename = "commissionAsset")]
    pub(super) commission_asset: Option<String>,
    #[serde(rename = "tradeId")]
    pub(super) trade_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub(super) struct BinanceOrderResponse {
    pub(super) symbol: String,
    #[serde(rename = "orderId")]
    pub(super) order_id: Option<i64>,
    #[serde(rename = "clientOrderId")]
    pub(super) client_order_id: Option<String>,
    /// The order's own client ID in a cancel's answer, whose
    /// `clientOrderId` is the cancel's.
    #[serde(rename = "origClientOrderId")]
    pub(super) orig_client_order_id: Option<String>,
    pub(super) side: String,
    #[serde(rename = "type")]
    pub(super) order_type: String,
    pub(super) status: Option<String>,
    #[serde(rename = "origQty")]
    pub(super) orig_qty: Option<String>,
    #[serde(rename = "origQuoteOrderQty")]
    pub(super) orig_quote_order_qty: Option<String>,
    // Absent fields stay `None`: an ACK-style response that omits fill data
    // must remain distinguishable from a response reporting a zero fill.
    #[serde(rename = "executedQty")]
    pub(super) executed_qty: Option<String>,
    #[serde(rename = "cummulativeQuoteQty", alias = "cumulativeQuoteQty")]
    pub(super) cumulative_quote_qty: Option<String>,
    #[serde(rename = "transactTime")]
    pub(super) transact_time: Option<i64>,
    pub(super) fills: Option<Vec<BinanceFill>>,
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct BinanceKlineRow(
    pub(super) i64,
    pub(super) String,
    pub(super) String,
    pub(super) String,
    pub(super) String,
    pub(super) String,
    pub(super) i64,
    pub(super) String,
    pub(super) u64,
    pub(super) String,
    pub(super) String,
    pub(super) String,
);

#[derive(Debug, Deserialize)]
pub(super) struct BinanceServerTime {
    #[serde(rename = "serverTime")]
    pub(super) server_time: i64,
}

/// A frame of a combined stream: the stream it belongs to, and that
/// stream's own event.
#[derive(Debug, Deserialize)]
pub(super) struct BinanceStreamFrame {
    pub(super) stream: String,
    pub(super) data: Value,
}

/// What every event on a stream says first: what kind of event it is.
#[derive(Debug, Deserialize)]
pub(super) struct BinanceStreamEvent {
    #[serde(rename = "e")]
    pub(super) event_type: String,
}

/// A `kline` event: the candle of `<symbol>@kline_<interval>` as it stands.
#[derive(Debug, Deserialize)]
pub(super) struct BinanceKlineEvent {
    #[serde(rename = "s")]
    pub(super) symbol: String,
    #[serde(rename = "k")]
    pub(super) kline: BinanceStreamKline,
}

/// A candle on the kline stream, `x` saying whether it has closed. The
/// fields the klines page also carries are read; the rest are left.
#[derive(Debug, Deserialize)]
pub(super) struct BinanceStreamKline {
    #[serde(rename = "t")]
    pub(super) open_time: i64,
    #[serde(rename = "T")]
    pub(super) close_time: i64,
    #[serde(rename = "i")]
    pub(super) interval: String,
    #[serde(rename = "o")]
    pub(super) open: String,
    #[serde(rename = "c")]
    pub(super) close: String,
    #[serde(rename = "h")]
    pub(super) high: String,
    #[serde(rename = "l")]
    pub(super) low: String,
    #[serde(rename = "v")]
    pub(super) volume: String,
    #[serde(rename = "n")]
    pub(super) trades: u64,
    #[serde(rename = "x")]
    pub(super) closed: bool,
}

/// A frame of the WebSocket API: the answer to a call, by the `id` the call
/// carried, with an HTTP status and a result or an error; or an event,
/// under the subscription that brings it.
#[derive(Debug, Deserialize)]
pub(super) struct BinanceWsApiFrame {
    pub(super) id: Option<Value>,
    pub(super) status: Option<u16>,
    pub(super) result: Option<Value>,
    pub(super) error: Option<BinanceWsApiError>,
    #[serde(rename = "rateLimits")]
    pub(super) rate_limits: Option<Vec<BinanceRateLimit>>,
    #[serde(rename = "subscriptionId")]
    pub(super) subscription_id: Option<i64>,
    pub(super) event: Option<Value>,
}

/// Why a call of the WebSocket API was refused, with the times a 429 or a
/// 418 adds.
#[derive(Debug, Deserialize)]
pub(super) struct BinanceWsApiError {
    pub(super) code: i64,
    pub(super) msg: String,
    pub(super) data: Option<BinanceRetryAfter>,
}

/// When a call may be made again, beside the exchange's time as it answered.
#[derive(Debug, Deserialize)]
pub(super) struct BinanceRetryAfter {
    #[serde(rename = "serverTime")]
    pub(super) server_time: Option<i64>,
    #[serde(rename = "retryAfter")]
    pub(super) retry_after: Option<i64>,
}

/// One of the limits an answer of the WebSocket API reports, and how much
/// of it is used.
#[derive(Debug, Deserialize)]
pub(super) struct BinanceRateLimit {
    #[serde(rename = "rateLimitType")]
    pub(super) limit_type: String,
    pub(super) interval: String,
    #[serde(rename = "intervalNum")]
    pub(super) interval_num: u32,
    pub(super) count: u32,
}

/// The answer to a user data subscription.
#[derive(Debug, Deserialize)]
pub(super) struct BinanceSubscribed {
    #[serde(rename = "subscriptionId")]
    pub(super) subscription_id: i64,
}

/// An `executionReport`: an order as a change left it, with the trade that
/// made the change where one did.
#[derive(Debug, Deserialize)]
pub(super) struct BinanceExecutionReport {
    #[serde(rename = "s")]
    pub(super) symbol: String,
    /// The order's client ID, or the cancel's own where the order was
    /// cancelled: the order's is then `orig_client_order_id`.
    #[serde(rename = "c")]
    pub(super) client_order_id: String,
    #[serde(rename = "C")]
    pub(super) orig_client_order_id: Option<String>,
    #[serde(rename = "S")]
    pub(super) side: String,
    #[serde(rename = "o")]
    pub(super) order_type: String,
    #[serde(rename = "q")]
    pub(super) qty: String,
    #[serde(rename = "Q")]
    pub(super) quote_order_qty: Option<String>,
    #[serde(rename = "x")]
    pub(super) execution_type: String,
    #[serde(rename = "X")]
    pub(super) status: String,
    #[serde(rename = "i")]
    pub(super) order_id: i64,
    #[serde(rename = "l")]
    pub(super) last_qty: String,
    #[serde(rename = "L")]
    pub(super) last_price: String,
    #[serde(rename = "Y")]
    pub(super) last_quote_qty: String,
    #[serde(rename = "z")]
    pub(super) executed_qty: String,
    #[serde(rename = "Z")]
    pub(super) cumulative_quote_qty: String,
    #[serde(rename = "n")]
    pub(super) commission: Option<String>,
    #[serde(rename = "N")]
    pub(super) commission_asset: Option<String>,
    #[serde(rename = "t")]
    pub(super) trade_id: i64,
    #[serde(rename = "T")]
    pub(super) transact_time: i64,
}

/// An `outboundAccountPosition`: the balances an event may have changed, as
/// they stand.
#[derive(Debug, Deserialize)]
pub(super) struct BinanceAccountPosition {
    #[serde(rename = "u")]
    pub(super) updated: i64,
    #[serde(rename = "B")]
    pub(super) balances: Vec<BinanceEventBalance>,
}

#[derive(Debug, Deserialize)]
pub(super) struct BinanceEventBalance {
    #[serde(rename = "a")]
    pub(super) asset: String,
    #[serde(rename = "f")]
    pub(super) free: String,
    #[serde(rename = "l")]
    pub(super) locked: String,
}

/// A `balanceUpdate` or an `externalLockUpdate`: funds of one asset that
/// moved outside trading.
#[derive(Debug, Deserialize)]
pub(super) struct BinanceFundsMoved {
    #[serde(rename = "a")]
    pub(super) asset: String,
    #[serde(rename = "T")]
    pub(super) time: i64,
}
