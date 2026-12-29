//! Normalized domain types shared by every layer: market identity with its
//! venues, product families and product lines, the candle grid and its
//! validation, the columnar candle batch, the candle segments a store packs,
//! exchange orders, the exchange-agnostic requests that produce them and
//! the client IDs a Spot order is sent and looked up by, bot-run state, what
//! an exchange pushes of an account and a run keeps of it, what comparing a
//! run's journal with its exchange found, and the timestamp and decimal
//! helpers they are built from, including the decimal ↔ float64
//! conversions. Execution identity,
//! units and refusals are shared too; the futures contract of ADR 0002
//! lives in [`futures`], and the records an execution store keeps of it,
//! with the unit every write to one is made in, in [`execution`].

pub mod account;
pub mod book;
pub mod candle;
pub mod candle_batch;
pub mod client_order_id;
pub mod decimal;
pub mod durability;
mod exact;
pub mod execution;
pub mod futures;
pub mod identity;
pub mod interval;
pub mod job;
pub mod market;
pub mod money;
pub mod order;
pub mod provenance;
pub mod reconciliation;
pub mod refusal;
pub mod request;
pub mod rules;
pub mod run;
pub mod segment;
pub mod store;
pub mod timestamp;
pub mod transfer;
pub mod units;
pub mod user_data;

use thiserror::Error;

pub use account::{AccountRef, IssuedAccountId, KeyFingerprint, VenueAccountId};
pub use book::TopOfBook;
pub use candle::{Candle, MarketCoverage, ValidationIssue, ValidationReport, validate_candles};
pub use candle_batch::{CandleBatch, CandleColumns};
pub use client_order_id::{SpotClientOrderId, SpotOrderLeg};
pub use decimal::{decimal_from_f64, decimal_to_f64, round_down_to_step};
pub use durability::{DurabilityReport, DurabilitySetting};
pub use identity::{
    Environment, InstrumentId, OperationId, VenueAlgoId, VenueOrderId, VenueTradeId,
};
pub use interval::Interval;
pub use job::{
    BundleHash, JobId, JobOutcome, JobPhase, JobRecord, NewJob, ResultHash, StoredResult,
};
pub use market::{Category, ExchangeId, MarketId, Symbol, Venue};
pub use money::{Asset, Money};
pub use order::lifecycle::{
    AVERAGE_PRICE_PLACES, OrderIdentity, OrderLifecycle, OrderRejection, OrderReport, OrderScope,
    OrderSubject, OrderTransition, TransitionSource,
};
pub use order::{AccountTrade, ExchangeOrder, Fill, OrderStatus, Side, TimeInForce};
pub use provenance::{InputsIdentity, NewProvenance, PackedSegment, ProvenanceRecord};
pub use reconciliation::{
    Drift, DriftAction, DriftClass, DriftOrder, Reconciliation, ReconciliationTrigger,
};
pub use refusal::Refusal;
pub use request::{
    CancelOrderRequest, CancelReplaceRequest, KlineRequest, LimitOrderRequest, MarketOrderRequest,
    OrderQueryRequest,
};
pub use rules::{AssetBalance, RuleBreach, Shortfall, SymbolRule, SymbolRules};
pub use run::{
    BotRunState, ClosedTrade, ExecutionMode, PositionState, RunStatus, RunStrategy, TargetPosition,
};
pub use segment::{SegmentHash, SegmentPlan, SegmentRef, SegmentRefresh, SegmentTip};
pub use store::{
    ControlEvent, IdentitySource, LegacyRun, RunIdentity, SchemaMigration, StoreActivation,
    StoreId, StoreIdentity, describe_account, describe_environment,
};
pub use timestamp::{TimestampMs, ms_to_rfc3339, now_utc_ms, parse_rfc3339_to_ms};
pub use transfer::{
    ColumnKind, EXECUTION_FILLS, EXECUTION_INCIDENTS, EXECUTION_INTENTS, EXECUTION_LEDGER_ENTRIES,
    EXECUTION_OPERATIONS, EXECUTION_ORDERS, KEPT_BY_EACH_STORE, MARGIN_RESERVATIONS, OUTBOX_EVENTS,
    POSITION_CYCLES, SIGNAL_DELIVERIES, SIGNAL_INBOX, TRANSFER_FORMAT, TRANSFER_SCHEMA,
    TRANSFER_TABLES, TransferColumn, TransferMarket, TransferRecord, TransferRow, TransferState,
    TransferTable, TransferValue,
};
pub use units::{BaseQty, Contracts, FaceValue, Leverage, PositionSide, Price, Quantity};
pub use user_data::{
    AccountEvent, AccountEventKind, AccountFeed, AccountRecord, OrderUpdate, UserDataEvent,
};

