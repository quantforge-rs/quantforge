//! What keeps an account's stream up: the listing a symbol is held to,
//! a connection opened, its key kept, and a connection given up, each as
//! `super` says it is done.

use std::sync::{Arc, PoisonError};
use std::time::Duration;

use tokio::time::Instant;
use tracing::{debug, info, warn};

use super::super::super::socket::Socket;
use super::super::event_wire::Listing;
use super::super::listen_key::is_gone;
use super::{Connection, LinePrivateStream, State};
use crate::model::futures::{ConnectionChange, StreamLoss, StreamState};
use crate::ports::ExchangeError;
use crate::ports::futures::InstrumentConnector;

impl LinePrivateStream {
    /// The line's instruments by their symbols: the listing held, or one
    /// read now where none is held, the one held is old, or `again` asks
    /// for one newer than a symbol it lacks. A listing that cannot be read
    /// again leaves the one held in place.
    pub(super) async fn listing(
        &self,
        state: &mut State,
        again: bool,
    ) -> Result<Arc<Listing>, ExchangeError> {
        let fresh_for = if again {
            self.limits.listing_again
        } else {
            self.limits.listing_kept
        };
        let held = state.listing.as_ref().map(|(_, listing)| listing.clone());
        if let Some((read, listing)) = &state.listing
            && read.elapsed() < fresh_for
        {
            return Ok(listing.clone());
        }
        let instruments = match (self.client.instruments().await, held) {
            (Ok(instruments), _) => instruments,
            (Err(error), Some(held)) => {
                warn!(
                    stream = %self.name(),
                    "the line's listing could not be read again, and the one held is kept: {error}"
                );
                return Ok(held);
            }
            (Err(error), None) => return Err(error),
        };
        let listing: Listing = instruments
            .iter()
            .map(|instrument| (instrument.id().symbol.to_string(), instrument.id().clone()))
            .collect();
        let listing = Arc::new(listing);
        state.listing = Some((Instant::now(), listing.clone()));
        Ok(listing)
    }

    /// Opens a connection: the listing, the key, then the socket.
    async fn connect(&self, state: &mut State) -> Result<Connection, ExchangeError> {
        self.listing(state, false).await?;
        let key = self.client.listen_key().await?;
        let url = key.served_at(&self.client.endpoints.private_stream)?;
        let what = self.name();
        debug!(stream = %what, "opening binance's account stream");
        let mut socket = Socket::open(&url, what.clone(), self.limits.socket)
            .await
            .map_err(|unopened| unopened.into_error(&what))?;
        let (health, clock) = (self.health.clone(), self.client.clock());
        socket.on_heard(move || {
            let mut health = health.lock().unwrap_or_else(PoisonError::into_inner);
            health.last_frame_ms = Some(clock.now_ms());
        });
        let now = Instant::now();
        Ok(Connection {
            socket,
            opened: now,
            keep_at: now + self.limits.keep_every,
            key_ends: now + self.limits.key_held,
        })
    }

    /// Until when Binance holds a key that was asked for or kept just now,
    /// by the line's clock.
    fn key_held_until_ms(&self) -> i64 {
        let held_ms = i64::try_from(self.limits.key_held.as_millis()).unwrap_or(i64::MAX);
        self.client.now_ms().saturating_add(held_ms)
    }

    /// One attempt to open a connection, no sooner than the last one that
    /// failed allows.
    pub(super) async fn open(&self, state: &mut State) -> Result<(), ExchangeError> {
        tokio::time::sleep_until(state.not_before).await;
        match self.connect(state).await {
            Ok(connection) => {
                let change = if state.was_up {
                    ConnectionChange::Restored
                } else {
                    ConnectionChange::Connected
                };
                let (now_ms, until_ms) = (self.client.now_ms(), self.key_held_until_ms());
                self.note(|health| {
                    health.state = StreamState::Connected;
                    health.since_ms = now_ms;
                    health.last_frame_ms = Some(now_ms);
                    health.subscription_until_ms = Some(until_ms);
                });
                info!(stream = %self.name(), ?change, "binance's account stream is up");
                state.was_up = true;
                state.connection = Some(connection);
                state.queue.push_back(self.connection_event(change));
                Ok(())
            }
            Err(error) => {
                state.not_before = Instant::now() + self.wait_after(&mut state.failed);
                Err(error)
            }
        }
    }

    /// The wait before the next connection, after one more that could not
    /// be opened or did not last.
    fn wait_after(&self, failed: &mut usize) -> Duration {
        *failed = failed.saturating_add(1);
        let waits = self.limits.reopen_after;
        let last = waits.len().saturating_sub(1);
        waits
            .get((*failed - 1).min(last))
            .copied()
            .unwrap_or_default()
    }

    /// Gives the connection up for `why`: the caller is told of the loss,
    /// and the next call opens another.
    pub(super) async fn lose(&self, state: &mut State, why: StreamLoss) {
        let Some(mut connection) = state.connection.take() else {
            return;
        };
        let now = Instant::now();
        let held = now.duration_since(connection.opened) >= self.limits.steady;
        if why == StreamLoss::Rotation || held {
            state.failed = 0;
            state.not_before = now;
        } else {
            state.not_before = now + self.wait_after(&mut state.failed);
        }
        state.pending = None;
        let now_ms = self.client.now_ms();
        self.note(|health| {
            health.state = StreamState::Lost;
            health.since_ms = now_ms;
            health.subscription_until_ms = None;
            health.losses = health.losses.saturating_add(1);
            health.last_loss = Some(why);
        });
        state
            .queue
            .push_back(self.connection_event(ConnectionChange::Lost));
        if why == StreamLoss::Rotation {
            info!(stream = %self.name(), "binance's account stream is rotated");
        } else {
            warn!(
                stream = %self.name(),
                why = why.as_str(),
                "binance's account stream was lost: the account is read back once it is up again"
            );
        }
        connection.socket.close().await;
    }

    /// Keeps the key, which is due, or gives the connection up where the
    /// key has ended.
    pub(super) async fn keep(&self, state: &mut State) {
        let ended = state
            .connection
            .as_ref()
            .is_none_or(|connection| Instant::now() >= connection.key_ends);
        if ended {
            return self.lose(state, StreamLoss::SubscriptionEnded).await;
        }
        let kept = self.client.keep_listen_key().await;
        let now = Instant::now();
        match kept {
            Ok(_) => {
                if let Some(connection) = state.connection.as_mut() {
                    connection.keep_at = now + self.limits.keep_every;
                    connection.key_ends = now + self.limits.key_held;
                }
                let until_ms = self.key_held_until_ms();
                self.note(|health| health.subscription_until_ms = Some(until_ms));
                debug!(stream = %self.name(), "kept the key of binance's account stream");
            }
            Err(error) if is_gone(&error) => {
                self.lose(state, StreamLoss::SubscriptionEnded).await;
            }
            Err(error) => {
                warn!(
                    stream = %self.name(),
                    "the key of binance's account stream could not be kept, and is kept again \
                     in a while: {error}"
                );
                if let Some(connection) = state.connection.as_mut() {
                    let again = now + self.limits.keep_again;
                    connection.keep_at = again.min(connection.key_ends);
                }
            }
        }
    }
}
