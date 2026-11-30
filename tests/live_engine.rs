//! Black-box tests for the live trading engine, driven through its public
//! API with hand-written port fakes. Moved out of `src/engine/live/` so no
//! module there carries a test block larger than the code it covers; every
//! symbol used here is part of the crate's public surface.

use quantforge::{
    AccountConnector, AccountTrade, AssetBalance, BotRunState, BuiltInStrategyConfig,
    CancelOrderRequest, Candle, CandleStore, ClosedTrade, EngineError, Environment,
    ExchangeCapabilities, ExchangeConnector, ExchangeError, ExchangeId, ExchangeOrder,
    ExecutionMode, Interval, KeyFingerprint, KlineRequest, LiveTradeConfig, LiveTradeEngine,
    LiveTradeSummary, MarketDataConnector, MarketId, MarketOrderRequest, OrderQueryRequest,
    OrderStatus, PositionState, RunIdentity, RunJournalStore, RunStatus, Side, SignedConnectors,
    SqliteStore, StorageError, Symbol, SymbolRules, TimestampMs, TradingConnector, VenueAccountId,
    VenueOrderId, now_utc_ms,
};
use rust_decimal::Decimal;
use std::collections::VecDeque;
use std::str::FromStr;
use std::sync::Mutex;
use std::time::Duration;
use tempfile::tempdir;

// Fixtures duplicated from the unit tests that stayed with the private
// helpers in `src/engine/live/execution.rs`.
fn market() -> MarketId {
    MarketId::new(
        ExchangeId::BinanceSpot,
        Symbol::new("BTCUSDT").expect("symbol"),
        Interval::M1,
    )
}

fn rules() -> SymbolRules {
    SymbolRules {
        symbol: Symbol::new("BTCUSDT").expect("symbol"),
        base_asset: "BTC".to_string(),
        quote_asset: "USDT".to_string(),
        min_qty: Some(Decimal::from_str("0.001").expect("decimal")),
        max_qty: None,
        step_size: Some(Decimal::from_str("0.001").expect("decimal")),
        market_min_qty: Some(Decimal::from_str("0.001").expect("decimal")),
        market_max_qty: None,
        market_step_size: Some(Decimal::from_str("0.001").expect("decimal")),
        min_notional: Some(Decimal::from(10)),
        tick_size: Some(Decimal::from_str("0.01").expect("decimal")),
    }
}

// ── Execution-mode safety: engine-level behavior ─────────────────────
//
// The structural dry-run has two layers. The CLI wires no signed
// connectors (None) for dry-run (handle_trade_run), so a dry-run process cannot even
// hold an order endpoint. The tests below prove the second, engine-side
// layer: even when a venue IS present, the ExecutionMode::DryRun arm of
// execute_target never touches it (RefusingVenue panics on any call).
// Dry-run fills are synthesized from the reference bar close and
// journaled like real orders ("execution_mode": "dry_run" in raw,
// qf-dry- client ids), and dry-run exits sell the journaled position
// quantity without reading balances. Live mode requires a venue at the
// moment an order is due (InvalidConfig, run journaled as Failed),
// sizes entries by quote_order_qty without a balance read, and records
// the position from the venue-reported fill, not the reference bar.
// The min-notional entry check runs before the mode branch, in both
// modes. CLI-side gates (dry-run default, --yes confirmation,
// credential requirements, PRODUCTION marking) are covered black-box in
// tests/cli.rs.

// Market data for engine tests: one candle batch is consumed per
// fetch_klines call (a drained queue yields an empty batch, which ends
// a sync loop); symbol rules are served for real because
// LiveTradeEngine::run fetches them in both execution modes.
struct ScriptedMarketData {
    batches: Mutex<VecDeque<Vec<Candle>>>,
}

impl ScriptedMarketData {
    fn new(batches: Vec<Vec<Candle>>) -> Self {
        Self {
            batches: Mutex::new(batches.into_iter().collect()),
        }
    }
}

/// The identity every fake here shares: Binance's id, no declared
/// capabilities, and a non-production endpoint.
macro_rules! test_exchange {
    ($($fake:ty),+) => {$(
        impl ExchangeConnector for $fake {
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
    )+};
}

test_exchange!(
    ScriptedMarketData,
    RefusingVenue,
    ScriptedVenue,
    FaultingVenue
);

/// The signed connectors a fake venue provides, both halves from one value.
fn signed<V: TradingConnector + AccountConnector>(venue: &V) -> SignedConnectors<'_> {
    SignedConnectors {
        trading: venue,
        account: venue,
    }
}

#[async_trait::async_trait]
impl MarketDataConnector for ScriptedMarketData {
    async fn fetch_klines(&self, _request: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
        Ok(self
            .batches
            .lock()
            .expect("lock")
            .pop_front()
            .unwrap_or_default())
    }

    async fn fetch_symbol_rules(&self, _symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
        Ok(rules())
    }

    async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
        unreachable!("the trade engine never reads the server time")
    }
}

// A venue whose every method panics: passed as the signed connectors to
// prove the DryRun arm of execute_target structurally never reaches the
// venue, and that live mode leaves it untouched while no order is due.
struct RefusingVenue;

#[async_trait::async_trait]
impl AccountConnector for RefusingVenue {
    async fn account_balances(&self) -> Result<Vec<AssetBalance>, ExchangeError> {
        unreachable!("dry-run must never call the trading venue")
    }

    async fn recent_trades(
        &self,
        _symbol: &Symbol,
        _limit: usize,
    ) -> Result<Vec<AccountTrade>, ExchangeError> {
        unreachable!("dry-run must never call the trading venue")
    }
}

#[async_trait::async_trait]
impl TradingConnector for RefusingVenue {
    async fn open_orders(
        &self,
        _symbol: Option<&Symbol>,
    ) -> Result<Vec<ExchangeOrder>, ExchangeError> {
        unreachable!("dry-run must never call the trading venue")
    }

    async fn submit_market_order(
        &self,
        _request: &MarketOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        unreachable!("dry-run must never call the trading venue")
    }

    async fn cancel_order(
        &self,
        _request: &CancelOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        unreachable!("dry-run must never call the trading venue")
    }

    async fn query_order(
        &self,
        _request: &OrderQueryRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        unreachable!("dry-run must never call the trading venue")
    }
}

// Records every submitted market order and answers with one canned
// fill. account_balances is unreachable on purpose: live entries size
// by quote_order_qty and must not read balances.
struct ScriptedVenue {
    submitted: Mutex<Vec<MarketOrderRequest>>,
    fill: ExchangeOrder,
}

