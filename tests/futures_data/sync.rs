//! The sync cases of `tests/fixtures/binance_futures_market_data_cases.json`
//! on each backend: a venue that answers a script, the gateway and the
//! engine a command uses, and a store. Each case is held to the requests
//! and the connections it must make, the candles it must store, what
//! validation must say of them and the windows it must pack; and SQLite
//! and PostgreSQL to each other, down to a segment's name.

use std::any::Any;
use std::str::FromStr;
use std::time::Duration;

use quantforge::exchange::{FuturesGateway, Lane};
use quantforge::{
    Candle, CandleQuery, CandleStore, Category, DataSyncConfig, DataSyncEngine, EngineError,
    Environment, ExchangeId, Interval, MarketId, SegmentPlan, SegmentStore, SqliteStore, Symbol,
    SyncTransport, ValidationIssue, Venue, validate_candles,
};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::stand_in::{StandIn, Step};

/// The fixture `market_data_cases.py` writes.
const CASES: &str = include_str!("../fixtures/binance_futures_market_data_cases.json");

/// Longer than any case takes, a broken connection's wait included.
const BOUND: Duration = Duration::from_secs(60);

#[derive(Deserialize)]
struct Fixture {
    format: u32,
    cases: Vec<Value>,
}

#[derive(Deserialize)]
pub struct Case {
    pub name: String,
    pub line: String,
    pub symbol: String,
    pub interval: String,
    pub describes: Described,
    pub runs: Vec<Run>,
    beside: Option<Beside>,
    expected: Expected,
}

/// What a contract's listing says of its candles.
#[derive(Debug, Deserialize, PartialEq)]
pub struct Described {
    pub instrument: String,
    pub settle: String,
    pub price_unit: String,
    pub volume_unit: String,
    pub candles_end_ms: Option<i64>,
}

#[derive(Deserialize)]
pub struct Run {
    pub config: Config,
    pub steps: Vec<Step>,
    pub expected: Value,
}

#[derive(Deserialize)]
pub struct Config {
    pub start_ms: i64,
    pub end_ms: i64,
    pub limit: u16,
    pub transport: String,
}

/// Another market's candles, which the store holds before the sync.
#[derive(Deserialize)]
struct Beside {
    exchange: String,
    symbol: String,
    candles: Vec<Row>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
struct Row {
    open_time_ms: i64,
    close_time_ms: i64,
    open: String,
    high: String,
    low: String,
    close: String,
    volume: String,
    trades: Option<u64>,
}

#[derive(Deserialize)]
struct Expected {
    stored: Vec<Row>,
    gaps: Vec<(i64, i64)>,
    segments: usize,
}

/// Every sync case of the fixture.
pub fn cases() -> Vec<Case> {
    let fixture: Fixture = serde_json::from_str(CASES).expect("the cases");
    assert_eq!(fixture.format, 1, "a format this test reads");
    fixture
        .cases
        .into_iter()
        .filter(|case| case["call"] == "sync")
        .map(|case| serde_json::from_value(case).expect("a sync case"))
        .collect()
}

pub fn category(line: &str) -> Category {
    match line {
        "linear" => Category::Linear,
        "inverse" => Category::Inverse,
        other => panic!("no case is of the {other} line"),
    }
}

impl Row {
    fn of(candle: &Candle) -> Self {
        Self {
            open_time_ms: candle.open_time_ms,
            close_time_ms: candle.close_time_ms,
            open: candle.open.to_string(),
            high: candle.high.to_string(),
            low: candle.low.to_string(),
            close: candle.close.to_string(),
            volume: candle.volume.to_string(),
            trades: candle.trades,
        }
    }

