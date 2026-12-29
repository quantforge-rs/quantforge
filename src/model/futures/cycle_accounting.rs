//! What a position cycle made (ADR 0002 §12), from its fills and from the
//! ledger entries that count to it: gross, fees, funding and net in the
//! settlement asset, each with its source, and why the figures are not
//! final where they are not.
//!
//! - **A cycle is its fills** ([`CycleFills`]), from its first until the
//!   position is back at nothing.
//! - **The same money counts once.** Gross and fees are the fills' own.
//!   What a ledger says again of a fill of the cycle, its fee or its
//!   realized PnL, is held against the fill and never added to it; a fill
//!   that states no PnL takes the ledger's entry of it.
//! - **Funding is the ledger's**, and whatever else a venue booked against
//!   the instrument while the cycle was open, or a little after it closed,
//!   counts with the fees: net is then what the account's wallet gained.
//!   Money in another asset is listed apart, and a transfer is no
//!   position's.
//! - **A figure that is not known is none, never nothing.** Each
//!   [`AccountingGap`] names evidence that is missing, and a cycle's
//!   accounting is final only with none.

use std::collections::BTreeMap;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use super::cycle_fills::opening;
use super::{
    Counted, CycleFills, FuturesFill, LedgerEntry, LedgerKind, PnlFigure, PnlSource, RealizedPnl,
    TimeWindow,
};
use crate::model::{InstrumentId, ModelError, Money, PositionSide, TimestampMs, VenueTradeId};

/// Why a cycle's accounting is not final, in the order they are looked
/// for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AccountingGap {
    /// The cycle has no fill.
    NoFills,
    /// Its first fill does not open a position of its side.
    DoesNotOpen,
    /// The venue no longer keeps the days the cycle began in.
    HistoryExpired,
    /// The position has not been read to be gone.
    Open,
    /// The position is gone, and the fills do not bring it to nothing.
    FillsUnbalanced,
    /// A fill states no realized PnL, and the ledger has no entry of it.
    PnlUnreported,
    /// The ledger books a trade, while the cycle was open, that is none of
    /// its fills.
    FillMissing,
    /// The ledger and a fill state different money for the same trade.
    Mismatch,
    /// The ledger was not read whole from the cycle's first fill to its
    /// last, and on for as long as a charge for the close counts, or to
    /// the reading itself where that was sooner.
    LedgerUnread,
    /// The ledger was read no later after the close than a venue takes to
    /// list what it booked for it.
    LedgerUnsettled,
}

impl AccountingGap {
    pub const ALL: [Self; 10] = [
        Self::NoFills,
        Self::DoesNotOpen,
        Self::HistoryExpired,
        Self::Open,
        Self::FillsUnbalanced,
        Self::PnlUnreported,
        Self::FillMissing,
        Self::Mismatch,
        Self::LedgerUnread,
        Self::LedgerUnsettled,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoFills => "no_fills",
            Self::DoesNotOpen => "does_not_open",
            Self::HistoryExpired => "history_expired",
            Self::Open => "open",
            Self::FillsUnbalanced => "fills_unbalanced",
            Self::PnlUnreported => "pnl_unreported",
            Self::FillMissing => "fill_missing",
            Self::Mismatch => "mismatch",
            Self::LedgerUnread => "ledger_unread",
            Self::LedgerUnsettled => "ledger_unsettled",
        }
    }
}

/// What of a venue's history a cycle was read from: the days asked for,
/// when, and whether they reach back to before the cycle opened or only as
/// far as the venue still keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryRead {
    pub window: TimeWindow,
    pub at_ms: TimestampMs,
    pub whole: bool,
}

