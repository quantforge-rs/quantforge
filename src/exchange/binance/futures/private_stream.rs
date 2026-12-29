//! An account's stream of events on one line, kept up behind the port its
//! caller reads ([`PrivateEventConnector`]): the key it is opened by
//! ([`super::listen_key`]), the connection on the line's private route, and
//! each frame read into the shared contract's events
//! ([`super::event_wire`]).
//!
//! - **The route.** USDⓈ-M serves an account's stream on its `private`
//!   route alone, at `ws/<listenKey>` under it; COIN-M's page names no
//!   route, and serves it at `ws/<listenKey>` under its stream host. Both
//!   are the line's `private_stream` endpoint.
//! - **The key is kept.** Binance holds a key for 60 minutes from when it
//!   was asked for or last kept, so it is kept every 30, though frames
//!   keep coming meanwhile. A renewal that fails is tried again each
//!   minute. A key Binance no longer holds, by its own refusal or by its
//!   `listenKeyExpired`, and one that could not be kept before its hour
//!   ended, loses the connection: nothing more comes on a key that has
//!   ended, though the connection stays open.
//! - **A connection is rotated.** Binance ends one at the 24-hour mark, so
//!   one that has been open half an hour less is closed and the next
//!   opened at once. It pings a futures connection every three minutes, so
//!   one on which nothing has come for three of them is given up for lost.
//! - **Every end is a loss, and the next connection a restoration.** A
//!   rotation is one too: what moved between two connections came on
//!   neither, so the caller is told `Lost` and then `Restored`, and reads
//!   the account back as after any other loss. Nothing is taken up where a
//!   connection left off, since Binance numbers no event.
//! - **It is opened again within bounds.** After a connection that could
//!   not be opened, or that did not last a minute, the next waits: a
//!   second, then two, four, eight, sixteen, and thirty from then on. One
//!   call makes one attempt, and an attempt that fails is that call's
//!   error, so a caller that asks in a loop is held to the same waits.
//! - **What cannot be read loses the connection.** A frame that is no
//!   event, or an event whose fields are not as Binance documents them, may
//!   have been a fill: the call fails with what was wrong, the connection
//!   is given up, and the account is read back after the next one opens.
//!
//! A symbol is held to the line's own listing, read as the connection
//! opens and again every fifteen minutes; an event of a symbol it lacks has
//! it read once more, no sooner than a minute after the last reading.
//!
//! The key opens the account's events to whoever holds it, so neither it
//! nor the stream's URL is ever logged.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use tokio::time::Instant;
use tracing::debug;

mod upkeep;

use super::super::socket::{Limits, Read, Socket};
use super::client::BinanceFuturesClient;
use super::event_wire::{self, Listing, Said, Told};
use super::stream;
use crate::model::futures::{
    ConnectionChange, EventMeta, PrivateEvent, PrivateEventKind, StreamHealth, StreamLoss,
};
use crate::model::{Environment, ExchangeId, TimestampMs, VenueAccountId};
use crate::ports::ExchangeError;
use crate::ports::futures::{FuturesCapabilities, FuturesConnector, PrivateEventConnector};

/// How a stream is kept up: how long each thing lasts, and how long each
/// wait is. [`LIMITS`] is Binance's, and a test's are shorter.
#[derive(Clone, Copy, Debug)]
pub(super) struct StreamLimits {
    /// How long a connection lasts, and how long it may stay quiet.
    pub(super) socket: Limits,
    /// How long Binance holds a key that is not kept.
    pub(super) key_held: Duration,
    /// How long after a key was asked for, or kept, it is kept again.
    pub(super) keep_every: Duration,
    /// How long after a renewal that failed the next is tried.
    pub(super) keep_again: Duration,
    /// The wait before a connection is opened again: the n-th of them
    /// after n in a row that could not be opened or did not last, and the
    /// last from then on.
    pub(super) reopen_after: &'static [Duration],
    /// How long a connection has to last to count as one that held.
    pub(super) steady: Duration,
    /// How long a listing is read symbols by before it is read again.
    pub(super) listing_kept: Duration,
    /// How soon after a listing was read a symbol it lacks has it read
    /// once more.
    pub(super) listing_again: Duration,
}

