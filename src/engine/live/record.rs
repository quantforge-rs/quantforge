//! What a filled order leaves in its run's journal: the run's state with
//! the position the fill left, the order event, and for an exit the closed
//! trade. Each is written until the store takes it. A store that cannot
//! answer is waited out, and only the operator ends the wait, by an
//! interrupt asked while it waits; and the order is never sent again, only
//! its journal written again (`docs/storage-durability.md`, "Retrying").
//!
//! An append is looked for before it is made, each time: one whose outcome
//! is unknown may have landed, and a `trade close` and the run it closes,
//! where that goes on, may both come to record the one sell. One that
//! another writer, or the PostgreSQL server, commits after the look is
//! journaled twice.
//!
//! A run saves its own state, which nobody else drives. A close reads the
//! run again before each try to take its sell off it
//! ([`FillJournal::take_off`]): the run may have gone on meanwhile, and
//! taken the sell itself.

use std::fmt;
use std::time::Duration;

use tracing::warn;

use super::reconcile;
use crate::engine::{EngineError, Interrupts};
use crate::{
    BotRunState, ClosedTrade, ExchangeOrder, ExecutionMode, OrderIdentity, OrderTransition,
    RunJournalStore, Side, StorageError, StorageErrorKind, VenueOrderId,
};

/// How long the first wait before a write is made again lasts; each wait
/// after it lasts twice as long, up to `LONGEST_PAUSE`.
const FIRST_PAUSE: Duration = Duration::from_secs(1);

/// The longest wait between two tries of a write.
const LONGEST_PAUSE: Duration = Duration::from_secs(8);

/// How many of a run's newest order events or closed trades are read to
/// find out whether a write is there already, by an earlier try of it or by
/// another writer: it would be among the newest.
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

