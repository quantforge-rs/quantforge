//! A store whose commits a test can fail: the real store of a backend,
//! with an outage, an answer lost after its commit landed, an answer lost
//! with its commit, and settings that fall short, each switched on by the
//! test and counted as it is met.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use quantforge::model::execution::{
    Commit, CycleRecord, EventKey, ExecutionScope, ExecutionUnit, Fence, FillRecord, Incident,
    IncidentKey, IntentRecord, Lease, LeaseAnswer, LeaseRequest, LedgerEntryRecord, NewOperation,
    OperationRecord, OrderRecord, OutboxEvent, PoolReservations, Reservation, SignalDelivery,
    SignalRecord, Stored,
};
use quantforge::model::futures::{
    LedgerKind, PolicyRevision, PolicyStamp, PoolScope, PositionCycleId, PositionKey, ProfileId,
    ProfileIdentity, ProfilePolicy, SignalId,
};
use quantforge::model::{
    AccountRef, ControlEvent, DurabilityReport, DurabilitySetting, Environment, ExecutionMode,
    InstrumentId, LegacyRun, OperationId, RunIdentity, SchemaMigration, StoreIdentity, TimestampMs,
    VenueTradeId,
};
use quantforge::{AnyStore, ExecutionStore, PolicyStore, StorageError, StoreControl};

/// What a test has switched on.
#[derive(Default)]
pub(crate) struct Faults {
    /// No call is answered: the store cannot be reached.
    down: AtomicBool,
    /// How many of the next commits land and lose their answers.
    lost_after: AtomicUsize,
    /// How many of the next commits lose their answers and do not land.
    lost_before: AtomicUsize,
    /// How many of the next commits lose their answers at once and land
    /// a second and a half later.
    late: AtomicUsize,
    /// How many of the next commits lose their answers at once and land
    /// when the test says.
    held_back: AtomicUsize,
    /// The commits that wait for the test's word.
    waiting: Mutex<Vec<Box<dyn FnOnce() + Send>>>,
    /// How many of the next reads of a signal's record are not answered.
    unread: AtomicUsize,
    /// The store reports a setting short of a durable commit.
    weakened: AtomicBool,
    /// How many commits the store was asked for.
    commits: AtomicUsize,
    /// How many recorded signals each read of them asked for, in order.
    read_limits: Mutex<Vec<usize>>,
}

impl Faults {
    pub(crate) fn down(&self, down: bool) {
        self.down.store(down, Ordering::SeqCst);
    }

    pub(crate) fn lose_after_commit(&self, commits: usize) {
        self.lost_after.store(commits, Ordering::SeqCst);
    }

    pub(crate) fn lose_before_commit(&self, commits: usize) {
        self.lost_before.store(commits, Ordering::SeqCst);
    }

    pub(crate) fn land_late(&self, commits: usize) {
        self.late.store(commits, Ordering::SeqCst);
    }

    pub(crate) fn hold_back(&self, commits: usize) {
        self.held_back.store(commits, Ordering::SeqCst);
    }

    /// Lets every commit that was held back land, and says how many did.
    pub(crate) fn land_held(&self) -> usize {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        let held: Vec<_> = waiting.drain(..).collect();
        drop(waiting);
        let landed = held.len();
        for commit in held {
            commit();
        }
        landed
    }

    pub(crate) fn fail_signal_reads(&self, reads: usize) {
        self.unread.store(reads, Ordering::SeqCst);
    }

    pub(crate) fn weaken(&self) {
        self.weakened.store(true, Ordering::SeqCst);
    }

    /// How many recorded signals each read of them asked for so far, and
    /// forgets them.
    pub(crate) fn read_limits(&self) -> Vec<usize> {
        let mut limits = self
            .read_limits
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *limits)
    }

    pub(crate) fn commits(&self) -> usize {
        self.commits.load(Ordering::SeqCst)
    }

    /// Takes one of the `left` faults, where any is.
    fn take(left: &AtomicUsize) -> bool {
        let mut held = left.load(Ordering::SeqCst);
        while held > 0 {
            match left.compare_exchange(held, held - 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return true,
                Err(now) => held = now,
            }
        }
        false
    }
}

/// The store, and the faults it answers with.
pub(crate) struct Faulty {
    store: AnyStore,
    faults: Arc<Faults>,
}

impl Faulty {
    pub(crate) fn new(store: AnyStore, faults: Arc<Faults>) -> Self {
        Self { store, faults }
    }

    /// The same store and faults, each call bounded by `budget`.
    pub(crate) fn within(&self, budget: Duration) -> Self {
        Self {
            store: self.store.within(budget),
            faults: Arc::clone(&self.faults),
        }
    }

    fn up(&self) -> Result<(), StorageError> {
        if self.faults.down.load(Ordering::SeqCst) {
            return Err(StorageError::Unavailable(
                "the test's store is down".to_string(),
            ));
        }
        Ok(())
    }
}

/// Each call handed to the store, while it is up.
macro_rules! forwarded {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $answer:ty;)*) => {$(
        fn $name(&self, $($arg: $ty),*) -> Result<$answer, StorageError> {
            self.up()?;
            self.store.$name($($arg),*)
        }
    )*};
}

