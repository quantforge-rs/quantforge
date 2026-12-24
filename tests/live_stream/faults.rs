//! A journal that is the store behind it but for its account log, which
//! refuses a row when a test says so, or is kept in memory, for a test that
//! writes more rows than it would wait for a disk to take; for a row of its
//! order journal, where a test has it refuse one; for its closed trades, where
//! a test has it unable to read them; for the answers of its writes, where a
//! test has it lose the first of each; for whatever a process killed between
//! two writes would have written after them; and for what a run has recorded
//! since, where a test has it hold more of that than a disk would take soon.

use quantforge::{
    AccountEventKind, AccountRecord, BotRunState, ClosedTrade, ExchangeOrder, MarketId,
    OrderIdentity, OrderScope, OrderTransition, RunIdentity, RunJournalStore, StorageError,
    TimestampMs,
};
use std::sync::Mutex;

pub struct Faulty<'a, S> {
    inner: &'a S,
    /// The kind of the row it refuses, and how many of them it takes first.
    refuses: Mutex<Option<(AccountEventKind, usize)>>,
    /// How many rows of the order journal it takes before it refuses one.
    refuses_a_move: Mutex<Option<usize>>,
    /// The account log, oldest first, where it is kept here.
    kept: Option<Mutex<Vec<AccountRecord>>>,
    /// Whether its closed trades can be read.
    reads_trades: bool,
    /// The writes whose next answer it loses, once they have landed.
    loses: Mutex<Vec<Write>>,
    /// How many more writes of what an order left it takes before the
    /// process that makes them is killed.
    dies_after: Mutex<Option<usize>>,
    since: Since,
}

/// What a run has recorded of its orders since the store behind a journal
/// did, each the oldest first. All of the orders have ended.
#[derive(Clone, Default)]
pub struct Since {
    pub rows: Vec<OrderTransition>,
    pub events: Vec<ExchangeOrder>,
    pub trades: Vec<ClosedTrade>,
}

/// The newest `limit` of `since` and of what came before that, which `before`
/// reads so many of, the newest first.
fn newest<T: Clone>(
    since: &[T],
    limit: usize,
    before: impl FnOnce(usize) -> Result<Vec<T>, StorageError>,
) -> Result<Vec<T>, StorageError> {
    let mut listed: Vec<T> = since.iter().rev().take(limit).cloned().collect();
    listed.extend(before(limit - listed.len())?);
    Ok(listed)
}

/// A write of what an order left.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Write {
    State,
    Event,
    Trade,
    Move,
}

impl<'a, S> Faulty<'a, S> {
    /// Takes everything.
    fn over(inner: &'a S) -> Self {
        Self {
            inner,
            refuses: Mutex::default(),
            refuses_a_move: Mutex::default(),
            kept: None,
            reads_trades: true,
            loses: Mutex::default(),
            dies_after: Mutex::default(),
            since: Since::default(),
        }
    }

    /// Takes everything, and holds `since` too.
    pub fn going_on(inner: &'a S, since: Since) -> Self {
        Self {
            since,
            ..Self::over(inner)
        }
    }

    /// Takes the `first` rows of `kind`, refuses the one after them, and
    /// takes every other row.
    pub fn refusing(inner: &'a S, kind: AccountEventKind, first: usize) -> Self {
        Self {
            refuses: Mutex::new(Some((kind, first))),
            ..Self::over(inner)
        }
    }

    /// Takes the `first` rows of the order journal, refuses the one after
    /// them, and takes every other row.
    pub fn refusing_a_move(inner: &'a S, first: usize) -> Self {
        Self {
            refuses_a_move: Mutex::new(Some(first)),
            ..Self::over(inner)
        }
    }

    /// Takes everything, and can read none of its closed trades.
    pub fn losing_its_closed_trades(inner: &'a S) -> Self {
        Self {
            reads_trades: false,
            ..Self::over(inner)
        }
    }

    /// Keeps the account log in memory.
    pub fn in_memory(inner: &'a S) -> Self {
        Self::over(inner).kept_in_memory()
    }

    /// Takes everything, and loses the first answer of each write of what an
    /// order left: the caller is not told that it landed.
    pub fn losing_answers(inner: &'a S) -> Self {
        let writes = vec![Write::State, Write::Event, Write::Trade, Write::Move];
        Self {
            loses: Mutex::new(writes),
            ..Self::over(inner)
        }
    }

    /// Takes the first `writes` writes of what an order left, and nothing
    /// more of any kind: what a process killed after them leaves.
    pub fn killed_after(inner: &'a S, writes: usize) -> Self {
        Self {
            dies_after: Mutex::new(Some(writes)),
            ..Self::over(inner)
        }
    }

    /// How many writes it takes still before the process is dead.
    pub fn writes_left(&self) -> usize {
        self.dies_after
            .lock()
            .expect("the writes left")
            .unwrap_or(0)
    }