/// A run as a sell that came off its position was to leave it, and what says
/// later whether that moved the position.
struct TakenOff {
    state: BotRunState,
    /// What had entered the position.
    entry: Option<VenueOrderId>,
    /// The run's newest closed trades before that: what they sold was off the
    /// position by then.
    closed: Vec<ClosedTrade>,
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
            // A live run finds the order by its request as it starts
            // ([`super::reconcile`]); no exchange has a simulated one.
            let then = match state.execution_mode {
                ExecutionMode::Live => TAKEN_AT_A_START,
                ExecutionMode::DryRun => "",
            };
            unsaved(&state.run_id, order, unrecorded, then)
        })
    }

    /// Takes `order`, a sell that a live run did not send itself, off what
    /// the store has of run `run_id`, until the store takes that, and says
    /// whether it did: what the sell closed is then the caller's to record.
    /// `identity` names the order in the order journal. `left` makes of the
    /// run what the sell leaves, or answers `false` where what the run has
    /// recorded by then stands. The run is read again before each try, since
    /// it may go on beside whoever sold; so is one whose save ended with an
    /// unknown outcome, which has landed where the run is what that save was
    /// to leave. One that has recorded something else by then may have been
    /// started again from that save, and does not record what the sell
    /// closed. The sell counts as taken there too, unless the run has another
    /// since its entry that could have moved the position: one that executed or
    /// may have, and that none of its closed trades held before that save. A
    /// store that does not take it fails as in [`FillJournal::save_state`].
    pub async fn take_off(
        &self,
        run_id: &str,
        identity: &OrderIdentity,
        order: &ExchangeOrder,
        left: impl Fn(&mut BotRunState) -> bool,
    ) -> Result<bool, EngineError> {
        let mut taken = false;
        // What the last save whose outcome is unknown was to leave.
        let mut unknown: Option<TakenOff> = None;
        let saved = patiently(
            "the run's position",
            Waiting::Filled,
            &self.interrupts,
            || {
                // Before the run, since a position is saved before the trade
                // that closed it. Where they cannot be read, no sell is known
                // to be off it, and the position is saved all the same.
                let closed = self.store.list_closed_trades(run_id, reconcile::NEWEST);
                let held = self.store.load_run_state(run_id)?;
                let mut state = held.ok_or_else(|| {
                    StorageError::InvalidArgument(format!("the store holds no run {run_id}"))
                })?;
                if unknown.as_ref().is_some_and(|saved| saved.state == state) {
                    return Ok(());
                }
                let entry = state.position.entry_order_id.clone();
                taken = left(&mut state);
                if !taken {
                    if let Some(saved) = &unknown {
                        taken = !self.sold_otherwise(identity, saved)?;
                    }
                    return Ok(());
                }
                let answer = self.store.save_run_state(&state);
                if is_unknown(&answer) {
                    unknown = Some(TakenOff {
                        state,
                        entry,
                        closed: closed.unwrap_or_default(),
                    });
                }
                answer
            },
        )
        .await;
        match saved {
            Ok(()) => Ok(taken),
            Err(unrecorded) => Err(unsaved(run_id, order, unrecorded, TAKEN_AT_A_START)),
        }
    }

    /// Whether another order than `sell` can have moved the position of the
    /// run of `saved` since: a sell of the run from after its entry was asked
    /// for, that none of its closed trades held by then. The order journal
    /// holds an order's request before the order is sent, and one whose end it
    /// lacks may have filled. Where it does not hold the entry, every sell in
    /// it is taken to be from after that.
    fn sold_otherwise(&self, sell: &OrderIdentity, saved: &TakenOff) -> Result<bool, StorageError> {
        let scope = sell.scope();
        // Before the rows: one that ends between the two reads has its end
        // among them.
        let unsettled = self.store.unsettled_orders(&scope)?;
        let rows = self.store.list_order_transitions_since(&scope, 0)?;
        let entered = rows
            .iter()
            .find(|row| saved.entry.is_some() && row.venue_order_id == saved.entry)
            .map(|row| &row.subject.client_order_id);
        let was_off = |row: &OrderTransition| {
            let mut closed = saved.closed.iter();
            row.venue_order_id.is_some()
                && closed.any(|trade| trade.exit_order_id == row.venue_order_id)
        };
        let mut others = rows
            .iter()
            .skip_while(|row| entered.is_some_and(|entry| row.subject.client_order_id != *entry))
            .filter(|row| {
                row.subject.run_id.as_ref() == Some(&saved.state.run_id)
                    && row.subject.side == Side::Sell
                    && row.subject.client_order_id != sell.client_order_id
                    && !was_off(row)
            });
        Ok(others.any(|row| {
            !row.executed_qty.is_zero() || unsettled.iter().any(|open| open.key() == row.key())
        }))
    }

    /// Tries once to append `order` to run `run_id`'s order events, unless
    /// it is there. How that ended is for [`FillJournal::append_order_event`]
    /// to go by, once the position the order left is saved.
    pub fn try_order_event(&self, run_id: &str, order: &ExchangeOrder) -> Result<(), StorageError> {
        match self.holds_event(run_id, order, NEWEST)? {
            true => Ok(()),
            false => self.store.append_order_event(run_id, order),
        }
    }

    /// Appends `order` to run `run_id`'s order events, unless it is there:
    /// `first` is how [`FillJournal::try_order_event`] ended as the order
    /// filled.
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
                // Without an ID the event cannot be told from another, so
                // it is never found: it is not appended again but left to
                // reconcile.
                None if unknown && order.client_order_id.is_none() && order.order_id.is_none() => {
                    return Err(StorageError::InvalidArgument(
                        "its first append's outcome is unknown, and the order carries no ID to \
                         find its event by"
                            .to_string(),
                    ));
                }
                None => self.try_order_event(run_id, order),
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
    /// closed trades, unless it is there.
    pub async fn append_closed_trade(
        &self,
        run_id: &str,
        order: &ExchangeOrder,
        trade: &ClosedTrade,
    ) -> Result<(), EngineError> {
        let appended = patiently(
            "the closed trade",
            Waiting::Filled,
            &self.interrupts,
            || match self.holds_trade(run_id, trade)? {
                true => Ok(()),
                false => self.store.append_closed_trade(run_id, trade),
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
    ///
    /// A buy with its fills is not, where its event has none: they say what
    /// fee came off the position it entered, and nothing else does for long.
    pub(super) fn holds_event(
        &self,
        run_id: &str,
        order: &ExchangeOrder,
        newest: usize,
    ) -> Result<bool, StorageError> {
        let fills = order.side == Side::Buy && order.fills.is_some();
        let events = self.store.list_order_events(run_id, newest)?;
        Ok(events
            .iter()
            .filter(|event| event.fills.is_some() || !fills)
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

    /// Whether `trade` is among the run's newest closed trades: by the order
    /// that closed it, which closed one alone, or as it stands where the
    /// exchange gave that order no ID, as none does a simulated one.
    fn holds_trade(&self, run_id: &str, trade: &ClosedTrade) -> Result<bool, StorageError> {
        let trades = self.store.list_closed_trades(run_id, NEWEST)?;
        Ok(trades.iter().any(|held| match &trade.exit_order_id {
            Some(_) => held.exit_order_id == trade.exit_order_id,
            None => held == trade,
        }))
    }
}

/// What settles an order of a live run whose position the store did not
/// take.
const TAKEN_AT_A_START: &str = ": start the run again, which takes it from the exchange, before a \
                                `trade close` acts on the record";

/// That the store did not take what `order` left of the position of run
/// `run_id`; `then` is what an operator can do about it.
fn unsaved(run_id: &str, order: &ExchangeOrder, unrecorded: Unrecorded, then: &str) -> EngineError {
    let (failure, when) = unrecorded.parts();
    EngineError::InvalidState(format!(
        "order {} executed, but the store did not take the run's new position{when} \
         ({failure}); run {run_id} does not record it{then}",
        named(order)
    ))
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
