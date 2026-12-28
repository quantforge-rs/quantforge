//! Historical and incremental candle ingestion: pulls klines from a
//! [`MarketDataConnector`] in bounded batches, writes the settled ones to a
//! [`CandleStore`], optionally follows the tail, and keeps the market's
//! segments packed in a [`SegmentStore`]. The range fetch is `pub(crate)` —
//! [`live`](super::live) drives it to keep its own poll loop fed.
//!
//! A candle is stored only once it has settled, a second after its close:
//! the one still forming is fetched again on a later pass. Every stored
//! candle is then final, which is what lets a segment pack it for good.
//!
//! A sync that follows the tail learns of the candles that close in one of
//! two ways ([`SyncTransport`]): it reads the pages again every
//! `poll_interval`, or it takes each candle from the exchange's stream as
//! the exchange closes it, and fills from the pages whatever closed while
//! no connection was open ([`stream`]).

mod range;
mod stream;

pub(crate) use range::sync_market_range;

use crate::engine::{EngineError, Interrupts};
use crate::{CandleStore, MarketDataConnector, MarketId, SegmentStore, now_utc_ms};
use std::time::Duration;
use tracing::{info, warn};

#[derive(Clone, Debug)]
pub struct DataSyncConfig {
    pub market: MarketId,
    pub start_time_ms: Option<i64>,
    pub end_time_ms: Option<i64>,
    pub batch_limit: u16,
    pub follow: bool,
    /// How long a sync that follows over the pages waits between passes.
    pub poll_interval: Duration,
    /// How many iterations a sync runs at most: passes over the pages, and
    /// candles taken from the stream.
    pub max_loops: Option<usize>,
    /// How a sync that follows learns of the candles that close. A sync
    /// that ends after its first pass reads the pages alone, whichever this
    /// is.
    pub transport: SyncTransport,
}

/// How a sync that follows a market learns of the candles that close.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncTransport {
    /// It reads the exchange's pages again every `poll_interval`.
    Rest,
    /// It takes each candle from the exchange's stream as the candle
    /// closes, where the exchange pushes them
    /// ([`StreamCapabilities::klines`](crate::StreamCapabilities)), and
    /// fills from the pages what closed while no connection was open.
    Stream,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DataSyncSummary {
    pub iterations: usize,
    pub written: usize,
    /// Open time of the first candle written by this sync, if any. Together
    /// with `last_open_time_ms` this reports the actually covered range, which
    /// can be smaller than the requested one when the exchange has no data.
    pub first_synced_open_time_ms: Option<i64>,
    pub last_open_time_ms: Option<i64>,
    /// Windows packed into a new segment, for the first time or because
    /// their candles changed. Always 0 without [`DataSyncEngine::with_segments`].
    pub segments_built: usize,
}

pub struct DataSyncEngine<'a> {
    source: &'a dyn MarketDataConnector,
    store: &'a dyn CandleStore,
    segments: Option<&'a dyn SegmentStore>,
    interrupts: Interrupts,
}

impl<'a> std::fmt::Debug for DataSyncEngine<'a> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DataSyncEngine").finish_non_exhaustive()
    }
}

/// Where a sync stands between its iterations.
#[derive(Debug)]
struct Progress {
    summary: DataSyncSummary,
    /// The open time of the next candle the sync takes.
    next_start_time_ms: i64,
    /// The end of the range the last pass read.
    last_effective_end_ms: i64,
    /// Where the last pass held back a candle that had not settled.
    unsettled_from_ms: Option<i64>,
    /// Whether the segments have been packed since a refresh last failed.
    refreshed: bool,
}

impl Progress {
    /// Whether the sync takes another iteration: not once it has run
    /// `max_loops`, nor once a bounded window is complete.
    fn goes_on(&self, cfg: &DataSyncConfig) -> bool {
        should_continue(cfg, self.next_start_time_ms, self.summary.iterations)
    }
}

