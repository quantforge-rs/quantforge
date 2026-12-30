//! A sync that publishes, from an exchange whose minutes closed long ago
//! into a real store: each candle handed on once the store holds it, oldest
//! first and once; none of a write that failed, was rolled back or lost its
//! answer; a candle its publisher fails stored all the same; and a candle
//! another writer stored first taken like any other. The tests of a sync
//! left to itself, beside `unattended`, use the store that fails on cue.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use async_trait::async_trait;

use super::*;
use crate::engine::EngineError;
use crate::engine::data_sync::{DataSyncConfig, DataSyncEngine, SyncTransport};
use crate::ports::klines::tests::{HISTORY_START_MS, History, candle};
use crate::ports::publisher::tests::Recorded;
use crate::{
    CandleQuery, ExchangeCapabilities, ExchangeConnector, ExchangeError, ExchangeId, Interval,
    KlineRequest, MarketCoverage, MarketDataConnector, PublishError, SqliteStore, Symbol,
    SymbolRules,
};

const MINUTE_MS: i64 = 60_000;

fn market() -> MarketId {
    MarketId::new(
        ExchangeId::BinanceSpot,
        Symbol::new("BTCUSDT").expect("a symbol"),
        Interval::M1,
    )
}

pub(in crate::engine::data_sync) fn store() -> (tempfile::TempDir, SqliteStore) {
    let tempdir = tempfile::tempdir().expect("a tempdir");
    let store = SqliteStore::new(tempdir.path().join("market.sqlite"));
    CandleStore::init(&store).expect("a store");
    (tempdir, store)
}

/// The open time of the history's bar `index`.
pub(in crate::engine::data_sync) fn open(index: i64) -> i64 {
    HISTORY_START_MS + index * MINUTE_MS
}

/// The open times of the history's bars `indexes`.
pub(in crate::engine::data_sync) fn opens(indexes: std::ops::Range<i64>) -> Vec<i64> {
    indexes.map(open).collect()
}

/// A sync over the pages of the history's bars `first` through `last`.
pub(in crate::engine::data_sync) fn window(first: i64, last: i64) -> DataSyncConfig {
    DataSyncConfig {
        market: market(),
        start_time_ms: Some(open(first)),
        end_time_ms: Some(open(last)),
        batch_limit: 1000,
        follow: false,
        poll_interval: Duration::from_secs(5),
        max_loops: None,
        transport: SyncTransport::Rest,
    }
}

/// The open times of the candles `store` holds.
pub(in crate::engine::data_sync) fn stored(store: &SqliteStore) -> Vec<i64> {
    store
        .load_candles(&market(), CandleQuery::default())
        .expect("the candles")
        .iter()
        .map(|candle| candle.open_time_ms)
        .collect()
}

/// The open times the exchange's pages were asked from, in turn.
pub(in crate::engine::data_sync) fn asked(history: &History) -> Vec<i64> {
    history.asked().iter().map(|(start, _)| *start).collect()
}

/// What a write does instead of answering as the store would.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::engine::data_sync) enum Fault {
    /// Another writer held the store: nothing is written.
    Busy,
    /// The transaction lost to another and was rolled back.
    RolledBack,
    /// The store could not be reached: nothing is written.
    Away,
    /// The write lands, and its answer is lost.
    Lost,
    /// The store refuses the statement: nothing is written.
    Broken,
}

/// A real store whose writes fail as scripted, a write for each entry, and
/// from then on as `then` says.
pub(in crate::engine::data_sync) struct Flaky {
    pub(in crate::engine::data_sync) store: SqliteStore,
    script: Mutex<VecDeque<Option<Fault>>>,
    pub(in crate::engine::data_sync) then: Option<Fault>,
}

impl Flaky {
    pub(in crate::engine::data_sync) fn new(
        store: SqliteStore,
        script: impl IntoIterator<Item = Option<Fault>>,
    ) -> Self {
        Self {
            store,
            script: Mutex::new(script.into_iter().collect()),
            then: None,
        }
    }
}

impl CandleStore for Flaky {
    fn init(&self) -> Result<(), StorageError> {
        CandleStore::init(&self.store)
    }

