//! What becomes of a recorded signal after its delivery was answered: a
//! pass over the signals not judged yet, and the follower that runs one
//! whenever there may be something to judge.
//!
//! - **A profile's signals one after another, the profiles beside each
//!   other,** [`PROFILES_AT_ONCE`] of them at a time. A signal that cannot
//!   be judged stays `received`, and so does every later one of its
//!   profile. Another profile's are judged meanwhile: a venue that is slow
//!   holds its profile's place until it answers or its wait is over, and
//!   holds up no other profile while a place is free. What waits is read
//!   whole before any venue is asked, as far as [`READ_AHEAD`] signals.
//! - **A venue is asked once for a profile in a pass, and waited for
//!   [`VENUE_WAIT`] and no longer.** Its list answers every signal of the
//!   profile in that pass, however many wait. A venue that has not
//!   answered by then leaves the profile's signals waiting, for the next
//!   pass.
//! - **The follower looks again on a timer while something may still be
//!   there:** a signal that waits, a store that could not be read, or a
//!   commit whose answer was lost and whose record was not found.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::stream::{self, StreamExt};
use thiserror::Error;
use tokio::sync::OnceCell;
use tracing::{debug, warn};

use super::InboxService;
use crate::automation::ledger::{ExecutionLedger, LedgerError};
use crate::automation::policy::{PolicyError, PolicyService};
use crate::automation::signal::{SignalError, SignalService};
use crate::model::execution::{SignalRecord, SignalState, Stored};
use crate::model::futures::{
    FuturesInstrument, PriceSnapshot, ProfileId, ProfileIdentity, SignalId, UsdIndex,
};
use crate::model::{Asset, Environment, ExchangeId, InstrumentId};
use crate::ports::futures::{FuturesCapabilities, FuturesConnector, InstrumentConnector};
use crate::ports::{ExchangeError, ExecutionStore, PolicyStore, StorageError, StoreControl};

/// How many recorded signals [`InboxService::judge`] reads at first: as
/// many again each time the ones it has read leave some waiting.
pub const JUDGE_BATCH: usize = 64;

/// How long a pass waits for a venue's list before it leaves the signal
/// waiting.
pub const VENUE_WAIT: Duration = Duration::from_secs(5);

/// How many recorded signals a pass reads before it asks any venue,
/// unless its host says otherwise ([`InboxService::with_read_ahead`]).
/// Past that many, it judges what it has read and reads on.
pub const READ_AHEAD: usize = 4_096;

/// How many profiles a pass judges at once. As one ends, the next begins.
pub const PROFILES_AT_ONCE: usize = 16;

/// How long [`InboxService::follow`] waits before it looks again.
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
    #[error("its venue did not answer in {} s", VENUE_WAIT.as_secs())]
    VenueSilent,
}

/// One profile's signals that a pass has not looked at yet, in the order
/// they were recorded.
type Recorded = (ProfileId, Vec<Stored<SignalRecord>>);

/// What a profile's signals came to, each in its place, and the profile's
/// venue as the pass has asked it.
type Judgments = (Vec<SignalState>, Option<ListedOnce>);

/// A venue as one pass asks it for one profile: its list is read once,
/// and that reading answers every later signal of the profile in the
/// pass. A reading that failed is not kept.
struct ListedOnce {
    venue: Arc<dyn InstrumentConnector>,
    listed: OnceCell<Vec<FuturesInstrument>>,
}

impl ListedOnce {
    fn new(venue: Arc<dyn InstrumentConnector>) -> Self {
        Self {
            venue,
            listed: OnceCell::new(),
        }
    }
}

impl FuturesConnector for ListedOnce {
    fn exchange_id(&self) -> ExchangeId {
        self.venue.exchange_id()
    }

    fn environment(&self) -> Environment {
        self.venue.environment()
    }

    fn capabilities(&self) -> FuturesCapabilities {
        self.venue.capabilities()
    }
}

