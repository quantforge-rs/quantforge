//! The source against a server of this crate, in this process, over a
//! SQLite store in a directory of its own (`served`): a window read from
//! the server's segments and its tip in `history`; a market followed on its
//! stream, what a session does not send read from the history, and how a
//! stream ends in `stream`; servers that answer what none of this crate's
//! would, played by hand, a session's frames in `hostile` and a range's
//! answers in `damaged`; and the engines run on the source as they are, a
//! sync that catches up and tails and takes a market up after its server
//! went away, and a live run, in `engines`; and a server that takes a
//! token, or keeps a market from its callers, in `access`.
//! Literal venue names live in this file only: `tests/exchange_boundary.rs`
//! reads the others as code.

mod access;
mod damaged;
mod engines;
mod history;
mod hostile;
mod served;
mod stream;

use std::time::Duration;

use rust_decimal::Decimal;
use tempfile::TempDir;

use self::served::Server;
use super::*;
use crate::ports::{CandleQuery, CandleStore};
use crate::protocol::stream::{Bar, BarClosed, GapNotice, GapReason, ServerFrame};
use crate::server::{HistoryLimits, LiveLimits};
use crate::storage::SqliteStore;

/// 2026-01-01T00:00:00Z, a UTC midnight: the start of a `1m` window, and
/// long past by the clock of whatever runs the tests.
const T: TimestampMs = 1_767_225_600_000;
const MINUTE: TimestampMs = 60_000;
const DAY: TimestampMs = 1_440 * MINUTE;

/// The product line the tests' servers store markets of.
const EXCHANGE: ExchangeId = ExchangeId::BinanceSpot;
/// Another line of the same venue, whose markets share the first one's
/// names.
const OTHER_LINE: ExchangeId = ExchangeId::BinanceLinear;

/// How long a test waits for what must come.
const PATIENCE: Duration = Duration::from_secs(20);

fn symbol(name: &str) -> Symbol {
    Symbol::new(name).expect("a symbol")
}

/// BTCUSDT `1m` on the tests' line.
fn market() -> MarketId {
    MarketId::new(EXCHANGE, symbol("BTCUSDT"), Interval::M1)
}

/// The same line's ETHUSDT `1m`, which no test's server stores.
fn unstored() -> MarketId {
    MarketId::new(EXCHANGE, symbol("ETHUSDT"), Interval::M1)
}

fn decimal(text: &str) -> Decimal {
    Decimal::from_str_exact(text).unwrap_or_else(|error| panic!("{text}: {error}"))
}

/// The `1m` bar that opens `minute` minutes after [`T`]: its prices say
/// which it is, and every decimal keeps zeros a number would drop.
fn bar(minute: i64) -> Candle {
    let open_time_ms = T + minute * MINUTE;
    let close = decimal(&format!("{}.5000", 100 + minute));
    Candle {
        open_time_ms,
        close_time_ms: open_time_ms + MINUTE - 1,
        open: close,
        high: close,
        low: close,
        close,
        volume: decimal("0.50000000"),
        trades: Some(7),
    }
}

/// The bars of `minutes`, oldest first.
fn bars(minutes: impl IntoIterator<Item = i64>) -> Vec<Candle> {
    minutes.into_iter().map(bar).collect()
}

/// A candle as text, every decimal with its scale: what exactness compares.
fn text(candle: &Candle) -> String {
    format!(
        "{} {} {} {} {} {} {} {:?}",
        candle.open_time_ms,
        candle.close_time_ms,
        candle.open,
        candle.high,
        candle.low,
        candle.close,
        candle.volume,
        candle.trades
    )
}

fn texts(candles: &[Candle]) -> Vec<String> {
    candles.iter().map(text).collect()
}

/// The minutes after [`T`] that `candles` open at.
fn minutes(candles: &[Candle]) -> Vec<i64> {
    candles
        .iter()
        .map(|candle| (candle.open_time_ms - T) / MINUTE)
        .collect()
}

/// `future`'s output, or a failed test once [`PATIENCE`] is spent, so that
/// what never comes fails a test instead of hanging it.
async fn within<F: Future>(what: &str, future: F) -> F::Output {
    tokio::time::timeout(PATIENCE, future)
        .await
        .unwrap_or_else(|_| panic!("no {what} within {PATIENCE:?}"))
}

