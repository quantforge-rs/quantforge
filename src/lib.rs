#![forbid(unsafe_code)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links, rustdoc::private_intra_doc_links)]
//! Deterministic market-data ingestion, backtesting, and controlled live
//! trading for spot crypto markets.
//!
//! The `quantforge` binary in this package is a CLI over the types below and
//! reaches them through this crate root, exactly as an external caller does.
//!
//! # Module tree
//!
//! Ten modules. Six of them layer innermost first: [`model`] names the
//! domain, [`ports`] names the seams over it, [`exchange`] and [`storage`]
//! are the adapters behind those seams, [`sdk`] is the boundary a strategy
//! is written against, and [`engine`] drives all of them. [`automation`]
//! sits beside the engines, over the model and the ports, and runs no
//! strategy: it is where execution on external signals is built.
//! [`protocol`] stands apart: it is the wire format between QuantForge
//! instances, and it uses nothing else in the crate, so that it can become
//! a crate of its own. [`server`] answers other instances in that format,
//! reading the store through the ports, and [`net`] asks them as a client.
//!
//! - [`model`] — market identity with its venues and product lines, the
//!   candle grid and its validation, the columnar [`CandleBatch`], the
//!   candle segments a store hands out, exchange orders and the
//!   exchange-agnostic requests behind them, bot-run state, and the
//!   timestamp and decimal helpers, including the decimal ↔ float64
//!   conversions; execution identity, units and refusals; and the futures
//!   contract of ADR 0002 in [`model::futures`], with the
//!   [risk sizing](https://github.com/quantforge-rs/quantforge/blob/main/docs/risk-sizing.md)
//!   that turns an entry's risk budget and stop into a quantity.
//! - [`ports`] — [`MarketDataConnector`], [`TradingConnector`] and
//!   [`AccountConnector`] are what an exchange adapter provides, described by
//!   [`ExchangeCapabilities`]; [`CandleStore`], [`RunJournalStore`] and
//!   [`SegmentStore`] are what a persistence backend provides, with
//!   [`JobStore`] for a server's jobs and [`PolicyStore`] for automation
//!   profiles and their policies; plus their error types. The futures
//!   connector ports, split by capability, are in [`ports::futures`], and
//!   [`ports::Clock`] is the injected time source.
//! - [`exchange`] — the connector registry, which names each exchange
//!   ([`exchange::lookup`]) and builds its connectors
//!   ([`exchange::connect`]), and one adapter namespace per exchange;
//!   [`exchange::binance`] is the only one today, and nothing outside this
//!   module names it. [`exchange::conformance`] writes down what every
//!   adapter must do, as checks each one passes. A venue's futures are
//!   reached through an [`exchange::FuturesGateway`] instead, which is told
//!   an environment, never a URL, gives a line's candles behind the market
//!   data port ([`exchange::FuturesMarketData`]), and opens an automation
//!   profile's route once its credentials are proved to open the profile's
//!   account.
//! - [`storage`] — persistence adapters, one namespace per backend,
//!   [`storage::sqlite`] and `storage::postgres`; and [`storage::segments`], the
//!   format every backend packs a market's closed candles into, window by
//!   window, as immutable segments named by their hash.
//! - [`sdk`] — the [`Strategy`] contract and the indicator math a strategy
//!   is built from. No strategy ships with the crate: the CLI runs the ones
//!   its users write in Python.
//! - [`engine`] — the drivers: [`engine::backtest`], [`engine::data_sync`]
//!   and [`engine::live`].
//! - [`automation`] — automation on external signals (ADR 0002). Its first
//!   part is [`automation::PolicyService`]: each futures profile's defaults,
//!   per-asset settings and capital, kept revision by revision through
//!   [`PolicyStore`], checked against the venue's own instrument list, and
//!   handed to an entry as the policy it is admitted under. The
//!   [policy contract](https://github.com/quantforge-rs/quantforge/blob/main/docs/automation-policy.md)
//!   is what a command or an executor is written against. Its second part
//!   is [`automation::SignalService`], which resolves a TradingView alert's
//!   signal for the profile its webhook URL selected: whose it is, how old,
//!   which instrument its ticker names, and, for an entry, that policy. The
//!   [signal contract](https://github.com/quantforge-rs/quantforge/blob/main/docs/signal-payload.md)
//!   is what an alert is written against.
//! - [`protocol`] — the versioned wire types of remote backtest jobs,
//!   candle segments, and the live bar stream, the strategy bundle a job
//!   runs, and the strict payload of a TradingView alert
//!   ([`protocol::signal`]); its documentation is the wire specification.
//! - [`server`] — the HTTP server that `quantforge serve run` hosts: its
//!   routes, the history they serve from the selected store, and how it
//!   stops ([`server::serve`]); what it counts, and the listener a scrape
//!   reads that on ([`server::Metrics`], [`server::serve_metrics`]); the
//!   worker processes that run a strategy
//!   bundle ([`server::WorkerPool`]), one of which `quantforge backtest`
//!   starts for a run of its own, and the worker that answers for a
//!   strategy alone, one callback at a time ([`server::StrategySession`]),
//!   which `quantforge trade run` hands the live engine; and
//!   [`server::read_signal`], which reads an alert's body into the model's
//!   signal.
//! - [`net`] — the client of a server's routes ([`net::client::RemoteClient`]),
//!   which `quantforge backtest --remote` runs a bundle through; and a
//!   server's bars behind [`MarketDataConnector`]
//!   ([`net::source::RemoteMarketDataSource`]), which an engine is handed in
//!   an exchange connector's place to read another instance's bars: a sync
//!   catches up over the server's history and tails its stream, and a run
//!   polls that history. `quantforge data sync --data-source` and
//!   `quantforge trade run --data-source` build one.
//!
//! # The command tree it answers to
//!
//! The mirror is real but partial. Six commands are a shell over one
//! library entry point each:
//!
//! | Command | Entry point |
//! | --- | --- |
//! | `quantforge data sync` | [`DataSyncEngine`] |
//! | `quantforge data validate` | [`validate_candles`] |
//! | `quantforge backtest` | [`server::WorkerPool`], whose worker runs the strategy in [`BacktestEngine`] |
//! | `quantforge backtest --remote` | [`net::client::RemoteClient`] |
//! | `quantforge trade run` | [`LiveTradeEngine`], which drives a [`server::StrategySession`] |
//! | `quantforge serve run` | [`server::serve`], and [`server::serve_metrics`] with `--metrics-listen` |
//!
//! `trade close` and the six `monitor` subcommands have no engine behind
//! them: they drive the connectors and [`RunJournalStore`] directly, so that
//! orchestration lives in the binary. The global `--storage` and its
//! settings resolve to [`StorageSettings`], and [`StoreFactory`] opens the
//! store they name as an [`AnyStore`] ([`SqliteStore`] at `--db` unless
//! PostgreSQL is selected), or, for a host that only reads its candles, as a
//! [`CandleReader`], which no command holds; `--exchange` selects an
//! exchange by its registry
//! name ([`exchange::lookup`]), and `--base-url` with the credentials builds its
//! connectors through [`exchange::connect`]; `--log-level` has no
//! counterpart here, because this crate emits `tracing` events and the binary
//! installs the subscriber.
//!
//! [`model`], [`ports`] and [`sdk`] answer to no single command — every
//! command crosses them.
//!
//! # What is public API
//!
//! This root is the front door: every type an external caller needs is
//! re-exported below, grouped by the module that defines it. The module
//! paths are supported too, and are how the tree above is read —
//! `quantforge::Candle` and `quantforge::model::Candle` are one type.
//!
//! A name is public here for one of seven reasons:
//!
//! - the binary or the integration tests name it, and both consume this
//!   crate externally, so `pub(crate)` is not available for it;
//! - it is reachable through a public signature or field of something in
//!   the first group — [`Fill`] through [`ExchangeOrder`], [`ModelError`]
//!   through [`Symbol::new`], [`ValidationReport`] through
//!   [`validate_candles`];
//! - it is the strategy boundary, published for authors outside this
//!   repository: [`Strategy`], [`StrategyContext`], [`TargetPosition`],
//!   [`StrategyError`], [`Indicator`] and [`Sma`] are what a strategy is
//!   written with, though the CLI names none of them, and are kept
//!   reachable on purpose;
//! - it is the Python interchange, which the
//!   [Python package](https://github.com/quantforge-rs/quantforge/blob/main/docs/python-package.md)
//!   binds: [`CandleBatch`], [`CandleColumns`], [`decimal_to_f64`] and
//!   [`decimal_from_f64`], which follow the
//!   [decimal and float64 policy](https://github.com/quantforge-rs/quantforge/blob/main/docs/decimal-float-policy.md);
//!   [`ENGINE_VERSION`], the engine the package says it was built with; and
//!   [`CandleReader`], the store a host that only reads candles opens, which
//!   is the package's
//!   [candle reader](https://github.com/quantforge-rs/quantforge/blob/main/docs/python-reader.md);
//! - it is the conformance suite, published for adapters written outside
//!   this repository: [`exchange::conformance`] runs against any connector
//!   factory, not only the registered ones;
//! - it is the wire protocol, published for clients and servers written
//!   outside this repository: [`protocol`] is used through its module, and
//!   in the crate only [`server`] and [`net`] name it; [`net::client`], its
//!   client, and [`net::source`], a server's bars as a connector, are used
//!   through their modules too;
//! - it is the futures contract, published ahead of the commands that will
//!   use it: [`model::futures`], [`model::execution`] and [`ports::futures`]
//!   are used through their modules, as are the gateway to a venue's futures
//!   in [`exchange`], which implements the first of those ports, and
//!   [`automation`], the first part of the crate that drives them, whose
//!   ledger only `monitor replace-order` reaches yet, for a Spot
//!   replacement. [`Venue`] and [`Category`] are re-exported here because
//!   [`ExchangeId`]'s methods return them.
//!
//! Everything else is internal and moves without notice: the Binance wire
//! DTOs, request signing and HTTP transport behind
//! [`exchange::binance::BinanceSpotClient`], which stays reachable under its
//! module for code that drives the adapter directly; the SQLite schema and row
//! decoders; and the live engine's poll loop, order execution and run-state
//! handling.
//!
#![doc = include_str!("../README.md")]

