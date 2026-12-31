//! Black-box tests for the live trading engine, driven through its public
//! API with hand-written port fakes. Moved out of `src/engine/live/` so no
//! module there carries a test block larger than the code it covers; every
//! symbol used here is part of the crate's public surface.

use quantforge::protocol::bundle::{Bundle, BundleLimits, Runtime};
use quantforge::server::{
    StrategySession, StrategyWorker, WORKER_COMMAND, WorkerMode, WorkerProgram,
};
use quantforge::{
    AccountConnector, AccountEventKind, AccountRecord, AccountTrade, AssetBalance, BotRunState,
    CancelOrderRequest, Candle, CandleQuery, CandleStore, ClosedTrade, EngineError, Environment,
    ExchangeCapabilities, ExchangeConnector, ExchangeError, ExchangeErrorKind, ExchangeId,
    ExchangeOrder, ExecutionMode, Interrupts, Interval, KeyFingerprint, KlineRequest,
    LiveTradeConfig, LiveTradeEngine, LiveTradeSummary, MarketCoverage, MarketDataConnector,
    MarketId, MarketOrderRequest, OrderIdentity, OrderQueryRequest, OrderRejection, OrderScope,
    OrderStatus, OrderSubject, OrderTransition, PositionState, RunIdentity, RunJournalStore,
    RunStatus, RunStrategy, Side, SignedConnectors, SpotClientOrderId, SpotOrderLeg, SqliteStore,
    StorageError, Strategy, StrategyContext, StrategyError, Symbol, SymbolRules, TargetPosition,
    TimestampMs, TradingConnector, TransitionSource, VenueAccountId, VenueOrderId, VenueTradeId,
    now_utc_ms,
};
use rust_decimal::Decimal;
use std::collections::VecDeque;
use std::str::FromStr;
use std::sync::Mutex;
use std::time::Duration;
use tempfile::tempdir;

#[path = "../src/sdk/double.rs"]
mod double;

use double::OnBars;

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
        min_price: Some(Decimal::from_str("0.01").expect("decimal")),
        max_price: None,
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
    InterruptingMarketData,
    RefusingVenue,
    IdleVenue,
    ScriptedVenue,
    LostAnswerVenue,
    FaultingVenue,
    FillingVenue,
    NoRules,
    ReadRules,
    SeenAtSubmit<'_>,
    FlakyBars,
    BesideAWriter<'_>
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
// venue, and that a live run refused before it starts leaves it untouched.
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

/// A venue with no order open, whose account holds `held` BTC and never
/// sold any: what a live run compares its journal with as it starts
/// (QUA-364). It notes each request, and any for an order's sake panics.
struct IdleVenue {
    held: Decimal,
    asked: Mutex<Vec<&'static str>>,
}

impl IdleVenue {
    fn holding(held: Decimal) -> Self {
        Self {
            held,
            asked: Mutex::new(Vec::new()),
        }
    }

    fn note(&self, what: &'static str) {
        self.asked.lock().expect("lock").push(what);
    }

    /// What it was asked for, in the order asked.
    fn asked(&self) -> Vec<&'static str> {
        self.asked.lock().expect("lock").clone()
    }
}

#[async_trait::async_trait]
impl AccountConnector for IdleVenue {
    async fn account_balances(&self) -> Result<Vec<AssetBalance>, ExchangeError> {
        self.note("balances");
        Ok(vec![AssetBalance {
            asset: "BTC".to_string(),
            free: self.held,
            locked: Decimal::ZERO,
        }])
    }

    async fn recent_trades(
        &self,
        _symbol: &Symbol,
        _limit: usize,
    ) -> Result<Vec<AccountTrade>, ExchangeError> {
        self.note("trades");
        Ok(Vec::new())
    }
}

#[async_trait::async_trait]
impl TradingConnector for IdleVenue {
    async fn open_orders(
        &self,
        _symbol: Option<&Symbol>,
    ) -> Result<Vec<ExchangeOrder>, ExchangeError> {
        self.note("open orders");
        Ok(Vec::new())
    }

    async fn submit_market_order(
        &self,
        _request: &MarketOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        unreachable!("no order is due")
    }

    async fn cancel_order(
        &self,
        _request: &CancelOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        unreachable!("the trade engine never cancels")
    }

    async fn query_order(
        &self,
        _request: &OrderQueryRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        unreachable!("the journal holds no order to look up")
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
    // Asked as a run starts, which its journal is compared with (QUA-364).
    async fn open_orders(
        &self,
        _symbol: Option<&Symbol>,
    ) -> Result<Vec<ExchangeOrder>, ExchangeError> {
        Ok(Vec::new())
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

    fn append_order_transition(&self, transition: &OrderTransition) -> Result<bool, StorageError> {
        self.inner.append_order_transition(transition)
    }

    fn list_order_transitions(
        &self,
        order: &OrderIdentity,
    ) -> Result<Vec<OrderTransition>, StorageError> {
        self.inner.list_order_transitions(order)
    }

    fn unsettled_orders(&self, scope: &OrderScope) -> Result<Vec<OrderTransition>, StorageError> {
        self.inner.unsettled_orders(scope)
    }

    fn list_order_transitions_since(
        &self,
        scope: &OrderScope,
        since_ms: TimestampMs,
    ) -> Result<Vec<OrderTransition>, StorageError> {
        self.inner.list_order_transitions_since(scope, since_ms)
    }

    fn append_account_event(&self, record: &AccountRecord) -> Result<bool, StorageError> {
        self.inner.append_account_event(record)
    }

    fn list_account_events(
        &self,
        run_id: &str,
        kind: AccountEventKind,
        limit: usize,
    ) -> Result<Vec<AccountRecord>, StorageError> {
        self.inner.list_account_events(run_id, kind, limit)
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
// exactly once, the poll bar third: the bar `enters` and `exits` decide
// on. Its close is what a dry run fills at.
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

/// A strategy that asks for the position on the third bar it is handed:
/// the poll bar of `timeline`, after the two bars of its warm-up.
fn enters() -> OnBars {
    OnBars::new([3], [])
}

/// A strategy that asks to be flat on the third bar it is handed.
fn exits() -> OnBars {
    OnBars::new([], [3])
}

/// Runs `cfg` on `engine` with `strategy`, which is this run's own, as a
/// command builds one for each run: whatever a strategy held dies with its
/// process, and a resumed run warms a new one up.
async fn run(
    engine: &LiveTradeEngine<'_>,
    cfg: &LiveTradeConfig,
    mut strategy: OnBars,
) -> Result<LiveTradeSummary, EngineError> {
    engine.run_with_strategy(cfg, &mut strategy).await
}

/// A run recorded as a Python bundle's, as the command records one.
fn engine_config(execution_mode: ExecutionMode, run_id: &str) -> LiveTradeConfig {
    let mut params = serde_json::Map::new();
    params.insert("fast".to_string(), 1.into());
    LiveTradeConfig {
        market: market(),
        strategy: RunStrategy::python_bundle(
            "strategy.py:Strategy",
            &format!("sha256:{}", "ab".repeat(32)),
            params,
        ),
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
        strategy_name: cfg.strategy.name.clone(),
        strategy_config: cfg.strategy.config.clone(),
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
    let summary = run(
        &engine,
        &engine_config(ExecutionMode::DryRun, "run-dry-entry"),
        enters(),
    )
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

    // The simulated order is journaled as a sent one is, under no account,
    // and moved by the simulation.
    let rows = store
        .list_order_transitions(&dry_order(client_id))
        .expect("the order journal");
    assert_eq!(
        moves(&rows),
        vec![
            (None, OrderStatus::PendingNew, TransitionSource::Request),
            (
                Some(OrderStatus::PendingNew),
                OrderStatus::Filled,
                TransitionSource::Simulation
            ),
        ]
    );
    let filled = &rows[1];
    assert_eq!(filled.subject.run_id.as_deref(), Some("run-dry-entry"));
    assert_eq!(filled.subject.side, Side::Buy);
    assert_eq!(filled.venue_order_id, None);
    assert_eq!(
        amounts(filled),
        ["0.008", "100.000", "12500"].map(|text| Some(text.to_string()))
    );
    assert_eq!(filled.venue_time_ms, Some(poll_bar.close_time_ms));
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
    let summary = run(&engine, &cfg, exits()).await.expect("dry run");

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
    let rows = store
        .list_order_transitions(&dry_order(client_id))
        .expect("the order journal");
    assert_eq!(
        moves(&rows),
        vec![
            (None, OrderStatus::PendingNew, TransitionSource::Request),
            (
                Some(OrderStatus::PendingNew),
                OrderStatus::Filled,
                TransitionSource::Simulation
            ),
        ]
    );
    assert_eq!(rows[1].subject.side, Side::Sell);
    assert_eq!(
        amounts(&rows[1]),
        ["0.010", "90.000", "9000"].map(|text| Some(text.to_string()))
    );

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

// ── A strategy the engine is handed ──────────────────────────────────
//
// `run_with_strategy` drives whatever strategy its caller built: one in
// this process, as above, or one that answers from another, as a Python
// strategy does. What reaches the strategy and what the engine does with
// its answers is the same for all of them, so the strategy below, a test's
// own, stands for any: it notes every callback it is handed, and answers
// each bar as the test scripted.

/// What a scripted strategy answers a bar with.
type Answer = Result<Option<TargetPosition>, &'static str>;

/// A strategy of a test's own: every callback noted with what it was
/// handed, and each bar answered by its open time, with nothing where the
/// test scripted nothing.
#[derive(Default)]
struct Scripted {
    answers: Vec<(TimestampMs, Answer)>,
    calls: Vec<String>,
}

impl Scripted {
    fn answering(answers: Vec<(TimestampMs, Answer)>) -> Self {
        Self {
            answers,
            calls: Vec::new(),
        }
    }

    /// The open times of the bars it was handed, in the order handed.
    fn bars(&self) -> Vec<TimestampMs> {
        self.calls
            .iter()
            .filter_map(|call| call.strip_prefix("bar "))
            .filter_map(|rest| rest.split(' ').next())
            .map(|open| open.parse().expect("an open time"))
            .collect()
    }
}

impl Strategy for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }

    fn on_start(&mut self, ctx: &StrategyContext) -> Result<(), StrategyError> {
        self.calls
            .push(format!("start qty={} cash={}", ctx.position_qty, ctx.cash));
        Ok(())
    }

    fn on_bar(
        &mut self,
        ctx: &StrategyContext,
        bar: &Candle,
    ) -> Result<Option<TargetPosition>, StrategyError> {
        self.calls.push(format!(
            "bar {} now={} qty={} close={}",
            bar.open_time_ms, ctx.now_ms, ctx.position_qty, bar.close
        ));
        match self
            .answers
            .iter()
            .find(|(open, _)| *open == bar.open_time_ms)
        {
            Some((_, Ok(target))) => Ok(*target),
            Some((_, Err(said))) => Err(StrategyError::msg(*said)),
            None => Ok(None),
        }
    }

    fn on_finish(&mut self, ctx: &StrategyContext) -> Result<(), StrategyError> {
        self.calls.push(format!("finish qty={}", ctx.position_qty));
        Ok(())
    }
}

#[tokio::test]
async fn a_strategy_the_engine_is_handed_is_asked_once_a_bar_and_its_answers_are_carried_out() {
    let tempdir = tempdir().expect("tempdir");
    a_handed_strategy_is_driven(&sqlite_store(&tempdir)).await;
}

async fn a_handed_strategy_is_driven<S: CandleStore + RunJournalStore>(store: &S) {
    let (anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    store
        .upsert_candles(&market(), &warmup)
        .expect("seed warmup");
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    let venue = RefusingVenue;
    let engine = LiveTradeEngine::new(&source, store, store, Some(signed(&venue)));
    // It asks for the position on a warm-up bar, which is replayed and not
    // acted on, and again on the bar the loop hands it, which is.
    let mut strategy = Scripted::answering(vec![
        (anchor, Ok(Some(TargetPosition::LongAllIn))),
        (poll_bar.open_time_ms, Ok(Some(TargetPosition::LongAllIn))),
    ]);
    let cfg = engine_config(ExecutionMode::DryRun, "run-handed");
    let summary = engine
        .run_with_strategy(&cfg, &mut strategy)
        .await
        .expect("dry run");

    assert_eq!(
        (
            summary.processed_bars,
            summary.submitted_orders,
            summary.closed_trades
        ),
        (1, 1, 0)
    );
    // Every callback once, in order: the start, each warm-up bar, the bar
    // the loop decided on, the finish; a bar's context is its close, and
    // the position is the engine's own.
    assert_eq!(
        strategy.calls,
        [
            "start qty=0 cash=0".to_string(),
            format!("bar {anchor} now={} qty=0 close=10000", anchor + 59_999),
            format!(
                "bar {} now={} qty=0 close=10000",
                anchor + 60_000,
                anchor + 119_999
            ),
            format!(
                "bar {} now={} qty=0 close=12500",
                poll_bar.open_time_ms, poll_bar.close_time_ms
            ),
            "finish qty=0.008".to_string(),
        ]
    );

    // The run is recorded under what the caller said of the strategy,
    // whatever the strategy calls itself.
    let state = store
        .load_run_state("run-handed")
        .expect("load state")
        .expect("state");
    assert_eq!(state.status, RunStatus::Stopped);
    assert_eq!(state.strategy_name, "strategy.py:Strategy");
    assert_eq!(state.strategy_config, cfg.strategy.config);
    assert_eq!(state.strategy_config["kind"], "python");
    assert_eq!(
        state.position.qty,
        Decimal::from_str("0.008").expect("decimal")
    );
    let events = store.list_order_events("run-handed", 10).expect("events");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].side, Side::Buy);
    assert_eq!(events[0].avg_price, Some(Decimal::from(12_500)));
    assert_eq!(events[0].raw["execution_mode"], "dry_run");
    // Found by the name it was recorded under.
    let found = store
        .latest_run_for_market(&market(), "strategy.py:Strategy")
        .expect("lookup")
        .expect("the run");
    assert_eq!(found.run_id, "run-handed");
}

#[tokio::test]
async fn a_strategy_that_fails_fails_its_run_in_its_own_words_and_its_bar_stays_unprocessed() {
    let (anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    let engine = LiveTradeEngine::new(&source, &store, &store, None);
    let mut strategy = Scripted::answering(vec![(
        poll_bar.open_time_ms,
        Err("ZeroDivisionError: division by zero"),
    )]);
    let error = engine
        .run_with_strategy(
            &engine_config(ExecutionMode::DryRun, "run-raises"),
            &mut strategy,
        )
        .await
        .expect_err("the strategy's failure");
    assert!(matches!(error, EngineError::Strategy(_)), "{error}");
    assert_eq!(error.to_string(), "ZeroDivisionError: division by zero");

    let state = store
        .load_run_state("run-raises")
        .expect("load state")
        .expect("state");
    assert_eq!(state.status, RunStatus::Failed);
    assert_eq!(
        state.last_error.as_deref(),
        Some("ZeroDivisionError: division by zero")
    );
    assert_eq!(state.position, PositionState::flat());
    // The bar it failed on was never watermarked: a restart hands it to the
    // strategy again.
    assert_eq!(state.last_processed_open_time_ms, Some(anchor + 60_000));
    assert!(
        store
            .list_order_events("run-raises", 10)
            .expect("events")
            .is_empty()
    );
    // Nothing is asked of a strategy after it failed, its finish least of
    // all.
    assert_eq!(
        strategy
            .calls
            .last()
            .map(String::as_str)
            .map(|call| &call[..4]),
        Some("bar ")
    );
}

// ── A run resumed after bars closed while it was stopped ─────────────
//
// A strategy keeps its state in memory, so a resumed run warms a new one
// up. The warm-up replays bars the run had processed; the bars that came
// in while it was stopped are the loop's, which decides on each. Replayed
// in the warm-up as well, they reached the strategy twice, and it decided
// on each from indicators that had already seen the bars after it.

/// A flat run recorded as stopped after `processed`, the second of two
/// warm-up bars, with the bars `missed` since then at the exchange.
struct Stopped {
    anchor: TimestampMs,
    missed: Vec<Candle>,
}

fn stopped_run<S: CandleStore + RunJournalStore>(
    store: &S,
    cfg: &LiveTradeConfig,
    stored: usize,
    missed_closes: &[i64],
) -> Stopped {
    let minutes: Vec<i64> = (0..stored as i64).collect();
    stopped_run_over(store, cfg, &minutes, missed_closes)
}

/// The same run over the bars that opened `minutes` after the anchor, the
/// last of them the one it stopped after: the store lacks the bar of every
/// minute left out.
fn stopped_run_over<S: CandleStore + RunJournalStore>(
    store: &S,
    cfg: &LiveTradeConfig,
    minutes: &[i64],
    missed_closes: &[i64],
) -> Stopped {
    let anchor = anchor_ms() - 10 * 60_000;
    let step = 60_000;
    let processed: Vec<Candle> = minutes
        .iter()
        .map(|minute| engine_bar(anchor + minute * step, Decimal::from(100)))
        .collect();
    store
        .upsert_candles(&market(), &processed)
        .expect("seed the bars the run processed");
    let last = processed.last().expect("a processed bar").open_time_ms;
    let mut recorded = seeded_open_run_state(cfg, anchor);
    recorded.position = PositionState::flat();
    recorded.last_processed_open_time_ms = Some(last);
    recorded.status = RunStatus::Stopped;
    store
        .create_run(&recorded, &RunIdentity::recorded(None, None))
        .expect("seed the stopped run");
    let missed = missed_closes
        .iter()
        .enumerate()
        .map(|(index, close)| engine_bar(last + (index as i64 + 1) * step, Decimal::from(*close)))
        .collect();
    Stopped { anchor, missed }
}

#[tokio::test]
async fn a_resumed_run_hands_its_strategy_each_bar_that_closed_while_it_was_stopped_once() {
    let tempdir = tempdir().expect("tempdir");
    a_resumed_run_sees_each_missed_bar_once(&sqlite_store(&tempdir)).await;
}

async fn a_resumed_run_sees_each_missed_bar_once<S: CandleStore + RunJournalStore>(store: &S) {
    let cfg = engine_config(ExecutionMode::DryRun, "run-resumed");
    // Two bars closed while the run was stopped: a rise, then another.
    let Stopped { anchor, missed } = stopped_run(store, &cfg, 2, &[110, 120]);
    // The sync a resumed run starts with brings both in before the warm-up.
    let source = ScriptedMarketData::new(vec![missed.clone()]);
    let engine = LiveTradeEngine::new(&source, store, store, None);
    let mut strategy = Scripted::default();
    let summary = engine
        .run_with_strategy(&cfg, &mut strategy)
        .await
        .expect("dry run");
    assert_eq!(summary.processed_bars, 2);
    assert_eq!(
        strategy.bars(),
        [
            anchor,
            anchor + 60_000,
            missed[0].open_time_ms,
            missed[1].open_time_ms
        ],
        "the two bars the run had processed, replayed, then each missed bar once"
    );
}

#[tokio::test]
async fn a_resumed_run_decides_on_a_missed_bar_from_the_bars_before_it_alone() {
    let tempdir = tempdir().expect("tempdir");
    a_resumed_run_decides_from_the_bars_before(&sqlite_store(&tempdir)).await;
}

/// A strategy over the same run that enters on the third bar it is handed:
/// the first missed bar, after the two the run had processed. Warmed up on
/// the missed bars as well, the strategy would have its third bar behind it
/// as the loop handed it the first of them, and the run would enter
/// nothing.
async fn a_resumed_run_decides_from_the_bars_before<S: CandleStore + RunJournalStore>(store: &S) {
    let cfg = engine_config(ExecutionMode::DryRun, "run-resumed-enters");
    let Stopped { missed, .. } = stopped_run(store, &cfg, 2, &[110, 120]);
    let source = ScriptedMarketData::new(vec![missed.clone()]);
    let engine = LiveTradeEngine::new(&source, store, store, None);
    let summary = run(&engine, &cfg, enters()).await.expect("dry run");
    assert_eq!(
        (summary.processed_bars, summary.submitted_orders),
        (2, 1),
        "one entry, at the first missed bar"
    );
    let state = store
        .load_run_state("run-resumed-enters")
        .expect("load state")
        .expect("state");
    assert_eq!(state.position.entry_price, Some(Decimal::from(110)));
    assert_eq!(state.position.entry_time_ms, Some(missed[0].close_time_ms));
}

#[tokio::test]
async fn a_resumed_run_warms_up_on_the_newest_bars_it_had_processed_however_many_came_since() {
    let tempdir = tempdir().expect("tempdir");
    let store = sqlite_store(&tempdir);
    // Five bars processed, three missed, and a warm-up of two bars: the two
    // newest of the five, not the two newest the store holds.
    let cfg = LiveTradeConfig {
        bootstrap_bars: 2,
        ..engine_config(ExecutionMode::DryRun, "run-resumed-short")
    };
    let Stopped { anchor, missed } = stopped_run(&store, &cfg, 5, &[101, 102, 103]);
    let source = ScriptedMarketData::new(vec![missed.clone()]);
    let engine = LiveTradeEngine::new(&source, &store, &store, None);
    let mut strategy = Scripted::default();
    engine
        .run_with_strategy(&cfg, &mut strategy)
        .await
        .expect("dry run");
    assert_eq!(
        strategy.bars(),
        [
            anchor + 3 * 60_000,
            anchor + 4 * 60_000,
            missed[0].open_time_ms,
            missed[1].open_time_ms,
            missed[2].open_time_ms
        ]
    );
}

#[tokio::test]
async fn a_resumed_run_warms_up_on_the_newest_bars_before_its_cursor_where_the_store_lacks_some() {
    let tempdir = tempdir().expect("tempdir");
    let store = sqlite_store(&tempdir);
    // Four bars processed, the last of them three minutes after the one
    // before it, and a warm-up of three bars: the three newest the store
    // holds up to the cursor, which three bars' time back from it does not
    // hold, and not the four that twice that time holds.
    let cfg = LiveTradeConfig {
        bootstrap_bars: 3,
        ..engine_config(ExecutionMode::DryRun, "run-resumed-over-a-gap")
    };
    let Stopped { anchor, missed } = stopped_run_over(&store, &cfg, &[0, 1, 2, 5], &[101]);
    let source = ScriptedMarketData::new(vec![missed.clone()]);
    let engine = LiveTradeEngine::new(&source, &store, &store, None);
    let mut strategy = Scripted::default();
    engine
        .run_with_strategy(&cfg, &mut strategy)
        .await
        .expect("dry run");
    assert_eq!(
        strategy.bars(),
        [
            anchor + 60_000,
            anchor + 2 * 60_000,
            anchor + 5 * 60_000,
            missed[0].open_time_ms
        ]
    );
}

/// A candle store another process writes to as well, and never stops
/// writing to: before every read of a market's candles it stores the next
/// of `arrive`, bars from after a run's cursor, for as long as it has one.
struct WrittenMeanwhile<'a, S> {
    store: &'a S,
    arrive: Mutex<VecDeque<Candle>>,
}

impl<S: CandleStore> WrittenMeanwhile<'_, S> {
    fn store_the_next(&self, market: &MarketId) -> Result<(), StorageError> {
        let next = self.arrive.lock().expect("the candles").pop_front();
        if let Some(candle) = next {
            self.store.upsert_candles(market, &[candle])?;
        }
        Ok(())
    }
}

impl<S: CandleStore> CandleStore for WrittenMeanwhile<'_, S> {
    fn init(&self) -> Result<(), StorageError> {
        self.store.init()
    }

    fn upsert_candles(&self, market: &MarketId, candles: &[Candle]) -> Result<usize, StorageError> {
        self.store.upsert_candles(market, candles)
    }

    fn load_candles(
        &self,
        market: &MarketId,
        query: CandleQuery,
    ) -> Result<Vec<Candle>, StorageError> {
        self.store_the_next(market)?;
        self.store.load_candles(market, query)
    }

    fn load_recent_candles(
        &self,
        market: &MarketId,
        limit: usize,
    ) -> Result<Vec<Candle>, StorageError> {
        self.store_the_next(market)?;
        self.store.load_recent_candles(market, limit)
    }

    fn load_recent_candles_up_to(
        &self,
        market: &MarketId,
        end_time_ms: TimestampMs,
        limit: usize,
    ) -> Result<Vec<Candle>, StorageError> {
        self.store_the_next(market)?;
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

#[tokio::test]
async fn a_resumed_run_warms_up_on_as_many_bars_beside_a_writer_that_stores_one_before_every_read()
{
    let tempdir = tempdir().expect("tempdir");
    let store = sqlite_store(&tempdir);
    // Three bars processed, one missed, and a warm-up of two bars, beside
    // a writer that stores one more bar from after the cursor before every
    // read. A warm-up read for the bars counted after the cursor holds a
    // bar less than it was counted for, and one that reads again until no
    // bar has come reads for as long as the writer writes.
    let cfg = LiveTradeConfig {
        bootstrap_bars: 2,
        ..engine_config(ExecutionMode::DryRun, "run-resumed-beside-a-writer")
    };
    let Stopped { anchor, missed } = stopped_run(&store, &cfg, 3, &[101]);
    let cursor = anchor + 2 * 60_000;
    let arrive: VecDeque<Candle> = (1..=6)
        .map(|minute| {
            engine_bar(
                missed[0].open_time_ms + minute * 60_000,
                Decimal::from(101 + minute),
            )
        })
        .collect();
    let beside_a_writer = WrittenMeanwhile {
        store: &store,
        arrive: Mutex::new(arrive),
    };
    let source = ScriptedMarketData::new(vec![missed.clone()]);
    let engine = LiveTradeEngine::new(&source, &beside_a_writer, &store, None);
    let mut strategy = Scripted::default();
    engine
        .run_with_strategy(&cfg, &mut strategy)
        .await
        .expect("dry run");
    let left = beside_a_writer.arrive.lock().expect("the candles").len();
    assert!(
        (1..6).contains(&left),
        "{left} of the writer's 6 bars are left: with none, the run read on for as long as \
         it wrote, and with all, it never wrote"
    );
    // Every bar from after the cursor that the store held by the run's last
    // read, the writer's among them.
    let later = store
        .load_candles(
            &market(),
            CandleQuery {
                start_time_ms: Some(cursor + 1),
                end_time_ms: None,
                limit: None,
            },
        )
        .expect("the bars after the cursor");
    assert!(later.len() > 1, "{later:?}");
    let mut handed = vec![anchor + 60_000, cursor];
    handed.extend(later.iter().map(|candle| candle.open_time_ms));
    assert_eq!(
        strategy.bars(),
        handed,
        "the two newest bars the run had processed, then each later bar once"
    );
}

/// A read of a market's candles as a store was asked it, and how many
/// candles it answered.
#[derive(Debug, PartialEq, Eq)]
enum CandleRead {
    Range {
        start: Option<TimestampMs>,
        end: Option<TimestampMs>,
        limit: Option<usize>,
        answered: usize,
    },
    Recent {
        limit: usize,
        answered: usize,
    },
    RecentUpTo {
        end: TimestampMs,
        limit: usize,
        answered: usize,
    },
}

/// A candle store that notes every read of a market's candles, in order.
struct ReadsNoted<'a, S> {
    store: &'a S,
    reads: Mutex<Vec<CandleRead>>,
}

impl<S> ReadsNoted<'_, S> {
    fn note(&self, read: CandleRead) {
        self.reads.lock().expect("the reads").push(read);
    }
}

impl<S: CandleStore> CandleStore for ReadsNoted<'_, S> {
    fn init(&self) -> Result<(), StorageError> {
        self.store.init()
    }

