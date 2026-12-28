//! A line's candles held to its listing: what is refused before a candle is
//! asked for, where a contract's history is cut, and how long a listing is
//! kept. The line here is two hand-written connectors: one lists what it is
//! given, and one serves whatever it is asked and keeps the requests.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};

use rust_decimal::Decimal;

use super::*;
use crate::model::futures::{
    ContractKind, FaceValueSource, InstrumentSpec, InverseContract, PriceSnapshot, TradingStatus,
    UsdIndex,
};
use crate::model::{Asset, Category, Environment, FaceValue, InstrumentId, Price, Quantity};
use crate::ports::futures::{FuturesCapabilities, FuturesConnector};
use crate::ports::{MarketDataCapabilities, StreamCapabilities};

const MINUTE_MS: TimestampMs = 60_000;
/// 2025-01-31T09:00:00Z, when a contract of these tests was delisted.
const DELISTED_MS: TimestampMs = 1_738_314_000_000;

fn asset(code: &str) -> Asset {
    Asset::new(code).expect("an asset")
}

fn symbol(text: &str) -> Symbol {
    Symbol::new(text).expect("a symbol")
}

/// A trading USDT perpetual of `exchange`, read at `DELISTED_MS`.
fn perpetual(exchange: ExchangeId, name: &str) -> InstrumentSpec {
    let category = exchange.category();
    let qty = |value: i64| Quantity::for_category(category, Decimal::from(value)).expect("a qty");
    let (base, quote) = match category {
        Category::Inverse => ("BTC", "USD"),
        Category::Spot | Category::Linear => ("BTC", "USDT"),
    };
    let settle = if category == Category::Inverse {
        base
    } else {
        quote
    };
    InstrumentSpec {
        id: InstrumentId::new(exchange, symbol(name), asset(settle)),
        base: asset(base),
        quote: asset(quote),
        contract: ContractKind::Perpetual,
        status: TradingStatus::Trading,
        delist_at_ms: None,
        inverse: (category == Category::Inverse).then(|| InverseContract {
            face_value: FaceValue::new(Decimal::from(100)).expect("a face value"),
            source: FaceValueSource::Metadata,
        }),
        tick: Price::new(Decimal::new(1, 1)).expect("a tick"),
        step: qty(1),
        market_step: qty(1),
        min_qty: qty(1),
        market_min_qty: qty(1),
        market_max_qty: qty(1_000),
        min_notional: None,
        leverage: None,
        observed_at_ms: DELISTED_MS,
    }
}

/// A line's listing as its venue gives it, and how often it was read.
struct Venue {
    exchange: ExchangeId,
    listed: Mutex<Vec<InstrumentSpec>>,
    reads: AtomicUsize,
}

impl FuturesConnector for Venue {
    fn exchange_id(&self) -> ExchangeId {
        self.exchange
    }

    fn environment(&self) -> Environment {
        Environment::Demo
    }

    fn capabilities(&self) -> FuturesCapabilities {
        FuturesCapabilities::default()
    }
}

#[async_trait]
impl InstrumentConnector for Venue {
    async fn instruments(&self) -> Result<Vec<FuturesInstrument>, ExchangeError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let listed = self.listed.lock().expect("the listing").clone();
        Ok(listed
            .into_iter()
            .map(|spec| FuturesInstrument::try_from(spec).expect("an instrument"))
            .collect())
    }

    async fn prices(&self, _: &InstrumentId) -> Result<PriceSnapshot, ExchangeError> {
        Err(ExchangeError::InvalidRequest {
            message: "a listing has no prices".to_string(),
        })
    }

    async fn usd_index(&self, _: &Asset) -> Result<UsdIndex, ExchangeError> {
        Err(ExchangeError::InvalidRequest {
            message: "a listing has no index".to_string(),
        })
    }
}

/// A window a host was asked for: the symbol, and the open times it starts
/// and ends at.
type Asked = (Symbol, Option<TimestampMs>, Option<TimestampMs>);

/// A host that answers for any symbol, as a venue's does for another
/// line's: a candle a minute from the start asked for, and the same on its
/// stream. It keeps each window it was asked for.
struct AnyHost {
    exchange: ExchangeId,
    asked: Mutex<Vec<Asked>>,
    streamed: Vec<TimestampMs>,
}

fn candle(open_ms: TimestampMs) -> Candle {
    Candle {
        open_time_ms: open_ms,
        close_time_ms: open_ms + MINUTE_MS - 1,
        open: Decimal::ONE,
        high: Decimal::ONE,
        low: Decimal::ONE,
        close: Decimal::ONE,
        volume: Decimal::ZERO,
        trades: Some(0),
    }
}

