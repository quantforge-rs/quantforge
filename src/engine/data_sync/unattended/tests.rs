//! A sync left to itself, on a paused clock: a write that fails, lands with
//! its answer lost, or is rolled back is waited out and made again, each
//! candle handed on once; a failure that does not pass earns the longest
//! wait; a stop ends the wait; and what a fetch stored before it failed is
//! reported and packed all the same.

use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;

use crate::engine::Interrupts;
use crate::engine::data_sync::sink::tests::{
    Fault, Flaky, asked, open, opens, store, stored, window,
};
use crate::engine::data_sync::{DataSyncConfig, DataSyncEngine};
use crate::ports::klines::tests::History;
use crate::ports::publisher::tests::Recorded;
use crate::{
    Candle, CandleStore, ExchangeCapabilities, ExchangeConnector, ExchangeError, ExchangeErrorKind,
    ExchangeId, KlineRequest, MarketDataConnector, MarketId, SegmentHash, SegmentPlan,
    SegmentRefresh, SegmentStore, SqliteStore, StorageError, Symbol, SymbolRules, TimestampMs,
};

#[tokio::test(start_paused = true)]
async fn an_unattended_sync_waits_each_failure_out_and_hands_every_candle_on_once() {
    let (_tempdir, store) = store();
    // The first page is stored; the second is held up, lands with its
    // answer lost, is rolled back, and finds the store away, in turn.
    let faults = [Fault::Busy, Fault::Lost, Fault::RolledBack, Fault::Away];
    let flaky = Flaky::new(store, std::iter::once(None).chain(faults.map(Some)));
    let history = History::new(25, 10);
    let recorded = Recorded::default();
    let began = tokio::time::Instant::now();
    let summary = DataSyncEngine::new(&history, &flaky)
        .with_publisher(&recorded)
        .unattended()
        .run(&window(0, 24))
        .await
        .expect("a sync that goes on");

    assert_eq!(recorded.open_times(), opens(0..25), "each once, in order");
    assert_eq!(stored(&flaky.store), opens(0..25));
    assert_eq!(summary.last_open_time_ms, Some(open(24)));
    // The page that was stored is not asked for again: the sync goes on
    // from the candle after it, each time.
    let again = [0, 10, 10, 10, 10, 10, 20].map(open);
    assert_eq!(asked(&history), again);
    // A second, two, four and eight, each cut to between half and all.
    let waited = began.elapsed();
    let most = Duration::from_secs(16);
    assert!(
        Duration::from_millis(7_500) <= waited && waited < most,
        "{waited:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn an_unattended_sync_gives_a_failure_that_does_not_pass_the_longest_wait() {
    let (_tempdir, store) = store();
    let flaky = Flaky::new(store, [Some(Fault::Broken)]);
    let history = History::new(5, 10);
    let recorded = Recorded::default();
    let began = tokio::time::Instant::now();
    DataSyncEngine::new(&history, &flaky)
        .with_publisher(&recorded)
        .unattended()
        .run(&window(0, 4))
        .await
        .expect("a sync that goes on");
    assert_eq!(recorded.open_times(), opens(0..5));
    let waited = began.elapsed();
    let most = Duration::from_secs(61);
    assert!(
        Duration::from_secs(30) <= waited && waited < most,
        "{waited:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn an_unattended_sync_ends_when_it_is_asked_to_stop_while_it_waits() {
    let (_tempdir, store) = store();
    let mut flaky = Flaky::new(store, []);
    flaky.then = Some(Fault::Away);
    let history = History::new(5, 10);
    let recorded = Recorded::default();
    let interrupts = Interrupts::new();
    let engine = DataSyncEngine::new(&history, &flaky)
        .with_publisher(&recorded)
        .with_interrupts(&interrupts)
        .unattended();
    let cfg = window(0, 4);
    let stop = async {
        tokio::time::sleep(Duration::from_secs(90)).await;
        interrupts.interrupt();
    };
    let (summary, ()) = tokio::join!(engine.run(&cfg), stop);
    let summary = summary.expect("a sync that was stopped");
    assert_eq!(summary.written, 0);
    assert_eq!(recorded.open_times(), Vec::<i64>::new());
    assert_eq!(stored(&flaky.store), Vec::<i64>::new());
    // It kept trying until then, and no longer.
    assert!(asked(&history).len() > 3, "{:?}", asked(&history));
}

#[tokio::test(start_paused = true)]
async fn an_unattended_sync_stopped_after_it_stored_a_page_says_how_far_it_came() {
    let (_tempdir, store) = store();
    // The first page is stored, and no write after it.
    let mut flaky = Flaky::new(store, [None]);
    flaky.then = Some(Fault::Away);
    let history = History::new(25, 10);
    let recorded = Recorded::default();
    let interrupts = Interrupts::new();
    let engine = DataSyncEngine::new(&history, &flaky)
        .with_publisher(&recorded)
        .with_interrupts(&interrupts)
        .unattended();
    let cfg = window(0, 24);
    let stop = async {
        tokio::time::sleep(Duration::from_secs(90)).await;
        interrupts.interrupt();
    };
    let (summary, ()) = tokio::join!(engine.run(&cfg), stop);
    let summary = summary.expect("a sync that was stopped");
    assert_eq!(recorded.open_times(), opens(0..10));
    assert_eq!(stored(&flaky.store), opens(0..10));
    assert_eq!(summary.written, 10);
    assert_eq!(summary.first_synced_open_time_ms, Some(open(0)));
    assert_eq!(summary.last_open_time_ms, Some(open(9)));
}

/// The history, of which only the first `closed` bars have closed so far,
/// and whose request number `fails`, counted from one, is not answered.
struct Exchange {
    history: History,
    closed: AtomicI64,
    requests: AtomicUsize,
    fails: usize,
}

impl ExchangeConnector for Exchange {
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
impl MarketDataConnector for Exchange {
    async fn fetch_klines(&self, request: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
        if self.requests.fetch_add(1, Ordering::Relaxed) + 1 == self.fails {
            let busy = ExchangeErrorKind::Unavailable;
            return Err(ExchangeError::api(busy, None, "scripted"));
        }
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

/// Segments that pack nothing, and keep the newest candle the store held
/// each time they were asked to.
struct Packing<'a> {
    store: &'a SqliteStore,
    held: Mutex<Vec<Option<i64>>>,
}

impl SegmentStore for Packing<'_> {
    fn refresh_segments(&self, market: &MarketId) -> Result<SegmentRefresh, StorageError> {
        let newest = self.store.max_open_time_ms(market)?;
        self.held.lock().expect("the refreshes").push(newest);
        Ok(SegmentRefresh::default())
    }

    fn resolve_segments(
        &self,
        _: &MarketId,
        _: TimestampMs,
        _: TimestampMs,
    ) -> Result<SegmentPlan, StorageError> {
        Err(StorageError::InvalidArgument(
            "a sync resolves no range".to_string(),
        ))
    }

    fn load_segment(&self, _: &SegmentHash) -> Result<Option<Vec<u8>>, StorageError> {
        Ok(None)
    }
}

// A fetch stores a full page, and its next page is not answered: the sync
// keeps the page, and the pass after its wait finds nothing more to store.
// That pass still packs the segments, since the page closed windows that no
// refresh has seen, and no later write may come to ask for one.
#[tokio::test(start_paused = true)]
async fn the_page_a_failed_fetch_stored_is_packed_by_the_next_pass_though_it_stores_nothing() {
    let (_tempdir, store) = store();
    let exchange = Exchange {
        history: History::new(20, 10),
        closed: AtomicI64::new(5),
        requests: AtomicUsize::new(0),
        // The first pass asks twice, and the second for a page, and then
        // for the one after it.
        fails: 4,
    };
    let packing = Packing {
        store: &store,
        held: Mutex::default(),
    };
    let recorded = Recorded::default();
    let engine = DataSyncEngine::new(&exchange, &store)
        .with_segments(&packing)
        .with_publisher(&recorded)
        .unattended();
    let cfg = DataSyncConfig {
        follow: true,
        max_loops: Some(2),
        ..window(0, 19)
    };
    let closes = async {
        tokio::time::sleep(Duration::from_secs(2)).await;
        exchange.closed.store(15, Ordering::Relaxed);
    };
    let (summary, ()) = tokio::join!(engine.run(&cfg), closes);
    let summary = summary.expect("a sync that goes on");

    assert_eq!(recorded.open_times(), opens(0..15));
    assert_eq!(summary.last_open_time_ms, Some(open(14)));
    assert_eq!(exchange.requests.load(Ordering::Relaxed), 5);
    // Packed after the first pass, and again by the pass that stored
    // nothing, with the kept page in the store.
    let held = packing.held.into_inner().expect("the refreshes");
    assert_eq!(held, [Some(open(4)), Some(open(14))]);
}
