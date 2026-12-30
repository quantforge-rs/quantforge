//! The live plane: `GET /stream`, a WebSocket on which a session follows
//! markets' bars as they close, in the frames of
//! [`protocol::stream`](crate::protocol::stream), which is its
//! specification.
//!
//! A session opens with the client's hello, on which a version is agreed or
//! the session refused, and then follows each market it subscribes to: the
//! stored bars it asks to resume from first, then every bar [`LiveBars::publish`]
//! is handed, each once and in the order they opened, with a gap notice
//! wherever a bar does not go. Whoever stores a bar publishes it, after the
//! store has it: a subscription takes its place among a market's followers
//! before it reads the store, so a bar that is stored and published in
//! between reaches it both ways, and goes once.
//!
//! A bar's frame is written once, whatever the number of sessions that
//! follow its market, and each of them is handed the same bytes. The server
//! keeps no more of them for a session than [`LiveLimits::queue_frames`]:
//! publishing never waits for a client, and a session whose queue is full
//! is told which bars it did not get and closed, as
//! [`CloseCode::SlowConsumer`](crate::protocol::stream::CloseCode::SlowConsumer).
//! It takes them up in a new session.
//!
//! No token is checked yet: a hello's is read and never looked at, as the
//! history routes ask for none.
//!
//! - `hub`: who follows which market, and a bar handed to each of them.
//! - `subscription`: one market a session follows, what it replays, and
//!   how far the session has been sent it.
//! - `session`: one session, from its hello to its close.

mod hub;
mod session;
mod subscription;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::response::Response;
use tokio::sync::{Semaphore, watch};

use self::hub::Hub;
use super::refusal::Refusal;
use super::store::ServerStore;
use crate::model::{Candle, MarketId, TimestampMs};
use crate::protocol::VersionRange;

/// How long a stopping server waits for the sessions it has open to hear
/// that it is stopping, and close.
const SESSIONS_PATIENCE: Duration = Duration::from_secs(5);

/// The most bytes a session reads of one message from its client: a hello
/// and its token fit many times over.
const MOST_FROM_CLIENT: usize = 16 << 10;

/// What a session may do, and how much the server keeps for one. A session
/// reads the first four from its welcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveLimits {
    /// The most markets one session follows at once.
    pub max_subscriptions: u32,
    /// The most stored bars one subscription replays: the newest ones.
    pub max_resume_bars: u32,
    /// How long the server goes without hearing from a session before it
    /// pings it, and between its pings from then on; at least 1.
    pub ping_interval_ms: u32,
    /// How long the server goes without hearing from a session before it
    /// closes it; at least 1.
    pub idle_timeout_ms: u32,
    /// The most frames that wait for one session, at least 1, and no more
    /// than a queue can count. A bar that finds as many waiting ends the
    /// session as a slow consumer.
    pub queue_frames: usize,
}

impl Default for LiveLimits {
    /// 16 markets, 1,000 bars replayed, a ping after 15 seconds of silence,
    /// a close after 45, and 1,024 frames waiting: an hour of `1m` bars of
    /// 16 markets, or a minute of their `1s` bars.
    fn default() -> Self {
        Self {
            max_subscriptions: 16,
            max_resume_bars: 1_000,
            ping_interval_ms: 15_000,
            idle_timeout_ms: 45_000,
            queue_frames: 1_024,
        }
    }
}

/// The live plane: the sessions that follow markets, and the bars handed to
/// them.
#[derive(Clone)]
pub struct LiveBars {
    inner: Arc<Inner>,
}

struct Inner {
    store: ServerStore,
    limits: LiveLimits,
    /// The protocol versions a session may run at.
    versions: VersionRange,
    hub: Hub,
    /// `true` once the server stops: every session closes.
    stopping: watch::Sender<bool>,
    /// How many sessions are open.
    sessions: watch::Sender<usize>,
}

impl LiveBars {
    /// The live plane over the server's store, which a subscription's
    /// replay reads.
    pub fn new(store: ServerStore, limits: LiveLimits) -> Self {
        Self::speaking(store, limits, VersionRange::SUPPORTED)
    }

