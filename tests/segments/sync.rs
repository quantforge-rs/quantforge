//! Data sync storing settled candles only, and packing the windows its
//! passes close.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use quantforge::{
    Candle, CandleQuery, CandleStore, DataSyncConfig, DataSyncEngine, ExchangeCapabilities,
    ExchangeConnector, ExchangeError, ExchangeId, Interrupts, Interval, KlineRequest,
    MarketDataConnector, MarketId, SegmentPlan, SegmentStore, SqliteStore, Symbol, SymbolRules,
    SyncTransport, TimestampMs, now_utc_ms,
};
use rust_decimal::Decimal;
use tempfile::TempDir;

const MINUTE: i64 = 60_000;
const DAY: i64 = 86_400_000;
/// 2024-01-01T00:00:00Z: long settled.
const T: i64 = 1_704_067_200_000;

fn m1() -> MarketId {
    MarketId::new(
        ExchangeId::BinanceSpot,
        Symbol::new("BTCUSDT").expect("symbol"),
        Interval::M1,
    )
}

fn candle(interval: Interval, open_time_ms: i64, close: &str) -> Candle {
    let close: Decimal = close.parse().expect("close");
    Candle {
        open_time_ms,
        close_time_ms: open_time_ms + interval.step_ms() - 1,
        open: close,
        high: close,
        low: close,
        close,
        volume: "0.50000000".parse().expect("volume"),
        trades: Some(open_time_ms.rem_euclid(97) as u64),
    }
}

/// `count` one-minute candles from `from`, each with its own close.
fn minutes(from: i64, count: i64) -> Vec<Candle> {
    (0..count)
        .map(|index| {
            candle(
                Interval::M1,
                from + index * MINUTE,
                &format!("{}.{:02}", 100 + index % 50, index % 100),
            )
        })
        .collect()
}

fn store() -> (TempDir, SqliteStore) {
    let tempdir = tempfile::tempdir().expect("tempdir");
    let store = SqliteStore::new(tempdir.path().join("market.sqlite"));
    CandleStore::init(&store).expect("init");
    (tempdir, store)
}

fn plan(store: &SqliteStore, market: &MarketId, first: i64, last: i64) -> SegmentPlan {
    store.resolve_segments(market, first, last).expect("plan")
}

/// Serves its pages in order, then nothing, asking the sync to stop as it
/// serves one where it was made `interrupting`.
struct ScriptedSource {
    pages: Mutex<VecDeque<Vec<Candle>>>,
    interrupts: Option<Interrupts>,
}

impl ScriptedSource {
    fn new(pages: Vec<Vec<Candle>>) -> Self {
        Self {
            pages: Mutex::new(pages.into()),
            interrupts: None,
        }
    }

    fn interrupting(pages: Vec<Vec<Candle>>, interrupts: &Interrupts) -> Self {
        Self {
            interrupts: Some(interrupts.clone()),
            ..Self::new(pages)
        }
    }
}

impl ExchangeConnector for ScriptedSource {
    fn exchange_id(&self) -> ExchangeId {
        ExchangeId::BinanceSpot
    }

    fn capabilities(&self) -> ExchangeCapabilities {
        ExchangeCapabilities::default()
    }

    fn is_production(&self) -> bool {
        false
    }
}

#[async_trait::async_trait]
impl MarketDataConnector for ScriptedSource {
    async fn fetch_klines(&self, _request: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
        if let Some(interrupts) = &self.interrupts {
            interrupts.interrupt();
        }
        Ok(self
            .pages
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or_default())
    }

    async fn fetch_symbol_rules(&self, _symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
        unreachable!("data sync never fetches symbol rules")
    }

    async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
        unreachable!("data sync never reads the server time")
    }
}

/// One pass over `start..=end`.
fn config(start: i64, end: Option<i64>) -> DataSyncConfig {
    DataSyncConfig {
        market: m1(),
        start_time_ms: Some(start),
        end_time_ms: end,
        batch_limit: 1000,
        follow: false,
        poll_interval: Duration::from_millis(1),
        max_loops: Some(1),
        transport: SyncTransport::Rest,
    }
}

