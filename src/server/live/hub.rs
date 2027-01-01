//! Who follows which market, and a closed bar handed to each of them: its
//! frame written once, whatever the number of sessions, and put on each
//! session's queue without waiting for any. A session whose queue is full
//! gets no more bars: what it lost is kept for its last words.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::extract::ws::Utf8Bytes;
use serde::ser::Error as _;
use tokio::sync::Notify;
use tokio::sync::mpsc::{Sender, error::TrySendError};
use tracing::error;

use crate::model::{Candle, MarketId, TimestampMs};
use crate::protocol::stream::{BarClosed, ServerFrame};
use crate::server::history::bar;

/// Room for a `bar_closed` frame's text, which runs to some 350 bytes.
const FRAME_BYTES: usize = 512;

/// A bar on its way to a session: whose subscription it is of, when it
/// opened, and its frame, the same bytes in every session's queue.
#[derive(Debug)]
pub(super) struct Queued {
    pub(super) subscription: u64,
    pub(super) open_time_ms: TimestampMs,
    pub(super) frame: Utf8Bytes,
}

/// The first and the last open time of the bars a subscription lost.
pub(super) type Lost = HashMap<u64, (TimestampMs, TimestampMs)>;

/// What a session's queue had no room for. Once a bar finds the queue full
/// the session is behind for good, and gets no bar after it.
#[derive(Debug, Default)]
pub(super) struct Lag {
    behind: AtomicBool,
    told: Notify,
    lost: Mutex<Lost>,
}

impl Lag {
    /// Whether a bar has found the session's queue full.
    pub(super) fn is_behind(&self) -> bool {
        self.behind.load(Ordering::Acquire)
    }

    /// Returns once a bar has found the session's queue full.
    pub(super) async fn behind(&self) {
        self.told.notified().await;
    }

    /// Every bar the session lost so far, by subscription.
    pub(super) fn take(&self) -> Lost {
        std::mem::take(&mut *self.lost())
    }

    fn lose(&self, subscription: u64, open_time_ms: TimestampMs) {
        widen(&mut self.lost(), subscription, open_time_ms);
        if !self.behind.swap(true, Ordering::AcqRel) {
            // Kept for a session that is not waiting just now.
            self.told.notify_one();
        }
    }

    fn lost(&self) -> MutexGuard<'_, Lost> {
        self.lost.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Counts the bar that opened at `open_time_ms` among those `subscription`
/// lost.
pub(super) fn widen(lost: &mut Lost, subscription: u64, open_time_ms: TimestampMs) {
    lost.entry(subscription)
        .and_modify(|(first, last)| {
            *first = (*first).min(open_time_ms);
            *last = (*last).max(open_time_ms);
        })
        .or_insert((open_time_ms, open_time_ms));
}

/// A market's `bar_closed` frame, written again for each of its bars
/// without its names being copied again.
#[derive(Debug)]
pub(super) struct BarFrame(ServerFrame);

impl BarFrame {
    /// The frame of `candle`, a bar of `market`.
    pub(super) fn new(market: &MarketId, candle: &Candle, ingest_ms: Option<TimestampMs>) -> Self {
        Self(ServerFrame::BarClosed(BarClosed {
            exchange: market.exchange.venue().as_str().to_string(),
            category: market.category().as_str().to_string(),
            symbol: market.symbol.as_str().to_string(),
            interval: market.interval.as_str().to_string(),
            bar: bar(candle),
            ingest_ms,
        }))
    }

    /// The frame of another bar of the same market.
    pub(super) fn set(&mut self, candle: &Candle, ingest_ms: Option<TimestampMs>) {
        if let ServerFrame::BarClosed(closed) = &mut self.0 {
            closed.bar = bar(candle);
            closed.ingest_ms = ingest_ms;
        }
    }

