//! `TradingConnector` on Binance Spot: market and limit orders, cancels,
//! cancel-replace, and lookups, each one request through the
//! [`super::client`] transport.
//!
//! A cancel-replace is sent with `cancelReplaceMode=STOP_ON_FAILURE`, so the
//! new order is placed only once the cancel has taken effect, and with
//! `cancelRestrictions=ONLY_NEW`, so the cancel takes effect only while the
//! order has filled nothing: an order that filled in part is replaced by a
//! cancel and a new order of its own, which its caller decides on. Binance
//! answers each half in the body of a 200, in the `data` of a 400 where the
//! cancel failed and the new order was not tried (-2022), or of a 409
//! where the cancel took effect and the new order failed (-2021); each
//! reads as a [`CancelReplaceOutcome`].

use async_trait::async_trait;
use reqwest::StatusCode;
use rust_decimal::Decimal;
use serde_json::Value;

use super::client::BinanceSpotClient;
use super::convert::parse_order;
use super::errors;
use super::transport::Effect;
use super::types::{BinanceApiError, BinanceCancelReplace};
use crate::ports::{CancelReplaceOutcome, ReplaceLeg, TradingConnector};
use crate::{
    CancelOrderRequest, CancelReplaceRequest, ExchangeError, ExchangeOrder, LimitOrderRequest,
    MarketOrderRequest, OrderQueryRequest, Symbol,
};

#[async_trait]
impl TradingConnector for BinanceSpotClient {
    async fn submit_market_order(
        &self,
        request: &MarketOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        if request.quantity.is_none() && request.quote_order_qty.is_none() {
            return Err(ExchangeError::InvalidRequest {
                message: "submit_market_order requires quantity or quote_order_qty".to_string(),
            });
        }

        let mut params = vec![
            ("symbol", request.symbol.as_str().to_string()),
            ("side", request.side.as_str().to_string()),
            ("type", "MARKET".to_string()),
            ("newOrderRespType", "FULL".to_string()),
        ];

        if let Some(quantity) = request.quantity {
            params.push(("quantity", quantity.to_string()));
        }
        if let Some(quote_order_qty) = request.quote_order_qty {
            params.push(("quoteOrderQty", quote_order_qty.to_string()));
        }
        if let Some(client_order_id) = &request.new_client_order_id {
            params.push(("newClientOrderId", client_order_id.clone()));
        }

        let raw = self
            .send_signed(Effect::Order, "api/v3/order", params)
            .await?;
        parse_order(raw)
    }

    async fn submit_limit_order(
        &self,
        request: &LimitOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        let mut params = vec![("symbol", request.symbol.as_str().to_string())];
        params.extend(limit_params(request)?);
        let raw = self
            .send_signed(Effect::Order, "api/v3/order", params)
            .await?;
        parse_order(raw)
    }

    async fn cancel_order(
        &self,
        request: &CancelOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        let mut params = vec![("symbol", request.symbol.as_str().to_string())];
        if let Some(order_id) = &request.order_id {
            params.push(("orderId", order_id.as_str().to_string()));
        }
        if let Some(client_order_id) = &request.client_order_id {
            params.push(("origClientOrderId", client_order_id.clone()));
        }
        if request.order_id.is_none() && request.client_order_id.is_none() {
            return Err(ExchangeError::InvalidRequest {
                message: "cancel_order requires order_id or client_order_id".to_string(),
            });
        }

        // Binance lets a client order ID name a later order once this one
        // closes, so a cancel that names its order by that ID alone is sent
        // once: sent again, even where Binance proved the first unprocessed,
        // it could cancel the later order.
        let raw = if request.order_id.is_some() {
            self.send_signed(Effect::Cancel, "api/v3/order", params)
                .await?
        } else {
            self.send_signed_once(Effect::Cancel, "api/v3/order", params)
                .await?
        };
        parse_order(raw)
    }

    async fn cancel_replace_order(
        &self,
        request: &CancelReplaceRequest,
    ) -> Result<CancelReplaceOutcome, ExchangeError> {
        let CancelReplaceRequest {
            cancel,
            replacement,
        } = request;
        if cancel.symbol != replacement.symbol {
            return Err(ExchangeError::InvalidRequest {
                message: format!(
                    "a cancel-replace cancels and places on one symbol, not {} and {}",
                    cancel.symbol, replacement.symbol
                ),
            });
        }
        if cancel.order_id.is_none() && cancel.client_order_id.is_none() {
            return Err(ExchangeError::InvalidRequest {
                message: "cancel_replace_order requires the order_id or the client_order_id of \
                          the order it cancels"
                    .to_string(),
            });
        }
        let mut params = vec![
            ("symbol", cancel.symbol.as_str().to_string()),
            ("cancelReplaceMode", "STOP_ON_FAILURE".to_string()),
            ("cancelRestrictions", "ONLY_NEW".to_string()),
        ];
        if let Some(order_id) = &cancel.order_id {
            params.push(("cancelOrderId", order_id.as_str().to_string()));
        }
        if let Some(client_order_id) = &cancel.client_order_id {
            params.push(("cancelOrigClientOrderId", client_order_id.clone()));
        }
        params.extend(limit_params(replacement)?);
        // As with a cancel: one that names its order by client ID alone is
        // sent once.
        let raw = self
            .send_cancel_replace(params, cancel.order_id.is_none())
            .await?;
        parse_cancel_replace(raw)
    }