// Declared alphabetically: rustfmt re-sorts a contiguous run of module
// declarations, and rustdoc sorts the module list it renders. The layer
// order is the one the crate docs above state and the re-exports below use.
pub mod automation;
pub mod engine;
pub mod exchange;
pub mod model;
pub mod net;
pub mod ports;
pub mod protocol;
pub mod sdk;
pub mod server;
pub mod storage;

/// Domain vocabulary. Every layer speaks it, and every command parses its
/// arguments into these types before anything else runs. Two exceptions to
/// the grouping: `TargetPosition` is defined here but belongs to the `sdk`
/// contract, as the value `Strategy::on_bar` returns; and `CandleBatch`,
/// `CandleColumns`, `decimal_to_f64` and `decimal_from_f64` are the Python
/// interchange, which no command uses yet.
pub use model::{
    AccountEvent, AccountEventKind, AccountFeed, AccountRecord, AccountTrade, Asset, AssetBalance,
    BotRunState, BundleHash, CancelOrderRequest, CancelReplaceRequest, Candle, CandleBatch,
    CandleColumns, Category, ClosedTrade, ControlEvent, Drift, DriftAction, DriftClass, DriftOrder,
    DurabilityReport, DurabilitySetting, Environment, ExchangeId, ExchangeOrder, ExecutionMode,
    Fill, IdentitySource, InputsIdentity, InstrumentId, Interval, JobId, JobOutcome, JobPhase,
    JobRecord, KeyFingerprint, KlineRequest, LegacyRun, LimitOrderRequest, MarketCoverage,
    MarketId, MarketOrderRequest, ModelError, NewJob, NewProvenance, OrderIdentity, OrderLifecycle,
    OrderQueryRequest, OrderRejection, OrderReport, OrderScope, OrderStatus, OrderSubject,
    OrderTransition, OrderUpdate, PackedSegment, PositionState, ProvenanceRecord, Reconciliation,
    ReconciliationTrigger, ResultHash, RuleBreach, RunIdentity, RunStatus, RunStrategy,
    SchemaMigration, SegmentHash, SegmentPlan, SegmentRef, SegmentRefresh, SegmentTip, Shortfall,
    Side, SpotClientOrderId, SpotOrderLeg, StoreActivation, StoreId, StoreIdentity, StoredResult,
    Symbol, SymbolRule, SymbolRules, TargetPosition, TimeInForce, TimestampMs, TopOfBook,
    TransferRecord, TransferState, TransitionSource, UserDataEvent, ValidationIssue,
    ValidationReport, Venue, VenueAccountId, VenueOrderId, VenueTradeId, decimal_from_f64,
    decimal_to_f64, describe_account, describe_environment, ms_to_rfc3339, now_utc_ms,
    parse_rfc3339_to_ms, round_down_to_step, validate_candles,
};

