//! An order's lifecycle (ALG-690): each report an exchange gives of an
//! order, applied in turn, moves it along the parity matrix's `spot_order`
//! machine ([`OrderStatus`]) and leaves an [`OrderTransition`], a row of the
//! order journal, where it tells something new.
//!
//! - **A row before the request.** An order is `PENDING_NEW` from the
//!   moment it is recorded, before its request; the exchange's answer, a
//!   lookup, or its refusal moves it from there.
//! - **Cumulative, never added up twice.** A report states how much of the
//!   order has executed in all, and what that cost in the quote asset; a
//!   row records those totals as reported. A report that says no more than
//!   the last row is a duplicate, and one that says less arrived late:
//!   neither leaves a row, so a report delivered twice, or a poll that
//!   overtakes another, never counts a fill twice.
//! - **One row per point.** A row is told apart from every other by its
//!   [`OrderTransition::key`], so a row appended again after an append
//!   whose outcome is unknown is kept once.
//! - **Exact.** The average price is the quote total over the executed
//!   total, exact to [`AVERAGE_PRICE_PLACES`] places and rounded half to
//!   even beyond them.
//! - **Refusals verbatim.** A refused order's row carries the refusal's
//!   kind in the exchange error vocabulary, the exchange's code, and its
//!   reason word for word ([`OrderRejection`]).
//!
//! A row whose state is the one before records more of the order filled:
//! the machine has no such move, and needs none.

use std::fmt;
use std::str::FromStr;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use super::{ExchangeOrder, OrderStatus, Side};
use crate::model::exact::Exact;
use crate::model::{
    Environment, ExchangeId, ModelError, Symbol, TimestampMs, VenueAccountId, VenueOrderId,
};

/// How many places an average price is exact to; beyond them it is
/// rounded half to even.
pub const AVERAGE_PRICE_PLACES: u32 = 12;

/// What reported a transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TransitionSource {
    /// The order recorded before its request, which nothing has answered.
    Request,
    /// The exchange's answer to a request for the order: its placement,
    /// its cancel, or its refusal.
    Answer,
    /// A lookup of the order.
    Query,
    /// A report the exchange pushed on the account's stream.
    Stream,
    /// A dry run's simulated answer, which no exchange gave.
    Simulation,
}

impl TransitionSource {
    pub const ALL: [Self; 5] = [
        Self::Request,
        Self::Answer,
        Self::Query,
        Self::Stream,
        Self::Simulation,
    ];

    /// `request`, `answer`, `query`, `stream` or `simulation`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Request => "request",
            Self::Answer => "answer",
            Self::Query => "query",
            Self::Stream => "stream",
            Self::Simulation => "simulation",
        }
    }
}

impl fmt::Display for TransitionSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TransitionSource {
    type Err = ModelError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|source| source.as_str() == value)
            .ok_or_else(|| ModelError::InvalidIdentifier {
                what: "transition source",
                value: value.to_string(),
                rule: "request, answer, query, stream or simulation",
            })
    }
}

/// An order as the journal names it: where it was sent, under which
/// account, for which run, and what it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderSubject {
    pub exchange: ExchangeId,
    /// The environment of the store that recorded it; `None` for a store
    /// bound to none.
    pub environment: Option<Environment>,
    /// The account it was sent from; `None` for a dry run's.
    pub account: Option<VenueAccountId>,
    /// The run that sent it; `None` for an operator's order.
    pub run_id: Option<String>,
    pub symbol: Symbol,
    pub side: Side,
    /// The order's type as the exchange names it: `MARKET` or `LIMIT`.
    pub order_type: String,
    pub client_order_id: String,
}

impl OrderSubject {
    /// What names the order in the journal.
    pub fn identity(&self) -> OrderIdentity {
        OrderIdentity {
            exchange: self.exchange,
            environment: self.environment,
            account: self.account.clone(),
            symbol: self.symbol.clone(),
            client_order_id: self.client_order_id.clone(),
        }
    }
}

/// What names one order in the journal: where it was sent, from which
/// account, its symbol and its client order ID. Two accounts may give their
/// orders the same client ID, and so may two exchanges; neither reads the
/// other's rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderIdentity {
    pub exchange: ExchangeId,
    pub environment: Option<Environment>,
    pub account: Option<VenueAccountId>,
    pub symbol: Symbol,
    pub client_order_id: String,
}

impl OrderIdentity {
    /// The orders it is one of: those of its market that its account
    /// placed.
    pub fn scope(&self) -> OrderScope {
        OrderScope {
            exchange: self.exchange,
            environment: self.environment,
            account: self.account.clone(),
            symbol: self.symbol.clone(),
        }
    }
}

