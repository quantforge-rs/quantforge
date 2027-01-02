//! A cycle's stops as a pass reads them back: which stop a record is of,
//! whether a report says more than the store holds, and where a held
//! cycle's protection stands on the stops read with its position.

use super::Coverage;
use crate::model::ModelError;
use crate::model::execution::OrderEvidence;
use crate::model::futures::{
    CoveredStop, PositionCycle, PositionSnapshot, ProtectionState, StopOrder, StopRef, StopStatus,
};

/// The client ID a stop was sent under, where its venue's stops carry one.
pub(super) fn client_id(stop: &StopOrder) -> Option<&str> {
    match &stop.stop {
        StopRef::Algo { client_id, .. } | StopRef::Order { client_id, .. } => client_id.as_deref(),
        StopRef::Position { .. } => None,
    }
}

/// The venue's own name for a stop, where it has one.
pub(super) fn venue_id(stop: &StopOrder) -> Option<&str> {
    match &stop.stop {
        StopRef::Algo { algo_id, .. } => Some(algo_id.as_str()),
        StopRef::Order { order_id, .. } => Some(order_id.as_str()),
        StopRef::Position { .. } => None,
    }
}

/// Whether a stop's report is the last it has.
fn ended(stop: &StopOrder) -> bool {
    !matches!(stop.status, StopStatus::Active | StopStatus::Triggered)
}

/// Whether a stop read back is as new as what the store holds of it: it
/// is not where the store's own is later, or is the stop's last. One that
/// is not is no news of the stop: it replaces nothing, and the stop it
/// shows waiting covers nothing.
pub(super) fn current(known: Option<&OrderEvidence>, stop: &StopOrder) -> bool {
    match known {
        None => true,
        Some(OrderEvidence::Stop(held)) => {
            held.updated_at_ms <= stop.updated_at_ms && !(ended(held) && !ended(stop))
        }
        // An ordinary order's report on a stop's record is not a stop's to
        // replace.
        Some(_) => false,
    }
}

/// Whether a stop read back says more than the store holds of it.
pub(super) fn newer(known: Option<&OrderEvidence>, stop: &StopOrder) -> bool {
    let same = matches!(known, Some(OrderEvidence::Stop(held)) if held.as_ref() == stop);
    !same && current(known, stop)
}

/// Moves `cycle`'s protection on a covering stop, where its machine
/// allows that from where it stands.
fn verified(cycle: &mut PositionCycle, covered: &CoveredStop) -> Result<(), ModelError> {
    match cycle.verified(covered) {
        Ok(()) | Err(ModelError::InvalidTransition { .. }) => Ok(()),
        Err(error) => Err(error),
    }
}

/// Where a held cycle's protection stands on the stops read back with its
/// position: the store's own as it was recorded, of those whose listing is
/// no older than what the store holds of them, else any other that covers
/// all that is held. Where none does, a cycle that was called
/// protected is called so no longer: its protection is unknown. Whether
/// its stop is placed again is its protector's to decide, on how the stop
/// ended and on who ended it, which the stop's own record says: one its
/// operator removed on purpose is not restored (ADR 0002 §10).
///
/// Answers the stop that covers it, with whose it is.
pub(super) fn protect<'s>(
    cycle: &mut PositionCycle,
    ours: &[&'s StopOrder],
    others: &[&'s StopOrder],
    snapshot: &PositionSnapshot,
) -> Result<(Coverage, Option<&'s StopOrder>), ModelError> {
    let mut gap = None;
    if let Some(recorded) = cycle.recorded_stop() {
        for stop in ours {
            match CoveredStop::ours(stop, snapshot, &recorded) {
                Ok(covered) => {
                    verified(cycle, &covered)?;
                    return Ok((Coverage::Ours, Some(stop)));
                }
                Err(why) => gap = Some(why),
            }
        }
    }
    for stop in others {
        if let Ok(covered) = CoveredStop::operators(stop, snapshot) {
            verified(cycle, &covered)?;
            return Ok((Coverage::Operators, Some(stop)));
        }
    }
    if matches!(
        cycle.protection(),
        ProtectionState::Protected | ProtectionState::ProtectedByOperator
    ) {
        cycle.move_protection(ProtectionState::ProtectionUnknown)?;
    }
    Ok((Coverage::Gap(gap), None))
}

/// The first of `stops`, none of them the store's, that covers all the
/// snapshot shows held.
pub(super) fn covering<'s>(
    stops: &[&'s StopOrder],
    snapshot: &PositionSnapshot,
) -> Option<&'s StopOrder> {
    stops
        .iter()
        .copied()
        .find(|stop| CoveredStop::operators(stop, snapshot).is_ok())
}
