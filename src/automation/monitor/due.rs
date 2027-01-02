//! What a monitor is asked to read back, and what a pass took of it.

use super::Monitor;
use crate::model::InstrumentId;

/// What is to be read back.
#[derive(Debug, Default)]
pub(super) struct Due {
    /// Every position of the account, its balances, and the closed cycles
    /// whose accounting is not final.
    pub(super) account: bool,
    pub(super) balances: bool,
    /// The closed cycles whose accounting is not final, by themselves:
    /// what is left of the account where only their ledgers could not be
    /// read.
    pub(super) settle: bool,
    pub(super) positions: Vec<InstrumentId>,
}

impl Due {
    pub(super) fn is_any(&self) -> bool {
        self.account || self.balances || self.settle || !self.positions.is_empty()
    }

    pub(super) fn position(&mut self, instrument: &InstrumentId) {
        if !self.positions.contains(instrument) {
            self.positions.push(instrument.clone());
        }
    }
}

/// What a pass took to read, given back where the pass did not read it:
/// what it could not, and what it had not reached where it was dropped
/// before its end.
pub(super) struct Taken<'m, 'a> {
    monitor: &'m Monitor<'a>,
    pub(super) left: Due,
}

impl<'m, 'a> Taken<'m, 'a> {
    /// Takes everything `monitor` is asked to read.
    pub(super) fn by(monitor: &'m Monitor<'a>) -> Self {
        let left = std::mem::take(&mut monitor.state().due);
        Self { monitor, left }
    }
}

impl Drop for Taken<'_, '_> {
    fn drop(&mut self) {
        let left = std::mem::take(&mut self.left);
        let mut state = self.monitor.state();
        state.due.account |= left.account;
        state.due.balances |= left.balances;
        state.due.settle |= left.settle;
        for instrument in &left.positions {
            state.due.position(instrument);
        }
    }
}
