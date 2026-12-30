use super::*;
use crate::ports::MarketDataCapabilities;
use crate::ports::klines::tests::{HISTORY_START_MS, History};
use crate::{
    CandleQuery, ExchangeCapabilities, ExchangeConnector, ExchangeError, ExchangeId, Interval,
    KlineRequest, SqliteStore, Symbol, SymbolRules, validate_candles,
};
use rust_decimal::Decimal;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

fn market() -> MarketId {
    MarketId::new(
        ExchangeId::BinanceSpot,
        Symbol::new("BTCUSDT").expect("symbol"),
        Interval::M1,
    )
}

fn candle(open_time_ms: i64) -> Candle {
    Candle {
        open_time_ms,
        close_time_ms: open_time_ms + 59_999,
        open: Decimal::ONE,
        high: Decimal::ONE,
        low: Decimal::ONE,
        close: Decimal::ONE,
        volume: Decimal::ONE,
        trades: Some(1),
    }
}

/// What a fetch of `range`, whose candles the exchange has closed through
/// the one that closes at `closed_through_ms`, stores, as a sync that
/// follows a stream fills a gap.
async fn closed_range(
    source: &dyn MarketDataConnector,
    store: &dyn CandleStore,
    market: &MarketId,
    range: RangeInclusive<i64>,
    closed_through_ms: TimestampMs,
    interrupts: &Interrupts,
) -> Result<SyncRangeOutcome, EngineError> {
    let fetch = Fetch {
        market,
        range,
        batch_limit: 1000,
        closed_through_ms: Some(closed_through_ms),
    };
    let mut outcome = SyncRangeOutcome::default();
    fetch_range(
        source,
        Sink::new(store, None),
        fetch,
        interrupts,
        &mut outcome,
    )
    .await?;
    Ok(outcome)
}

/// A page of candles, built from the clock at the moment it is
/// requested.
type Page = Box<dyn Fn(TimestampMs) -> Vec<Candle> + Send>;

fn page(build: impl Fn(TimestampMs) -> Vec<Candle> + Send + 'static) -> Page {
    Box::new(build)
}

/// Serves scripted pages, each response taking `delay`, and says its pages
/// may still change a candle for `settle_ms` after its close.
struct ScriptedSource {
    pages: Mutex<VecDeque<Page>>,
    delay: Duration,
    settle_ms: u32,
}

impl ScriptedSource {
    fn new(pages: Vec<Page>) -> Self {
        Self {
            pages: Mutex::new(pages.into()),
            delay: Duration::ZERO,
            settle_ms: 0,
        }
    }
}

impl ExchangeConnector for ScriptedSource {
    fn exchange_id(&self) -> ExchangeId {
        ExchangeId::BinanceSpot
    }

    fn capabilities(&self) -> ExchangeCapabilities {
        ExchangeCapabilities {
            market_data: MarketDataCapabilities {
                klines_settle_ms: self.settle_ms,
                ..MarketDataCapabilities::default()
            },
            ..ExchangeCapabilities::default()
        }
    }

    fn is_production(&self) -> bool {
        false
    }
}

#[async_trait::async_trait]
impl MarketDataConnector for ScriptedSource {
    async fn fetch_klines(&self, _request: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
        let page = self.pages.lock().expect("lock").pop_front();
        let candles = page.map(|page| page(now_utc_ms())).unwrap_or_default();
        tokio::time::sleep(self.delay).await;
        Ok(candles)
    }

    async fn fetch_symbol_rules(&self, _symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
        unreachable!("a range sync never fetches symbol rules")
    }

    async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
        unreachable!("a range sync never reads the server time")
    }
}

fn store() -> (tempfile::TempDir, SqliteStore) {
    let tempdir = tempfile::tempdir().expect("tempdir");
    let store = SqliteStore::new(tempdir.path().join("market.sqlite"));
    CandleStore::init(&store).expect("init");
    (tempdir, store)
}

fn stored(store: &SqliteStore) -> Vec<i64> {
    store
        .load_candles(&market(), CandleQuery::default())
        .expect("load")
        .iter()
        .map(|candle| candle.open_time_ms)
        .collect()
}

#[test]
fn a_candle_settles_a_second_after_its_close() {
    let closed_at = candle(0).close_time_ms;
    for (cutoff_ms, settled) in [
        (closed_at + SETTLE_MS + 1, 1),
        (closed_at + SETTLE_MS, 0),
        (closed_at + 1, 0),
        (closed_at, 0),
    ] {
        assert_eq!(
            settled_len(&[candle(0)], cutoff_ms, SETTLE_MS),
            settled,
            "{cutoff_ms}"
        );
    }
    // Only the leading run counts, whatever follows it.
    let batch = [candle(0), candle(120_000), candle(60_000)];
    assert_eq!(settled_len(&batch, 120_000 + SETTLE_MS, SETTLE_MS), 1);
    let mut far = candle(0);
    far.close_time_ms = i64::MAX;
    assert_eq!(settled_len(&[far], i64::MAX, SETTLE_MS), 0);
}