    fn upsert_candles(&self, market: &MarketId, candles: &[Candle]) -> Result<usize, StorageError> {
        self.store.upsert_candles(market, candles)
    }

    fn load_candles(
        &self,
        market: &MarketId,
        query: CandleQuery,
    ) -> Result<Vec<Candle>, StorageError> {
        let (start, end, limit) = (query.start_time_ms, query.end_time_ms, query.limit);
        let candles = self.store.load_candles(market, query)?;
        self.note(CandleRead::Range {
            start,
            end,
            limit,
            answered: candles.len(),
        });
        Ok(candles)
    }

    fn load_recent_candles(
        &self,
        market: &MarketId,
        limit: usize,
    ) -> Result<Vec<Candle>, StorageError> {
        let candles = self.store.load_recent_candles(market, limit)?;
        self.note(CandleRead::Recent {
            limit,
            answered: candles.len(),
        });
        Ok(candles)
    }

    fn load_recent_candles_up_to(
        &self,
        market: &MarketId,
        end_time_ms: TimestampMs,
        limit: usize,
    ) -> Result<Vec<Candle>, StorageError> {
        let candles = self
            .store
            .load_recent_candles_up_to(market, end_time_ms, limit)?;
        self.note(CandleRead::RecentUpTo {
            end: end_time_ms,
            limit,
            answered: candles.len(),
        });
        Ok(candles)
    }

    fn max_open_time_ms(&self, market: &MarketId) -> Result<Option<TimestampMs>, StorageError> {
        self.store.max_open_time_ms(market)
    }

    fn market_coverage(&self) -> Result<Vec<MarketCoverage>, StorageError> {
        self.store.market_coverage()
    }
}

#[tokio::test]
async fn a_resumed_run_warms_up_in_one_read_of_bootstrap_bars_however_long_a_gap_before_its_cursor()
{
    let tempdir = tempdir().expect("tempdir");
    let store = sqlite_store(&tempdir);
    // A warm-up of four bars over a store that holds a hundred bars, lacks
    // the two thousand after them, and holds the run's last two: the four
    // newest up to the cursor are two from each side of the stretch. Read
    // from spans of the market's time, each twice as long as the one
    // before, the warm-up took ten spans, nine reads for a bar before a
    // span, and a last span of 48 bars.
    let cfg = LiveTradeConfig {
        bootstrap_bars: 4,
        ..engine_config(ExecutionMode::DryRun, "run-resumed-across-a-stretch")
    };
    let minutes: Vec<i64> = (-2100..-2000).chain(0..2).collect();
    let Stopped { anchor, missed } = stopped_run_over(&store, &cfg, &minutes, &[101]);
    let cursor = anchor + 60_000;
    let noted = ReadsNoted {
        store: &store,
        reads: Mutex::new(Vec::new()),
    };
    let source = ScriptedMarketData::new(vec![missed.clone()]);
    let engine = LiveTradeEngine::new(&source, &noted, &store, None);
    let mut strategy = Scripted::default();
    engine
        .run_with_strategy(&cfg, &mut strategy)
        .await
        .expect("dry run");
    assert_eq!(
        strategy.bars(),
        [
            anchor - 2002 * 60_000,
            anchor - 2001 * 60_000,
            anchor,
            cursor,
            missed[0].open_time_ms
        ],
        "the four newest stored bars up to the cursor, then the missed bar"
    );
    assert_eq!(
        *noted.reads.lock().expect("the reads"),
        [
            CandleRead::RecentUpTo {
                end: cursor,
                limit: 4,
                answered: 4
            },
            CandleRead::Range {
                start: Some(cursor + 60_000),
                end: None,
                limit: None,
                answered: 1
            },
        ],
        "one read of the warm-up, then the poll's read of the bars after the cursor"
    );
}

// ── A strategy in a worker ───────────────────────────────────────────
//
// A strategy that answers from a worker process, as a Python strategy
// does, is one more strategy the engine is handed: each callback crosses
// to the worker and its answer comes back, and what the engine journals is
// what it journals of the same strategy run in its own process. The worker
// here is this build's binary in the synthetic mode, whose session
// strategy decides on the bars its bundle's parameters number, as `OnBars`
// does on the ones it is given.

/// How long the run of a strategy in a worker may take before its worker
/// is killed from outside, at which the run fails: a session has no limit,
/// and a test's every wait is bounded.
const SESSION_PATIENCE: Duration = Duration::from_secs(60);

/// Kills the worker `pid` once `SESSION_PATIENCE` has passed, unless it is
/// dropped first.
struct Watchdog {
    done: Option<std::sync::mpsc::Sender<()>>,
    watching: Option<std::thread::JoinHandle<()>>,
}

impl Watchdog {
    fn over(pid: u32) -> Self {
        let (done, waits) = std::sync::mpsc::channel::<()>();
        let watching = std::thread::spawn(move || {
            // Hung up on is done; only the time running out kills.
            if waits.recv_timeout(SESSION_PATIENCE)
                == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            {
                let pid = pid.to_string();
                #[cfg(unix)]
                let (tool, arguments) = ("kill", ["-s", "KILL", pid.as_str()]);
                #[cfg(windows)]
                let (tool, arguments) = ("taskkill", ["/F", "/PID", pid.as_str()]);
                let _ = std::process::Command::new(tool).args(arguments).status();
            }
        });
        Self {
            done: Some(done),
            watching: Some(watching),
        }
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        // Hung up on, the watch ends at once.
        drop(self.done.take());
        if let Some(watching) = self.watching.take() {
            let _ = watching.join();
        }
    }
}

/// A session on a worker of this build's own, in the synthetic mode,
/// heeding `interrupts`. Its strategy is told what it does by `params`,
/// lines of the bundle's parameters: the bars it decides on, where it
/// fails, where its worker exits, or that it writes a line before each
/// answer.
fn in_a_worker(
    scratch: &std::path::Path,
    interrupts: &Interrupts,
    params: &str,
) -> StrategySession {
    let program = WorkerProgram {
        path: env!("CARGO_BIN_EXE_quantforge").into(),
        args: vec![WORKER_COMMAND.into()],
        env: Vec::new(),
    };
    let runtime: Runtime =
        serde_json::from_str(r#"{"engine":"0.3.0","python":"3.12","packages":{}}"#)
            .expect("a runtime");
    let manifest = format!(
        "format = 1\nentry = \"strategy.py:Hold\"\nengine = \">=0.3.0, <0.4.0\"\n\
         python = \"3.12\"\n\n[params]\n{params}"
    );
    let bundle = Bundle::from_files(
        [
            ("quantforge.toml", manifest.as_str()),
            ("strategy.py", "class Hold:\n    pass\n"),
        ],
        &BundleLimits::default(),
    )
    .expect("a bundle");
    let worker = StrategyWorker::start(&program, &WorkerMode::Synthetic { runtime }, scratch)
        .expect("a started worker");
    let _watched = Watchdog::over(worker.pid());
    worker
        .open(&bundle, &market(), Box::new(|_| {}), interrupts)
        .expect("a session")
}

/// Where a run's strategy answers from.
#[derive(Clone, Copy)]
enum Answers {
    /// This process.
    Here,
    /// A worker of the run's own, gone by the time the run has ended.
    InAWorker,
}

/// Runs `cfg` on `engine` with the strategy that asks to be long on the
/// bars `long` numbers and flat on those `flat` does, answering from
/// `whence`.
async fn run_from(
    whence: Answers,
    engine: &LiveTradeEngine<'_>,
    cfg: &LiveTradeConfig,
    long: &[usize],
    flat: &[usize],
) -> Result<LiveTradeSummary, EngineError> {
    match whence {
        Answers::Here => {
            let strategy = OnBars::new(long.iter().copied(), flat.iter().copied());
            run(engine, cfg, strategy).await
        }
        Answers::InAWorker => {
            let scratch = tempdir().expect("a scratch directory");
            let params = format!("long = {long:?}\nflat = {flat:?}\n");
            let mut session = in_a_worker(scratch.path(), &Interrupts::new(), &params);
            let _watched = Watchdog::over(session.pid());
            engine.run_with_strategy(cfg, &mut session).await
        }
    }
}

/// What a run left in its store, every decimal as its text: the client
/// order IDs alone are left out, which hold a random part and the clock.
#[derive(Debug, PartialEq)]
struct Journal {
    summary: (usize, usize, usize),
    orders: Vec<String>,
    trades: Vec<String>,
    position: String,
    last_processed_open_time_ms: Option<TimestampMs>,
    status: RunStatus,
    execution_mode: ExecutionMode,
}

/// Six bars after two warm-up bars at 100, handed over three polls, two
/// bars each: an entry, a hold, an exit, a bar that decides nothing, an
/// entry and an exit, which `LONG` and `FLAT` ask for.
const CLOSES: [i64; 6] = [110, 120, 115, 115, 130, 125];
const LONG: [usize; 3] = [3, 4, 7];
const FLAT: [usize; 2] = [5, 8];

/// Runs `run_id` on `store`, a new one, over the six bars, which begin at
/// `anchor`, with the strategy answering from `whence`, and answers what it
/// left: a dry run, or a live one at `venue`.
async fn journal_of<S: CandleStore + RunJournalStore>(
    store: &S,
    run_id: &str,
    anchor: TimestampMs,
    whence: Answers,
    venue: Option<&FillingVenue>,
) -> Journal {
    let warmup = [
        engine_bar(anchor, Decimal::from(100)),
        engine_bar(anchor + 60_000, Decimal::from(100)),
    ];
    store
        .upsert_candles(&market(), &warmup)
        .expect("seed warmup");
    let bars: Vec<Candle> = CLOSES
        .iter()
        .enumerate()
        .map(|(index, close)| {
            engine_bar(anchor + (index as i64 + 2) * 60_000, Decimal::from(*close))
        })
        .collect();
    // The sync before the warm-up finds nothing; each poll then finds two
    // bars, and nothing after them.
    let source = ScriptedMarketData::new(vec![
        Vec::new(),
        bars[0..2].to_vec(),
        Vec::new(),
        bars[2..4].to_vec(),
        Vec::new(),
        bars[4..6].to_vec(),
    ]);
    let engine = LiveTradeEngine::new(&source, store, store, venue.map(signed));
    let (mode, tags): (_, &[&str]) = match venue {
        Some(_) => (ExecutionMode::Live, &["qf-entry-", "qf-exit-"]),
        None => (ExecutionMode::DryRun, &["qf-dry-"]),
    };
    let cfg = LiveTradeConfig {
        max_loops: Some(3),
        ..engine_config(mode, run_id)
    };
    let summary = run_from(whence, &engine, &cfg, &LONG, &FLAT)
        .await
        .expect("a run of the strategy");

    let state = store
        .load_run_state(run_id)
        .expect("load state")
        .expect("state");
    let orders = store
        .list_order_events(run_id, 100)
        .expect("events")
        .into_iter()
        .map(|mut order| {
            let client_id = order.client_order_id.take().expect("a client id");
            assert!(
                tags.iter().any(|tag| client_id.starts_with(tag)),
                "got {client_id}"
            );
            format!("{order:?}")
        })
        .collect();
    let trades = store
        .list_closed_trades(run_id, 100)
        .expect("trades")
        .iter()
        .map(|trade| format!("{trade:?}"))
        .collect();
    Journal {
        summary: (
            summary.processed_bars,
            summary.submitted_orders,
            summary.closed_trades,
        ),
        orders,
        trades,
        position: format!("{:?}", state.position),
        last_processed_open_time_ms: state.last_processed_open_time_ms,
        status: state.status,
        execution_mode: state.execution_mode,
    }
}

/// Holds the journal of the strategy run in a worker to the one of the
/// same strategy run here, each on a store of its own.
async fn a_worker_strategy_journals_as_the_same_strategy_here<S: CandleStore + RunJournalStore>(
    here: &S,
    in_a_worker: &S,
) {
    // One stream for both runs: a journal holds its bars' times, and a
    // clock read for each run would now and then give two streams a minute
    // apart.
    let anchor = anchor_ms();
    let reference = journal_of(here, "run-here", anchor, Answers::Here, None).await;
    // The reference is a run worth comparing with: both entries and both
    // exits, each a closed trade.
    assert_eq!(reference.summary, (6, 4, 2));
    assert_eq!(reference.orders.len(), 4);
    assert_eq!(reference.trades.len(), 2);
    assert_eq!(reference.status, RunStatus::Stopped);
    assert_eq!(reference.position, format!("{:?}", PositionState::flat()));

    let worker = journal_of(in_a_worker, "run-worker", anchor, Answers::InAWorker, None).await;
    assert_eq!(worker, reference);
}

#[tokio::test]
async fn a_strategy_in_a_worker_leaves_the_journal_the_same_strategy_leaves_in_process() {
    let (here, there) = (tempdir().expect("tempdir"), tempdir().expect("tempdir"));
    a_worker_strategy_journals_as_the_same_strategy_here(
        &sqlite_store(&here),
        &sqlite_store(&there),
    )
    .await;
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
    let error = run(&engine, cfg, exits())
        .await
        .expect_err("refused to resume");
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
         VALUES ('run-legacy', 'binance_spot', 'BTCUSDT', '1m', '{name}', 'running', \
         '{json}', {started}, {updated}, 'legacy', '{json}')",
        name = recorded.strategy_name,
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
    let error = run(
        &engine,
        &engine_config(ExecutionMode::Live, "run-live-none"),
        enters(),
    )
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
    let summary = run(
        &engine,
        &engine_config(ExecutionMode::Live, "run-live-1"),
        enters(),
    )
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

// ── The order journal (ALG-690) ──────────────────────────────────────
//
// Every order a run sends is journaled `PENDING_NEW` before its request,
// and moved by what the exchange reports of it after: its answer, or what a
// lookup finds where the answer was lost. A run's store that cannot take
// the request's row keeps the order from being sent.

/// The order a live run of `engine_config` sends as `client_order_id`, as
/// the order journal names it: on Binance, under the key's account, in no
/// environment, since the run's store is bound to none.
fn live_order(client_order_id: &str) -> OrderIdentity {
    OrderIdentity {
        exchange: ExchangeId::BinanceSpot,
        environment: None,
        account: Some(VenueAccountId::KeyFingerprint(KeyFingerprint::of(
            "test-key",
        ))),
        symbol: Symbol::new("BTCUSDT").expect("symbol"),
        client_order_id: client_order_id.to_string(),
    }
}

/// The order a dry run of `engine_config` simulates as `client_order_id`:
/// under no account.
fn dry_order(client_order_id: &str) -> OrderIdentity {
    OrderIdentity {
        account: None,
        ..live_order(client_order_id)
    }
}

/// Each row's move and what reported it.
fn moves(rows: &[OrderTransition]) -> Vec<(Option<OrderStatus>, OrderStatus, TransitionSource)> {
    rows.iter()
        .map(|row| (row.from, row.to, row.source))
        .collect()
}

/// A row's executed and quote totals and its average price, as text.
fn amounts(row: &OrderTransition) -> [Option<String>; 3] {
    [
        Some(row.executed_qty.to_string()),
        row.cumulative_quote_qty.map(|qty| qty.to_string()),
        row.average_price.map(|price| price.to_string()),
    ]
}

/// The entry of `run_id` on `poll_bar`, by its client order ID.
fn entry_id(run_id: &str, poll_bar: &Candle) -> String {
    SpotClientOrderId::new(
        SpotOrderLeg::Entry,
        run_id,
        poll_bar.open_time_ms.unsigned_abs(),
    )
    .into_string()
}

fn exit_id(run_id: &str, poll_bar: &Candle) -> String {
    SpotClientOrderId::new(
        SpotOrderLeg::Exit,
        run_id,
        poll_bar.open_time_ms.unsigned_abs(),
    )
    .into_string()
}

/// Answers the one market order it is sent with `answer`, noting the rows
/// `store`'s order journal held of the order as its request arrived.
struct SeenAtSubmit<'a> {
    store: &'a SqliteStore,
    answer: Mutex<Option<Result<ExchangeOrder, ExchangeError>>>,
    held: Mutex<Vec<Vec<OrderTransition>>>,
}

impl<'a> SeenAtSubmit<'a> {
    fn answering(store: &'a SqliteStore, answer: Result<ExchangeOrder, ExchangeError>) -> Self {
        Self {
            store,
            answer: Mutex::new(Some(answer)),
            held: Mutex::new(Vec::new()),
        }
    }

    /// The rows the journal held at each request, one list a request.
    fn held(&self) -> Vec<Vec<OrderTransition>> {
        self.held.lock().expect("lock").clone()
    }
}

#[async_trait::async_trait]
impl AccountConnector for SeenAtSubmit<'_> {
    async fn account_balances(&self) -> Result<Vec<AssetBalance>, ExchangeError> {
        unreachable!("live entries size by quote_order_qty and never read balances")
    }

    async fn recent_trades(
        &self,
        _symbol: &Symbol,
        _limit: usize,
    ) -> Result<Vec<AccountTrade>, ExchangeError> {
        unreachable!("an answer that carries its fills needs no read of the trades")
    }
}