#[async_trait::async_trait]
impl AccountConnector for ScriptedVenue {
    async fn account_balances(&self) -> Result<Vec<AssetBalance>, ExchangeError> {
        unreachable!("live entries size by quote_order_qty and never read balances")
    }

    async fn recent_trades(
        &self,
        _symbol: &Symbol,
        _limit: usize,
    ) -> Result<Vec<AccountTrade>, ExchangeError> {
        unreachable!("the trade engine submits market orders only")
    }
}

#[async_trait::async_trait]
impl TradingConnector for ScriptedVenue {
    async fn open_orders(
        &self,
        _symbol: Option<&Symbol>,
    ) -> Result<Vec<ExchangeOrder>, ExchangeError> {
        unreachable!("the trade engine submits market orders only")
    }

    async fn submit_market_order(
        &self,
        request: &MarketOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        self.submitted.lock().expect("lock").push(request.clone());
        Ok(self.fill.clone())
    }

    async fn cancel_order(
        &self,
        _request: &CancelOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        unreachable!("the trade engine submits market orders only")
    }

    async fn query_order(
        &self,
        _request: &OrderQueryRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        unreachable!("the trade engine submits market orders only")
    }
}

// Wraps the real store so order-event appends fail while everything
// else delegates; every saved (status, position qty) snapshot is
// recorded so tests can assert the position-carrying save happened
// BEFORE the deferred journaling error propagated — the ordering that
// keeps a restart from doubling exposure.
struct FailingOrderJournal<'a> {
    inner: &'a SqliteStore,
    saves: Mutex<Vec<(RunStatus, Decimal)>>,
}

impl RunJournalStore for FailingOrderJournal<'_> {
    fn init(&self) -> Result<(), StorageError> {
        RunJournalStore::init(self.inner)
    }

    fn create_run(&self, state: &BotRunState, identity: &RunIdentity) -> Result<(), StorageError> {
        self.inner.create_run(state, identity)
    }

    fn save_run_state(&self, state: &BotRunState) -> Result<(), StorageError> {
        self.saves
            .lock()
            .expect("lock")
            .push((state.status, state.position.qty));
        self.inner.save_run_state(state)
    }

    fn run_identity(&self, run_id: &str) -> Result<Option<RunIdentity>, StorageError> {
        self.inner.run_identity(run_id)
    }

    fn load_run_state(&self, run_id: &str) -> Result<Option<BotRunState>, StorageError> {
        self.inner.load_run_state(run_id)
    }

    fn latest_run_for_market(
        &self,
        market: &MarketId,
        strategy_name: &str,
    ) -> Result<Option<BotRunState>, StorageError> {
        self.inner.latest_run_for_market(market, strategy_name)
    }

    fn append_order_event(
        &self,
        _run_id: &str,
        _order: &ExchangeOrder,
    ) -> Result<(), StorageError> {
        Err(StorageError::InvalidArgument(
            "scripted order-journal failure".to_string(),
        ))
    }

    fn append_closed_trade(&self, run_id: &str, trade: &ClosedTrade) -> Result<(), StorageError> {
        self.inner.append_closed_trade(run_id, trade)
    }

    fn list_order_events(
        &self,
        run_id: &str,
        limit: usize,
    ) -> Result<Vec<ExchangeOrder>, StorageError> {
        self.inner.list_order_events(run_id, limit)
    }

    fn list_closed_trades(
        &self,
        run_id: &str,
        limit: usize,
    ) -> Result<Vec<ClosedTrade>, StorageError> {
        self.inner.list_closed_trades(run_id, limit)
    }
}

// The live engine reads the wall clock internally (bootstrap window,
// poll range, closed-bar filter), so a fixed epoch anchor would leave
// every fixture bar either unclosed or centuries stale. Fixtures anchor
// to the current minute, offset far enough into the past that every bar
// stays closed at every clock read for any test runtime; all offsets
// are exact multiples of the interval step, so everything except the
// anchor itself is deterministic.
fn anchor_ms() -> TimestampMs {
    now_utc_ms() / 60_000 * 60_000 - 10 * 60_000
}

fn engine_bar(open_time_ms: TimestampMs, close: Decimal) -> Candle {
    Candle {
        open_time_ms,
        close_time_ms: open_time_ms + 59_999,
        open: close,
        high: close,
        low: close,
        close,
        volume: Decimal::ONE,
        trades: Some(1),
    }
}

// Shared engine-test choreography. Warm-up bars are pre-seeded straight
// into the store (the bootstrap replay reads the store, not the
// source), and the scripted source serves [empty, vec![poll_bar]]: the
// bootstrap sync pops the empty batch and stops without touching the
// store, the poll sync delivers the signal bar, and the then-drained
// queue ends the poll sync. The strategy therefore sees every bar
// exactly once. Warm-up closes are equal — signal-silent under
// fast=1/slow=2 — so the poll bar's close relative to 10_000 is the
// entire signal script.
fn timeline(poll_close: Decimal) -> (TimestampMs, Vec<Candle>, Candle) {
    let anchor = anchor_ms();
    let warmup = vec![
        engine_bar(anchor, Decimal::from(10_000)),
        engine_bar(anchor + 60_000, Decimal::from(10_000)),
    ];
    let poll_bar = engine_bar(anchor + 120_000, poll_close);

    // Guard against pathological clock skew at fixture-build time
    // instead of debugging a silent zero-bar run.
    let now = now_utc_ms();
    assert!(
        poll_bar.close_time_ms + 60_000 <= now,
        "fixture bars must be closed with >= 60s margin; clock skew detected"
    );

    (anchor, warmup, poll_bar)
}

fn seeded_store(dir: &tempfile::TempDir, warmup: &[Candle]) -> SqliteStore {
    let store = SqliteStore::new(dir.path().join("live.sqlite"));
    CandleStore::init(&store).expect("init");
    store
        .upsert_candles(&market(), warmup)
        .expect("seed warmup");
    store
}

fn engine_config(execution_mode: ExecutionMode, run_id: &str) -> LiveTradeConfig {
    LiveTradeConfig {
        market: market(),
        // fast=1/slow=2 keeps the script tiny: a bar's signal is its
        // close vs the previous close, and equal closes emit nothing.
        strategy: BuiltInStrategyConfig::SmaCross { fast: 1, slow: 2 },
        execution_mode,
        // A live run carries the account behind its credentials; a dry run
        // has none.
        identity: RunIdentity::recorded(
            None,
            match execution_mode {
                ExecutionMode::Live => Some(VenueAccountId::KeyFingerprint(KeyFingerprint::of(
                    "test-key",
                ))),
                ExecutionMode::DryRun => None,
            },
        ),
        quote_order_qty: Decimal::from(100),
        poll_interval: Duration::from_millis(1),
        bootstrap_bars: 10,
        bootstrap_enter: false,
        batch_limit: 1000,
        run_id: Some(run_id.to_string()),
        max_loops: Some(1),
    }
}

