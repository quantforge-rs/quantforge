//! A delivery refused as it arrives: recorded with its refusal in one
//! write, and never a judgment of a signal the inbox already holds.

use super::admission::{Admission, conflict_event};
use super::{ExecutionLedger, LedgerError};
use crate::model::execution::{DeliveryWrite, ExecutionScope, ExecutionUnit, SignalRecord};
use crate::model::futures::{Delivery, ExternalSignal, ProfileIdentity, SignalRefusal};

impl ExecutionLedger<'_> {
    /// Records a delivery that is refused as it arrives, for `route`, the
    /// profile its URL selected: the signal as `rejected` with `refusal`,
    /// and the event that tells of it, in one write.
    ///
    /// A signal the inbox already holds is left as it stands, judged or
    /// not: the delivery is then the duplicate or the conflict it is, and
    /// the write is one all the same. That is what sets it apart from
    /// [`ExecutionLedger::admit`] with a refusal, which judges a signal
    /// held as `received` in place: a refusal decided by the time a
    /// delivery arrived, such as an entry's age, says nothing of an
    /// earlier delivery of the same signal.
    pub fn refuse(
        &self,
        route: &ProfileIdentity,
        signal: &ExternalSignal,
        payload: &str,
        refusal: &SignalRefusal,
    ) -> Result<Admission, LedgerError> {
        let now_ms = self.clock.now_ms();
        let scope = ExecutionScope::of_profile(route);
        let received = SignalRecord::received(scope, signal.clone(), payload, now_ms)?;
        let judgment = self.judge(&received, &Err(refusal.clone()), now_ms)?;
        let mut unit = ExecutionUnit::at(now_ms);
        unit.delivery = Some(DeliveryWrite {
            conflict_event: conflict_event(&received),
            record: judgment.signal.clone(),
        });
        unit.changes = judgment.changes();
        Ok(match self.deliver(&unit)? {
            None => Admission::Recorded(judgment.signal),
            Some((Delivery::Conflict, held)) => Admission::Conflict(held.record),
            Some((_, held)) => Admission::Duplicate(held.record),
        })
    }
}
