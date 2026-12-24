//! What a live run's journal compared with its exchange came to (QUA-364):
//! each place where the two differ ([`Drift`]), of which class, and what is
//! done about it. A run is compared as it starts, and again once it may
//! have missed something, always before its strategy is asked anything
//! more. Each comparison is a row of the run's account log
//! ([`super::AccountEvent::Reconciliation`]), so what a run was stopped for,
//! or what was mended, is there after it.
//!
//! - **What can mean one thing only is mended.** What the run's own order
//!   executed is adopted into its position, and what became of an order is
//!   recorded in the order journal.
//! - **What can mean more than one halts the run.** It sends nothing over
//!   it, and the drift says what an operator can do.

use std::fmt;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use super::{ExchangeOrder, OrderStatus, OrderTransition, Side, VenueOrderId};

/// One comparison of a live run's journal with what its exchange holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reconciliation {
    pub trigger: ReconciliationTrigger,
    /// What the run's position was once it was made, in the base asset.
    pub position_qty: Decimal,
    /// Where the two differed, in the order found; none where they agree.
    pub drifts: Vec<Drift>,
}

/// What a run was compared for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ReconciliationTrigger {
    /// The run started, or was resumed.
    Start,
    /// The exchange's stream of the account came up after the run had gone
    /// on without it.
    Reconnect,
    /// An order of the run executed that the run had not sent itself since
    /// it started, such as a close of its position by an operator.
    Execution,
}

/// One place where a run's journal and its exchange differ.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Drift {
    pub class: DriftClass,
    pub action: DriftAction,
    /// The order it is about, where it is about one.
    pub order: Option<DriftOrder>,
    /// What differs, in words.
    pub detail: String,
    /// What an operator can do about it, where the run halts for it.
    pub remedy: Option<String>,
}

/// What kind of difference a drift is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DriftClass {
    /// The journal lacks something of an order. It has as open one that is
    /// not open at the exchange: it filled, was cancelled, expired, or never
    /// got there. Or no closed trade holds what one of the run's sold.
    OrderMissing,
    /// The exchange has an order that nobody told the run of: one the
    /// journal does not hold, which rests on its books or sold since the
    /// run's entry, or one of the run's own that somebody else sent while
    /// the run went on.
    OrderUnknown,
    /// What an order of the run's own leaves is not known: it has not
    /// ended, long after it was sent, or the exchange reports what the
    /// journal's rows of it cannot take.
    OrderUnsettled,
    /// The run's position is not what the run's orders left, or the account
    /// holds less of the base asset, by more than dust.
    PositionMismatch,
}

/// What is done about a drift.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DriftAction {
    /// The run's position takes what the order executed.
    Adopt,
    /// The order journal takes what became of the order.
    Record,
    /// Nothing: there is nothing to mend.
    Note,
    /// The run halts, and an operator settles it.
    Halt,
}

/// The order a drift is about, as far as it is known.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriftOrder {
    pub client_order_id: Option<String>,
    pub venue_order_id: Option<VenueOrderId>,
    pub side: Side,
    pub status: Option<OrderStatus>,
    /// How much of it had executed in all, in the base asset.
    pub executed_qty: Option<Decimal>,
}

impl Reconciliation {
    /// Whether the run halts for any of the drifts.
    pub fn halts(&self) -> bool {
        self.drifts.iter().any(Drift::halts)
    }
}

impl Drift {
    pub fn halts(&self) -> bool {
        self.action == DriftAction::Halt
    }
}

/// What differs, and what an operator can do about it.
impl fmt::Display for Drift {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.detail)?;
        match &self.remedy {
            Some(remedy) => write!(f, ": {remedy}"),
            None => Ok(()),
        }
    }
}

impl DriftOrder {
    /// `order`, as the exchange reported it.
    pub fn reported(order: &ExchangeOrder) -> Self {
        Self {
            client_order_id: order.client_order_id.clone(),
            venue_order_id: order.order_id.clone(),
            side: order.side,
            status: Some(order.status),
            executed_qty: order.executed_qty,
        }
    }

    /// The order of `row`, as the order journal has it there.
    pub fn journaled(row: &OrderTransition) -> Self {
        Self {
            client_order_id: Some(row.subject.client_order_id.clone()),
            venue_order_id: row.venue_order_id.clone(),
            side: row.subject.side,
            status: Some(row.to),
            executed_qty: Some(row.executed_qty),
        }
    }
}

/// The order as an operator finds it: its side, its client order ID and the
/// exchange's own ID for it.
impl fmt::Display for DriftOrder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.client_order_id, &self.venue_order_id) {
            (Some(client), Some(venue)) => {
                write!(f, "{} order {client} (venue order {venue})", self.side)
            }
            (Some(client), None) => write!(f, "{} order {client}", self.side),
            (None, Some(venue)) => write!(f, "{} venue order {venue}", self.side),
            (None, None) => write!(f, "{} order without an ID", self.side),
        }
    }
}

impl ReconciliationTrigger {
    /// `start`, `reconnect` or `execution`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Reconnect => "reconnect",
            Self::Execution => "execution",
        }
    }
}

impl fmt::Display for ReconciliationTrigger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl DriftClass {
    /// `order_missing`, `order_unknown`, `order_unsettled` or
    /// `position_mismatch`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OrderMissing => "order_missing",
            Self::OrderUnknown => "order_unknown",
            Self::OrderUnsettled => "order_unsettled",
            Self::PositionMismatch => "position_mismatch",
        }
    }
}

impl fmt::Display for DriftClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl DriftAction {
    /// `adopt`, `record`, `note` or `halt`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Adopt => "adopt",
            Self::Record => "record",
            Self::Note => "note",
            Self::Halt => "halt",
        }
    }
}

impl fmt::Display for DriftAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(client: Option<&str>, venue: Option<&str>) -> DriftOrder {
        DriftOrder {
            client_order_id: client.map(str::to_string),
            venue_order_id: venue.map(|id| VenueOrderId::new(id).expect("an order id")),
            side: Side::Sell,
            status: None,
            executed_qty: None,
        }
    }

    #[test]
    fn an_order_is_named_by_the_ids_it_has() {
        for (named, expected) in [
            (
                order(Some("web-1"), Some("7")),
                "SELL order web-1 (venue order 7)",
            ),
            (order(Some("web-1"), None), "SELL order web-1"),
            (order(None, Some("7")), "SELL venue order 7"),
            (order(None, None), "SELL order without an ID"),
        ] {
            assert_eq!(named.to_string(), expected);
        }
    }

    #[test]
    fn a_reconciliation_halts_where_any_of_its_drifts_does() {
        let drift = |action| Drift {
            class: DriftClass::OrderMissing,
            action,
            order: None,
            detail: "it differs".to_string(),
            remedy: (action == DriftAction::Halt).then(|| "settle it".to_string()),
        };
        let reconciled = |drifts| Reconciliation {
            trigger: ReconciliationTrigger::Start,
            position_qty: Decimal::ZERO,
            drifts,
        };
        let mended = [DriftAction::Adopt, DriftAction::Record, DriftAction::Note].map(drift);
        assert!(!reconciled(Vec::new()).halts());
        assert!(!reconciled(mended.to_vec()).halts());
        let halted = [mended.to_vec(), vec![drift(DriftAction::Halt)]].concat();
        assert!(reconciled(halted).halts());
        assert_eq!(drift(DriftAction::Adopt).to_string(), "it differs");
        assert_eq!(
            drift(DriftAction::Halt).to_string(),
            "it differs: settle it"
        );
    }
}