// The open position and processed-bar cursor a resumed dry-run exits
// from. Built from the config itself so apply_resume_checks always sees
// an identical strategy config shape.
fn seeded_open_run_state(cfg: &LiveTradeConfig, anchor: TimestampMs) -> BotRunState {
    BotRunState {
        run_id: cfg.run_id.clone().expect("run id"),
        market: cfg.market.clone(),
        strategy_name: cfg.strategy.strategy_name().to_string(),
        strategy_config: serde_json::to_value(&cfg.strategy).expect("strategy config"),
        execution_mode: cfg.execution_mode,
        status: RunStatus::Running,
        last_processed_open_time_ms: Some(anchor + 60_000),
        started_at_ms: anchor,
        updated_at_ms: anchor + 60_000,
        stopped_at_ms: None,
        last_error: None,
        position: PositionState {
            qty: Decimal::from_str("0.010").expect("decimal"),
            entry_price: Some(Decimal::from(10_000)),
            entry_time_ms: Some(anchor + 59_999),
            entry_order_id: None,
        },
    }
}

// ── Dry runs on every store ──────────────────────────────────────────
//
// The engine reads and writes through the ports alone, so the dry runs
// below take any store: each runs here on SQLite and, in the `postgres`
// module, on PostgreSQL (QUA-123): the bootstrap, a poll, the journal
// writes, and the checks that decide whether a run may be resumed.

/// A new, empty SQLite store in `dir`.
fn sqlite_store(dir: &tempfile::TempDir) -> SqliteStore {
    let store = SqliteStore::new(dir.path().join("live.sqlite"));
    CandleStore::init(&store).expect("init");
    store
}

#[tokio::test]
async fn dry_run_entry_journals_synthetic_order_and_never_calls_the_trading_venue() {
    let tempdir = tempdir().expect("tempdir");
    dry_run_entry(&sqlite_store(&tempdir)).await;
}

async fn dry_run_entry<S: CandleStore + RunJournalStore>(store: &S) {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    store
        .upsert_candles(&market(), &warmup)
        .expect("seed warmup");
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    let venue = RefusingVenue;

    let engine = LiveTradeEngine::new(&source, store, store, Some(signed(&venue)));
    let summary = engine
        .run(&engine_config(ExecutionMode::DryRun, "run-dry-entry"))
        .await
        .expect("dry run");

    assert_eq!(
        summary,
        LiveTradeSummary {
            run_id: "run-dry-entry".to_string(),
            processed_bars: 1,
            submitted_orders: 1,
            closed_trades: 0,
            last_processed_open_time_ms: Some(poll_bar.open_time_ms),
        }
    );

    let state = store
        .load_run_state("run-dry-entry")
        .expect("load state")
        .expect("state");
    assert_eq!(state.status, RunStatus::Stopped);
    assert_eq!(
        state.position.qty,
        Decimal::from_str("0.008").expect("decimal")
    );
    assert_eq!(state.position.entry_price, Some(Decimal::from(12_500)));
    assert_eq!(state.position.entry_time_ms, Some(poll_bar.close_time_ms));
    assert_eq!(state.position.entry_order_id, None);

    let events = store
        .list_order_events("run-dry-entry", 10)
        .expect("events");
    assert_eq!(events.len(), 1);
    let order = &events[0];
    assert_eq!(order.side, Side::Buy);
    assert_eq!(order.status, OrderStatus::Filled);
    assert_eq!(order.order_id, None);
    assert_eq!(order.requested_quote_qty, Some(Decimal::from(100)));
    assert_eq!(
        order.executed_qty,
        Some(Decimal::from_str("0.008").expect("decimal"))
    );
    assert_eq!(order.fills, Some(Vec::new()));
    // Pin the reported fill price itself: average_price() would derive
    // the same value from cumulative/executed even if avg_price were
    // dropped, so downstream math alone cannot detect that regression.
    assert_eq!(order.avg_price, Some(Decimal::from(12_500)));
    assert_eq!(order.raw["execution_mode"], "dry_run");
    assert_eq!(order.raw["reference_open_time_ms"], poll_bar.open_time_ms);
    let client_id = order.client_order_id.as_deref().expect("client id");
    assert!(client_id.starts_with("qf-dry-"), "got {client_id}");
    assert!(client_id.len() <= 36, "got {client_id}");
}

#[tokio::test]
async fn dry_run_exit_on_resume_sells_journaled_qty_and_writes_closed_trade_without_venue_calls() {
    let tempdir = tempdir().expect("tempdir");
    dry_run_exit_on_resume(&sqlite_store(&tempdir)).await;
}

async fn dry_run_exit_on_resume<S: CandleStore + RunJournalStore>(store: &S) {
    let (anchor, warmup, poll_bar) = timeline(Decimal::from(9_000));
    store
        .upsert_candles(&market(), &warmup)
        .expect("seed warmup");
    let cfg = engine_config(ExecutionMode::DryRun, "run-dry-exit");
    store
        .create_run(
            &seeded_open_run_state(&cfg, anchor),
            &RunIdentity::recorded(None, None),
        )
        .expect("seed state");
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    let venue = RefusingVenue;

    let engine = LiveTradeEngine::new(&source, store, store, Some(signed(&venue)));
    let summary = engine.run(&cfg).await.expect("dry run");

    assert_eq!(
        summary,
        LiveTradeSummary {
            run_id: "run-dry-exit".to_string(),
            processed_bars: 1,
            submitted_orders: 1,
            closed_trades: 1,
            last_processed_open_time_ms: Some(poll_bar.open_time_ms),
        }
    );

    let state = store
        .load_run_state("run-dry-exit")
        .expect("load state")
        .expect("state");
    assert_eq!(state.status, RunStatus::Stopped);
    assert_eq!(state.position, PositionState::flat());

    let events = store.list_order_events("run-dry-exit", 10).expect("events");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].side, Side::Sell);
    assert_eq!(
        events[0].requested_qty,
        Some(Decimal::from_str("0.010").expect("decimal"))
    );
    assert_eq!(
        events[0].executed_qty,
        Some(Decimal::from_str("0.010").expect("decimal"))
    );
    assert_eq!(events[0].avg_price, Some(Decimal::from(9_000)));
    assert_eq!(events[0].raw["execution_mode"], "dry_run");
    let client_id = events[0].client_order_id.as_deref().expect("client id");
    assert!(client_id.starts_with("qf-dry-"), "got {client_id}");

    let trades = store
        .list_closed_trades("run-dry-exit", 10)
        .expect("trades");
    assert_eq!(
        trades,
        vec![ClosedTrade {
            symbol: Symbol::new("BTCUSDT").expect("symbol"),
            entry_time_ms: anchor + 59_999,
            exit_time_ms: poll_bar.close_time_ms,
            entry_price: Decimal::from(10_000),
            exit_price: Decimal::from(9_000),
            qty: Decimal::from_str("0.010").expect("decimal"),
            gross_quote_pnl: Decimal::from(-10),
            entry_order_id: None,
            exit_order_id: None,
        }]
    );
}