    fn candle(&self) -> Candle {
        let exact = |text: &str| Decimal::from_str_exact(text).expect("a decimal");
        Candle {
            open_time_ms: self.open_time_ms,
            close_time_ms: self.close_time_ms,
            open: exact(&self.open),
            high: exact(&self.high),
            low: exact(&self.low),
            close: exact(&self.close),
            volume: exact(&self.volume),
            trades: self.trades,
        }
    }
}

/// A store a sync writes to and packs.
trait Store: CandleStore + SegmentStore {}

impl<T: CandleStore + SegmentStore> Store for T {}

/// One backend's store, and what keeps it there.
struct Backend {
    name: &'static str,
    store: Box<dyn Store>,
    _kept: Box<dyn Any>,
}

fn sqlite() -> Backend {
    let directory = tempfile::tempdir().expect("a directory");
    let store = SqliteStore::new(directory.path().join("market.sqlite"));
    CandleStore::init(&store).expect("init");
    Backend {
        name: "sqlite",
        store: Box::new(store),
        _kept: Box::new(directory),
    }
}

#[cfg(feature = "postgres")]
fn postgres() -> Option<Backend> {
    use crate::server::{IsolatedDatabase, selection, server_url};
    let Some(server) = server_url() else {
        eprintln!("skipping postgres: {} is unset", crate::server::VARIABLE);
        return None;
    };
    let database = IsolatedDatabase::create(&server);
    let store = quantforge::StoreFactory::builtin()
        .open(&selection(&database.url))
        .expect("a store");
    Some(Backend {
        name: "postgres",
        store: Box::new(store),
        _kept: Box::new(database),
    })
}

#[cfg(not(feature = "postgres"))]
fn postgres() -> Option<Backend> {
    None
}

fn stored(store: &dyn Store, market: &MarketId) -> Vec<Row> {
    let candles = store.load_candles(market, CandleQuery::default());
    candles.expect("the candles").iter().map(Row::of).collect()
}

/// What `case` leaves in `backend`'s store: its candles and its segments.
async fn replay(case: &Case, backend: &Backend) -> (Vec<Row>, SegmentPlan) {
    let name = format!("{} on {}", case.name, backend.name);
    let store: &dyn Store = backend.store.as_ref();
    let venue = StandIn::start().await;
    let gateway = FuturesGateway::at_stand_in(Venue::Binance, Environment::Demo, &venue.url)
        .expect("a gateway");
    let category = category(&case.line);
    let market_data = gateway
        .market_data(category, Lane::Monitoring)
        .expect("the line's candles");
    let symbol = Symbol::new(&case.symbol).expect("a symbol");
    let interval = Interval::from_str(&case.interval).expect("an interval");
    let line = ExchangeId::from_parts(Venue::Binance, category);
    let market = MarketId::new(line, symbol.clone(), interval);

    let beside = case.beside.as_ref().map(|beside| {
        let exchange = ExchangeId::from_str(&beside.exchange).expect("a product line");
        let symbol = Symbol::new(&beside.symbol).expect("a symbol");
        let market = MarketId::new(exchange, symbol, interval);
        let candles: Vec<Candle> = beside.candles.iter().map(Row::candle).collect();
        store
            .upsert_candles(&market, &candles)
            .expect("the other market's candles");
        market
    });

    for (index, run) in case.runs.iter().enumerate() {
        venue.expect(run.steps.clone());
        if index == 0 {
            let instrument = market_data.instrument(&symbol).await.expect("the listing");
            let units = instrument.candle_units();
            let described = Described {
                instrument: instrument.id().to_string(),
                settle: instrument.id().settle.to_string(),
                price_unit: units.price.to_string(),
                volume_unit: units.volume.to_string(),
                candles_end_ms: instrument.candles_end_ms(),
            };
            assert_eq!(described, case.describes, "{name}");
        }
        let streams = run.config.transport == "ws";
        let config = DataSyncConfig {
            market: market.clone(),
            start_time_ms: Some(run.config.start_ms),
            end_time_ms: Some(run.config.end_ms),
            batch_limit: run.config.limit,
            follow: streams,
            poll_interval: Duration::from_secs(1),
            max_loops: None,
            transport: if streams {
                SyncTransport::Stream
            } else {
                SyncTransport::Rest
            },
        };
        let engine = DataSyncEngine::new(&market_data, store).with_segments(store);
        let outcome = tokio::time::timeout(BOUND, engine.run(&config)).await;
        let outcome = match outcome.unwrap_or_else(|_| panic!("{name}: run {index} did not end")) {
            Ok(summary) => json!({
                "first_synced_open_time_ms": summary.first_synced_open_time_ms,
                "last_open_time_ms": summary.last_open_time_ms,
            }),
            Err(EngineError::Exchange(error)) => json!({ "error": error.kind().as_str() }),
            Err(other) => panic!("{name}: run {index} failed with {other}"),
        };
        venue.assert_played(&format!("{name}, run {index}"));
        assert_eq!(outcome, run.expected, "{name}, run {index}");
    }

    let rows = stored(store, &market);
    assert_eq!(rows, case.expected.stored, "{name}");
    let candles: Vec<Candle> = rows.iter().map(Row::candle).collect();
    let gaps: Vec<(i64, i64)> = validate_candles(&market, &candles)
        .issues
        .into_iter()
        .map(|issue| match issue {
            ValidationIssue::Gap {
                expected_open_time_ms,
                open_time_ms,
            } => (expected_open_time_ms, open_time_ms),
            other => panic!("{name}: validation found {other:?}"),
        })
        .collect();
    assert_eq!(gaps, case.expected.gaps, "{name}");
    let (first, last) = match (rows.first(), rows.last()) {
        (Some(first), Some(last)) => (first.open_time_ms, last.open_time_ms),
        _ => (0, 0),
    };
    let plan = store
        .resolve_segments(&market, first, last)
        .expect("a plan");
    assert_eq!(plan.segments.len(), case.expected.segments, "{name}");
    if let (Some(market), Some(beside)) = (beside, &case.beside) {
        assert_eq!(
            stored(store, &market),
            beside.candles,
            "{name}: the other market"
        );
    }
    (rows, plan)
}

#[tokio::test(flavor = "multi_thread")]
async fn every_sync_case_stores_what_the_model_says_and_both_backends_agree() {
    let cases = cases();
    assert!(cases.len() >= 9, "found {}", cases.len());
    for case in &cases {
        let on_sqlite = replay(case, &sqlite()).await;
        if let Some(postgres) = postgres() {
            let on_postgres = replay(case, &postgres).await;
            assert_eq!(
                on_sqlite, on_postgres,
                "{}: the two stores differ",
                case.name
            );
        }
    }
    for line in ["linear", "inverse"] {
        for transport in ["rest", "ws"] {
            let covered = cases.iter().any(|case| {
                case.line == line
                    && case
                        .runs
                        .iter()
                        .any(|run| run.config.transport == transport)
            });
            assert!(covered, "no case syncs the {line} line over {transport}");
        }
    }
}
