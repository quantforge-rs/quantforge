//! The fills of one position cycle (ADR 0002 §12): from its first until
//! the position is back at nothing, or through it. The fill that takes the
//! last of the position is the cycle's last, and what comes after it is
//! none of the cycle's, even where one fill closed the position and opened
//! another of the other side. A ledger entry counts to a cycle by those
//! fills and by when they were made ([`CycleFills::counts`]).

use rust_decimal::Decimal;

use super::{FuturesFill, LedgerEntry, LedgerKind};
use crate::model::{ModelError, PositionSide, Side, TimestampMs, VenueTradeId};

/// The side an order has that opens a position of `side`.
pub(super) const fn opening(side: PositionSide) -> Side {
    match side {
        PositionSide::Long => Side::Buy,
        PositionSide::Short => Side::Sell,
    }
}

fn overflow(what: &'static str) -> ModelError {
    ModelError::InvalidAmount {
        what,
        value: "the sum".to_string(),
        rule: "within range",
    }
}

/// The fills of one cycle among fills that start at its first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CycleFills<'f> {
    /// Every fill until the position was back at nothing, or through it,
    /// oldest first.
    pub taken: Vec<&'f FuturesFill>,
    /// What is held after the last of them, counted in the cycle's own
    /// direction: below nothing where a fill took the position through to
    /// the other side.
    pub held: Decimal,
    /// The fill that took the last of the position.
    pub last: Option<&'f FuturesFill>,
    /// What the account holds after every fill given, the ones after the
    /// cycle's last among them, counted as `held` is.
    pub after: Decimal,
}

impl<'f> CycleFills<'f> {
    /// What fills are ordered by: oldest first, and then by the venue's
    /// own number for the trade, which is counted as a number where it is
    /// one.
    pub fn order_of(fill: &FuturesFill) -> (TimestampMs, usize, &str) {
        let id = fill.trade_id.as_str();
        (fill.time_ms, id.len(), id)
    }

    /// Walks `fills`, in any order, as the fills of a `side` position from
    /// its first on. Quantities of two units are refused.
    pub fn walk(side: PositionSide, fills: &'f [FuturesFill]) -> Result<Self, ModelError> {
        let mut ordered: Vec<&FuturesFill> = fills.iter().collect();
        ordered.sort_by(|a, b| Self::order_of(a).cmp(&Self::order_of(b)));
        let unit = ordered.first().map(|fill| fill.quantity.unit());
        let (mut held, mut after) = (Decimal::ZERO, Decimal::ZERO);
        let (mut taken, mut last) = (Vec::new(), None);
        for fill in ordered {
            if Some(fill.quantity.unit()) != unit {
                return Err(ModelError::UnitMismatch {
                    subject: "a cycle's fills".to_string(),
                    expected: unit.unwrap_or("one unit"),
                    found: fill.quantity.unit(),
                });
            }
            let size = fill.quantity.value();
            let moved = if fill.side == opening(side) {
                size
            } else {
                -size
            };
            after = after
                .checked_add(moved)
                .ok_or_else(|| overflow("position size"))?;
            if last.is_none() {
                held = after;
                taken.push(fill);
                if held <= Decimal::ZERO {
                    last = Some(fill);
                }
            }
        }
        Ok(Self {
            taken,
            held,
            last,
            after,
        })
    }

    /// When the cycle's first fill was made.
    pub fn opened_ms(&self) -> Option<TimestampMs> {
        self.taken.first().map(|fill| fill.time_ms)
    }

    /// When the fill that took the last of the position was made.
    pub fn closed_ms(&self) -> Option<TimestampMs> {
        self.last.map(|fill| fill.time_ms)
    }

    /// The cycle's fill of `trade`.
    pub fn fill_of(&self, trade: Option<&VenueTradeId>) -> Option<&'f FuturesFill> {
        let trade = trade?;
        self.taken
            .iter()
            .copied()
            .find(|fill| &fill.trade_id == trade)
    }

    /// How a ledger entry counts to the cycle, or `None` where it is not
    /// the cycle's. `settle_ms` is how long after a close a venue may still
    /// book a charge for it.
    pub fn counts(&self, entry: &LedgerEntry, settle_ms: i64) -> Option<Counted> {
        let opened_ms = self.opened_ms()?;
        if entry.kind == LedgerKind::Transfer || entry.time_ms < opened_ms {
            return None;
        }
        let within = |late_ms: i64| {
            self.closed_ms()
                .is_none_or(|closed_ms| entry.time_ms <= closed_ms.saturating_add(late_ms))
        };
        match entry.kind {
            LedgerKind::Fee | LedgerKind::RealizedPnl => {
                if self.fill_of(entry.trade_id.as_ref()).is_some() {
                    return Some(Counted::Trade);
                }
                // The cycle was open until its last fill, as fills are
                // ordered: a trade of that fill's own millisecond that is
                // numbered after it is the next position's.
                let later = self
                    .last
                    .zip(entry.trade_id.as_ref())
                    .is_some_and(|(last, id)| {
                        (entry.time_ms, id.as_str().len(), id.as_str()) > Self::order_of(last)
                    });
                (within(0) && !later).then_some(Counted::Missing)
            }
            LedgerKind::Funding => within(0).then_some(Counted::Funding),
            _ => within(settle_ms).then_some(Counted::Other),
        }
    }
}

/// How a ledger entry counts to a cycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Counted {
    /// It says again what a fill of the cycle states: held against the
    /// fill, never added to it.
    Trade,
    /// It names a trade, made while the cycle was open, that is none of
    /// the cycle's fills: no later than its last fill, as fills are
    /// ordered.
    Missing,
    Funding,
    /// Whatever else the venue booked against the instrument until a
    /// little after the cycle closed: a charge, or a credit.
    Other,
}
