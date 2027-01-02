//! The backtest job routes and the queue behind them. A submission is
//! checked and queued in the store, as many a minute as the server takes
//! and while the queue has room; a dispatcher claims queued jobs in the
//! order they were submitted, as many at once as the server runs, reads
//! each one's input from the store, and hands it to the worker on a thread
//! of its own. The store holds every job's state, so a client, or this
//! server after a restart, sees what happened. One server runs a store's
//! queue: claims never collide, but a server that starts fails every job
//! its store holds as running, and a cancel stops only a job running in the
//! server that took it.
//!
//! - `routes`: the runtime, upload, submission, status, list and cancel
//!   routes.
//! - `results`: the routes that answer what a succeeded job produced.
//! - `provenance`: the route that answers what a job ran on, and the ledger
//!   a rerun reads.
//! - `rerun`: the route that runs a succeeded job again from its
//!   provenance, and `compare`, which compares the two results.
//! - `follow`: the log route, a page of a job's log or the stream that
//!   follows it.
//! - `submission`: what an upload and a submission must pass.
//! - `queue`: the dispatcher, a job's run, and the stop.
//! - `inputs`: what a job runs on, read as it starts, and its provenance
//!   recorded before it runs; `bars`, its bars from the segments that hold
//!   them and from the candles no segment holds yet, packed for the job.
//! - `status`: a job's record as the protocol shows it.
//! - `log`: a job's log, kept within its limits while the job runs.
//! - `worker`: what runs a job, and the signal a cancel sends it.
//! - `counts`: the jobs that ended since the server started, and their
//!   times, as its metrics show them.

mod bars;
mod compare;
mod counts;
mod follow;
mod inputs;
mod log;
mod provenance;
mod queue;
mod rerun;
mod results;
mod routes;
mod status;
mod submission;
mod worker;

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::{Notify, Semaphore, watch};
use tracing::warn;

use super::rate::Rate;
use super::store::ServerStore;
use crate::model::{JobId, JobPhase, now_utc_ms};
use crate::protocol::bundle::BundleLimits;
use crate::protocol::{ErrorBody, ErrorCode, Limit};

pub(in crate::server) use counts::{FINAL, JobCounts};
pub(super) use follow::logs;
pub(in crate::server) use log::start_of;
pub use log::{DEFAULT_LOG_BYTES, DEFAULT_LOG_LINE_BYTES, DEFAULT_LOG_LINES, JobLog, LogLimits};
pub(super) use provenance::provenance;
pub(super) use rerun::rerun;
pub(super) use results::{result, result_file};
pub(super) use routes::{cancel, job, list, runtime, submit, upload};
pub(in crate::server) use worker::NO_RUNTIME;
pub use worker::{Cancel, JobInput, JobWorker, NoRuntime, WorkerLoad, WorkerOutcome};

/// How long a stopping server waits for the log streams it has open to say
/// their last and close.
const STREAMS_PATIENCE: Duration = Duration::from_secs(5);

/// The most jobs that wait to run at once when nothing sets it.
pub const DEFAULT_MAX_QUEUED_JOBS: u64 = 1_000;

/// The most jobs asked for in a minute when nothing sets it: one a second.
pub const DEFAULT_MAX_SUBMISSIONS_PER_MIN: u64 = 60;

/// How many jobs one server runs at once, how many wait and how many it
/// takes in a minute, how long a job's range may be, and how much of a
/// job's log it keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobLimits {
    /// How many jobs run at once; the others wait in the queue.
    pub concurrency: usize,
    /// The most bars one job's range may span: a job's candles are read
    /// into memory before it starts.
    pub max_span_bars: u64,
    /// How much of each job's log is kept: what a job writes beyond it is
    /// dropped, oldest first, and counted.
    pub log: LogLimits,
    /// The most jobs that wait to run at once, at least 1: a submission
    /// that finds as many queued is refused as `limit_exceeded`.
    pub max_queued: u64,
    /// The most jobs asked for in a minute, by a submission or a rerun, at
    /// least 1: one more is refused as `rate_limited`, with the seconds to
    /// wait.
    pub max_submissions_per_min: u64,
}

/// One job at a time, and every other limit as a server has it when
/// nothing sets it.
impl Default for JobLimits {
    fn default() -> Self {
        Self {
            concurrency: 1,
            max_span_bars: crate::server::DEFAULT_MAX_SPAN_BARS,
            log: LogLimits::default(),
            max_queued: DEFAULT_MAX_QUEUED_JOBS,
            max_submissions_per_min: DEFAULT_MAX_SUBMISSIONS_PER_MIN,
        }
    }
}

