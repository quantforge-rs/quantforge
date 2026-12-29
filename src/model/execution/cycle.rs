//! A position cycle as the ledger keeps it.

use super::{ExecutionScope, disagrees, from_stored, not_the_same, to_stored};
use crate::model::ModelError;
use crate::model::futures::{
    AccountingStatus, PositionCycle, PositionCycleId, PositionKey, ProtectionState,
};
use serde::{Deserialize, Serialize};

/// The version of [`CycleRecord`]'s stored form.
pub const CYCLE_RECORD_FORMAT: u32 = 1;

const RECORD: &str = "cycle record";

/// One owned position cycle: from flat, through an entry, back to flat,
/// with its protection, why it closed and what it made. A position has at
/// most one open cycle, and a closed one never opens again.
///
/// A cycle takes the number of the operation whose entry opened it, so it
/// is numbered by its store and names its own origin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "CycleRecordParts")]
pub struct CycleRecord {
    format: u32,
    scope: ExecutionScope,
    cycle: PositionCycle,
}

impl CycleRecord {
    /// The record of `cycle`, in its own profile's scope. Refuses a cycle
    /// numbered otherwise than by the operation that opened it.
    pub fn new(cycle: PositionCycle) -> Result<Self, ModelError> {
        Self::try_from(CycleRecordParts {
            format: CYCLE_RECORD_FORMAT,
            scope: ExecutionScope::of_position(cycle.key(), cycle.profile()),
            cycle,
        })
    }

    pub const fn format(&self) -> u32 {
        self.format
    }

    pub fn scope(&self) -> &ExecutionScope {
        &self.scope
    }

    pub fn cycle(&self) -> &PositionCycle {
        &self.cycle
    }

    pub const fn id(&self) -> PositionCycleId {
        self.cycle.id()
    }

    pub fn key(&self) -> &PositionKey {
        self.cycle.key()
    }

    /// Whether the position is still held, protected or not.
    pub fn is_open(&self) -> bool {
        self.cycle.protection() != ProtectionState::Closed
    }

    /// The record with its cycle moved on.
    pub fn with_cycle(&self, cycle: PositionCycle) -> Result<Self, ModelError> {
        let next = Self::new(cycle)?;
        next.follows(self)?;
        Ok(next)
    }

    /// Whether `self` may replace `previous`: the same cycle, its
    /// protection moved along its state machine or not at all, and what it
    /// made left as it is once that is final.
    pub(super) fn follows(&self, previous: &Self) -> Result<(), ModelError> {
        let (old, new) = (&previous.cycle, &self.cycle);
        let same = new.id() == old.id()
            && new.key() == old.key()
            && new.profile() == old.profile()
            && new.side() == old.side()
            && new.opened_by() == old.opened_by()
            && new.opened_at_ms() == old.opened_at_ms();
        if !same {
            return Err(not_the_same(RECORD, "cycle"));
        }
        let (from, to) = (old.protection(), new.protection());
        if from != to && !from.can_move_to(to) {
            return Err(ModelError::InvalidTransition {
                machine: "position protection",
                from: from.as_str(),
                to: to.as_str(),
            });
        }
        // Accounting moves from provisional to final and no further (ADR
        // 0002 §12): a final figure is the venue's last word, and is
        // neither replaced nor taken back.
        let settled = old
            .pnl()
            .filter(|pnl| pnl.status() == AccountingStatus::Final);
        if settled.is_some() && new.pnl() != settled {
            return Err(disagrees(
                RECORD,
                format!(
                    "the accounting of cycle {} is final, and a final figure is not replaced",
                    old.id().get()
                ),
            ));
        }
        Ok(())
    }

    pub fn to_stored(&self) -> Result<String, ModelError> {
        to_stored(RECORD, self)
    }

