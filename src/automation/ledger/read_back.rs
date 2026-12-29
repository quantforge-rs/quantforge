//! Reading a position back from its venue, and what a closed cycle made
//! (ADR 0002 §11, §12). Neither sends or cancels anything, and each writes
//! once, after everything it asks for was answered: a read that fails
//! leaves the store as it was.
//!
//! - **A position** ([`ExecutionLedger::read_back`]) is its snapshot, the
//!   ordinary orders that are open on its instrument and, apart from
//!   them, the instrument's stops. Of an open cycle the pass then reads
//!   what became of each stop of the cycle's that is not among the open
//!   ones, and the account's fills, the orders the venue placed itself and
//!   its ledger, since a little before the cycle opened.
//! - **A cycle moves only where the snapshot and the fills agree.** It
//!   closes where its fills bring it to nothing and the account holds what
//!   they leave, by the fill that took the last of it; a snapshot older
//!   than the fills, or fills older than the snapshot, closes nothing and
//!   is a difference ([`Difference::PositionMismatch`]). A stop that
//!   triggered closes nothing either: only fills do.
//! - **A cycle's protection** is judged on the stops read back with a
//!   position the snapshot and the fills agree on: the store's own as it
//!   was recorded, unless the store holds a later word of it than its
//!   listing, else any other that covers all of it. Where they differ in
//!   how much is held, nothing is judged either: a stop for a quantity
//!   covers one size and not the other.
//! - **What a cycle made** is derived from the fills and the ledger
//!   entries the store then holds ([`CycleAccounting`]), provisional until
//!   the ledger was read whole, later than a venue takes to list what it
//!   booked for the close. A closed cycle's ledger is read again by
//!   [`ExecutionLedger::account`] until then.
//! - **An executor's own orders stay its own.** A position with an intent
//!   whose attempt is not settled is not read back: its fills are
//!   [`ExecutionLedger::settle`]'s to record, through
//!   [`ExecutionLedger::resume`] after a restart.

mod pass;
mod roles;
mod stops;

use super::{ExecutionLedger, LedgerError};
use crate::model::execution::{
    Change, CycleRecord, ExecutionScope, ExecutionUnit, Fence, LedgerEntryRecord, Record, Stored,
};
use crate::model::futures::{
    AccountingGap, AccountingStatus, CloseReason, CoverageGap, CycleAccounting, CycleFills,
    Exposure, FuturesFill, HistoryRead, IntentState, LedgerEntry, LedgerRecord, PositionCycleId,
    PositionKey, TimeWindow,
};
use crate::model::{ModelError, TimestampMs};
use crate::ports::futures::{AccountStateConnector, OrderQueryConnector, ProtectionConnector};

/// How long before a cycle opened its venue's history is read from, and
/// how far inside what a venue keeps a read stays: clocks differ, and a
/// venue writes a record a moment after what it is of.
pub const HISTORY_OVERLAP_MS: i64 = 300_000;

/// What a position is read back through. Every one is asked only for what
/// it reads.
#[derive(Clone, Copy)]
pub struct PositionReaders<'v> {
    pub account: &'v dyn AccountStateConnector,
    pub orders: &'v dyn OrderQueryConnector,
    pub protection: &'v dyn ProtectionConnector,
}