/// A job running here: the signal that stops it, and its log.
struct Running {
    cancel: Cancel,
    log: JobLog,
}

/// The job routes and the queue: the server's store, its worker, and the
/// jobs running here.
#[derive(Clone)]
pub struct Jobs {
    inner: Arc<Inner>,
}

struct Inner {
    store: ServerStore,
    worker: Arc<dyn JobWorker>,
    /// The bundle spec's default limits: every upload is read against them.
    limits: BundleLimits,
    job_limits: JobLimits,
    /// The turns that submissions and reruns take.
    submissions: Rate,
    /// Held while a submission counts the queue and joins it, so that two
    /// submissions never both take its last place.
    admission: Mutex<()>,
    /// Held while a cancel reads where its job stands and cancels it, so
    /// that of two cancels of one job the second finds the first's done.
    cancelling: Mutex<()>,
    /// One for each job that can run now.
    slots: Arc<Semaphore>,
    /// Told when a job is queued, so that the dispatcher looks at once.
    wake: Notify,
    /// The jobs running here, by ID, each with the signal that stops it
    /// and its log.
    running: Mutex<HashMap<String, Running>>,
    /// `true` once the server stops: nothing more is claimed.
    stopping: watch::Sender<bool>,
    /// Counts the jobs that started or were cancelled here, so that a log
    /// stream waiting for a queued job wakes when its job may have moved.
    moved: watch::Sender<u64>,
    /// How many log streams are open.
    streams: watch::Sender<usize>,
    /// The jobs that ended since the server started, and their times.
    counts: JobCounts,
}