    async fn query_order(
        &self,
        request: &OrderQueryRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        let mut params = vec![("symbol", request.symbol.as_str().to_string())];
        if let Some(order_id) = &request.order_id {
            params.push(("orderId", order_id.as_str().to_string()));
        }
        if let Some(client_order_id) = &request.client_order_id {
            params.push(("origClientOrderId", client_order_id.clone()));
        }
        if request.order_id.is_none() && request.client_order_id.is_none() {
            return Err(ExchangeError::InvalidRequest {
                message: "query_order requires order_id or client_order_id".to_string(),
            });
        }

        let raw = self
            .send_signed(Effect::Read, "api/v3/order", params)
            .await?;
        parse_order(raw)
    }

    async fn open_orders(
        &self,
        symbol: Option<&Symbol>,
    ) -> Result<Vec<ExchangeOrder>, ExchangeError> {
        let mut params = Vec::new();
        if let Some(symbol) = symbol {
            params.push(("symbol", symbol.as_str().to_string()));
        }

        let raw = self
            .send_signed(Effect::Read, "api/v3/openOrders", params)
            .await?;
        let raw_items: Vec<Value> =
            serde_json::from_value(raw).map_err(|err| ExchangeError::InvalidResponse {
                message: format!("failed to decode openOrders response: {err}"),
            })?;

        raw_items.into_iter().map(parse_order).collect()
    }
}

/// A limit order's parameters after its symbol: both amounts positive, and
/// sent as given.
fn limit_params(request: &LimitOrderRequest) -> Result<Vec<(&'static str, String)>, ExchangeError> {
    if request.quantity <= Decimal::ZERO || request.price <= Decimal::ZERO {
        return Err(ExchangeError::InvalidRequest {
            message: format!(
                "a limit order needs a positive quantity and price, not {} at {}",
                request.quantity, request.price
            ),
        });
    }
    let mut params = vec![
        ("side", request.side.as_str().to_string()),
        ("type", "LIMIT".to_string()),
        ("timeInForce", request.time_in_force.as_str().to_string()),
        ("quantity", request.quantity.to_string()),
        ("price", request.price.to_string()),
        ("newOrderRespType", "FULL".to_string()),
    ];
    if let Some(client_order_id) = &request.new_client_order_id {
        params.push(("newClientOrderId", client_order_id.clone()));
    }
    Ok(params)
}

/// A cancel-replace's answer: the body of a 200, or the `data` of a 400 or
/// a 409.
fn parse_cancel_replace(raw: Value) -> Result<CancelReplaceOutcome, ExchangeError> {
    let halves = raw.get("data").cloned().unwrap_or(raw);
    let answer: BinanceCancelReplace =
        serde_json::from_value(halves.clone()).map_err(|err| ExchangeError::InvalidResponse {
            message: format!("failed to decode cancel-replace response: {err}; raw={halves}"),
        })?;
    Ok(CancelReplaceOutcome {
        cancel: leg("cancel", &answer.cancel_result, answer.cancel_response)?,
        new_order: leg(
            "new order",
            &answer.new_order_result,
            answer.new_order_response,
        )?,
    })
}

/// One half of a cancel-replace, from its result and its response.
fn leg(half: &str, result: &str, response: Option<Value>) -> Result<ReplaceLeg, ExchangeError> {
    let missing = || ExchangeError::InvalidResponse {
        message: format!("the cancel-replace's {half} was {result} with no response"),
    };
    match result {
        "SUCCESS" => Ok(ReplaceLeg::Done(Box::new(parse_order(
            response.ok_or_else(missing)?,
        )?))),
        "FAILURE" => {
            let refusal: BinanceApiError = serde_json::from_value(response.ok_or_else(missing)?)
                .map_err(|err| ExchangeError::InvalidResponse {
                    message: format!("failed to decode the cancel-replace's {half} error: {err}"),
                })?;
            Ok(ReplaceLeg::Failed {
                // Refused within a 400 or a 409: Binance's own refusal.
                kind: errors::classify(StatusCode::CONFLICT, Some(refusal.code), &refusal.msg),
                code: Some(refusal.code),
                message: refusal.msg,
            })
        }
        "NOT_ATTEMPTED" => Ok(ReplaceLeg::NotAttempted),
        other => Err(ExchangeError::InvalidResponse {
            message: format!(
                "the cancel-replace's {half} result {other:?} is none binance documents"
            ),
        }),
    }
}

#[cfg(test)]
mod tests;
