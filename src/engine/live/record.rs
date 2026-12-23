//! What a filled order leaves in its run's journal: the run's state with
//! the position the fill left, the order event, and for an exit the closed
//! trade. Each is written until the store takes it. A store that cannot
//! answer is waited out, and only the operator ends the wait, by an
//! interrupt asked while it waits; an append whose outcome is unknown is
//! looked for before it is made again, though one that the PostgreSQL
//! server commits after the look is then journaled twice; and the order is
//! never sent again, only its journal written again
//! (`docs/storage-durability.md`, "Retrying").

use std::fmt;
use std::time::Duration;

use tracing::warn;

use crate::engine::{EngineError, Interrupts};
use crate::{
    BotRunState, ClosedTrade, ExchangeOrder, ExecutionMode, RunJournalStore, StorageError,
    StorageErrorKind,
};

/// How long the first wait before a write is made again lasts; each wait
/// after it lasts twice as long, up to `LONGEST_PAUSE`.
const FIRST_PAUSE: Duration = Duration::from_secs(1);

/// The longest wait between two tries of a write.
const LONGEST_PAUSE: Duration = Duration::from_secs(8);

/// How many of a run's newest order events or closed trades are read to
/// find out whether a write whose outcome is unknown landed: it would be
/// the newest.
const NEWEST: usize = 20;

/// Writes what a filled order leaves in a run's journal, until the store
/// takes it. `trade run` and `trade close` write through it, so that a
/// store failing as an order fills never leaves the run without the
/// position the venue now holds, and never sends the order twice.
#[derive(Clone)]
pub struct FillJournal<'a> {
    store: &'a dyn RunJournalStore,
    interrupts: Interrupts,
}

impl fmt::Debug for FillJournal<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FillJournal").finish_non_exhaustive()
    }
}

/// Why a write was not taken.
pub(super) enum Unrecorded {
    /// The store refused it for good.
    Refused(StorageError),
    /// The store could not take it before the operator stopped the wait.
    Stopped(StorageError),
}

impl Unrecorded {
    /// The store's failure, and when the wait ended where the operator
    /// ended it.
    pub(super) fn parts(self) -> (StorageError, &'static str) {
        match self {
            Self::Refused(failure) => (failure, ""),
            Self::Stopped(failure) => (failure, " before the run was stopped"),
        }
    }
}

/// What a write is waited for, which its warning says: what waits on it.
#[derive(Clone, Copy, Debug)]
pub(super) enum Waiting {
    /// What a filled order left: the order is never sent again.
    Filled,
    /// An order's request: the order is not sent before the store takes it.
    Request,
    /// What the exchange reported of an order: the exchange is not asked
    /// again.
    Report,
}

impl<'a> FillJournal<'a> {
    /// Writes into `store`'s run journal. Without
    /// [`FillJournal::with_interrupts`], only the store taking a write ends
    /// the wait for it.
    pub fn new(store: &'a dyn RunJournalStore) -> Self {
        Self {
            store,
            interrupts: Interrupts::new(),
        }
    }

    /// Ends a wait for the store once `interrupts` are asked while it
    /// waits: the write then fails naming the order, which the journal does
    /// not hold. One asked before the wait began, while the order was on
    /// its way, does not end it.
    pub fn with_interrupts(mut self, interrupts: &Interrupts) -> Self {
        self.interrupts = interrupts.clone();
        self
    }

    /// Saves `state`, the run with the position `order` left, until the
    /// store takes it. A save writes the whole state, so one made again
    /// after an unknown outcome lands the same. A store that refuses it for
    /// good, or a run stopped before the store could take it, fails with a
    /// message that names the order, which the run's journal then does not
    /// hold.
    pub async fn save_state(
        &self,
        state: &BotRunState,
        order: &ExchangeOrder,
    ) -> Result<(), EngineError> {
        let saved = patiently(
            "the run's position",
            Waiting::Filled,
            &self.interrupts,
            || self.store.save_run_state(state),
        )
        .await;
        saved.map_err(|unrecorded| {
            let (failure, when) = unrecorded.parts();
            // A live run finds the order by its request as it starts
            // ([`super::reconcile`]); no exchange has a simulated one.
            let then = match state.execution_mode {
                ExecutionMode::Live => {
                    ": start the run again, which takes it from the exchange, before a `trade \
                     close` acts on the record"
                }
                ExecutionMode::DryRun => "",
            };
            EngineError::InvalidState(format!(
                "order {} executed, but the store did not take the run's new position{when} \
                 ({failure}); run {} does not record it{then}",
                named(order),
                state.run_id
            ))
        })
    }