impl StreamLimits {
    /// How long a connection may bring nothing before it is taken for lost.
    pub(super) fn quiet_ms(&self) -> i64 {
        i64::try_from(self.socket.silence.as_millis()).unwrap_or(i64::MAX)
    }
}

/// Binance's own, as its pages state them, and the waits chosen here.
pub(super) const LIMITS: StreamLimits = StreamLimits {
    socket: stream::LIMITS,
    key_held: Duration::from_secs(60 * 60),
    keep_every: Duration::from_secs(30 * 60),
    keep_again: Duration::from_secs(60),
    reopen_after: &[
        Duration::from_secs(1),
        Duration::from_secs(2),
        Duration::from_secs(4),
        Duration::from_secs(8),
        Duration::from_secs(16),
        Duration::from_secs(30),
    ],
    steady: Duration::from_secs(60),
    listing_kept: Duration::from_secs(15 * 60),
    listing_again: Duration::from_secs(60),
};

/// One open connection, and the key it was opened by.
pub(super) struct Connection {
    pub(super) socket: Socket,
    pub(super) opened: Instant,
    /// When the key is next kept.
    pub(super) keep_at: Instant,
    /// When the key ends unless it is kept before.
    pub(super) key_ends: Instant,
}

/// What the stream holds between two calls.
pub(super) struct State {
    pub(super) connection: Option<Connection>,
    /// Events read and not handed on yet.
    pub(super) queue: VecDeque<PrivateEvent>,
    /// A frame that was received and not read yet, with when it was
    /// received: a call given up while it was read leaves it here, and the
    /// next reads it as of that moment.
    pub(super) pending: Option<(String, TimestampMs)>,
    /// Whether a connection was up before: the next is a restoration.
    pub(super) was_up: bool,
    /// How many connections in a row could not be opened or did not last.
    pub(super) failed: usize,
    /// When the next connection may be opened.
    pub(super) not_before: Instant,
    /// The line's instruments, and when they were read.
    pub(super) listing: Option<(Instant, Arc<Listing>)>,
}

/// One account's stream of events on one line.
pub(super) struct LinePrivateStream {
    pub(super) client: BinanceFuturesClient,
    pub(super) limits: StreamLimits,
    state: tokio::sync::Mutex<State>,
    pub(super) health: Arc<Mutex<StreamHealth>>,
}

impl fmt::Debug for LinePrivateStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinePrivateStream")
            .field("line", &self.client.line.exchange)
            .field("health", &self.health())
            .finish_non_exhaustive()
    }
}

impl LinePrivateStream {
    /// The stream of the account behind `client`'s credentials, which no
    /// connection is opened for until it is first read.
    pub(super) fn new(client: BinanceFuturesClient) -> Self {
        Self::within(client, LIMITS)
    }

    /// The same, kept up within `limits`.
    pub(super) fn within(client: BinanceFuturesClient, limits: StreamLimits) -> Self {
        let health = StreamHealth::unopened(client.now_ms());
        Self {
            client,
            limits,
            state: tokio::sync::Mutex::new(State {
                connection: None,
                queue: VecDeque::new(),
                pending: None,
                was_up: false,
                failed: 0,
                not_before: Instant::now(),
                listing: None,
            }),
            health: Arc::new(Mutex::new(health)),
        }
    }

    pub(super) fn name(&self) -> String {
        format!("{} account stream", self.client.line.product.name)
    }

    /// Changes the health reading.
    pub(super) fn note(&self, change: impl FnOnce(&mut StreamHealth)) {
        change(&mut self.health.lock().unwrap_or_else(PoisonError::into_inner));
    }

    /// An event of the connection itself, as of now.
    pub(super) fn connection_event(&self, change: ConnectionChange) -> PrivateEvent {
        PrivateEvent {
            meta: EventMeta {
                received_at_ms: self.client.now_ms(),
                venue_time_ms: None,
                sequence: None,
            },
            kind: PrivateEventKind::Connection(change),
        }
    }

