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
//!   ([`InboxService::judge`]): resolved for its profile at the time it
//!   arrived, through the venue's list, and admitted, refused or found to
//!   ask for nothing, in place. A signal whose venue could not be asked
//!   waits, and so does every later one of its profile.

use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use thiserror::Error;
use tokio::sync::Notify;
use tracing::{debug, warn};

use super::ledger::{ExecutionLedger, LedgerError};
use super::policy::{PolicyError, PolicyService};
use super::signal::{SignalError, SignalService};
use crate::model::execution::{ExecutionScope, SignalRecord, SignalState, Stored};
use crate::model::futures::{
    Delivery, ExternalSignal, ProfileId, ProfileIdentity, SignalAgeLimit, SignalId,
};
use crate::ports::futures::InstrumentConnector;
use crate::ports::{
    Clock, Delivered, ExecutionStore, InboxError, PolicyStore, SignalInbox, StorageError,
    StorageErrorKind, StoreControl, WebhookRoutes,
};

/// How many recorded signals [`InboxService::judge`] reads at first: as
/// many again each time the ones it has read leave some waiting.
pub const JUDGE_BATCH: usize = 64;

/// How long [`InboxService::follow`] waits before it looks again at
/// signals a pass left waiting.
const LOOK_AGAIN: Duration = Duration::from_secs(1);

/// The connector that lists a profile's venue, on the profile's own
/// product line and environment, or `None` where its host has none.
pub type SignalVenues =
    dyn Fn(&ProfileIdentity) -> Option<Arc<dyn InstrumentConnector>> + Send + Sync;

/// What one pass over the recorded signals came to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Judged {
    pub admitted: usize,
    pub rejected: usize,
    pub noop: usize,
    /// Recorded and still not judged: a venue or the store could not be
    /// asked, or an earlier signal of the same profile waits.
    pub waiting: usize,
}

impl Judged {
    /// How many signals the pass read.
    pub const fn read(&self) -> usize {
        self.admitted + self.rejected + self.noop + self.waiting
    }
}

/// Why a recorded signal was not judged in a pass. Nothing was decided.
#[derive(Debug, Error)]
enum Waits {
    #[error(transparent)]
    Policy(#[from] PolicyError),
    #[error(transparent)]
    Ledger(#[from] LedgerError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error("its host has no connector for the profile's venue")]
    NoVenue,
}

/// The inbox over one store, which it reaches bounded: `within(budget)` is
/// the store with every call through it held to `budget`, its file or its
/// pool shared, as `AnyStore::within` gives it.
pub struct InboxService<S> {
    within: Box<dyn Fn(Duration) -> S + Send + Sync>,
    clock: Arc<dyn Clock>,
    age_limit: SignalAgeLimit,
    /// What a store call outside a delivery is held to.
    budget: Duration,
    recorded: Notify,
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
            budget,
            recorded: Notify::new(),
        })
    }

    /// The same inbox, holding entries to `limit` and not to the default
    /// of 60 seconds.
    pub fn with_age_limit(self, age_limit: SignalAgeLimit) -> Self {
        Self { age_limit, ..self }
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

    /// Judges every signal recorded and not judged yet, oldest first, and
    /// says what they came to. A signal that could not be judged stays
    /// `received`, with every later one of its profile, so a profile's
    /// signals are never judged out of order; the other profiles' go on,
    /// however many of the first one's wait before them.
    ///
    /// It blocks on the store between its requests to the venues, so a
    /// host gives it a thread of its own, and never a task beside the
    /// ones that answer deliveries.
    pub async fn judge(&self, venues: &SignalVenues) -> Result<Judged, StorageError> {
        let store = (self.within)(self.budget);
        let mut judged = Judged::default();
        let mut behind: HashSet<ProfileId> = HashSet::new();
        let mut waiting: HashSet<(ProfileId, SignalId)> = HashSet::new();
        let mut page = JUDGE_BATCH;
        loop {
            let received = store.received_signals(page)?;
            let all = received.len() < page;
            for held in received {
                let record = &held.record;
                let known = (record.profile().clone(), record.id().clone());
                if waiting.contains(&known) {
                    continue;
                }
                let came_to = if behind.contains(record.profile()) {
                    SignalState::Received
                } else {
                    let came_to = self.judge_one(&store, &held, venues).await;
                    came_to.unwrap_or_else(|error| {
                        warn!(
                            profile = %record.profile(),
                            signal_id = %record.id(),
                            %error,
                            "a recorded signal is not judged yet, and its profile's later ones wait"
                        );
                        SignalState::Received
                    })
                };
                match came_to {
                    SignalState::Admitted => judged.admitted += 1,
                    SignalState::Rejected => judged.rejected += 1,
                    SignalState::Noop => judged.noop += 1,
                    SignalState::Received => {
                        judged.waiting += 1;
                        behind.insert(known.0.clone());
                        waiting.insert(known);
                    }
                }
            }
            if all {
                return Ok(judged);
            }
            // What waits is still the oldest there is, and a read begins
            // with it: the next one reaches twice as far.
            page = page.saturating_mul(2);
        }
    }

    /// Judges recorded signals as they are recorded, until `stop`
    /// resolves: a pass when it starts, which takes up what an earlier
    /// process left, one after each delivery recorded as `received`, and
    /// one a second after a pass that left a signal waiting or could not
    /// read the store.
    pub async fn follow(&self, venues: &SignalVenues, stop: impl Future<Output = ()>) {
        tokio::pin!(stop);
        loop {
            let look_again = match self.judge(venues).await {
                Ok(judged) => {
                    debug!(?judged, "a pass over the recorded signals");
                    judged.waiting > 0
                }
                Err(error) => {
                    warn!(kind = %error.kind(), %error, "the recorded signals could not be read");
                    true
                }
            };
            tokio::select! {
                () = &mut stop => return,
                () = self.recorded.notified() => {}
                () = tokio::time::sleep(LOOK_AGAIN), if look_again => {}
            }
        }
    }

    async fn judge_one(
        &self,
        store: &S,
        held: &Stored<SignalRecord>,
        venues: &SignalVenues,
    ) -> Result<SignalState, Waits> {
        let record = &held.record;
        let clock = self.clock.as_ref();
        let policy = PolicyService::new(store, clock).policy(record.profile())?;
        let venue = venues(policy.identity()).ok_or(Waits::NoVenue)?;
        let signals = SignalService::new(store, clock);
        let resolving = signals.resolve_at(
            record.profile(),
            record.signal(),
            venue.as_ref(),
            self.age_limit,
            record.received_at_ms(),
        );
        let resolved = match resolving.await {
            Ok(resolved) => Ok(resolved),
            Err(SignalError::Refused(refusal)) => Err(refusal),
            Err(SignalError::Policy(error)) => return Err(error.into()),
        };
        match ExecutionLedger::new(store, clock).judge_received(held, &resolved) {
            Ok(judged) => Ok(judged.state()),
            // Another writer judged it meanwhile: it is what that one made it.
            Err(LedgerError::Stale(_)) => Ok(store
                .signal(record.scope(), record.id())?
                .map_or(SignalState::Received, |now| now.record.state())),
            Err(error) => Err(error.into()),
        }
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
        let refusal = signal
            .addressed_to(identity)
            .and_then(|()| signal.timely(clock.now_ms(), self.age_limit))
            .err();
        let store = self.until(deadline)?;
        let ledger = ExecutionLedger::new(&store, clock);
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
                // The write may have landed, whatever can be proven of it
                // now: whoever judges looks.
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
