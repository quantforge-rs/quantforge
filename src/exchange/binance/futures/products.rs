//! The two futures products the shared [`super::super::transport`] sends
//! for, and the wallet API's: each with the clock, the limits, the signing
//! and the error codes of its own documentation, and each line with the
//! paths it is asked at.

use super::super::errors as spot_errors;
use super::super::transport::{FuturesRules, OrderWindow, Product, Signing};
use super::errors;
use crate::model::ExchangeId;

/// What tells one of Binance's futures lines from the other.
#[derive(Debug)]
pub(in crate::exchange::binance) struct Line {
    pub(super) exchange: ExchangeId,
    pub(in crate::exchange::binance) product: Product,
    /// The signed read whose balances name the account.
    pub(super) balance_path: &'static str,
    pub(super) paths: Paths,
    /// What Binance's merged streams mark an event of this line with, `st`,
    /// where they mark one at all: both lines' streams come from either
    /// stream host since 2026-06-30.
    pub(super) symbol_type: u8,
}

/// Where a line is asked what [`super::reads`] and [`super::leverage`] read
/// and set, where [`super::orders`] and [`super::lookup`] send an order and
/// read one back, where [`super::stops`] holds a position's stop, where
/// [`super::income`] reads what the account was paid and charged, and where
/// [`super::listen_key`] asks for the key of the account's events. The two
/// APIs are laid out alike but for what `modes`, `account` and
/// `symbol_config` say.
#[derive(Debug)]
pub(super) struct Paths {
    /// Every instrument the line lists.
    pub(super) instruments: &'static str,
    /// The mark and index prices.
    pub(super) mark: &'static str,
    /// The best bid and ask.
    pub(super) book: &'static str,
    /// The candles of a contract's trades.
    pub(super) klines: &'static str,
    /// What an asset is worth in USD: USDⓈ-M's asset index, and on COIN-M
    /// the index price of a pair.
    pub(super) usd_index: &'static str,
    pub(super) positions: &'static str,
    /// The whole account: USDⓈ-M's states its USD pool, COIN-M's each
    /// position's notional and margin.
    pub(super) account: &'static str,
    /// The position mode: with the multi-assets mode on USDⓈ-M, alone on
    /// COIN-M.
    pub(super) modes: &'static str,
    /// Each symbol's margin type and leverage, which COIN-M says with its
    /// positions.
    pub(super) symbol_config: Option<&'static str>,
    pub(super) brackets: &'static str,
    pub(super) fees: &'static str,
    /// Where a leverage is set.
    pub(super) leverage: &'static str,
    /// The open ordinary orders and the open conditional ones.
    pub(super) open_orders: &'static str,
    pub(super) open_stops: &'static str,
    /// One ordinary order: placed with POST, read back with GET and
    /// cancelled with DELETE.
    pub(super) order: &'static str,
    /// The account's own trades of a symbol.
    pub(super) trades: &'static str,
    /// One conditional order of the algo order API, which a position's stop
    /// is: placed with POST, read back with GET and cancelled with DELETE.
    pub(super) stop: &'static str,
    /// The orders Binance itself placed to liquidate or to deleverage a
    /// position.
    pub(super) forced_orders: &'static str,
    /// What the account was paid and charged: funding, fees, realized PnL.
    pub(super) income: &'static str,
    /// The key the account's stream of events is opened by: asked for with
    /// POST, and kept with PUT.
    pub(super) listen_key: &'static str,
}

/// The header of the request weight the IP has used on both lines.
const USED_WEIGHT_HEADER: &str = "x-mbx-used-weight-1m";

/// The IP's request weight a minute, on both lines together. It is
/// mainnet's; the demo system allows more, and is held to the same.
const WEIGHT_PER_MINUTE: u32 = 2_400;

/// The new orders Binance takes from an account, on both lines together.
const ORDER_WINDOWS: &[OrderWindow] = &[
    OrderWindow {
        length_ms: 10_000,
        limit: 300,
        count_header: "x-mbx-order-count-10s",
    },
    OrderWindow {
        length_ms: 60_000,
        limit: 1_200,
        count_header: "x-mbx-order-count-1m",
    },
];