    pub fn from_stored(text: &str) -> Result<Self, ModelError> {
        from_stored(RECORD, CYCLE_RECORD_FORMAT, text)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CycleRecordParts {
    format: u32,
    scope: ExecutionScope,
    cycle: PositionCycle,
}

impl TryFrom<CycleRecordParts> for CycleRecord {
    type Error = ModelError;

    fn try_from(parts: CycleRecordParts) -> Result<Self, Self::Error> {
        if parts.format != CYCLE_RECORD_FORMAT {
            return Err(ModelError::UnsupportedFormat {
                record: RECORD,
                found: parts.format,
                expected: CYCLE_RECORD_FORMAT,
            });
        }
        let cycle = &parts.cycle;
        if parts.scope != ExecutionScope::of_position(cycle.key(), cycle.profile()) {
            return Err(disagrees(
                RECORD,
                "its scope is not its own profile's on its own position",
            ));
        }
        if cycle.id().get() != cycle.opened_by().get() {
            return Err(disagrees(
                RECORD,
                format!(
                    "cycle {} was opened by operation {}, and a cycle takes the number of the \
                     operation that opened it",
                    cycle.id().get(),
                    cycle.opened_by()
                ),
            ));
        }
        Ok(Self {
            format: parts.format,
            scope: parts.scope,
            cycle: parts.cycle,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::futures::{PnlFigure, PnlSource, ProfileId, RealizedPnl};
    use crate::model::{
        AccountRef, Asset, Environment, ExchangeId, InstrumentId, Money, OperationId, PositionSide,
        Symbol, Venue, VenueAccountId,
    };
    use rust_decimal::Decimal;
    use std::str::FromStr;

    fn usdt(text: &str, source: PnlSource) -> PnlFigure {
        let amount = Decimal::from_str(text).expect("a decimal");
        PnlFigure {
            amount: Money::new(amount, Asset::new("USDT").expect("an asset")),
            source,
        }
    }

    fn made(gross: &str, funding: Option<&str>) -> RealizedPnl {
        RealizedPnl::from_components(
            Asset::new("USDT").expect("an asset"),
            Some(usdt(gross, PnlSource::Fills)),
            Some(usdt("1.06046370", PnlSource::Fills)),
            funding.map(|funding| usdt(funding, PnlSource::IncomeRecords)),
            Vec::new(),
        )
        .expect("a pnl")
    }

    fn record(pnl: Option<RealizedPnl>) -> CycleRecord {
        let id = VenueAccountId::issued("9001234").expect("an account id");
        let account = AccountRef::new(Venue::Binance, Environment::Demo, id).expect("an account");
        let instrument = InstrumentId::new(
            ExchangeId::BinanceLinear,
            Symbol::new("SOLUSDT").expect("a symbol"),
            Asset::new("USDT").expect("an asset"),
        );
        let mut cycle = PositionCycle::open(
            PositionCycleId::new(7).expect("a cycle id"),
            PositionKey::new(account, instrument).expect("a key"),
            ProfileId::new("main").expect("a profile id"),
            PositionSide::Long,
            OperationId::new(7).expect("an operation"),
            1_792_454_405_000,
        );
        if let Some(pnl) = pnl {
            cycle.set_pnl(pnl).expect("its own asset");
        }
        CycleRecord::new(cycle).expect("a record")
    }

    // The parity matrix has one move for a cycle's accounting, provisional to
    // final, and a store holds a cycle to it: a pass that reads a closed
    // cycle's ledger again cannot take a final figure back.
    #[test]
    fn a_cycles_accounting_moves_to_final_and_a_final_figure_is_never_replaced() {
        let provisional = made("69.07260000", None);
        let settled = made("69.07260000", Some("-0.05129637"))
            .finalize()
            .expect("every figure known");
        let (none, pending, done) = (
            record(None),
            record(Some(provisional.clone())),
            record(Some(settled.clone())),
        );
        // Forward, and a provisional figure corrected, are moves it takes.
        for (next, previous) in [
            (&pending, &none),
            (&done, &pending),
            (&done, &none),
            (&record(Some(made("70.00000000", None))), &pending),
            (&done, &done),
        ] {
            assert!(next.follows(previous).is_ok());
        }
        let other = made("70.00000000", Some("0"))
            .finalize()
            .expect("every figure known");
        for next in [&pending, &none, &record(Some(other))] {
            let refused = next.follows(&done).expect_err("a final figure replaced");
            assert_eq!(
                refused.to_string(),
                "invalid cycle record: the accounting of cycle 7 is final, and a final figure is \
                 not replaced"
            );
        }
        assert!(done.with_cycle(pending.cycle().clone()).is_err());
    }
}
