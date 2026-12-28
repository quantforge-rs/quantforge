//! The connector implementations on top of the [`super::client`] transport:
//! `ExchangeConnector` (identity, capabilities, endpoint),
//! `MarketDataConnector` (klines, their stream, symbol rules, server time,
//! the best bid and ask), and `AccountConnector` (balances, trades, and the
//! stream of what moves in the account). `TradingConnector` is in
//! [`super::orders`].

use async_trait::async_trait;

use super::client::BinanceSpotClient;
use super::convert::{parse_decimal, parse_symbol_rules};
use super::socket::Limits;
use super::transport::Effect;
use super::types::{
    BinanceAccountResponse, BinanceAccountTrade, BinanceBookTicker, BinanceExchangeInfoResponse,
    BinanceKlineRow,
};
use super::{user_data, ws};
use crate::ports::{
    AccountConnector, ExchangeCapabilities, ExchangeConnector, KlineStream, MarketDataCapabilities,
    MarketDataConnector, OrderCapabilities, StreamCapabilities, UserDataStream,
};
use crate::{
    AccountTrade, AssetBalance, Candle, ExchangeError, ExchangeId, Interval, KlineRequest, Side,
    Symbol, SymbolRules, TimestampMs, TopOfBook, VenueOrderId, VenueTradeId,
};

/// What Binance Spot supports through this adapter: market orders sized
/// either way, limit orders of each time in force, a cancel-replace that
/// answers for each half, client order ids, the REST market data, the
/// candles of its kline streams ([`ws`]), and the account's orders and
/// balances of its user data stream ([`user_data`]). The trading connector
/// itself is in [`super::orders`].
pub(super) const CAPABILITIES: ExchangeCapabilities = ExchangeCapabilities {
    orders: OrderCapabilities {
        market_by_base_quantity: true,
        market_by_quote_quantity: true,
        client_order_ids: true,
        limit: true,
        time_in_force_gtc: true,
        time_in_force_ioc: true,
        time_in_force_fok: true,
        cancel_replace: true,
    },
    market_data: MarketDataCapabilities {
        max_klines_per_request: 1000,
        symbol_rules: true,
        server_time: true,
        top_of_book: true,
        // Spot's pages hold a candle's last row as it closes.
        klines_settle_ms: 0,
    },
    streams: StreamCapabilities {
        klines: true,
        user_data: true,
    },
};

impl ExchangeConnector for BinanceSpotClient {
    fn exchange_id(&self) -> ExchangeId {
        ExchangeId::BinanceSpot
    }

    fn capabilities(&self) -> ExchangeCapabilities {
        CAPABILITIES
    }

    fn is_production(&self) -> bool {
        self.production_endpoint()
    }
}

#[async_trait]
impl MarketDataConnector for BinanceSpotClient {
    async fn fetch_klines(&self, request: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
        let mut params = vec![
            ("symbol", request.symbol.as_str().to_string()),
            ("interval", request.interval.as_str().to_string()),
        ];
        if let Some(start_time_ms) = request.start_time_ms {
            params.push(("startTime", start_time_ms.to_string()));
        }
        if let Some(end_time_ms) = request.end_time_ms {
            params.push(("endTime", end_time_ms.to_string()));
        }
        if let Some(limit) = request.limit {
            params.push((
                "limit",
                limit
                    .min(CAPABILITIES.market_data.max_klines_per_request)
                    .to_string(),
            ));
        }

        let raw = self.read_public("api/v3/klines", params).await?;
        let rows: Vec<BinanceKlineRow> =
            serde_json::from_value(raw).map_err(|err| ExchangeError::InvalidResponse {
                message: format!("failed to decode klines response: {err}"),
            })?;

        let mut candles = Vec::with_capacity(rows.len());
        for row in rows {
            candles.push(Candle {
                open_time_ms: row.0,
                open: parse_decimal(&row.1, "open")?,
                high: parse_decimal(&row.2, "high")?,
                low: parse_decimal(&row.3, "low")?,
                close: parse_decimal(&row.4, "close")?,
                volume: parse_decimal(&row.5, "volume")?,
                close_time_ms: row.6,
                trades: Some(row.8),
            });
        }

        Ok(candles)
    }

