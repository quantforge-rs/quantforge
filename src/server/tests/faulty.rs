//! A store that fails, or stalls until released, or lists its markets
//! backwards, or finds itself out of time for its first candle reads or
//! for some reads of a job, or holds back or loses the write of a job's
//! log, or holds back one kind of call, or lets a job's writes lapse, on
//! demand, and otherwise answers as the store it wraps: for what no real
//! store does on cue.

use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use crate::model::{
    Candle, MarketCoverage, MarketId, SegmentHash, SegmentPlan, SegmentRefresh, TimestampMs,
};
use crate::ports::{CandleQuery, CandleStore, SegmentStore, StorageError};

use super::outages::{Lapse, Lapses};

mod jobs;

/// A store that fails, stalls or lists backwards on demand; otherwise it
/// answers as the store it wraps.
pub(super) struct Faulty<S> {
    inner: S,
    failure: Option<fn() -> StorageError>,
    stall: Option<Stall>,
    backwards: bool,
    /// Candle reads still to find the store out of time.
    busy_loads: Mutex<usize>,
    /// A stall for the call that stores a job's log, and no other.
    log_stall: Option<Stall>,
    /// Reads of a job still to be answered, and then those still to find
    /// the store out of time.
    busy_jobs: Mutex<(usize, usize)>,
    /// Whether the call that stores a job's log fails, and no other.
    loses_logs: bool,
    /// A stall for each call of the one named, and no other call.
    call_stall: Option<(&'static str, Stall)>,
    /// What the next of a job's writes do instead of answering, in order,
    /// each with the call it names.
    lapses: Lapses,
}

/// A stall: a call says it began, then waits until released.
struct Stall {
    began: Mutex<Sender<()>>,
    release: Mutex<Receiver<()>>,
}

impl<S> Faulty<S> {
    fn wrapping(inner: S) -> Self {
        Self {
            inner,
            failure: None,
            stall: None,
            backwards: false,
            busy_loads: Mutex::new(0),
            log_stall: None,
            busy_jobs: Mutex::new((0, 0)),
            loses_logs: false,
            call_stall: None,
            lapses: Lapses::default(),
        }
    }

