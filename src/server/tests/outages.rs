//! A job's store calls while its store cannot answer: a job waits out a
//! store that is out of time for longer than ten tries took, as it starts
//! and as it ends; a write whose answer was lost is asked again and lands
//! once, whether or not the lost call had written it; a job cancelled
//! while its store cannot answer gives up without asking it again and lets
//! its slot go to the next job; and a server that stops while its store
//! cannot answer gives up at once, leaving the job running in the store for
//! the next start to fail.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use axum::extract::{Path, State};

use super::jobs::runtime;
use super::queue::queued;
use super::*;
use crate::model::{JobId, JobPhase, JobRecord};
use crate::ports::JobStore;
use crate::protocol::bundle::Runtime;
use crate::protocol::jobs::LogLevel;

/// What one of a job's writes does instead of answering as the store's
/// own, once.
#[derive(Clone, Copy, Debug)]
pub(super) enum Lapse {
    /// The store is out of time, and nothing is written.
    OutOfTime,
    /// The write lands, and its answer is lost.
    LostAfter,
    /// The answer is lost, and nothing is written.
    LostBefore,
}

/// What some of a job's writes do instead of answering as the store's own:
/// shared with the test that planned them, which can count those taken.
#[derive(Clone, Default)]
pub(super) struct Lapses(Arc<Mutex<Planned>>);