/// Runs a dry run of `cfg` that must be refused before it changes the run
/// `recorded`, and returns the refusal.
async fn refused_resume<S: CandleStore + RunJournalStore>(
    store: &S,
    cfg: &LiveTradeConfig,
    recorded: &BotRunState,
) -> String {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(9_000));
    store
        .upsert_candles(&market(), &warmup)
        .expect("seed warmup");
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar]]);
    let venue = RefusingVenue;
    let engine = LiveTradeEngine::new(&source, store, store, Some(signed(&venue)));
    let error = engine.run(cfg).await.expect_err("refused to resume");
    assert!(matches!(error, EngineError::InvalidConfig(_)), "{error}");
    let run_id = &recorded.run_id;
    assert_eq!(
        store
            .load_run_state(run_id)
            .expect("load")
            .expect("state")
            .position,
        recorded.position,
        "the run's position is untouched"
    );
    assert!(
        store
            .list_order_events(run_id, 10)
            .expect("events")
            .is_empty(),
        "nothing was journaled"
    );
    error.to_string()
}

#[tokio::test]
async fn resume_refuses_a_run_another_exchange_recorded_under_the_same_id() {
    let tempdir = tempdir().expect("tempdir");
    resume_of_another_exchanges_run(&sqlite_store(&tempdir)).await;
}

/// A run ID names one run on one market: a run another exchange recorded
/// under it is never resumed, and never read as this market's journal.
async fn resume_of_another_exchanges_run<S: CandleStore + RunJournalStore>(store: &S) {
    let cfg = engine_config(ExecutionMode::DryRun, "run-elsewhere");
    let mut recorded = seeded_open_run_state(&cfg, anchor_ms());
    recorded.market = MarketId::new(
        ExchangeId::BybitSpot,
        Symbol::new("BTCUSDT").expect("symbol"),
        Interval::M1,
    );
    store
        .create_run(&recorded, &RunIdentity::recorded(None, None))
        .expect("seed state");
    let refused = refused_resume(store, &cfg, &recorded).await;
    assert!(
        refused.contains(
            "run run-elsewhere was recorded for market bybit_spot BTCUSDT 1m, but this \
             invocation targets binance_spot BTCUSDT 1m; refusing to resume"
        ),
        "{refused}"
    );
}

#[tokio::test]
async fn resume_refuses_a_run_recorded_under_another_environment() {
    let tempdir = tempdir().expect("tempdir");
    resume_under_another_identity(&sqlite_store(&tempdir)).await;
}

/// A run recorded on a store bound to testnet is never driven by an
/// invocation on an unbound one.
async fn resume_under_another_identity<S: CandleStore + RunJournalStore>(store: &S) {
    let cfg = engine_config(ExecutionMode::DryRun, "run-testnet");
    let recorded = seeded_open_run_state(&cfg, anchor_ms());
    store
        .create_run(
            &recorded,
            &RunIdentity::recorded(Some(Environment::Testnet), None),
        )
        .expect("seed state");
    let refused = refused_resume(store, &cfg, &recorded).await;
    assert!(
        refused.contains(
            "run run-testnet: environment was recorded as testnet, but this invocation is"
        ) && refused.ends_with("refusing to resume"),
        "{refused}"
    );
}

#[tokio::test]
async fn resume_refuses_a_legacy_run() {
    let tempdir = tempdir().expect("tempdir");
    let store = sqlite_store(&tempdir);
    let path = store.path().to_path_buf();
    resume_of_a_legacy_run(&store, |sql| {
        rusqlite::Connection::open(&path)
            .expect("open")
            .execute_batch(sql)
            .expect("a legacy run");
    })
    .await;
}

/// A run a build before schema 5 wrote, as the migration or a transfer
/// leaves it, is never resumed: nothing proves which environment or
/// account it traded under. `raw` writes behind the store's back.
async fn resume_of_a_legacy_run<S: CandleStore + RunJournalStore>(store: &S, raw: impl Fn(&str)) {
    let cfg = engine_config(ExecutionMode::DryRun, "run-legacy");
    let recorded = seeded_open_run_state(&cfg, anchor_ms());
    let json = serde_json::to_string(&recorded).expect("state json");
    raw(&format!(
        "INSERT INTO bot_runs(run_id, exchange, symbol, interval, strategy_name, status, \
         state_json, started_at_ms, updated_at_ms, identity_source, legacy_state_json) \
         VALUES ('run-legacy', 'binance_spot', 'BTCUSDT', '1m', 'sma_cross', 'running', \
         '{json}', {started}, {updated}, 'legacy', '{json}')",
        started = recorded.started_at_ms,
        updated = recorded.updated_at_ms,
    ));
    let refused = refused_resume(store, &cfg, &recorded).await;
    assert!(
        refused.contains("run run-legacy: the run's environment and account were never verified")
            && refused.ends_with("refusing to resume"),
        "{refused}"
    );
}

#[tokio::test]
async fn live_mode_without_a_venue_fails_the_run_when_an_order_is_due() {
    let (anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar]]);

    let engine = LiveTradeEngine::new(&source, &store, &store, None);
    let error = engine
        .run(&engine_config(ExecutionMode::Live, "run-live-none"))
        .await
        .expect_err("missing venue");

    assert!(matches!(error, EngineError::InvalidConfig(_)));
    assert!(
        error
            .to_string()
            .contains("live mode requires a trading venue"),
        "got {error}"
    );

    let state = store
        .load_run_state("run-live-none")
        .expect("load state")
        .expect("state");
    assert_eq!(state.status, RunStatus::Failed);
    assert!(
        state
            .last_error
            .as_deref()
            .expect("last error")
            .contains("live mode requires a trading venue")
    );
    assert_eq!(state.position, PositionState::flat());
    // The failing bar was never watermarked: a restart reprocesses it.
    assert_eq!(state.last_processed_open_time_ms, Some(anchor + 60_000));
    assert!(
        store
            .list_order_events("run-live-none", 10)
            .expect("events")
            .is_empty()
    );
}