/// What a cycle made, with the evidence it is from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CycleAccounting {
    pub pnl: RealizedPnl,
    /// Why `pnl` is not final: empty where it is.
    pub gaps: Vec<AccountingGap>,
    /// The cycle's fills, oldest first.
    pub trades: Vec<VenueTradeId>,
    /// The fill that took the last of the position.
    pub closing_trade: Option<VenueTradeId>,
    /// What the fills leave held, counted in the cycle's direction; `None`
    /// where the cycle has no fill that counts.
    pub held: Option<Decimal>,
    /// The entries that count with the fees, each by its venue's kind and
    /// ID.
    pub adjustments: Vec<String>,
}

impl CycleAccounting {
    /// Derives what a `side` cycle of `instrument` made. `fills` start at
    /// the cycle's first; `entries` are the ledger's that the store holds
    /// for it; `closed` says whether its position was read to be gone;
    /// `read` is what of the venue's ledger was read; and `settle_ms` how
    /// long after a close a venue takes to list what it booked for it.
    pub fn derive(
        instrument: &InstrumentId,
        side: PositionSide,
        fills: &[FuturesFill],
        entries: &[LedgerEntry],
        closed: bool,
        read: Option<&HistoryRead>,
        settle_ms: i64,
    ) -> Result<Self, ModelError> {
        let settle = &instrument.settle;
        let mut gaps = Vec::new();
        let walked = CycleFills::walk(side, fills)?;
        let first = walked.taken.first().copied();
        match first {
            None => gaps.push(AccountingGap::NoFills),
            Some(fill) if fill.side != opening(side) => gaps.push(AccountingGap::DoesNotOpen),
            Some(_) => {}
        }
        // A cycle with no fill that opens it has no fills that count.
        let cycle = if gaps.is_empty() {
            walked
        } else {
            CycleFills {
                taken: Vec::new(),
                held: Decimal::ZERO,
                last: None,
                after: Decimal::ZERO,
            }
        };
        if read.is_some_and(|read| !read.whole) {
            gaps.push(AccountingGap::HistoryExpired);
        }
        let (opened_ms, closed_ms) = (cycle.opened_ms(), cycle.closed_ms());
        if !closed {
            gaps.push(AccountingGap::Open);
        } else if !cycle.taken.is_empty() && cycle.last.is_none() {
            gaps.push(AccountingGap::FillsUnbalanced);
        }

        let counted: Vec<(&LedgerEntry, Counted)> = entries
            .iter()
            .filter_map(|entry| Some((entry, cycle.counts(entry, settle_ms)?)))
            .collect();
        let zero = || Money::new(Decimal::ZERO, settle.clone());
        let (mut gross, mut fees, mut funding) = (zero(), zero(), zero());
        let mut apart: BTreeMap<String, Money> = BTreeMap::new();
        let mut set_apart = |money: Money| -> Result<(), ModelError> {
            let code = money.asset().to_string();
            let sum = match apart.get(&code) {
                Some(held) => held.checked_add(&money)?,
                None => money,
            };
            apart.insert(code, sum);
            Ok(())
        };
        let (mut gross_from, mut unreported) = (PnlSource::Fills, false);
        for fill in &cycle.taken {
            let booked = counted.iter().find(|(entry, how)| {
                *how == Counted::Trade
                    && entry.kind == LedgerKind::RealizedPnl
                    && entry.trade_id.as_ref() == Some(&fill.trade_id)
            });
            match (&fill.realized_pnl, booked) {
                (Some(stated), _) => gross = gross.checked_add(stated)?,
                (None, Some((entry, _))) => {
                    gross = gross.checked_add(&entry.amount)?;
                    gross_from = PnlSource::IncomeRecords;
                }
                (None, None) => unreported = true,
            }
            if fill.fee.asset() == settle {
                fees = fees.checked_add(&fill.fee)?;
            } else {
                set_apart(fill.fee.clone())?;
            }
        }
        let (mut missing, mut pnl_differs, mut fee_differs) = (false, false, false);
        let mut adjustments = Vec::new();
        let mut by_time = counted.clone();
        by_time.sort_by(|(a, _), (b, _)| {
            (a.time_ms, a.kind.as_str(), a.id.len(), &a.id).cmp(&(
                b.time_ms,
                b.kind.as_str(),
                b.id.len(),
                &b.id,
            ))
        });
        for (entry, how) in by_time {
            match how {
                Counted::Missing => missing = true,
                Counted::Trade => {
                    let Some(fill) = cycle.fill_of(entry.trade_id.as_ref()) else {
                        continue;
                    };
                    if entry.kind == LedgerKind::Fee {
                        // A fee is money paid: the ledger's entry of it is
                        // the fill's fee, below nothing.
                        fee_differs |= entry.amount.negated() != fill.fee;
                    } else if let Some(stated) = &fill.realized_pnl {
                        pnl_differs |= &entry.amount != stated;
                    }
                }
                _ if entry.amount.asset() != settle => {
                    // Money in another asset is listed apart, as a cost,
                    // and is no part of the net.
                    set_apart(entry.amount.negated())?;
                }
                Counted::Funding => funding = funding.checked_add(&entry.amount)?,
                Counted::Other => {
                    fees = fees.checked_sub(&entry.amount)?;
                    adjustments.push(format!("{} {}", entry.kind.as_str(), entry.id));
                }
            }
        }
        if unreported {
            gaps.push(AccountingGap::PnlUnreported);
        }
        if missing {
            gaps.push(AccountingGap::FillMissing);
        }
        if pnl_differs || fee_differs {
            gaps.push(AccountingGap::Mismatch);
        }
        // Known where it was read from the cycle's first fill on, and for
        // a cycle that closed until a charge for the close no longer
        // counts, or until the reading itself where that was sooner.
        let ledger_known = match (read, opened_ms) {
            (Some(read), Some(opened_ms)) => {
                read.whole
                    && read.window.start_ms() <= opened_ms
                    && closed_ms.is_none_or(|closed_ms| {
                        let counts_until = closed_ms.saturating_add(settle_ms);
                        read.window.end_ms() >= counts_until.min(read.at_ms)
                    })
            }
            _ => false,
        };
        if opened_ms.is_some() && !ledger_known {
            gaps.push(AccountingGap::LedgerUnread);
        }
        // Settled is later than the venue may still be writing: a reading
        // in the last millisecond an entry counts in may not hold it yet.
        if let (true, true, Some(closed_ms), Some(read)) = (ledger_known, closed, closed_ms, read)
            && read.at_ms <= closed_ms.saturating_add(settle_ms)
        {
            gaps.push(AccountingGap::LedgerUnsettled);
        }

        let lacks = |gap: AccountingGap| !gaps.contains(&gap);
        let whole = !cycle.taken.is_empty()
            && lacks(AccountingGap::HistoryExpired)
            && lacks(AccountingGap::FillsUnbalanced)
            && lacks(AccountingGap::FillMissing);
        let figure = |amount: Money, source: PnlSource| PnlFigure { amount, source };
        let fees_from = if adjustments.is_empty() {
            PnlSource::Fills
        } else {
            PnlSource::Derived
        };
        let other_fees = apart.into_values().filter(|fee| !fee.is_zero()).collect();
        let pnl = RealizedPnl::from_components(
            settle.clone(),
            (whole && !unreported && !pnl_differs).then(|| figure(gross, gross_from)),
            (whole && !fee_differs).then(|| figure(fees, fees_from)),
            ledger_known.then(|| figure(funding, PnlSource::IncomeRecords)),
            other_fees,
        )?;
        let pnl = if gaps.is_empty() {
            pnl.finalize()?
        } else {
            pnl
        };
        Ok(Self {
            pnl,
            gaps,
            trades: cycle
                .taken
                .iter()
                .map(|fill| fill.trade_id.clone())
                .collect(),
            closing_trade: cycle.last.map(|fill| fill.trade_id.clone()),
            held: (!cycle.taken.is_empty()).then_some(cycle.held),
            adjustments,
        })
    }
}
