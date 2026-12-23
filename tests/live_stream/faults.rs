//! A journal that is the store behind it but for its account log, which
//! refuses a row when a test says so, or is kept in memory, for a test that
//! writes more rows than it would wait for a disk to take; and for a row of
//! its order journal, where a test has it refuse one.

use quantforge::{
    AccountEventKind, AccountRecord, BotRunState, ClosedTrade, ExchangeOrder, MarketId,
    OrderIdentity, OrderScope, OrderTransition, RunIdentity, RunJournalStore, StorageError,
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
}

impl<'a, S> Faulty<'a, S> {
    /// Takes the `first` rows of `kind`, refuses the one after them, and
    /// takes every other row.
    pub fn refusing(inner: &'a S, kind: AccountEventKind, first: usize) -> Self {
        Self {
            inner,
            refuses: Mutex::new(Some((kind, first))),
            refuses_a_move: Mutex::default(),
            kept: None,
        }
    }

    /// Takes the `first` rows of the order journal, refuses the one after
    /// them, and takes every other row.
    pub fn refusing_a_move(inner: &'a S, first: usize) -> Self {
        Self {
            inner,
            refuses: Mutex::default(),
            refuses_a_move: Mutex::new(Some(first)),
            kept: None,
        }
    }

    /// Keeps the account log in memory.
    pub fn in_memory(inner: &'a S) -> Self {
        Self {
            inner,
            refuses: Mutex::default(),
            refuses_a_move: Mutex::default(),
            kept: Some(Mutex::default()),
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
        self.inner.save_run_state(state)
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
        self.inner.append_order_event(run_id, order)
    }

    fn append_closed_trade(&self, run_id: &str, trade: &ClosedTrade) -> Result<(), StorageError> {
        self.inner.append_closed_trade(run_id, trade)
    }

    fn list_order_events(
        &self,
        run_id: &str,
        limit: usize,
    ) -> Result<Vec<ExchangeOrder>, StorageError> {
        self.inner.list_order_events(run_id, limit)
    }

    fn list_closed_trades(
        &self,
        run_id: &str,
        limit: usize,
    ) -> Result<Vec<ClosedTrade>, StorageError> {
        self.inner.list_closed_trades(run_id, limit)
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
        self.inner.append_order_transition(transition)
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
}