/// Waits until `met`, a short while between two looks.
async fn until(what: &str, mut met: impl FnMut() -> bool) {
    within(what, async {
        while !met() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

/// A SQLite store in a directory of its own, its schema in place.
fn store() -> (TempDir, SqliteStore) {
    let dir = tempfile::tempdir().expect("a directory");
    let store = SqliteStore::new(dir.path().join("market.sqlite"));
    CandleStore::init(&store).expect("a store");
    (dir, store)
}

/// What `store` holds of `market`, oldest first.
fn held(store: &SqliteStore, market: &MarketId) -> Vec<Candle> {
    store
        .load_candles(market, CandleQuery::default())
        .expect("the candles")
}

/// A request for `market`'s bars.
fn request(
    market: &MarketId,
    start_time_ms: Option<TimestampMs>,
    end_time_ms: Option<TimestampMs>,
    limit: Option<u16>,
) -> KlineRequest {
    KlineRequest {
        symbol: market.symbol.clone(),
        interval: market.interval,
        start_time_ms,
        end_time_ms,
        limit,
    }
}

/// The market's bars the source answers for the minutes from `from` to
/// `to` after [`T`].
async fn fetch(
    source: &RemoteMarketDataSource,
    from: i64,
    to: i64,
    limit: Option<u16>,
) -> Vec<Candle> {
    let window = request(
        &market(),
        Some(T + from * MINUTE),
        Some(T + to * MINUTE),
        limit,
    );
    source.fetch_klines(&window).await.expect("bars")
}

/// A bar as the wire carries it.
fn wire_bar(candle: &Candle) -> Bar {
    Bar {
        open_time_ms: candle.open_time_ms,
        close_time_ms: candle.close_time_ms,
        open: candle.open.into(),
        high: candle.high.into(),
        low: candle.low.into(),
        close: candle.close.into(),
        volume: candle.volume.into(),
        trades: candle.trades,
    }
}

/// The frame that sends `market`'s bar of `minute`.
fn bar_frame(market: &MarketId, minute: i64) -> String {
    let frame = ServerFrame::BarClosed(BarClosed {
        exchange: market.exchange.venue().as_str().to_string(),
        category: market.category().as_str().to_string(),
        symbol: market.symbol.as_str().to_string(),
        interval: market.interval.as_str().to_string(),
        bar: wire_bar(&bar(minute)),
        ingest_ms: None,
    });
    serde_json::to_string(&frame).expect("a frame")
}

/// The frame that says `market`'s bars of the minutes from `first` to
/// `last` are not sent.
fn gap_frame(market: &MarketId, first: i64, last: i64, reason: GapReason) -> String {
    let frame = ServerFrame::GapNotice(GapNotice {
        exchange: market.exchange.venue().as_str().to_string(),
        category: market.category().as_str().to_string(),
        symbol: market.symbol.as_str().to_string(),
        interval: market.interval.as_str().to_string(),
        first_open_ms: T + first * MINUTE,
        last_open_ms: T + last * MINUTE,
        reason,
    });
    serde_json::to_string(&frame).expect("a frame")
}

/// An exchange's own market data, as far as a source asks it: a symbol's
/// rules and the exchange's clock, and never a bar.
#[derive(Debug)]
struct Venue {
    line: ExchangeId,
    production: bool,
}

impl ExchangeConnector for Venue {
    fn exchange_id(&self) -> ExchangeId {
        self.line
    }

    fn capabilities(&self) -> ExchangeCapabilities {
        ExchangeCapabilities {
            market_data: MarketDataCapabilities {
                max_klines_per_request: 1_000,
                symbol_rules: true,
                server_time: true,
                top_of_book: false,
                klines_settle_ms: 5_000,
            },
            ..ExchangeCapabilities::default()
        }
    }

    fn is_production(&self) -> bool {
        self.production
    }
}

#[async_trait]
impl MarketDataConnector for Venue {
    async fn fetch_klines(&self, _: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
        Err(ExchangeError::InvalidRequest {
            message: "the exchange was asked for bars a server serves".to_string(),
        })
    }

    async fn fetch_symbol_rules(&self, symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
        let step = Some(decimal("0.001"));
        Ok(SymbolRules {
            symbol: symbol.clone(),
            base_asset: "BTC".to_string(),
            quote_asset: "USDT".to_string(),
            min_qty: step,
            max_qty: None,
            step_size: step,
            market_min_qty: step,
            market_max_qty: None,
            market_step_size: step,
            min_notional: Some(Decimal::from(10)),
            tick_size: Some(decimal("0.01")),
            min_price: Some(decimal("0.01")),
            max_price: None,
        })
    }

    async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
        Ok(42)
    }
}

/// A source of the tests' line at a server played by `router`, and the
/// server's URL.
async fn source_at(router: axum::Router) -> (RemoteMarketDataSource, url::Url) {
    let (url, _) = crate::net::client::tests::serve(router).await;
    let client = RemoteClient::connect(url.clone(), None)
        .await
        .expect("connected");
    (RemoteMarketDataSource::new(client, EXCHANGE), url)
}

/// What a server answers a query with: the range it was asked for, as
/// `segments` and `tip`.
fn answer(
    query: &crate::protocol::segments::CandleRangeQuery,
    segments: Vec<crate::protocol::segments::SegmentEntry>,
    tip: &[Candle],
) -> crate::protocol::segments::CandleRange {
    crate::protocol::segments::CandleRange {
        exchange: query.exchange.clone(),
        category: query.category.clone().expect("a category"),
        symbol: query.symbol.clone(),
        interval: query.interval.clone(),
        start_open_ms: query.start_open_ms,
        end_open_ms: query.end_open_ms,
        segments,
        tip: tip.iter().map(wire_bar).collect(),
        message: None,
    }
}
