//! Deterministic execution engines: backtest simulation, market-data
//! ingestion, the polling live/dry-run trader, and the transfer of one
//! store into another. A run that polls stops when its caller's
//! [`Interrupts`] are asked.

mod backoff;
pub mod backtest;
pub mod data_sync;
mod interrupts;
pub mod live;
pub mod transfer;

pub use interrupts::Interrupts;

use thiserror::Error;

use crate::{
    Drift, ExchangeError, ExchangeId, OrderRejection, Reconciliation, StorageError, StrategyError,
};

/// The version of the engine this build is: the crate's own, as
/// `MAJOR.MINOR.PATCH`. A strategy bundle's `engine` requirement is held to
/// it ([`EngineRequirement`](crate::protocol::bundle::EngineRequirement)),
/// and the Python package reports it beside its own version, which does not
/// follow this one.
pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Error, Debug)]
pub enum EngineError {
    /// A candle strategy was given a market that is not Spot: one of a
    /// linear or an inverse product line. A candle strategy is long or flat
    /// on Spot inventory, and a backtest fills, charges and marks by those
    /// rules, so a futures series is refused before the strategy is called
    /// and is never run under them.
    #[error(
        "candle strategies run on spot markets only, and {exchange} trades {category} futures",
        category = .exchange.category()
    )]
    NotSpot { exchange: ExchangeId },

    #[error("no candles provided")]
    NoCandles,

    #[error("invalid configuration: {0}")]
    InvalidConfig(String),

    #[error("invalid state: {0}")]
    InvalidState(String),

    /// A decimal result fell outside the representable range; the payload
    /// names the step, such as "the entry". Reported instead of the panic
    /// rust_decimal's operators would raise.
    #[error("decimal overflow computing {0}")]
    Overflow(&'static str),

    #[error(transparent)]
    Strategy(#[from] StrategyError),

    #[error(transparent)]
    Exchange(#[from] ExchangeError),

    /// The exchange refused an order's request, and placed nothing: the
    /// refusal's kind, the exchange's code and its reason, word for word.
    /// `unrecorded` says why the order journal does not hold the refusal,
    /// where it does not.
    #[error(
        "the exchange refused order {order}, which placed nothing: {rejection}{}",
        unrecorded_note(.unrecorded.as_deref())
    )]
    OrderRefused {
        order: String,
        rejection: OrderRejection,
        unrecorded: Option<String>,
    },

    /// A live run's journal and its exchange differ in a way that is an
    /// operator's to settle: the run sends nothing over it. The message
    /// names the first few of the differences it halted for, each with what
    /// can be done about it, and says how many more there are.
    #[error(
        "the run's journal and its exchange differ, and the run sends nothing over that: {}",
        halting(.0)
    )]
    Drifted(Box<Reconciliation>),

    #[error(transparent)]
    Storage(#[from] StorageError),

    /// A transfer refused before it wrote anything, or a copy that cannot
    /// be trusted: the reason says what to do.
    #[error("transfer refused: {0}")]
    TransferRefused(String),

    /// A copy its store failed in `table`. Every batch stands alone, so the
    /// rows it wrote stay, and the copy run again finishes it.
    #[error(
        "the copy stopped in {table}; the rows it wrote stay, and running it again finishes it"
    )]
    CopyStopped {
        table: &'static str,
        #[source]
        source: StorageError,
    },
}

/// How many of the differences a run halted for its error names.
const DRIFTS_NAMED: usize = 3;

/// The first of the differences a run halted for, each with its remedy, and
/// how many more there are.
fn halting(made: &Reconciliation) -> String {
    let mut halting: Vec<String> = made
        .drifts
        .iter()
        .filter(|drift| drift.halts())
        .map(Drift::to_string)
        .collect();
    let more = halting.len().saturating_sub(DRIFTS_NAMED);
    halting.truncate(DRIFTS_NAMED);
    if more > 0 {
        halting.push(format!(
            "and {more} more, which `monitor status --run-id` lists"
        ));
    }
    halting.join("; ")
}

/// What an order refusal's message adds where the journal does not hold
/// the refusal.
fn unrecorded_note(unrecorded: Option<&str>) -> String {
    unrecorded.map_or_else(String::new, |why| {
        format!("; the order journal does not hold the refusal: {why}")
    })
}
