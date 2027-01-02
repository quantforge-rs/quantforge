//! One monitor for each profile a store holds: how a host routes its
//! monitors, by each profile's stored identity and nothing else.

use std::fmt;
use std::future::Future;
use std::time::Duration;

use futures_util::future::join_all;
use tokio::sync::Notify;
use tracing::warn;

use super::{AccountView, Monitor, MonitorError, MonitorVenues};
use crate::automation::readiness::Hold;
use crate::model::InstrumentId;
use crate::model::execution::LeaseHolder;
use crate::model::futures::ProfileId;
use crate::ports::{Clock, ExecutionStore, PolicyStore};

/// The monitors of a store's profiles, each on its own profile's route.
pub struct Monitors<'a> {
    monitors: Vec<Monitor<'a>>,
    unrouted: Vec<ProfileId>,
}

impl fmt::Debug for Monitors<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Monitors")
            .field("monitors", &self.monitors)
            .field("unrouted", &self.unrouted)
            .finish()
    }
}

impl<'a> Monitors<'a> {
    /// Opens a monitor for every profile `policies` holds, through the
    /// ports `venues` gives for that profile's stored identity, watching
    /// the instruments of its policy's assets. A profile `venues` has no
    /// ports for gets no monitor, and is [`Self::unrouted`]: nothing says
    /// its entries may go.
    ///
    /// Each monitor holds leases as `holder` with its own number after
    /// it, so that no two of them, and no other writer, share a name.
    pub fn open(
        policies: &dyn PolicyStore,
        store: &'a dyn ExecutionStore,
        clock: &'a dyn Clock,
        holder: &LeaseHolder,
        venues: &MonitorVenues,
    ) -> Result<Self, MonitorError> {
        let mut monitors = Vec::new();
        let mut unrouted = Vec::new();
        for identity in policies.profiles()? {
            let Some(ports) = venues(&identity) else {
                warn!(
                    profile = %identity.id(),
                    "a profile has no route, so it has no monitor and its entries wait"
                );
                unrouted.push(identity.id().clone());
                continue;
            };
            let watched: Vec<InstrumentId> = policies
                .profile_policy(identity.id())?
                .map(|policy| {
                    let assets = policy.assets().iter();
                    assets.map(|asset| asset.instrument().clone()).collect()
                })
                .unwrap_or_default();
            let own = LeaseHolder::new(format!("{holder}.{}", monitors.len() + 1))?;
            let monitor = Monitor::new(store, clock, identity, own, ports)?.watching(watched)?;
            monitors.push(monitor);
        }
        Ok(Self { monitors, unrouted })
    }

    /// The same monitors, each reading its whole account back every
    /// `every` ([`Monitor::reading_every`]).
    pub fn reading_every(self, every: Duration) -> Self {
        Self {
            monitors: self
                .monitors
                .into_iter()
                .map(|monitor| monitor.reading_every(every))
                .collect(),
            ..self
        }
    }

    /// The monitor of `profile`'s account, where it has one.
    pub fn of(&self, profile: &ProfileId) -> Option<&Monitor<'a>> {
        self.monitors
            .iter()
            .find(|monitor| monitor.profile().id() == profile)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Monitor<'a>> {
        self.monitors.iter()
    }

    /// The profiles the host gave no route for.
    pub fn unrouted(&self) -> &[ProfileId] {
        &self.unrouted
    }

    /// Why `profile`'s entries on `instrument` are held back, or `None`
    /// where they may go. A profile without a monitor follows no stream,
    /// so its entries never go.
    pub fn hold(&self, profile: &ProfileId, instrument: &InstrumentId) -> Option<Hold> {
        match self.of(profile) {
            Some(monitor) => monitor.hold(instrument),
            None => Some(Hold::StreamDown),
        }
    }

    /// Every monitored account as it was last read, in the order the
    /// store lists its profiles.
    pub fn views(&self) -> Vec<AccountView> {
        self.monitors.iter().map(Monitor::view).collect()
    }

    /// Follows every account until `stop` resolves, each monitor beside
    /// the others ([`Monitor::follow`]): one account's venue that is slow
    /// or down holds up its own readings alone.
    pub async fn follow(&self, stop: impl Future<Output = ()>) {
        let stopped = Notify::new();
        // A `Notified` is told from the moment it is made, polled or not,
        // so no monitor misses the stop.
        let following = join_all(
            self.monitors
                .iter()
                .map(|monitor| monitor.follow(stopped.notified())),
        );
        tokio::pin!(following);
        tokio::select! {
            biased;
            () = stop => {}
            _ = &mut following, if !self.monitors.is_empty() => return,
        }
        stopped.notify_waiters();
        following.await;
    }
}