    /// Appends `order` to run `run_id`'s order events, unless it is there:
    /// `first` is how the append made as the order filled ended, and an
    /// append whose outcome is unknown is looked for before it is made
    /// again.
    pub async fn append_order_event(
        &self,
        run_id: &str,
        order: &ExchangeOrder,
        first: Result<(), StorageError>,
    ) -> Result<(), EngineError> {
        let mut first = Some(first);
        // Once an append's outcome is unknown, the event may be there.
        let mut unknown = false;
        let appended = patiently("the order event", Waiting::Filled, &self.interrupts, || {
            let answer = match first.take() {
                Some(answer) => answer,
                None => {
                    if unknown {
                        // Without an ID the event cannot be told from
                        // another, so it is never found: it is not appended
                        // again but left to reconcile.
                        if order.client_order_id.is_none() && order.order_id.is_none() {
                            return Err(StorageError::InvalidArgument(
                                "its first append's outcome is unknown, and the order carries \
                                 no ID to find its event by"
                                    .to_string(),
                            ));
                        }
                        if self.holds_event(run_id, order, NEWEST)? {
                            return Ok(());
                        }
                    }
                    self.store.append_order_event(run_id, order)
                }
            };
            unknown = unknown || is_unknown(&answer);
            answer
        })
        .await;
        appended.map_err(|unrecorded| {
            let (failure, when) = unrecorded.parts();
            EngineError::InvalidState(format!(
                "order executed but journaling the order event failed{when} ({failure}); \
                 reconcile manually with `monitor status`"
            ))
        })
    }

    /// Appends `trade`, the round trip `order` closed, to run `run_id`'s
    /// closed trades, unless it is there: one whose outcome is unknown is
    /// looked for before it is made again.
    pub async fn append_closed_trade(
        &self,
        run_id: &str,
        order: &ExchangeOrder,
        trade: &ClosedTrade,
    ) -> Result<(), EngineError> {
        // Once an append's outcome is unknown, the trade may be there.
        let mut unknown = false;
        let appended = patiently(
            "the closed trade",
            Waiting::Filled,
            &self.interrupts,
            || {
                if unknown && self.holds_trade(run_id, trade)? {
                    return Ok(());
                }
                let answer = self.store.append_closed_trade(run_id, trade);
                unknown = unknown || is_unknown(&answer);
                answer
            },
        )
        .await;
        appended.map_err(|unrecorded| {
            let (failure, when) = unrecorded.parts();
            EngineError::InvalidState(format!(
                "order {} executed and the run's position is recorded, but journaling the \
                 closed trade failed{when} ({failure}); reconcile manually with `monitor trades`",
                named(order)
            ))
        })
    }

    /// Whether `order` is among the run's `newest` order events: by the
    /// exchange's ID for it, or by its client order ID where one of the two
    /// lacks the other. An exchange takes a client ID again once the order
    /// that had it is final.
    pub(super) fn holds_event(
        &self,
        run_id: &str,
        order: &ExchangeOrder,
        newest: usize,
    ) -> Result<bool, StorageError> {
        let events = self.store.list_order_events(run_id, newest)?;
        Ok(events
            .iter()
            .any(|event| match (&order.order_id, &event.order_id) {
                (Some(ours), Some(theirs)) => ours == theirs,
                _ => {
                    order.client_order_id.is_some()
                        && event.client_order_id == order.client_order_id
                }
            }))
    }