/// USDⓈ-M futures as the transport sees them. Neither futures API says how a
/// parameter outside ASCII is encoded before it is signed, so both are
/// signed as Spot is, over exactly what is sent.
pub(in crate::exchange::binance) static LINEAR: Line = Line {
    exchange: ExchangeId::BinanceLinear,
    product: Product {
        name: "usd-m futures",
        time_path: "fapi/v1/time",
        used_weight_header: USED_WEIGHT_HEADER,
        weight_per_minute: WEIGHT_PER_MINUTE,
        signing: Signing::PercentEncodedQuery,
        classify: errors::classify_linear,
        ws_api_hosts: &[],
        futures: Some(FuturesRules {
            order_windows: ORDER_WINDOWS,
        }),
    },
    balance_path: "fapi/v3/balance",
    paths: Paths {
        instruments: "fapi/v1/exchangeInfo",
        mark: "fapi/v1/premiumIndex",
        book: "fapi/v1/ticker/bookTicker",
        klines: "fapi/v1/klines",
        usd_index: "fapi/v1/assetIndex",
        positions: "fapi/v3/positionRisk",
        account: "fapi/v3/account",
        modes: "fapi/v1/accountConfig",
        symbol_config: Some("fapi/v1/symbolConfig"),
        brackets: "fapi/v1/leverageBracket",
        fees: "fapi/v1/commissionRate",
        leverage: "fapi/v1/leverage",
        open_orders: "fapi/v1/openOrders",
        open_stops: "fapi/v1/openAlgoOrders",
        order: "fapi/v1/order",
        trades: "fapi/v1/userTrades",
        stop: "fapi/v1/algoOrder",
        forced_orders: "fapi/v1/forceOrders",
        income: "fapi/v1/income",
        listen_key: "fapi/v1/listenKey",
    },
    symbol_type: 1,
};

/// COIN-M futures, counted together with [`LINEAR`].
pub(in crate::exchange::binance) static INVERSE: Line = Line {
    exchange: ExchangeId::BinanceInverse,
    product: Product {
        name: "coin-m futures",
        time_path: "dapi/v1/time",
        used_weight_header: USED_WEIGHT_HEADER,
        weight_per_minute: WEIGHT_PER_MINUTE,
        signing: Signing::PercentEncodedQuery,
        classify: errors::classify_inverse,
        ws_api_hosts: &[],
        futures: Some(FuturesRules {
            order_windows: ORDER_WINDOWS,
        }),
    },
    balance_path: "dapi/v1/balance",
    paths: Paths {
        instruments: "dapi/v1/exchangeInfo",
        mark: "dapi/v1/premiumIndex",
        book: "dapi/v1/ticker/bookTicker",
        klines: "dapi/v1/klines",
        usd_index: "dapi/v1/premiumIndex",
        positions: "dapi/v1/positionRisk",
        account: "dapi/v1/account",
        modes: "dapi/v1/positionSide/dual",
        symbol_config: None,
        brackets: "dapi/v2/leverageBracket",
        fees: "dapi/v1/commissionRate",
        leverage: "dapi/v1/leverage",
        open_orders: "dapi/v1/openOrders",
        open_stops: "dapi/v1/openAlgoOrders",
        order: "dapi/v1/order",
        trades: "dapi/v1/userTrades",
        stop: "dapi/v1/algoOrder",
        forced_orders: "dapi/v1/forceOrders",
        income: "dapi/v1/income",
        listen_key: "dapi/v1/listenKey",
    },
    symbol_type: 2,
};

/// The wallet API's one read that says what kind of account a key opens.
pub(super) const ACCOUNT_INFO_PATH: &str = "sapi/v1/account/info";

/// The wallet API as the transport sees it: served beside Spot, timed by
/// Spot's clock and refusing in Spot's codes, with a request weight of its
/// own, 12,000 a minute for an IP on each of its endpoints. It is held to
/// the futures rules: a transport for it is never confirmed, so it sends
/// nothing but reads, and through no proxy to a stand-in.
pub(in crate::exchange::binance) static WALLET: Product = Product {
    name: "wallet api",
    time_path: "api/v3/time",
    used_weight_header: "x-sapi-used-ip-weight-1m",
    weight_per_minute: 12_000,
    signing: Signing::PercentEncodedQuery,
    classify: spot_errors::classify,
    ws_api_hosts: &[],
    futures: Some(FuturesRules { order_windows: &[] }),
};