#[async_trait::async_trait]
impl TradingConnector for SeenAtSubmit<'_> {
    // Asked as a run starts, which its journal is compared with (QUA-364).
    async fn open_orders(
        &self,
        _symbol: Option<&Symbol>,
    ) -> Result<Vec<ExchangeOrder>, ExchangeError> {
        Ok(Vec::new())
    }

    async fn submit_market_order(
        &self,
        request: &MarketOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        let id = request.new_client_order_id.as_deref().expect("a client id");
        let held = self
            .store
            .list_order_transitions(&live_order(id))
            .expect("the order journal");
        self.held.lock().expect("lock").push(held);
        self.answer.lock().expect("lock").take().expect("one order")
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
        unreachable!("an order that is answered is never looked up")
    }
}

/// The store, but for its order journal, whose appends after the first
/// `passing` fail with the next of `faults` while any are left. Each
/// append notes how many closed trades its order's run held as it came.
struct TransitionFaults<'a> {
    inner: &'a SqliteStore,
    passing: Mutex<usize>,
    faults: Mutex<VecDeque<StorageError>>,
    appends: Mutex<usize>,
    trades_at_append: Mutex<Vec<usize>>,
}

impl<'a> TransitionFaults<'a> {
    fn failing(inner: &'a SqliteStore, faults: Vec<StorageError>) -> Self {
        Self::failing_after(inner, 0, faults)
    }

    /// Takes the first `passing` appends, then fails as
    /// [`TransitionFaults::failing`] does.
    fn failing_after(inner: &'a SqliteStore, passing: usize, faults: Vec<StorageError>) -> Self {
        Self {
            inner,
            passing: Mutex::new(passing),
            faults: Mutex::new(faults.into()),
            appends: Mutex::new(0),
            trades_at_append: Mutex::new(Vec::new()),
        }
    }
}

impl RunJournalStore for TransitionFaults<'_> {
    fn init(&self) -> Result<(), StorageError> {
        RunJournalStore::init(self.inner)
    }

    fn append_order_transition(&self, transition: &OrderTransition) -> Result<bool, StorageError> {
        *self.appends.lock().expect("lock") += 1;
        if let Some(run_id) = &transition.subject.run_id {
            let trades = self.inner.list_closed_trades(run_id, 10)?.len();
            self.trades_at_append.lock().expect("lock").push(trades);
        }
        {
            let mut passing = self.passing.lock().expect("lock");
            if *passing > 0 {
                *passing -= 1;
                return self.inner.append_order_transition(transition);
            }
        }
        match self.faults.lock().expect("lock").pop_front() {
            Some(fault) => Err(fault),
            None => self.inner.append_order_transition(transition),
        }
    }

    fn list_order_transitions(
        &self,
        order: &OrderIdentity,
    ) -> Result<Vec<OrderTransition>, StorageError> {
        self.inner.list_order_transitions(order)
    }

    fn unsettled_orders(&self, scope: &OrderScope) -> Result<Vec<OrderTransition>, StorageError> {
        self.inner.unsettled_orders(scope)
    }

    fn list_order_transitions_since(
        &self,
        scope: &OrderScope,
        since_ms: TimestampMs,
    ) -> Result<Vec<OrderTransition>, StorageError> {
        self.inner.list_order_transitions_since(scope, since_ms)
    }

    fn append_account_event(&self, record: &AccountRecord) -> Result<bool, StorageError> {
        self.inner.append_account_event(record)
    }

    fn list_account_events(
        &self,
        run_id: &str,
        kind: AccountEventKind,
        limit: usize,
    ) -> Result<Vec<AccountRecord>, StorageError> {
        self.inner.list_account_events(run_id, kind, limit)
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
async fn a_live_entry_is_journaled_pending_new_before_its_request_and_filled_from_its_answer() {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    let venue = SeenAtSubmit::answering(&store, Ok(live_fill(&poll_bar)));

    let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)));
    run(
        &engine,
        &engine_config(ExecutionMode::Live, "run-journal-live"),
        enters(),
    )
    .await
    .expect("live run");

    let id = entry_id("run-journal-live", &poll_bar);
    let rows = store
        .list_order_transitions(&live_order(&id))
        .expect("the order journal");
    assert_eq!(
        venue.held(),
        vec![rows[..1].to_vec()],
        "the request was journaled before it was sent"
    );
    assert_eq!(
        moves(&rows),
        vec![
            (None, OrderStatus::PendingNew, TransitionSource::Request),
            (
                Some(OrderStatus::PendingNew),
                OrderStatus::Filled,
                TransitionSource::Answer
            ),
        ]
    );
    let (requested, filled) = (&rows[0], &rows[1]);
    assert_eq!(
        requested.subject,
        OrderSubject {
            exchange: ExchangeId::BinanceSpot,
            environment: None,
            account: Some(VenueAccountId::KeyFingerprint(KeyFingerprint::of(
                "test-key"
            ))),
            run_id: Some("run-journal-live".to_string()),
            symbol: Symbol::new("BTCUSDT").expect("symbol"),
            side: Side::Buy,
            order_type: "MARKET".to_string(),
            client_order_id: id.clone(),
        }
    );
    assert_eq!(requested.venue_order_id, None);
    assert_eq!(amounts(requested), [Some("0".to_string()), None, None]);
    assert_eq!(filled.subject, requested.subject);
    assert_eq!(
        filled.venue_order_id,
        Some(VenueOrderId::new("42").expect("order id"))
    );
    assert_eq!(
        amounts(filled),
        ["0.007", "88.2", "12600"].map(|text| Some(text.to_string()))
    );
    assert_eq!(filled.venue_time_ms, Some(poll_bar.close_time_ms + 1));
    assert_eq!(filled.rejection, None);
}

#[tokio::test]
async fn a_live_entry_the_exchange_refuses_is_journaled_rejected_with_its_reason_word_for_word() {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    let reason = "Account has insufficient balance for requested action.";
    let venue = SeenAtSubmit::answering(
        &store,
        Err(ExchangeError::api(
            ExchangeErrorKind::InsufficientBalance,
            Some(-2010),
            reason,
        )),
    );

    let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)));
    let error = run(
        &engine,
        &engine_config(ExecutionMode::Live, "run-journal-refused"),
        enters(),
    )
    .await
    .expect_err("a refused entry");

    let id = entry_id("run-journal-refused", &poll_bar);
    assert_eq!(
        error.to_string(),
        format!(
            "the exchange refused order {id}, which placed nothing: insufficient_balance (code \
             -2010): {reason}"
        )
    );
    let rows = store
        .list_order_transitions(&live_order(&id))
        .expect("the order journal");
    assert_eq!(
        moves(&rows),
        vec![
            (None, OrderStatus::PendingNew, TransitionSource::Request),
            (
                Some(OrderStatus::PendingNew),
                OrderStatus::Rejected,
                TransitionSource::Answer
            ),
        ]
    );
    assert_eq!(
        rows[1].rejection,
        Some(OrderRejection {
            kind: "insufficient_balance".to_string(),
            code: Some(-2010),
            reason: reason.to_string(),
        })
    );
    assert_eq!(amounts(&rows[1]), [Some("0".to_string()), None, None]);
    let state = store
        .load_run_state("run-journal-refused")
        .expect("load state")
        .expect("state");
    assert_eq!(
        (state.status, state.position),
        (RunStatus::Failed, PositionState::flat())
    );
    assert!(
        store
            .list_order_events("run-journal-refused", 10)
            .expect("events")
            .is_empty()
    );
}

#[tokio::test]
async fn a_live_entry_whose_request_the_store_refuses_to_journal_is_never_sent() {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let journal = TransitionFaults::failing(
        &store,
        vec![StorageError::InvalidArgument(
            "scripted order-journal refusal".to_string(),
        )],
    );
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    let venue = SeenAtSubmit::answering(&store, Ok(live_fill(&poll_bar)));

    let engine = LiveTradeEngine::new(&source, &store, &journal, Some(signed(&venue)));
    let error = run(
        &engine,
        &engine_config(ExecutionMode::Live, "run-journal-unrecorded"),
        enters(),
    )
    .await
    .expect_err("an unrecorded request");

    let id = entry_id("run-journal-unrecorded", &poll_bar);
    assert_eq!(
        error.to_string(),
        format!(
            "invalid state: order {id} was not sent: the store did not take its request (invalid \
             argument: scripted order-journal refusal)"
        )
    );
    assert!(venue.held().is_empty(), "nothing was sent");
    assert_eq!(*journal.appends.lock().expect("lock"), 1, "not tried again");
    assert!(
        store
            .list_order_transitions(&live_order(&id))
            .expect("the order journal")
            .is_empty()
    );
    let state = store
        .load_run_state("run-journal-unrecorded")
        .expect("load state")
        .expect("state");
    assert_eq!(
        (state.status, state.position),
        (RunStatus::Failed, PositionState::flat())
    );
}

#[tokio::test(start_paused = true)]
async fn a_live_entry_waits_for_a_store_that_cannot_take_its_request_and_is_then_sent_once() {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let journal = TransitionFaults::failing(
        &store,
        vec![
            StorageError::Unavailable("scripted outage".to_string()),
            StorageError::Contention("scripted writer".to_string()),
        ],
    );
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    let venue = SeenAtSubmit::answering(&store, Ok(live_fill(&poll_bar)));

    let engine = LiveTradeEngine::new(&source, &store, &journal, Some(signed(&venue)));
    run(
        &engine,
        &engine_config(ExecutionMode::Live, "run-journal-waits"),
        enters(),
    )
    .await
    .expect("live run");

    let id = entry_id("run-journal-waits", &poll_bar);
    let rows = store
        .list_order_transitions(&live_order(&id))
        .expect("the order journal");
    assert_eq!(venue.held(), vec![rows[..1].to_vec()], "sent once, after");
    assert_eq!(
        moves(&rows),
        vec![
            (None, OrderStatus::PendingNew, TransitionSource::Request),
            (
                Some(OrderStatus::PendingNew),
                OrderStatus::Filled,
                TransitionSource::Answer
            ),
        ]
    );
    assert_eq!(*journal.appends.lock().expect("lock"), 4);
}

#[tokio::test]
async fn a_live_entry_whose_answer_is_lost_is_journaled_from_what_its_lookup_found() {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    let venue = LostAnswerVenue::finding(vec![live_fill(&poll_bar)], Vec::new());

    let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)));
    run(
        &engine,
        &engine_config(ExecutionMode::Live, "run-journal-lost"),
        enters(),
    )
    .await
    .expect("live run");

    let rows = store
        .list_order_transitions(&live_order(&entry_id("run-journal-lost", &poll_bar)))
        .expect("the order journal");
    assert_eq!(
        moves(&rows),
        vec![
            (None, OrderStatus::PendingNew, TransitionSource::Request),
            (
                Some(OrderStatus::PendingNew),
                OrderStatus::Filled,
                TransitionSource::Query
            ),
        ]
    );
    assert_eq!(
        amounts(&rows[1]),
        ["0.007", "88.2", "12600"].map(|text| Some(text.to_string()))
    );
}

/// What the store says as it refuses an order journal's row for good.
fn journal_refusal() -> StorageError {
    StorageError::InvalidArgument("scripted order-journal refusal".to_string())
}

/// The failure of the order journal's `FILLED` row of order `id`.
fn unjournaled_fill(id: &str) -> String {
    format!(
        "the store did not take the FILLED row of order {id} (invalid argument: scripted \
         order-journal refusal): `monitor order-history --symbol BTCUSDT --client-order-id {id}` \
         records it as the exchange holds it"
    )
}