#[derive(Default)]
struct Planned {
    /// The job whose writes lapse, or none for every job's.
    job: Option<JobId>,
    /// What the next writes do, in order, each with the call it names.
    next: VecDeque<(&'static str, Lapse)>,
    /// How many have been taken.
    taken: usize,
}

impl Lapses {
    /// `lapses`, taken one by one in order by any job's writes, each when
    /// its call is the one named.
    pub(super) fn of(lapses: &[(&'static str, Lapse)]) -> Self {
        Self::planned(None, lapses)
    }

    /// `lapses`, taken by `job`'s writes alone.
    pub(super) fn of_job(job: &JobId, lapses: &[(&'static str, Lapse)]) -> Self {
        Self::planned(Some(job.clone()), lapses)
    }

    fn planned(job: Option<JobId>, lapses: &[(&'static str, Lapse)]) -> Self {
        let next = lapses.iter().copied().collect();
        Self(Arc::new(Mutex::new(Planned {
            job,
            next,
            taken: 0,
        })))
    }

    /// How many have been taken so far.
    pub(super) fn taken(&self) -> usize {
        self.0.lock().expect("the lapses").taken
    }
}

/// `write`'s answer, or what the next of `lapses` does instead when it
/// names `call` and `job` is one whose writes lapse.
pub(super) fn lapsed<T>(
    lapses: &Lapses,
    call: &str,
    job: &JobId,
    write: impl FnOnce() -> Result<T, StorageError>,
) -> Result<T, StorageError> {
    let lapse = {
        let mut planned = lapses.0.lock().expect("the lapses");
        let lapsing = planned.job.as_ref().is_none_or(|only| only == job);
        match planned.next.front() {
            Some((named, _)) if lapsing && *named == call => {
                planned.taken += 1;
                planned.next.pop_front().map(|(_, lapse)| lapse)
            }
            _ => None,
        }
    };
    let lost = || StorageError::OutcomeUnknown("the answer was lost".to_string());
    match lapse {
        None => write(),
        Some(Lapse::OutOfTime) => Err(StorageError::Unavailable("out of time".to_string())),
        Some(Lapse::LostBefore) => Err(lost()),
        Some(Lapse::LostAfter) => write().and_then(|_| Err(lost())),
    }
}

/// More tries than a job made before it waited for its store: ten.
const PAST_TEN_TRIES: usize = 12;

/// How long a test waits for a job that waits a second between tries.
const PATIENCE: Duration = Duration::from_secs(60);

/// A worker that counts its runs, writes a line to each job's log, and
/// succeeds.
#[derive(Clone, Default)]
struct Counted(Arc<AtomicUsize>);

impl Counted {
    fn runs(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

impl JobWorker for Counted {
    fn runtime(&self) -> Option<Runtime> {
        Some(runtime("3.12"))
    }

    fn run(&self, _input: JobInput, _cancel: &Cancel, log: &JobLog) -> WorkerOutcome {
        self.0.fetch_add(1, Ordering::SeqCst);
        log.line(LogLevel::Info, "ran");
        WorkerOutcome::Succeeded(Vec::new())
    }
}

/// One job at a time over `store`, run by `worker`.
fn one_at_a_time<S: ServedStore + 'static>(store: S, worker: Counted) -> Jobs {
    Jobs::new(
        served(store),
        worker,
        JobLimits {
            concurrency: 1,
            max_span_bars: DEFAULT_MAX_SPAN_BARS,
            log: LogLimits::default(),
            ..JobLimits::default()
        },
    )
}

/// The job once the bed's store says it has ended, within `PATIENCE`.
async fn ended(bed: &Bed, job_id: &JobId) -> JobRecord {
    let waited = tokio::time::timeout(PATIENCE, async {
        loop {
            let job = bed.store.job(job_id).expect("a read").expect("the job");
            if job.phase.is_final() {
                return job;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    waited.await.expect("the job's end")
}

#[tokio::test]
async fn a_job_waits_out_a_store_out_of_time_for_longer_than_ten_tries_as_it_starts() {
    let bed = Bed::new();
    let job_id = queued(&bed);
    let worker = Counted::default();
    let busy = Faulty::busy_loads(bed.store.within(Duration::from_secs(2)), PAST_TEN_TRIES);
    let jobs = one_at_a_time(busy, worker.clone());
    assert_eq!(jobs.start().await.expect("a started queue"), 0);
    let job = ended(&bed, &job_id).await;
    assert_eq!(job.phase, JobPhase::Succeeded, "{job:?}");
    assert_eq!(worker.runs(), 1);
}

#[tokio::test]
async fn a_job_waits_out_a_store_out_of_time_for_longer_than_ten_tries_as_it_ends() {
    let bed = Bed::new();
    let job_id = queued(&bed);
    let worker = Counted::default();
    let lapses = [("finish_job", Lapse::OutOfTime); PAST_TEN_TRIES];
    let store = Faulty::lapsing(bed.store.within(Duration::from_secs(2)), &lapses);
    let jobs = one_at_a_time(store, worker.clone());
    assert_eq!(jobs.start().await.expect("a started queue"), 0);
    let job = ended(&bed, &job_id).await;
    assert_eq!(job.phase, JobPhase::Succeeded, "{job:?}");
    assert_eq!(worker.runs(), 1);
    assert!(bed.store.job_log(&job_id).expect("a read").is_some());
}

#[tokio::test]
async fn a_job_write_whose_answer_was_lost_is_asked_again_and_lands_once() {
    let writes = ["record_provenance", "store_job_log", "finish_job"];
    for call in writes {
        for lapse in [Lapse::LostAfter, Lapse::LostBefore] {
            let bed = Bed::new();
            let job_id = queued(&bed);
            let worker = Counted::default();
            let store = Faulty::lapsing(bed.store.within(Duration::from_secs(2)), &[(call, lapse)]);
            let jobs = one_at_a_time(store, worker.clone());
            assert_eq!(jobs.start().await.expect("a started queue"), 0);
            let job = ended(&bed, &job_id).await;
            let case = format!("{call} {lapse:?}");
            assert_eq!(job.phase, JobPhase::Succeeded, "{case}: {job:?}");
            assert_eq!(job.results_json.as_deref(), Some("[]"), "{case}");
            assert_eq!(worker.runs(), 1, "{case}: the job ran once");
            let provenance = bed.store.provenance(&job_id).expect("a read");
            assert!(provenance.is_some(), "{case}: no provenance");
            let log = bed.store.job_log(&job_id).expect("a read");
            assert!(log.is_some_and(|log| log.contains("ran")), "{case}: no log");
            jobs.stop().await;
        }
    }
}

#[tokio::test]
async fn a_job_cancelled_while_its_store_cannot_answer_lets_its_slot_go_to_the_next() {
    for call in ["record_provenance", "store_job_log", "finish_job"] {
        let bed = Bed::new();
        let (first, next) = (queued(&bed), queued(&bed));
        let worker = Counted::default();
        // The store never takes the first job's call, and answers every
        // other one, the cancel and the next job's calls among them.
        let lapses = Lapses::of_job(&first, &[(call, Lapse::OutOfTime); 1_000]);
        let store = Faulty::lapsing_as(bed.store.within(Duration::from_secs(2)), lapses.clone());
        let jobs = one_at_a_time(store, worker.clone());
        assert_eq!(jobs.start().await.expect("a started queue"), 0);
        // A refused try answers at once, and the job waits a second before
        // the next: the cancel comes in that wait.
        within("a try of the call", async {
            while lapses.taken() == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        let path = Ok(Path(first.as_str().to_string()));
        let cancelled = crate::server::jobs::cancel(State(jobs.clone()), path).await;
        assert_eq!(cancelled.expect("a cancel").status(), 200, "{call}");
        let tried = lapses.taken();
        within(
            &format!("start of the next job, the first's {call} cancelled"),
            async {
                while phase(&bed, &next) == JobPhase::Queued {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            },
        )
        .await;
        assert_eq!(phase(&bed, &first), JobPhase::Cancelled, "{call}");
        // The wait ended with the cancel: the store was not asked again.
        assert_eq!(lapses.taken(), tried, "{call}: a try after the cancel");
        jobs.stop().await;
    }
}

/// The job's phase, as the bed's store holds it.
fn phase(bed: &Bed, job_id: &JobId) -> JobPhase {
    bed.store
        .job(job_id)
        .expect("a read")
        .expect("the job")
        .phase
}

#[tokio::test]
async fn a_server_that_stops_while_its_store_cannot_answer_gives_up_at_once() {
    let bed = Bed::new();
    let job_id = queued(&bed);
    let worker = Counted::default();
    // The store never takes the job's end.
    let lapses = [("finish_job", Lapse::OutOfTime); 1_000];
    let store = Faulty::lapsing(bed.store.within(Duration::from_secs(2)), &lapses);
    let jobs = one_at_a_time(store, worker.clone());
    assert_eq!(jobs.start().await.expect("a started queue"), 0);
    within("the job's run", async {
        while worker.runs() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    // Past a try or two of the job's end.
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let began = Instant::now();
    let stopped = within("the stop", jobs.stop()).await;
    let took = began.elapsed();
    assert_eq!(stopped, 1);
    assert!(took < Duration::from_secs(3), "the stop took {took:?}");
    let job = bed.store.job(&job_id).expect("a read").expect("the job");
    assert_eq!(job.phase, JobPhase::Running, "no end was written: {job:?}");

    // The next server on the store fails it, as any job left running.
    let next = one_at_a_time(bed.store.within(Duration::from_secs(2)), Counted::default());
    assert_eq!(next.start().await.expect("a started queue"), 1);
    let job = bed.store.job(&job_id).expect("a read").expect("the job");
    assert_eq!(job.phase, JobPhase::Failed, "{job:?}");
    let failure = job.failure_json.expect("why it failed");
    assert!(
        failure.contains("the server stopped while the job ran"),
        "{failure}"
    );
    assert_eq!(worker.runs(), 1);
    next.stop().await;
}