/// Where orders of the journal were sent, and from which account: every
/// order of one market that one account placed. What names one of them is
/// an [`OrderIdentity`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderScope {
    pub exchange: ExchangeId,
    pub environment: Option<Environment>,
    pub account: Option<VenueAccountId>,
    pub symbol: Symbol,
}

impl OrderScope {
    /// The order of this scope whose client ID is `client_order_id`.
    pub fn order(&self, client_order_id: &str) -> OrderIdentity {
        OrderIdentity {
            exchange: self.exchange,
            environment: self.environment,
            account: self.account.clone(),
            symbol: self.symbol.clone(),
            client_order_id: client_order_id.to_string(),
        }
    }
}

/// Why an exchange refused an order, which then never rested or filled:
/// the refusal's kind in the exchange error vocabulary, such as
/// `insufficient_balance`, the exchange's own code where it sent one, and
/// its reason, word for word.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderRejection {
    pub kind: String,
    pub code: Option<i64>,
    pub reason: String,
}

impl fmt::Display for OrderRejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.code {
            Some(code) => write!(f, "{} (code {code}): {}", self.kind, self.reason),
            None => write!(f, "{}: {}", self.kind, self.reason),
        }
    }
}

/// One row of the order journal: the state an order moved to, from the
/// one before, with how much of it had executed then.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderTransition {
    pub subject: OrderSubject,
    /// The exchange's ID for the order, once an answer has carried it.
    pub venue_order_id: Option<VenueOrderId>,
    /// The state before; `None` where this is the first row the journal
    /// holds of the order, as for one it met first in a lookup.
    pub from: Option<OrderStatus>,
    pub to: OrderStatus,
    /// How much of the order had executed in all, in the base asset.
    pub executed_qty: Decimal,
    /// What it had executed for in all, in the quote asset, where the
    /// report said.
    pub cumulative_quote_qty: Option<Decimal>,
    /// The quote total over the executed total, where both are known and
    /// something executed.
    pub average_price: Option<Decimal>,
    pub rejection: Option<OrderRejection>,
    pub source: TransitionSource,
    /// When the exchange says the change took place, where it said.
    pub venue_time_ms: Option<TimestampMs>,
    pub recorded_at_ms: TimestampMs,
}

impl OrderTransition {
    /// What tells the row apart from every other the journal holds, so
    /// that one appended twice is kept once. Its order is named by where
    /// it was sent, and then, once the exchange has given the order an ID,
    /// by that ID, the state and how much had executed, which no two rows
    /// of one order share; before that, by its client ID, the state and
    /// the moment the row was recorded, since an exchange takes a client ID
    /// again once the order that had it is final.
    pub fn key(&self) -> String {
        let subject = &self.subject;
        let environment = subject.environment.map_or("-", Environment::as_str);
        let account = match &subject.account {
            None => "-".to_string(),
            Some(VenueAccountId::Venue(id)) => format!("venue:{}", id.as_str()),
            Some(VenueAccountId::KeyFingerprint(key)) => format!("key:{}", key.as_str()),
        };
        let point = match &self.venue_order_id {
            Some(id) => format!(
                "order:{}|{}|{}",
                id.as_str(),
                self.to.as_str(),
                self.executed_qty.normalize()
            ),
            None => format!(
                "client:{}|{}|{}",
                subject.client_order_id,
                self.to.as_str(),
                self.recorded_at_ms
            ),
        };
        format!(
            "{}|{environment}|{account}|{}|{point}",
            subject.exchange.as_str(),
            subject.symbol
        )
    }
}

/// What one report of an exchange says of an order, in the terms its
/// lifecycle moves by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderReport {
    pub status: OrderStatus,
    pub venue_order_id: Option<VenueOrderId>,
    /// How much has executed in all, where the report said.
    pub executed_qty: Option<Decimal>,
    /// What that cost in the quote asset in all, where the report said.
    pub cumulative_quote_qty: Option<Decimal>,
    pub venue_time_ms: Option<TimestampMs>,
}

impl OrderReport {
    /// What an exchange's report of an order says.
    pub fn of(order: &ExchangeOrder) -> Self {
        Self {
            status: order.status,
            venue_order_id: order.order_id.clone(),
            executed_qty: order.executed_qty,
            cumulative_quote_qty: order.cumulative_quote_qty,
            venue_time_ms: order.transact_time_ms,
        }
    }
}

/// An order as the journal holds it: what it is, and where its last row
/// left it. Each report applied to it answers the row it moves by, or none
/// where the report says nothing new.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderLifecycle {
    subject: OrderSubject,
    venue_order_id: Option<VenueOrderId>,
    /// The state of the last row, and how much had executed then.
    last: Option<(OrderStatus, Decimal)>,
}

