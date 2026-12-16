//! Following a market by its stream of closed candles ([`KlineStream`]).
//!
//! Each connection is opened, the pages fill what closed since the last
//! candle stored, and then the stream's candles are taken as they close,
//! each once: one that opens before the next candle the sync takes, stored
//! already or before the window, is passed over, and a gap before one is
//! filled from the pages first, which the stream's word lets store however
//! recently its candles closed. Every connection after the first catches up
//! over the pages before it is opened, so that a long outage is filled with
//! no connection waiting on it.
//!
//! A connection the exchange ends in the ordinary way, as Binance ends one
//! every day, is opened again at once where it was a steady one. One that
//! fails, or cannot be opened, or that ends before it brought a candle or
//! lasted [`STEADY`], is opened again after a wait that grows with each
//! failure in a row ([`Backoff`]). A page that fails on the way is waited
//! out in the same way where its failure is one that passes; any other
//! failure, an answer that cannot be read or a store that refuses, ends
//! the sync.

use std::collections::hash_map::RandomState;
use std::error::Error as StdError;
use std::hash::BuildHasher;
use std::time::Duration;

use tokio::time::Instant;
use tracing::{debug, info, warn};

use super::range::sync_closed_range;
use super::{DataSyncConfig, DataSyncEngine, Progress};
use crate::engine::EngineError;
use crate::{Candle, ExchangeError, ExchangeErrorKind, KlineStream};

/// The wait after the first failure in a row.
const FIRST_WAIT: Duration = Duration::from_secs(1);

/// The longest wait, however many failures came in a row.
const LONGEST_WAIT: Duration = Duration::from_secs(60);

/// How long a connection that brought no candle has to last to count as a
/// steady one: its end starts the waits over.
const STEADY: Duration = Duration::from_secs(60);

/// The waits before a connection is opened again: [`FIRST_WAIT`] after the
/// first failure in a row, twice the one before after each failure more,
/// up to [`LONGEST_WAIT`], each one cut to between half of that and all of
/// it at random, so that the clients one outage dropped do not all come
/// back at the same moment.
#[derive(Debug, Default)]
pub(super) struct Backoff {
    failures: u32,
}

impl Backoff {
    /// The wait a failure earns before it is cut: [`FIRST_WAIT`] doubled
    /// for every failure in a row before it, up to [`LONGEST_WAIT`].
    pub(super) fn step(&self) -> Duration {
        let doublings = self.failures.saturating_sub(1).min(16);
        FIRST_WAIT.saturating_mul(1 << doublings).min(LONGEST_WAIT)
    }

    /// Counts one failure more, and returns the wait it earns, cut by
    /// `random` to between half its step and all of it.
    pub(super) fn failed(&mut self, random: u64) -> Duration {
        self.failures = self.failures.saturating_add(1);
        let step_ms = u64::try_from(self.step().as_millis()).unwrap_or(u64::MAX);
        let half_ms = step_ms / 2;
        Duration::from_millis(half_ms + random % (step_ms - half_ms + 1))
    }

    /// Starts the waits over, after a connection that was a steady one.
    pub(super) fn reset(&mut self) {
        self.failures = 0;
    }
}

/// A number this process cannot foresee: the hash of nothing under keys
/// drawn for each hasher.
fn random() -> u64 {
    RandomState::new().hash_one(())
}

/// Whether a sync that follows a stream waits out `err` and connects again:
/// a connection lost or never made, an exchange that is busy or answered
/// nothing it vouches for, or one that asks for a pause. Anything else ends
/// the sync.
pub(super) fn passes(err: &ExchangeError) -> bool {
    matches!(
        err.kind(),
        ExchangeErrorKind::Transport
            | ExchangeErrorKind::Unavailable
            | ExchangeErrorKind::OutcomeUnknown
            | ExchangeErrorKind::RateLimited
    )
}

/// The error of `result` the sync waits out, or the one that ends it.
fn waited_out(result: Result<(), EngineError>) -> Result<Option<ExchangeError>, EngineError> {
    match result {
        Ok(()) => Ok(None),
        Err(EngineError::Exchange(err)) if passes(&err) => Ok(Some(err)),
        Err(err) => Err(err),
    }
}

/// An error and the errors under it, on one line, as a warning shows it.
fn chain(err: &dyn StdError) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// How a connection came to an end.
enum Connection {
    /// The window is complete, the iterations are spent, or the run was
    /// asked to stop: the sync ends.
    Done,
    /// The exchange ended it in the ordinary way.
    Ended { steady: bool },
    /// It failed, or the pages around it did, in a way that passes.
    Failed { err: ExchangeError, steady: bool },
}

/// How the candles of an open connection came to an end.
enum Tail {
    Done,
    Ended,
    Failed(ExchangeError),
}

