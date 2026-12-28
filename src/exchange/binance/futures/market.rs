//! A line's candles behind the port every exchange's candles are read
//! through ([`MarketDataConnector`]), so that data sync, its pages and its
//! stream take a futures line as they take Spot: [`super::klines`] over
//! REST, [`super::stream`] as each candle closes, and the line's clock.
//!
//! It asks for whatever symbol it is given, and since 2026-06-30 either
//! line's hosts answer for both lines' symbols. So nothing reaches it but
//! through [`crate::exchange::FuturesMarketData`], which holds a symbol to
//! the line's own listing first.
//!
//! Its clock is read as a page is: an unsigned read in the client's lane,
//! held back by that lane's share of the request weight, and asked of
//! Binance each time. It is not the reading the transport times a signed
//! request by, which waits for no weight since an order may be waiting on
//! it: a caller of this port has no order, and could otherwise read the
//! clock past every share.
//!
//! A futures contract's rules are an instrument's
//! ([`crate::ports::futures::InstrumentConnector`]), not Spot's symbol
//! rules, so those are refused here, and the capabilities say so. It sends
//! no order: every capability of one is off.

use async_trait::async_trait;
use serde::Deserialize;

use super::client::BinanceFuturesClient;
use super::klines::{MAX_PER_REQUEST, PAGES_SETTLE_MS};
use super::stream;
use super::wire;
use crate::ports::futures::FuturesConnector;
use crate::ports::{
    ExchangeCapabilities, ExchangeConnector, KlineStream, MarketDataCapabilities,
    MarketDataConnector, OrderCapabilities, StreamCapabilities,
};
use crate::{
    Candle, ExchangeError, ExchangeId, Interval, KlineRequest, Symbol, SymbolRules, TimestampMs,
};

/// What a line's time endpoint answers.
#[derive(Debug, Deserialize)]
struct ServerTime {
    #[serde(rename = "serverTime")]
    server_time: TimestampMs,
}

/// What either line serves through this connector: its klines, 1,500 a
/// request at most and final only a while after they close, its clock, and
/// its kline streams.
pub(super) const CAPABILITIES: ExchangeCapabilities = ExchangeCapabilities {
    orders: OrderCapabilities {
        market_by_base_quantity: false,
        market_by_quote_quantity: false,
        client_order_ids: false,
        limit: false,
        time_in_force_gtc: false,
        time_in_force_ioc: false,
        time_in_force_fok: false,
        cancel_replace: false,
    },
    market_data: MarketDataCapabilities {
        max_klines_per_request: MAX_PER_REQUEST,
        symbol_rules: false,
        server_time: true,
        top_of_book: false,
        klines_settle_ms: PAGES_SETTLE_MS,
    },
    streams: StreamCapabilities {
        klines: true,
        user_data: false,
    },
};

/// One line's candles, asked in its client's lane.
#[derive(Debug)]
pub(super) struct LineMarketData {
    client: BinanceFuturesClient,
}

impl LineMarketData {
    pub(super) fn new(client: BinanceFuturesClient) -> Self {
        Self { client }
    }
}

impl ExchangeConnector for LineMarketData {
    fn exchange_id(&self) -> ExchangeId {
        self.client.line.exchange
    }

    fn capabilities(&self) -> ExchangeCapabilities {
        CAPABILITIES
    }

    fn is_production(&self) -> bool {
        self.client.environment().is_production()
    }
}

#[async_trait]
impl MarketDataConnector for LineMarketData {
    async fn fetch_klines(&self, request: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
        self.client.klines(request).await
    }

    async fn fetch_symbol_rules(&self, symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
        Err(ExchangeError::InvalidRequest {
            message: format!(
                "binance's {} state a contract's rules as an instrument, not as spot symbol \
                 rules, so {symbol}'s were not read: ask the line's instruments",
                self.client.line.product.name
            ),
        })
    }