/// A run holding `held` that exits on its next bar, the sell filling at
/// 12,400, its request taken by the order journal and its fill refused.
async fn an_exit_unjournaled(run_id: &str, held: impl FnOnce(&mut BotRunState)) -> ExitUnjournaled {
    let (anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let cfg = engine_config(ExecutionMode::Live, run_id);
    let mut state = seeded_open_run_state(&cfg, anchor);
    held(&mut state);
    store.create_run(&state, &cfg.identity).expect("the run");
    let venue = FillingVenue::at(&[12_400]);
    *venue.held.lock().expect("lock") = state.position.qty;
    let journal = TransitionFaults::failing_after(&store, 1, vec![journal_refusal()]);
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    let engine = LiveTradeEngine::new(&source, &store, &journal, Some(signed(&venue)));
    let error = run(&engine, &cfg, exits())
        .await
        .expect_err("a row unrecorded");
    let id = exit_id(run_id, &poll_bar);
    let rows = store
        .list_order_transitions(&live_order(&id))
        .expect("the order journal");
    assert_eq!(
        moves(&rows),
        vec![(None, OrderStatus::PendingNew, TransitionSource::Request)],
        "the fill's row was refused"
    );
    let trades = store.list_closed_trades(run_id, 10).expect("trades");
    let position = store
        .load_run_state(run_id)
        .expect("load state")
        .expect("state")
        .position;
    ExitUnjournaled {
        anchor,
        id,
        error: error.to_string(),
        trades,
        position,
    }
}

struct ExitUnjournaled {
    anchor: TimestampMs,
    id: String,
    error: String,
    trades: Vec<ClosedTrade>,
    position: PositionState,
}

// The store refuses the order journal's row of an exit once its sell has
// filled and its position is recorded: the round trip is recorded all the
// same, and the run fails naming the row the journal lacks.
#[tokio::test]
async fn a_live_exit_whose_order_journal_row_the_store_refuses_still_records_its_closed_trade() {
    let exit = an_exit_unjournaled("run-exit-unjournaled", |_| {}).await;

    assert_eq!(
        exit.error,
        format!("invalid state: {}", unjournaled_fill(&exit.id))
    );
    assert_eq!(
        exit.trades,
        vec![ClosedTrade {
            symbol: Symbol::new("BTCUSDT").expect("symbol"),
            entry_time_ms: exit.anchor + 59_999,
            exit_time_ms: 1_700_000_000_001,
            entry_price: Decimal::from(10_000),
            exit_price: Decimal::from(12_400),
            qty: decimal("0.010"),
            gross_quote_pnl: Decimal::from(24),
            entry_order_id: None,
            exit_order_id: Some(VenueOrderId::new("1").expect("order id")),
        }]
    );
    assert_eq!(exit.position, PositionState::flat());
}

// An exit whose round trip cannot be recorded, its entry price unknown, and
// whose order journal row is refused: the run fails naming both.
#[tokio::test]
async fn a_live_exit_that_records_no_closed_trade_and_no_journal_row_names_both() {
    let exit = an_exit_unjournaled("run-exit-unpriced", |state| {
        state.position.entry_price = None;
    })
    .await;

    assert_eq!(
        exit.error,
        format!(
            "invalid state: position had no recorded entry price; the exit was executed and \
             position state updated, but no closed-trade row was written because its PnL would \
             be fabricated; and {}",
            unjournaled_fill(&exit.id)
        )
    );
    assert!(exit.trades.is_empty(), "no PnL is fabricated");
    assert_eq!(exit.position, PositionState::flat());
}

// The store keeps an exit's order journal row waiting through two outages:
// the closed trade is written before the row is first tried, so that the
// wait never holds back the run's record of the round trip.
#[tokio::test(start_paused = true)]
async fn a_live_exit_writes_its_closed_trade_before_the_order_journal_row_it_waits_on() {
    let (anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let cfg = engine_config(ExecutionMode::Live, "run-exit-waits");
    let state = seeded_open_run_state(&cfg, anchor);
    store.create_run(&state, &cfg.identity).expect("the run");
    let venue = FillingVenue::at(&[12_400]);
    *venue.held.lock().expect("lock") = state.position.qty;
    let outage = || StorageError::Unavailable("scripted outage".to_string());
    let journal = TransitionFaults::failing_after(&store, 1, vec![outage(), outage()]);
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    let engine = LiveTradeEngine::new(&source, &store, &journal, Some(signed(&venue)));

    run(&engine, &cfg, exits()).await.expect("the exit");

    // The request's row, before the sell; then the fill's, tried three
    // times, each once the round trip was recorded.
    assert_eq!(
        *journal.trades_at_append.lock().expect("lock"),
        [0, 1, 1, 1]
    );
    assert_eq!(
        store
            .list_closed_trades("run-exit-waits", 10)
            .expect("trades")
            .len(),
        1
    );
}

// An entry whose fills cannot be read stops the run before it trades on
// its gross quantity: an order journal row the store refuses never hides
// that, and the run fails naming both.
#[tokio::test(start_paused = true)]
async fn a_live_entry_whose_fills_cannot_be_read_says_so_when_its_journal_row_is_refused() {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    let filled = ExchangeOrder {
        fills: None,
        ..live_fill(&poll_bar)
    };
    let venue = LostAnswerVenue::reading(vec![filled], vec![None]);
    let journal = TransitionFaults::failing_after(&store, 1, vec![journal_refusal()]);

    let engine = LiveTradeEngine::new(&source, &store, &journal, Some(signed(&venue)));
    let error = run(
        &engine,
        &engine_config(ExecutionMode::Live, "run-lost-fills-unjournaled"),
        enters(),
    )
    .await
    .expect_err("fills never read");

    let id = entry_id("run-lost-fills-unjournaled", &poll_bar);
    assert_eq!(
        error.to_string(),
        format!(
            "invalid state: the fills of entry order 42, which executed 0.007 BTC, could not be \
             read, so the position records all 0.007, though a fee paid in BTC would have come \
             off it: the run stops before it trades on that; see what the order paid with \
             `monitor trades --symbol BTCUSDT`; and {}",
            unjournaled_fill(&id)
        )
    );
    let state = store
        .load_run_state("run-lost-fills-unjournaled")
        .expect("load state")
        .expect("state");
    assert_eq!(
        (state.status, state.position.qty),
        (RunStatus::Failed, decimal("0.007"))
    );
}

#[tokio::test]
async fn live_mode_with_no_target_change_asks_the_venue_for_its_open_orders_alone() {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(10_000));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    let venue = IdleVenue::holding(Decimal::ZERO);

    let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)));
    let summary = run(
        &engine,
        &engine_config(ExecutionMode::Live, "run-live-idle"),
        OnBars::default(),
    )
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
    // Read once, as the run starts: a run that holds nothing has nothing
    // for the account to cover.
    assert_eq!(venue.asked(), ["open orders"]);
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
    let error = run(
        &engine,
        &engine_config(ExecutionMode::DryRun, "run-journal-fail"),
        enters(),
    )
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
    let error = run(&engine, &cfg, exits()).await.expect_err("no account");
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

    let error = run(&engine, &cfg, exits()).await.expect_err("no account");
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

// ── A run that fails at its first request ────────────────────────────
//
// A run exists once it is created or taken up. Whatever fails from then
// on is its failure, the market's rules among it, which it asks for first:
// the run is recorded as failed, holding what it held, and is not left as
// it stood, a new one as `starting` for good.

/// Market data whose rules cannot be read.
struct NoRules;

#[async_trait::async_trait]
impl MarketDataConnector for NoRules {
    async fn fetch_klines(&self, _request: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
        unreachable!("a run whose rules cannot be read asks for no bar")
    }

    async fn fetch_symbol_rules(&self, _symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
        Err(ExchangeError::InvalidResponse {
            message: "the exchange lists no rules today".to_string(),
        })
    }

    async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
        unreachable!("the trade engine never reads the server time")
    }
}

#[tokio::test]
async fn a_run_whose_rules_cannot_be_read_has_failed_and_holds_what_it_held() {
    let tempdir = tempdir().expect("tempdir");
    let store = sqlite_store(&tempdir);
    // A live run that holds a position, taken up again.
    let cfg = engine_config(ExecutionMode::Live, "run-no-rules");
    let held = seeded_open_run_state(&cfg, anchor_ms());
    store.create_run(&held, &cfg.identity).expect("the run");
    let venue = RefusingVenue;
    let engine = LiveTradeEngine::new(&NoRules, &store, &store, Some(signed(&venue)));
    let error = run(&engine, &cfg, enters()).await.expect_err("no rules");
    assert!(matches!(error, EngineError::Exchange(_)), "{error}");
    assert!(
        error
            .to_string()
            .contains("the exchange lists no rules today"),
        "{error}"
    );

    let state = store
        .load_run_state("run-no-rules")
        .expect("load state")
        .expect("state");
    assert_eq!(state.status, RunStatus::Failed);
    assert_eq!(state.last_error, Some(error.to_string()));
    assert!(state.stopped_at_ms.is_some());
    // What it held and where it stood are as they were: nothing was sent.
    assert_eq!(state.position, held.position);
    assert_eq!(
        state.last_processed_open_time_ms,
        held.last_processed_open_time_ms
    );

    // A new run that fails there is recorded as failed too.
    let new = engine_config(ExecutionMode::DryRun, "run-new-no-rules");
    let engine = LiveTradeEngine::new(&NoRules, &store, &store, None);
    run(&engine, &new, enters()).await.expect_err("no rules");
    let state = store
        .load_run_state("run-new-no-rules")
        .expect("load state")
        .expect("state");
    assert_eq!(
        (state.status, state.position),
        (RunStatus::Failed, PositionState::flat())
    );
}

// ── The market's rules, as the connector reports them ────────────────
//
// A run reads the market's rules afresh as its first request, past any
// copy its connector keeps, and where it holds nothing holds its entry
// size to them at once: one below the minimum notional fails the run
// before it asks for a bar, reads the account or sends an order, in either
// mode. Every order then meets the rules as the connector reports them at
// the time, and is fitted to them before it is sent. A position they leave
// too small to sell, read afresh, is written off at its exit, with nothing
// sent.

/// Market data serving the market's rules from `served`, the n-th read the
/// n-th and every read after them the last, each read noted as the refresh
/// or the plain read it was.
struct ReadRules {
    scripted: ScriptedMarketData,
    served: Vec<SymbolRules>,
    reads: Mutex<Vec<&'static str>>,
}

impl ReadRules {
    /// `first` at the run's first read and `then` at every read after it.
    fn new(batches: Vec<Vec<Candle>>, first: SymbolRules, then: SymbolRules) -> Self {
        Self::serving(batches, vec![first, then])
    }

    fn serving(batches: Vec<Vec<Candle>>, served: Vec<SymbolRules>) -> Self {
        Self {
            scripted: ScriptedMarketData::new(batches),
            served,
            reads: Mutex::new(Vec::new()),
        }
    }

    fn reads(&self) -> Vec<&'static str> {
        self.reads.lock().expect("lock").clone()
    }

    fn read(&self, how: &'static str) -> SymbolRules {
        let mut reads = self.reads.lock().expect("lock");
        reads.push(how);
        self.served
            .get(reads.len() - 1)
            .or(self.served.last())
            .cloned()
            .expect("rules to serve")
    }
}

#[async_trait::async_trait]
impl MarketDataConnector for ReadRules {
    async fn fetch_klines(&self, request: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
        self.scripted.fetch_klines(request).await
    }

    async fn fetch_symbol_rules(&self, _symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
        Ok(self.read("fetch"))
    }

    async fn refresh_symbol_rules(&self, _symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
        Ok(self.read("refresh"))
    }

    async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
        unreachable!("the trade engine never reads the server time")
    }
}

/// BTCUSDT's rules as the Spot testnet reports them: a quantity step of
/// 0.00001, written to eight places, that market orders share.
fn testnet_rules() -> SymbolRules {
    SymbolRules {
        min_qty: Some(decimal("0.00001000")),
        max_qty: Some(decimal("9000.00000000")),
        step_size: Some(decimal("0.00001000")),
        market_min_qty: None,
        market_max_qty: Some(decimal("133.97193096")),
        market_step_size: None,
        min_notional: Some(decimal("5.00000000")),
        tick_size: Some(decimal("0.01000000")),
        min_price: Some(decimal("0.01000000")),
        max_price: Some(decimal("1000000.00000000")),
        ..rules()
    }
}

#[tokio::test]
async fn an_entry_size_below_the_minimum_notional_fails_a_new_run_before_any_other_request() {
    for mode in [ExecutionMode::DryRun, ExecutionMode::Live] {
        let tempdir = tempdir().expect("tempdir");
        let store = sqlite_store(&tempdir);
        // A bar is there to be asked for, and stays there.
        let (_, _, poll_bar) = timeline(Decimal::from(10_000));
        let source = ScriptedMarketData::new(vec![vec![poll_bar]]);
        let venue = RefusingVenue;
        let run_id = format!("run-small-{}", mode.as_str());
        let mut cfg = engine_config(mode, &run_id);
        cfg.quote_order_qty = decimal("9.99");
        let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)));

        let error = run(&engine, &cfg, enters()).await.expect_err("refused");
        assert!(matches!(error, EngineError::InvalidConfig(_)), "{error}");
        assert_eq!(
            error.to_string(),
            "invalid configuration: quote_order_qty 9.99 is below BTCUSDT's minimum notional \
             of 10 (min_notional); the nearest valid quote_order_qty is 10"
        );
        assert_eq!(
            source.batches.lock().expect("lock").len(),
            1,
            "{mode:?}: a bar was asked for"
        );

        let state = store
            .load_run_state(&run_id)
            .expect("load state")
            .expect("state");
        assert_eq!(state.status, RunStatus::Failed, "{mode:?}");
        assert_eq!(state.last_error, Some(error.to_string()));
        assert_eq!(state.position, PositionState::flat());
        assert_eq!(state.last_processed_open_time_ms, None);
        assert!(
            store
                .list_order_events(&run_id, 10)
                .expect("events")
                .is_empty()
        );
    }
}

#[tokio::test]
async fn a_run_that_holds_a_position_sells_it_whatever_its_entry_size() {
    let (anchor, warmup, poll_bar) = timeline(Decimal::from(9_000));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let mut cfg = engine_config(ExecutionMode::DryRun, "run-small-held");
    cfg.quote_order_qty = decimal("9.99");
    store
        .create_run(
            &seeded_open_run_state(&cfg, anchor),
            &RunIdentity::recorded(None, None),
        )
        .expect("seed state");
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar]]);
    let engine = LiveTradeEngine::new(&source, &store, &store, None);

    let summary = run(&engine, &cfg, exits()).await.expect("the exit");
    assert_eq!((summary.submitted_orders, summary.closed_trades), (1, 1));
    let state = store
        .load_run_state("run-small-held")
        .expect("load state")
        .expect("state");
    assert_eq!(
        (state.status, state.position),
        (RunStatus::Stopped, PositionState::flat())
    );
}

#[tokio::test]
async fn each_order_meets_the_rules_the_connector_reports_at_the_time() {
    let (_, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    // The minimum notional rises past the entry size once the run began.
    let raised = SymbolRules {
        min_notional: Some(Decimal::from(250)),
        ..rules()
    };
    let source = ReadRules::new(vec![Vec::new(), vec![poll_bar]], rules(), raised);
    let engine = LiveTradeEngine::new(&source, &store, &store, None);
    let cfg = engine_config(ExecutionMode::DryRun, "run-rules-change");

    let error = run(&engine, &cfg, enters())
        .await
        .expect_err("refused at the entry");
    assert_eq!(
        error.to_string(),
        "invalid configuration: quote_order_qty 100 is below BTCUSDT's minimum notional of 250 \
         (min_notional); the nearest valid quote_order_qty is 250"
    );
    // Read afresh as the run's first request, then as they stood for its
    // entry, which a connector that keeps them answers without a request.
    assert_eq!(source.reads(), ["refresh", "fetch"]);
    let state = store
        .load_run_state("run-rules-change")
        .expect("load state")
        .expect("state");
    assert_eq!(
        (state.status, state.position),
        (RunStatus::Failed, PositionState::flat())
    );
    assert!(
        store
            .list_order_events("run-rules-change", 10)
            .expect("events")
            .is_empty()
    );
}

#[tokio::test]
async fn a_live_exit_sells_what_is_held_floored_onto_the_markets_step() {
    let (anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let cfg = engine_config(ExecutionMode::Live, "run-awkward-exit");
    let mut held = seeded_open_run_state(&cfg, anchor);
    held.position.qty = decimal("0.0254321");
    store.create_run(&held, &cfg.identity).expect("the run");
    let venue = FillingVenue::at(&[12_400]);
    *venue.held.lock().expect("lock") = held.position.qty;
    let source = ReadRules::new(
        vec![Vec::new(), vec![poll_bar]],
        testnet_rules(),
        testnet_rules(),
    );
    let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)));

    run(&engine, &cfg, exits()).await.expect("the exit");
    // What goes on the wire: the quantity floored onto the step, in its
    // eight places.
    let sent: Vec<Option<String>> = venue
        .submitted
        .lock()
        .expect("lock")
        .iter()
        .map(|request| request.quantity.map(|qty| qty.to_string()))
        .collect();
    assert_eq!(sent, [Some("0.02543000".to_string())]);
    // What is left, 0.0000021, is below the step: written off as dust.
    let state = store
        .load_run_state("run-awkward-exit")
        .expect("load state")
        .expect("state");
    assert_eq!(
        (state.status, state.position),
        (RunStatus::Stopped, PositionState::flat())
    );
}

#[tokio::test]
async fn a_live_exit_writes_off_a_position_a_risen_minimum_makes_dust_and_asks_the_venue_nothing() {
    let (anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let cfg = engine_config(ExecutionMode::Live, "run-dust-exit");
    store
        .create_run(&seeded_open_run_state(&cfg, anchor), &cfg.identity)
        .expect("the run");
    // The minimum quantity rises past the 0.010 held once the run began.
    let risen = SymbolRules {
        min_qty: Some(decimal("0.02")),
        market_min_qty: Some(decimal("0.02")),
        ..rules()
    };
    let source = ReadRules::new(vec![Vec::new(), vec![poll_bar.clone()]], rules(), risen);
    let venue = IdleVenue::holding(decimal("0.010"));
    let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)));

    let summary = run(&engine, &cfg, exits()).await.expect("the exit");
    assert_eq!((summary.submitted_orders, summary.closed_trades), (0, 0));
    // The copy kept finds the position dust, and so do the rules read
    // afresh before it is written off.
    assert_eq!(source.reads(), ["refresh", "fetch", "refresh"]);
    // The venue is asked what the run's start compares, and nothing since.
    assert_eq!(venue.asked(), ["open orders", "balances", "trades"]);
    let state = store
        .load_run_state("run-dust-exit")
        .expect("load state")
        .expect("state");
    assert_eq!(
        (state.status, state.position),
        (RunStatus::Stopped, PositionState::flat())
    );
    assert_eq!(
        state.last_processed_open_time_ms,
        Some(poll_bar.open_time_ms)
    );
    assert!(
        store
            .list_order_events("run-dust-exit", 10)
            .expect("events")
            .is_empty()
    );
}

#[tokio::test]
async fn a_live_exit_sells_a_position_that_only_a_kept_copy_of_stricter_rules_makes_dust() {
    let (anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let cfg = engine_config(ExecutionMode::Live, "run-stale-dust");
    let held = seeded_open_run_state(&cfg, anchor);
    store.create_run(&held, &cfg.identity).expect("the run");
    let venue = FillingVenue::at(&[12_400]);
    *venue.held.lock().expect("lock") = held.position.qty;
    // The copy the exit is served holds a minimum above the 0.010 held,
    // which the market has relaxed by the time the rules are read afresh.
    let stricter = SymbolRules {
        min_qty: Some(decimal("0.02")),
        market_min_qty: Some(decimal("0.02")),
        ..rules()
    };
    let source = ReadRules::serving(
        vec![Vec::new(), vec![poll_bar]],
        vec![rules(), stricter, rules()],
    );
    let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)));

    let summary = run(&engine, &cfg, exits()).await.expect("the exit");
    assert_eq!(source.reads(), ["refresh", "fetch", "refresh"]);
    assert_eq!(venue.asked(), [(Side::Sell, Some(decimal("0.010")), None)]);
    assert_eq!((summary.submitted_orders, summary.closed_trades), (1, 1));
    let state = store
        .load_run_state("run-stale-dust")
        .expect("load state")
        .expect("state");
    assert_eq!(
        (state.status, state.position),
        (RunStatus::Stopped, PositionState::flat())
    );
}

#[tokio::test]
async fn a_live_exit_keeps_the_position_where_only_the_free_balance_is_too_small_to_sell() {
    let (anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let cfg = engine_config(ExecutionMode::Live, "run-short-balance");
    let held = seeded_open_run_state(&cfg, anchor);
    store.create_run(&held, &cfg.identity).expect("the run");
    // The account holds all of the 0.010, but less of it free than one step
    // of the market.
    let venue = FillingVenue::at(&[]);
    *venue.held.lock().expect("lock") = decimal("0.0005");
    *venue.locked.lock().expect("lock") = decimal("0.0095");
    let source = ReadRules::new(vec![Vec::new(), vec![poll_bar]], rules(), rules());
    let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)));

    let summary = run(&engine, &cfg, exits()).await.expect("the run");
    assert_eq!(summary.submitted_orders, 0);
    assert!(venue.asked().is_empty());
    let state = store
        .load_run_state("run-short-balance")
        .expect("load state")
        .expect("state");
    assert_eq!(state.position, held.position);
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
    // Both are asked as the run is resumed with what the entry bought.
    async fn account_balances(&self) -> Result<Vec<AssetBalance>, ExchangeError> {
        let bought = self.submitted.lock().expect("lock").len();
        Ok(vec![AssetBalance {
            asset: "BTC".to_string(),
            free: self.fill.executed_qty.expect("a filled order") * Decimal::from(bought),
            locked: Decimal::ZERO,
        }])
    }

    async fn recent_trades(
        &self,
        _symbol: &Symbol,
        _limit: usize,
    ) -> Result<Vec<AccountTrade>, ExchangeError> {
        Ok(Vec::new())
    }
}