impl Jobs {
    /// The job routes over the server's store, running jobs on `worker`.
    /// Nothing runs before [`Jobs::start`].
    pub fn new<W: JobWorker + 'static>(store: ServerStore, worker: W, limits: JobLimits) -> Self {
        // A stop waits for every slot at once, in one u32 of permits.
        let most = Semaphore::MAX_PERMITS.min(u32::MAX as usize);
        let concurrency = limits.concurrency.clamp(1, most);
        let submissions = Rate::new(
            Limit::MAX_SUBMISSIONS_PER_MIN,
            "submissions and reruns this server takes",
            limits.max_submissions_per_min,
        );
        Self {
            inner: Arc::new(Inner {
                store,
                worker: Arc::new(worker),
                limits: BundleLimits::default(),
                job_limits: JobLimits {
                    concurrency,
                    max_queued: limits.max_queued.max(1),
                    max_submissions_per_min: submissions.per_min(),
                    ..limits
                },
                submissions,
                admission: Mutex::new(()),
                cancelling: Mutex::new(()),
                slots: Arc::new(Semaphore::new(concurrency)),
                wake: Notify::new(),
                running: Mutex::new(HashMap::new()),
                stopping: watch::channel(false).0,
                moved: watch::channel(0).0,
                streams: watch::channel(0).0,
                counts: JobCounts::default(),
            }),
        }
    }

    /// Fails the jobs the store holds as running, which ran when the server
    /// on it was killed, and then starts running the queued ones. Answers
    /// how many jobs it failed. Call it once, before serving, and on a store
    /// no other server runs jobs from.
    pub async fn start(&self) -> io::Result<usize> {
        let failure = serde_json::to_string(&ErrorBody {
            code: ErrorCode::Internal,
            message: queue::STOPPED.to_string(),
            supported: None,
            limit: None,
        })
        .map_err(io::Error::other)?;
        let failed = self
            .inner
            .store
            .call(move |store| {
                store
                    .fail_running_jobs(&failure, now_utc_ms())
                    .map_err(|failure| {
                        super::refusal::Refusal::storage("failing the jobs that ran", failure)
                    })
            })
            .await
            .map_err(|refusal| io::Error::other(refusal.message))?;
        if failed > 0 {
            warn!(
                failed,
                "failed the jobs that were running when the server last stopped"
            );
            let failed = u64::try_from(failed).unwrap_or(u64::MAX);
            self.inner.counts.ended(JobPhase::Failed, failed);
        }
        tokio::spawn(queue::dispatch(self.clone()));
        Ok(failed)
    }

    /// Stops claiming jobs, stops the running ones and every rerun in
    /// progress, and returns once each has ended, the jobs it stopped
    /// failed so that their clients know to submit them again, and once the
    /// log streams it had open have said their last, or a few seconds have
    /// passed. Answers how many jobs it stopped, reruns not counted. A
    /// caller that cannot wait drops this future: the next start fails
    /// them.
    pub async fn stop(&self) -> usize {
        let stopped = {
            let running = self.running();
            self.inner.stopping.send_replace(true);
            running.values().for_each(|job| job.cancel.cancel());
            // A rerun is stopped too, and is no job.
            running
                .keys()
                .filter(|key| !key.starts_with(rerun::RUN_PREFIX))
                .count()
        };
        let all = u32::try_from(self.inner.job_limits.concurrency).unwrap_or(u32::MAX);
        // Every job holds a slot until its end and its log are written.
        let _ = self.inner.slots.acquire_many(all).await;
        // A stream ends with its job, or with the server: either way soon.
        let mut open = self.inner.streams.subscribe();
        let closed = open.wait_for(|open| *open == 0);
        let _ = tokio::time::timeout(STREAMS_PATIENCE, closed).await;
        stopped
    }

    /// How many jobs run at once.
    pub fn concurrency(&self) -> usize {
        self.inner.job_limits.concurrency
    }

    /// Takes the turn of one request that asks for a job, a submission or
    /// a rerun, or refuses it as one more than the server takes in a
    /// minute.
    fn turn(&self) -> Result<(), super::refusal::Refusal> {
        self.inner.submissions.turn()
    }

    fn running(&self) -> std::sync::MutexGuard<'_, HashMap<String, Running>> {
        self.inner
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Records a job as running here, and answers its signal, already sent
    /// when the server is stopping, and its log, empty.
    fn register(&self, job_id: &JobId) -> (Cancel, JobLog) {
        self.register_key(job_id.to_string())
    }

    /// Records a run under `key` as running here, as [`Jobs::register`]
    /// records a job: a rerun runs under a name of its own.
    fn register_key(&self, key: String) -> (Cancel, JobLog) {
        let job = Running {
            cancel: Cancel::new(),
            log: JobLog::new(self.inner.job_limits.log),
        };
        let handles = (job.cancel.clone(), job.log.clone());
        {
            let mut running = self.running();
            if *self.inner.stopping.borrow() {
                job.cancel.cancel();
            }
            running.insert(key, job);
        }
        self.moved();
        handles
    }

    /// Wakes the log streams that wait for a queued job: one has started
    /// here, or was cancelled.
    fn moved(&self) {
        self.inner.moved.send_modify(|moved| *moved += 1);
    }

    fn unregister(&self, job_id: &JobId) {
        self.unregister_key(job_id.as_str());
    }

    fn unregister_key(&self, key: &str) {
        self.running().remove(key);
    }

    /// Sends a job's signal, when it runs here.
    fn signal(&self, job_id: &JobId) {
        if let Some(job) = self.running().get(job_id.as_str()) {
            job.cancel.cancel();
        }
    }

    /// The jobs that ended since the server started, and their times.
    pub(in crate::server) fn counts(&self) -> &JobCounts {
        &self.inner.counts
    }

    /// The log of a job that runs here, or has just ended here and whose
    /// log is not stored yet.
    fn live_log(&self, job_id: &JobId) -> Option<JobLog> {
        self.running()
            .get(job_id.as_str())
            .map(|job| job.log.clone())
    }

    /// Counts a log stream as open until what this answers is dropped: a
    /// stopping server waits for the open ones to say their last.
    fn stream_opened(&self) -> OpenStream {
        self.inner.streams.send_modify(|open| *open += 1);
        OpenStream(self.clone())
    }
}

/// A log stream, counted as open while this lives.
struct OpenStream(Jobs);

impl Drop for OpenStream {
    fn drop(&mut self) {
        self.0
            .inner
            .streams
            .send_modify(|open| *open = open.saturating_sub(1));
    }
}

impl fmt::Debug for Jobs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Jobs")
            .field("limits", &self.inner.job_limits)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::{Jobs, rerun};

    impl Jobs {
        /// How many reruns are registered here: a rerun is from the moment
        /// it starts to wait for its slot, so a test sees one wait.
        pub(in crate::server) fn reruns(&self) -> usize {
            self.running()
                .keys()
                .filter(|key| key.starts_with(rerun::RUN_PREFIX))
                .count()
        }
    }
}
