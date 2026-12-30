//! Where a sync's candles go: into the store, and from there on to whoever
//! publishes them ([`Publisher`]). A candle is handed on only once the write
//! that stores it has answered, which a store does after its backend's
//! commit returned: a write that fails, is rolled back, or whose answer is
//! lost hands nothing on, so no one is told of a candle the store does not
//! hold.

use std::time::Instant;

use tracing::warn;

use crate::{
    Arrival, Candle, CandleStore, CommittedBar, MarketId, Publisher, StorageError, TimestampMs,
    now_utc_ms,
};

/// When candles reached the sync: by the wall clock, which a published bar
/// says as its `ingest_ms`, and by the monotonic one, which the time a bar
/// takes to be published is measured on.
#[derive(Clone, Copy, Debug)]
pub(super) struct Received {
    ms: TimestampMs,
    at: Instant,
}

impl Received {
    /// Candles that reached the sync just now.
    pub(super) fn now() -> Self {
        Self {
            ms: now_utc_ms(),
            at: Instant::now(),
        }
    }
}

/// A sync's store, and the publisher its stored candles are handed to, if
/// it has one.
#[derive(Clone, Copy)]
pub(super) struct Sink<'a> {
    store: &'a dyn CandleStore,
    publisher: Option<&'a dyn Publisher>,
}

impl<'a> Sink<'a> {
    pub(super) fn new(store: &'a dyn CandleStore, publisher: Option<&'a dyn Publisher>) -> Self {
        Self { store, publisher }
    }

    /// Stores `candles` of `market`, which came in at `received`, in one
    /// write, and once it has answered hands each of them on, oldest first.
    /// A write that does not answer `Ok` hands none on. A candle its
    /// publisher fails is stored all the same: the failure is logged, and
    /// the candles after it are handed on.
    pub(super) fn store(
        &self,
        market: &MarketId,
        candles: &[Candle],
        received: Received,
    ) -> Result<usize, StorageError> {
        let written = self.store.upsert_candles(market, candles)?;
        let Some(publisher) = self.publisher else {
            return Ok(written);
        };
        let arrival = Arrival {
            ingest_ms: received.ms,
            ingested: received.at,
            committed: Instant::now(),
        };
        for candle in candles {
            let bar = CommittedBar {
                market,
                candle,
                arrival,
            };
            if let Err(error) = publisher.publish(&bar) {
                warn!(
                    %error,
                    exchange = %market.exchange,
                    symbol = %market.symbol,
                    interval = %market.interval,
                    open_time_ms = candle.open_time_ms,
                    "a stored candle was not published; whoever follows its market finds it in \
                     the store"
                );
            }
        }
        Ok(written)
    }
}

#[cfg(test)]
pub(crate) mod tests;