    async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
        let path = self.client.line.product.time_path;
        let answer = self.client.public_alone(path, Vec::new()).await?;
        let time: ServerTime = wire::decode(answer, "server time")?;
        Ok(time.server_time)
    }

    async fn stream_klines(
        &self,
        symbol: &Symbol,
        interval: Interval,
    ) -> Result<Box<dyn KlineStream>, ExchangeError> {
        let stream = self.client.kline_stream(symbol, interval, stream::LIMITS);
        Ok(Box::new(stream.await?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExchangeErrorKind;
    use crate::exchange::Lane;
    use crate::exchange::binance::futures::tests::lines_at;
    use crate::exchange::futures::tests::StandIn;
    use crate::exchange::futures::{FuturesLine, LinePorts};
    use crate::model::Environment;
    use serde_json::json;

    async fn ports(stand_in: &StandIn, inverse: bool) -> LinePorts {
        let lines = lines_at(Environment::Demo, &stand_in.url);
        let line: &dyn FuturesLine = if inverse {
            lines.inverse.as_ref()
        } else {
            lines.linear.as_ref()
        };
        line.on(Lane::Monitoring)
    }

    // A full literal, so a capability added to the descriptor fails to
    // compile here until a futures line's value for it is decided.
    #[tokio::test]
    async fn a_line_declares_its_candles_and_their_stream_and_nothing_of_orders() {
        let stand_in = StandIn::of(&[]).await;
        for (inverse, exchange) in [
            (false, ExchangeId::BinanceLinear),
            (true, ExchangeId::BinanceInverse),
        ] {
            let candles = ports(&stand_in, inverse).await.candles;
            assert_eq!(candles.exchange_id(), exchange);
            assert!(!candles.is_production());
            assert_eq!(
                candles.capabilities(),
                ExchangeCapabilities {
                    orders: OrderCapabilities {
                        market_by_base_quantity: false,
                        market_by_quote_quantity: false,
                        client_order_ids: false,
                        limit: false,
                        time_in_force_gtc: false,
                        time_in_force_ioc: false,
                        time_in_force_fok: false,
                        cancel_replace: false,
                    },
                    market_data: MarketDataCapabilities {
                        max_klines_per_request: 1_500,
                        symbol_rules: false,
                        server_time: true,
                        top_of_book: false,
                        klines_settle_ms: 60_000,
                    },
                    streams: StreamCapabilities {
                        klines: true,
                        user_data: false,
                    },
                }
            );
        }
        assert!(stand_in.taken().is_empty(), "nothing was asked");
    }

    #[tokio::test]
    async fn spot_symbol_rules_and_one_second_candles_are_refused_before_any_request() {
        let stand_in = StandIn::of(&[]).await;
        let candles = ports(&stand_in, true).await.candles;
        let symbol = Symbol::new("BTCUSD_PERP").expect("a symbol");
        let rules = candles
            .fetch_symbol_rules(&symbol)
            .await
            .expect_err("no symbol rules");
        assert_eq!(
            rules.to_string(),
            "invalid request: binance's coin-m futures state a contract's rules as an \
             instrument, not as spot symbol rules, so BTCUSD_PERP's were not read: ask the \
             line's instruments"
        );
        let request = KlineRequest {
            symbol: symbol.clone(),
            interval: Interval::S1,
            start_time_ms: None,
            end_time_ms: None,
            limit: None,
        };
        let page = candles.fetch_klines(&request).await.expect_err("no 1s");
        assert_eq!(
            page.to_string(),
            "invalid request: binance's coin-m futures serve no 1s candles: ask for 1m or longer"
        );
        let Err(stream) = candles.stream_klines(&symbol, Interval::S1).await else {
            panic!("a 1s stream was opened");
        };
        assert_eq!(stream.kind(), ExchangeErrorKind::InvalidRequest);
        assert!(stand_in.taken().is_empty(), "nothing was asked");
    }

    // The limit Binance refuses a request above is never sent, and a clock
    // is each line's own.
    #[tokio::test]
    async fn a_limit_is_capped_at_what_binance_serves_and_each_line_reads_its_own_clock() {
        let stand_in = StandIn::answering(|taken| {
            let body = match taken.path.as_str() {
                "/fapi/v1/time" | "/dapi/v1/time" => json!({ "serverTime": 1_800_000_020_000_i64 }),
                _ => json!([]),
            };
            (200, Vec::new(), body)
        })
        .await;
        for (inverse, klines, time) in [
            (false, "/fapi/v1/klines", "/fapi/v1/time"),
            (true, "/dapi/v1/klines", "/dapi/v1/time"),
        ] {
            let candles = ports(&stand_in, inverse).await.candles;
            let before = stand_in.taken().len();
            let request = KlineRequest {
                symbol: Symbol::new("btcusdt").expect("a symbol"),
                interval: Interval::H4,
                start_time_ms: Some(1_764_547_200_000),
                end_time_ms: None,
                limit: Some(u16::MAX),
            };
            assert!(
                candles
                    .fetch_klines(&request)
                    .await
                    .expect("a page")
                    .is_empty()
            );
            assert_eq!(
                candles.server_time().await.expect("a clock"),
                1_800_000_020_000
            );
            let taken = stand_in.taken();
            assert_eq!(taken[before].path, klines);
            assert_eq!(
                taken[before].query,
                "symbol=BTCUSDT&interval=4h&startTime=1764547200000&limit=1500"
            );
            assert!(taken[before].api_key.is_empty(), "candles need no key");
            assert_eq!(taken[before + 1].path, time);
        }
    }

    // The clock of the market data port is a monitor's read. Once Binance
    // says more than half of the minute's weight is used it waits for the
    // next minute and is not sent, where the reading a signed request is
    // timed by goes at once, since an order may be waiting on it.
    #[tokio::test]
    async fn a_lines_clock_is_read_within_its_lanes_share_of_the_request_weight() {
        let stand_in = StandIn::answering(|_| {
            let used = vec![("x-mbx-used-weight-1m", "1300")];
            (200, used, json!({ "serverTime": 1_800_000_020_000_i64 }))
        })
        .await;
        let lines = lines_at(Environment::Demo, &stand_in.url);
        let candles = lines.linear.on(Lane::Monitoring).candles;
        assert_eq!(
            candles.server_time().await.expect("a clock"),
            1_800_000_020_000
        );
        // A minute may turn over between two reads, and the next one then
        // goes: the one after it is held for a whole minute.
        let brief = std::time::Duration::from_millis(300);
        let mut held = false;
        for _ in 0..2 {
            held = tokio::time::timeout(brief, candles.server_time())
                .await
                .is_err();
            if held {
                break;
            }
        }
        assert!(held, "a clock read went past the monitoring lane's share");
        let asked = stand_in.paths().len();
        assert!(asked <= 2, "{asked} clock reads were sent");
        // In the lane that waits for no weight it goes at once.
        let urgent = lines.linear.on(Lane::Protective).candles;
        let read = tokio::time::timeout(std::time::Duration::from_secs(10), urgent.server_time());
        read.await.expect("at once").expect("a clock");
        assert_eq!(stand_in.paths().len(), asked + 1);
    }
}
