use super::*;
use crate::{ExchangeId, Interval, Symbol};

fn market() -> MarketId {
    MarketId::new(
        ExchangeId::BinanceSpot,
        Symbol::new("BTCUSDT").expect("symbol"),
        Interval::M1,
    )
}

fn config(start_time_ms: Option<i64>, end_time_ms: Option<i64>, follow: bool) -> DataSyncConfig {
    DataSyncConfig {
        market: market(),
        start_time_ms,
        end_time_ms,
        batch_limit: 1000,
        follow,
        poll_interval: Duration::from_secs(1),
        max_loops: None,
        transport: SyncTransport::Rest,
    }
}

#[test]
fn omitted_start_defaults_to_now() {
    let cfg = config(None, Some(5_000), false);
    assert_eq!(initial_start_time_ms(&cfg, 12_345), 12_345);
}

#[test]
fn omitted_end_uses_current_time_for_each_iteration() {
    let cfg = config(Some(1_000), None, false);
    assert_eq!(effective_end_time_ms(&cfg, 9_999), 9_999);
}

#[test]
fn explicit_end_is_capped_at_current_time() {
    let cfg = config(Some(1_000), Some(20_000), false);
    assert_eq!(effective_end_time_ms(&cfg, 9_999), 9_999);
}

#[test]
fn omitted_end_keeps_sync_running_without_follow_flag() {
    let cfg = config(Some(1_000), None, false);
    assert!(should_continue(&cfg, 2_000, 1));
}

#[test]
fn bounded_range_without_follow_stops_after_first_iteration() {
    let cfg = config(Some(1_000), Some(5_000), false);
    assert!(!should_continue(&cfg, 2_000, 1));
}

#[test]
fn bounded_range_with_follow_continues_until_end_is_reached() {
    let cfg = config(Some(1_000), Some(5_000), true);
    assert!(should_continue(&cfg, 5_000, 1));
    assert!(!should_continue(&cfg, 5_001, 1));
}

#[test]
fn a_range_left_over_at_a_candle_still_settling_is_not_uncovered() {
    let bounded = config(Some(0), Some(300_000), false);
    assert!(is_uncovered(&bounded, 120_000, 300_000, None));
    // Candles are missing before the one held back.
    assert!(is_uncovered(&bounded, 120_000, 300_000, Some(180_000)));
    assert!(!is_uncovered(&bounded, 120_000, 300_000, Some(120_000)));
    assert!(!is_uncovered(&bounded, 300_001, 300_000, None));
    let unbounded = config(Some(0), None, false);
    assert!(!is_uncovered(&unbounded, 120_000, 300_000, None));
}

use crate::{
    Candle, ExchangeCapabilities, ExchangeConnector, ExchangeError, KlineRequest, SqliteStore,
    Symbol as ModelSymbol, SymbolRules, TimestampMs,
};
use rust_decimal::Decimal;
use std::collections::VecDeque;
use std::sync::Mutex;

struct ScriptedSource {
    batches: Mutex<VecDeque<Vec<Candle>>>,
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
        Ok(self
            .batches
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or_default())
    }

    async fn fetch_symbol_rules(
        &self,
        _symbol: &ModelSymbol,
    ) -> Result<SymbolRules, ExchangeError> {
        unreachable!("data sync never fetches symbol rules")
    }

    async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
        unreachable!("data sync never reads the server time")
    }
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

// A bounded sync where the exchange stops returning data mid-range must
// still report the range it actually covered (and warns about the rest).
#[tokio::test]
async fn bounded_sync_reports_covered_range_when_exchange_runs_dry() {
    let tempdir = tempfile::tempdir().expect("tempdir");
    let store = SqliteStore::new(tempdir.path().join("market.sqlite"));
    CandleStore::init(&store).expect("init");

    let source = ScriptedSource {
        batches: Mutex::new(VecDeque::from([vec![candle(0), candle(60_000)]])),
    };
    let engine = DataSyncEngine::new(&source, &store);

    let summary = engine
        .run(&DataSyncConfig {
            market: market(),
            start_time_ms: Some(0),
            end_time_ms: Some(300_000),
            batch_limit: 1000,
            follow: false,
            poll_interval: Duration::from_millis(1),
            max_loops: Some(1),
            transport: SyncTransport::Rest,
        })
        .await
        .expect("sync");

    assert_eq!(summary.written, 2);
    assert_eq!(summary.first_synced_open_time_ms, Some(0));
    assert_eq!(summary.last_open_time_ms, Some(60_000));
}

// The same symbol trades on several lines, and a caller builds the source
// and the market key apart: a line's candles under another line's key would
// replace that market's history, so the sync is refused before it asks.
#[tokio::test]
async fn a_sync_whose_source_is_of_another_product_line_than_its_market_is_refused_unasked() {
    let tempdir = tempfile::tempdir().expect("tempdir");
    let store = SqliteStore::new(tempdir.path().join("market.sqlite"));
    CandleStore::init(&store).expect("init");
    let source = ScriptedSource {
        batches: Mutex::new(VecDeque::from([vec![candle(0)]])),
    };
    let mut linear = market();
    linear.exchange = ExchangeId::BinanceLinear;
    let refused = DataSyncEngine::new(&source, &store)
        .run(&DataSyncConfig {
            market: linear.clone(),
            start_time_ms: Some(0),
            end_time_ms: Some(60_000),
            batch_limit: 1000,
            follow: false,
            poll_interval: Duration::from_millis(1),
            max_loops: Some(1),
            transport: SyncTransport::Rest,
        })
        .await
        .expect_err("another line's source");
    assert_eq!(
        refused.to_string(),
        "invalid configuration: binance_linear BTCUSDT 1m cannot be synced from binance_spot: a \
         sync's source and its market are of one product line"
    );
    // Nothing was asked for, and nothing stored under either key.
    assert_eq!(source.batches.lock().expect("lock").len(), 1);
    for market in [linear, market()] {
        assert_eq!(store.max_open_time_ms(&market).expect("the newest"), None);
    }
}