impl ExecutionStore for Faulty {
    fn commit(&self, unit: &ExecutionUnit) -> Result<Commit, StorageError> {
        self.up()?;
        self.faults.commits.fetch_add(1, Ordering::SeqCst);
        let lost = || StorageError::OutcomeUnknown("the test's connection was lost".to_string());
        if Faults::take(&self.faults.lost_before) {
            return Err(lost());
        }
        if Faults::take(&self.faults.held_back) {
            let store = self.store.within(Duration::from_secs(5));
            let unit = unit.clone();
            let commit = Box::new(move || {
                store.commit(&unit).expect("the held commit");
            });
            let mut waiting = self.faults.waiting.lock();
            waiting
                .as_deref_mut()
                .unwrap_or_else(|poisoned| poisoned.get_mut())
                .push(commit);
            return Err(lost());
        }
        if Faults::take(&self.faults.late) {
            // The store goes on with the write it gave no answer for.
            let store = self.store.within(Duration::from_secs(5));
            let unit = unit.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(1_500));
                store.commit(&unit).expect("the late commit");
            });
            return Err(lost());
        }
        let committed = self.store.commit(unit)?;
        if Faults::take(&self.faults.lost_after) {
            return Err(lost());
        }
        Ok(committed)
    }

    fn signal(
        &self,
        scope: &ExecutionScope,
        signal: &SignalId,
    ) -> Result<Option<Stored<SignalRecord>>, StorageError> {
        self.up()?;
        if Faults::take(&self.faults.unread) {
            return Err(StorageError::Unavailable(
                "the test's read ran out of time".to_string(),
            ));
        }
        self.store.signal(scope, signal)
    }

    fn received_signals(&self, limit: usize) -> Result<Vec<Stored<SignalRecord>>, StorageError> {
        self.up()?;
        let mut limits = self
            .faults
            .read_limits
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        limits.push(limit);
        drop(limits);
        self.store.received_signals(limit)
    }

    forwarded! {
        begin_operation(operation: &NewOperation, at_ms: TimestampMs) -> Stored<OperationRecord>;
        acquire_lease(request: &LeaseRequest) -> LeaseAnswer;
        renew_lease(fence: &Fence, ttl_ms: i64, now_ms: TimestampMs) -> Option<Lease>;
        release_lease(fence: &Fence) -> bool;
        lease(key: &PositionKey) -> Option<Lease>;
        deliveries(scope: &ExecutionScope, signal: &SignalId) -> Vec<SignalDelivery>;
        intent(scope: &ExecutionScope, signal: &SignalId) -> Option<Stored<IntentRecord>>;
        position_intents(key: &PositionKey) -> Vec<Stored<IntentRecord>>;
        unsettled_intents() -> Vec<Stored<IntentRecord>>;
        operation(id: OperationId) -> Option<Stored<OperationRecord>>;
        cycle_operations(cycle: PositionCycleId) -> Vec<Stored<OperationRecord>>;
        unsettled_replacements() -> Vec<Stored<OperationRecord>>;
        order(scope: &ExecutionScope, client_order_id: &str) -> Option<Stored<OrderRecord>>;
        orders(operation: OperationId) -> Vec<Stored<OrderRecord>>;
        fill(scope: &ExecutionScope, instrument: &InstrumentId, trade: &VenueTradeId) -> Option<FillRecord>;
        fills(cycle: PositionCycleId) -> Vec<FillRecord>;
        ledger_entry(scope: &ExecutionScope, kind: &LedgerKind, id: &str) -> Option<LedgerEntryRecord>;
        ledger_entries(cycle: PositionCycleId) -> Vec<LedgerEntryRecord>;
        cycle(id: PositionCycleId) -> Option<Stored<CycleRecord>>;
        open_cycle(key: &PositionKey) -> Option<Stored<CycleRecord>>;
        open_cycles() -> Vec<Stored<CycleRecord>>;
        provisional_cycles() -> Vec<Stored<CycleRecord>>;
        pool(account: &AccountRef, pool: &PoolScope) -> PoolReservations;
        reservation(operation: OperationId) -> Option<Stored<Reservation>>;
        incident(scope: &ExecutionScope, key: &IncidentKey) -> Option<Stored<Incident>>;
        open_incidents() -> Vec<Stored<Incident>>;
        event(scope: &ExecutionScope, key: &EventKey) -> Option<Stored<OutboxEvent>>;
        pending_events(limit: usize) -> Vec<Stored<OutboxEvent>>;
    }
}

impl PolicyStore for Faulty {
    forwarded! {
        create_profile(policy: &ProfilePolicy, created_at_ms: TimestampMs) -> ();
        profiles() -> Vec<ProfileIdentity>;
        profile_policy(profile: &ProfileId) -> Option<ProfilePolicy>;
        profile_policy_at(profile: &ProfileId, revision: PolicyRevision) -> Option<ProfilePolicy>;
        policy_revisions(profile: &ProfileId) -> Vec<PolicyStamp>;
        save_policy(policy: &ProfilePolicy, changed_at_ms: TimestampMs) -> bool;
    }
}

impl StoreControl for Faulty {
    fn durability(&self) -> Result<DurabilityReport, StorageError> {
        self.up()?;
        if !self.faults.weakened.load(Ordering::SeqCst) {
            return self.store.durability();
        }
        let setting = DurabilitySetting {
            name: "synchronous",
            effective: "off".to_string(),
            required: "full",
            met: false,
        };
        Ok(DurabilityReport::new(vec![setting], "set it back"))
    }

    forwarded! {
        store_identity() -> StoreIdentity;
        activate(at_ms: TimestampMs) -> StoreIdentity;
        deactivate(at_ms: TimestampMs) -> StoreIdentity;
        control_events() -> Vec<ControlEvent>;
        migrations() -> Vec<SchemaMigration>;
        bind_environment(environment: Environment) -> ();
        legacy_runs() -> Vec<LegacyRun>;
        adopt_run(run_id: &str, identity: &RunIdentity, execution_mode: Option<ExecutionMode>) -> ();
    }
}