    fn upsert_candles(&self, market: &MarketId, candles: &[Candle]) -> Result<usize, StorageError> {
        let scripted = self.script.lock().expect("the script").pop_front();
        let why = "scripted".to_string();
        match scripted.unwrap_or(self.then) {
            None => self.store.upsert_candles(market, candles),
            Some(Fault::Busy) => Err(StorageError::Contention(why)),
            Some(Fault::RolledBack) => Err(StorageError::Conflict(why)),
            Some(Fault::Away) => Err(StorageError::Unavailable(why)),
            Some(Fault::Lost) => {
                self.store.upsert_candles(market, candles)?;
                Err(StorageError::OutcomeUnknown(why))
            }
            Some(Fault::Broken) => Err(StorageError::other(std::io::Error::other(why))),
        }
    }

    fn load_candles(
        &self,
        market: &MarketId,
        query: CandleQuery,
    ) -> Result<Vec<Candle>, StorageError> {
        self.store.load_candles(market, query)
    }

    fn load_recent_candles(
        &self,
        market: &MarketId,
        limit: usize,
    ) -> Result<Vec<Candle>, StorageError> {
        self.store.load_recent_candles(market, limit)
    }

    fn load_recent_candles_up_to(
        &self,
        market: &MarketId,
        end_time_ms: TimestampMs,
        limit: usize,
    ) -> Result<Vec<Candle>, StorageError> {
        self.store
            .load_recent_candles_up_to(market, end_time_ms, limit)
    }

    fn max_open_time_ms(&self, market: &MarketId) -> Result<Option<TimestampMs>, StorageError> {
        self.store.max_open_time_ms(market)
    }

    fn market_coverage(&self) -> Result<Vec<MarketCoverage>, StorageError> {
        self.store.market_coverage()
    }
}

/// A publisher that looks each bar up in the store as it is handed it.
struct Reading<'a> {
    store: &'a SqliteStore,
    /// Each bar's open time, whether the store held it, and its arrival.
    seen: Mutex<Vec<(i64, bool, Arrival)>>,
}

impl Publisher for Reading<'_> {
    fn publish(&self, bar: &CommittedBar<'_>) -> Result<(), PublishError> {
        let at = bar.candle.open_time_ms;
        let query = CandleQuery {
            start_time_ms: Some(at),
            end_time_ms: Some(at),
            limit: Some(1),
        };
        let held = self.store.load_candles(bar.market, query).expect("a read");
        let seen = (at, held.first() == Some(bar.candle), bar.arrival);
        self.seen.lock().expect("the bars").push(seen);
        Ok(())
    }
}

#[tokio::test]
async fn a_candle_is_handed_on_once_the_store_holds_it_oldest_first_and_once() {
    let (_tempdir, store) = store();
    let history = History::new(25, 10);
    let reading = Reading {
        store: &store,
        seen: Mutex::default(),
    };
    let began = Received::now();
    let summary = DataSyncEngine::new(&history, &store)
        .with_publisher(&reading)
        .run(&window(0, 24))
        .await
        .expect("a sync");
    assert_eq!(summary.written, 25);

    let seen = reading.seen.into_inner().expect("the bars");
    let handed_on: Vec<(i64, bool)> = seen.iter().map(|(at, held, _)| (*at, *held)).collect();
    let held: Vec<(i64, bool)> = opens(0..25).into_iter().map(|at| (at, true)).collect();
    assert_eq!(
        handed_on, held,
        "each bar once, in order, and stored by then"
    );
    // Three pages, each one write: a page's bars came in together, were
    // committed together, and after the page before them.
    for (index, (_, _, arrival)) in seen.iter().enumerate() {
        assert!(arrival.ingest_ms >= began.ms && arrival.ingested >= began.at);
        assert!(arrival.committed >= arrival.ingested);
        let first_of_its_page = seen[index / 10 * 10].2;
        assert_eq!(*arrival, first_of_its_page, "bar {index}");
    }
    assert!(seen[10].2.ingested >= seen[9].2.committed);
    assert!(seen[20].2.ingested >= seen[19].2.committed);
}

#[tokio::test]
async fn a_write_that_does_not_answer_ok_hands_nothing_on_though_it_may_have_landed() {
    for fault in [
        Fault::Busy,
        Fault::RolledBack,
        Fault::Away,
        Fault::Lost,
        Fault::Broken,
    ] {
        let (_tempdir, store) = store();
        let flaky = Flaky::new(store, [Some(fault)]);
        let history = History::new(25, 10);
        let recorded = Recorded::default();
        let failed = DataSyncEngine::new(&history, &flaky)
            .with_publisher(&recorded)
            .run(&window(0, 24))
            .await
            .expect_err("a write that failed");
        assert!(matches!(failed, EngineError::Storage(_)), "{fault:?}");
        assert_eq!(recorded.open_times(), Vec::<i64>::new(), "{fault:?}");
        // Only the write whose answer was lost left its candles behind.
        let landed = if fault == Fault::Lost { 10 } else { 0 };
        assert_eq!(stored(&flaky.store), opens(0..landed), "{fault:?}");
    }
}