#[tokio::test]
async fn live_entry_submits_one_market_order_and_records_venue_reported_quantity() {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    // Every canned-fill field differs from what a synthetic fill would
    // fabricate (qty 0.007 vs 0.008, price 88.2/0.007 = 12_600 vs the
    // 12_500 bar close, timestamp close_time + 1), so the position
    // asserts prove the venue-reported data won.
    let venue = ScriptedVenue {
        submitted: Mutex::new(Vec::new()),
        fill: ExchangeOrder {
            symbol: Symbol::new("BTCUSDT").expect("symbol"),
            side: Side::Buy,
            order_type: "MARKET".to_string(),
            status: OrderStatus::Filled,
            order_id: Some(VenueOrderId::new("42").expect("order id")),
            client_order_id: Some("venue-echo".to_string()),
            requested_qty: None,
            requested_quote_qty: Some(Decimal::from(100)),
            executed_qty: Some(Decimal::from_str("0.007").expect("decimal")),
            cumulative_quote_qty: Some(Decimal::from_str("88.2").expect("decimal")),
            avg_price: None,
            transact_time_ms: Some(poll_bar.close_time_ms + 1),
            fills: Some(Vec::new()),
            raw: serde_json::json!({}),
        },
    };

    let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)));
    let summary = engine
        .run(&engine_config(ExecutionMode::Live, "run-live-1"))
        .await
        .expect("live run");
    assert_eq!(summary.submitted_orders, 1);
    assert_eq!(summary.closed_trades, 0);

    let submitted = venue.submitted.lock().expect("lock");
    assert_eq!(submitted.len(), 1);
    let request = &submitted[0];
    assert_eq!(request.side, Side::Buy);
    assert_eq!(request.quantity, None);
    assert_eq!(request.quote_order_qty, Some(Decimal::from(100)));
    assert_eq!(request.symbol.as_str(), "BTCUSDT");
    let client_id = request.new_client_order_id.as_deref().expect("client id");
    assert!(client_id.starts_with("qf-entry-"), "got {client_id}");
    assert!(client_id.len() <= 36, "got {client_id}");
    drop(submitted);

    let state = store
        .load_run_state("run-live-1")
        .expect("load state")
        .expect("state");
    assert_eq!(
        state.position.qty,
        Decimal::from_str("0.007").expect("decimal")
    );
    assert_eq!(state.position.entry_price, Some(Decimal::from(12_600)));
    assert_eq!(
        state.position.entry_order_id,
        Some(VenueOrderId::new("42").expect("order id"))
    );
    assert_eq!(
        state.position.entry_time_ms,
        Some(poll_bar.close_time_ms + 1)
    );

    let events = store.list_order_events("run-live-1", 10).expect("events");
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].order_id,
        Some(VenueOrderId::new("42").expect("order id"))
    );
}

#[tokio::test]
async fn live_mode_with_no_target_change_never_touches_the_venue() {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(10_000));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    let venue = RefusingVenue;

    let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)));
    let summary = engine
        .run(&engine_config(ExecutionMode::Live, "run-live-idle"))
        .await
        .expect("live run");

    assert_eq!(
        summary,
        LiveTradeSummary {
            run_id: "run-live-idle".to_string(),
            processed_bars: 1,
            submitted_orders: 0,
            closed_trades: 0,
            last_processed_open_time_ms: Some(poll_bar.open_time_ms),
        }
    );

    let state = store
        .load_run_state("run-live-idle")
        .expect("load state")
        .expect("state");
    assert_eq!(state.status, RunStatus::Stopped);
    assert_eq!(state.position, PositionState::flat());
    assert!(
        store
            .list_order_events("run-live-idle", 10)
            .expect("events")
            .is_empty()
    );
}

#[tokio::test]
async fn dry_run_entry_persists_the_position_before_surfacing_a_journal_failure() {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let journal = FailingOrderJournal {
        inner: &store,
        saves: Mutex::new(Vec::new()),
    };
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar]]);
    let venue = RefusingVenue;

    let engine = LiveTradeEngine::new(&source, &store, &journal, Some(signed(&venue)));
    let error = engine
        .run(&engine_config(ExecutionMode::DryRun, "run-journal-fail"))
        .await
        .expect_err("journal failure");

    assert!(matches!(error, EngineError::InvalidState(_)));
    assert!(
        error
            .to_string()
            .contains("journaling the order event failed"),
        "got {error}"
    );

    // The executed entry reached the journal with its position and
    // Running status BEFORE the deferred journaling error propagated:
    // a restart sees the exposure instead of doubling it.
    let entry_qty = Decimal::from_str("0.008").expect("decimal");
    let saves = journal.saves.lock().expect("lock");
    assert!(
        saves.contains(&(RunStatus::Running, entry_qty)),
        "got {saves:?}"
    );
    drop(saves);

    let state = store
        .load_run_state("run-journal-fail")
        .expect("load state")
        .expect("state");
    assert_eq!(state.status, RunStatus::Failed);
    assert_eq!(state.position.qty, entry_qty);
    assert!(
        state
            .last_error
            .as_deref()
            .expect("last error")
            .contains("journaling the order event failed")
    );
}

// The engine's own guard, not just the CLI's: a live configuration whose
// identity carries no account is refused before the venue is asked anything,
// since any key could otherwise resume the run it would record.
#[tokio::test]
async fn live_mode_refuses_an_identity_without_an_account_before_any_venue_call() {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(9_000));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar]]);
    let venue = RefusingVenue;
    let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)));
    let cfg = LiveTradeConfig {
        identity: RunIdentity::recorded(None, None),
        ..engine_config(ExecutionMode::Live, "run-live-no-account")
    };
    let error = engine.run(&cfg).await.expect_err("no account");
    assert!(matches!(error, EngineError::InvalidConfig(_)), "{error}");
    assert!(
        error
            .to_string()
            .contains("carries none; refusing to start or resume"),
        "got {error}"
    );
    assert!(
        store
            .load_run_state("run-live-no-account")
            .expect("load")
            .is_none(),
        "nothing was recorded"
    );
}