    /// Whether the round trip `order` closed is among the run's `newest`
    /// closed trades.
    pub(super) fn holds_exit(
        &self,
        run_id: &str,
        order: &ExchangeOrder,
        newest: usize,
    ) -> Result<bool, StorageError> {
        let trades = self.store.list_closed_trades(run_id, newest)?;
        Ok(order.order_id.is_some()
            && trades
                .iter()
                .any(|trade| trade.exit_order_id == order.order_id))
    }

    /// Whether `trade` is among the run's newest closed trades.
    fn holds_trade(&self, run_id: &str, trade: &ClosedTrade) -> Result<bool, StorageError> {
        let trades = self.store.list_closed_trades(run_id, NEWEST)?;
        Ok(trades.contains(trade))
    }
}

/// What a filled order's records came to: `first`'s failure, or `then`'s
/// where only it failed, or both in one where both did, so that neither
/// hides the other.
pub(super) fn together(
    first: Result<(), EngineError>,
    then: Result<(), EngineError>,
) -> Result<(), EngineError> {
    match (first, then) {
        (Ok(()), then) => then,
        (Err(first), Ok(())) => Err(first),
        (Err(first), Err(then)) => Err(EngineError::InvalidState(format!(
            "{}; and {}",
            stated(first),
            stated(then)
        ))),
    }
}

/// What `error` says, without the words an invalid state opens with.
fn stated(error: EngineError) -> String {
    match error {
        EngineError::InvalidState(reason) => reason,
        other => other.to_string(),
    }
}

/// Makes `attempt` until it lands, again after a pause while the store
/// cannot answer or its outcome is unknown, each pause longer than the
/// last, warning each time of what waits on it; `interrupts` asked while it
/// waits end the wait, and any other failure ends it at once.
pub(super) async fn patiently(
    what: &str,
    waiting: Waiting,
    interrupts: &Interrupts,
    mut attempt: impl FnMut() -> Result<(), StorageError>,
) -> Result<(), Unrecorded> {
    // Counted before the first attempt: one asked while the order was on
    // its way stops the run once its fill is recorded, and not this wait.
    let seen = interrupts.count();
    let mut pause = FIRST_PAUSE;
    loop {
        let failure = match attempt() {
            Ok(()) => return Ok(()),
            Err(failure) if worth_another_try(&failure) => failure,
            Err(failure) => return Err(Unrecorded::Refused(failure)),
        };
        let seconds = pause.as_secs();
        match waiting {
            Waiting::Filled => warn!(
                kind = %failure.kind(),
                error = %failure,
                "the store could not take {what}, which a filled order left; trying again in \
                 {seconds} s, without sending the order again"
            ),
            Waiting::Request => warn!(
                kind = %failure.kind(),
                error = %failure,
                "the store could not take {what}; trying again in {seconds} s, and the order is \
                 not sent before it does"
            ),
            Waiting::Report => warn!(
                kind = %failure.kind(),
                error = %failure,
                "the store could not take {what}; trying again in {seconds} s, without asking the \
                 exchange again"
            ),
        }
        tokio::select! {
            () = tokio::time::sleep(pause) => {}
            () = interrupts.more_than(seen) => return Err(Unrecorded::Stopped(failure)),
        }
        pause = (pause * 2).min(LONGEST_PAUSE);
    }
}

/// Whether a write may land if it is made again: the store could not
/// answer and changed nothing, or the outcome is unknown, which the next
/// try finds out first.
fn worth_another_try(failure: &StorageError) -> bool {
    matches!(
        failure.kind(),
        StorageErrorKind::Unavailable
            | StorageErrorKind::Contention
            | StorageErrorKind::Conflict
            | StorageErrorKind::OutcomeUnknown
    )
}

fn is_unknown<T>(answer: &Result<T, StorageError>) -> bool {
    matches!(answer, Err(failure) if failure.kind() == StorageErrorKind::OutcomeUnknown)
}

/// The order as an operator finds it at the venue: its side, its client
/// order ID and the venue's own ID.
fn named(order: &ExchangeOrder) -> String {
    let client = order
        .client_order_id
        .as_deref()
        .unwrap_or("without a client ID");
    match &order.order_id {
        Some(id) => format!("{} {client} (venue order {})", order.side, id.as_str()),
        None => format!("{} {client}", order.side),
    }
}
