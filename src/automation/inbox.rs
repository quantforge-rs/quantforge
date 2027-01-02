//! The inbox service: what a webhook route hands its deliveries to, over a
//! store (`docs/webhook-admission.md`).
//!
//! - **A delivery is answered once it is recorded, and by the store
//!   alone** ([`SignalInbox::deliver`]). What needs no venue is decided as
//!   it arrives: a signal for another profile than its URL's, or an entry
//!   too old, is recorded as refused in the one write, unless the inbox
//!   holds its signal already, which that refusal never judges. Every other
//!   delivery is recorded as `received`, and no venue is asked before it
//!   is answered, so a venue that is slow never costs a delivery its
//!   answer.
//! - **Every wait ends by the delivery's deadline.** Each store call is
//!   bounded by what is left of it, and a call with nothing left is not
//!   made.
//! - **A commit whose answer was lost is looked up, never assumed.** The
//!   signal's record is read back by its profile, its ID and the hash of
//!   its payload: found, the delivery is acknowledged as the duplicate it
//!   now is; not found, or not read in time, it is not acknowledged.
//! - **A recorded signal is judged right after, oldest first**
//!   ([`InboxService::judge`], in `judge`): resolved for its profile at
//!   the time it arrived, through the venue's list, and admitted, refused
//!   or found to ask for nothing, in place. A signal whose venue could not
//!   be asked waits, and so does every later one of its profile.

mod judge;

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::Notify;
use tracing::warn;

use super::ledger::{ExecutionLedger, LedgerError};
use super::policy::{PolicyError, PolicyService};
use crate::model::TimestampMs;
use crate::model::execution::ExecutionScope;
use crate::model::futures::{Delivery, ExternalSignal, ProfileId, SignalAgeLimit};
use crate::ports::{
    Clock, Delivered, ExecutionStore, InboxError, PolicyStore, SignalInbox, StorageError,
    StorageErrorKind, StoreControl, WebhookRoutes,
};

/// How long [`InboxService::follow`] goes on looking, a pass a second, for
/// a signal whose commit lost its answer: a minute by the clock, whatever
/// else wakes it meanwhile, and longer than a store lets any call take to
/// land.
const UNPROVEN_WINDOW: Duration = Duration::from_secs(60);

/// The one reading of the clock a delivery is held to: the time an
/// entry's age is measured at as it arrives, which is the time its record
/// says it was received, and so the time its judge measures from again.
#[derive(Debug)]
struct At(TimestampMs);

impl Clock for At {
    fn now_ms(&self) -> TimestampMs {
        self.0
    }
}

pub use judge::{JUDGE_BATCH, Judged, PROFILES_AT_ONCE, READ_AHEAD, SignalVenues, VENUE_WAIT};

/// The inbox over one store, which it reaches bounded: `within(budget)` is
/// the store with every call through it held to `budget`, its file or its
/// pool shared, as `AnyStore::within` gives it.
pub struct InboxService<S> {
    within: Box<dyn Fn(Duration) -> S + Send + Sync>,
    clock: Arc<dyn Clock>,
    age_limit: SignalAgeLimit,
    /// How many recorded signals a pass reads before it asks any venue.
    read_ahead: usize,
    /// What a store call outside a delivery is held to.
    budget: Duration,
    recorded: Notify,
    /// Until when passes look for a commit that may still land.
    unproven_until: Mutex<Option<Instant>>,
}

impl<S> fmt::Debug for InboxService<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InboxService")
            .field("age_limit", &self.age_limit)
            .field("budget", &self.budget)
            .finish_non_exhaustive()
    }
}

