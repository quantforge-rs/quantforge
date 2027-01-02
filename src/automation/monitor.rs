//! The monitor: what follows one profile's account while its service runs
//! (ADR 0002 §10, §11; `docs/futures-monitor.md`).
//!
//! - **One monitor, one profile's route.** It is built for a profile the
//!   store kept, from the ports of that profile's own route
//!   ([`MonitorPorts`]), and refuses ports of another product line or
//!   environment. What it reads and records is of that account on that
//!   line alone, so the same symbol on another venue, account or line is
//!   another monitor's, with a stream, a readiness and leases of its own.
//! - **It sends nothing.** It is handed no port that opens exposure, and
//!   of the port that closes and protects, the reads alone.
//! - **An event records nothing.** [`Monitor::hear`] takes an event of the
//!   account's stream for what it asks to be read back
//!   ([`prompt_of`](super::prompt_of)); an event come twice, late or
//!   never changes nothing that a reading does not find.
//! - **A reading is the venue's own answer.** [`Monitor::reconcile`] reads
//!   back whatever is asked for, each position under its lease through
//!   [`ExecutionLedger::read_back`](super::ExecutionLedger::read_back),
//!   and every position of the account once the stream comes up and again
//!   on a timer, which is what finds an event that never came.
//! - **Entries wait.** [`Monitor::hold`] says why a position's entries are
//!   held back: the stream is down or stale, the account's modes changed,
//!   the position was not read since something asked for it or its last
//!   reading failed, or that reading found the account and the store out
//!   of step. A monitor that
//!   starts knows nothing, so nothing is ready before its first readings.
//! - **What is not the profile's is shown, and left alone.** A position
//!   no cycle of the store's is of, and one another profile's cycle is
//!   of, are read-only in the view ([`AccountView`]) and hold the
//!   instrument's entries back.
//!
//! What a host runs is [`Monitor::follow`]. A monitor blocks on its store
//! between its requests to the venue, so a host gives it a thread of its
//! own.

mod due;
mod follow;
mod pass;
mod ports;
mod set;
mod tell;
mod view;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use thiserror::Error;

use super::ledger::LedgerError;
use super::readiness::{Hold, Prompt, Readiness, prompt_of};
use crate::model::execution::{ExecutionScope, LeaseHolder, OutboxEvent};
use crate::model::futures::{
    AccountSnapshot, ConnectionChange, PositionCycleId, PrivateEvent, PrivateEventKind, ProfileId,
    ProfileIdentity,
};
use crate::model::{InstrumentId, ModelError, TimestampMs};
use crate::ports::{Clock, ExchangeError, ExecutionStore, StorageError};

use due::Due;
pub use follow::{READ_EVERY, RETRY_AFTER};
pub use pass::{Pass, READ_LEASE_MS};
pub use ports::{MonitorPorts, MonitorVenues};
pub use set::Monitors;
pub use view::{AccountView, Ownership, PositionView, Unrealized};

/// Why a monitor did not do what it was asked.
#[derive(Debug, Error)]
pub enum MonitorError {
    #[error(transparent)]
    Storage(#[from] StorageError),

    #[error(transparent)]
    Model(#[from] ModelError),

    #[error(transparent)]
    Ledger(#[from] LedgerError),

    /// The venue could not be asked. Nothing was decided.
    #[error(transparent)]
    Exchange(#[from] ExchangeError),

    /// The ports a monitor was built from are not all of its profile's
    /// own line and environment.
    #[error(
        "profile {profile} trades {expected}, and its monitor was given {found}: a monitor \
         follows its own profile's route alone"
    )]
    WrongRoute {
        profile: ProfileId,
        expected: String,
        found: String,
    },

    /// An instrument of another product line than the profile's.
    #[error("{instrument} does not trade on {line}, the line of profile {profile}")]
    OtherLine {
        profile: ProfileId,
        instrument: String,
        line: String,
    },

    /// Another writer holds the position's lease. Nothing was read, and
    /// the position stays to be read.
    #[error(
        "the position on {instrument} is leased to {holder} until {until_ms}: it is read back \
         once that writer lets it go"
    )]
    Leased {
        instrument: String,
        holder: LeaseHolder,
        until_ms: TimestampMs,
    },
}

/// Since when readings have found a position out of step, and whether
/// the outbox was told.
#[derive(Clone, Copy, Debug)]
struct Standing {
    since_ms: TimestampMs,
    told: bool,
}