#[test]
fn the_exchange_s_word_that_a_candle_closed_settles_it_at_once() {
    assert_eq!(cutoff_ms(100, None, SETTLE_MS), 100);
    assert_eq!(
        cutoff_ms(100, Some(5_000), SETTLE_MS),
        5_000 + SETTLE_MS + 1
    );
    assert_eq!(cutoff_ms(10_000, Some(5_000), SETTLE_MS), 10_000);
    assert_eq!(cutoff_ms(0, Some(i64::MAX), SETTLE_MS), i64::MAX);
    // However long its exchange's pages take to settle a candle.
    for settle_ms in [SETTLE_MS, 30_000, i64::from(u32::MAX)] {
        let closed = candle(0);
        let cutoff_ms = cutoff_ms(0, Some(closed.close_time_ms), settle_ms);
        assert_eq!(
            settled_len(std::slice::from_ref(&closed), cutoff_ms, settle_ms),
            1,
            "{settle_ms}"
        );
    }
    let closed = candle(0);
    assert_eq!(
        settled_len(
            std::slice::from_ref(&closed),
            cutoff_ms(0, Some(closed.close_time_ms), SETTLE_MS),
            SETTLE_MS
        ),
        1
    );
}

// The exchange has closed the newer candle, but by this machine's clock,
// which runs behind the exchange's, it closes half a minute from now: the
// clock alone holds it back for longer than the test runs, however slowly
// it runs, and the stream's word that it closed stores it at once.
#[tokio::test]
async fn a_range_the_exchange_says_closed_is_stored_however_recently_it_closed() {
    let now = now_utc_ms();
    let (older, newer) = (candle(now - 90_000), candle(now - 30_000));
    for (closed_through_ms, written) in [(Some(newer.close_time_ms), 2), (None, 1)] {
        let (_tempdir, store) = store();
        let page_of = vec![older.clone(), newer.clone()];
        let source = ScriptedSource::new(vec![page(move |_| page_of.clone())]);
        let interrupts = Interrupts::new();
        let outcome = match closed_through_ms {
            Some(closed_ms) => {
                closed_range(&source, &store, &market(), 0..=now, closed_ms, &interrupts).await
            }
            None => sync_market_range(&source, &store, &market(), 0, now, 1000, &interrupts).await,
        }
        .expect("sync");
        assert_eq!(outcome.written, written, "{closed_through_ms:?}");
    }
}

#[tokio::test]
async fn an_unsettled_tail_is_held_back_and_ends_the_range() {
    let (_tempdir, store) = store();
    // The newest candle opened ten seconds ago and is still forming.
    let source = ScriptedSource::new(vec![page(|now| {
        let forming = now - 10_000;
        vec![
            candle(forming - 120_000),
            candle(forming - 60_000),
            candle(forming),
        ]
    })]);
    let outcome = sync_market_range(
        &source,
        &store,
        &market(),
        0,
        i64::MAX / 2,
        1000,
        &Interrupts::new(),
    )
    .await
    .expect("sync");
    assert_eq!(outcome.written, 2);
    let stored = stored(&store);
    assert_eq!(stored.len(), 2);
    assert_eq!(outcome.first_open_time_ms, stored.first().copied());
    assert_eq!(outcome.last_open_time_ms, stored.last().copied());
    assert_eq!(
        outcome.unsettled_from_ms,
        stored.last().map(|last| last + 60_000)
    );
    assert!(source.pages.lock().expect("lock").is_empty());
}

#[tokio::test]
async fn a_page_with_nothing_settled_writes_nothing_and_ends_the_range() {
    let (_tempdir, store) = store();
    let source = ScriptedSource::new(vec![
        page(|now| vec![candle(now - 10_000)]),
        page(|_| unreachable!("paging stops at an unsettled candle")),
    ]);
    let outcome = sync_market_range(
        &source,
        &store,
        &market(),
        0,
        i64::MAX / 2,
        1000,
        &Interrupts::new(),
    )
    .await
    .expect("sync");
    assert_eq!(outcome.written, 0);
    assert_eq!(outcome.first_open_time_ms, None);
    assert!(outcome.unsettled_from_ms.is_some());
    assert!(stored(&store).is_empty());
}