impl<'a> DataSyncEngine<'a> {
    pub fn new(source: &'a dyn MarketDataConnector, store: &'a dyn CandleStore) -> Self {
        Self {
            source,
            store,
            segments: None,
            interrupts: Interrupts::new(),
        }
    }

    /// Packs the market's segments after the first pass and after every
    /// pass that writes candles.
    pub fn with_segments(mut self, segments: &'a dyn SegmentStore) -> Self {
        self.segments = Some(segments);
        self
    }

    /// Stops the sync once `interrupts` are asked: no page is asked for
    /// after them, the pass in hand packs what it stored, and the sleep
    /// before the next pass, or the wait for the stream's next candle, ends
    /// at once. Without them a sync stops only at its end, or after
    /// `max_loops` iterations.
    pub fn with_interrupts(mut self, interrupts: &Interrupts) -> Self {
        self.interrupts = interrupts.clone();
        self
    }

    /// Syncs `cfg`'s window: a first pass over the pages, then, for a sync
    /// that follows, the transport `cfg` names until the window is complete,
    /// the iterations are spent, or the run is asked to stop. A sync that
    /// would follow a stream the exchange does not push is refused before
    /// its first request, and so is one whose source is of another product
    /// line than its market: a symbol of one name trades on several lines,
    /// and one line's candles are never stored under another's key.
    pub async fn run(&self, cfg: &DataSyncConfig) -> Result<DataSyncSummary, EngineError> {
        if self.source.exchange_id() != cfg.market.exchange {
            return Err(EngineError::InvalidConfig(format!(
                "{} {} {} cannot be synced from {}: a sync's source and its market are of one \
                 product line",
                cfg.market.exchange,
                cfg.market.symbol,
                cfg.market.interval,
                self.source.exchange_id()
            )));
        }
        if cfg.transport == SyncTransport::Stream && !self.source.capabilities().streams.klines {
            return Err(EngineError::InvalidConfig(format!(
                "{} pushes no candles, so {} {} cannot be followed by its stream: follow it \
                 over its pages",
                self.source.exchange_id(),
                cfg.market.symbol,
                cfg.market.interval
            )));
        }
        let start_time_ms = initial_start_time_ms(cfg, now_utc_ms());
        let mut progress = Progress {
            summary: DataSyncSummary::default(),
            next_start_time_ms: start_time_ms,
            // Every sync makes its first pass, which sets it.
            last_effective_end_ms: start_time_ms,
            unsettled_from_ms: None,
            refreshed: false,
        };

        self.pass(cfg, &mut progress).await?;
        if progress.goes_on(cfg) {
            match cfg.transport {
                SyncTransport::Rest => self.poll(cfg, &mut progress).await?,
                SyncTransport::Stream => self.follow_stream(cfg, &mut progress).await?,
            }
        }

        // A bounded sync that ends before reaching its end boundary leaves a
        // gap the operator would otherwise only discover via `data validate`:
        // not one the operator stopped, which leaves it for them to take up.
        if !self.interrupts.asked()
            && is_uncovered(
                cfg,
                progress.next_start_time_ms,
                progress.last_effective_end_ms,
                progress.unsettled_from_ms,
            )
        {
            warn!(
                uncovered_start_ms = progress.next_start_time_ms,
                uncovered_end_ms = progress.last_effective_end_ms,
                "bounded sync ended with an uncovered range; the exchange returned \
                 no candles for it"
            );
        }

        Ok(progress.summary)
    }

    /// Follows the market over its pages: a pass every `poll_interval`.
    async fn poll(&self, cfg: &DataSyncConfig, progress: &mut Progress) -> Result<(), EngineError> {
        while !self.interrupts.sleep(cfg.poll_interval).await {
            self.pass(cfg, progress).await?;
            if !progress.goes_on(cfg) {
                break;
            }
        }
        Ok(())
    }