/// One position as the monitor last read it, without what only a look at
/// the clock says.
#[derive(Debug)]
struct Seen {
    view: PositionView,
    differs: Option<Standing>,
}

#[derive(Debug, Default)]
struct State {
    readiness: Readiness,
    due: Due,
    positions: HashMap<InstrumentId, Seen>,
    balances: Option<AccountSnapshot>,
    /// When this process saw the stream go, while it is gone.
    lost_at_ms: Option<TimestampMs>,
    /// Closed cycles whose accounting no later reading can complete.
    given_up: HashSet<PositionCycleId>,
}

impl State {
    /// Why entries on `instrument` are held back, where the stream is
    /// `stale` or not. A position whose last attempt to be read failed
    /// waits for a reading that succeeds, whatever an earlier one found.
    fn hold(&self, instrument: &InstrumentId, stale: bool) -> Option<Hold> {
        let unread = self
            .positions
            .get(instrument)
            .is_some_and(|seen| seen.view.unread.is_some());
        let held = self.readiness.hold(instrument);
        by_health(held.or(unread.then_some(Hold::Unreconciled)), stale)
    }
}

/// What a position's readings say of its entries, with what only its
/// stream's health says: a stream that is up and went quiet holds them
/// back whatever was read.
fn by_health(held: Option<Hold>, stale: bool) -> Option<Hold> {
    match held {
        Some(Hold::StreamDown) => held,
        _ if stale => Some(Hold::StreamStale),
        _ => held,
    }
}

/// The monitor of one profile's account. See the module docs.
pub struct Monitor<'a> {
    store: &'a dyn ExecutionStore,
    clock: &'a dyn Clock,
    identity: ProfileIdentity,
    scope: ExecutionScope,
    holder: LeaseHolder,
    venue: MonitorPorts,
    watched: Vec<InstrumentId>,
    every: Duration,
    state: Mutex<State>,
}

impl fmt::Debug for Monitor<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Monitor")
            .field("profile", &self.identity)
            .field("holder", &self.holder)
            .finish_non_exhaustive()
    }
}

impl<'a> Monitor<'a> {
    /// The monitor of `identity`'s account over `store`, reading through
    /// `ports`. Refuses ports that are not of the profile's own product
    /// line and environment.
    ///
    /// `clock` is the one the ports time what they read by: a reading
    /// counts against an event by their two times. `holder` names this
    /// monitor as a position's writer, and no other writer shares it: a
    /// monitor takes a position's lease to read it back, and gives it
    /// back as soon as it has.
    pub fn new(
        store: &'a dyn ExecutionStore,
        clock: &'a dyn Clock,
        identity: ProfileIdentity,
        holder: LeaseHolder,
        ports: MonitorPorts,
    ) -> Result<Self, MonitorError> {
        let scope = ExecutionScope::of_profile(&identity);
        if let Some(found) = ports.foreign_to(&identity) {
            return Err(MonitorError::WrongRoute {
                profile: identity.id().clone(),
                expected: format!("{} {}", scope.exchange(), scope.environment()),
                found,
            });
        }
        Ok(Self {
            store,
            clock,
            identity,
            scope,
            holder,
            venue: ports.reading(),
            watched: Vec::new(),
            every: READ_EVERY,
            state: Mutex::default(),
        })
    }

    /// The same monitor, which also reads `instruments` back whenever it
    /// reads the account, flat or not: what its profile may enter, so
    /// that an entry there finds a reading to go by.
    pub fn watching(
        mut self,
        instruments: impl IntoIterator<Item = InstrumentId>,
    ) -> Result<Self, MonitorError> {
        for instrument in instruments {
            self.on_line(&instrument)?;
            if !self.watched.contains(&instrument) {
                self.watched.push(instrument);
            }
        }
        Ok(self)
    }

    /// The same monitor, which reads its whole account back every
    /// `every` and not every [`READ_EVERY`], whatever its stream brings.
    pub fn reading_every(self, every: Duration) -> Self {
        Self { every, ..self }
    }