#[async_trait::async_trait]
impl TradingConnector for FaultingVenue {
    // Asked as a run starts, which its journal is compared with (QUA-364).
    async fn open_orders(
        &self,
        _symbol: Option<&Symbol>,
    ) -> Result<Vec<ExchangeOrder>, ExchangeError> {
        Ok(Vec::new())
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
/// 2.5 s, through `fault`, on any store, decided on by the strategy
/// answering from `whence`.
async fn an_order_filled_as_the_store_fails<S: CandleStore + RunJournalStore>(
    store: &S,
    whence: Answers,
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
    let cfg = engine_config(ExecutionMode::Live, "run-store-fails");
    let summary = run_from(whence, &engine, &cfg, &[3], &[])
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
    let summary = run_from(whence, &resumed, &cfg, &[3], &[])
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
    an_order_filled_as_the_store_fails(&store, Answers::Here, move || {
        Box::new(faults::Unopenable::at(&path))
    })
    .await;
}

/// The order a strategy in a worker decided on is the engine's to send and
/// to record, as any is: a store that fails as it fills is waited out, and
/// the order is sent once.
#[tokio::test]
async fn a_live_order_of_a_strategy_in_a_worker_filled_as_the_store_fails_is_sent_once() {
    let tempdir = tempdir().expect("tempdir");
    let store = sqlite_store(&tempdir);
    let path = tempdir.path().join("live.sqlite");
    an_order_filled_as_the_store_fails(&store, Answers::InAWorker, move || {
        Box::new(faults::Unopenable::at(&path))
    })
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

    fn append_order_transition(&self, transition: &OrderTransition) -> Result<bool, StorageError> {
        self.inner.append_order_transition(transition)
    }

    fn list_order_transitions(
        &self,
        order: &OrderIdentity,
    ) -> Result<Vec<OrderTransition>, StorageError> {
        self.inner.list_order_transitions(order)
    }

    fn unsettled_orders(&self, scope: &OrderScope) -> Result<Vec<OrderTransition>, StorageError> {
        self.inner.unsettled_orders(scope)
    }

    fn list_order_transitions_since(
        &self,
        scope: &OrderScope,
        since_ms: TimestampMs,
    ) -> Result<Vec<OrderTransition>, StorageError> {
        self.inner.list_order_transitions_since(scope, since_ms)
    }

    fn append_account_event(&self, record: &AccountRecord) -> Result<bool, StorageError> {
        self.inner.append_account_event(record)
    }

    fn list_account_events(
        &self,
        run_id: &str,
        kind: AccountEventKind,
        limit: usize,
    ) -> Result<Vec<AccountRecord>, StorageError> {
        self.inner.list_account_events(run_id, kind, limit)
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
    let error = run(
        &engine,
        &engine_config(ExecutionMode::Live, "run-refused"),
        enters(),
    )
    .await
    .expect_err("a position the store refuses");
    assert_eq!(
        error.to_string(),
        "invalid state: order BUY venue-echo (venue order 42) executed, but the store did not \
         take the run's new position (invalid argument: refused for good); run run-refused \
         does not record it: start the run again, which takes it from the exchange, before a \
         `trade close` acts on the record"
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

thread_local! {
    /// What this thread has logged since the process's subscriber was set.
    static LINES: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Writes an event into the buffer of the thread that logged it.
struct Lines;

impl std::io::Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        LINES.with(|lines| lines.borrow_mut().extend_from_slice(bytes));
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What this thread logs from here on, an event a line, without colour or
/// time: what an engine warns of, in a test whose runtime keeps to the
/// thread.
///
/// The subscriber is the process's, set once, and every thread writes into
/// a buffer of its own. One set for this thread alone loses events:
/// `tracing` asks once per callsite whether anybody listens, and while one
/// subscriber is registered it asks the thread that reaches the callsite
/// first, then keeps the answer for every thread. Where another test's
/// thread got to a warning first, the answer was no, and this thread's
/// warning was never written.
struct Logged {
    from: usize,
}

impl Logged {
    fn start() -> Self {
        static SET: std::sync::Once = std::sync::Once::new();
        SET.call_once(|| {
            let subscriber = tracing_subscriber::fmt()
                .with_writer(|| Lines)
                .with_ansi(false)
                .without_time()
                .finish();
            tracing::subscriber::set_global_default(subscriber).expect("the only subscriber");
            // A callsite that another thread reached between the
            // subscriber's making and its setting was answered no: ask
            // again for every one, now that the answer is the process's.
            tracing::callsite::rebuild_interest_cache();
        });
        Self {
            from: LINES.with(|lines| lines.borrow().len()),
        }
    }

    fn text(&self) -> String {
        LINES.with(|lines| String::from_utf8(lines.borrow()[self.from..].to_vec()).expect("text"))
    }
}

#[tokio::test]
async fn a_failed_live_run_whose_failure_the_store_refuses_names_its_status_by_its_id_and_no_close_of_what_it_does_not_record()
 {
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
    let logged = Logged::start();
    run(
        &engine,
        &engine_config(ExecutionMode::Live, "run-refused"),
        enters(),
    )
    .await
    .expect_err("a position the store refuses");
    let logged = logged.text();

    // The store holds the run as it stood before the fill, flat: a close by
    // the run's ID would find nothing to sell, so none is named. The status
    // of the run by its ID is, which shows that record beside the account,
    // whatever run of the strategy started since.
    let state = store
        .load_run_state("run-refused")
        .expect("load state")
        .expect("state");
    assert_eq!(state.position.qty, Decimal::ZERO);
    assert!(
        logged.contains("the store did not take the run's failure either"),
        "{logged}"
    );
    assert!(
        logged.contains(
            "the run failed with a position open, and sends no further order, but the store \
             did not take the run as it failed: its record may not hold this position, so \
             reconcile the two with `monitor status --symbol BTCUSDT --run-id run-refused` \
             before `trade close` or a resume acts on the record"
        ),
        "{logged}"
    );
    for field in ["run_id=run-refused", "symbol=BTCUSDT", "position_qty="] {
        assert!(logged.contains(field), "{field} is not in {logged}");
    }
    assert!(!logged.contains("trade close --"), "{logged}");
    assert!(!logged.contains("sells it"), "{logged}");
}

#[tokio::test]
async fn a_halted_live_run_names_the_report_of_what_differs_and_no_close_of_what_it_holds() {
    let (anchor, warmup, _poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let cfg = engine_config(ExecutionMode::Live, "run-halted");
    let held = seeded_open_run_state(&cfg, anchor);
    store.create_run(&held, &cfg.identity).expect("the run");
    // Most of the 0.010 it holds left the account while it was down.
    let venue = IdleVenue::holding(decimal("0.004"));
    let source = ScriptedMarketData::new(vec![Vec::new()]);
    let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)));
    let logged = Logged::start();
    let error = run(&engine, &cfg, exits())
        .await
        .expect_err("a position the account does not hold");
    let logged = logged.text();

    assert!(matches!(error, EngineError::Drifted(_)), "{error}");
    let state = store
        .load_run_state("run-halted")
        .expect("load state")
        .expect("state");
    assert_eq!(state.status, RunStatus::Failed);
    assert_eq!(state.position, held.position);
    // A resume would halt again, and a close may sell what is not the run's:
    // the report that says how the two stand comes first.
    let warned: Vec<_> = logged
        .lines()
        .filter(|line| line.contains("with a position open"))
        .collect();
    assert_eq!(warned.len(), 1, "{logged}");
    for said in [
        "the run halted with a position open, and sends no further order: settle first what its \
         journal and the exchange differ in, which `monitor status --symbol BTCUSDT --run-id \
         run-halted` lists as it stands",
        "run_id=run-halted",
        "symbol=BTCUSDT",
        "position_qty=0.010",
    ] {
        assert!(warned[0].contains(said), "{said} is not in {logged}");
    }
    assert!(!warned[0].contains("trade close"), "{logged}");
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

    fn append_order_transition(&self, transition: &OrderTransition) -> Result<bool, StorageError> {
        self.inner.append_order_transition(transition)
    }

    fn list_order_transitions(
        &self,
        order: &OrderIdentity,
    ) -> Result<Vec<OrderTransition>, StorageError> {
        self.inner.list_order_transitions(order)
    }

    fn unsettled_orders(&self, scope: &OrderScope) -> Result<Vec<OrderTransition>, StorageError> {
        self.inner.unsettled_orders(scope)
    }

    fn list_order_transitions_since(
        &self,
        scope: &OrderScope,
        since_ms: TimestampMs,
    ) -> Result<Vec<OrderTransition>, StorageError> {
        self.inner.list_order_transitions_since(scope, since_ms)
    }

    fn append_account_event(&self, record: &AccountRecord) -> Result<bool, StorageError> {
        self.inner.append_account_event(record)
    }

    fn list_account_events(
        &self,
        run_id: &str,
        kind: AccountEventKind,
        limit: usize,
    ) -> Result<Vec<AccountRecord>, StorageError> {
        self.inner.list_account_events(run_id, kind, limit)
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
    let summary = run(
        &engine,
        &engine_config(ExecutionMode::Live, "run-lost-event"),
        enters(),
    )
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
    let error = run(
        &engine,
        &engine_config(ExecutionMode::Live, "run-lost-unnamed"),
        enters(),
    )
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
    let summary = run(&engine, &cfg, exits())
        .await
        .expect("a run whose trade landed");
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

// ── Interrupts ───────────────────────────────────────────────────────
//
// What stops a run is its caller's to say: `trade run` counts each Ctrl-C
// and SIGTERM in the `Interrupts` it hands the engine, and the tests below
// ask for one themselves, at the moment they choose. A run stops at its
// next check: before the next bar it would hand its strategy, before a
// poll's next request, and in its sleep, which ends at once. The bar in
// hand is finished first, its order and its record with it, and a wait for
// the store ends only on an interrupt asked while it waits.

/// How long an interrupted run may take to stop before its test fails: a
/// run that missed its interrupt sleeps for an hour.
const STOPS_WITHIN: Duration = Duration::from_secs(30);

/// A poll interval no run here waits out.
const AN_HOUR: Duration = Duration::from_secs(3_600);

/// A strategy that enters on the third bar it is handed and leaves on the
/// fourth, keeps what it was asked, in order, and asks the run to stop as
/// it is handed the bar that opened at `stop_at`.
struct Watched {
    inner: OnBars,
    asked: Vec<String>,
    interrupts: Interrupts,
    stop_at: Option<TimestampMs>,
}

impl Watched {
    fn new(interrupts: &Interrupts, stop_at: Option<TimestampMs>) -> Self {
        Self {
            inner: OnBars::new([3], [4]),
            asked: Vec::new(),
            interrupts: interrupts.clone(),
            stop_at,
        }
    }
}

impl Strategy for Watched {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn on_start(&mut self, ctx: &StrategyContext) -> Result<(), StrategyError> {
        self.asked.push("start".to_string());
        self.inner.on_start(ctx)
    }

    fn on_bar(
        &mut self,
        ctx: &StrategyContext,
        candle: &Candle,
    ) -> Result<Option<TargetPosition>, StrategyError> {
        self.asked.push(format!("bar {}", candle.open_time_ms));
        if self.stop_at == Some(candle.open_time_ms) {
            self.interrupts.interrupt();
        }
        self.inner.on_bar(ctx, candle)
    }

    fn on_finish(&mut self, ctx: &StrategyContext) -> Result<(), StrategyError> {
        self.asked.push("finish".to_string());
        self.inner.on_finish(ctx)
    }
}

/// Which request `InterruptingMarketData` asks the run to stop at.
#[derive(Clone, Copy)]
enum StopAt {
    /// The symbol rules: the run's first request.
    Rules,
    /// The page of klines of this number, counted from 1.
    Page(usize),
}

/// Market data as `ScriptedMarketData` serves it, which asks the run to
/// stop as the request `at` names is served.
struct InterruptingMarketData {
    scripted: ScriptedMarketData,
    interrupts: Interrupts,
    at: StopAt,
    pages: Mutex<usize>,
}

impl InterruptingMarketData {
    fn new(batches: Vec<Vec<Candle>>, interrupts: &Interrupts, at: StopAt) -> Self {
        Self {
            scripted: ScriptedMarketData::new(batches),
            interrupts: interrupts.clone(),
            at,
            pages: Mutex::new(0),
        }
    }
}

#[async_trait::async_trait]
impl MarketDataConnector for InterruptingMarketData {
    async fn fetch_klines(&self, request: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
        let page = {
            let mut pages = self.pages.lock().expect("lock");
            *pages += 1;
            *pages
        };
        if matches!(self.at, StopAt::Page(at) if at == page) {
            self.interrupts.interrupt();
        }
        self.scripted.fetch_klines(request).await
    }

    async fn fetch_symbol_rules(&self, symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
        if matches!(self.at, StopAt::Rules) {
            self.interrupts.interrupt();
        }
        self.scripted.fetch_symbol_rules(symbol).await
    }

    async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
        unreachable!("the trade engine never reads the server time")
    }
}

/// Runs `cfg` with `strategy` on `engine` until it stops, which an
/// interrupted run does long before `STOPS_WITHIN`.
async fn until_stopped(
    engine: &LiveTradeEngine<'_>,
    cfg: &LiveTradeConfig,
    strategy: &mut dyn Strategy,
) -> Result<LiveTradeSummary, EngineError> {
    tokio::time::timeout(STOPS_WITHIN, engine.run_with_strategy(cfg, strategy))
        .await
        .expect("an interrupted run stops at its next check")
}

/// A live run that would poll every hour, for ever.
fn polling_for_ever(run_id: &str) -> LiveTradeConfig {
    LiveTradeConfig {
        poll_interval: AN_HOUR,
        max_loops: None,
        ..engine_config(ExecutionMode::Live, run_id)
    }
}

#[tokio::test]
async fn an_interrupt_during_a_polls_requests_stops_the_run_before_its_next_bar() {
    let tempdir = tempdir().expect("tempdir");
    let store = sqlite_store(&tempdir);
    let (anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    store
        .upsert_candles(&market(), &warmup)
        .expect("seed warmup");
    // The run is asked to stop while its first poll's page is on its way:
    // the page holds an entry, which the venue would refuse.
    let interrupts = Interrupts::new();
    let source = InterruptingMarketData::new(
        vec![Vec::new(), vec![poll_bar.clone()]],
        &interrupts,
        StopAt::Page(2),
    );
    let venue = IdleVenue::holding(Decimal::ZERO);
    let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)))
        .with_interrupts(&interrupts);
    let mut strategy = Watched::new(&interrupts, None);
    let summary = until_stopped(&engine, &polling_for_ever("run-poll"), &mut strategy)
        .await
        .expect("a stopped run");

    // Stopped as a run whose sleep is interrupted: the strategy asked to
    // finish, the run recorded as stopped. The page is stored, and its bar
    // left for the run's next start.
    assert_eq!(summary.processed_bars, 0);
    assert_eq!(
        strategy.asked,
        [
            "start".to_string(),
            format!("bar {anchor}"),
            format!("bar {}", anchor + 60_000),
            "finish".to_string()
        ]
    );
    let state = store
        .load_run_state("run-poll")
        .expect("load state")
        .expect("state");
    assert_eq!((state.status, state.last_error), (RunStatus::Stopped, None));
    assert_eq!(state.last_processed_open_time_ms, Some(anchor + 60_000));
    let stored = store
        .load_candles(&market(), CandleQuery::default())
        .expect("candles");
    assert!(stored.contains(&poll_bar), "the page was stored");
}

#[tokio::test]
async fn a_new_run_interrupted_before_its_first_bar_enters_nothing_and_resumes_as_a_new_one() {
    let tempdir = tempdir().expect("tempdir");
    let store = sqlite_store(&tempdir);
    // The warm-up ends on an entry, which `bootstrap_enter` buys.
    let (_anchor, warmup, entry_bar) = timeline(Decimal::from(12_500));
    let stored = [warmup.as_slice(), std::slice::from_ref(&entry_bar)].concat();
    store.upsert_candles(&market(), &stored).expect("seed bars");
    let cfg = LiveTradeConfig {
        bootstrap_enter: true,
        ..polling_for_ever("run-new")
    };
    // Asked to stop as the run makes its first request.
    let interrupts = Interrupts::new();
    let source = InterruptingMarketData::new(vec![Vec::new()], &interrupts, StopAt::Rules);
    let venue = RefusingVenue;
    let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)))
        .with_interrupts(&interrupts);
    let mut strategy = Watched::new(&interrupts, None);
    let summary = until_stopped(&engine, &cfg, &mut strategy)
        .await
        .expect("a stopped run");

    // Stopped before it was compared with its exchange, it asked its strategy
    // nothing: no page was asked for, nothing was bought and no bar is
    // recorded.
    assert_eq!((summary.processed_bars, summary.submitted_orders), (0, 0));
    assert_eq!(strategy.asked, [""; 0]);
    assert_eq!(source.scripted.batches.lock().expect("lock").len(), 1);
    let state = store
        .load_run_state("run-new")
        .expect("load state")
        .expect("state");
    assert_eq!(state.status, RunStatus::Stopped);
    assert_eq!(state.last_processed_open_time_ms, None);
    assert_eq!(state.position.qty, Decimal::ZERO);

    // Resumed, it starts as a new run does: warmed up, it buys.
    let venue = ScriptedVenue {
        submitted: Mutex::new(Vec::new()),
        fill: live_fill(&entry_bar),
    };
    let replay = ScriptedMarketData::new(Vec::new());
    let resumed = LiveTradeEngine::new(&replay, &store, &store, Some(signed(&venue)));
    let resumed_cfg = LiveTradeConfig {
        max_loops: Some(1),
        ..cfg
    };
    let summary = run(&resumed, &resumed_cfg, enters())
        .await
        .expect("the resumed run");
    assert_eq!(summary.submitted_orders, 1, "the warm-up's entry");
}

// No exchange has a dry run's orders to compare it with: interrupted as
// early, it starts its strategy and asks it to finish, and hands it no bar.
#[tokio::test]
async fn a_dry_run_interrupted_before_its_first_bar_starts_its_strategy_and_has_it_finish() {
    let tempdir = tempdir().expect("tempdir");
    let store = sqlite_store(&tempdir);
    let (_anchor, warmup, entry_bar) = timeline(Decimal::from(12_500));
    let stored = [warmup.as_slice(), std::slice::from_ref(&entry_bar)].concat();
    store.upsert_candles(&market(), &stored).expect("seed bars");
    let cfg = LiveTradeConfig {
        bootstrap_enter: true,
        poll_interval: AN_HOUR,
        max_loops: None,
        ..engine_config(ExecutionMode::DryRun, "run-dry")
    };
    let interrupts = Interrupts::new();
    let source = InterruptingMarketData::new(vec![Vec::new()], &interrupts, StopAt::Rules);
    let engine = LiveTradeEngine::new(&source, &store, &store, None).with_interrupts(&interrupts);
    let mut strategy = Watched::new(&interrupts, None);
    let summary = until_stopped(&engine, &cfg, &mut strategy)
        .await
        .expect("a stopped run");

    assert_eq!((summary.processed_bars, summary.submitted_orders), (0, 0));
    assert_eq!(strategy.asked, ["start", "finish"]);
    assert_eq!(source.scripted.batches.lock().expect("lock").len(), 1);
    let state = store
        .load_run_state("run-dry")
        .expect("load state")
        .expect("state");
    assert_eq!(state.status, RunStatus::Stopped);
    assert_eq!(state.last_processed_open_time_ms, None);
}

#[tokio::test]
async fn an_interrupt_with_a_bar_in_hand_records_its_order_and_stops_before_the_next_bar() {
    let tempdir = tempdir().expect("tempdir");
    let store = sqlite_store(&tempdir);
    let (anchor, warmup, entry_bar) = timeline(Decimal::from(12_500));
    store
        .upsert_candles(&market(), &warmup)
        .expect("seed warmup");
    // One poll finds an entry, and then an exit, which the venue would
    // fail: it reads no balance.
    let exit_bar = engine_bar(anchor + 180_000, Decimal::from(9_000));
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![entry_bar.clone(), exit_bar]]);
    let venue = ScriptedVenue {
        submitted: Mutex::new(Vec::new()),
        fill: live_fill(&entry_bar),
    };
    let interrupts = Interrupts::new();
    let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)))
        .with_interrupts(&interrupts);
    // The run is asked to stop as its strategy decides on the entry.
    let mut strategy = Watched::new(&interrupts, Some(entry_bar.open_time_ms));
    let summary = until_stopped(&engine, &polling_for_ever("run-in-hand"), &mut strategy)
        .await
        .expect("a stopped run");

    // The entry is bought and recorded, and the exit's bar never handed
    // over.
    assert_eq!((summary.processed_bars, summary.submitted_orders), (1, 1));
    assert_eq!(venue.submitted.lock().expect("lock").len(), 1);
    assert!(
        !strategy
            .asked
            .contains(&format!("bar {}", anchor + 180_000)),
        "{:?}",
        strategy.asked
    );
    assert_eq!(strategy.asked.last().map(String::as_str), Some("finish"));
    let state = store
        .load_run_state("run-in-hand")
        .expect("load state")
        .expect("state");
    assert_eq!(state.status, RunStatus::Stopped);
    assert_eq!(
        state.last_processed_open_time_ms,
        Some(entry_bar.open_time_ms)
    );
    assert_eq!(
        state.position.qty,
        Decimal::from_str("0.007").expect("decimal")
    );
    let events = store.list_order_events("run-in-hand", 10).expect("events");
    assert_eq!(events.len(), 1);
}

