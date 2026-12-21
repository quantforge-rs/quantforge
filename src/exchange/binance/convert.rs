//! Wire-to-domain mapping: turns the [`super::types`] DTOs into `SymbolRules`,
//! `ExchangeOrder`, a stream's `Candle` and the decimal fields they carry,
//! reporting every malformed field as an `ExchangeError::InvalidResponse`.

use rust_decimal::Decimal;
use serde_json::Value;
use tracing::warn;

use super::types::{BinanceOrderResponse, BinanceStreamKline, BinanceSymbolInfo};
use crate::{
    Candle, ExchangeError, ExchangeOrder, Fill, OrderStatus, Side, Symbol, SymbolRules,
    VenueOrderId, VenueTradeId,
};

/// A candle of the kline stream, with the fields the klines page gives it,
/// each decimal its text read exactly.
pub(super) fn parse_stream_candle(kline: &BinanceStreamKline) -> Result<Candle, ExchangeError> {
    Ok(Candle {
        open_time_ms: kline.open_time,
        close_time_ms: kline.close_time,
        open: parse_decimal(&kline.open, "k.o")?,
        high: parse_decimal(&kline.high, "k.h")?,
        low: parse_decimal(&kline.low, "k.l")?,
        close: parse_decimal(&kline.close, "k.c")?,
        volume: parse_decimal(&kline.volume, "k.v")?,
        trades: Some(kline.trades),
    })
}

pub(super) fn parse_symbol_rules(info: BinanceSymbolInfo) -> Result<SymbolRules, ExchangeError> {
    let mut rules = SymbolRules {
        symbol: Symbol::new(info.symbol)?,
        base_asset: info.base_asset,
        quote_asset: info.quote_asset,
        min_qty: None,
        max_qty: None,
        step_size: None,
        market_min_qty: None,
        market_max_qty: None,
        market_step_size: None,
        min_notional: None,
        tick_size: None,
        min_price: None,
        max_price: None,
    };

    for filter in info.filters {
        let Some(filter_type) = filter.get("filterType").and_then(Value::as_str) else {
            warn!(
                symbol = %rules.symbol,
                filter = %filter,
                "ignoring malformed exchange filter without a filterType"
            );
            continue;
        };

        match filter_type {
            "LOT_SIZE" => {
                rules.min_qty = parse_optional_filter_decimal(&filter, "minQty")?;
                rules.max_qty = parse_optional_filter_decimal(&filter, "maxQty")?;
                rules.step_size = parse_optional_filter_decimal(&filter, "stepSize")?;
            }
            "MARKET_LOT_SIZE" => {
                rules.market_min_qty = parse_optional_filter_decimal(&filter, "minQty")?;
                rules.market_max_qty = parse_optional_filter_decimal(&filter, "maxQty")?;
                rules.market_step_size = parse_optional_filter_decimal(&filter, "stepSize")?;
            }
            "MIN_NOTIONAL" => {
                rules.min_notional = parse_optional_filter_decimal(&filter, "minNotional")?;
            }
            "NOTIONAL" => {
                if rules.min_notional.is_none() {
                    rules.min_notional = parse_optional_filter_decimal(&filter, "minNotional")?;
                }
            }
            "PRICE_FILTER" => {
                rules.min_price = parse_optional_filter_decimal(&filter, "minPrice")?;
                rules.max_price = parse_optional_filter_decimal(&filter, "maxPrice")?;
                rules.tick_size = parse_optional_filter_decimal(&filter, "tickSize")?;
            }
            _ => {}
        }
    }

    Ok(rules)
}

fn parse_optional_filter_decimal(
    filter: &Value,
    field: &str,
) -> Result<Option<Decimal>, ExchangeError> {
    match filter.get(field).and_then(Value::as_str) {
        // Binance renders "no constraint" as "0.00000000" (observed on the
        // Spot testnet's MARKET_LOT_SIZE), and documents a zero in
        // PRICE_FILTER as the rule disabled. A non-positive limit is an
        // absent rule, not a zero-step rule: keeping the zero would make a
        // market order skip the LOT_SIZE fallback and hand quantity
        // rounding a zero step.
        Some(raw) => Ok(Some(parse_decimal(raw, field)?).filter(|value| *value > Decimal::ZERO)),
        None => Ok(None),
    }
}

