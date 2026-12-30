//! The egress seam: where a market's closed bars go once a store has them.
//! Whoever stores a bar hands it to a [`Publisher`] after the store's write
//! of it answered, and never before, so that whoever is then told of the bar
//! finds it in the store. The server's sessions are the publisher of this
//! crate, [`LiveBars`](crate::server::LiveBars), which hands each bar to the
//! sessions of `/stream` that follow its market; an adapter to a message
//! broker is another, written outside this module against the same trait.
//!
//! # Writing a publisher
//!
//! A publisher is told of a bar by [`Publisher::publish`], which holds it to
//! these rules:
//!
//! - **It never waits.** It is called on its ingester's own thread, between
//!   two bars, and the next bar is not stored until it answers. One that
//!   sends over a network puts the bar on a queue of its own and answers; a
//!   consumer that falls behind is its to drop or to queue for, as the
//!   server's sessions are dropped once their queue is full.
//! - **It hands on a market's bars in the order they opened, each once.** An
//!   ingester hands a market's bars on oldest first, but it may hand one on
//!   again: after a write whose answer was lost, which it makes again, and as
//!   it takes a market up after a failure. So a publisher keeps the open time
//!   of the last bar it handed on of each market, and passes over a bar that
//!   does not open after it. What follows a market is then sent a sequence of
//!   strictly rising open times, whatever its ingester did.
//! - **It names what it could not do.** A bar it cannot hand on is answered
//!   with a [`PublishError`], which its ingester logs before it goes on: the
//!   bar is stored, and is not handed on again. It never panics.
//! - **It keeps the bar as it is.** A bar's decimals are the exchange's own
//!   text, scale and all, as the store holds them; a publisher that writes
//!   the bar out writes them digit for digit, as the frames of
//!   [`protocol::stream`](crate::protocol::stream) do.
//!
//! # What an ingester promises
//!
//! - **After the commit, never before.** A bar is handed on only once the
//!   write that stores it answered `Ok`, which a store gives only after its
//!   backend's commit returned (`docs/storage-durability.md`). A write that
//!   failed, was rolled back, or whose outcome is unknown hands nothing on;
//!   the write is made again first.
//! - **One ingester follows a market for a publisher.** Two of them would
//!   each hand the market's bars on in order, and the publisher would pass
//!   over whichever came second. Another writer of the same store, a `data
//!   sync` beside a server or a second server on one PostgreSQL database, is
//!   harmless: an ingester stores each bar itself, which changes nothing
//!   where the other was first, and hands it on once its own write answered.

use std::time::Instant;

use thiserror::Error;

use crate::model::{Candle, MarketId, TimestampMs};

/// When a bar reached its ingester, and when its store answered for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arrival {
    /// When the ingester took the bar in, by the wall clock: what a
    /// `bar_closed` frame says as its `ingest_ms`.
    pub ingest_ms: TimestampMs,
    /// The same moment by the monotonic clock, from which a publisher
    /// measures how long the bar took to be handed on.
    pub ingested: Instant,
    /// When the store answered that it holds the bar: the write that stores
    /// it had committed by then.
    pub committed: Instant,
}

/// A closed bar its store holds, on its way to whoever follows its market.
#[derive(Clone, Copy, Debug)]
pub struct CommittedBar<'a> {
    pub market: &'a MarketId,
    pub candle: &'a Candle,
    pub arrival: Arrival,
}

/// Why a publisher did not hand a bar on. The bar is stored all the same,
/// and its ingester goes on with the next one.
#[derive(Error, Debug)]
#[error("the bar was not published: {reason}")]
pub struct PublishError {
    reason: String,
}

impl PublishError {
    /// A failure to hand a bar on, for `reason`, which an operator reads in
    /// the ingester's log.
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

/// Where a market's closed bars go once a store has them: see the module
/// docs for what an implementation is held to, and what its caller promises.
pub trait Publisher: Send + Sync {
    /// Hands `bar` on to whoever follows its market, without waiting for
    /// any of them, unless the market's last bar handed on opened at the
    /// same time or later.
    fn publish(&self, bar: &CommittedBar<'_>) -> Result<(), PublishError>;
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;

    use super::*;

    /// A publisher that keeps what it is handed, as it is handed it, for the
    /// tests of whoever publishes.
    #[derive(Debug, Default)]
    pub(crate) struct Recorded {
        bars: Mutex<Vec<(MarketId, Candle, Arrival)>>,
        /// The open times it refuses, each once.
        refused: Mutex<Vec<TimestampMs>>,
    }

    impl Recorded {
        /// A publisher that fails the bars that open at `open_times`, each
        /// the first time it is handed it.
        pub(crate) fn refusing(open_times: &[TimestampMs]) -> Self {
            Self {
                bars: Mutex::default(),
                refused: Mutex::new(open_times.to_vec()),
            }
        }

        /// The open times of the bars handed on, in the order they came.
        pub(crate) fn open_times(&self) -> Vec<TimestampMs> {
            let bars = self.bars.lock().expect("the bars");
            bars.iter().map(|(_, bar, _)| bar.open_time_ms).collect()
        }

        /// Every bar handed on, in the order they came.
        pub(crate) fn bars(&self) -> Vec<(MarketId, Candle, Arrival)> {
            self.bars.lock().expect("the bars").clone()
        }
    }

    impl Publisher for Recorded {
        fn publish(&self, bar: &CommittedBar<'_>) -> Result<(), PublishError> {
            let open_time_ms = bar.candle.open_time_ms;
            let mut refused = self.refused.lock().expect("the refusals");
            if let Some(at) = refused.iter().position(|time| *time == open_time_ms) {
                refused.remove(at);
                return Err(PublishError::new("the broker is away"));
            }
            self.bars.lock().expect("the bars").push((
                bar.market.clone(),
                bar.candle.clone(),
                bar.arrival,
            ));
            Ok(())
        }
    }

    #[test]
    fn a_publishers_failure_says_why_in_an_operators_words() {
        assert_eq!(
            PublishError::new("the broker is away").to_string(),
            "the bar was not published: the broker is away"
        );
    }
}