/// A journal whose store cannot answer a save of a run's state that holds
/// a position, its first `unavailable` times, and asks the run to stop as
/// it is asked the save of number `stop_at`, counted from 1. Every other
/// call reaches the store.
struct UnavailablePositions<'a> {
    inner: &'a SqliteStore,
    unavailable: usize,
    stop_at: Option<usize>,
    interrupts: Interrupts,
    tries: Mutex<usize>,
}

impl<'a> UnavailablePositions<'a> {
    fn new(
        inner: &'a SqliteStore,
        unavailable: usize,
        stop_at: Option<usize>,
        interrupts: &Interrupts,
    ) -> Self {
        Self {
            inner,
            unavailable,
            stop_at,
            interrupts: interrupts.clone(),
            tries: Mutex::new(0),
        }
    }
}

impl RunJournalStore for UnavailablePositions<'_> {
    fn init(&self) -> Result<(), StorageError> {
        RunJournalStore::init(self.inner)
    }

    fn append_order_transition(&self, transition: &OrderTransition) -> Result<bool, StorageError> {
        self.inner.append_order_transition(transition)
    }

    fn list_order_transitions(
        &self,
        order: &OrderIdentity,
    ) -> Result<Vec<OrderTransition>, StorageError> {
        self.inner.list_order_transitions(order)
    }

    fn unsettled_orders(&self, scope: &OrderScope) -> Result<Vec<OrderTransition>, StorageError> {
        self.inner.unsettled_orders(scope)
    }

    fn list_order_transitions_since(
        &self,
        scope: &OrderScope,
        since_ms: TimestampMs,
    ) -> Result<Vec<OrderTransition>, StorageError> {
        self.inner.list_order_transitions_since(scope, since_ms)
    }

    fn append_account_event(&self, record: &AccountRecord) -> Result<bool, StorageError> {
        self.inner.append_account_event(record)
    }

    fn list_account_events(
        &self,
        run_id: &str,
        kind: AccountEventKind,
        limit: usize,
    ) -> Result<Vec<AccountRecord>, StorageError> {
        self.inner.list_account_events(run_id, kind, limit)
    }

    fn create_run(&self, state: &BotRunState, identity: &RunIdentity) -> Result<(), StorageError> {
        self.inner.create_run(state, identity)
    }

    fn save_run_state(&self, state: &BotRunState) -> Result<(), StorageError> {
        if state.position.qty > Decimal::ZERO {
            let tried = {
                let mut tries = self.tries.lock().expect("lock");
                *tries += 1;
                *tries
            };
            if self.stop_at == Some(tried) {
                self.interrupts.interrupt();
            }
            if tried <= self.unavailable {
                return Err(StorageError::Unavailable(
                    "the store is out of reach".to_string(),
                ));
            }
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

/// A live run on `journal` whose one poll finds `entry_bar`, a buy that
/// fills, and which is asked to stop as its strategy decides on it, before
/// the order is sent.
async fn interrupted_entry(
    store: &SqliteStore,
    journal: &UnavailablePositions<'_>,
    run_id: &str,
) -> (Result<LiveTradeSummary, EngineError>, usize) {
    let (_anchor, warmup, entry_bar) = timeline(Decimal::from(12_500));
    store
        .upsert_candles(&market(), &warmup)
        .expect("seed warmup");
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![entry_bar.clone()]]);
    let venue = ScriptedVenue {
        submitted: Mutex::new(Vec::new()),
        fill: live_fill(&entry_bar),
    };
    let engine = LiveTradeEngine::new(&source, store, journal, Some(signed(&venue)))
        .with_interrupts(&journal.interrupts);
    let mut strategy = Watched::new(&journal.interrupts, Some(entry_bar.open_time_ms));
    let ran = until_stopped(&engine, &polling_for_ever(run_id), &mut strategy).await;
    let sent = venue.submitted.lock().expect("lock").len();
    (ran, sent)
}

#[tokio::test]
async fn an_interrupt_asked_before_an_order_filled_does_not_end_the_wait_to_record_its_fill() {
    let tempdir = tempdir().expect("tempdir");
    let store = sqlite_store(&tempdir);
    // The store cannot take the bought position at first, and takes it on
    // the try after the first pause.
    let journal = UnavailablePositions::new(&store, 1, None, &Interrupts::new());
    let (ran, sent) = interrupted_entry(&store, &journal, "run-waits").await;
    let summary = ran.expect("a run that recorded its fill, then stopped");
    assert_eq!((summary.submitted_orders, sent), (1, 1));
    assert!(*journal.tries.lock().expect("lock") >= 2, "the run waited");
    let state = store
        .load_run_state("run-waits")
        .expect("load state")
        .expect("state");
    assert_eq!((state.status, state.last_error), (RunStatus::Stopped, None));
    assert_eq!(
        state.position.qty,
        Decimal::from_str("0.007").expect("decimal")
    );
    let events = store.list_order_events("run-waits", 10).expect("events");
    assert_eq!(events.len(), 1);
}

#[tokio::test]
async fn one_more_interrupt_while_the_store_cannot_take_a_fill_ends_the_wait_naming_the_order() {
    let tempdir = tempdir().expect("tempdir");
    let store = sqlite_store(&tempdir);
    // The store never takes the bought position, and the run is asked to
    // stop again as the wait tries it a second time.
    let journal = UnavailablePositions::new(&store, usize::MAX, Some(2), &Interrupts::new());
    let (ran, sent) = interrupted_entry(&store, &journal, "run-gives-up").await;
    let failure = ran.expect_err("a run whose wait was ended").to_string();
    assert!(
        failure.contains(
            "order BUY venue-echo (venue order 42) executed, but the store did not take the \
             run's new position before the run was stopped (storage unavailable: the store is \
             out of reach); run run-gives-up does not record it"
        ),
        "{failure}"
    );
    assert_eq!(sent, 1, "the order was sent once");
    assert_eq!(journal.interrupts.count(), 2);
}

#[tokio::test]
async fn the_interrupt_that_stops_a_run_does_not_end_the_finish_of_its_strategy_in_a_worker() {
    let dir = tempdir().expect("tempdir");
    let store = sqlite_store(&dir);
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    store
        .upsert_candles(&market(), &warmup)
        .expect("seed warmup");
    // The engine and the strategy's session heed the same interrupts, as
    // `trade run` hands them both; the one that comes during the poll's
    // requests stops the run.
    let interrupts = Interrupts::new();
    let source = InterruptingMarketData::new(
        vec![Vec::new(), vec![poll_bar]],
        &interrupts,
        StopAt::Page(2),
    );
    let engine = LiveTradeEngine::new(&source, &store, &store, None).with_interrupts(&interrupts);
    let cfg = LiveTradeConfig {
        poll_interval: AN_HOUR,
        max_loops: None,
        ..engine_config(ExecutionMode::DryRun, "run-in-a-worker")
    };
    // It writes a line before it answers, so the session looks for an
    // interrupt after the line and before the answer to `on_finish`.
    let scratch = tempdir().expect("a scratch directory");
    let mut session = in_a_worker(scratch.path(), &interrupts, "say = true\n");
    let _watched = Watchdog::over(session.pid());
    let summary = until_stopped(&engine, &cfg, &mut session)
        .await
        .expect("a stopped run, its strategy finished");
    assert_eq!(summary.processed_bars, 0);
    let state = store
        .load_run_state("run-in-a-worker")
        .expect("load state")
        .expect("state");
    assert_eq!((state.status, state.last_error), (RunStatus::Stopped, None));
}

// ── A stop the store does not record ─────────────────────────────────
//
// A run that stops, by an interrupt or after `max_loops` polls, is
// recorded as stopped by one last save. Where the store refuses it, the
// refusal is the run's failure, as any other is (QUA-570): the run is
// recorded as failed where the store takes that, and a live run with a
// position open warns of it as any failed live run does. Its record holds
// every fill either way, each saved before the run went on.

/// The journal of a store that refuses every save of a run's state whose
/// status is among `refused`, the record of how the run ended, with what
/// `refusal` makes. Every other call reaches the store.
struct RefusingEnds<'a> {
    inner: &'a SqliteStore,
    refused: &'static [RunStatus],
    refusal: fn() -> StorageError,
}

impl RunJournalStore for RefusingEnds<'_> {
    fn init(&self) -> Result<(), StorageError> {
        RunJournalStore::init(self.inner)
    }

    fn append_order_transition(&self, transition: &OrderTransition) -> Result<bool, StorageError> {
        self.inner.append_order_transition(transition)
    }

    fn list_order_transitions(
        &self,
        order: &OrderIdentity,
    ) -> Result<Vec<OrderTransition>, StorageError> {
        self.inner.list_order_transitions(order)
    }

    fn unsettled_orders(&self, scope: &OrderScope) -> Result<Vec<OrderTransition>, StorageError> {
        self.inner.unsettled_orders(scope)
    }

    fn list_order_transitions_since(
        &self,
        scope: &OrderScope,
        since_ms: TimestampMs,
    ) -> Result<Vec<OrderTransition>, StorageError> {
        self.inner.list_order_transitions_since(scope, since_ms)
    }

    fn append_account_event(&self, record: &AccountRecord) -> Result<bool, StorageError> {
        self.inner.append_account_event(record)
    }

    fn list_account_events(
        &self,
        run_id: &str,
        kind: AccountEventKind,
        limit: usize,
    ) -> Result<Vec<AccountRecord>, StorageError> {
        self.inner.list_account_events(run_id, kind, limit)
    }

    fn create_run(&self, state: &BotRunState, identity: &RunIdentity) -> Result<(), StorageError> {
        self.inner.create_run(state, identity)
    }

    fn save_run_state(&self, state: &BotRunState) -> Result<(), StorageError> {
        if self.refused.contains(&state.status) {
            return Err((self.refusal)());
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
async fn a_stopped_live_run_whose_stop_and_failure_the_store_refuses_names_its_status_by_its_id_and_no_close()
 {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    // The store takes neither how the run ended, the stop or the failure,
    // and never will.
    let journal = RefusingEnds {
        inner: &store,
        refused: &[RunStatus::Stopped, RunStatus::Failed],
        refusal: || StorageError::InvalidArgument("refused for good".to_string()),
    };
    let venue = ScriptedVenue {
        submitted: Mutex::new(Vec::new()),
        fill: live_fill(&poll_bar),
    };
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    let engine = LiveTradeEngine::new(&source, &store, &journal, Some(signed(&venue)));
    // Its one poll buys, and the run stops after it, as `max_loops` says.
    let logged = Logged::start();
    let error = run(
        &engine,
        &engine_config(ExecutionMode::Live, "run-stop-refused"),
        enters(),
    )
    .await
    .expect_err("a stop the store refuses");
    let logged = logged.text();

    // The run fails in the store's words, and nothing more was sent.
    assert_eq!(error.to_string(), "invalid argument: refused for good");
    assert_eq!(venue.submitted.lock().expect("lock").len(), 1);
    // The record is the one the last save the store took left: running,
    // its bar decided on, and holding the fill.
    let state = store
        .load_run_state("run-stop-refused")
        .expect("load state")
        .expect("state");
    assert_eq!(
        (state.status, state.stopped_at_ms, state.last_error.clone()),
        (RunStatus::Running, None, None)
    );
    assert_eq!(
        state.last_processed_open_time_ms,
        Some(poll_bar.open_time_ms)
    );
    assert_eq!(
        state.position.qty,
        Decimal::from_str("0.007").expect("decimal")
    );
    // It says what it holds as a failed run whose failure the store refused
    // does: the status by the run's ID first, and no close.
    assert!(
        logged.contains("the store did not take the run's failure either"),
        "{logged}"
    );
    assert!(
        logged.contains(
            "the run failed with a position open, and sends no further order, but the store \
             did not take the run as it failed: its record may not hold this position, so \
             reconcile the two with `monitor status --symbol BTCUSDT --run-id \
             run-stop-refused` before `trade close` or a resume acts on the record"
        ),
        "{logged}"
    );
    let qty = format!("position_qty={}", state.position.qty);
    for field in ["run_id=run-stop-refused", "symbol=BTCUSDT", qty.as_str()] {
        assert!(logged.contains(field), "{field} is not in {logged}");
    }
    assert!(!logged.contains("trade close --"), "{logged}");
}

#[tokio::test]
async fn a_stopped_live_run_whose_stop_the_store_cannot_take_is_recorded_as_failed_and_names_the_close_of_what_it_holds()
 {
    let tempdir = tempdir().expect("tempdir");
    let store = sqlite_store(&tempdir);
    let (_anchor, warmup, entry_bar) = timeline(Decimal::from(12_500));
    store
        .upsert_candles(&market(), &warmup)
        .expect("seed warmup");
    // The store cannot answer as the run is recorded as stopped, and
    // answers again as it is recorded as failed.
    let journal = RefusingEnds {
        inner: &store,
        refused: &[RunStatus::Stopped],
        refusal: || StorageError::Unavailable("the store is out of reach".to_string()),
    };
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![entry_bar.clone()]]);
    let venue = ScriptedVenue {
        submitted: Mutex::new(Vec::new()),
        fill: live_fill(&entry_bar),
    };
    let interrupts = Interrupts::new();
    let engine = LiveTradeEngine::new(&source, &store, &journal, Some(signed(&venue)))
        .with_interrupts(&interrupts);
    // Asked to stop as its strategy decides on the entry, which is bought
    // and recorded before the run stops.
    let mut strategy = Watched::new(&interrupts, Some(entry_bar.open_time_ms));
    let logged = Logged::start();
    let error = until_stopped(
        &engine,
        &polling_for_ever("run-stop-unrecorded"),
        &mut strategy,
    )
    .await
    .expect_err("a stop the store cannot take");
    let logged = logged.text();

    let said = "storage unavailable: the store is out of reach";
    assert_eq!(error.to_string(), said);
    assert_eq!(venue.submitted.lock().expect("lock").len(), 1);
    assert_eq!(strategy.asked.last().map(String::as_str), Some("finish"));
    // Recorded as failed, in the store's words, its entry's bar decided on
    // and holding what the entry bought.
    let state = store
        .load_run_state("run-stop-unrecorded")
        .expect("load state")
        .expect("state");
    assert_eq!(state.status, RunStatus::Failed);
    assert_eq!(state.last_error.as_deref(), Some(said));
    assert!(state.stopped_at_ms.is_some());
    assert_eq!(
        state.last_processed_open_time_ms,
        Some(entry_bar.open_time_ms)
    );
    assert_eq!(
        state.position.qty,
        Decimal::from_str("0.007").expect("decimal")
    );
    // It says what it holds as any failed live run whose failure the store
    // took: the close by the run's ID.
    assert!(
        logged.contains(
            "the run failed with a position open, and sends no further order: the position \
             stays as it is until `trade close --symbol BTCUSDT --run-id run-stop-unrecorded` \
             sells it or the run is resumed"
        ),
        "{logged}"
    );
    let qty = format!("position_qty={}", state.position.qty);
    for field in ["run_id=run-stop-unrecorded", "symbol=BTCUSDT", qty.as_str()] {
        assert!(logged.contains(field), "{field} is not in {logged}");
    }
    assert!(
        !logged.contains("the store did not take the run's failure either"),
        "{logged}"
    );
}

// ── A strategy in a worker, trading live ─────────────────────────────
//
// What a live run of a Python strategy is at the engine (QUA-460): the
// strategy in a worker, which answers a position or nothing, and the venue
// with the engine, which sends every order. The worker is this build's
// binary in the synthetic mode. The journal such a run leaves is the one
// the same strategy leaves in this process, of the venue's own fills. A
// strategy that fails with a position open, or whose worker stops, ends
// its run where it stands: nothing more is sent, the position stays
// recorded, and the bar it failed on is left for a restart, at which the
// same bundle takes the position up and sells it once.

/// A venue that fills every market order whole and without a fee, at the
/// next of the prices a test gave it, and keeps what it was sent: a buy of
/// the quote amount asked, in whole steps of the market's rules, and a
/// sell of the quantity asked. Its account holds what its buys left, and
/// what a test has it lock, as an order on another market would.
struct FillingVenue {
    prices: Mutex<VecDeque<Decimal>>,
    held: Mutex<Decimal>,
    locked: Mutex<Decimal>,
    submitted: Mutex<Vec<MarketOrderRequest>>,
}

impl FillingVenue {
    fn at(prices: &[i64]) -> Self {
        Self {
            prices: Mutex::new(prices.iter().copied().map(Decimal::from).collect()),
            held: Mutex::new(Decimal::ZERO),
            locked: Mutex::new(Decimal::ZERO),
            submitted: Mutex::new(Vec::new()),
        }
    }

    /// What each order it was sent asked for, in the order they came: its
    /// side, its quantity and its quote amount.
    fn asked(&self) -> Vec<(Side, Option<Decimal>, Option<Decimal>)> {
        let submitted = self.submitted.lock().expect("lock");
        submitted
            .iter()
            .map(|request| (request.side, request.quantity, request.quote_order_qty))
            .collect()
    }
}

#[async_trait::async_trait]
impl AccountConnector for FillingVenue {
    async fn account_balances(&self) -> Result<Vec<AssetBalance>, ExchangeError> {
        Ok(vec![AssetBalance {
            asset: "BTC".to_string(),
            free: *self.held.lock().expect("lock"),
            locked: *self.locked.lock().expect("lock"),
        }])
    }

    // Asked as a run that holds a position starts: nobody sells here but
    // the run.
    async fn recent_trades(
        &self,
        _symbol: &Symbol,
        _limit: usize,
    ) -> Result<Vec<AccountTrade>, ExchangeError> {
        Ok(Vec::new())
    }
}

#[async_trait::async_trait]
impl TradingConnector for FillingVenue {
    // Asked as a run starts, which its journal is compared with (QUA-364).
    async fn open_orders(
        &self,
        _symbol: Option<&Symbol>,
    ) -> Result<Vec<ExchangeOrder>, ExchangeError> {
        Ok(Vec::new())
    }