    /// [`LiveBars::new`], of a server that speaks `versions`.
    fn speaking(store: ServerStore, limits: LiveLimits, versions: VersionRange) -> Self {
        Self {
            inner: Arc::new(Inner {
                store,
                // A timer of no length never rests, a queue of none takes
                // no bar, and a queue counts its room in permits.
                limits: LiveLimits {
                    ping_interval_ms: limits.ping_interval_ms.max(1),
                    idle_timeout_ms: limits.idle_timeout_ms.max(1),
                    queue_frames: limits.queue_frames.clamp(1, Semaphore::MAX_PERMITS),
                    ..limits
                },
                versions,
                hub: Hub::default(),
                stopping: watch::channel(false).0,
                sessions: watch::channel(0).0,
            }),
        }
    }

    /// Hands `candle`, a closed bar of `market` that the store holds, to
    /// every session that follows the market, with `ingest_ms`, when the
    /// server took the bar in. Answers whether the bar is new: a market's
    /// bars are handed on in the order they opened, each once, so one that
    /// does not open after the market's last is handed to no one.
    ///
    /// Call it once the store has the bar, never before: a session that
    /// subscribes reads the store for the bars before the ones it is handed.
    /// It never waits for a client.
    pub fn publish(&self, market: &MarketId, candle: &Candle, ingest_ms: TimestampMs) -> bool {
        self.inner.hub.publish(market, candle, ingest_ms)
    }

    /// Closes every session, each told that the server is going away, and
    /// returns once they have closed, or a few seconds have passed. A
    /// session opened from then on is closed the same.
    pub async fn stop(&self) {
        self.inner.stopping.send_replace(true);
        let mut open = self.inner.sessions.subscribe();
        let closed = open.wait_for(|open| *open == 0);
        let _ = tokio::time::timeout(SESSIONS_PATIENCE, closed).await;
    }

    /// How many sessions are open.
    pub fn sessions(&self) -> usize {
        *self.inner.sessions.borrow()
    }

    fn limits(&self) -> LiveLimits {
        self.inner.limits
    }

    fn versions(&self) -> VersionRange {
        self.inner.versions
    }

    fn hub(&self) -> &Hub {
        &self.inner.hub
    }

    fn store(&self) -> &ServerStore {
        &self.inner.store
    }

    fn stopping(&self) -> watch::Receiver<bool> {
        self.inner.stopping.subscribe()
    }

    /// Counts a session as open until what this answers is dropped.
    fn session_opened(&self) -> OpenSession {
        self.inner.sessions.send_modify(|open| *open += 1);
        OpenSession(self.clone())
    }
}

impl fmt::Debug for LiveBars {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveBars")
            .field("limits", &self.inner.limits)
            .finish_non_exhaustive()
    }
}

/// A session, counted as open while this lives.
struct OpenSession(LiveBars);

impl Drop for OpenSession {
    fn drop(&mut self) {
        self.0
            .inner
            .sessions
            .send_modify(|open| *open = open.saturating_sub(1));
    }
}

/// `GET /stream`.
pub(super) async fn stream(
    State(live): State<LiveBars>,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Result<Response, Refusal> {
    let upgrade = upgrade.map_err(|rejection| {
        Refusal::invalid(format!(
            "/stream is a WebSocket, and the request is no upgrade to one: {}",
            rejection.body_text()
        ))
    })?;
    let open = live.session_opened();
    Ok(upgrade
        .max_message_size(MOST_FROM_CLIENT)
        .max_frame_size(MOST_FROM_CLIENT)
        .on_upgrade(move |socket| async move {
            let _open = open;
            session::run(socket, live).await;
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    impl LiveBars {
        /// How many sessions follow `market`.
        pub(in crate::server) fn followers(&self, market: &MarketId) -> usize {
            self.inner.hub.followers(market)
        }

        /// The live plane of a server that speaks `versions`, so that a
        /// test meets one too new for it and one too old.
        pub(in crate::server) fn of_versions(
            store: ServerStore,
            limits: LiveLimits,
            versions: VersionRange,
        ) -> Self {
            Self::speaking(store, limits, versions)
        }
    }
}