impl std::fmt::Debug for PositionReaders<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PositionReaders").finish_non_exhaustive()
    }
}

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
    fn of(made: &CycleAccounting) -> Self {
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
    /// A held cycle's protection, as the stops read back show it.
    pub coverage: Option<Coverage>,
    /// Why the cycle closed, where this pass closed it.
    pub closed: Option<CloseReason>,
    pub differences: Vec<Difference>,
    pub recorded: Recorded,
    /// Open ordinary orders on the instrument that are none of the
    /// store's: neither recorded under their client ID, nor the order a
    /// stop of the cycle's became.
    pub unowned_orders: usize,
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
            coverage: None,
            closed: None,
            differences: Vec::new(),
            recorded: Recorded::default(),
            unowned_orders: 0,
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

fn invalid(reason: impl Into<String>) -> LedgerError {
    LedgerError::Model(ModelError::InvalidRecord {
        record: "position read-back",
        reason: reason.into(),
    })
}

/// The days of a venue's history a cycle is read over, with whether they
/// reach back to before it opened: from [`HISTORY_OVERLAP_MS`] before its
/// first fill, or from as far back as the venue keeps.
fn history(
    opened_ms: TimestampMs,
    now_ms: TimestampMs,
    kept_ms: i64,
) -> Result<(TimeWindow, bool), ModelError> {
    let wanted = opened_ms.saturating_sub(HISTORY_OVERLAP_MS);
    let kept_from = now_ms
        .saturating_sub(kept_ms)
        .saturating_add(HISTORY_OVERLAP_MS);
    let (start_ms, whole) = if wanted < kept_from {
        (kept_from.min(now_ms), false)
    } else {
        (wanted, true)
    };
    Ok((TimeWindow::new(start_ms, now_ms.max(start_ms))?, whole))
}

/// A venue's ledger records that are entries: a summary of a close is a
/// record of its own, and is never added to the entries it sums.
fn entries_of(records: Vec<LedgerRecord>) -> Vec<LedgerEntry> {
    records
        .into_iter()
        .filter_map(|record| match record {
            LedgerRecord::Entry(entry) => Some(entry),
            LedgerRecord::ClosedPnl(_) => None,
        })
        .collect()
}

/// The cycle a venue's ledger entries are counted to, by its fills.
struct Booking<'c, 'f> {
    scope: &'c ExecutionScope,
    cycle: PositionCycleId,
    fills: &'c CycleFills<'f>,
    /// How long after a close its venue may still book a charge for it.
    settle_ms: i64,
}

impl ExecutionLedger<'_> {
    /// Whether an intent on `key` has an attempt whose outcome is open.
    fn unsettled(&self, key: &PositionKey) -> Result<bool, LedgerError> {
        Ok(self.store.unsettled_intents()?.iter().any(|held| {
            let intent = held.record.intent();
            let state = intent.state();
            held.record.key() == key
                && !intent.attempts().is_empty()
                && (state.is_unresolved() || state == IntentState::PartiallyFilled)
        }))
    }

    /// Adds to `unit` every entry of `booked` that counts to `of`'s cycle
    /// and that the store lacks, and to `held` with them. Answers how many.
    fn book(
        &self,
        unit: &mut ExecutionUnit,
        of: &Booking<'_, '_>,
        held: &mut Vec<LedgerEntry>,
        booked: Vec<LedgerEntry>,
    ) -> Result<usize, LedgerError> {
        let mut fresh = 0;
        for entry in booked {
            if of.fills.counts(&entry, of.settle_ms).is_none()
                || held.iter().any(|known| known.key() == entry.key())
                || self
                    .store
                    .ledger_entry(of.scope, &entry.kind, &entry.id)?
                    .is_some()
            {
                continue;
            }
            let record = LedgerEntryRecord::new(of.scope.clone(), entry.clone(), Some(of.cycle))?;
            unit.changes.push(Change::new(Record::LedgerEntry(record)));
            held.push(entry);
            fresh += 1;
        }
        Ok(fresh)
    }

    /// A cycle's fills and its ledger entries as the store holds them.
    fn held_of(
        &self,
        cycle: PositionCycleId,
    ) -> Result<(Vec<FuturesFill>, Vec<LedgerEntry>), LedgerError> {
        let fills = self.store.fills(cycle)?;
        let entries = self.store.ledger_entries(cycle)?;
        Ok((
            fills.iter().map(|held| held.fill().clone()).collect(),
            entries.iter().map(|held| held.entry().clone()).collect(),
        ))
    }

    /// Reads a closed cycle's ledger once more, under its position's
    /// lease, and records what it made: final once the ledger was read
    /// whole, later than its venue takes to list what it booked for the
    /// close. A cycle whose accounting is final is not read again. **It
    /// sends nothing.**
    pub async fn account(
        &self,
        fence: &Fence,
        cycle: PositionCycleId,
        orders: &dyn OrderQueryConnector,
    ) -> Result<Accounted, LedgerError> {
        let held: Stored<CycleRecord> = self
            .store
            .cycle(cycle)?
            .ok_or_else(|| invalid(format!("the store holds no cycle {}", cycle.get())))?;
        let state = held.record.cycle();
        if held.record.is_open() {
            return Err(invalid(format!(
                "cycle {} is open, and an open cycle is read back with its position",
                cycle.get()
            )));
        }
        if let Some(pnl) = state.pnl()
            && pnl.status() == AccountingStatus::Final
        {
            return Ok(Accounted {
                recorded: 0,
                accounting: Accounting {
                    status: AccountingStatus::Final,
                    gaps: Vec::new(),
                },
            });
        }
        let now_ms = self.clock.now_ms();
        let capabilities = orders.capabilities();
        let scope = held.record.scope().clone();
        let instrument = state.key().instrument().clone();
        let (fills, mut entries) = self.held_of(cycle)?;
        let walked = CycleFills::walk(state.side(), &fills)?;
        let opened_ms = walked.opened_ms().unwrap_or(state.opened_at_ms());
        let (window, whole) = history(
            opened_ms.min(state.opened_at_ms()),
            now_ms,
            capabilities.history_kept_ms,
        )?;
        let booked = entries_of(orders.ledger(&instrument, window).await?);

        let mut unit = ExecutionUnit::at(now_ms).under(fence.clone());
        let settle_ms = capabilities.ledger_settle_ms;
        let of = Booking {
            scope: &scope,
            cycle,
            fills: &walked,
            settle_ms,
        };
        let recorded = self.book(&mut unit, &of, &mut entries, booked)?;
        let read = HistoryRead {
            window,
            at_ms: now_ms,
            whole,
        };
        let made = CycleAccounting::derive(
            &instrument,
            state.side(),
            &fills,
            &entries,
            true,
            Some(&read),
            settle_ms,
        )?;
        let mut next = state.clone();
        next.set_pnl(made.pnl.clone())?;
        if &next != state {
            unit.changes.push(Change::replace(
                Record::Cycle(held.record.with_cycle(next)?),
                held.revision,
            ));
        }
        if !unit.changes.is_empty() {
            self.apply(&unit)?;
        }
        Ok(Accounted {
            recorded,
            accounting: Accounting::of(&made),
        })
    }
}
