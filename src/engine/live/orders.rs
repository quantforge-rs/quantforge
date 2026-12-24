//! The order journal's writer (ALG-690): every order a command sends,
//! recorded before its request and moved by every report of it after, as
//! the rows of its lifecycle ([`OrderLifecycle`]).
//!
//! An order's request is recorded before it is sent: while the store cannot
//! take the row, the order waits and is not sent, and a store that refuses
//! it, or an operator who stops the wait, fails the order with nothing sent.
//! A row after the request is written once what the order changed is
//! recorded, until the store takes it. A row made again lands once, since
//! the journal keeps a row once by its key, and neither the order nor a
//! lookup of it is ever sent again to mend the journal
//! (`docs/storage-durability.md`, "Retrying").

use std::fmt;

use tracing::warn;

use super::LiveTradeConfig;
use super::record::{Unrecorded, Waiting, patiently};
use crate::engine::{EngineError, Interrupts};
use crate::{
    ExchangeError, ExchangeOrder, OrderLifecycle, OrderQueryRequest, OrderReport, OrderSubject,
    OrderTransition, RunJournalStore, Side, TransitionSource, now_utc_ms,
};

/// Writes orders' lifecycles into a store's order journal.
#[derive(Clone)]
pub struct OrderJournal<'a> {
    store: &'a dyn RunJournalStore,
    interrupts: Interrupts,
}

impl fmt::Debug for OrderJournal<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OrderJournal").finish_non_exhaustive()
    }
}

impl<'a> OrderJournal<'a> {
    /// Writes into `store`'s order journal. Without
    /// [`OrderJournal::with_interrupts`], only the store taking a row ends
    /// the wait for it.
    pub fn new(store: &'a dyn RunJournalStore) -> Self {
        Self {
            store,
            interrupts: Interrupts::new(),
        }
    }

    /// Ends a wait for the store once `interrupts` are asked while it
    /// waits; one asked before the wait began does not end it.
    pub fn with_interrupts(mut self, interrupts: &Interrupts) -> Self {
        self.interrupts = interrupts.clone();
        self
    }

    /// The order `subject` names, recorded `PENDING_NEW` before its request
    /// is sent. It fails, saying that nothing was sent, where the store
    /// refuses the row or the operator stops the wait for it.
    pub async fn request(&self, subject: OrderSubject) -> Result<OrderLifecycle, EngineError> {
        let (lifecycle, row) = OrderLifecycle::requested(subject, now_utc_ms());
        self.append(&row, Waiting::Request)
            .await
            .map_err(|unrecorded| {
                let (failure, when) = unrecorded.parts();
                EngineError::InvalidState(format!(
                    "order {} was not sent: the store did not take its request{when} ({failure})",
                    row.subject.client_order_id
                ))
            })?;
        Ok(lifecycle)
    }

    /// Records what `order`, the exchange's report of the order, says that
    /// the journal does not hold: the row it moves the order by, which it
    /// answers, or none where it is a duplicate or arrived late. A report
    /// the order's lifecycle refuses records nothing, and fails.
    pub async fn report(
        &self,
        lifecycle: &mut OrderLifecycle,
        order: &ExchangeOrder,
        source: TransitionSource,
    ) -> Result<Option<OrderTransition>, EngineError> {
        let row = lifecycle
            .apply(&OrderReport::of(order), source, now_utc_ms())
            .map_err(|error| {
                EngineError::InvalidState(format!(
                    "{error}; the order journal does not hold the report{}",
                    look_up(lifecycle.subject())
                ))
            })?;
        self.record(row).await
    }

    /// Records what `order`, a report of an order still on its way, says
    /// that the journal does not hold, trying once: the run waits for the
    /// order to settle, not for this row, which the order's last one makes
    /// up for. A row that is not taken is warned of.
    pub(super) fn note(
        &self,
        lifecycle: &mut OrderLifecycle,
        order: &ExchangeOrder,
        source: TransitionSource,
    ) {
        let mut moved = lifecycle.clone();
        let noted = match moved.apply(&OrderReport::of(order), source, now_utc_ms()) {
            Ok(None) => Ok(()),
            Ok(Some(row)) => self
                .store
                .append_order_transition(&row)
                .map(drop)
                .map_err(|error| error.to_string()),
            Err(error) => Err(error.to_string()),
        };
        match noted {
            Ok(()) => *lifecycle = moved,
            Err(error) => warn!(
                client_order_id = lifecycle.subject().client_order_id,
                status = %order.status,
                "the order journal did not take a report of an order on its way: {error}"
            ),
        }
    }