    async fn submit_market_order(
        &self,
        request: &MarketOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        let number = {
            let mut submitted = self.submitted.lock().expect("lock");
            submitted.push(request.clone());
            submitted.len()
        };
        let price = self
            .prices
            .lock()
            .expect("lock")
            .pop_front()
            .expect("a price for every order a test expects");
        let step = Decimal::from_str("0.001").expect("decimal");
        let mut held = self.held.lock().expect("lock");
        let qty = match (request.side, request.quote_order_qty, request.quantity) {
            (Side::Buy, Some(quote), None) => (quote / price / step).floor() * step,
            (Side::Sell, None, Some(qty)) => qty,
            asked => unreachable!("an order the engine never sends: {asked:?}"),
        };
        match request.side {
            Side::Buy => *held += qty,
            Side::Sell => *held -= qty,
        }
        Ok(ExchangeOrder {
            symbol: request.symbol.clone(),
            side: request.side,
            order_type: "MARKET".to_string(),
            status: OrderStatus::Filled,
            order_id: Some(VenueOrderId::new(number.to_string()).expect("order id")),
            client_order_id: request.new_client_order_id.clone(),
            requested_qty: request.quantity,
            requested_quote_qty: request.quote_order_qty,
            executed_qty: Some(qty),
            cumulative_quote_qty: Some(qty * price),
            avg_price: None,
            // The venue's own clock, which is no bar's.
            transact_time_ms: Some(1_700_000_000_000 + number as i64),
            fills: Some(Vec::new()),
            raw: serde_json::json!({}),
        })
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

/// The prices a venue fills the four orders of `CLOSES` at: none of them
/// its bar's close, so that what a journal holds of an order is the
/// venue's.
const FILLS: [i64; 4] = [111, 114, 131, 124];

fn decimal(text: &str) -> Decimal {
    Decimal::from_str(text).expect("decimal")
}

/// Holds the journal of the strategy run live in a worker to the one of
/// the same strategy run live here, each on a store of its own, at a venue
/// of its own that fills alike.
async fn a_worker_strategy_trades_live_as_the_same_strategy_here<
    S: CandleStore + RunJournalStore,
>(
    here: &S,
    in_a_worker: &S,
) {
    let anchor = anchor_ms();
    let (ours, theirs) = (FillingVenue::at(&FILLS), FillingVenue::at(&FILLS));
    let reference = journal_of(here, "run-here", anchor, Answers::Here, Some(&ours)).await;
    // A run worth comparing with: both entries and both exits, sent to the
    // venue, an entry sized by its quote amount and an exit by the
    // quantity the entry left.
    assert_eq!(reference.summary, (6, 4, 2));
    assert_eq!(reference.execution_mode, ExecutionMode::Live);
    assert_eq!(reference.status, RunStatus::Stopped);
    assert_eq!(reference.position, format!("{:?}", PositionState::flat()));
    let hundred = Some(Decimal::from(100));
    assert_eq!(
        ours.asked(),
        [
            (Side::Buy, None, hundred),
            (Side::Sell, Some(decimal("0.900")), None),
            (Side::Buy, None, hundred),
            (Side::Sell, Some(decimal("0.763")), None),
        ]
    );
    // What it journaled is what the venue filled, at the venue's prices:
    // the newest trade first, as a store lists them.
    for (trade, filled) in reference.trades.iter().zip([
        "entry_price: 131, exit_price: 124, qty: 0.763",
        "entry_price: 111, exit_price: 114, qty: 0.900",
    ]) {
        assert!(trade.contains(filled), "{trade}");
    }

    let worker = journal_of(
        in_a_worker,
        "run-worker",
        anchor,
        Answers::InAWorker,
        Some(&theirs),
    )
    .await;
    assert_eq!(worker, reference);
    // The venue was sent the same orders, whoever decided on them.
    assert_eq!(theirs.asked(), ours.asked());
}

#[tokio::test]
async fn a_strategy_in_a_worker_trades_live_to_the_journal_the_same_strategy_leaves_here() {
    let (here, there) = (tempdir().expect("tempdir"), tempdir().expect("tempdir"));
    a_worker_strategy_trades_live_as_the_same_strategy_here(
        &sqlite_store(&here),
        &sqlite_store(&there),
    )
    .await;
}

/// How a strategy in a worker comes to fail, on the bar after its entry.
#[derive(Clone, Copy)]
enum Fails {
    /// Its callback fails, as a Python strategy that raises.
    Raises,
    /// Its worker exits in the middle of the callback.
    WorkerExits,
}

/// A live run whose strategy enters on one bar and fails on the next, `how`
/// says in which way, on any store; then the run resumed by a strategy
/// that no longer fails.
async fn a_live_run_whose_strategy_fails_holding_a_position<S: CandleStore + RunJournalStore>(
    store: &S,
    how: Fails,
) {
    let anchor = anchor_ms();
    let bar = |index: i64, close: i64| engine_bar(anchor + index * 60_000, Decimal::from(close));
    store
        .upsert_candles(&market(), &[bar(0, 100), bar(1, 100)])
        .expect("seed warmup");
    // An entry, the bar the strategy fails on, and the bar it would have
    // left on.
    let bars = [bar(2, 110), bar(3, 120), bar(4, 115)];
    let venue = FillingVenue::at(&[111, 116]);
    let source = ScriptedMarketData::new(vec![Vec::new(), bars[0..2].to_vec()]);
    let engine = LiveTradeEngine::new(&source, store, store, Some(signed(&venue)));
    let cfg = engine_config(ExecutionMode::Live, "run-fails");
    // Its fourth bar: the two of the warm-up, the entry's, and this one.
    let (params, said) = match how {
        Fails::Raises => (
            "long = [3]\nfail_at = 4\nmessage = \"ZeroDivisionError: division by zero\"\n",
            "the strategy failed: ZeroDivisionError: division by zero".to_string(),
        ),
        Fails::WorkerExits => (
            "long = [3]\nexit_at = 4\ncode = 7\n",
            format!(
                "the strategy's worker stopped while its strategy ran on_bar, at the bar that \
                 opened at {}: it exited with status 7",
                bars[1].open_time_ms
            ),
        ),
    };
    {
        let scratch = tempdir().expect("a scratch directory");
        let mut session = in_a_worker(scratch.path(), &Interrupts::new(), params);
        let _watched = Watchdog::over(session.pid());
        let error = engine
            .run_with_strategy(&cfg, &mut session)
            .await
            .expect_err("the strategy's failure");
        assert!(matches!(error, EngineError::Strategy(_)), "{error}");
        assert_eq!(error.to_string(), said);
    }

    // The venue was sent the entry and nothing since: no order of a
    // strategy that had failed, and no exit to flatten what the run holds.
    let entry = (Side::Buy, None, Some(Decimal::from(100)));
    assert_eq!(venue.asked(), [entry]);
    // The run is recorded as failed, in the failure's words, holding what
    // the venue filled, and the bar it failed on is left for a restart.
    let state = store
        .load_run_state("run-fails")
        .expect("load state")
        .expect("state");
    assert_eq!(state.status, RunStatus::Failed);
    assert_eq!(state.last_error.as_deref(), Some(said.as_str()));
    assert!(state.stopped_at_ms.is_some());
    assert_eq!(
        state.last_processed_open_time_ms,
        Some(bars[0].open_time_ms)
    );
    assert_eq!(
        state.position,
        PositionState {
            qty: decimal("0.900"),
            entry_price: Some(Decimal::from(111)),
            entry_time_ms: Some(1_700_000_000_001),
            entry_order_id: Some(VenueOrderId::new("1").expect("order id")),
        }
    );
    // The journal holds the one order the venue filled, and no trade: what
    // the venue was sent and what the run records are the same.
    let events = store.list_order_events("run-fails", 10).expect("events");
    assert_eq!(events.len(), 1);
    assert_eq!(
        (events[0].side, events[0].order_id.clone()),
        (Side::Buy, state.position.entry_order_id.clone())
    );
    assert!(
        store
            .list_closed_trades("run-fails", 10)
            .expect("trades")
            .is_empty()
    );

    // Resumed under what the run records of its strategy, by one that no
    // longer fails: the run takes the position up, hands the strategy the
    // bar it failed on, once, and sells on the bar after it, what the one
    // buy left and once.
    let replay = ScriptedMarketData::new(vec![Vec::new(), bars[1..3].to_vec()]);
    let resumed = LiveTradeEngine::new(&replay, store, store, Some(signed(&venue)));
    let summary = run_from(Answers::InAWorker, &resumed, &cfg, &[3, 4], &[5])
        .await
        .expect("the resumed run");
    assert_eq!(
        (
            summary.processed_bars,
            summary.submitted_orders,
            summary.closed_trades
        ),
        (2, 1, 1)
    );
    assert_eq!(
        venue.asked(),
        [entry, (Side::Sell, Some(decimal("0.900")), None)]
    );
    let state = store
        .load_run_state("run-fails")
        .expect("load state")
        .expect("state");
    assert_eq!((state.status, state.last_error), (RunStatus::Stopped, None));
    assert_eq!(state.position, PositionState::flat());
    let trades = store.list_closed_trades("run-fails", 10).expect("trades");
    assert_eq!(trades.len(), 1);
    assert_eq!(
        (trades[0].entry_price, trades[0].exit_price, trades[0].qty),
        (Decimal::from(111), Decimal::from(116), decimal("0.900"))
    );
}

#[tokio::test]
async fn a_strategy_that_fails_with_a_position_open_halts_its_live_run_and_holds_it() {
    let tempdir = tempdir().expect("tempdir");
    a_live_run_whose_strategy_fails_holding_a_position(&sqlite_store(&tempdir), Fails::Raises)
        .await;
}

#[tokio::test]
async fn a_worker_that_stops_with_a_position_open_halts_its_live_run_and_holds_it() {
    let tempdir = tempdir().expect("tempdir");
    a_live_run_whose_strategy_fails_holding_a_position(&sqlite_store(&tempdir), Fails::WorkerExits)
        .await;
}

// ── A run that waits its bars out ────────────────────────────────────
//
// A poll for bars that fails ends its run, unless the engine was told to
// wait its bars out (`LiveTradeEngine::waiting_out_bars`), as `trade run
// --data-source` tells it: a failure that passes by itself is then waited
// out, and the next poll asks for the same bars again, so each bar that
// closed meanwhile is decided on once. The waits are the engine's own, on
// a paused clock here.

/// One answer of [`FlakyBars`] to a request for klines.
enum Page {
    Bars(Vec<Candle>),
    Fails(ExchangeErrorKind),
}

/// Market data whose requests for klines are answered in turn as scripted,
/// and with an empty page once the script is spent, each kept by the open
/// time it asked from. An answer takes two milliseconds of the clock a run
/// reads, so that no two polls begin in the same one.
struct FlakyBars {
    pages: Mutex<VecDeque<Page>>,
    asked_from: Mutex<Vec<Option<TimestampMs>>>,
}

impl FlakyBars {
    fn new(pages: impl IntoIterator<Item = Page>) -> Self {
        Self {
            pages: Mutex::new(pages.into_iter().collect()),
            asked_from: Mutex::default(),
        }
    }

    /// How many pages of klines it was asked for.
    fn asked(&self) -> usize {
        self.asked_from.lock().expect("lock").len()
    }

    /// The open time each of its pages was asked from, in turn.
    fn asked_from(&self) -> Vec<Option<TimestampMs>> {
        self.asked_from.lock().expect("lock").clone()
    }
}

#[async_trait::async_trait]
impl MarketDataConnector for FlakyBars {
    async fn fetch_klines(&self, request: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
        self.asked_from
            .lock()
            .expect("lock")
            .push(request.start_time_ms);
        std::thread::sleep(Duration::from_millis(2));
        match self.pages.lock().expect("lock").pop_front() {
            Some(Page::Bars(bars)) => Ok(bars),
            Some(Page::Fails(kind)) => Err(ExchangeError::api(kind, None, "the bars are away")),
            None => Ok(Vec::new()),
        }
    }

    async fn fetch_symbol_rules(&self, _symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
        Ok(rules())
    }

    async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
        unreachable!("the trade engine never reads the server time")
    }
}

/// [`FlakyBars`] beside another writer of the run's store, as a sync of the
/// market that runs beside the run is: as the page of number `at` is asked
/// for, counted from 1, `stores` is in the store.
struct BesideAWriter<'a> {
    bars: FlakyBars,
    store: &'a SqliteStore,
    at: usize,
    stores: Candle,
}

#[async_trait::async_trait]
impl MarketDataConnector for BesideAWriter<'_> {
    async fn fetch_klines(&self, request: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
        if self.bars.asked() + 1 == self.at {
            self.store
                .upsert_candles(&market(), std::slice::from_ref(&self.stores))
                .expect("the other writer's bar");
        }
        self.bars.fetch_klines(request).await
    }

    async fn fetch_symbol_rules(&self, symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
        self.bars.fetch_symbol_rules(symbol).await
    }

    async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
        unreachable!("the trade engine never reads the server time")
    }
}

/// The failures that pass by themselves, one of each kind.
const PASSING: [ExchangeErrorKind; 4] = [
    ExchangeErrorKind::Transport,
    ExchangeErrorKind::Unavailable,
    ExchangeErrorKind::OutcomeUnknown,
    ExchangeErrorKind::RateLimited,
];

/// A store that holds the two bars of a run's warm-up, the two bars that
/// close after them, on which [`Watched`] enters and leaves, and a dry run
/// of `loops` polls, a millisecond apart.
fn two_bars_to_come(
    dir: &tempfile::TempDir,
    run_id: &str,
    loops: usize,
) -> (SqliteStore, [Candle; 2], LiveTradeConfig) {
    let (anchor, warmup, entry_bar) = timeline(Decimal::from(12_500));
    let exit_bar = engine_bar(anchor + 180_000, Decimal::from(13_000));
    let cfg = LiveTradeConfig {
        max_loops: Some(loops),
        ..engine_config(ExecutionMode::DryRun, run_id)
    };
    (seeded_store(dir, &warmup), [entry_bar, exit_bar], cfg)
}

/// The run `run_id` as `store` records it: its status and its failure.
fn recorded(store: &SqliteStore, run_id: &str) -> (RunStatus, Option<String>) {
    let state = store
        .load_run_state(run_id)
        .expect("load state")
        .expect("state");
    (state.status, state.last_error)
}

