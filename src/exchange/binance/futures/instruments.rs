//! A line's instruments as its `exchangeInfo` lists them, read into the
//! shared contract ([`FuturesInstrument`]): what kind of contract each is
//! and whether it trades, its base, quote and settlement assets, an inverse
//! contract's face value, and its rules in the unit its family trades in.
//!
//! - **The grid** is `PRICE_FILTER`'s tick and the steps of `LOT_SIZE` and
//!   `MARKET_LOT_SIZE`, never `pricePrecision` or `quantityPrecision`, which
//!   Binance says not to use for them.
//! - **The status** is `status` on USDⓈ-M and `contractStatus` on COIN-M:
//!   only `TRADING` trades, and any other word is kept as Binance wrote it.
//! - **The kind** is `contractType`: `PERPETUAL`, `TRADIFI_PERPETUAL`, or a
//!   contract that delivers on its `deliveryDate`, whatever Binance calls it.
//! - **A perpetual's `deliveryDate`** is the day it is to be delisted, and
//!   the year 2100 while none is scheduled.
//! - **A minimum notional** is USDⓈ-M's `MIN_NOTIONAL`, in the quote asset.
//!   COIN-M documents no such filter.
//! - **No leverage range** is listed: Binance serves an account its own
//!   brackets, to signed requests alone.
//!
//! An instrument whose listing cannot be read, or that the contract refuses,
//! is left out with a warning and never fails the list: the demo lists a
//! contract with a tick of 0. One a policy names is then reported as not
//! listed, and nothing trades on rules that were not read.

use serde::Deserialize;
use serde_json::Value;
use tracing::warn;

use super::wire::{self, Exact, unreadable};
use crate::ExchangeError;
use crate::model::futures::{
    ContractKind, FaceValueSource, FuturesInstrument, InstrumentSpec, InverseContract,
    TradingStatus,
};
use crate::model::{
    Category, ExchangeId, FaceValue, InstrumentId, Money, Price, Quantity, TimestampMs,
};
use rust_decimal::Decimal;

/// 2100-12-25T08:00:00Z: where Binance dates the delivery of a perpetual
/// that is not to be delisted. The demo dates two of its own later, by two
/// seconds and by an hour, so any date from here on is none.
const NO_DELIVERY_MS: TimestampMs = 4_133_404_800_000;

#[derive(Debug, Deserialize)]
struct ExchangeInfo {
    symbols: Vec<Value>,
}

#[derive(Debug, Deserialize)]
struct Listed {
    #[serde(rename = "contractType")]
    contract_type: String,
    #[serde(rename = "deliveryDate")]
    delivery_date: TimestampMs,
    /// USDⓈ-M's word for whether it trades.
    status: Option<String>,
    /// COIN-M's.
    #[serde(rename = "contractStatus")]
    contract_status: Option<String>,
    #[serde(rename = "baseAsset")]
    base_asset: String,
    #[serde(rename = "quoteAsset")]
    quote_asset: String,
    #[serde(rename = "marginAsset")]
    margin_asset: String,
    /// What one COIN-M contract is worth, in USD.
    #[serde(rename = "contractSize")]
    contract_size: Option<u64>,
    filters: Vec<Filter>,
}

#[derive(Debug, Deserialize)]
struct Filter {
    #[serde(rename = "filterType")]
    kind: String,
    #[serde(rename = "tickSize")]
    tick_size: Option<Exact>,
    #[serde(rename = "stepSize")]
    step_size: Option<Exact>,
    #[serde(rename = "minQty")]
    min_qty: Option<Exact>,
    #[serde(rename = "maxQty")]
    max_qty: Option<Exact>,
    notional: Option<Exact>,
}

/// A listed symbol with the asset it is margined in, and nothing else of it.
#[derive(Debug, Deserialize)]
struct Margined {
    symbol: String,
    #[serde(rename = "marginAsset")]
    margin_asset: String,
}

#[derive(Debug, Deserialize)]
struct MarginedList {
    symbols: Vec<Margined>,
}

/// The asset each symbol `answer` lists settles in, for a line whose
/// positions do not say it themselves.
pub(super) fn settlement_assets(answer: Value) -> Result<Vec<(String, String)>, ExchangeError> {
    let list: MarginedList = wire::decode(answer, "instrument list")?;
    Ok(list
        .symbols
        .into_iter()
        .map(|listed| (listed.symbol, listed.margin_asset))
        .collect())
}

/// An instrument that was left out, and why.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct LeftOut {
    pub(super) symbol: String,
    pub(super) reason: String,
}