impl ExchangeConnector for AnyHost {
    fn exchange_id(&self) -> ExchangeId {
        self.exchange
    }

    fn capabilities(&self) -> ExchangeCapabilities {
        ExchangeCapabilities {
            market_data: MarketDataCapabilities {
                max_klines_per_request: 3,
                ..MarketDataCapabilities::default()
            },
            streams: StreamCapabilities {
                klines: true,
                ..StreamCapabilities::default()
            },
            ..ExchangeCapabilities::default()
        }
    }

    fn is_production(&self) -> bool {
        false
    }
}

#[async_trait]
impl MarketDataConnector for AnyHost {
    async fn fetch_klines(&self, request: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
        self.asked.lock().expect("the requests").push((
            request.symbol.clone(),
            request.start_time_ms,
            request.end_time_ms,
        ));
        let start = request.start_time_ms.expect("a start");
        let end = request.end_time_ms.unwrap_or(TimestampMs::MAX);
        Ok((0..3)
            .map(|bar| start + bar * MINUTE_MS)
            .filter(|open_ms| *open_ms <= end)
            .map(candle)
            .collect())
    }

    async fn fetch_symbol_rules(&self, _: &Symbol) -> Result<SymbolRules, ExchangeError> {
        Err(ExchangeError::InvalidRequest {
            message: "no symbol rules".to_string(),
        })
    }

    async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
        Ok(DELISTED_MS)
    }

    async fn stream_klines(
        &self,
        _: &Symbol,
        _: Interval,
    ) -> Result<Box<dyn KlineStream>, ExchangeError> {
        Ok(Box::new(Scripted(
            self.streamed.iter().copied().map(candle).collect(),
        )))
    }
}

/// A stream that brings its candles and then ends.
struct Scripted(VecDeque<Candle>);

#[async_trait]
impl KlineStream for Scripted {
    async fn next_closed(&mut self) -> Result<Option<Candle>, ExchangeError> {
        Ok(self.0.pop_front())
    }
}

/// A line of `exchange` that lists `listed`, its host and its market data.
fn line(
    exchange: ExchangeId,
    listed: Vec<InstrumentSpec>,
    streamed: Vec<TimestampMs>,
) -> (Arc<Venue>, Arc<AnyHost>, FuturesMarketData) {
    line_keeping(exchange, listed, streamed, RULES_TTL)
}

/// The same, whose market data keeps a contract's listing for `kept_for`.
fn line_keeping(
    exchange: ExchangeId,
    listed: Vec<InstrumentSpec>,
    streamed: Vec<TimestampMs>,
    kept_for: Duration,
) -> (Arc<Venue>, Arc<AnyHost>, FuturesMarketData) {
    let venue = Arc::new(Venue {
        exchange,
        listed: Mutex::new(listed),
        reads: AtomicUsize::new(0),
    });
    let host = Arc::new(AnyHost {
        exchange,
        asked: Mutex::default(),
        streamed,
    });
    let market = FuturesMarketData {
        listing: Arc::new(Listing {
            exchange,
            instruments: venue.clone(),
            kept_for,
            listed: Mutex::default(),
        }),
        candles: host.clone(),
    };
    (venue, host, market)
}

fn window(name: &str, start_ms: TimestampMs, end_ms: Option<TimestampMs>) -> KlineRequest {
    KlineRequest {
        symbol: symbol(name),
        interval: Interval::M1,
        start_time_ms: Some(start_ms),
        end_time_ms: end_ms,
        limit: Some(3),
    }
}

// The other line's symbol, which the host would answer for: its family is
// never taken from where it was asked, nor from how its name ends.
#[tokio::test]
async fn a_symbol_the_line_does_not_list_is_refused_before_a_candle_or_a_stream_is_asked_for() {
    let listed = vec![perpetual(ExchangeId::BinanceInverse, "BTCUSD_PERP")];
    let (listing, host, market) = line(ExchangeId::BinanceInverse, listed, vec![0]);
    for name in ["BTCUSDT", "BTCUSD", "BTCUSD_PER"] {
        let page = market.fetch_klines(&window(name, 0, None)).await;
        let page = page.expect_err("another line's symbol");
        assert_eq!(page.kind(), ExchangeErrorKind::UnknownSymbol);
        assert_eq!(
            page.to_string(),
            format!(
                "api error: code=None message=binance inverse lists no {name}: a line's candles \
                 are read only for a contract its own listing holds"
            )
        );
        let Err(stream) = market.stream_klines(&symbol(name), Interval::M1).await else {
            panic!("a stream of {name} was opened");
        };
        assert_eq!(stream.kind(), ExchangeErrorKind::UnknownSymbol);
    }
    assert!(host.asked.lock().expect("the requests").is_empty());
    // A symbol that is not listed is never kept as one: each was looked up.
    assert_eq!(listing.reads.load(Ordering::SeqCst), 6);

    let own = market.fetch_klines(&window("btcusd_perp", 0, None)).await;
    assert_eq!(own.expect("its own contract").len(), 3);
}

