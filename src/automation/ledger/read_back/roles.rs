//! Whose order a fill is of: the correlation between an intent's order, a
//! stop and the order it became, and their fills, recovered from the
//! records the store holds of a cycle's operations.

use crate::model::execution::{OperationKind, OperationRecord, OrderEvidence, OrderRecord};
use crate::model::futures::{CloseReason, FuturesFill, OrderOrigin, StopOrder};
use crate::model::{OperationId, VenueOrderId};

/// Who made a fill of a position.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Role {
    Entry,
    /// A close that a signal asked for.
    Exit,
    /// A close no signal asked for: the protector's own.
    Protective,
    /// The order a stop of the store's became.
    Stop,
    Liquidation,
    Adl,
    /// An order the store did not record.
    Operator,
}

impl Role {
    /// Why a cycle closed, by who made the fill that took the last of it.
    pub(super) const fn close_reason(self) -> CloseReason {
        match self {
            Self::Exit => CloseReason::ExitSignal,
            Self::Protective => CloseReason::Protective,
            Self::Stop => CloseReason::StopLoss,
            Self::Liquidation => CloseReason::Liquidation,
            Self::Adl => CloseReason::Adl,
            Self::Operator => CloseReason::Manual,
            // An entry's fill opens, and takes the last of nothing.
            Self::Entry => CloseReason::Unknown,
        }
    }
}

/// The venue's order IDs a cycle's operations are known by, each with its
/// operation and what a fill of it is.
#[derive(Clone, Debug, Default)]
pub(super) struct Roles {
    known: Vec<(String, OperationId, Role)>,
}

impl Roles {
    /// Learns `order`, one of `operation`'s, with the newest report of it:
    /// `stop` where the venue was just read to say more than the record,
    /// and never a report older than the record's own.
    /// An ordinary order is known by the venue's ID for it, and a stop by
    /// the order it became.
    pub(super) fn learn(
        &mut self,
        operation: &OperationRecord,
        order: &OrderRecord,
        stop: Option<&StopOrder>,
    ) {
        let id = match operation.kind() {
            OperationKind::Stop => {
                let held = match order.evidence() {
                    Some(OrderEvidence::Stop(held)) => Some(held.as_ref()),
                    _ => None,
                };
                stop.or(held)
                    .and_then(|stop| stop.triggered_order.as_ref())
                    .map(|became| became.as_str().to_string())
            }
            _ => order.venue_order_id().map(str::to_string),
        };
        let role = match operation.kind() {
            OperationKind::Entry => Role::Entry,
            OperationKind::Stop => Role::Stop,
            _ if operation.signal().is_some() => Role::Exit,
            _ => Role::Protective,
        };
        if let Some(id) = id {
            self.known.push((id, operation.id(), role));
        }
    }

    /// Whether an order of the venue's is one a cycle's operations are
    /// known by.
    pub(super) fn knows(&self, order: &VenueOrderId) -> bool {
        self.known.iter().any(|(id, _, _)| id == order.as_str())
    }

    /// The operation a fill is of, and who made it. A liquidation's and a
    /// deleveraging's fill is the venue's own, whatever order it names.
    pub(super) fn of(&self, fill: &FuturesFill) -> (Option<OperationId>, Role) {
        match fill.origin {
            OrderOrigin::Liquidation => return (None, Role::Liquidation),
            OrderOrigin::Adl => return (None, Role::Adl),
            OrderOrigin::Client => {}
        }
        self.known
            .iter()
            .find(|(id, _, _)| id == fill.venue_order_id.as_str())
            .map_or((None, Role::Operator), |(_, operation, role)| {
                (Some(*operation), *role)
            })
    }
}