/// Every instrument `answer` lists that the shared contract holds, each
/// observed at `observed_at_ms`, with a warning for each one left out.
pub(super) fn listed(
    exchange: ExchangeId,
    answer: Value,
    observed_at_ms: TimestampMs,
) -> Result<Vec<FuturesInstrument>, ExchangeError> {
    let (instruments, left_out) = read(exchange, answer, observed_at_ms)?;
    for LeftOut { symbol, reason } in left_out {
        warn!(
            exchange = %exchange,
            symbol = %symbol,
            "binance lists an instrument that cannot be read, so it is left out and nothing \
             trades it: {reason}"
        );
    }
    Ok(instruments)
}

/// The instruments that could be read, and the ones that could not. A list
/// of which none can be read is no instrument list.
pub(super) fn read(
    exchange: ExchangeId,
    answer: Value,
    observed_at_ms: TimestampMs,
) -> Result<(Vec<FuturesInstrument>, Vec<LeftOut>), ExchangeError> {
    let info: ExchangeInfo = wire::decode(answer, "instrument list")?;
    let mut instruments = Vec::with_capacity(info.symbols.len());
    let mut left_out = Vec::new();
    for row in info.symbols {
        let Some(symbol) = row
            .get("symbol")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            return Err(unreadable(
                "binance's instrument list holds an entry that names no symbol",
            ));
        };
        match instrument(exchange, &symbol, row, observed_at_ms) {
            Ok(instrument) => instruments.push(instrument),
            Err(err) => left_out.push(LeftOut {
                symbol,
                reason: err.to_string(),
            }),
        }
    }
    match (instruments.is_empty(), left_out.first()) {
        (true, Some(first)) => Err(unreadable(format!(
            "none of the {} instruments binance lists could be read; {}: {}",
            left_out.len(),
            first.symbol,
            first.reason
        ))),
        _ => Ok((instruments, left_out)),
    }
}