// The same guard on the resume path: a live run the store accepted with no
// account (a store keeps whatever identity it is given) is never driven by
// an invocation that carries none either, so any key could not take over
// its open position. The persisted state stays as it was.
#[tokio::test]
async fn live_mode_refuses_to_resume_a_run_under_an_identity_without_an_account() {
    let (anchor, warmup, poll_bar) = timeline(Decimal::from(9_000));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let cfg = LiveTradeConfig {
        identity: RunIdentity::recorded(None, None),
        ..engine_config(ExecutionMode::Live, "run-live-resume-no-account")
    };
    let seeded = seeded_open_run_state(&cfg, anchor);
    store
        .create_run(&seeded, &RunIdentity::recorded(None, None))
        .expect("seed state");
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar]]);
    let venue = RefusingVenue;
    let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)));

    let error = engine.run(&cfg).await.expect_err("no account");
    assert!(matches!(error, EngineError::InvalidConfig(_)), "{error}");
    assert!(
        error
            .to_string()
            .contains("carries none; refusing to start or resume"),
        "got {error}"
    );
    let state = store
        .load_run_state("run-live-resume-no-account")
        .expect("load")
        .expect("state");
    assert_eq!(state, seeded, "the persisted run is untouched");
}

// ── A store that fails as an order fills ─────────────────────────────
//
// The venue fills the order and, as it does, the store stops taking calls,
// as a database lost or out of reach would (QUA-114). The engine sends the
// order once, waits out the store to record the position and the order
// event, never sending the order again, and a run resumed from before the
// fill's bar finds the position and sends nothing more.

/// A venue that fills every order it is sent with `fill`, and as it fills
/// one, puts `fault` on the store, lifting it `lifted_after` later.
struct FaultingVenue {
    submitted: Mutex<Vec<MarketOrderRequest>>,
    fill: ExchangeOrder,
    fault: Box<dyn Fn() -> Box<dyn std::any::Any + Send> + Send + Sync>,
    lifted_after: Duration,
}

#[async_trait::async_trait]
impl AccountConnector for FaultingVenue {
    async fn account_balances(&self) -> Result<Vec<AssetBalance>, ExchangeError> {
        unreachable!("live entries size by quote_order_qty and never read balances")
    }

    async fn recent_trades(
        &self,
        _symbol: &Symbol,
        _limit: usize,
    ) -> Result<Vec<AccountTrade>, ExchangeError> {
        unreachable!("the trade engine submits market orders only")
    }
}

#[async_trait::async_trait]
impl TradingConnector for FaultingVenue {
    async fn open_orders(
        &self,
        _symbol: Option<&Symbol>,
    ) -> Result<Vec<ExchangeOrder>, ExchangeError> {
        unreachable!("the trade engine submits market orders only")
    }

    async fn submit_market_order(
        &self,
        request: &MarketOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        self.submitted.lock().expect("lock").push(request.clone());
        let (fault, after) = ((self.fault)(), self.lifted_after);
        std::thread::spawn(move || {
            std::thread::sleep(after);
            drop(fault);
        });
        Ok(self.fill.clone())
    }

    async fn cancel_order(
        &self,
        _request: &CancelOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        unreachable!("the trade engine submits market orders only")
    }

    async fn query_order(
        &self,
        _request: &OrderQueryRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        unreachable!("the trade engine submits market orders only")
    }
}

/// What the venue reports of a filled entry: 0.007 bought for 88.2.
fn live_fill(poll_bar: &Candle) -> ExchangeOrder {
    ExchangeOrder {
        symbol: Symbol::new("BTCUSDT").expect("symbol"),
        side: Side::Buy,
        order_type: "MARKET".to_string(),
        status: OrderStatus::Filled,
        order_id: Some(VenueOrderId::new("42").expect("order id")),
        client_order_id: Some("venue-echo".to_string()),
        requested_qty: None,
        requested_quote_qty: Some(Decimal::from(100)),
        executed_qty: Some(Decimal::from_str("0.007").expect("decimal")),
        cumulative_quote_qty: Some(Decimal::from_str("88.2").expect("decimal")),
        avg_price: None,
        transact_time_ms: Some(poll_bar.close_time_ms + 1),
        fills: Some(Vec::new()),
        raw: serde_json::json!({}),
    }
}

/// A live entry whose fill finds the store unable to take any call for
/// 2.5 s, through `fault`, on any store.
async fn an_order_filled_as_the_store_fails<S: CandleStore + RunJournalStore>(
    store: &S,
    fault: impl Fn() -> Box<dyn std::any::Any + Send> + Send + Sync + 'static,
) {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    store
        .upsert_candles(&market(), &warmup)
        .expect("seed warmup");
    let venue = FaultingVenue {
        submitted: Mutex::new(Vec::new()),
        fill: live_fill(&poll_bar),
        fault: Box::new(fault),
        lifted_after: Duration::from_millis(2_500),
    };
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    let engine = LiveTradeEngine::new(&source, store, store, Some(signed(&venue)));
    let summary = engine
        .run(&engine_config(ExecutionMode::Live, "run-store-fails"))
        .await
        .expect("a run that waits out the store");
    assert_eq!(summary.submitted_orders, 1);
    assert_eq!(
        venue.submitted.lock().expect("lock").len(),
        1,
        "one order sent"
    );

    let state = store
        .load_run_state("run-store-fails")
        .expect("load state")
        .expect("state");
    assert_eq!(
        state.position.qty,
        Decimal::from_str("0.007").expect("decimal")
    );
    let events = store
        .list_order_events("run-store-fails", 10)
        .expect("events");
    assert_eq!(events.len(), 1, "the order event, once");

    // As the run would stand had its process died just after the fill's
    // position was saved: its cursor before the fill's bar.
    let rewound = BotRunState {
        last_processed_open_time_ms: Some(warmup[1].open_time_ms),
        status: RunStatus::Running,
        stopped_at_ms: None,
        ..state
    };
    store.save_run_state(&rewound).expect("the rewound run");
    let replay = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar]]);
    let resumed = LiveTradeEngine::new(&replay, store, store, Some(signed(&venue)));
    let summary = resumed
        .run(&engine_config(ExecutionMode::Live, "run-store-fails"))
        .await
        .expect("the resumed run");
    assert_eq!(
        summary.submitted_orders, 0,
        "the position held, not bought again"
    );
    assert_eq!(venue.submitted.lock().expect("lock").len(), 1);
}