#[tokio::test]
async fn a_contract_outside_the_universe_is_refused_and_one_that_stopped_trading_is_read() {
    let mut dated = perpetual(ExchangeId::BinanceLinear, "BTCUSDT_270326");
    dated.contract = ContractKind::Dated { delivery_ms: 7 };
    let mut tradfi = perpetual(ExchangeId::BinanceLinear, "TSLAUSDT");
    tradfi.contract = ContractKind::TradFiPerpetual;
    let mut usdc = perpetual(ExchangeId::BinanceLinear, "BTCUSDC");
    usdc.id.settle = asset("USDC");
    usdc.quote = asset("USDC");
    let mut halted = perpetual(ExchangeId::BinanceLinear, "BTCUSDT");
    halted.status = TradingStatus::Other("TRADING_HALT".to_string());
    let listed = vec![dated, tradfi, usdc, halted];
    let (_, host, market) = line(ExchangeId::BinanceLinear, listed, Vec::new());
    for (name, why) in [
        (
            "BTCUSDT_270326",
            "dated futures are outside the v0.3 universe",
        ),
        (
            "TSLAUSDT",
            "TradFi perpetuals are outside the v0.3 universe",
        ),
        (
            "BTCUSDC",
            "linear contracts settled in USDC are refused; only USDT is",
        ),
    ] {
        let error = market.instrument(&symbol(name)).await.expect_err("outside");
        assert_eq!(
            error.to_string(),
            format!(
                "invalid request: binance linear {name} is outside the universe whose candles \
                 are read: {why}"
            )
        );
        assert!(market.fetch_klines(&window(name, 0, None)).await.is_err());
    }
    assert!(host.asked.lock().expect("the requests").is_empty());
    let halted = market
        .fetch_klines(&window("BTCUSDT", 0, Some(MINUTE_MS)))
        .await;
    assert_eq!(halted.expect("its history").len(), 2);
}

// Binance goes on serving a delisted contract's bars, flat at its
// settlement price: none that opens from the delisting on is its history.
#[tokio::test]
async fn a_delisted_contracts_candles_end_at_its_delisting_on_its_pages_and_on_its_stream() {
    let mut delisted = perpetual(ExchangeId::BinanceLinear, "OMGUSDT");
    delisted.status = TradingStatus::Other("SETTLING".to_string());
    delisted.delist_at_ms = Some(DELISTED_MS);
    let last_ms = DELISTED_MS - MINUTE_MS;
    let streamed = vec![last_ms, DELISTED_MS, DELISTED_MS + MINUTE_MS];
    let (_, host, market) = line(ExchangeId::BinanceLinear, vec![delisted], streamed);

    // A window across the delisting is asked for up to its last millisecond.
    let across = window("OMGUSDT", last_ms, Some(DELISTED_MS + 10 * MINUTE_MS));
    let page = market.fetch_klines(&across).await.expect("a page");
    assert_eq!(
        page.iter().map(|c| c.open_time_ms).collect::<Vec<_>>(),
        [last_ms]
    );
    // One without an end is given that end, and one that starts at the
    // delisting is answered empty with no request.
    let open_ended = market.fetch_klines(&window("OMGUSDT", last_ms, None)).await;
    assert_eq!(open_ended.expect("a page").len(), 1);
    let after = window("OMGUSDT", DELISTED_MS, Some(DELISTED_MS + MINUTE_MS));
    assert!(
        market
            .fetch_klines(&after)
            .await
            .expect("nothing")
            .is_empty()
    );
    let before = window("OMGUSDT", 0, Some(MINUTE_MS));
    assert_eq!(market.fetch_klines(&before).await.expect("a page").len(), 2);
    assert_eq!(
        *host.asked.lock().expect("the requests"),
        [
            (symbol("OMGUSDT"), Some(last_ms), Some(DELISTED_MS - 1)),
            (symbol("OMGUSDT"), Some(last_ms), Some(DELISTED_MS - 1)),
            (symbol("OMGUSDT"), Some(0), Some(MINUTE_MS)),
        ]
    );

    let mut stream = market
        .stream_klines(&symbol("OMGUSDT"), Interval::M1)
        .await
        .expect("a stream");
    let first = stream.next_closed().await.expect("a candle");
    assert_eq!(first.map(|candle| candle.open_time_ms), Some(last_ms));
    assert_eq!(stream.next_closed().await.expect("its end"), None);
}

