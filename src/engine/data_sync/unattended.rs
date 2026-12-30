//! A sync left to itself, as a server's is: nothing that fails ends it once
//! it has begun. Each failure is logged and waited out, and the sync goes
//! on from the candle after the last one it stored.

use tracing::warn;

use super::progress::Progress;
use super::{DataSyncConfig, DataSyncEngine};
use crate::StorageErrorKind;
use crate::engine::EngineError;
use crate::engine::backoff::{Backoff, chain, passes, random};

impl DataSyncEngine<'_> {
    /// [`Self::advance`] until the sync ends, through whatever fails: each
    /// failure is logged and waited out, and the sync takes up where it
    /// stands, which is after the last candle it stored and so never past
    /// one it did not hand on. A failure that passes by itself is waited
    /// out in steps that grow, from the first again once an iteration has
    /// gone through; any other earns the longest wait at once.
    pub(super) async fn keep_on(&self, cfg: &DataSyncConfig, progress: &mut Progress) {
        let mut backoff = Backoff::default();
        loop {
            let done = progress.summary.iterations;
            let error = match self.advance(cfg, progress).await {
                Ok(()) => return,
                Err(error) => error,
            };
            // A sync that was asked to stop has no wait to take.
            if self.interrupts.asked() {
                return;
            }
            if progress.summary.iterations > done {
                backoff.reset();
            }
            let wait = if passes_by_itself(&error) {
                backoff.failed(random())
            } else {
                Backoff::refused(random())
            };
            warn!(
                error = %chain(&error),
                exchange = %cfg.market.exchange,
                symbol = %cfg.market.symbol,
                interval = %cfg.market.interval,
                next_start_time_ms = progress.next_start_time_ms,
                wait_ms = wait.as_millis(),
                "data sync failed; it goes on after the wait, from the candle after the last \
                 one it stored"
            );
            if self.interrupts.sleep(wait).await {
                return;
            }
        }
    }
}

/// Whether `error` is one that passes by itself, and is tried again soon: an
/// exchange that could not be reached or was busy, and a store that could
/// not be reached, was held by another writer, or lost a write's answer.
fn passes_by_itself(error: &EngineError) -> bool {
    match error {
        EngineError::Exchange(error) => passes(error),
        EngineError::Storage(error) => matches!(
            error.kind(),
            StorageErrorKind::Unavailable
                | StorageErrorKind::Contention
                | StorageErrorKind::Conflict
                | StorageErrorKind::OutcomeUnknown
        ),
        _ => false,
    }
}

#[cfg(test)]
mod tests;