#[tokio::test]
async fn data_sync_packs_each_window_its_pass_closes() {
    let (_tempdir, store) = store();
    let candles = minutes(T, 1441);
    let source = ScriptedSource::new(vec![candles[..1000].to_vec(), candles[1000..].to_vec()]);
    let summary = DataSyncEngine::new(&source, &store)
        .with_segments(&store)
        .run(&config(T, Some(T + DAY)))
        .await
        .expect("sync");
    assert_eq!(summary.written, 1441);
    assert_eq!(summary.segments_built, 1);

    let plan = plan(&store, &m1(), T, T + DAY);
    assert_eq!(plan.segments.len(), 1);
    assert_eq!(plan.segments[0].window_start_ms, T);
    assert_eq!(plan.tip.map(|tip| tip.first_open_ms), Some(T + DAY));
}

#[tokio::test]
async fn an_interrupted_sync_packs_the_page_it_stored_asks_for_no_other_and_sleeps_no_more() {
    let (_tempdir, store) = store();
    let candles = minutes(T, 1500);
    // A sync that would follow the market for ever, asked to stop while
    // its first page, a day and a minute, is on its way.
    let interrupts = Interrupts::new();
    let source = ScriptedSource::interrupting(
        vec![candles[..1441].to_vec(), candles[1441..].to_vec()],
        &interrupts,
    );
    let following = DataSyncConfig {
        follow: true,
        poll_interval: Duration::from_secs(3_600),
        max_loops: None,
        ..config(T, None)
    };
    let engine = DataSyncEngine::new(&source, &store)
        .with_segments(&store)
        .with_interrupts(&interrupts);
    let summary = tokio::time::timeout(Duration::from_secs(30), engine.run(&following))
        .await
        .expect("an interrupted sync stops")
        .expect("sync");
    assert_eq!((summary.iterations, summary.written), (1, 1441));
    assert_eq!(summary.segments_built, 1, "the day it stored is packed");
    assert_eq!(
        source.pages.lock().expect("lock").len(),
        1,
        "the next page was never asked for"
    );
}

#[tokio::test]
async fn data_sync_without_a_segment_store_packs_nothing() {
    let (_tempdir, store) = store();
    let source = ScriptedSource::new(vec![minutes(T, 1441)]);
    let summary = DataSyncEngine::new(&source, &store)
        .run(&config(T, Some(T + DAY)))
        .await
        .expect("sync");
    assert_eq!(summary.segments_built, 0);
    assert!(plan(&store, &m1(), T, T + DAY).segments.is_empty());
}

#[tokio::test]
async fn the_first_pass_packs_what_earlier_writes_left_even_when_it_writes_nothing() {
    let (_tempdir, store) = store();
    store
        .upsert_candles(&m1(), &minutes(T, 1441))
        .expect("an earlier writer");
    let source = ScriptedSource::new(Vec::new());
    let summary = DataSyncEngine::new(&source, &store)
        .with_segments(&store)
        .run(&config(T + DAY + MINUTE, Some(T + 2 * DAY)))
        .await
        .expect("sync");
    assert_eq!(summary.written, 0);
    assert_eq!(summary.segments_built, 1);
    assert_eq!(store.refresh_segments(&m1()).expect("refresh").built, 0);
}

#[tokio::test]
async fn a_candle_still_forming_is_not_stored() {
    let (_tempdir, store) = store();
    let now = now_utc_ms();
    let forming = now - now.rem_euclid(MINUTE);
    // Two candles that closed over a minute ago, and the one forming now.
    let source = ScriptedSource::new(vec![vec![
        candle(Interval::M1, forming - 3 * MINUTE, "1"),
        candle(Interval::M1, forming - 2 * MINUTE, "2"),
        candle(Interval::M1, forming, "3"),
    ]]);
    let summary = DataSyncEngine::new(&source, &store)
        .with_segments(&store)
        .run(&config(forming - 3 * MINUTE, None))
        .await
        .expect("sync");
    assert_eq!(summary.written, 2);
    assert_eq!(summary.last_open_time_ms, Some(forming - 2 * MINUTE));
    let stored: Vec<i64> = store
        .load_candles(&m1(), CandleQuery::default())
        .expect("load")
        .iter()
        .map(|candle| candle.open_time_ms)
        .collect();
    assert_eq!(stored, vec![forming - 3 * MINUTE, forming - 2 * MINUTE]);
}