#[tokio::test]
async fn a_fetch_that_fails_part_of_the_way_has_handed_on_the_pages_it_stored_and_no_more() {
    let (_tempdir, store) = store();
    let flaky = Flaky::new(store, [None, Some(Fault::RolledBack)]);
    let history = History::new(25, 10);
    let recorded = Recorded::default();
    DataSyncEngine::new(&history, &flaky)
        .with_publisher(&recorded)
        .run(&window(0, 24))
        .await
        .expect_err("a write that was rolled back");
    assert_eq!(recorded.open_times(), opens(0..10));
    assert_eq!(stored(&flaky.store), opens(0..10));
}

#[tokio::test]
async fn a_candle_its_publisher_fails_is_stored_and_the_candles_after_it_are_handed_on() {
    let (_tempdir, store) = store();
    let history = History::new(25, 10);
    let recorded = Recorded::refusing(&[open(3), open(10)]);
    let summary = DataSyncEngine::new(&history, &store)
        .with_publisher(&recorded)
        .run(&window(0, 24))
        .await
        .expect("a sync");
    assert_eq!(summary.written, 25);
    assert_eq!(stored(&store), opens(0..25));
    let handed_on: Vec<i64> = opens(0..25)
        .into_iter()
        .filter(|at| ![open(3), open(10)].contains(at))
        .collect();
    assert_eq!(recorded.open_times(), handed_on);
    for (handed, bar, _) in recorded.bars() {
        assert_eq!((handed, &bar), (market(), &candle(bar.open_time_ms)));
    }
}

/// The history, of which only the first `closed` bars have closed so far.
struct Closing {
    history: History,
    closed: AtomicI64,
}

impl ExchangeConnector for Closing {
    fn exchange_id(&self) -> ExchangeId {
        self.history.exchange_id()
    }

    fn capabilities(&self) -> ExchangeCapabilities {
        self.history.capabilities()
    }

    fn is_production(&self) -> bool {
        false
    }
}

#[async_trait]
impl MarketDataConnector for Closing {
    async fn fetch_klines(&self, request: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
        let newest = open(self.closed.load(Ordering::Relaxed) - 1);
        let mut request = request.clone();
        request.end_time_ms = request.end_time_ms.map(|end| end.min(newest));
        self.history.fetch_klines(&request).await
    }

    async fn fetch_symbol_rules(&self, symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
        self.history.fetch_symbol_rules(symbol).await
    }

    async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
        self.history.server_time().await
    }
}

// Another writer of the store can be ahead of a sync: one that takes each
// candle from the exchange's stream stores it before a sync over the pages,
// which waits for it to settle, has read it. A sync that publishes takes
// such a candle itself all the same, or no one would be told of it; any
// other goes on from the newest candle the store holds, whoever stored it.
#[tokio::test(start_paused = true)]
async fn a_sync_that_publishes_takes_the_candles_another_writer_stored_ahead_of_it() {
    for publishes in [true, false] {
        let (_tempdir, store) = store();
        let ahead: Vec<Candle> = opens(0..13).into_iter().map(candle).collect();
        store.upsert_candles(&market(), &ahead).expect("the others");
        let exchange = Closing {
            history: History::new(15, 10),
            closed: AtomicI64::new(10),
        };
        let recorded = Recorded::default();
        let mut engine = DataSyncEngine::new(&exchange, &store);
        if publishes {
            engine = engine.with_publisher(&recorded);
        }
        let cfg = DataSyncConfig {
            follow: true,
            ..window(5, 14)
        };
        let closes = async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            exchange.closed.store(15, Ordering::Relaxed);
        };
        let (summary, ()) = tokio::join!(engine.run(&cfg), closes);
        summary.expect("a sync");

        assert_eq!(stored(&store), opens(0..15), "publishes: {publishes}");
        // The first pass reads to where the exchange has closed, bar 9. The
        // second begins after it, or after the newest bar stored, bar 12.
        let (second_pass, handed_on) = if publishes {
            (open(10), opens(5..15))
        } else {
            (open(13), Vec::new())
        };
        assert_eq!(
            asked(&exchange.history),
            [open(5), open(10), second_pass],
            "publishes: {publishes}"
        );
        assert_eq!(recorded.open_times(), handed_on, "publishes: {publishes}");
    }
}