/// The seams. An out-of-tree exchange or storage backend implements the
/// traits here: an exchange its connectors, a store its storage ports, the
/// job store's and the policy store's among them, and a transfer's when it
/// copies; the engines, the automation and the server are written against
/// them and never against an adapter. `ExchangeCapabilities` describes what an exchange supports,
/// `SignedConnectors` pairs the two connectors that need credentials, and
/// `ExchangeError` and `StorageError` are the two failure channels they
/// report through, with `ExchangeErrorKind` classifying an exchange's
/// failures in terms every exchange shares. A futures adapter implements
/// the ports in `ports::futures` instead, and reports through the same
/// `ExchangeError`. An adapter that carries closed bars elsewhere implements
/// `Publisher`: an ingester hands it each bar the store has, as a
/// `CommittedBar` with its `Arrival`, and logs the `PublishError` of one it
/// could not hand on. A layer that decides who may ask a server for what
/// implements `AccessPolicy`: the server asks it with an `Access` and
/// answers its `AccessDenied`, and `AllowAll` and `StaticToken` are the two
/// the crate has.
pub use ports::{
    Access, AccessDenied, AccessPolicy, AccountConnector, AllowAll, Arrival, CancelReplaceOutcome,
    CandleQuery, CandleStore, CommittedBar, ExchangeCapabilities, ExchangeConnector, ExchangeError,
    ExchangeErrorKind, ExecutionStore, InvalidAccessToken, JobKind, JobStore, KlinePages,
    KlineStream, Lookup, MarketDataCapabilities, MarketDataConnector, OrderCapabilities,
    PolicyStore, PublishError, Publisher, ReplaceLeg, RunJournalStore, SegmentStore,
    SignedConnectors, StaticToken, StorageError, StorageErrorKind, StoreControl,
    StreamCapabilities, StreamEnd, SystemClock, TradingConnector, TransferBegun, TransferSnapshot,
    TransferSource, TransferTarget, UserDataStream, UserDataUpdate, submit_once,
    submit_once_reported,
};