/// The names a message offers its reader, in the order given: `a, b, c`.
fn listed<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    names.into_iter().collect::<Vec<_>>().join(", ")
}

/// A venue's name as a sentence starts with it: `Bybit`.
fn capitalized(venue: Venue) -> String {
    let mut name = venue.as_str().to_string();
    if let Some(first) = name.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    name
}

#[derive(Error, Debug)]
pub enum ModelError {
    #[error("invalid symbol: {0}")]
    InvalidSymbol(String),

    #[error("invalid interval: {0}")]
    InvalidInterval(String),

    #[error(
        "invalid category {0:?}: expected one of {names}",
        names = listed(Category::ALL.map(Category::as_str))
    )]
    InvalidCategory(String),

    #[error(
        "invalid exchange {0:?}: expected one of {names}",
        names = listed(ExchangeId::all().map(ExchangeId::as_str))
    )]
    InvalidExchange(String),

    #[error("{} is not supported in QuantForge 0.3", capitalized(*.0))]
    UnsupportedVenue(Venue),

    #[error("invalid side: {0}")]
    InvalidSide(String),

    #[error("invalid time in force {0:?}: expected gtc, ioc or fok")]
    InvalidTimeInForce(String),

    #[error("invalid segment hash {0:?}: expected sha256: and 64 lowercase hex digits")]
    InvalidSegmentHash(String),

    #[error("invalid bundle hash {0:?}: expected sha256: and 64 lowercase hex digits")]
    InvalidBundleHash(String),

    #[error("invalid result hash {0:?}: expected sha256: and 64 lowercase hex digits")]
    InvalidResultHash(String),

    #[error("invalid signal hash {0:?}: expected sha256: and 64 lowercase hex digits")]
    InvalidSignalHash(String),

    #[error("invalid inputs identity {0:?}: expected sha256: and 64 lowercase hex digits")]
    InvalidInputsIdentity(String),

    #[error("invalid rfc3339 timestamp: {0}")]
    InvalidTimestamp(String),

    #[error("time parse error: {0}")]
    TimeParse(#[from] time::error::Parse),

    #[error("candle column `{column}` has {found} rows, expected {expected}")]
    CandleColumnLength {
        column: &'static str,
        found: usize,
        expected: usize,
    },

    // Debug formatting keeps the float short: Display would write f64::MAX
    // as 309 digits.
    #[error("cannot convert {value:?} to a decimal: {reason}")]
    FloatToDecimal { value: f64, reason: &'static str },

    #[error("invalid decimal {0:?}: expected exact text such as 0.10 or -1.5")]
    InvalidDecimal(String),

    #[error("invalid asset {0:?}: expected a code without spaces or control characters")]
    InvalidAsset(String),

    #[error("cannot combine {left} with {right}: amounts in different assets are never summed")]
    AssetMismatch { left: String, right: String },

    #[error("invalid {what} {value}: must be {rule}")]
    InvalidAmount {
        what: &'static str,
        value: String,
        rule: &'static str,
    },

    #[error("{subject} must be in {expected}, not {found}")]
    UnitMismatch {
        subject: String,
        expected: &'static str,
        found: &'static str,
    },

    #[error("invalid {what} {value:?}: {rule}")]
    InvalidIdentifier {
        what: &'static str,
        value: String,
        rule: &'static str,
    },

    #[error("unsupported instrument {instrument}: {reason}")]
    UnsupportedInstrument { instrument: String, reason: String },

    #[error("{machine} cannot move from {from} to {to}")]
    InvalidTransition {
        machine: &'static str,
        from: &'static str,
        to: &'static str,
    },

    #[error("order {order} cannot take the exchange's report: {reason}")]
    OrderReport { order: String, reason: String },

    #[error("{machine} reaches {to} only on {evidence}")]
    MissingEvidence {
        machine: &'static str,
        to: &'static str,
        evidence: String,
    },

    #[error("{subject} was recorded as {recorded}, but this invocation is {current}")]
    IdentityMismatch {
        subject: &'static str,
        recorded: String,
        current: String,
    },

    #[error(
        "the run's environment and account were never verified; adopt it with `quantforge store \
         adopt-run`, or start a new run"
    )]
    UnverifiedIdentity,

    #[error("{record} format {found} is not supported; this build reads format {expected}")]
    UnsupportedFormat {
        record: &'static str,
        found: u32,
        expected: u32,
    },

    #[error("invalid {record}: {reason}")]
    InvalidRecord {
        record: &'static str,
        reason: String,
    },
}
