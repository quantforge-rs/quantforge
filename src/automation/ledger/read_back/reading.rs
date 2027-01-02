//! What a reading came to: where the account and the store differ, by
//! whose stop a held position is covered, how much the pass recorded, and
//! where a cycle's accounting stands.

use crate::model::TimestampMs;
use crate::model::futures::{
    AccountingGap, AccountingStatus, CloseReason, CoverageGap, CycleAccounting, Exposure,
    PositionCycleId, PositionSnapshot, ProtectionState, StopOrder,
};

/// Where the account and the store were found to differ.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Difference {
    /// An intent on the position has an attempt whose outcome is open: it
    /// is settled first, and nothing was read.
    UnsettledIntent,
    /// The snapshot and the fills do not agree on what is held. One of
    /// them is the older, and the cycle stays as it is until they agree.
    PositionMismatch,
    /// A fill of no order of the store's added to the position.
    ManualIncrease,
    /// A fill of no order of the store's reduced the position.
    ManualReduction,
    /// The account holds a position that no open cycle's fills account
    /// for.
    UnownedPosition,
    /// A stop the store recorded is still open where no cycle is.
    StopLeftOpen,
}

impl Difference {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnsettledIntent => "unsettled_intent",
            Self::PositionMismatch => "position_mismatch",
            Self::ManualIncrease => "manual_increase",
            Self::ManualReduction => "manual_reduction",
            Self::UnownedPosition => "unowned_position",
            Self::StopLeftOpen => "stop_left_open",
        }
    }

    /// Whether entries on the position wait for this to be gone. A manual
    /// change that was read back and recorded is the cycle's own from then
    /// on (ADR 0002 §10).
    pub const fn holds_entries(self) -> bool {
        !matches!(self, Self::ManualIncrease | Self::ManualReduction)
    }
}

/// By whose stop a held position is covered, or why by none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coverage {
    /// The store's own stop, as it was recorded.
    Ours,
    /// A stop the store did not place.
    Operators,
    /// No stop covers it: why the store's own does not, where one of the
    /// store's is open.
    Gap(Option<CoverageGap>),
}

/// How much a pass recorded that the store lacked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Recorded {
    /// Stops whose record took the venue's newer report.
    pub orders: usize,
    pub fills: usize,
    pub ledger: usize,
}

/// Where a cycle's accounting stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Accounting {
    pub status: AccountingStatus,
    /// Why it is not final: empty where it is.
    pub gaps: Vec<AccountingGap>,
}

impl Accounting {
    pub(super) fn of(made: &CycleAccounting) -> Self {
        Self {
            status: made.pnl.status(),
            gaps: made.gaps.clone(),
        }
    }
}

/// What reading a position back came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reconciled {
    /// When the pass began, before its first request: an event received
    /// from then on tells of something the pass may not have read.
    pub read_at_ms: TimestampMs,
    /// The open cycle the position was read as, if the store holds one.
    pub cycle: Option<PositionCycleId>,
    /// What the snapshot shows held: `None` where it is flat, or where
    /// nothing was read.
    pub held: Option<Exposure>,
    /// The position as its venue's snapshot showed it, whole: its entry
    /// and mark prices, its notional, margin and leverage, its liquidation
    /// price or why the venue gave none, and what it has not realized,
    /// each with its unit and the time it was observed. `None` where
    /// nothing was read.
    pub snapshot: Option<PositionSnapshot>,
    /// A held cycle's protection, as the stops read back show it.
    pub coverage: Option<Coverage>,
    /// Where the cycle's protection stands in the store once the pass has
    /// written: `None` where the position was read as no cycle.
    pub protection: Option<ProtectionState>,
    /// The stop that covers all that is held, where one does: the store's
    /// own, else another. Of a position no cycle is of, a stop that is
    /// none of the store's.
    pub stop: Option<StopOrder>,
    /// Why the cycle closed, where this pass closed it.
    pub closed: Option<CloseReason>,
    pub differences: Vec<Difference>,
    pub recorded: Recorded,
    /// The ordinary orders open on the instrument, anyone's.
    pub open_orders: usize,
    /// Those of them that are none of the store's: neither recorded under
    /// their client ID, nor the order a stop of the cycle's became.
    pub unowned_orders: usize,
    /// The stops open on the instrument, anyone's.
    pub open_stops: usize,
    /// Open stops on the instrument that the store did not record.
    pub unowned_stops: usize,
    /// What the open cycle made so far, or what the cycle this pass closed
    /// made.
    pub accounting: Option<Accounting>,
}

impl Reconciled {
    pub(crate) fn nothing(read_at_ms: TimestampMs) -> Self {
        Self {
            read_at_ms,
            cycle: None,
            held: None,
            snapshot: None,
            coverage: None,
            protection: None,
            stop: None,
            closed: None,
            differences: Vec::new(),
            recorded: Recorded::default(),
            open_orders: 0,
            unowned_orders: 0,
            open_stops: 0,
            unowned_stops: 0,
            accounting: None,
        }
    }

    /// Whether the account and the store were found in step: nothing that
    /// holds entries back differs.
    pub fn in_step(&self) -> bool {
        !self
            .differences
            .iter()
            .any(|difference| difference.holds_entries())
    }
}

/// What reading a closed cycle's ledger once more came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Accounted {
    /// The ledger entries recorded that the store lacked.
    pub recorded: usize,
    pub accounting: Accounting,
}