    /// One iteration over the pages: from the next candle to the end that
    /// the clock and the window allow.
    async fn pass(&self, cfg: &DataSyncConfig, progress: &mut Progress) -> Result<(), EngineError> {
        let end_time_ms = effective_end_time_ms(cfg, now_utc_ms());
        progress.last_effective_end_ms = end_time_ms;

        if progress.next_start_time_ms <= end_time_ms {
            let outcome = sync_market_range(
                self.source,
                self.store,
                &cfg.market,
                progress.next_start_time_ms,
                end_time_ms,
                cfg.batch_limit,
                &self.interrupts,
            )
            .await?;
            progress.unsettled_from_ms = outcome.unsettled_from_ms;
            self.record(cfg, progress, outcome.written, outcome.first_open_time_ms)?;
        } else {
            info!(
                next_start_time_ms = progress.next_start_time_ms,
                end_time_ms, "data sync is waiting for the requested time window"
            );
        }
        progress.summary.iterations += 1;
        Ok(())
    }

    /// Takes in what an iteration stored, `written` candles from
    /// `first_open_time_ms` on: the summary's counts, the segments, which
    /// are packed after the first iteration and after every one that
    /// writes, and the open time of the next candle the sync takes.
    fn record(
        &self,
        cfg: &DataSyncConfig,
        progress: &mut Progress,
        written: usize,
        first_open_time_ms: Option<i64>,
    ) -> Result<(), EngineError> {
        let summary = &mut progress.summary;
        summary.written += written;
        if summary.first_synced_open_time_ms.is_none() {
            summary.first_synced_open_time_ms = first_open_time_ms;
        }
        summary.last_open_time_ms = self.store.max_open_time_ms(&cfg.market)?;

        if let Some(segments) = self.segments
            && (written > 0 || !progress.refreshed)
        {
            match segments.refresh_segments(&cfg.market) {
                Ok(refresh) => {
                    progress.refreshed = true;
                    summary.segments_built += refresh.built;
                    info!(
                        built = refresh.built,
                        unchanged = refresh.unchanged,
                        blocked = refresh.blocked,
                        "segments refreshed"
                    );
                }
                Err(error) => {
                    // The dirty marks remain; a later pass repacks them.
                    progress.refreshed = false;
                    warn!(%error, "segment refresh failed; candles are stored");
                }
            }
        }

        if let Some(max_open_time_ms) = summary.last_open_time_ms {
            progress.next_start_time_ms = progress
                .next_start_time_ms
                .max(max_open_time_ms + cfg.market.interval.step_ms());
        }

        info!(
            written,
            total_written = summary.written,
            next_start_time_ms = progress.next_start_time_ms,
            last_open_time_ms = ?summary.last_open_time_ms,
            "data sync iteration finished"
        );
        Ok(())
    }
}

fn initial_start_time_ms(cfg: &DataSyncConfig, now_ms: i64) -> i64 {
    cfg.start_time_ms.unwrap_or(now_ms)
}

fn effective_end_time_ms(cfg: &DataSyncConfig, now_ms: i64) -> i64 {
    cfg.end_time_ms
        .map(|end_time_ms| end_time_ms.min(now_ms))
        .unwrap_or(now_ms)
}

/// Whether a bounded sync ended short of its end with candles missing:
/// not when the range left over starts at a candle held back only because
/// it had not settled yet.
fn is_uncovered(
    cfg: &DataSyncConfig,
    next_start_time_ms: i64,
    last_effective_end_ms: i64,
    unsettled_from_ms: Option<i64>,
) -> bool {
    cfg.end_time_ms.is_some()
        && next_start_time_ms <= last_effective_end_ms
        && unsettled_from_ms != Some(next_start_time_ms)
}

fn should_continue(cfg: &DataSyncConfig, next_start_time_ms: i64, loops: usize) -> bool {
    if cfg.max_loops.map(|max| loops >= max).unwrap_or(false) {
        return false;
    }

    match cfg.end_time_ms {
        None => true,
        Some(end_time_ms) => cfg.follow && next_start_time_ms <= end_time_ms,
    }
}

#[cfg(test)]
mod tests;