    /// What `text` says, by the listing held; where it names a symbol that
    /// listing lacks, by one read again, if the last is not too new.
    async fn told(&self, state: &mut State, text: &str) -> Result<Told, ExchangeError> {
        let owner = match &self.client.confirmed {
            Some(VenueAccountId::Venue(id)) => Some(id.as_str().to_string()),
            _ => None,
        };
        let line = self.client.line;
        let listing = self.listing(state, false).await?;
        let told = event_wire::read(text, line, &listing, owner.as_deref())?;
        if told.unlisted.is_empty() {
            return Ok(told);
        }
        let again = self.listing(state, true).await?;
        let told = if Arc::ptr_eq(&again, &listing) {
            told
        } else {
            event_wire::read(text, line, &again, owner.as_deref())?
        };
        for symbol in &told.unlisted {
            debug!(
                stream = %self.name(),
                symbol,
                "an event of a symbol the line does not list: passed over"
            );
        }
        Ok(told)
    }

    /// Reads the frame kept as pending into the events it is, each as of
    /// when the frame was received: a call given up while the listing was
    /// read again reads the frame later, and it came no later for that.
    async fn frame(&self, state: &mut State) -> Result<(), ExchangeError> {
        let Some((text, received_at_ms)) = state.pending.clone() else {
            return Ok(());
        };
        let told = match self.told(state, &text).await {
            Ok(told) => told,
            Err(error) => {
                self.lose(state, StreamLoss::Unreadable).await;
                return Err(error);
            }
        };
        state.pending = None;
        let kinds = match told.said {
            Said::KeyExpired => {
                self.lose(state, StreamLoss::SubscriptionEnded).await;
                return Ok(());
            }
            Said::Events(kinds) => kinds,
        };
        if !kinds.is_empty() {
            self.note(|health| health.last_event_ms = Some(received_at_ms));
        }
        let meta = EventMeta {
            received_at_ms,
            venue_time_ms: told.venue_time_ms,
            sequence: None,
        };
        let events = kinds.into_iter().map(|kind| PrivateEvent { meta, kind });
        state.queue.extend(events);
        Ok(())
    }

    /// Takes what comes next on the connection, or keeps its key where
    /// that is due first.
    async fn read(&self, state: &mut State) -> Result<(), ExchangeError> {
        let Some(connection) = state.connection.as_mut() else {
            return Ok(());
        };
        let due = connection.keep_at.min(connection.key_ends);
        // Either goes first where both are ready, by turns of chance: a key
        // that is due does not wait for frames that keep coming to stop,
        // nor a frame behind a renewal that every call of a reader who
        // gives each up early begins again. A read given up for the key
        // loses no frame, and does not start the connection's silence anew.
        let read = tokio::select! {
            () = tokio::time::sleep_until(due) => None,
            read = connection.socket.next() => Some(read),
        };
        match read {
            None => self.keep(state).await,
            Some(Ok(Read::Text(text))) => {
                state.pending = Some((text.as_str().to_string(), self.client.now_ms()));
                return self.frame(state).await;
            }
            Some(Ok(Read::Lifetime)) => self.lose(state, StreamLoss::Rotation).await,
            Some(Ok(Read::Closed)) => self.lose(state, StreamLoss::Closed).await,
            Some(Err(error)) => {
                debug!(stream = %self.name(), "binance's account stream failed: {error}");
                self.lose(state, StreamLoss::Broken).await;
            }
        }
        Ok(())
    }
}

impl FuturesConnector for LinePrivateStream {
    fn exchange_id(&self) -> ExchangeId {
        self.client.exchange_id()
    }

    fn environment(&self) -> Environment {
        self.client.environment()
    }

    fn capabilities(&self) -> FuturesCapabilities {
        self.client.capabilities()
    }
}

#[async_trait]
impl PrivateEventConnector for LinePrivateStream {
    async fn next_event(&self) -> Result<PrivateEvent, ExchangeError> {
        let mut state = self.state.lock().await;
        loop {
            if let Some(event) = state.queue.pop_front() {
                return Ok(event);
            }
            if state.pending.is_some() {
                self.frame(&mut state).await?;
            } else if state.connection.is_none() {
                self.open(&mut state).await?;
            } else {
                self.read(&mut state).await?;
            }
        }
    }

    fn health(&self) -> StreamHealth {
        *self.health.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests;