    /// Fails where the process is dead by now, and otherwise counts a write
    /// of what an order left, where this is `one`.
    fn alive(&self, one: bool) -> Result<(), StorageError> {
        let mut left = self.dies_after.lock().expect("the writes left");
        match &mut *left {
            Some(0) => Err(StorageError::InvalidArgument(
                "the process was killed".to_string(),
            )),
            Some(left) => {
                *left -= usize::from(one);
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// The answers it was to lose and has not lost.
    pub fn answers_to_lose(&self) -> usize {
        self.loses.lock().expect("the answers to lose").len()
    }

    /// `answer`, of a `write` that landed, unless it is to be lost.
    fn answer<T>(&self, write: Write, answer: T) -> Result<T, StorageError> {
        let mut loses = self.loses.lock().expect("the answers to lose");
        match loses.iter().position(|lost| *lost == write) {
            Some(at) => {
                loses.remove(at);
                Err(StorageError::OutcomeUnknown(
                    "the connection broke off".to_string(),
                ))
            }
            None => Ok(answer),
        }
    }

    /// The same journal, with its account log kept in memory.
    pub fn kept_in_memory(mut self) -> Self {
        self.kept = Some(Mutex::default());
        self
    }
}

impl<S: RunJournalStore> RunJournalStore for Faulty<'_, S> {
    fn append_account_event(&self, record: &AccountRecord) -> Result<bool, StorageError> {
        self.alive(false)?;
        let mut refuses = self.refuses.lock().expect("the row to refuse");
        match &mut *refuses {
            Some((kind, 0)) if *kind == record.event.kind() => {
                *refuses = None;
                return Err(StorageError::Unavailable("the store is away".to_string()));
            }
            Some((kind, first)) if *kind == record.event.kind() => *first -= 1,
            _ => {}
        }
        let Some(kept) = &self.kept else {
            return self.inner.append_account_event(record);
        };
        let mut kept = kept.lock().expect("the account log");
        let new = kept.iter().all(|row| row.key != record.key);
        if new {
            kept.push(record.clone());
        }
        Ok(new)
    }

    fn list_account_events(
        &self,
        run_id: &str,
        kind: AccountEventKind,
        limit: usize,
    ) -> Result<Vec<AccountRecord>, StorageError> {
        let Some(kept) = &self.kept else {
            return self.inner.list_account_events(run_id, kind, limit);
        };
        let kept = kept.lock().expect("the account log");
        let rows = kept.iter().rev();
        Ok(rows
            .filter(|row| row.run_id == run_id && row.event.kind() == kind)
            .take(limit)
            .cloned()
            .collect())
    }

    fn init(&self) -> Result<(), StorageError> {
        self.inner.init()
    }

    fn create_run(&self, state: &BotRunState, identity: &RunIdentity) -> Result<(), StorageError> {
        self.inner.create_run(state, identity)
    }

    fn save_run_state(&self, state: &BotRunState) -> Result<(), StorageError> {
        self.alive(true)?;
        self.inner.save_run_state(state)?;
        self.answer(Write::State, ())
    }

    fn load_run_state(&self, run_id: &str) -> Result<Option<BotRunState>, StorageError> {
        self.inner.load_run_state(run_id)
    }

    fn run_identity(&self, run_id: &str) -> Result<Option<RunIdentity>, StorageError> {
        self.inner.run_identity(run_id)
    }

    fn latest_run_for_market(
        &self,
        market: &MarketId,
        strategy_name: &str,
    ) -> Result<Option<BotRunState>, StorageError> {
        self.inner.latest_run_for_market(market, strategy_name)
    }

    fn append_order_event(&self, run_id: &str, order: &ExchangeOrder) -> Result<(), StorageError> {
        self.alive(true)?;
        self.inner.append_order_event(run_id, order)?;
        self.answer(Write::Event, ())
    }

    fn append_closed_trade(&self, run_id: &str, trade: &ClosedTrade) -> Result<(), StorageError> {
        self.alive(true)?;
        self.inner.append_closed_trade(run_id, trade)?;
        self.answer(Write::Trade, ())
    }

    fn list_order_events(
        &self,
        run_id: &str,
        limit: usize,
    ) -> Result<Vec<ExchangeOrder>, StorageError> {
        newest(&self.since.events, limit, |left| {
            self.inner.list_order_events(run_id, left)
        })
    }

    fn list_closed_trades(
        &self,
        run_id: &str,
        limit: usize,
    ) -> Result<Vec<ClosedTrade>, StorageError> {
        if !self.reads_trades {
            return Err(StorageError::InvalidArgument(
                "a closed trade's price is no decimal".to_string(),
            ));
        }
        newest(&self.since.trades, limit, |left| {
            self.inner.list_closed_trades(run_id, left)
        })
    }

    fn append_order_transition(&self, transition: &OrderTransition) -> Result<bool, StorageError> {
        let mut refuses = self.refuses_a_move.lock().expect("the move to refuse");
        match &mut *refuses {
            Some(0) => {
                *refuses = None;
                return Err(StorageError::Unavailable("the store is away".to_string()));
            }
            Some(first) => *first -= 1,
            None => {}
        }
        drop(refuses);
        self.alive(true)?;
        let appended = self.inner.append_order_transition(transition)?;
        self.answer(Write::Move, appended)
    }

    fn list_order_transitions(
        &self,
        order: &OrderIdentity,
    ) -> Result<Vec<OrderTransition>, StorageError> {
        self.inner.list_order_transitions(order)
    }

    fn unsettled_orders(&self, scope: &OrderScope) -> Result<Vec<OrderTransition>, StorageError> {
        self.inner.unsettled_orders(scope)
    }

    fn list_order_transitions_since(
        &self,
        scope: &OrderScope,
        since_ms: TimestampMs,
    ) -> Result<Vec<OrderTransition>, StorageError> {
        let mut rows = self.inner.list_order_transitions_since(scope, since_ms)?;
        rows.extend(self.since.rows.iter().cloned());
        Ok(rows)
    }
}