// The delisting is announced while the connection is open: the listing is
// read again as it grows old, and the candles from then on are passed over.
#[tokio::test(start_paused = true)]
async fn a_delisting_learnt_of_while_a_stream_is_open_ends_its_candles_too() {
    let minute = Duration::from_secs(60);
    let listed = vec![perpetual(ExchangeId::BinanceLinear, "OMGUSDT")];
    let streamed = vec![
        DELISTED_MS - 2 * MINUTE_MS,
        DELISTED_MS - MINUTE_MS,
        DELISTED_MS,
        DELISTED_MS + MINUTE_MS,
    ];
    let (venue, _, market) = line_keeping(ExchangeId::BinanceLinear, listed, streamed, minute);
    let mut stream = market
        .stream_klines(&symbol("OMGUSDT"), Interval::M1)
        .await
        .expect("a stream");
    let mut next = async || {
        let next = stream.next_closed().await.expect("a read");
        next.map(|candle| candle.open_time_ms)
    };
    assert_eq!(next().await, Some(DELISTED_MS - 2 * MINUTE_MS));
    assert_eq!(venue.reads.load(Ordering::SeqCst), 1);

    venue.listed.lock().expect("the listing")[0].delist_at_ms = Some(DELISTED_MS);
    tokio::time::advance(minute).await;
    assert_eq!(next().await, Some(DELISTED_MS - MINUTE_MS));
    assert_eq!(next().await, None, "the two from the delisting on");
    assert_eq!(venue.reads.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_history_that_ended_before_any_time_counts_from_has_no_candle_and_asks_for_none() {
    let mut never = perpetual(ExchangeId::BinanceLinear, "OMGUSDT");
    never.delist_at_ms = Some(0);
    let (_, host, market) = line(ExchangeId::BinanceLinear, vec![never], Vec::new());
    let mut open_ended = window("OMGUSDT", 0, None);
    open_ended.start_time_ms = None;
    for request in [open_ended, window("OMGUSDT", -5, Some(5))] {
        assert!(
            market
                .fetch_klines(&request)
                .await
                .expect("nothing")
                .is_empty()
        );
    }
    assert!(host.asked.lock().expect("the requests").is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_listing_is_read_once_while_it_is_kept_and_again_after_that() {
    let listed = vec![perpetual(ExchangeId::BinanceLinear, "BTCUSDT")];
    let (listing, _, market) = line_keeping(
        ExchangeId::BinanceLinear,
        listed,
        Vec::new(),
        Duration::from_secs(60),
    );
    for _ in 0..3 {
        market
            .fetch_klines(&window("BTCUSDT", 0, None))
            .await
            .expect("a page");
    }
    let units = market.instrument(&symbol("BTCUSDT")).await.expect("listed");
    assert_eq!(units.candle_units().volume.to_string(), "BTC");
    assert_eq!(listing.reads.load(Ordering::SeqCst), 1);
    tokio::time::advance(Duration::from_secs(60)).await;
    market
        .fetch_klines(&window("BTCUSDT", 0, None))
        .await
        .expect("a page");
    assert_eq!(listing.reads.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn the_line_is_described_by_what_reads_its_candles() {
    let listed = vec![perpetual(ExchangeId::BinanceInverse, "BTCUSD_PERP")];
    let (_, host, market) = line(ExchangeId::BinanceInverse, listed, Vec::new());
    assert_eq!(market.exchange_id(), ExchangeId::BinanceInverse);
    assert_eq!(market.capabilities(), host.capabilities());
    assert!(!market.is_production());
    assert_eq!(market.server_time().await.expect("a clock"), DELISTED_MS);
    let btc = market.instrument(&symbol("BTCUSD_PERP")).await.expect("it");
    assert_eq!(
        btc.candle_units().volume.to_string(),
        "contracts of 100 USD"
    );
    assert_eq!(
        format!("{market:?}"),
        "FuturesMarketData { exchange: BinanceInverse, .. }"
    );
}