impl DataSyncEngine<'_> {
    /// Follows the market by its stream from where the first pass left it,
    /// until the window is complete, the iterations are spent, or the run
    /// is asked to stop.
    pub(super) async fn follow_stream(
        &self,
        cfg: &DataSyncConfig,
        progress: &mut Progress,
    ) -> Result<(), EngineError> {
        let mut backoff = Backoff::default();
        // The first pass has just caught up.
        let mut catch_up = false;
        loop {
            let wait = match self.connection(cfg, progress, catch_up).await? {
                Connection::Done => return Ok(()),
                Connection::Ended { steady: true } => {
                    backoff.reset();
                    info!("the exchange ended its candle stream; data sync connects again");
                    catch_up = true;
                    continue;
                }
                Connection::Ended { steady: false } => {
                    let wait = backoff.failed(random());
                    info!(
                        wait_ms = wait.as_millis(),
                        "the exchange ended its candle stream early; data sync connects again \
                         after the wait"
                    );
                    wait
                }
                Connection::Failed { err, steady } => {
                    if steady {
                        backoff.reset();
                    }
                    let wait = backoff.failed(random());
                    warn!(
                        error = %chain(&err),
                        wait_ms = wait.as_millis(),
                        "data sync lost the exchange; it connects again after the wait"
                    );
                    wait
                }
            };
            if self.interrupts.sleep(wait).await {
                return Ok(());
            }
            catch_up = true;
        }
    }

    /// Whether the sync ends here.
    fn stops(&self, cfg: &DataSyncConfig, progress: &Progress) -> bool {
        self.interrupts.asked() || !progress.goes_on(cfg)
    }

    /// One connection: a pass over the pages first where `catch_up` asks
    /// for one, then the connection, the pass that fills what closed until
    /// it opened, and its candles until it ends.
    async fn connection(
        &self,
        cfg: &DataSyncConfig,
        progress: &mut Progress,
        catch_up: bool,
    ) -> Result<Connection, EngineError> {
        let failed = |err| Connection::Failed { err, steady: false };
        if catch_up {
            if let Some(err) = waited_out(self.pass(cfg, progress).await)? {
                return Ok(failed(err));
            }
            if self.stops(cfg, progress) {
                return Ok(Connection::Done);
            }
        }

        let market = &cfg.market;
        let opening = tokio::select! {
            biased;
            () = self.interrupts.more_than(0) => return Ok(Connection::Done),
            opening = self.source.stream_klines(&market.symbol, market.interval) => opening,
        };
        let mut stream = match opening {
            Ok(stream) => stream,
            Err(err) if passes(&err) => return Ok(failed(err)),
            Err(err) => return Err(err.into()),
        };
        let opened = Instant::now();
        debug!(symbol = %market.symbol, interval = %market.interval, "candle stream open");

        if let Some(err) = waited_out(self.pass(cfg, progress).await)? {
            return Ok(failed(err));
        }
        if self.stops(cfg, progress) {
            return Ok(Connection::Done);
        }

        let mut delivered = false;
        let tail = self
            .tail(cfg, progress, stream.as_mut(), &mut delivered)
            .await?;
        let steady = delivered || opened.elapsed() >= STEADY;
        Ok(match tail {
            Tail::Done => Connection::Done,
            Tail::Ended => Connection::Ended { steady },
            Tail::Failed(err) => Connection::Failed { err, steady },
        })
    }

    /// Takes the candles of `stream` as they close, until it ends, fails,
    /// or the sync does. `delivered` says whether it brought one.
    async fn tail(
        &self,
        cfg: &DataSyncConfig,
        progress: &mut Progress,
        stream: &mut dyn KlineStream,
        delivered: &mut bool,
    ) -> Result<Tail, EngineError> {
        loop {
            let next = tokio::select! {
                biased;
                () = self.interrupts.more_than(0) => return Ok(Tail::Done),
                next = stream.next_closed() => next,
            };
            let candle = match next {
                Ok(Some(candle)) => candle,
                Ok(None) => return Ok(Tail::Ended),
                Err(err) if passes(&err) => return Ok(Tail::Failed(err)),
                Err(err) => return Err(err.into()),
            };
            *delivered = true;

            let open_time_ms = candle.open_time_ms;
            if open_time_ms < progress.next_start_time_ms {
                debug!(
                    open_time_ms,
                    "the stream's candle opens before the next one data sync takes: passed over"
                );
                continue;
            }
            if open_time_ms > progress.next_start_time_ms {
                if let Some(err) = waited_out(self.fill(cfg, progress, open_time_ms).await)? {
                    return Ok(Tail::Failed(err));
                }
                if self.stops(cfg, progress) {
                    return Ok(Tail::Done);
                }
            }
            // A candle past the window's end says the window has closed.
            if cfg.end_time_ms.is_some_and(|end_ms| open_time_ms > end_ms) {
                return Ok(Tail::Done);
            }
            self.take(cfg, progress, &candle)?;
            if self.stops(cfg, progress) {
                return Ok(Tail::Done);
            }
        }
    }

    /// One iteration over the pages: the candles from the next one the sync
    /// takes until the stream's, which opens at `open_time_ms`, and which
    /// says by closing that they have all closed.
    async fn fill(
        &self,
        cfg: &DataSyncConfig,
        progress: &mut Progress,
        open_time_ms: i64,
    ) -> Result<(), EngineError> {
        let closed_through_ms = open_time_ms.saturating_sub(1);
        let end_ms = cfg
            .end_time_ms
            .map_or(closed_through_ms, |end_ms| end_ms.min(closed_through_ms));
        progress.last_effective_end_ms = end_ms;
        info!(
            from_ms = progress.next_start_time_ms,
            to_ms = end_ms,
            "candles closed that the stream did not bring; data sync fills them from the pages"
        );
        let outcome = sync_closed_range(
            self.source,
            self.store,
            &cfg.market,
            progress.next_start_time_ms..=end_ms,
            cfg.batch_limit,
            closed_through_ms,
            &self.interrupts,
        )
        .await?;
        progress.unsettled_from_ms = outcome.unsettled_from_ms;
        self.record(cfg, progress, outcome.written, outcome.first_open_time_ms)?;
        progress.summary.iterations += 1;
        Ok(())
    }

    /// One iteration from the stream: `candle`, the next one the sync takes.
    fn take(
        &self,
        cfg: &DataSyncConfig,
        progress: &mut Progress,
        candle: &Candle,
    ) -> Result<(), EngineError> {
        let written = self
            .store
            .upsert_candles(&cfg.market, std::slice::from_ref(candle))?;
        progress.unsettled_from_ms = None;
        self.record(cfg, progress, written, Some(candle.open_time_ms))?;
        progress.summary.iterations += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