    /// The error the exchange's answer `error` to the order's request is:
    /// its refusal, recorded `REJECTED` with its kind, its code and the
    /// exchange's reason, where it is one; or `error` as it came, where the
    /// order may have been placed, which leaves the order `PENDING_NEW`
    /// until a lookup finds it.
    pub async fn refused(
        &self,
        lifecycle: &mut OrderLifecycle,
        error: ExchangeError,
    ) -> EngineError {
        let Some(rejection) = error.order_rejection() else {
            return EngineError::Exchange(error);
        };
        let unrecorded = match lifecycle.rejected(rejection.clone(), now_utc_ms()) {
            Ok(None) => None,
            Ok(Some(row)) => self
                .append(&row, Waiting::Report)
                .await
                .err()
                .map(|unrecorded| {
                    let (failure, when) = unrecorded.parts();
                    format!("the store did not take it{when} ({failure})")
                }),
            Err(error) => Some(error.to_string()),
        };
        EngineError::OrderRefused {
            order: lifecycle.subject().client_order_id.clone(),
            rejection,
            unrecorded,
        }
    }

    /// Every row the journal holds of the order `order` reports, with the
    /// row of what it says that they do not hold: its lifecycle resumed
    /// from the rows under `subject`'s identity, or begun at this report
    /// where the journal holds none of it, such as an order sent from
    /// elsewhere. `subject` names the order as the report does; rows the
    /// journal holds keep the run and terms they were recorded with.
    pub async fn observe(
        &self,
        subject: OrderSubject,
        order: &ExchangeOrder,
        source: TransitionSource,
    ) -> Result<Vec<OrderTransition>, EngineError> {
        let rows = self.store.list_order_transitions(&subject.identity())?;
        let (mut lifecycle, mut held) = OrderLifecycle::resumed(&rows, order.order_id.as_ref())
            .unwrap_or_else(|| (OrderLifecycle::sighted(subject), Vec::new()));
        // A lookup of the order would find what this report found: the
        // refusal names no lookup to record it by.
        let row = lifecycle
            .apply(&OrderReport::of(order), source, now_utc_ms())
            .map_err(|error| {
                EngineError::InvalidState(format!(
                    "{error}; the order journal does not hold the report"
                ))
            })?;
        held.extend(self.record(row).await?);
        Ok(held)
    }

    /// Appends `row`, where there is one, until the store takes it.
    async fn record(
        &self,
        row: Option<OrderTransition>,
    ) -> Result<Option<OrderTransition>, EngineError> {
        if let Some(row) = &row {
            self.append(row, Waiting::Report)
                .await
                .map_err(|unrecorded| unrecorded_row(row, unrecorded))?;
        }
        Ok(row)
    }

    async fn append(&self, row: &OrderTransition, waiting: Waiting) -> Result<(), Unrecorded> {
        let what = format!(
            "the {} row of order {}",
            row.to, row.subject.client_order_id
        );
        patiently(&what, waiting, &self.interrupts, || {
            self.store.append_order_transition(row).map(|_| ())
        })
        .await
    }
}

/// The market order run `run_id` sends as `client_order_id`, under the
/// identity the run records: its store's environment and, live, its
/// account.
pub(super) fn run_order(
    cfg: &LiveTradeConfig,
    run_id: &str,
    side: Side,
    client_order_id: &str,
) -> OrderSubject {
    OrderSubject {
        exchange: cfg.market.exchange,
        environment: cfg.identity.environment,
        account: cfg.identity.account.clone(),
        run_id: Some(run_id.to_string()),
        symbol: cfg.market.symbol.clone(),
        side,
        order_type: "MARKET".to_string(),
        client_order_id: client_order_id.to_string(),
    }
}

/// Whether `order` is the one `row` is of: by the exchange's ID for it,
/// where the row has one, or else by its client ID.
pub(super) fn is_of(row: &OrderTransition, order: &ExchangeOrder) -> bool {
    match &row.venue_order_id {
        Some(id) => order.order_id.as_ref() == Some(id),
        None => order.client_order_id.as_ref() == Some(&row.subject.client_order_id),
    }
}

/// The lookup that finds the order `row` is of.
pub(super) fn lookup(row: &OrderTransition) -> OrderQueryRequest {
    OrderQueryRequest {
        symbol: row.subject.symbol.clone(),
        order_id: row.venue_order_id.clone(),
        client_order_id: match &row.venue_order_id {
            Some(_) => None,
            None => Some(row.subject.client_order_id.clone()),
        },
    }
}

/// The failure of a row after an order's request, with the lookup that
/// records the order as the exchange holds it.
fn unrecorded_row(row: &OrderTransition, unrecorded: Unrecorded) -> EngineError {
    let (failure, when) = unrecorded.parts();
    EngineError::InvalidState(format!(
        "the store did not take the {} row of order {}{when} ({failure}){}",
        row.to,
        row.subject.client_order_id,
        look_up(&row.subject)
    ))
}

/// How an operator records an order the journal is missing a row of.
fn look_up(subject: &OrderSubject) -> String {
    format!(
        ": `monitor order-history --symbol {} --client-order-id {}` records it as the exchange \
         holds it",
        subject.symbol, subject.client_order_id
    )
}
