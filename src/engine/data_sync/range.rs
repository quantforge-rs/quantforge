//! Fetching one range of klines into the candle store, settled candles
//! only, page by page until the range ends or the run is interrupted. Data
//! sync and the live engine both drive it.

use crate::engine::{EngineError, Interrupts};
use crate::{
    Candle, CandleStore, KlinePages, MarketDataConnector, MarketId, TimestampMs, now_utc_ms,
};

/// How long after its close a candle is stored: a second, the clock drift
/// the conformance suite tolerates between this host and the exchange.
/// Until then the exchange may still add trades to it, while a stored
/// candle is final: a segment packs it for good.
pub(crate) const SETTLE_MS: TimestampMs = 1_000;

/// Coverage achieved by a single `sync_market_range` call.
#[derive(Clone, Debug, Default)]
pub(crate) struct SyncRangeOutcome {
    pub written: usize,
    pub first_open_time_ms: Option<i64>,
    pub last_open_time_ms: Option<i64>,
    /// The open time of the first candle fetched but held back because it
    /// had not settled, where paging stopped.
    pub unsettled_from_ms: Option<i64>,
}

/// How many of `batch`'s leading candles had settled by `cutoff_ms`, the
/// clock read before the batch was requested: those whose close time plus
/// [`SETTLE_MS`] lies before it. Candles come oldest first, so the rest have
/// not settled either.
pub(crate) fn settled_len(batch: &[Candle], cutoff_ms: TimestampMs) -> usize {
    batch
        .iter()
        .take_while(|candle| {
            candle
                .close_time_ms
                .checked_add(SETTLE_MS)
                .is_some_and(|settled_ms| settled_ms < cutoff_ms)
        })
        .count()
}

/// Fetches `start_ms..=end_ms` of `market` from `source` into `store`, a
/// page of at most `batch_limit` candles at a time, or of as many as the
/// exchange serves in one request where that is fewer ([`KlinePages`]).
/// Once `interrupts` are asked no page is asked for: the pages stored stay,
/// and the range is left where it stands, for a later sync to take up.
pub(crate) async fn sync_market_range(
    source: &dyn MarketDataConnector,
    store: &dyn CandleStore,
    market: &MarketId,
    start_ms: i64,
    end_ms: i64,
    batch_limit: u16,
    interrupts: &Interrupts,
) -> Result<SyncRangeOutcome, EngineError> {
    let mut outcome = SyncRangeOutcome::default();
    let mut pages = KlinePages::new(
        source,
        market.symbol.clone(),
        market.interval,
        start_ms,
        end_ms,
        batch_limit,
    );

    while !interrupts.asked() {
        // Read before the request: the exchange may read a candle that
        // closes while the request is in flight before it closes.
        let cutoff_ms = now_utc_ms();
        let Some(batch) = pages.next_page().await? else {
            break;
        };
        let (settled, unsettled) = batch.split_at(settled_len(&batch, cutoff_ms));
        if let (Some(first), Some(last)) = (settled.first(), settled.last()) {
            outcome.written += store.upsert_candles(market, settled)?;
            outcome.first_open_time_ms.get_or_insert(first.open_time_ms);
            outcome.last_open_time_ms = Some(last.open_time_ms);
        }
        if let Some(held_back) = unsettled.first() {
            outcome.unsettled_from_ms = Some(held_back.open_time_ms);
            break;
        }
    }

    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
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

    /// A page of candles, built from the clock at the moment it is
    /// requested.
    type Page = Box<dyn Fn(TimestampMs) -> Vec<Candle> + Send>;

    fn page(build: impl Fn(TimestampMs) -> Vec<Candle> + Send + 'static) -> Page {
        Box::new(build)
    }

    /// Serves scripted pages, each response taking `delay`.
    struct ScriptedSource {
        pages: Mutex<VecDeque<Page>>,
        delay: Duration,
    }

    impl ScriptedSource {
        fn new(pages: Vec<Page>) -> Self {
            Self {
                pages: Mutex::new(pages.into()),
                delay: Duration::ZERO,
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
        async fn fetch_klines(
            &self,
            _request: &KlineRequest,
        ) -> Result<Vec<Candle>, ExchangeError> {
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
            assert_eq!(settled_len(&[candle(0)], cutoff_ms), settled, "{cutoff_ms}");
        }
        // Only the leading run counts, whatever follows it.
        let batch = [candle(0), candle(120_000), candle(60_000)];
        assert_eq!(settled_len(&batch, 120_000 + SETTLE_MS), 1);
        let mut far = candle(0);
        far.close_time_ms = i64::MAX;
        assert_eq!(settled_len(&[far], i64::MAX), 0);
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
}