    /// A store whose job writes lapse as `lapses` says, one by one in
    /// order, each when its call is the one named.
    pub(super) fn lapsing(inner: S, lapses: &[(&'static str, Lapse)]) -> Self {
        Self::lapsing_as(inner, Lapses::of(lapses))
    }

    /// A store whose job writes lapse as `lapses` says, which it shares
    /// with the test that planned them.
    pub(super) fn lapsing_as(inner: S, lapses: Lapses) -> Self {
        Self {
            lapses,
            ..Self::wrapping(inner)
        }
    }

    pub(super) fn failing(inner: S, failure: fn() -> StorageError) -> Self {
        Self {
            failure: Some(failure),
            ..Self::wrapping(inner)
        }
    }

    pub(super) fn stalling(inner: S, began: Sender<()>, release: Receiver<()>) -> Self {
        Self {
            stall: Some(Stall {
                began: Mutex::new(began),
                release: Mutex::new(release),
            }),
            ..Self::wrapping(inner)
        }
    }

    /// The port promises no order of markets: this one lists them backwards.
    pub(super) fn backwards(inner: S) -> Self {
        Self {
            backwards: true,
            ..Self::wrapping(inner)
        }
    }

    /// The first `count` candle reads find the store out of time.
    pub(super) fn busy_loads(inner: S, count: usize) -> Self {
        Self {
            busy_loads: Mutex::new(count),
            ..Self::wrapping(inner)
        }
    }

    /// After `spared` reads of a job, the next `count` find the store out of
    /// time.
    pub(super) fn busy_jobs(inner: S, spared: usize, count: usize) -> Self {
        Self {
            busy_jobs: Mutex::new((spared, count)),
            ..Self::wrapping(inner)
        }
    }

    /// Storing a job's log fails; every other call answers.
    pub(super) fn losing_logs(inner: S) -> Self {
        Self {
            loses_logs: true,
            ..Self::wrapping(inner)
        }
    }

    /// Storing a job's log says it began, then waits until released; every
    /// other call answers at once.
    pub(super) fn holding_logs(inner: S, began: Sender<()>, release: Receiver<()>) -> Self {
        Self {
            log_stall: Some(Stall {
                began: Mutex::new(began),
                release: Mutex::new(release),
            }),
            ..Self::wrapping(inner)
        }
    }

    /// Each call named `call`, of the reads `load_bundle`, `load_segment`
    /// and `load_result` and the writes `claim_job` and `cancel_job`, says
    /// it began, then waits until released, before the store it wraps is
    /// asked anything; every other call answers at once.
    pub(super) fn holding_calls(
        inner: S,
        call: &'static str,
        began: Sender<()>,
        release: Receiver<()>,
    ) -> Self {
        Self {
            call_stall: Some((
                call,
                Stall {
                    began: Mutex::new(began),
                    release: Mutex::new(release),
                },
            )),
            ..Self::wrapping(inner)
        }
    }

    /// Waits, when `call` is the call this store holds back.
    fn held(&self, call: &str) {
        let stall = self.call_stall.as_ref().filter(|(held, _)| *held == call);
        if let Some((_, stall)) = stall {
            stall.wait();
        }
    }

    fn fault(&self) -> Result<(), StorageError> {
        if let Some(stall) = &self.stall {
            stall.wait();
        }
        match self.failure {
            Some(failure) => Err(failure()),
            None => Ok(()),
        }
    }
}

impl Stall {
    /// Says that a call began, and waits until it is released.
    fn wait(&self) {
        let _ = self.began.lock().expect("the stall").send(());
        let _ = self
            .release
            .lock()
            .expect("the stall")
            .recv_timeout(Duration::from_secs(10));
    }
}

impl<S: CandleStore> CandleStore for Faulty<S> {
    fn init(&self) -> Result<(), StorageError> {
        self.fault()?;
        self.inner.init()
    }

    fn upsert_candles(&self, market: &MarketId, candles: &[Candle]) -> Result<usize, StorageError> {
        self.fault()?;
        self.inner.upsert_candles(market, candles)
    }

    fn load_candles(
        &self,
        market: &MarketId,
        query: CandleQuery,
    ) -> Result<Vec<Candle>, StorageError> {
        self.fault()?;
        {
            let mut left = self.busy_loads.lock().expect("the busy reads");
            if *left > 0 {
                *left -= 1;
                return Err(StorageError::Unavailable("busy".to_string()));
            }
        }
        self.inner.load_candles(market, query)
    }

    fn load_recent_candles(
        &self,
        market: &MarketId,
        limit: usize,
    ) -> Result<Vec<Candle>, StorageError> {
        self.fault()?;
        self.inner.load_recent_candles(market, limit)
    }

    fn load_recent_candles_up_to(
        &self,
        market: &MarketId,
        end_time_ms: TimestampMs,
        limit: usize,
    ) -> Result<Vec<Candle>, StorageError> {
        self.fault()?;
        self.inner
            .load_recent_candles_up_to(market, end_time_ms, limit)
    }

    fn max_open_time_ms(&self, market: &MarketId) -> Result<Option<TimestampMs>, StorageError> {
        self.fault()?;
        self.inner.max_open_time_ms(market)
    }

    fn market_coverage(&self) -> Result<Vec<MarketCoverage>, StorageError> {
        self.fault()?;
        let mut covered = self.inner.market_coverage()?;
        if self.backwards {
            covered.reverse();
        }
        Ok(covered)
    }
}

impl<S: SegmentStore> SegmentStore for Faulty<S> {
    fn refresh_segments(&self, market: &MarketId) -> Result<SegmentRefresh, StorageError> {
        self.fault()?;
        self.inner.refresh_segments(market)
    }

    fn resolve_segments(
        &self,
        market: &MarketId,
        first_open_ms: TimestampMs,
        last_open_ms: TimestampMs,
    ) -> Result<SegmentPlan, StorageError> {
        self.fault()?;
        self.inner
            .resolve_segments(market, first_open_ms, last_open_ms)
    }

    fn load_segment(&self, hash: &SegmentHash) -> Result<Option<Vec<u8>>, StorageError> {
        self.held("load_segment");
        self.fault()?;
        self.inner.load_segment(hash)
    }
}