/// What building an exchange's connectors takes and returns. The registry
/// itself — `exchange::lookup`, `exchange::name`, `exchange::registered`,
/// `exchange::default_base_url`, `exchange::DEFAULT_EXCHANGE`,
/// `exchange::connect`, and `exchange::factory` — is used through its
/// module, and so are `exchange::FuturesGateway` and what it gives, such as
/// `exchange::FuturesMarketData`, by the commands too; the adapters stay
/// behind both.
pub use exchange::{ApiCredentials, ConnectorConfig, ExchangeConnectors};

/// The persistence adapter, named for the same reason. The schema and the
/// row decoders behind it stay private.
pub use storage::SqliteStore;

/// How a host picks a storage backend and opens it: the settings it
/// resolves from what its flags and variables held, and the factory that
/// opens the store they describe behind every storage port, or, for a host
/// that only reads its candles, as a `CandleReader`.
pub use storage::AnyStore;
pub use storage::CandleReader;
pub use storage::factory::{StoreFactory, StoreOpenError};
pub use storage::settings::{
    ConnectionString, DEFAULT_ROUTE_BUDGET, Durability, StorageBackend, StorageConfigError,
    StorageLimits, StorageRequest, StorageSettings, StoreOwner, Supplied,
};

/// The strategy boundary, published for strategy authors outside this
/// repository: the engines take any `Strategy`, and the CLI hands them one
/// that answers from a worker process. No strategy ships with the crate, so
/// the indicators have no in-repo caller by design.
pub use sdk::{Indicator, Sma, Strategy, StrategyContext, StrategyError};

/// The drivers the CLI subcommands wrap: a config in, a summary out, with
/// `EngineError` folding the strategy, exchange and storage failures into
/// one channel. `ENGINE_VERSION` is the version of the build they belong to,
/// and `Interrupts` is how their caller asks a run to stop.
pub use engine::ENGINE_VERSION;
pub use engine::EngineError;
pub use engine::Interrupts;
pub use engine::backtest::{BacktestConfig, BacktestEngine, BacktestResult, EquityPoint};
pub use engine::data_sync::{DataSyncConfig, DataSyncEngine, DataSyncSummary, SyncTransport};
pub use engine::live::{
    AccountView, FillJournal, LiveTradeConfig, LiveTradeEngine, LiveTradeSummary, OrderJournal,
    Reconciler,
};
pub use engine::transfer::{
    CopyStart, DEFAULT_BATCH_ROWS, Difference, DifferenceKind, Digest, ScopeReport, TableCopy,
    TransferConfig, TransferEngine, TransferSummary, VerifyReport,
};