    async fn fetch_symbol_rules(&self, symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
        let raw = self
            .read_public(
                "api/v3/exchangeInfo",
                vec![("symbol", symbol.as_str().to_string())],
            )
            .await?;

        let response: BinanceExchangeInfoResponse =
            serde_json::from_value(raw).map_err(|err| ExchangeError::InvalidResponse {
                message: format!("failed to decode exchangeInfo response: {err}"),
            })?;

        let info =
            response
                .symbols
                .into_iter()
                .next()
                .ok_or_else(|| ExchangeError::InvalidResponse {
                    message: format!(
                        "exchangeInfo returned no symbol rules for {}",
                        symbol.as_str()
                    ),
                })?;

        Ok(parse_symbol_rules(info)?)
    }

    // Every reading also times the signed requests after it.
    async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
        self.read_clock().await
    }

    async fn stream_klines(
        &self,
        symbol: &Symbol,
        interval: Interval,
    ) -> Result<Box<dyn KlineStream>, ExchangeError> {
        let stream = ws::open(self.base_url(), symbol, interval, Limits::BINANCE).await?;
        Ok(Box::new(stream))
    }

    async fn top_of_book(&self, symbol: &Symbol) -> Result<TopOfBook, ExchangeError> {
        let raw = self
            .read_public(
                "api/v3/ticker/bookTicker",
                vec![("symbol", symbol.as_str().to_string())],
            )
            .await?;
        let ticker: BinanceBookTicker =
            serde_json::from_value(raw).map_err(|err| ExchangeError::InvalidResponse {
                message: format!("failed to decode bookTicker response: {err}"),
            })?;
        let book = TopOfBook {
            symbol: Symbol::new(ticker.symbol)?,
            bid_price: parse_decimal(&ticker.bid_price, "bidPrice")?,
            bid_qty: parse_decimal(&ticker.bid_qty, "bidQty")?,
            ask_price: parse_decimal(&ticker.ask_price, "askPrice")?,
            ask_qty: parse_decimal(&ticker.ask_qty, "askQty")?,
        };
        if book.symbol != *symbol {
            return Err(ExchangeError::InvalidResponse {
                message: format!(
                    "bookTicker for {symbol} answered for {}",
                    book.symbol.as_str()
                ),
            });
        }
        Ok(book)
    }
}

#[async_trait]
impl AccountConnector for BinanceSpotClient {
    async fn account_balances(&self) -> Result<Vec<AssetBalance>, ExchangeError> {
        let raw = self
            .send_signed(
                Effect::Read,
                "api/v3/account",
                vec![("omitZeroBalances", "true".to_string())],
            )
            .await?;

        let response: BinanceAccountResponse =
            serde_json::from_value(raw).map_err(|err| ExchangeError::InvalidResponse {
                message: format!("failed to decode account response: {err}"),
            })?;

        let mut balances = Vec::with_capacity(response.balances.len());
        for balance in response.balances {
            balances.push(AssetBalance {
                asset: balance.asset,
                free: parse_decimal(&balance.free, "free")?,
                locked: parse_decimal(&balance.locked, "locked")?,
            });
        }
        Ok(balances)
    }

    async fn recent_trades(
        &self,
        symbol: &Symbol,
        limit: usize,
    ) -> Result<Vec<AccountTrade>, ExchangeError> {
        let raw = self
            .send_signed(
                Effect::Read,
                "api/v3/myTrades",
                vec![
                    ("symbol", symbol.as_str().to_string()),
                    ("limit", limit.min(1000).to_string()),
                ],
            )
            .await?;

        let rows: Vec<BinanceAccountTrade> =
            serde_json::from_value(raw).map_err(|err| ExchangeError::InvalidResponse {
                message: format!("failed to decode myTrades response: {err}"),
            })?;

        let mut trades = Vec::with_capacity(rows.len());
        for row in rows {
            trades.push(AccountTrade {
                symbol: Symbol::new(row.symbol)?,
                trade_id: VenueTradeId::new(row.id.to_string())?,
                order_id: VenueOrderId::new(row.order_id.to_string())?,
                side: if row.is_buyer { Side::Buy } else { Side::Sell },
                price: parse_decimal(&row.price, "trade.price")?,
                qty: parse_decimal(&row.qty, "trade.qty")?,
                quote_qty: parse_decimal(&row.quote_qty, "trade.quoteQty")?,
                commission: parse_decimal(&row.commission, "trade.commission")?,
                commission_asset: Some(row.commission_asset),
                time_ms: row.time,
            });
        }

        Ok(trades)
    }

