//! Where a sync stands between its iterations, and what each one adds: the
//! candles a fetch stored, counted and moved past even where the fetch
//! failed part of the way, and after an iteration that went through, the
//! market's segments packed.

use tracing::{info, warn};

use super::range::{Fetch, SyncRangeOutcome, fetch_range};
use super::sink::Sink;
use super::{DataSyncConfig, DataSyncEngine, DataSyncSummary, should_continue};
use crate::engine::EngineError;

/// Where a sync stands between its iterations.
#[derive(Debug)]
pub(super) struct Progress {
    pub(super) summary: DataSyncSummary,
    /// The open time of the next candle the sync takes.
    pub(super) next_start_time_ms: i64,
    /// The end of the range the last pass read.
    pub(super) last_effective_end_ms: i64,
    /// Where the last pass held back a candle that had not settled.
    pub(super) unsettled_from_ms: Option<i64>,
    /// Whether the segments have been packed since candles were last
    /// stored, and since a refresh last failed.
    pub(super) refreshed: bool,
}

/// What one iteration stored: how many candles the store says it wrote, and
/// the open times of the first and the last candle handed to it.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Stored {
    pub(super) written: usize,
    pub(super) first_open_time_ms: Option<i64>,
    pub(super) last_open_time_ms: Option<i64>,
}

impl Stored {
    /// What a fetch of a range stored, as far as it came.
    fn of(outcome: &SyncRangeOutcome) -> Self {
        Self {
            written: outcome.written,
            first_open_time_ms: outcome.first_open_time_ms,
            last_open_time_ms: outcome.last_open_time_ms,
        }
    }
}

impl Progress {
    /// Whether the sync takes another iteration: not once it has run
    /// `max_loops`, nor once a bounded window is complete.
    pub(super) fn goes_on(&self, cfg: &DataSyncConfig) -> bool {
        should_continue(cfg, self.next_start_time_ms, self.summary.iterations)
    }
}

impl<'a> DataSyncEngine<'a> {
    /// The store, and the publisher its candles are handed to.
    pub(super) fn sink(&self) -> Sink<'a> {
        Sink::new(self.store, self.publisher)
    }

    /// Fetches the range `fetch` names into the store, and takes in what it
    /// stored. A fetch that fails part of the way keeps what its pages
    /// stored before the failure: the sync goes on after them, and asks the
    /// exchange for none of them again.
    pub(super) async fn fetch(
        &self,
        cfg: &DataSyncConfig,
        progress: &mut Progress,
        fetch: Fetch<'_>,
    ) -> Result<(), EngineError> {
        let mut outcome = SyncRangeOutcome::default();
        let fetched = fetch_range(
            self.source,
            self.sink(),
            fetch,
            &self.interrupts,
            &mut outcome,
        )
        .await;
        progress.unsettled_from_ms = outcome.unsettled_from_ms;
        let stored = Stored::of(&outcome);
        match fetched {
            Ok(()) => self.record(cfg, progress, stored),
            Err(error) => {
                keep(cfg, progress, stored);
                Err(error)
            }
        }
    }

    /// Takes in what an iteration `stored`: the summary's counts, the
    /// segments, which are packed after the first iteration and after every
    /// one that writes, and the open time of the next candle the sync takes.
    pub(super) fn record(
        &self,
        cfg: &DataSyncConfig,
        progress: &mut Progress,
        stored: Stored,
    ) -> Result<(), EngineError> {
        let written = stored.written;
        keep(cfg, progress, stored);
        let summary = &mut progress.summary;
        summary.last_open_time_ms = self.store.max_open_time_ms(&cfg.market)?;

        // `keep` has marked the segments as due wherever candles were stored.
        if let Some(segments) = self.segments
            && !progress.refreshed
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

        // A sync goes on from the newest candle the store holds, whoever
        // stored it. One that publishes goes on from the last candle it
        // stored itself, which `keep` has seen to: a candle another writer
        // stored ahead of it is one it has not handed on, and takes like
        // any other.
        if let (None, Some(newest_ms)) = (self.publisher, summary.last_open_time_ms) {
            progress.next_start_time_ms = progress
                .next_start_time_ms
                .max(newest_ms.saturating_add(cfg.market.interval.step_ms()));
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

/// Counts what an iteration `stored`, and moves the sync past the last
/// candle of it: the next one it takes opens after that one. Whatever
/// follows may fail, the fetch's next page or the read of the store's
/// newest candle, so what was stored is taken in here in full: the summary
/// says how far it reaches, and the segments are due for packing, which the
/// next iteration that goes through sees to, though it stores nothing.
fn keep(cfg: &DataSyncConfig, progress: &mut Progress, stored: Stored) {
    let summary = &mut progress.summary;
    summary.written += stored.written;
    if summary.first_synced_open_time_ms.is_none() {
        summary.first_synced_open_time_ms = stored.first_open_time_ms;
    }
    summary.last_open_time_ms = summary.last_open_time_ms.max(stored.last_open_time_ms);
    if stored.written > 0 {
        progress.refreshed = false;
    }
    if let Some(last_open_time_ms) = stored.last_open_time_ms {
        progress.next_start_time_ms = progress
            .next_start_time_ms
            .max(last_open_time_ms.saturating_add(cfg.market.interval.step_ms()));
    }
}