impl<S> InboxService<S>
where
    S: ExecutionStore + PolicyStore + StoreControl,
{
    /// The inbox over the store `within` gives, whose calls outside a
    /// delivery are held to `budget`. Refuses a store whose settings fall
    /// short of a durable commit (`docs/storage-durability.md`), as
    /// [`StorageError::DurabilityUnmet`]: an acknowledgement from it would
    /// promise more than it keeps.
    pub fn open(
        within: impl Fn(Duration) -> S + Send + Sync + 'static,
        clock: Arc<dyn Clock>,
        budget: Duration,
    ) -> Result<Self, StorageError> {
        if let Some(problem) = within(budget).durability()?.problem() {
            return Err(StorageError::DurabilityUnmet(problem));
        }
        Ok(Self {
            within: Box::new(within),
            clock,
            age_limit: SignalAgeLimit::DEFAULT,
            read_ahead: READ_AHEAD,
            budget,
            recorded: Notify::new(),
            unproven_until: Mutex::new(None),
        })
    }

    /// The same inbox, holding entries to `limit` and not to the default
    /// of 60 seconds.
    pub fn with_age_limit(self, age_limit: SignalAgeLimit) -> Self {
        Self { age_limit, ..self }
    }

    /// The same inbox, whose passes read `signals` recorded signals before
    /// they ask any venue, and not [`READ_AHEAD`]: fewer where a host has
    /// little memory for a long backlog. No fewer than [`JUDGE_BATCH`].
    pub fn with_read_ahead(self, signals: usize) -> Self {
        Self {
            read_ahead: signals.max(JUDGE_BATCH),
            ..self
        }
    }

    /// Holds `routes` to the store: every profile a route selects is one
    /// the store holds. A host asks before it listens.
    pub fn check_routes(&self, routes: &WebhookRoutes) -> Result<(), PolicyError> {
        let store = (self.within)(self.budget);
        let policies = PolicyService::new(&store, self.clock.as_ref());
        for profile in routes.profiles() {
            policies.policy(profile)?;
        }
        Ok(())
    }

    /// From now on, and for [`UNPROVEN_WINDOW`], a commit that lost its
    /// answer may still land.
    fn expect_a_late_commit(&self) {
        let until = Instant::now() + UNPROVEN_WINDOW;
        let mut held = self
            .unproven_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *held = Some(until);
    }

    /// Whether a commit that lost its answer may still land.
    fn expects_a_late_commit(&self) -> bool {
        let mut held = self
            .unproven_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let expected = held.is_some_and(|until| Instant::now() < until);
        if !expected {
            *held = None;
        }
        expected
    }

    /// The store, with each call through it held to what is left until
    /// `deadline`; refused where nothing is.
    fn until(&self, deadline: Instant) -> Result<S, InboxError> {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(InboxError::NotRecorded {
                reason: "the delivery's time ran out before the store was asked".to_string(),
            });
        }
        Ok((self.within)(left))
    }

    /// The record of a signal whose commit lost its answer: the delivery
    /// is acknowledged only where the store holds the signal with the
    /// payload this delivery brought.
    fn found(
        &self,
        scope: &ExecutionScope,
        signal: &ExternalSignal,
        deadline: Instant,
        lost: &StorageError,
    ) -> Result<Delivered, InboxError> {
        let held = self
            .until(deadline)?
            .signal(scope, &signal.id)
            .map_err(|error| not_recorded(&error))?;
        match held {
            Some(held) if held.record.delivery_of(&signal.payload_hash) == Delivery::Duplicate => {
                warn!(
                    profile = %held.record.profile(),
                    signal_id = %signal.id,
                    error = %lost,
                    "a delivery's commit lost its answer, and its record was found"
                );
                Ok(Delivered {
                    delivery: Delivery::Duplicate,
                    record: held.record,
                })
            }
            _ => Err(InboxError::NotRecorded {
                reason: format!("{lost}; the signal's record was then not found"),
            }),
        }
    }
}

impl<S> SignalInbox for InboxService<S>
where
    S: ExecutionStore + PolicyStore + StoreControl,
{
    fn deliver(
        &self,
        profile: &ProfileId,
        signal: &ExternalSignal,
        payload: &str,
        deadline: Instant,
    ) -> Result<Delivered, InboxError> {
        let clock = self.clock.as_ref();
        let store = self.until(deadline)?;
        let policy = match PolicyService::new(&store, clock).policy(profile) {
            Ok(policy) => policy,
            Err(PolicyError::UnknownProfile(profile)) => {
                return Err(InboxError::UnknownProfile(profile));
            }
            Err(error) => return Err(not_recorded(&error)),
        };
        let identity = policy.identity();
        let scope = ExecutionScope::of_profile(identity);
        let arrived = At(clock.now_ms());
        let refusal = signal
            .addressed_to(identity)
            .and_then(|()| signal.timely(arrived.0, self.age_limit))
            .err();
        let store = self.until(deadline)?;
        let ledger = ExecutionLedger::new(&store, &arrived);
        // A refusal decided as the delivery arrives is recorded only for a
        // signal the inbox does not hold yet, which the store decides in
        // the one write: a resend that arrives too late is still its first
        // delivery again, and judges nothing.
        let outcome = match refusal {
            Some(refusal) => ledger.refuse(identity, signal, payload, &refusal),
            None => ledger.receive(identity, signal, payload),
        };
        let delivered = match outcome {
            Ok(admission) => Delivered {
                delivery: admission.delivery(),
                record: admission.record().clone(),
            },
            Err(LedgerError::Storage(lost)) if lost.kind() == StorageErrorKind::OutcomeUnknown => {
                // The write may have landed, or may yet, whatever can be
                // proven of it now. Whoever judges is told to go on looking
                // before it is woken: woken first, it could find nothing
                // and sleep before it was told.
                self.expect_a_late_commit();
                self.recorded.notify_one();
                self.found(&scope, signal, deadline, &lost)?
            }
            Err(error) => return Err(not_recorded(&error)),
        };
        if !delivered.record.state().is_judged() {
            self.recorded.notify_one();
        }
        Ok(delivered)
    }
}

fn not_recorded(error: &dyn std::error::Error) -> InboxError {
    InboxError::NotRecorded {
        reason: error.to_string(),
    }
}