    async fn stream_user_data(&self) -> Result<Box<dyn UserDataStream>, ExchangeError> {
        let stream = user_data::open(self.transport(), Limits::BINANCE).await?;
        Ok(Box::new(stream))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::ExchangeErrorKind;
    use serde_json::{Value, json};
    use url::Url;

    /// Answers every bookTicker request with `body`, on a free loopback
    /// port.
    async fn book_ticker(body: Value) -> Url {
        let router = axum::Router::new().route(
            "/api/v3/ticker/bookTicker",
            axum::routing::get(move || {
                let body = body.clone();
                async move { axum::Json(body) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a listener");
        let address = listener.local_addr().expect("its address");
        tokio::spawn(async move { axum::serve(listener, router).await });
        Url::parse(&format!("http://{address}/")).expect("a url")
    }

    fn ticker(symbol: &str) -> Value {
        json!({
            "symbol": symbol,
            "bidPrice": "5.03900000",
            "bidQty": "288.72000000",
            "askPrice": "5.04000000",
            "askQty": "1969.72000000"
        })
    }

    #[tokio::test]
    async fn the_best_bid_and_ask_keep_binances_text_exactly() {
        let client = BinanceSpotClient::new(book_ticker(ticker("INJUSDT")).await);
        let book = client
            .top_of_book(&Symbol::new("injusdt").expect("symbol"))
            .await
            .expect("the best bid and ask");
        assert_eq!(book.symbol.as_str(), "INJUSDT");
        assert_eq!(
            [book.bid_price, book.bid_qty, book.ask_price, book.ask_qty].map(|d| d.to_string()),
            ["5.03900000", "288.72000000", "5.04000000", "1969.72000000"]
        );
    }

    #[tokio::test]
    async fn a_best_bid_and_ask_answered_for_another_market_is_refused() {
        let client = BinanceSpotClient::new(book_ticker(ticker("BTCUSDT")).await);
        let err = client
            .top_of_book(&Symbol::new("INJUSDT").expect("symbol"))
            .await
            .expect_err("a refusal");
        assert_eq!(err.kind(), ExchangeErrorKind::InvalidResponse);
        assert_eq!(
            err.to_string(),
            "invalid response: bookTicker for INJUSDT answered for BTCUSDT"
        );
    }

    // A full literal, so a capability added to the descriptor fails to
    // compile here until Binance's value for it is decided.
    #[test]
    fn declared_capabilities_are_pinned() {
        let client = BinanceSpotClient::new(Url::parse("https://api.binance.com/").expect("url"));
        assert_eq!(
            client.capabilities(),
            ExchangeCapabilities {
                orders: OrderCapabilities {
                    market_by_base_quantity: true,
                    market_by_quote_quantity: true,
                    client_order_ids: true,
                    limit: true,
                    time_in_force_gtc: true,
                    time_in_force_ioc: true,
                    time_in_force_fok: true,
                    cancel_replace: true,
                },
                market_data: MarketDataCapabilities {
                    max_klines_per_request: 1000,
                    symbol_rules: true,
                    server_time: true,
                    top_of_book: true,
                    klines_settle_ms: 0,
                },
                streams: StreamCapabilities {
                    klines: true,
                    user_data: true,
                },
            }
        );
        assert_eq!(client.exchange_id(), ExchangeId::BinanceSpot);
    }
}