#[tokio::test]
async fn a_live_order_filled_as_the_store_becomes_unopenable_is_sent_once_and_recorded() {
    let tempdir = tempdir().expect("tempdir");
    let store = sqlite_store(&tempdir);
    let path = tempdir.path().join("live.sqlite");
    an_order_filled_as_the_store_fails(&store, move || Box::new(faults::Unopenable::at(&path)))
        .await;
}

/// The journal of a store that refuses, for good, the first save of a
/// run's state that carries a position.
struct RefusingPositions<'a> {
    inner: &'a SqliteStore,
}

impl RunJournalStore for RefusingPositions<'_> {
    fn init(&self) -> Result<(), StorageError> {
        RunJournalStore::init(self.inner)
    }

    fn create_run(&self, state: &BotRunState, identity: &RunIdentity) -> Result<(), StorageError> {
        self.inner.create_run(state, identity)
    }

    fn save_run_state(&self, state: &BotRunState) -> Result<(), StorageError> {
        if state.position.is_open() {
            return Err(StorageError::InvalidArgument(
                "refused for good".to_string(),
            ));
        }
        self.inner.save_run_state(state)
    }

    fn run_identity(&self, run_id: &str) -> Result<Option<RunIdentity>, StorageError> {
        self.inner.run_identity(run_id)
    }

    fn load_run_state(&self, run_id: &str) -> Result<Option<BotRunState>, StorageError> {
        self.inner.load_run_state(run_id)
    }

    fn latest_run_for_market(
        &self,
        market: &MarketId,
        strategy_name: &str,
    ) -> Result<Option<BotRunState>, StorageError> {
        self.inner.latest_run_for_market(market, strategy_name)
    }

    fn append_order_event(&self, run_id: &str, order: &ExchangeOrder) -> Result<(), StorageError> {
        self.inner.append_order_event(run_id, order)
    }

    fn append_closed_trade(&self, run_id: &str, trade: &ClosedTrade) -> Result<(), StorageError> {
        self.inner.append_closed_trade(run_id, trade)
    }

    fn list_order_events(
        &self,
        run_id: &str,
        limit: usize,
    ) -> Result<Vec<ExchangeOrder>, StorageError> {
        self.inner.list_order_events(run_id, limit)
    }

    fn list_closed_trades(
        &self,
        run_id: &str,
        limit: usize,
    ) -> Result<Vec<ClosedTrade>, StorageError> {
        self.inner.list_closed_trades(run_id, limit)
    }
}

#[tokio::test]
async fn a_live_order_whose_position_the_store_refuses_fails_the_run_naming_the_order() {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let journal = RefusingPositions { inner: &store };
    let venue = ScriptedVenue {
        submitted: Mutex::new(Vec::new()),
        fill: live_fill(&poll_bar),
    };
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar]]);
    let engine = LiveTradeEngine::new(&source, &store, &journal, Some(signed(&venue)));
    let error = engine
        .run(&engine_config(ExecutionMode::Live, "run-refused"))
        .await
        .expect_err("a position the store refuses");
    assert_eq!(
        error.to_string(),
        "invalid state: order BUY venue-echo (venue order 42) executed, but the store did not \
         take the run's new position (invalid argument: refused for good); run run-refused \
         does not record it: reconcile manually with `monitor status` before resuming the run"
    );
    assert_eq!(
        venue.submitted.lock().expect("lock").len(),
        1,
        "never sent again"
    );
    // The order event is journaled. The run stays as it stood before the
    // fill, as the message says: the store refuses its failure too, which
    // carries the position, and the run's own error is the one returned.
    assert_eq!(
        store
            .list_order_events("run-refused", 10)
            .expect("events")
            .len(),
        1
    );
    let state = store
        .load_run_state("run-refused")
        .expect("load state")
        .expect("state");
    assert_eq!(state.position.qty, Decimal::ZERO);
    assert_eq!(state.status, RunStatus::Running);
}

/// The journal of a store whose first append of the kind named lands and
/// loses its answer, as a connection lost at the commit leaves it.
struct LosingAnswers<'a> {
    inner: &'a SqliteStore,
    lose: Mutex<Option<&'static str>>,
}

impl LosingAnswers<'_> {
    /// `landed`, or an unknown outcome in its place, once, for `call`.
    fn answer(&self, call: &str, landed: Result<(), StorageError>) -> Result<(), StorageError> {
        let mut lose = self.lose.lock().expect("lock");
        if landed.is_ok() && *lose == Some(call) {
            *lose = None;
            return Err(StorageError::OutcomeUnknown(
                "the answer was lost".to_string(),
            ));
        }
        landed
    }
}

impl RunJournalStore for LosingAnswers<'_> {
    fn init(&self) -> Result<(), StorageError> {
        RunJournalStore::init(self.inner)
    }

    fn create_run(&self, state: &BotRunState, identity: &RunIdentity) -> Result<(), StorageError> {
        self.inner.create_run(state, identity)
    }

    fn save_run_state(&self, state: &BotRunState) -> Result<(), StorageError> {
        self.inner.save_run_state(state)
    }

    fn run_identity(&self, run_id: &str) -> Result<Option<RunIdentity>, StorageError> {
        self.inner.run_identity(run_id)
    }

    fn load_run_state(&self, run_id: &str) -> Result<Option<BotRunState>, StorageError> {
        self.inner.load_run_state(run_id)
    }

    fn latest_run_for_market(
        &self,
        market: &MarketId,
        strategy_name: &str,
    ) -> Result<Option<BotRunState>, StorageError> {
        self.inner.latest_run_for_market(market, strategy_name)
    }

    fn append_order_event(&self, run_id: &str, order: &ExchangeOrder) -> Result<(), StorageError> {
        let landed = self.inner.append_order_event(run_id, order);
        self.answer("append_order_event", landed)
    }

    fn append_closed_trade(&self, run_id: &str, trade: &ClosedTrade) -> Result<(), StorageError> {
        let landed = self.inner.append_closed_trade(run_id, trade);
        self.answer("append_closed_trade", landed)
    }

    fn list_order_events(
        &self,
        run_id: &str,
        limit: usize,
    ) -> Result<Vec<ExchangeOrder>, StorageError> {
        self.inner.list_order_events(run_id, limit)
    }

    fn list_closed_trades(
        &self,
        run_id: &str,
        limit: usize,
    ) -> Result<Vec<ClosedTrade>, StorageError> {
        self.inner.list_closed_trades(run_id, limit)
    }
}