fn instrument(
    exchange: ExchangeId,
    symbol: &str,
    row: Value,
    observed_at_ms: TimestampMs,
) -> Result<FuturesInstrument, ExchangeError> {
    let listed: Listed = wire::decode(row, "instrument")?;
    let category = exchange.category();
    let quote = wire::asset(&listed.quote_asset)?;
    let contract = match listed.contract_type.as_str() {
        "PERPETUAL" => ContractKind::Perpetual,
        "TRADIFI_PERPETUAL" => ContractKind::TradFiPerpetual,
        _ => ContractKind::Dated {
            delivery_ms: listed.delivery_date,
        },
    };
    let delisting = match contract {
        ContractKind::Perpetual | ContractKind::TradFiPerpetual => {
            (listed.delivery_date < NO_DELIVERY_MS).then_some(listed.delivery_date)
        }
        ContractKind::Dated { .. } => None,
    };
    let status = match category {
        Category::Inverse => listed.contract_status.as_deref(),
        Category::Spot | Category::Linear => listed.status.as_deref(),
    };
    let status = match status.ok_or_else(|| unreadable("it states no status"))? {
        "TRADING" => TradingStatus::Trading,
        other => TradingStatus::Other(other.to_string()),
    };
    let inverse = match category {
        Category::Inverse => {
            let size = listed
                .contract_size
                .ok_or_else(|| unreadable("it states no contractSize"))?;
            Some(InverseContract {
                face_value: FaceValue::new(Decimal::from(size))?,
                source: FaceValueSource::Metadata,
            })
        }
        Category::Spot | Category::Linear => None,
    };
    let filter = |kind: &str| {
        let found = listed.filters.iter().find(|filter| filter.kind == kind);
        found.ok_or_else(|| unreadable(format!("it has no {kind} filter")))
    };
    let stated = |value: Option<Exact>, field: &str| {
        value.ok_or_else(|| unreadable(format!("a filter of it states no {field}")))
    };
    let quantity = |value: Option<Exact>, field: &str| -> Result<Quantity, ExchangeError> {
        Ok(Quantity::for_category(category, stated(value, field)?.0)?)
    };
    let (lot, market) = (filter("LOT_SIZE")?, filter("MARKET_LOT_SIZE")?);
    let tick = stated(filter("PRICE_FILTER")?.tick_size, "tickSize")?;
    let min_notional = match category {
        Category::Linear => filter("MIN_NOTIONAL").ok(),
        Category::Spot | Category::Inverse => None,
    };
    let min_notional = match min_notional {
        Some(filter) => Some(Money::new(
            stated(filter.notional, "notional")?.0,
            quote.clone(),
        )),
        None => None,
    };
    let spec = InstrumentSpec {
        id: InstrumentId::new(
            exchange,
            wire::symbol(symbol)?,
            wire::asset(&listed.margin_asset)?,
        ),
        base: wire::asset(&listed.base_asset)?,
        quote,
        contract,
        status,
        delist_at_ms: delisting,
        inverse,
        tick: Price::new(tick.0)?,
        step: quantity(lot.step_size, "stepSize")?,
        market_step: quantity(market.step_size, "stepSize")?,
        min_qty: quantity(lot.min_qty, "minQty")?,
        market_min_qty: quantity(market.min_qty, "minQty")?,
        market_max_qty: quantity(market.max_qty, "maxQty")?,
        min_notional,
        leverage: None,
        observed_at_ms,
    };
    Ok(FuturesInstrument::try_from(spec)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn linear(symbol: &str, tick: &str) -> Value {
        json!({
            "symbol": symbol, "contractType": "PERPETUAL", "deliveryDate": 4_133_404_800_000_i64,
            "status": "TRADING", "baseAsset": "SOL", "quoteAsset": "USDT", "marginAsset": "USDT",
            "filters": [
                { "filterType": "PRICE_FILTER", "tickSize": tick },
                { "filterType": "LOT_SIZE", "stepSize": "0.01", "minQty": "0.01" },
                { "filterType": "MARKET_LOT_SIZE", "stepSize": "0.01", "minQty": "0.01", "maxQty": "80000" },
                { "filterType": "MIN_NOTIONAL", "notional": "5" },
                { "filterType": "MAX_NUM_ORDERS", "limit": 200 }
            ]
        })
    }

    fn read_linear(rows: Value) -> Result<(Vec<FuturesInstrument>, Vec<LeftOut>), ExchangeError> {
        read(ExchangeId::BinanceLinear, json!({ "symbols": rows }), 7)
    }

    #[test]
    fn an_unreadable_instrument_is_left_out_by_name_and_the_rest_are_listed() {
        let rows = json!([linear("SOLUSDT", "0.0100"), linear("ELSAUSDT", "0")]);
        let (instruments, left_out) = read_linear(rows).expect("a list");
        assert_eq!(instruments.len(), 1);
        assert_eq!(instruments[0].spec().tick.to_string(), "0.0100");
        assert_eq!(instruments[0].spec().observed_at_ms, 7);
        assert_eq!(
            left_out,
            [LeftOut {
                symbol: "ELSAUSDT".to_string(),
                reason: "invalid response: invalid price 0: must be positive".to_string(),
            }]
        );
    }

    #[test]
    fn a_list_of_which_nothing_can_be_read_is_an_error_and_an_empty_one_is_not() {
        let error = read_linear(json!([linear("A", "0"), linear("B", "0")])).expect_err("none");
        assert_eq!(
            error.to_string(),
            "invalid response: none of the 2 instruments binance lists could be read; A: invalid \
             response: invalid price 0: must be positive"
        );
        let (instruments, left_out) = read_linear(json!([])).expect("an empty list");
        assert!(instruments.is_empty() && left_out.is_empty());
        for no_list in [json!({}), json!({ "symbols": [{ "pair": "BTCUSDT" }] })] {
            let error = read(ExchangeId::BinanceLinear, no_list, 7).expect_err("no list");
            assert_eq!(error.kind(), crate::ExchangeErrorKind::InvalidResponse);
        }
    }

    #[test]
    fn a_symbols_settlement_asset_is_its_margin_asset() {
        let answer = json!({ "symbols": [
            { "symbol": "BTCUSD_PERP", "marginAsset": "BTC", "pair": "BTCUSD" },
            { "symbol": "ETHUSD_PERP", "marginAsset": "ETH" },
        ] });
        let assets = settlement_assets(answer).expect("assets");
        assert_eq!(
            assets,
            [
                ("BTCUSD_PERP".to_string(), "BTC".to_string()),
                ("ETHUSD_PERP".to_string(), "ETH".to_string())
            ]
        );
        assert!(settlement_assets(json!({ "symbols": [{ "symbol": "BTCUSD_PERP" }] })).is_err());
    }

    #[test]
    fn a_line_reads_its_own_status_field_and_needs_its_own_filters() {
        let mut by_coin_m_word = linear("SOLUSDT", "0.01");
        by_coin_m_word["contractStatus"] = by_coin_m_word["status"].take();
        let mut without_lot = linear("SOLUSDT", "0.01");
        without_lot["filters"] = json!([{ "filterType": "PRICE_FILTER", "tickSize": "0.01" }]);
        for (row, reason) in [
            (by_coin_m_word, "invalid response: it states no status"),
            (without_lot, "invalid response: it has no LOT_SIZE filter"),
        ] {
            let (_, left_out) = read_linear(json!([linear("ADAUSDT", "0.01"), row])).expect("list");
            assert_eq!(left_out[0].reason, reason);
        }
    }
}