pub(super) fn parse_order(raw: Value) -> Result<ExchangeOrder, ExchangeError> {
    let response: BinanceOrderResponse =
        serde_json::from_value(raw.clone()).map_err(|err| ExchangeError::InvalidResponse {
            message: format!("failed to decode order response: {err}; raw={raw}"),
        })?;

    let symbol = Symbol::new(response.symbol)?;
    let side = response.side.parse::<Side>()?;
    let fills = response
        .fills
        .map(|fills| {
            fills
                .into_iter()
                .map(|fill| {
                    Ok(Fill {
                        price: parse_decimal(&fill.price, "fill.price")?,
                        qty: parse_decimal(&fill.qty, "fill.qty")?,
                        commission: parse_decimal(&fill.commission, "fill.commission")?,
                        commission_asset: fill.commission_asset,
                        trade_id: fill
                            .trade_id
                            .map(|id| VenueTradeId::new(id.to_string()))
                            .transpose()?,
                    })
                })
                .collect::<Result<Vec<_>, ExchangeError>>()
        })
        .transpose()?;

    let requested_qty = match response.orig_qty {
        Some(value) => Some(parse_decimal(&value, "origQty")?),
        None => None,
    };
    let requested_quote_qty = match response.orig_quote_order_qty {
        Some(value) => {
            let parsed = parse_decimal(&value, "origQuoteOrderQty")?;
            if parsed > Decimal::ZERO {
                Some(parsed)
            } else {
                None
            }
        }
        None => None,
    };

    let executed_qty = response
        .executed_qty
        .as_deref()
        .map(|value| parse_decimal(value, "executedQty"))
        .transpose()?;
    let cumulative_quote_qty = response
        .cumulative_quote_qty
        .as_deref()
        .map(|value| parse_decimal(value, "cumulativeQuoteQty"))
        .transpose()?;
    let avg_price = average_price(executed_qty, cumulative_quote_qty);

    Ok(ExchangeOrder {
        symbol,
        side,
        order_type: response.order_type,
        status: OrderStatus::from_exchange(response.status.as_deref().unwrap_or("UNKNOWN")),
        order_id: response
            .order_id
            .map(|id| VenueOrderId::new(id.to_string()))
            .transpose()?,
        // A cancel's answer names the order by `origClientOrderId`, and
        // itself by `clientOrderId`: the report is the order's.
        client_order_id: response.orig_client_order_id.or(response.client_order_id),
        requested_qty,
        requested_quote_qty,
        executed_qty,
        cumulative_quote_qty,
        avg_price,
        transact_time_ms: response.transact_time,
        fills,
        raw,
    })
}

/// What an order that `executed` for `cumulative` in the quote asset paid
/// for each unit, where it executed and both are reported.
pub(super) fn average_price(
    executed: Option<Decimal>,
    cumulative: Option<Decimal>,
) -> Option<Decimal> {
    match (executed, cumulative) {
        (Some(executed), Some(cumulative)) if executed > Decimal::ZERO => {
            cumulative.checked_div(executed)
        }
        _ => None,
    }
}