#[tokio::test]
async fn the_cutoff_is_the_clock_before_the_request() {
    let (_tempdir, store) = store();
    // The candle settles 100 ms into a 300 ms request: read after the
    // response, the clock would pass it as settled.
    let mut source = ScriptedSource::new(vec![page(|now| {
        let mut candle = candle(0);
        candle.close_time_ms = now - SETTLE_MS + 100;
        vec![candle]
    })]);
    source.delay = Duration::from_millis(300);
    let outcome = sync_market_range(
        &source,
        &store,
        &market(),
        0,
        i64::MAX / 2,
        1000,
        &Interrupts::new(),
    )
    .await
    .expect("sync");
    assert_eq!(outcome.written, 0);
    assert_eq!(outcome.unsettled_from_ms, Some(0));
}

#[tokio::test]
async fn an_interrupted_range_asks_for_no_page_more_and_keeps_the_ones_stored() {
    let (_tempdir, store) = store();
    let interrupts = Interrupts::new();
    let asked = interrupts.clone();
    // The run is asked to stop while its first page is on its way: the
    // page is stored, and the next one is never asked for.
    let source = ScriptedSource::new(vec![
        page(move |_| {
            asked.interrupt();
            vec![candle(0), candle(60_000)]
        }),
        page(|_| unreachable!("no page is asked for once the run is interrupted")),
    ]);
    let outcome = sync_market_range(
        &source,
        &store,
        &market(),
        0,
        i64::MAX / 2,
        1000,
        &interrupts,
    )
    .await
    .expect("sync");
    assert_eq!(outcome.written, 2);
    assert_eq!(stored(&store), vec![0, 60_000]);
    assert_eq!(outcome.unsettled_from_ms, None);
    assert_eq!(source.pages.lock().expect("lock").len(), 1);
}

// Three days of minutes in pages of 1000: every candle stored once, and
// the stored range validates clean, count for count.
#[tokio::test]
async fn a_three_day_sync_of_minutes_pages_through_and_validates_count_exact() {
    let (_tempdir, store) = store();
    let history = History::new(4_320, 1_000);
    let end_ms = HISTORY_START_MS + 4_319 * 60_000;
    let outcome = sync_market_range(
        &history,
        &store,
        &market(),
        HISTORY_START_MS,
        end_ms,
        1000,
        &Interrupts::new(),
    )
    .await
    .expect("sync");
    assert_eq!(outcome.written, 4_320);
    assert_eq!(outcome.first_open_time_ms, Some(HISTORY_START_MS));
    assert_eq!(outcome.last_open_time_ms, Some(end_ms));
    assert_eq!(history.asked().len(), 5);

    let candles = store
        .load_candles(&market(), CandleQuery::default())
        .expect("load");
    let report = validate_candles(&market(), &candles);
    assert_eq!(report.candle_count, 4_320);
    assert!(report.is_ok(), "{:?}", report.issues);
}

/// A page of two candles: one that closed `older_ms` before it is asked
/// for, and the next, which closed `newer_ms` before.
fn closed_ago(older_ms: i64, newer_ms: i64) -> Page {
    page(move |now| {
        let mut older = candle(0);
        older.close_time_ms = now - older_ms;
        let mut newer = candle(60_000);
        newer.close_time_ms = now - newer_ms;
        vec![older, newer]
    })
}

// An exchange whose pages go on changing a closed candle's row for a while:
// a candle that closed five seconds ago is stored from one whose pages
// settle in a second, and held back from one that says they take thirty.
#[tokio::test]
async fn a_candle_is_held_back_for_as_long_as_its_exchange_says_its_pages_may_change_it() {
    for (settle_ms, written, held_back) in [(0, 2, false), (30_000, 1, true), (4_000, 2, false)] {
        let (_tempdir, store) = store();
        let mut source = ScriptedSource::new(vec![closed_ago(40_000, 5_000)]);
        source.settle_ms = settle_ms;
        let (market, interrupts) = (market(), Interrupts::new());
        let synced = sync_market_range(&source, &store, &market, 0, 60_000, 1000, &interrupts);
        let outcome = synced.await.expect("a sync");
        assert_eq!(outcome.written, written, "{settle_ms}");
        assert_eq!(
            outcome.unsettled_from_ms,
            held_back.then_some(60_000),
            "{settle_ms}"
        );
    }
}

// The stream closed a later candle, so the pages' rows of the ones before
// it stand, however long the exchange says they may take to settle.
#[tokio::test]
async fn the_streams_word_stores_a_candle_its_exchanges_pages_would_still_hold_back() {
    let (_tempdir, store) = store();
    let mut source = ScriptedSource::new(vec![closed_ago(40_000, 5_000)]);
    source.settle_ms = 30_000;
    let (market, interrupts) = (market(), Interrupts::new());
    let closed_through_ms = now_utc_ms();
    let filled = closed_range(
        &source,
        &store,
        &market,
        0..=60_000,
        closed_through_ms,
        &interrupts,
    );
    let outcome = filled.await.expect("a fill");
    assert_eq!(outcome.written, 2);
    assert_eq!(outcome.unsettled_from_ms, None);
    assert_eq!(stored(&store), [0, 60_000]);
}