    pub fn profile(&self) -> &ProfileIdentity {
        &self.identity
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn on_line(&self, instrument: &InstrumentId) -> Result<(), MonitorError> {
        if self.scope.trades(instrument) {
            return Ok(());
        }
        Err(MonitorError::OtherLine {
            profile: self.identity.id().clone(),
            instrument: instrument.symbol.to_string(),
            line: self.scope.exchange().to_string(),
        })
    }

    /// Takes one event of the account's stream: what it asks to be read
    /// back is read by the next [`Self::reconcile`], and entries wait for
    /// that from now on. It records nothing of the account. A connection
    /// lost or restored, a setting changed and a margin call are told to
    /// the outbox.
    pub fn hear(&self, event: &PrivateEvent) {
        let at_ms = event.meta.received_at_ms;
        let profile = self.identity.id();
        let mut tells: Vec<OutboxEvent> = Vec::new();
        {
            let mut state = self.state();
            state.readiness.told(event);
            match &event.kind {
                PrivateEventKind::Connection(ConnectionChange::Lost) => {
                    state.lost_at_ms = Some(at_ms);
                    let health = self.venue.events.health();
                    tells.push(tell::stream_lost(&self.scope, profile, at_ms, &health));
                }
                PrivateEventKind::Connection(ConnectionChange::Restored) => {
                    let lost_at_ms = state.lost_at_ms.take();
                    tells.push(tell::stream_restored(
                        &self.scope,
                        profile,
                        at_ms,
                        lost_at_ms,
                    ));
                }
                PrivateEventKind::Connection(ConnectionChange::Connected) => {
                    state.lost_at_ms = None;
                }
                PrivateEventKind::Config(update) => {
                    tells.push(tell::settings(&self.scope, profile, &event.meta, update));
                }
                PrivateEventKind::MarginCall(call) => {
                    tells.push(tell::margin_call(&self.scope, profile, &event.meta, call));
                }
                // Whatever moved a wallet, the balances shown are behind.
                PrivateEventKind::Wallet(_) => state.due.balances = true,
                _ => {}
            }
            match prompt_of(&event.kind) {
                Some(Prompt::Positions(instruments)) => {
                    for instrument in &instruments {
                        state.due.position(instrument);
                    }
                }
                Some(Prompt::Account) => state.due.account = true,
                Some(Prompt::Settings) | None => {}
            }
        }
        for event in tells {
            self.tell(event);
        }
    }

    /// Waits for the next event of the account's stream, and takes it
    /// ([`Self::hear`]). An error is of one attempt to open or read the
    /// connection, which its connector makes again no sooner than it
    /// lets itself. Dropped before it answers, it loses no event.
    pub async fn listen(&self) -> Result<PrivateEvent, ExchangeError> {
        let event = self.venue.events.next_event().await?;
        self.hear(&event);
        Ok(event)
    }

    /// The account was proven again after its own modes changed: what
    /// checks an account before its profile arms says so.
    pub fn proven(&self) {
        self.state().readiness.proven();
    }

    /// Whether the account may have moved unseen: its stream is not up,
    /// its subscription has run out, or nothing has come on it for longer
    /// than its venue keeps one quiet.
    pub fn is_stale(&self) -> bool {
        let quiet_ms = self.venue.events.capabilities().stream_quiet_ms;
        let health = self.venue.events.health();
        health.is_stale(self.clock.now_ms(), quiet_ms)
    }

    /// Why entries on `instrument` are held back, or `None` where they
    /// may go: what whoever sends an entry asks under the position's
    /// lease, before it records the order. A position whose last reading
    /// failed is unreconciled until one succeeds.
    pub fn hold(&self, instrument: &InstrumentId) -> Option<Hold> {
        let stale = self.is_stale();
        self.state().hold(instrument, stale)
    }

    /// The account as the monitor last read it, every position with why
    /// its entries are held back now.
    pub fn view(&self) -> AccountView {
        let stale = self.is_stale();
        let state = self.state();
        let mut positions: Vec<PositionView> = state
            .positions
            .values()
            .map(|seen| PositionView {
                hold: state.hold(&seen.view.instrument, stale),
                ..seen.view.clone()
            })
            .collect();
        positions.sort_by(|a, b| {
            let (a, b) = (a.instrument.symbol.as_str(), b.instrument.symbol.as_str());
            a.cmp(b)
        });
        AccountView {
            profile: self.identity.clone(),
            stream: self.venue.events.health(),
            stale,
            balances: state.balances.clone(),
            positions,
            taken_at_ms: self.clock.now_ms(),
        }
    }
}
