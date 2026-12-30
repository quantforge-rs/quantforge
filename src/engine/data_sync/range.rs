//! Fetching one range of klines into the candle store, settled candles
//! only, page by page until the range ends or the run is interrupted. Data
//! sync and the live engine both drive it, and a sync that follows a stream
//! fills with it a gap the exchange has said is closed. Each page is one
//! write, and a sync that publishes hands a page's candles on once that
//! write has answered ([`Sink`]).

use std::ops::RangeInclusive;

use super::sink::{Received, Sink};
use crate::engine::{EngineError, Interrupts};
use crate::{
    Candle, CandleStore, KlinePages, MarketDataConnector, MarketId, TimestampMs, now_utc_ms,
};

/// How long after its close a candle is stored: a second, the clock drift
/// the conformance suite tolerates between this host and the exchange.
/// Until then the exchange may still add trades to it, while a stored
/// candle is final: a segment packs it for good.
pub(crate) const SETTLE_MS: TimestampMs = 1_000;

/// How long after its close a candle of `source`'s pages is stored:
/// [`SETTLE_MS`], or as much longer as the exchange says its pages may
/// still change a closed candle's row
/// ([`crate::MarketDataCapabilities::klines_settle_ms`]).
fn settle_ms(source: &dyn MarketDataConnector) -> TimestampMs {
    let stated = source.capabilities().market_data.klines_settle_ms;
    SETTLE_MS.max(TimestampMs::from(stated))
}

/// Coverage achieved by a single `sync_market_range` call.
#[derive(Clone, Debug, Default)]
pub(crate) struct SyncRangeOutcome {
    pub written: usize,
    pub first_open_time_ms: Option<i64>,
    pub last_open_time_ms: Option<i64>,
    /// The open time of the first candle fetched but held back because it
    /// had not settled, where paging stopped.
    pub unsettled_from_ms: Option<i64>,
}

/// How many of `batch`'s leading candles had settled by `cutoff_ms`, the
/// clock read before the batch was requested: those whose close time plus
/// `settle_ms` lies before it. Candles come oldest first, so the rest have
/// not settled either.
pub(crate) fn settled_len(
    batch: &[Candle],
    cutoff_ms: TimestampMs,
    settle_ms: TimestampMs,
) -> usize {
    batch
        .iter()
        .take_while(|candle| {
            candle
                .close_time_ms
                .checked_add(settle_ms)
                .is_some_and(|settled_ms| settled_ms < cutoff_ms)
        })
        .count()
}

/// Fetches `start_ms..=end_ms` of `market` from `source` into `store`, a
/// page of at most `batch_limit` candles at a time, or of as many as the
/// exchange serves in one request where that is fewer ([`KlinePages`]).
/// Once `interrupts` are asked no page is asked for: the pages stored stay,
/// and the range is left where it stands, for a later sync to take up.
/// Nothing is published: the live engine, which calls this, feeds its own
/// run and no one else.
pub(crate) async fn sync_market_range(
    source: &dyn MarketDataConnector,
    store: &dyn CandleStore,
    market: &MarketId,
    start_ms: i64,
    end_ms: i64,
    batch_limit: u16,
    interrupts: &Interrupts,
) -> Result<SyncRangeOutcome, EngineError> {
    let fetch = Fetch {
        market,
        range: start_ms..=end_ms,
        batch_limit,
        closed_through_ms: None,
    };
    let mut outcome = SyncRangeOutcome::default();
    fetch_range(
        source,
        Sink::new(store, None),
        fetch,
        interrupts,
        &mut outcome,
    )
    .await?;
    Ok(outcome)
}

/// A range of open times to fetch, and how far the exchange has said its
/// candles closed.
pub(super) struct Fetch<'a> {
    pub(super) market: &'a MarketId,
    pub(super) range: RangeInclusive<i64>,
    pub(super) batch_limit: u16,
    /// Where the exchange's stream sent a later candle as closed, the close
    /// time of the last candle before it: every candle through that one is
    /// stored however recently it closed, as settled as the clock a second
    /// later would find it.
    pub(super) closed_through_ms: Option<TimestampMs>,
}

/// The clock a candle is held to as a page is asked for at `now_ms`: one
/// that closed by `closed_through_ms` has settled whatever the clock says,
/// since the exchange has closed a later candle by then.
fn cutoff_ms(
    now_ms: TimestampMs,
    closed_through_ms: Option<TimestampMs>,
    settle_ms: TimestampMs,
) -> TimestampMs {
    closed_through_ms.map_or(now_ms, |closed_ms| {
        now_ms.max(closed_ms.saturating_add(settle_ms.saturating_add(1)))
    })
}

/// [`sync_market_range`] of `fetch` into `sink`, whose publisher is handed
/// a page's candles once the store has them. What the pages stored is
/// added to `outcome` as each is stored, so that a fetch that fails part of
/// the way leaves what it did store with its caller.
pub(super) async fn fetch_range(
    source: &dyn MarketDataConnector,
    sink: Sink<'_>,
    fetch: Fetch<'_>,
    interrupts: &Interrupts,
    outcome: &mut SyncRangeOutcome,
) -> Result<(), EngineError> {
    let Fetch {
        market,
        range,
        batch_limit,
        closed_through_ms,
    } = fetch;
    let (start_ms, end_ms) = range.into_inner();
    let settle_ms = settle_ms(source);
    let mut pages = KlinePages::new(
        source,
        market.symbol.clone(),
        market.interval,
        start_ms,
        end_ms,
        batch_limit,
    );

    while !interrupts.asked() {
        // Read before the request: the exchange may read a candle that
        // closes while the request is in flight before it closes.
        let cutoff_ms = cutoff_ms(now_utc_ms(), closed_through_ms, settle_ms);
        let Some(batch) = pages.next_page().await? else {
            break;
        };
        let received = Received::now();
        let (settled, unsettled) = batch.split_at(settled_len(&batch, cutoff_ms, settle_ms));
        if let (Some(first), Some(last)) = (settled.first(), settled.last()) {
            outcome.written += sink.store(market, settled, received)?;
            outcome.first_open_time_ms.get_or_insert(first.open_time_ms);
            outcome.last_open_time_ms = Some(last.open_time_ms);
        }
        if let Some(held_back) = unsettled.first() {
            outcome.unsettled_from_ms = Some(held_back.open_time_ms);
            break;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests;