impl OrderLifecycle {
    /// An order about to be sent, and its first row: `PENDING_NEW`, with
    /// nothing executed, recorded before its request.
    pub fn requested(
        subject: OrderSubject,
        recorded_at_ms: TimestampMs,
    ) -> (Self, OrderTransition) {
        let row = OrderTransition {
            subject: subject.clone(),
            venue_order_id: None,
            from: None,
            to: OrderStatus::INITIAL,
            executed_qty: Decimal::ZERO,
            cumulative_quote_qty: None,
            average_price: None,
            rejection: None,
            source: TransitionSource::Request,
            venue_time_ms: None,
            recorded_at_ms,
        };
        let lifecycle = Self {
            subject,
            venue_order_id: None,
            last: Some((OrderStatus::INITIAL, Decimal::ZERO)),
        };
        (lifecycle, row)
    }

    /// An order the journal holds nothing of, such as one sent from
    /// elsewhere and met first in a lookup: its first row has no state
    /// before it.
    pub fn sighted(subject: OrderSubject) -> Self {
        Self {
            subject,
            venue_order_id: None,
            last: None,
        }
    }

    /// The order a report of `venue_order_id` is about, among `rows`, the
    /// rows the journal holds under one client ID, oldest first, and the
    /// rows of it. Those are the rows with that venue ID, after the
    /// `PENDING_NEW` its first answer moved it from; where no row has the
    /// ID, it is an order recorded and not yet answered, when the last row
    /// is one; and `None` where it is neither, an order the journal has
    /// not met. The order stands where the row furthest along left it: two
    /// writers' rows may land out of the order of its life.
    pub fn resumed(
        rows: &[OrderTransition],
        venue_order_id: Option<&VenueOrderId>,
    ) -> Option<(Self, Vec<OrderTransition>)> {
        let first = venue_order_id.and_then(|id| {
            rows.iter()
                .position(|row| row.venue_order_id.as_ref() == Some(id))
        });
        let held: Vec<OrderTransition> = match first {
            Some(first) => {
                let request = (rows[first].from == Some(OrderStatus::INITIAL))
                    .then(|| {
                        rows[..first]
                            .iter()
                            .rev()
                            .find(|row| row.venue_order_id.is_none())
                    })
                    .flatten()
                    .filter(|row| row.to == OrderStatus::INITIAL);
                request
                    .into_iter()
                    .chain(
                        rows[first..]
                            .iter()
                            .filter(|row| row.venue_order_id.as_ref() == venue_order_id),
                    )
                    .cloned()
                    .collect()
            }
            None => {
                let last = rows.last()?;
                if last.venue_order_id.is_some() || last.to != OrderStatus::INITIAL {
                    return None;
                }
                vec![last.clone()]
            }
        };
        let last = held
            .iter()
            .max_by_key(|row| (rank(row.to), row.executed_qty))?;
        let lifecycle = Self {
            subject: last.subject.clone(),
            venue_order_id: last.venue_order_id.clone(),
            last: Some((last.to, last.executed_qty)),
        };
        Some((lifecycle, held))
    }

    pub fn subject(&self) -> &OrderSubject {
        &self.subject
    }

    pub fn venue_order_id(&self) -> Option<&VenueOrderId> {
        self.venue_order_id.as_ref()
    }

    /// The state of the last row, where there is one.
    pub fn status(&self) -> Option<OrderStatus> {
        self.last.map(|(status, _)| status)
    }

    /// How much had executed at the last row, where there is one.
    pub fn executed_qty(&self) -> Option<Decimal> {
        self.last.map(|(_, executed)| executed)
    }