    /// The frame's text, in one buffer.
    pub(super) fn text(&self) -> Result<Utf8Bytes, serde_json::Error> {
        let mut text = Vec::with_capacity(FRAME_BYTES);
        serde_json::to_writer(&mut text, &self.0)?;
        let text = String::from_utf8(text).map_err(serde_json::Error::custom)?;
        Ok(Utf8Bytes::from(text))
    }
}

/// A session that follows a market.
struct Follower {
    subscription: u64,
    queue: Sender<Queued>,
    lag: Arc<Lag>,
}

/// A market: the last bar published of it, and who follows it.
#[derive(Default)]
struct Followed {
    /// The open time of the last bar published. A bar that does not open
    /// after it is not published again.
    last_open_ms: Option<TimestampMs>,
    /// The market's frame, from its first bar on.
    frame: Option<BarFrame>,
    followers: Vec<Follower>,
}

/// Every market that is followed or was published, and its followers.
#[derive(Default)]
pub(super) struct Hub {
    markets: Mutex<HashMap<MarketId, Followed>>,
    /// The number of the next subscription: none is given twice.
    next: AtomicU64,
}

impl Hub {
    /// Puts `candle`, a closed bar of `market`, on the queue of every
    /// session that follows the market, and answers whether the bar is new:
    /// one that does not open after the market's last is handed to no one.
    /// Never waits: a session whose queue is full loses the bar, and every
    /// bar after it.
    pub(super) fn publish(
        &self,
        market: &MarketId,
        candle: &Candle,
        ingest_ms: TimestampMs,
    ) -> bool {
        let open_time_ms = candle.open_time_ms;
        let mut markets = self.markets();
        if !markets.contains_key(market) {
            markets.insert(market.clone(), Followed::default());
        }
        let Some(followed) = markets.get_mut(market) else {
            return false;
        };
        if followed
            .last_open_ms
            .is_some_and(|last| open_time_ms <= last)
        {
            return false;
        }
        followed.last_open_ms = Some(open_time_ms);
        if followed.followers.is_empty() {
            return true;
        }
        let frame = match &mut followed.frame {
            Some(frame) => {
                frame.set(candle, Some(ingest_ms));
                frame
            }
            none => none.insert(BarFrame::new(market, candle, Some(ingest_ms))),
        };
        let text = match frame.text() {
            Ok(text) => text,
            Err(failure) => {
                // Its followers find the bar missing at the next one.
                error!(%failure, %market, open_time_ms, "a bar's frame cannot be written");
                return true;
            }
        };
        followed.followers.retain(|follower| {
            if follower.lag.is_behind() {
                follower.lag.lose(follower.subscription, open_time_ms);
                return true;
            }
            let queued = Queued {
                subscription: follower.subscription,
                open_time_ms,
                frame: text.clone(),
            };
            match follower.queue.try_send(queued) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    follower.lag.lose(follower.subscription, open_time_ms);
                    true
                }
                // The session has ended.
                Err(TrySendError::Closed(_)) => false,
            }
        });
        true
    }

    /// Has the session of `queue` follow `market` from the next bar
    /// published on, and answers the subscription's number.
    pub(super) fn follow(&self, market: &MarketId, queue: Sender<Queued>, lag: Arc<Lag>) -> u64 {
        let subscription = self.next.fetch_add(1, Ordering::Relaxed);
        self.markets()
            .entry(market.clone())
            .or_default()
            .followers
            .push(Follower {
                subscription,
                queue,
                lag,
            });
        subscription
    }

    /// Ends one subscription, such as one the store then refused.
    pub(super) fn unfollow(&self, market: &MarketId, subscription: u64) {
        let mut markets = self.markets();
        let Some(followed) = markets.get_mut(market) else {
            return;
        };
        followed
            .followers
            .retain(|follower| follower.subscription != subscription);
        // A name no one follows and nothing was published under is not
        // kept: a session may ask for any.
        if followed.followers.is_empty() && followed.last_open_ms.is_none() {
            markets.remove(market);
        }
    }

    /// Ends every subscription of the session of `lag`.
    pub(super) fn leave(&self, lag: &Arc<Lag>) {
        self.markets().retain(|_, followed| {
            followed
                .followers
                .retain(|follower| !Arc::ptr_eq(&follower.lag, lag));
            !followed.followers.is_empty() || followed.last_open_ms.is_some()
        });
    }

    /// How many subscriptions there are, over every market.
    pub(super) fn subscriptions(&self) -> usize {
        self.markets()
            .values()
            .map(|followed| followed.followers.len())
            .sum()
    }

    fn markets(&self) -> MutexGuard<'_, HashMap<MarketId, Followed>> {
        self.markets.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests;