#[tokio::test(start_paused = true)]
async fn a_run_that_waits_its_bars_out_goes_on_through_polls_that_fail_and_decides_on_each_bar_once()
 {
    let tempdir = tempdir().expect("tempdir");
    let (store, [entry_bar, exit_bar], cfg) = two_bars_to_come(&tempdir, "run-waits", 5);
    // The bars the run starts on, then four polls that fail, each in
    // another of the ways that pass, and a fifth that reads both bars that
    // closed meanwhile.
    let source = FlakyBars::new(
        [Page::Bars(Vec::new())]
            .into_iter()
            .chain(PASSING.map(Page::Fails))
            .chain([Page::Bars(vec![entry_bar.clone(), exit_bar.clone()])]),
    );
    let engine = LiveTradeEngine::new(&source, &store, &store, None).waiting_out_bars();
    let mut strategy = Watched::new(&Interrupts::new(), None);

    let began = tokio::time::Instant::now();
    let summary = engine
        .run_with_strategy(&cfg, &mut strategy)
        .await
        .expect("a run that goes on");
    let waited = began.elapsed();

    // Each bar once, in turn: the two of the warm-up, and the two that
    // closed while the bars could not be read.
    let anchor = entry_bar.open_time_ms - 120_000;
    assert_eq!(
        strategy.asked,
        [
            "start".to_string(),
            format!("bar {anchor}"),
            format!("bar {}", anchor + 60_000),
            format!("bar {}", entry_bar.open_time_ms),
            format!("bar {}", exit_bar.open_time_ms),
            "finish".to_string()
        ]
    );
    assert_eq!(
        summary,
        LiveTradeSummary {
            run_id: "run-waits".to_string(),
            processed_bars: 2,
            submitted_orders: 2,
            closed_trades: 1,
            last_processed_open_time_ms: Some(exit_bar.open_time_ms),
        }
    );
    assert_eq!(recorded(&store, "run-waits"), (RunStatus::Stopped, None));
    // The bars it starts on, a page for each failed poll, the page with the
    // two bars and the empty one after it.
    assert_eq!(source.asked(), 7);
    // Every poll asked from the bar after the last one the run had decided
    // on, the newer of its warm-up's: no failed poll moved it on.
    assert_eq!(
        source.asked_from()[1..=5],
        [Some(entry_bar.open_time_ms); 5]
    );
    // A second after the first failure in a row and twice as long after
    // each one more, each wait cut to between half of that and all of it.
    assert!(
        (Duration::from_millis(7_500)..=Duration::from_secs(15)).contains(&waited),
        "waited {waited:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_poll_that_fails_decides_on_no_bar_another_writer_stored_past_the_one_it_did_not_bring() {
    let tempdir = tempdir().expect("tempdir");
    let (store, [entry_bar, exit_bar], cfg) = two_bars_to_come(&tempdir, "run-beside", 2);
    // The first poll fails, and another writer has stored the later of the
    // two bars by then: the store holds it, and not the one before it. The
    // second poll reads both.
    let source = BesideAWriter {
        bars: FlakyBars::new([
            Page::Bars(Vec::new()),
            Page::Fails(ExchangeErrorKind::Transport),
            Page::Bars(vec![entry_bar.clone(), exit_bar.clone()]),
        ]),
        store: &store,
        at: 2,
        stores: exit_bar.clone(),
    };
    let engine = LiveTradeEngine::new(&source, &store, &store, None).waiting_out_bars();
    let mut strategy = Watched::new(&Interrupts::new(), None);

    let summary = engine
        .run_with_strategy(&cfg, &mut strategy)
        .await
        .expect("a run that goes on");

    // Each bar once and in the order they opened: the later one was not
    // decided on while the one before it was missing.
    let anchor = entry_bar.open_time_ms - 120_000;
    assert_eq!(
        strategy.asked,
        [
            "start".to_string(),
            format!("bar {anchor}"),
            format!("bar {}", anchor + 60_000),
            format!("bar {}", entry_bar.open_time_ms),
            format!("bar {}", exit_bar.open_time_ms),
            "finish".to_string()
        ]
    );
    assert_eq!(
        (summary.processed_bars, summary.submitted_orders),
        (2, 2),
        "entered on the first and left on the second"
    );
    assert_eq!(
        summary.last_processed_open_time_ms,
        Some(exit_bar.open_time_ms)
    );
}

#[tokio::test(start_paused = true)]
async fn a_run_that_has_decided_on_no_bar_yet_asks_again_from_where_its_first_failed_poll_began() {
    let tempdir = tempdir().expect("tempdir");
    // A store with no bar of the market: nothing to warm up on, and so no
    // bar to ask on from.
    let store = sqlite_store(&tempdir);
    let (_anchor, _warmup, closed_meanwhile) = timeline(Decimal::from(12_500));
    let cfg = LiveTradeConfig {
        max_loops: Some(4),
        ..engine_config(ExecutionMode::DryRun, "run-no-bar")
    };
    // Nothing as the run starts and nothing at its first poll, then two
    // polls that fail, and a fourth that reads a bar.
    let source = FlakyBars::new([
        Page::Bars(Vec::new()),
        Page::Bars(Vec::new()),
        Page::Fails(ExchangeErrorKind::Transport),
        Page::Fails(ExchangeErrorKind::Unavailable),
        Page::Bars(vec![closed_meanwhile.clone()]),
    ]);
    let engine = LiveTradeEngine::new(&source, &store, &store, None).waiting_out_bars();

    let summary = run(&engine, &cfg, enters()).await.expect("a run");

    let asked_from = source.asked_from();
    let [_, first, failed, again, read] = asked_from[..5] else {
        panic!("five pages asked for: {asked_from:?}");
    };
    // With no bar to ask on from, a poll asks for the newest interval,
    // which moves with the clock for as long as its polls are answered.
    assert!(failed > first, "{asked_from:?}");
    // After a poll that failed, every poll asks from where that one began,
    // and so for whatever closed while the bars could not be read.
    assert_eq!((again, read), (failed, failed), "{asked_from:?}");
    assert_eq!(summary.processed_bars, 1);
    assert_eq!(
        summary.last_processed_open_time_ms,
        Some(closed_meanwhile.open_time_ms)
    );
}

#[tokio::test(start_paused = true)]
async fn a_wait_for_bars_is_never_shorter_than_the_poll_interval() {
    let tempdir = tempdir().expect("tempdir");
    let (store, _, cfg) = two_bars_to_come(&tempdir, "run-polls", 5);
    // Longer than any of the four waits the failures earn.
    let cfg = LiveTradeConfig {
        poll_interval: Duration::from_secs(10),
        ..cfg
    };
    let source = FlakyBars::new(
        [Page::Bars(Vec::new())]
            .into_iter()
            .chain(PASSING.map(Page::Fails)),
    );
    let engine = LiveTradeEngine::new(&source, &store, &store, None).waiting_out_bars();

    let began = tokio::time::Instant::now();
    run(&engine, &cfg, enters()).await.expect("a run");

    // Four polls that fail and one that reads nothing: four sleeps.
    assert_eq!(began.elapsed(), Duration::from_secs(40));
    assert_eq!(recorded(&store, "run-polls"), (RunStatus::Stopped, None));
}

#[tokio::test]
async fn a_poll_that_fails_fails_a_run_that_does_not_wait_its_bars_out() {
    for kind in PASSING {
        let tempdir = tempdir().expect("tempdir");
        let (store, _, cfg) = two_bars_to_come(&tempdir, "run-ends", 5);
        let source = FlakyBars::new([Page::Bars(Vec::new()), Page::Fails(kind)]);
        let engine = LiveTradeEngine::new(&source, &store, &store, None);

        let failure = run(&engine, &cfg, enters())
            .await
            .expect_err("a failed poll");

        assert!(
            matches!(&failure, EngineError::Exchange(error) if error.kind() == kind),
            "{kind}: {failure}"
        );
        assert_eq!(source.asked(), 2, "{kind}: the poll is not asked again");
        assert_eq!(
            recorded(&store, "run-ends"),
            (RunStatus::Failed, Some(failure.to_string())),
            "{kind}"
        );
    }
}

#[tokio::test]
async fn a_run_that_waits_its_bars_out_fails_on_a_poll_that_fails_in_a_way_that_does_not_pass() {
    for kind in [
        ExchangeErrorKind::InvalidResponse,
        ExchangeErrorKind::InvalidRequest,
        ExchangeErrorKind::Unauthorized,
        ExchangeErrorKind::UnknownSymbol,
        ExchangeErrorKind::Other,
    ] {
        let tempdir = tempdir().expect("tempdir");
        let (store, _, cfg) = two_bars_to_come(&tempdir, "run-refused", 5);
        let source = FlakyBars::new([Page::Bars(Vec::new()), Page::Fails(kind)]);
        let engine = LiveTradeEngine::new(&source, &store, &store, None).waiting_out_bars();

        let failure = run(&engine, &cfg, enters())
            .await
            .expect_err("a poll nothing mends");

        assert!(
            matches!(&failure, EngineError::Exchange(error) if error.kind() == kind),
            "{kind}: {failure}"
        );
        assert_eq!(source.asked(), 2, "{kind}: the poll is not asked again");
        assert_eq!(
            recorded(&store, "run-refused"),
            (RunStatus::Failed, Some(failure.to_string())),
            "{kind}"
        );
    }
}

#[tokio::test]
async fn a_run_that_waits_its_bars_out_fails_where_the_bars_it_starts_on_cannot_be_read() {
    let tempdir = tempdir().expect("tempdir");
    let (store, _, cfg) = two_bars_to_come(&tempdir, "run-start", 5);
    let source = FlakyBars::new([Page::Fails(ExchangeErrorKind::Transport)]);
    let engine = LiveTradeEngine::new(&source, &store, &store, None).waiting_out_bars();
    let mut strategy = Watched::new(&Interrupts::new(), None);

    let failure = engine
        .run_with_strategy(&cfg, &mut strategy)
        .await
        .expect_err("a run that cannot start");

    assert!(matches!(failure, EngineError::Exchange(_)), "{failure}");
    assert_eq!(strategy.asked, Vec::<String>::new(), "no strategy started");
    assert_eq!(source.asked(), 1);
    assert_eq!(
        recorded(&store, "run-start"),
        (RunStatus::Failed, Some(failure.to_string()))
    );
}

#[tokio::test]
async fn a_run_waiting_for_its_bars_stops_as_it_is_asked_and_is_recorded_as_stopped() {
    let tempdir = tempdir().expect("tempdir");
    let (store, _, cfg) = two_bars_to_come(&tempdir, "run-asked", 5);
    // An hour between two polls, which the run is not left to wait out.
    let cfg = LiveTradeConfig {
        poll_interval: AN_HOUR,
        max_loops: None,
        ..cfg
    };
    let source = FlakyBars::new([
        Page::Bars(Vec::new()),
        Page::Fails(ExchangeErrorKind::Transport),
    ]);
    let interrupts = Interrupts::new();
    let engine = LiveTradeEngine::new(&source, &store, &store, None)
        .with_interrupts(&interrupts)
        .waiting_out_bars();
    let mut strategy = Watched::new(&interrupts, None);

    let asking = async {
        // Once its first poll has failed, the run waits.
        while source.asked() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        interrupts.interrupt();
    };
    let (summary, ()) = tokio::join!(until_stopped(&engine, &cfg, &mut strategy), asking);

    let summary = summary.expect("a stopped run");
    assert_eq!(summary.processed_bars, 0);
    assert_eq!(strategy.asked.first().map(String::as_str), Some("start"));
    assert_eq!(strategy.asked.last().map(String::as_str), Some("finish"));
    assert_eq!(recorded(&store, "run-asked"), (RunStatus::Stopped, None));
    assert_eq!(source.asked(), 2, "no poll after the run was asked to stop");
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
    async fn a_strategy_the_engine_is_handed_is_asked_once_a_bar_and_its_answers_are_carried_out() {
        if let Some(fresh) = fresh() {
            a_handed_strategy_is_driven(&fresh.store).await;
        }
    }

    #[tokio::test]
    async fn a_strategy_in_a_worker_leaves_the_journal_the_same_strategy_leaves_in_process() {
        if let (Some(here), Some(there)) = (fresh(), fresh()) {
            a_worker_strategy_journals_as_the_same_strategy_here(&here.store, &there.store).await;
        }
    }

    #[tokio::test]
    async fn a_resumed_run_hands_its_strategy_each_bar_that_closed_while_it_was_stopped_once() {
        if let Some(fresh) = fresh() {
            a_resumed_run_sees_each_missed_bar_once(&fresh.store).await;
        }
    }

    #[tokio::test]
    async fn a_resumed_run_decides_on_a_missed_bar_from_the_bars_before_it_alone() {
        if let Some(fresh) = fresh() {
            a_resumed_run_decides_from_the_bars_before(&fresh.store).await;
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
            an_order_filled_as_the_store_fails(&fresh.store, Answers::Here, move || {
                Box::new(super::faults::Unreachable::on(&url))
            })
            .await;
        }
    }

    #[tokio::test]
    async fn a_live_order_of_a_strategy_in_a_worker_filled_as_the_database_fails_is_sent_once() {
        if let Some(fresh) = fresh() {
            let url = fresh.database.url.clone();
            an_order_filled_as_the_store_fails(&fresh.store, Answers::InAWorker, move || {
                Box::new(super::faults::Unreachable::on(&url))
            })
            .await;
        }
    }

    #[tokio::test]
    async fn a_strategy_in_a_worker_trades_live_to_the_journal_the_same_strategy_leaves_here() {
        if let (Some(here), Some(there)) = (fresh(), fresh()) {
            a_worker_strategy_trades_live_as_the_same_strategy_here(&here.store, &there.store)
                .await;
        }
    }

    #[tokio::test]
    async fn a_strategy_that_fails_with_a_position_open_halts_its_live_run_and_holds_it() {
        if let Some(fresh) = fresh() {
            a_live_run_whose_strategy_fails_holding_a_position(&fresh.store, Fails::Raises).await;
        }
    }

    #[tokio::test]
    async fn a_worker_that_stops_with_a_position_open_halts_its_live_run_and_holds_it() {
        if let Some(fresh) = fresh() {
            a_live_run_whose_strategy_fails_holding_a_position(&fresh.store, Fails::WorkerExits)
                .await;
        }
    }
}

// A lost answer (QUA-367). The entry's request ends with no answer, and
// the order it carried reached the books all the same: the engine looks
// it up by the client ID it sent, finds it, and records it as filled,
// having sent it once.

/// A venue whose every order request ends with no answer, and whose
/// queries find `fill`, whatever they ask for.
struct LostAnswerVenue {
    submitted: Mutex<Vec<MarketOrderRequest>>,
    queried: Mutex<Vec<OrderQueryRequest>>,
    /// What each lookup finds, in turn; the last is found from then on.
    found: Mutex<VecDeque<ExchangeOrder>>,
    /// What each read of the account's trades, which a lookup's order
    /// carries none of, answers in turn, the last from then on: `None`
    /// where the read fails.
    trades: Mutex<VecDeque<Option<Vec<AccountTrade>>>>,
    trade_reads: Mutex<usize>,
}

impl LostAnswerVenue {
    fn finding(found: Vec<ExchangeOrder>, trades: Vec<AccountTrade>) -> Self {
        Self::reading(found, vec![Some(trades)])
    }

    fn reading(found: Vec<ExchangeOrder>, trades: Vec<Option<Vec<AccountTrade>>>) -> Self {
        Self {
            submitted: Mutex::new(Vec::new()),
            queried: Mutex::new(Vec::new()),
            found: Mutex::new(found.into()),
            trades: Mutex::new(trades.into()),
            trade_reads: Mutex::new(0),
        }
    }
}

#[async_trait::async_trait]
impl AccountConnector for LostAnswerVenue {
    async fn account_balances(&self) -> Result<Vec<AssetBalance>, ExchangeError> {
        unreachable!("live entries size by quote_order_qty and never read balances")
    }

    async fn recent_trades(
        &self,
        _symbol: &Symbol,
        _limit: usize,
    ) -> Result<Vec<AccountTrade>, ExchangeError> {
        *self.trade_reads.lock().expect("lock") += 1;
        let mut trades = self.trades.lock().expect("lock");
        let read = if trades.len() > 1 {
            trades.pop_front()
        } else {
            trades.front().cloned()
        };
        read.expect("a scripted read").ok_or_else(|| {
            ExchangeError::api(
                ExchangeErrorKind::Unavailable,
                None,
                "the trades are out of reach",
            )
        })
    }
}

/// A trade of the entry's order `order_id` on `poll_bar`'s market, which
/// paid `fee` in the base asset.
fn entry_trade(poll_bar: &Candle, id: &str, order_id: &str, qty: &str, fee: &str) -> AccountTrade {
    AccountTrade {
        symbol: Symbol::new("BTCUSDT").expect("symbol"),
        trade_id: VenueTradeId::new(id).expect("trade id"),
        order_id: VenueOrderId::new(order_id).expect("order id"),
        side: Side::Buy,
        price: Decimal::from(12_600),
        qty: Decimal::from_str(qty).expect("decimal"),
        quote_qty: Decimal::from(44),
        commission: Decimal::from_str(fee).expect("decimal"),
        commission_asset: Some("BTC".to_string()),
        time_ms: poll_bar.close_time_ms + 1,
    }
}

#[async_trait::async_trait]
impl TradingConnector for LostAnswerVenue {
    // Asked as a run starts, which its journal is compared with (QUA-364).
    async fn open_orders(
        &self,
        _symbol: Option<&Symbol>,
    ) -> Result<Vec<ExchangeOrder>, ExchangeError> {
        Ok(Vec::new())
    }

    async fn submit_market_order(
        &self,
        request: &MarketOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        self.submitted.lock().expect("lock").push(request.clone());
        Err(ExchangeError::api(
            ExchangeErrorKind::OutcomeUnknown,
            None,
            "the request timed out",
        ))
    }

    async fn cancel_order(
        &self,
        _request: &CancelOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        unreachable!("the trade engine never cancels")
    }

    async fn query_order(
        &self,
        request: &OrderQueryRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        self.queried.lock().expect("lock").push(request.clone());
        let mut found = self.found.lock().expect("lock");
        let order = if found.len() > 1 {
            found.pop_front()
        } else {
            found.front().cloned()
        };
        Ok(order.expect("an order to find"))
    }
}

#[tokio::test]
async fn a_live_entry_whose_answer_is_lost_is_found_by_its_client_id_and_never_sent_again() {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    let venue = LostAnswerVenue::finding(vec![live_fill(&poll_bar)], Vec::new());

    let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)));
    let summary = run(
        &engine,
        &engine_config(ExecutionMode::Live, "run-lost-answer"),
        enters(),
    )
    .await
    .expect("live run");
    assert_eq!(summary.submitted_orders, 1);

    // The ID is the run's, the entry's and the decided bar's: the same
    // decision asks for the same order.
    let expected = SpotClientOrderId::new(
        SpotOrderLeg::Entry,
        "run-lost-answer",
        poll_bar.open_time_ms.unsigned_abs(),
    );
    let submitted = venue.submitted.lock().expect("lock");
    assert_eq!(submitted.len(), 1, "the order is sent once");
    assert_eq!(
        submitted[0].new_client_order_id.as_deref(),
        Some(expected.as_str())
    );
    drop(submitted);
    let queried = venue.queried.lock().expect("lock");
    assert_eq!(queried.len(), 1, "found by the first lookup");
    assert_eq!(
        queried[0].client_order_id.as_deref(),
        Some(expected.as_str())
    );
    assert_eq!(queried[0].order_id, None);
    drop(queried);

    let state = store
        .load_run_state("run-lost-answer")
        .expect("load state")
        .expect("state");
    assert_eq!(
        state.position.qty,
        Decimal::from_str("0.007").expect("decimal")
    );
    assert_eq!(
        state.position.entry_order_id,
        Some(VenueOrderId::new("42").expect("order id"))
    );
    let events = store
        .list_order_events("run-lost-answer", 10)
        .expect("events");
    assert_eq!(events.len(), 1);
}

// The entry's answer is lost. The lookup finds the order NEW, which a
// market order passes through, then FILLED without its fills: the run
// waits for the final status, reads the order's fills from the account's
// trades, and nets the fee paid in the base asset off the position.
#[tokio::test(start_paused = true)]
async fn a_live_entry_whose_answer_is_lost_waits_until_final_and_nets_its_base_asset_fee() {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    let pending = ExchangeOrder {
        status: OrderStatus::New,
        executed_qty: Some(Decimal::ZERO),
        cumulative_quote_qty: Some(Decimal::ZERO),
        fills: None,
        ..live_fill(&poll_bar)
    };
    let filled = ExchangeOrder {
        fills: None,
        ..live_fill(&poll_bar)
    };
    let trade = |id: &str, order_id: &str, qty: &str, fee: &str| {
        entry_trade(&poll_bar, id, order_id, qty, fee)
    };
    let venue = LostAnswerVenue::finding(
        vec![pending, filled],
        vec![
            trade("1", "41", "0.5", "0.0005"),
            trade("2", "42", "0.003", "0.000003"),
            trade("3", "42", "0.004", "0.000004"),
        ],
    );

    let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)));
    run(
        &engine,
        &engine_config(ExecutionMode::Live, "run-lost-pending"),
        enters(),
    )
    .await
    .expect("live run");

    assert_eq!(venue.submitted.lock().expect("lock").len(), 1, "sent once");
    assert_eq!(
        venue.queried.lock().expect("lock").len(),
        2,
        "looked up until final"
    );
    let state = store
        .load_run_state("run-lost-pending")
        .expect("load state")
        .expect("state");
    assert_eq!(
        state.position.qty,
        Decimal::from_str("0.006993").expect("decimal"),
        "0.007 bought, less 0.000007 paid in BTC"
    );
}

// The entry's answer is lost, and its order is still NEW when the lookups
// end: the run fails naming the order and its status, records no position,
// and never sends the order again.
#[tokio::test(start_paused = true)]
async fn a_live_entry_not_final_when_its_lookups_end_fails_naming_it_and_is_never_sent_again() {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    let pending = ExchangeOrder {
        status: OrderStatus::New,
        executed_qty: Some(Decimal::ZERO),
        cumulative_quote_qty: Some(Decimal::ZERO),
        fills: None,
        ..live_fill(&poll_bar)
    };
    let venue = LostAnswerVenue::finding(vec![pending], Vec::new());

    let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)));
    let error = run(
        &engine,
        &engine_config(ExecutionMode::Live, "run-lost-unfinished"),
        enters(),
    )
    .await
    .expect_err("an order never final");

    let expected = SpotClientOrderId::new(
        SpotOrderLeg::Entry,
        "run-lost-unfinished",
        poll_bar.open_time_ms.unsigned_abs(),
    );
    assert!(
        error.to_string().contains(&format!(
            "order {} on BTCUSDT was still NEW 30 s after it; nothing was sent again",
            expected.as_str()
        )),
        "{error}"
    );
    assert_eq!(venue.submitted.lock().expect("lock").len(), 1, "sent once");
    assert_eq!(
        venue.queried.lock().expect("lock").len(),
        16,
        "a lookup every 2 s, from the request to 30 s after it"
    );
    let state = store
        .load_run_state("run-lost-unfinished")
        .expect("load state")
        .expect("state");
    assert_eq!(
        (state.status, state.position),
        (RunStatus::Failed, PositionState::flat())
    );
}

// The entry's answer is lost, and the account's trades list only part of
// its fills at first: the run reads them again until they add up to what
// the order executed, and nets the fee paid in the base asset.
#[tokio::test(start_paused = true)]
async fn a_live_entry_whose_trades_add_up_on_a_later_read_nets_its_base_asset_fee() {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    let filled = ExchangeOrder {
        fills: None,
        ..live_fill(&poll_bar)
    };
    let first = entry_trade(&poll_bar, "2", "42", "0.003", "0.000003");
    let second = entry_trade(&poll_bar, "3", "42", "0.004", "0.000004");
    let venue = LostAnswerVenue::reading(
        vec![filled],
        vec![Some(vec![first.clone()]), Some(vec![first, second])],
    );

    let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)));
    run(
        &engine,
        &engine_config(ExecutionMode::Live, "run-lost-late-trades"),
        enters(),
    )
    .await
    .expect("live run");

    assert_eq!(*venue.trade_reads.lock().expect("lock"), 2);
    let state = store
        .load_run_state("run-lost-late-trades")
        .expect("load state")
        .expect("state");
    assert_eq!(
        state.position.qty,
        Decimal::from_str("0.006993").expect("decimal")
    );
}

// The entry's answer is lost, and the account's trades cannot be read: the
// buy executed, so the position records its gross quantity, and the run
// stops rather than trade on a quantity a fee may not have come off.
#[tokio::test(start_paused = true)]
async fn a_live_entry_whose_fills_cannot_be_read_records_its_gross_quantity_and_stops_the_run() {
    let (_anchor, warmup, poll_bar) = timeline(Decimal::from(12_500));
    let tempdir = tempdir().expect("tempdir");
    let store = seeded_store(&tempdir, &warmup);
    let source = ScriptedMarketData::new(vec![Vec::new(), vec![poll_bar.clone()]]);
    let filled = ExchangeOrder {
        fills: None,
        ..live_fill(&poll_bar)
    };
    let venue = LostAnswerVenue::reading(vec![filled], vec![None]);

    let engine = LiveTradeEngine::new(&source, &store, &store, Some(signed(&venue)));
    let error = run(
        &engine,
        &engine_config(ExecutionMode::Live, "run-lost-fills"),
        enters(),
    )
    .await
    .expect_err("fills never read");

    assert_eq!(
        error.to_string(),
        "invalid state: the fills of entry order 42, which executed 0.007 BTC, could not be \
         read, so the position records all 0.007, though a fee paid in BTC would have come off \
         it: the run stops before it trades on that; see what the order paid with `monitor \
         trades --symbol BTCUSDT`"
    );
    assert_eq!(venue.submitted.lock().expect("lock").len(), 1, "sent once");
    assert_eq!(*venue.trade_reads.lock().expect("lock"), 3);
    let state = store
        .load_run_state("run-lost-fills")
        .expect("load state")
        .expect("state");
    assert_eq!(state.status, RunStatus::Failed);
    assert_eq!(
        state.position.qty,
        Decimal::from_str("0.007").expect("decimal")
    );
    assert_eq!(
        state.position.entry_order_id,
        Some(VenueOrderId::new("42").expect("order id"))
    );
    assert_eq!(
        store
            .list_order_events("run-lost-fills", 10)
            .expect("events")
            .len(),
        1
    );
}