#[async_trait]
impl InstrumentConnector for ListedOnce {
    async fn instruments(&self) -> Result<Vec<FuturesInstrument>, ExchangeError> {
        let listed = self.listed.get_or_try_init(|| self.venue.instruments());
        listed.await.cloned()
    }

    async fn prices(&self, instrument: &InstrumentId) -> Result<PriceSnapshot, ExchangeError> {
        self.venue.prices(instrument).await
    }

    async fn usd_index(&self, asset: &Asset) -> Result<UsdIndex, ExchangeError> {
        self.venue.usd_index(asset).await
    }
}

impl<S> InboxService<S>
where
    S: ExecutionStore + PolicyStore + StoreControl,
{
    /// Judges every signal recorded and not judged yet, oldest first, and
    /// says what they came to. A signal that could not be judged stays
    /// `received`, with every later one of its profile, so a profile's
    /// signals are never judged out of order; the other profiles' go on
    /// beside it, however many of the first one's wait before them,
    /// while one of the [`PROFILES_AT_ONCE`] places is free.
    ///
    /// It blocks on the store between its requests to the venues, so a
    /// host gives it a thread of its own, and never a task beside the
    /// ones that answer deliveries.
    pub async fn judge(&self, venues: &SignalVenues) -> Result<Judged, StorageError> {
        let store = (self.within)(self.budget);
        let mut judged = Judged::default();
        let mut behind: HashSet<ProfileId> = HashSet::new();
        let mut waiting: HashSet<(ProfileId, SignalId)> = HashSet::new();
        // Each profile's venue, with the list it gave this pass: kept from
        // one read of the store to the next.
        let mut asked: HashMap<ProfileId, ListedOnce> = HashMap::new();
        let mut page = JUDGE_BATCH;
        let mut received = store.received_signals(page)?;
        // What waits is read whole before any venue is asked, as far as
        // the read-ahead: a profile whose signals lie behind many of another's
        // is then judged beside it, and not after its venue has answered.
        while received.len() >= page && page < self.read_ahead {
            page = page.saturating_mul(2).min(self.read_ahead);
            received = store.received_signals(page)?;
        }
        loop {
            let all = received.len() < page;
            let mut profiles: Vec<Recorded> = Vec::new();
            for held in received {
                let profile = held.record.profile();
                if waiting.contains(&(profile.clone(), held.record.id().clone())) {
                    continue;
                }
                match profiles.iter_mut().find(|(of, _)| of == profile) {
                    Some((_, signals)) => signals.push(held),
                    None => profiles.push((profile.clone(), vec![held])),
                }
            }
            let mut passes = Vec::with_capacity(profiles.len());
            for (at, (profile, signals)) in profiles.iter().enumerate() {
                let behind = behind.contains(profile);
                // The venue the pass has already asked for this profile.
                let asked = asked.remove(profile);
                let pass = self.judge_profile(&store, signals, behind, venues, asked);
                passes.push(async move { (at, pass.await) });
            }
            // As each profile ends, the next one begins: a profile that
            // takes long keeps its own place, and no other's.
            let came_to: Vec<(usize, Judgments)> = stream::iter(passes)
                .buffer_unordered(PROFILES_AT_ONCE)
                .collect()
                .await;
            for (at, (states, venue)) in came_to {
                let Some((profile, signals)) = profiles.get(at) else {
                    continue;
                };
                if let Some(venue) = venue {
                    asked.insert(profile.clone(), venue);
                }
                for (held, state) in signals.iter().zip(states) {
                    match state {
                        SignalState::Admitted => judged.admitted += 1,
                        SignalState::Rejected => judged.rejected += 1,
                        SignalState::Noop => judged.noop += 1,
                        SignalState::Received => {
                            judged.waiting += 1;
                            behind.insert(profile.clone());
                            waiting.insert((profile.clone(), held.record.id().clone()));
                        }
                    }
                }
            }
            if all {
                return Ok(judged);
            }
            // What waits is still the oldest there is, and a read begins
            // with it: the next one reaches twice as far.
            page = page.saturating_mul(2);
            received = store.received_signals(page)?;
        }
    }

    /// Judges recorded signals as they are recorded, until `stop`
    /// resolves, a pass in progress left where it is: a pass when it
    /// starts, which takes up what an earlier process left, one after each
    /// delivery recorded as `received`, and one a second after a pass that
    /// left a signal waiting or could not read the store, or while a
    /// commit whose answer was lost may still land.
    pub async fn follow(&self, venues: &SignalVenues, stop: impl Future<Output = ()>) {
        tokio::pin!(stop);
        loop {
            let pass = tokio::select! {
                biased;
                () = &mut stop => return,
                pass = self.judge(venues) => pass,
            };
            let look_again = match pass {
                Ok(judged) => {
                    debug!(?judged, "a pass over the recorded signals");
                    judged.waiting > 0
                }
                Err(error) => {
                    warn!(kind = %error.kind(), %error, "the recorded signals could not be read");
                    true
                }
            };
            // A commit that lost its answer lands within the minute, or
            // never: until then a pass looks for it each second, whatever
            // else woke this one.
            let unproven = self.expects_a_late_commit();
            tokio::select! {
                biased;
                () = &mut stop => return,
                () = self.recorded.notified() => {}
                () = tokio::time::sleep(LOOK_AGAIN), if look_again || unproven => {}
            }
        }
    }

    /// One profile's signals in their order: each judged until one cannot
    /// be, and that one and those after it left as they are. `venue` is
    /// the profile's venue where the pass has asked it already, and is
    /// handed back for the signals the pass reads next.
    async fn judge_profile(
        &self,
        store: &S,
        signals: &[Stored<SignalRecord>],
        mut behind: bool,
        venues: &SignalVenues,
        mut venue: Option<ListedOnce>,
    ) -> Judgments {
        let mut came_to = Vec::with_capacity(signals.len());
        for held in signals {
            let state = if behind {
                SignalState::Received
            } else {
                let judged = self.judge_one(store, held, venues, &mut venue).await;
                judged.unwrap_or_else(|error| {
                    warn!(
                        profile = %held.record.profile(),
                        signal_id = %held.record.id(),
                        %error,
                        "a recorded signal is not judged yet, and its profile's later ones wait"
                    );
                    SignalState::Received
                })
            };
            behind = state == SignalState::Received;
            came_to.push(state);
        }
        (came_to, venue)
    }

    /// Judges one signal. `venue` is its profile's venue for this pass,
    /// found at the profile's first signal and asked for its list once.
    async fn judge_one(
        &self,
        store: &S,
        held: &Stored<SignalRecord>,
        venues: &SignalVenues,
        venue: &mut Option<ListedOnce>,
    ) -> Result<SignalState, Waits> {
        let record = &held.record;
        let clock = self.clock.as_ref();
        let policy = PolicyService::new(store, clock).policy(record.profile())?;
        if venue.is_none() {
            let found = venues(policy.identity()).ok_or(Waits::NoVenue)?;
            *venue = Some(ListedOnce::new(found));
        }
        let Some(venue) = venue.as_ref() else {
            return Err(Waits::NoVenue);
        };
        let signals = SignalService::new(store, clock);
        let resolving = signals.resolve_at(
            record.profile(),
            record.signal(),
            venue,
            self.age_limit,
            record.received_at_ms(),
        );
        let resolved = match tokio::time::timeout(VENUE_WAIT, resolving).await {
            Ok(Ok(resolved)) => Ok(resolved),
            Ok(Err(SignalError::Refused(refusal))) => Err(refusal),
            Ok(Err(SignalError::Policy(error))) => return Err(error.into()),
            Err(_) => return Err(Waits::VenueSilent),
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
}
