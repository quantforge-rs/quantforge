//! What the queue counts of its jobs while the server runs: how many ended
//! in each final state, how long each of them ran, and how long each job
//! that started had waited. A server that starts counts from nothing: the
//! store holds what every job came to, and these say what this server saw
//! since it started.
//!
//! A job is counted once, where the server learns how it ended: by the run
//! that ended it, for a job that ran here, a cancelled one among them; by
//! the cancel, for a job that never started; and as the server starts, for
//! the jobs it fails because they ran when the server before it stopped. A
//! job whose end the store never took is not counted: the next start fails
//! it, and counts it then.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::worker::WorkerLoad;
use super::{JobLimits, Jobs, rerun};
use crate::model::{JobPhase, JobRecord};
use crate::server::metrics::{Histogram, Times};
use crate::server::refusal::Refusal;

/// The final states, in the order a job's record lists them.
pub(in crate::server) const FINAL: [JobPhase; 3] =
    [JobPhase::Succeeded, JobPhase::Failed, JobPhase::Cancelled];

/// The upper bounds of the buckets a job's run is counted in, in
/// microseconds: from a tenth of a second to the hour.
const RAN_BOUNDS_US: [u64; 14] = [
    100_000,
    250_000,
    500_000,
    1_000_000,
    2_500_000,
    5_000_000,
    10_000_000,
    30_000_000,
    60_000_000,
    120_000_000,
    300_000_000,
    600_000_000,
    1_800_000_000,
    3_600_000_000,
];

/// The upper bounds of the buckets a job's wait is counted in, in
/// microseconds: from ten milliseconds, which a free slot takes, to the
/// hour.
const WAITED_BOUNDS_US: [u64; 13] = [
    10_000,
    50_000,
    100_000,
    500_000,
    1_000_000,
    5_000_000,
    10_000_000,
    30_000_000,
    60_000_000,
    300_000_000,
    600_000_000,
    1_800_000_000,
    3_600_000_000,
];

/// The jobs a server saw end, and the times of those that ran.
#[derive(Debug)]
pub(in crate::server) struct JobCounts {
    ended: [AtomicU64; 3],
    ran: [Histogram; 3],
    waited: Histogram,
}

impl Default for JobCounts {
    fn default() -> Self {
        Self {
            ended: std::array::from_fn(|_| AtomicU64::new(0)),
            ran: std::array::from_fn(|_| Histogram::new(&RAN_BOUNDS_US)),
            waited: Histogram::new(&WAITED_BOUNDS_US),
        }
    }
}

impl JobCounts {
    /// Counts `jobs` that ended as `phase` without a run here to time: a
    /// job cancelled while it was queued, and the jobs failed as the
    /// server starts. A phase that is no end counts nothing.
    pub(super) fn ended(&self, phase: JobPhase, jobs: u64) {
        if let Some(state) = place(phase) {
            self.ended[state].fetch_add(jobs, Ordering::Relaxed);
        }
    }

    /// Counts one job that ended as `phase` after it ran here for `took`.
    pub(super) fn ran(&self, phase: JobPhase, took: Duration) {
        if let Some(state) = place(phase) {
            self.ended[state].fetch_add(1, Ordering::Relaxed);
            self.ran[state].record(took);
        }
    }

    /// Counts the wait of one job that starts: from its submission to its
    /// start.
    pub(super) fn waited(&self, took: Duration) {
        self.waited.record(took);
    }

    /// How many jobs ended as `phase` since the server started.
    pub(in crate::server) fn ended_as(&self, phase: JobPhase) -> u64 {
        place(phase).map_or(0, |state| self.ended[state].load(Ordering::Relaxed))
    }

    /// How long the jobs that ended as `phase` ran, or `None` for a phase
    /// that is no end.
    pub(in crate::server) fn ran_as(&self, phase: JobPhase) -> Option<Times> {
        place(phase).map(|state| self.ran[state].read())
    }

    /// How long the jobs that started had waited.
    pub(in crate::server) fn waits(&self) -> Times {
        self.waited.read()
    }
}

/// How long a claimed job waited: from its submission to its start, as the
/// store stamped both, and no time at all where it says neither.
pub(super) fn waited(record: &JobRecord) -> Duration {
    let waited_ms = record
        .started_at_ms
        .map_or(0, |started| started.saturating_sub(record.submitted_at_ms));
    Duration::from_millis(u64::try_from(waited_ms).unwrap_or(0))
}

/// A time in whole milliseconds, as a log line says it.
pub(super) fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

/// What the server's metrics read of its jobs as they stand now.
impl Jobs {
    /// How many jobs wait to run, as the store counts them.
    pub(in crate::server) async fn queued(&self) -> Result<u64, Refusal> {
        self.inner
            .store
            .call(|store| {
                store
                    .queued_jobs()
                    .map_err(|failure| Refusal::storage("counting the queued jobs", failure))
            })
            .await
    }

    /// How many jobs run here now, reruns not counted.
    pub(in crate::server) fn running_now(&self) -> usize {
        self.running()
            .keys()
            .filter(|key| !key.starts_with(rerun::RUN_PREFIX))
            .count()
    }

    /// How many log streams are open.
    pub(in crate::server) fn log_streams(&self) -> usize {
        *self.inner.streams.borrow()
    }

    /// The limits the queue holds its jobs to.
    pub(in crate::server) fn limits(&self) -> JobLimits {
        self.inner.job_limits
    }

    /// The workers that run the jobs, where what runs them keeps any.
    pub(in crate::server) fn workers(&self) -> Option<WorkerLoad> {
        self.inner.worker.load()
    }
}

/// Where a final phase is counted, or `None` for a job that has not ended.
fn place(phase: JobPhase) -> Option<usize> {
    FINAL.iter().position(|state| *state == phase)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_is_counted_under_the_state_it_ended_in_and_timed_where_it_ran() {
        let counts = JobCounts::default();
        counts.ran(JobPhase::Succeeded, Duration::from_secs(2));
        counts.ran(JobPhase::Succeeded, Duration::from_secs(40));
        counts.ran(JobPhase::Cancelled, Duration::from_millis(5));
        // Failed as the server started, and cancelled while queued.
        counts.ended(JobPhase::Failed, 3);
        counts.ended(JobPhase::Cancelled, 1);
        assert_eq!(counts.ended_as(JobPhase::Succeeded), 2);
        assert_eq!(counts.ended_as(JobPhase::Failed), 3);
        assert_eq!(counts.ended_as(JobPhase::Cancelled), 2);
        let ran = |phase| counts.ran_as(phase).expect("an end");
        assert_eq!(ran(JobPhase::Succeeded).count(), 2);
        assert_eq!(ran(JobPhase::Succeeded).sum(), Duration::from_secs(42));
        assert_eq!(ran(JobPhase::Failed).count(), 0, "none of them ran here");
        assert_eq!(ran(JobPhase::Cancelled).count(), 1);
    }

    #[test]
    fn a_phase_that_is_no_end_counts_nothing() {
        let counts = JobCounts::default();
        for phase in [JobPhase::Queued, JobPhase::Running] {
            counts.ended(phase, 4);
            counts.ran(phase, Duration::from_secs(1));
            assert_eq!(counts.ended_as(phase), 0);
            assert!(counts.ran_as(phase).is_none());
        }
        assert!(FINAL.iter().all(|phase| counts.ended_as(*phase) == 0));
        counts.waited(Duration::from_millis(20));
        assert_eq!(counts.waits().count(), 1);
    }
}