#[tokio::test]
async fn a_live_order_event_whose_answer_was_lost_is_looked_for_and_not_journaled_twice() {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let journal = LosingAnswers {
        inner: &store,
        lose: Mutex::new(Some("append_order_event")),
    };
    let venue = ScriptedVenue {
        submitted: Mutex::new(Vec::new()),
        fill: live_fill(&poll_bar),
    };
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar]]);
    let engine = LiveTradeEngine::new(&source, &store, &journal, Some(signed(&venue)));
    let summary = engine
        .run(&engine_config(ExecutionMode::Live, "run-lost-event"))
        .await
        .expect("a run whose event landed");
    assert_eq!(summary.submitted_orders, 1);
    assert_eq!(venue.submitted.lock().expect("lock").len(), 1);
    let events = store
        .list_order_events("run-lost-event", 10)
        .expect("events");
    assert_eq!(
        events.len(),
        1,
        "found where it landed, and not appended again"
    );
    let state = store
        .load_run_state("run-lost-event")
        .expect("load state")
        .expect("state");
    assert_eq!(
        state.position.qty,
        Decimal::from_str("0.007").expect("decimal")
    );
}

#[tokio::test]
async fn a_live_order_event_with_no_id_whose_answer_was_lost_is_left_to_reconcile_not_appended_twice()
 {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let journal = LosingAnswers {
        inner: &store,
        lose: Mutex::new(Some("append_order_event")),
    };
    // A fill the venue reported with neither ID: nothing to look it up by.
    let venue = ScriptedVenue {
        submitted: Mutex::new(Vec::new()),
        fill: ExchangeOrder {
            order_id: None,
            client_order_id: None,
            ..live_fill(&poll_bar)
        },
    };
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar]]);
    let engine = LiveTradeEngine::new(&source, &store, &journal, Some(signed(&venue)));
    let error = engine
        .run(&engine_config(ExecutionMode::Live, "run-lost-unnamed"))
        .await
        .expect_err("an event that cannot be found");
    assert_eq!(
        error.to_string(),
        "invalid state: order executed but journaling the order event failed (invalid \
         argument: its first append's outcome is unknown, and the order carries no ID to find \
         its event by); reconcile manually with `monitor status`"
    );
    assert_eq!(venue.submitted.lock().expect("lock").len(), 1);
    let events = store
        .list_order_events("run-lost-unnamed", 10)
        .expect("events");
    assert_eq!(events.len(), 1, "the event that landed, and no second one");
    let state = store
        .load_run_state("run-lost-unnamed")
        .expect("load state")
        .expect("state");
    assert_eq!(
        state.position.qty,
        Decimal::from_str("0.007").expect("decimal")
    );
}

#[tokio::test]
async fn a_closed_trade_whose_answer_was_lost_is_looked_for_and_not_journaled_twice() {
    let (anchor, warmup, poll_bar) = timeline(Decimal::from(9_000));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let cfg = engine_config(ExecutionMode::DryRun, "run-lost-trade");
    store
        .create_run(
            &seeded_open_run_state(&cfg, anchor),
            &RunIdentity::recorded(None, None),
        )
        .expect("seed state");
    let journal = LosingAnswers {
        inner: &store,
        lose: Mutex::new(Some("append_closed_trade")),
    };
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar]]);
    let venue = RefusingVenue;
    let engine = LiveTradeEngine::new(&source, &store, &journal, Some(signed(&venue)));
    let summary = engine.run(&cfg).await.expect("a run whose trade landed");
    assert_eq!(summary.closed_trades, 1);
    let trades = store
        .list_closed_trades("run-lost-trade", 10)
        .expect("trades");
    assert_eq!(
        trades.len(),
        1,
        "found where it landed, and not appended again"
    );
}

#[allow(
    dead_code,
    unused_imports,
    reason = "the storage tests use the rest of it"
)]
#[path = "storage/faults.rs"]
mod faults;

#[cfg(feature = "postgres")]
#[allow(dead_code, reason = "the storage tests use the rest of it")]
#[path = "storage/postgres/server.rs"]
mod server;

/// The dry runs above on PostgreSQL, each on a database of its own on the
/// server `QUANTFORGE_TEST_POSTGRES_URL` names, through `PostgresStore`
/// as both the candle store and the journal. Without the variable they
/// skip.
#[cfg(feature = "postgres")]
mod postgres {
    use super::server::{IsolatedDatabase, VARIABLE, query, server_url, settings};
    use super::*;
    use quantforge::storage::postgres::PostgresStore;

    /// A store on a database of its own, dropped before the database.
    struct Fresh {
        store: PostgresStore,
        database: IsolatedDatabase,
    }

    fn fresh() -> Option<Fresh> {
        let Some(server) = server_url() else {
            eprintln!("skipping: {VARIABLE} is unset");
            return None;
        };
        let database = IsolatedDatabase::create(&server);
        let store = PostgresStore::connect(&settings(&database.url)).expect("a store");
        store.init().expect("init");
        Some(Fresh { store, database })
    }

    #[tokio::test]
    async fn dry_run_entry_journals_synthetic_order_and_never_calls_the_trading_venue() {
        if let Some(fresh) = fresh() {
            dry_run_entry(&fresh.store).await;
        }
    }

    #[tokio::test]
    async fn dry_run_exit_on_resume_sells_journaled_qty_and_writes_closed_trade() {
        if let Some(fresh) = fresh() {
            dry_run_exit_on_resume(&fresh.store).await;
        }
    }

    #[tokio::test]
    async fn resume_refuses_a_run_another_exchange_recorded_under_the_same_id() {
        if let Some(fresh) = fresh() {
            resume_of_another_exchanges_run(&fresh.store).await;
        }
    }

    #[tokio::test]
    async fn resume_refuses_a_run_recorded_under_another_environment() {
        if let Some(fresh) = fresh() {
            resume_under_another_identity(&fresh.store).await;
        }
    }

    #[tokio::test]
    async fn resume_refuses_a_legacy_run() {
        if let Some(fresh) = fresh() {
            let url = fresh.database.url.clone();
            resume_of_a_legacy_run(&fresh.store, |sql| {
                query(&url, sql);
            })
            .await;
        }
    }

    #[tokio::test]
    async fn a_live_order_filled_as_the_database_becomes_unreachable_is_sent_once_and_recorded() {
        if let Some(fresh) = fresh() {
            let url = fresh.database.url.clone();
            an_order_filled_as_the_store_fails(&fresh.store, move || {
                Box::new(super::faults::Unreachable::on(&url))
            })
            .await;
        }
    }
}