    /// Applies `report`: the row it moves the order by, or `None` where it
    /// says nothing the journal does not hold, being a duplicate or late.
    /// A report the machine has no move for, or that contradicts itself or
    /// the rows before it, is refused, and changes nothing.
    pub fn apply(
        &mut self,
        report: &OrderReport,
        source: TransitionSource,
        recorded_at_ms: TimestampMs,
    ) -> Result<Option<OrderTransition>, ModelError> {
        let to = report.status;
        if to == OrderStatus::Unknown {
            return Err(self.refused(
                "the exchange reported a status that is none of an order's states".to_string(),
            ));
        }
        if let (Some(known), Some(reported)) = (&self.venue_order_id, &report.venue_order_id)
            && known != reported
        {
            return Err(self.refused(format!(
                "the report is of venue order {reported}, but this order is venue order {known}"
            )));
        }
        let executed = match report.executed_qty {
            Some(executed) => executed,
            // An order in one of these states has executed nothing: its
            // first fill makes it partially filled, or final.
            None if !can_have_fills(to) => Decimal::ZERO,
            None => {
                return Err(self.refused(format!(
                    "the exchange reported it {to} without saying how much of it executed"
                )));
            }
        };
        if executed < Decimal::ZERO {
            return Err(self.refused(format!("the report has {executed} executed")));
        }
        if let Some(quote) = report.cumulative_quote_qty
            && quote < Decimal::ZERO
        {
            return Err(self.refused(format!("the report has it executed for {quote}")));
        }
        match to {
            OrderStatus::PendingNew | OrderStatus::New | OrderStatus::Rejected
                if !executed.is_zero() =>
            {
                return Err(self.refused(format!(
                    "the report has it {to} with {executed} executed: an order with fills is \
                     partially filled or final"
                )));
            }
            OrderStatus::PartiallyFilled | OrderStatus::Filled if executed.is_zero() => {
                return Err(self.refused(format!("the report has it {to} with nothing executed")));
            }
            _ => {}
        }
        if let Some((status, held)) = self.last {
            if executed < held {
                return Ok(None);
            }
            if executed == held && (to == status || rank(to) < rank(status)) {
                return Ok(None);
            }
            if status.is_terminal() {
                return Err(self.refused(format!(
                    "it is {status} with {held} executed, and a final order moves no more, but \
                     the report has it {to} with {executed} executed"
                )));
            }
            if to != status && !status.can_move_to(to) {
                return Err(self.refused(format!("it is {status}, which never moves to {to}")));
            }
        }
        if self.venue_order_id.is_none() {
            self.venue_order_id = report.venue_order_id.clone();
        }
        let row = OrderTransition {
            subject: self.subject.clone(),
            venue_order_id: self.venue_order_id.clone(),
            from: self.status(),
            to,
            executed_qty: executed,
            cumulative_quote_qty: report.cumulative_quote_qty,
            average_price: average_price(executed, report.cumulative_quote_qty),
            rejection: None,
            source,
            venue_time_ms: report.venue_time_ms,
            recorded_at_ms,
        };
        self.last = Some((to, executed));
        Ok(Some(row))
    }

    /// The exchange's refusal of the order's request, which placed
    /// nothing: `PENDING_NEW` to `REJECTED`, carrying why. `None` where the
    /// journal holds the refusal already.
    pub fn rejected(
        &mut self,
        rejection: OrderRejection,
        recorded_at_ms: TimestampMs,
    ) -> Result<Option<OrderTransition>, ModelError> {
        match self.status() {
            Some(OrderStatus::PendingNew) => {}
            Some(OrderStatus::Rejected) => return Ok(None),
            Some(status) => {
                return Err(self.refused(format!(
                    "it is {status}, so its request was answered, and no refusal can follow: \
                     {rejection}"
                )));
            }
            None => {
                return Err(self.refused(format!(
                    "the journal holds no request of it for a refusal to answer: {rejection}"
                )));
            }
        }
        let row = OrderTransition {
            subject: self.subject.clone(),
            venue_order_id: self.venue_order_id.clone(),
            from: Some(OrderStatus::PendingNew),
            to: OrderStatus::Rejected,
            executed_qty: Decimal::ZERO,
            cumulative_quote_qty: None,
            average_price: None,
            rejection: Some(rejection),
            source: TransitionSource::Answer,
            venue_time_ms: None,
            recorded_at_ms,
        };
        self.last = Some((OrderStatus::Rejected, Decimal::ZERO));
        Ok(Some(row))
    }

    fn refused(&self, reason: String) -> ModelError {
        let order = match &self.venue_order_id {
            Some(id) => format!("{} (venue order {id})", self.subject.client_order_id),
            None => self.subject.client_order_id.clone(),
        };
        ModelError::OrderReport { order, reason }
    }
}

/// Whether an order in `status` may have executed something.
fn can_have_fills(status: OrderStatus) -> bool {
    !matches!(
        status,
        OrderStatus::PendingNew | OrderStatus::New | OrderStatus::Rejected
    )
}

/// How far along the machine a state is: a report of a state nearer the
/// start, with no more executed, arrived late.
fn rank(status: OrderStatus) -> u8 {
    match status {
        OrderStatus::PendingNew | OrderStatus::Unknown => 0,
        OrderStatus::New => 1,
        OrderStatus::PartiallyFilled => 2,
        OrderStatus::Filled
        | OrderStatus::Canceled
        | OrderStatus::Rejected
        | OrderStatus::Expired => 3,
    }
}

/// `quote ÷ executed`, exact to [`AVERAGE_PRICE_PLACES`] places and
/// rounded half to even beyond them; `None` where nothing executed, the
/// quote total is not known, or no `Decimal` holds the price.
pub fn average_price(executed: Decimal, quote: Option<Decimal>) -> Option<Decimal> {
    if executed.is_zero() {
        return None;
    }
    Exact::magnitude(quote?)
        .over(&Exact::magnitude(executed))?
        .rounded(AVERAGE_PRICE_PLACES)
}