pub(super) fn parse_decimal(raw: &str, field: &str) -> Result<Decimal, ExchangeError> {
    raw.parse::<Decimal>()
        .map_err(|err| ExchangeError::InvalidResponse {
            message: format!("failed to parse decimal field `{field}`: {err}"),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_order_maps_side_and_status() {
        let raw = serde_json::json!({
            "symbol": "BTCUSDT",
            "orderId": 7,
            "clientOrderId": "abc",
            "side": "BUY",
            "type": "MARKET",
            "status": "FILLED",
            "origQty": "0.01000000",
            "executedQty": "0.01000000",
            "cummulativeQuoteQty": "100.00000000",
            "transactTime": 1,
            "fills": []
        });

        let order = parse_order(raw).expect("order");
        assert_eq!(order.side, Side::Buy);
        assert_eq!(order.status, OrderStatus::Filled);
        assert_eq!(
            order.order_id,
            Some(VenueOrderId::new("7").expect("order id"))
        );
        assert_eq!(
            order.executed_qty,
            Some(Decimal::from_str_exact("0.01000000").expect("decimal"))
        );
        assert_eq!(order.fills, Some(Vec::new()));
    }

    // Binance answers a cancel with the cancel's own `clientOrderId`, made
    // up where none was sent, and the order's as `origClientOrderId`.
    #[test]
    fn a_cancels_answer_is_the_orders_report_under_the_orders_own_client_id() {
        let raw = serde_json::json!({
            "symbol": "BTCUSDT",
            "origClientOrderId": "qf-place-3k9x0b1c-1",
            "orderId": 4242,
            "orderListId": -1,
            "clientOrderId": "cancel-made-up-by-binance",
            "transactTime": 1792454460100_i64,
            "price": "30000.00000000",
            "origQty": "0.01000000",
            "executedQty": "0.00400000",
            "cummulativeQuoteQty": "120.00172000",
            "status": "CANCELED",
            "timeInForce": "GTC",
            "type": "LIMIT",
            "side": "BUY"
        });

        let order = parse_order(raw).expect("order");
        assert_eq!(
            order.client_order_id.as_deref(),
            Some("qf-place-3k9x0b1c-1")
        );
        assert_eq!(order.status, OrderStatus::Canceled);
        assert_eq!(
            order.executed_qty.map(|qty| qty.to_string()).as_deref(),
            Some("0.00400000")
        );
    }

    // A FULL response reports executed quantity, quote quantity, and fills;
    // everything downstream may rely on Some values here.
    #[test]
    fn parse_order_full_response_reports_fills_and_quantities() {
        let raw = serde_json::json!({
            "symbol": "BTCUSDT",
            "orderId": 7,
            "clientOrderId": "abc",
            "side": "BUY",
            "type": "MARKET",
            "status": "FILLED",
            "origQty": "0.01000000",
            "executedQty": "0.01000000",
            "cummulativeQuoteQty": "100.00000000",
            "transactTime": 1,
            "fills": [
                {"price": "10000.0", "qty": "0.01", "commission": "0.00001", "commissionAsset": "BTC", "tradeId": 42}
            ]
        });

        let order = parse_order(raw).expect("order");
        let fills = order.fills.as_ref().expect("fills reported");
        assert_eq!(fills.len(), 1);
        assert_eq!(fills[0].commission_asset.as_deref(), Some("BTC"));
        assert_eq!(
            order.net_base_qty_after_base_fees("BTC"),
            Some(Decimal::from_str_exact("0.00999").expect("decimal"))
        );
        assert_eq!(
            order.average_price(),
            Some(Decimal::from_str_exact("10000").expect("decimal"))
        );
    }

    // An ACK response carries no fill data at all: quantities and fills must
    // surface as None (not zero) so callers cannot mistake it for a zero fill.
    #[test]
    fn parse_order_ack_response_reports_missing_fields_as_none() {
        let raw = serde_json::json!({
            "symbol": "BTCUSDT",
            "orderId": 7,
            "clientOrderId": "abc",
            "side": "BUY",
            "type": "MARKET",
            "transactTime": 1
        });

        let order = parse_order(raw).expect("order");
        assert_eq!(order.executed_qty, None);
        assert_eq!(order.cumulative_quote_qty, None);
        assert_eq!(order.fills, None);
        assert_eq!(order.average_price(), None);
        assert_eq!(order.net_base_qty_after_base_fees("BTC"), None);
        assert_eq!(order.status, OrderStatus::Unknown);
    }

    #[test]
    fn parse_symbol_rules_reads_known_filters_and_skips_malformed_ones() {
        let info = BinanceSymbolInfo {
            symbol: "BTCUSDT".to_string(),
            base_asset: "BTC".to_string(),
            quote_asset: "USDT".to_string(),
            filters: vec![
                serde_json::json!({"filterType": "LOT_SIZE", "minQty": "0.001", "maxQty": "10", "stepSize": "0.001"}),
                serde_json::json!({"filterType": "NOTIONAL", "minNotional": "5"}),
                serde_json::json!({"minQty": "9.9"}),
                serde_json::json!({"filterType": "SOME_FUTURE_FILTER", "value": "1"}),
            ],
        };

        let rules = parse_symbol_rules(info).expect("rules");
        assert_eq!(
            rules.min_qty,
            Some(Decimal::from_str_exact("0.001").expect("decimal"))
        );
        assert_eq!(rules.max_qty, Some(Decimal::from(10)));
        assert_eq!(rules.min_notional, Some(Decimal::from(5)));
        // The malformed filter (no filterType) must not leak its minQty in.
        assert_eq!(
            rules.effective_market_min_qty(),
            Some(Decimal::from_str_exact("0.001").expect("decimal"))
        );
    }

    // The Spot testnet renders MARKET_LOT_SIZE's "no constraint" limits as
    // "0.00000000": zero-valued limits must read as absent so the
    // effective_* helpers fall back to LOT_SIZE instead of handing a zero
    // step to quantity rounding.
    #[test]
    fn zero_valued_filter_limits_are_treated_as_absent() {
        let info = BinanceSymbolInfo {
            symbol: "BTCUSDT".to_string(),
            base_asset: "BTC".to_string(),
            quote_asset: "USDT".to_string(),
            filters: vec![
                serde_json::json!({"filterType": "LOT_SIZE", "minQty": "0.00001000", "maxQty": "9000.00000000", "stepSize": "0.00001000"}),
                serde_json::json!({"filterType": "MARKET_LOT_SIZE", "minQty": "0.00000000", "maxQty": "141.67845966", "stepSize": "0.00000000"}),
            ],
        };

        let rules = parse_symbol_rules(info).expect("rules");
        assert_eq!(rules.market_min_qty, None);
        assert_eq!(rules.market_step_size, None);
        assert_eq!(
            rules.market_max_qty,
            Some(Decimal::from_str_exact("141.67845966").expect("decimal"))
        );
        assert_eq!(
            rules.effective_market_step_size(),
            Some(Decimal::from_str_exact("0.00001000").expect("decimal"))
        );
        assert_eq!(
            rules.effective_market_min_qty(),
            Some(Decimal::from_str_exact("0.00001000").expect("decimal"))
        );
    }

    #[test]
    fn the_price_filter_reads_its_limits_and_a_zero_disables_one() {
        let info = BinanceSymbolInfo {
            symbol: "BTCUSDT".to_string(),
            base_asset: "BTC".to_string(),
            quote_asset: "USDT".to_string(),
            filters: vec![serde_json::json!({
                "filterType": "PRICE_FILTER",
                "minPrice": "0.01000000",
                "maxPrice": "0.00000000",
                "tickSize": "0.05000000"
            })],
        };

        let rules = parse_symbol_rules(info).expect("rules");
        assert_eq!(
            rules.min_price,
            Some(Decimal::from_str_exact("0.01").expect("decimal"))
        );
        assert_eq!(rules.max_price, None);
        assert_eq!(
            rules.tick_size,
            Some(Decimal::from_str_exact("0.05").expect("decimal"))
        );
    }

    // Query/openOrders-style responses report quantities but never fills:
    // net quantity must be None instead of silently skipping fee deduction.
    #[test]
    fn parse_order_query_response_without_fills_reports_none_net_qty() {
        let raw = serde_json::json!({
            "symbol": "BTCUSDT",
            "orderId": 7,
            "clientOrderId": "abc",
            "side": "SELL",
            "type": "MARKET",
            "status": "FILLED",
            "executedQty": "0.01000000",
            "cummulativeQuoteQty": "100.00000000"
        });

        let order = parse_order(raw).expect("order");
        assert_eq!(
            order.executed_qty,
            Some(Decimal::from_str_exact("0.01000000").expect("decimal"))
        );
        assert_eq!(order.fills, None);
        assert_eq!(order.net_base_qty_after_base_fees("BTC"), None);
        assert_eq!(
            order.average_price(),
            Some(Decimal::from_str_exact("10000").expect("decimal"))
        );
    }
}
