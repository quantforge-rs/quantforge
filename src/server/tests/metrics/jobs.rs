//! The jobs a server counts: each under the state it ended in, once, with
//! how long it ran and waited; the ones that wait and the one that runs,
//! as they stand; a job the server failed as it started; and the workers
//! of a pool, where what runs the jobs keeps one.

use std::sync::{Mutex, mpsc};

use super::super::backtesting::ended;
use super::super::jobs::{bundle, data, queued, runtime, submission, submit, upload};
use super::super::queue;
use super::*;
use crate::ports::JobStore;
use crate::protocol::bundle::Runtime;
use crate::protocol::{ErrorBody, ErrorCode};

/// A worker that ends each job as it was made to.
enum Work {
    Succeeds,
    Fails,
    /// Says when a job begins, and runs it until it is cancelled, ten
    /// seconds at most.
    UntilCancelled(Mutex<mpsc::Sender<()>>),
}

impl JobWorker for Work {
    fn runtime(&self) -> Option<Runtime> {
        Some(runtime("3.12"))
    }

    fn run(&self, _input: JobInput, cancel: &Cancel, _log: &JobLog) -> WorkerOutcome {
        match self {
            Self::Succeeds => WorkerOutcome::Succeeded(Vec::new()),
            Self::Fails => WorkerOutcome::Failed(ErrorBody {
                code: ErrorCode::InvalidRequest,
                message: "the strategy raised".to_string(),
                supported: None,
                limit: None,
            }),
            Self::UntilCancelled(began) => {
                let _ = began.lock().expect("the worker's sender").send(());
                if cancel.wait(Duration::from_secs(10)) {
                    WorkerOutcome::Cancelled
                } else {
                    WorkerOutcome::Succeeded(Vec::new())
                }
            }
        }
    }

    /// A pool of four, as the metrics show one.
    fn load(&self) -> Option<WorkerLoad> {
        matches!(self, Self::Fails).then_some(WorkerLoad {
            size: 4,
            idle: 1,
            starting: 1,
            busy: 2,
        })
    }
}

/// A server that runs one job at a time on `worker`, over ten `1m` candles
/// from `T`, its queue not started, and a submission it takes.
async fn running(bed: &Bed, worker: Work) -> (Counted, Jobs, Value) {
    let candles: Vec<Candle> = (0..10).map(|i| candle(T + i * MINUTE, "1", None)).collect();
    bed.store
        .upsert_candles(&market(Category::Spot), &candles)
        .expect("the candles");
    let jobs = Jobs::new(
        bed.server_store(),
        worker,
        JobLimits {
            concurrency: 1,
            ..JobLimits::default()
        },
    );
    let served = counted(bed.history(), jobs.clone(), Arc::new(AllowAll)).await;
    let hash = upload(served.address, &bundle()).await;
    let body = submission(&hash, data(Some(Category::Spot), T, T + 9 * MINUTE));
    (served, jobs, body)
}

async fn submitted(served: &Counted, body: &Value) -> String {
    let status = queued(submit(served.address, body).await).await;
    status["job_id"].as_str().expect("a job id").to_string()
}

async fn cancel(served: &Counted, job: &str) -> Value {
    client()
        .post(format!(
            "http://{}/v1/backtests/{job}/cancel",
            served.address
        ))
        .send()
        .await
        .expect("a response")
        .json()
        .await
        .expect("a status")
}

fn state(name: &str, state: &str) -> String {
    format!(r#"{name}{{state="{state}"}}"#)
}

/// The answer once `series` reads `value`: a job's end is counted just
/// after the store has it.
async fn once(served: &Counted, series: &str, value: u64) -> String {
    within(series, async {
        loop {
            let text = served.metrics.render().await;
            if sample(&text, series) == Some(value) {
                return text;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
}

#[tokio::test]
async fn a_job_that_ran_is_counted_once_under_its_end_with_its_run_and_its_wait() {
    for (worker, end, other) in [
        (Work::Succeeds, "succeeded", "failed"),
        (Work::Fails, "failed", "succeeded"),
    ] {
        let bed = Bed::new();
        let (served, jobs, body) = running(&bed, worker).await;
        assert_eq!(jobs.start().await.expect("a started queue"), 0);
        let job = submitted(&served, &body).await;
        let status = ended(served.address, &job).await;
        assert_eq!(status["state"]["kind"], end, "{status}");
        let ended_as = state("quantforge_jobs_ended_total", end);
        let text = once(&served, &ended_as, 1).await;
        let count = |name: &str, state_name: &str| sample(&text, &state(name, state_name));
        assert_eq!(count("quantforge_jobs_ended_total", other), Some(0));
        assert_eq!(count("quantforge_jobs_ended_total", "cancelled"), Some(0));
        assert_eq!(count("quantforge_job_run_seconds_count", end), Some(1));
        assert_eq!(count("quantforge_job_run_seconds_count", other), Some(0));
        assert_eq!(sample(&text, "quantforge_job_wait_seconds_count"), Some(1));
        assert_eq!(count("quantforge_jobs", "queued"), Some(0));
        assert_eq!(count("quantforge_jobs", "running"), Some(0));
        jobs.stop().await;
    }
}

#[tokio::test]
async fn a_job_cancelled_before_it_starts_is_counted_by_its_cancel_and_never_twice() {
    let bed = Bed::new();
    let (served, _jobs, body) = running(&bed, Work::Succeeds).await;
    // The queue is not started: both jobs wait.
    let first = submitted(&served, &body).await;
    let _second = submitted(&served, &body).await;
    let text = served.metrics.render().await;
    assert_eq!(sample(&text, &state("quantforge_jobs", "queued")), Some(2));
    let cancelled = state("quantforge_jobs_ended_total", "cancelled");
    assert_eq!(sample(&text, &cancelled), Some(0));

    for _ in 0..3 {
        let status = cancel(&served, &first).await;
        assert_eq!(status["state"]["kind"], "cancelled", "{status}");
    }
    let text = served.metrics.render().await;
    assert_eq!(sample(&text, &cancelled), Some(1));
    assert_eq!(sample(&text, &state("quantforge_jobs", "queued")), Some(1));
    // It never ran, so no run of it was timed, and it never waited to one.
    let ran = state("quantforge_job_run_seconds_count", "cancelled");
    assert_eq!(sample(&text, &ran), Some(0));
    assert_eq!(sample(&text, "quantforge_job_wait_seconds_count"), Some(0));
}

#[tokio::test]
async fn a_job_cancelled_while_it_runs_is_counted_by_its_run_and_never_twice() {
    let bed = Bed::new();
    let (began, begun) = mpsc::channel();
    let (served, jobs, body) = running(&bed, Work::UntilCancelled(Mutex::new(began))).await;
    assert_eq!(jobs.start().await.expect("a started queue"), 0);
    let job = submitted(&served, &body).await;
    tokio::task::spawn_blocking(move || begun.recv_timeout(Duration::from_secs(10)))
        .await
        .expect("the wait")
        .expect("the job began");
    let text = served.metrics.render().await;
    assert_eq!(sample(&text, &state("quantforge_jobs", "running")), Some(1));
    assert_eq!(sample(&text, &state("quantforge_jobs", "queued")), Some(0));

    let cancelled = state("quantforge_jobs_ended_total", "cancelled");
    for _ in 0..2 {
        let status = cancel(&served, &job).await;
        assert_eq!(status["state"]["kind"], "cancelled", "{status}");
    }
    once(&served, &cancelled, 1).await;
    // The run has ended: a cancel from now on finds nothing to count.
    once(&served, &state("quantforge_jobs", "running"), 0).await;
    cancel(&served, &job).await;
    let text = served.metrics.render().await;
    assert_eq!(sample(&text, &cancelled), Some(1));
    let ran = state("quantforge_job_run_seconds_count", "cancelled");
    assert_eq!(sample(&text, &ran), Some(1));
    for end in ["succeeded", "failed"] {
        let ended_as = state("quantforge_jobs_ended_total", end);
        assert_eq!(sample(&text, &ended_as), Some(0), "{end}");
    }
    jobs.stop().await;
}

#[tokio::test]
async fn the_jobs_a_server_fails_as_it_starts_are_counted_failed_and_none_of_them_timed() {
    let bed = Bed::new();
    // Two jobs that ran when the server before this one was killed.
    for _ in 0..2 {
        queue::queued(&bed);
        bed.store
            .claim_job(T + 1)
            .expect("a claim")
            .expect("the job");
    }
    let history = bed.history();
    let jobs = idle(&history);
    let served = counted(history, jobs.clone(), Arc::new(AllowAll)).await;
    assert_eq!(jobs.start().await.expect("a started queue"), 2);
    let text = served.metrics.render().await;
    let failed = state("quantforge_jobs_ended_total", "failed");
    assert_eq!(sample(&text, &failed), Some(2));
    let ran = state("quantforge_job_run_seconds_count", "failed");
    assert_eq!(sample(&text, &ran), Some(0));
    jobs.stop().await;
}

#[tokio::test]
async fn the_workers_of_a_pool_are_counted_by_what_each_is_doing() {
    let bed = Bed::new();
    let (served, _jobs, _) = running(&bed, Work::Fails).await;
    let text = served.metrics.render().await;
    for (doing, workers) in [("idle", 1), ("starting", 1), ("busy", 2)] {
        let series = state("quantforge_workers", doing);
        assert_eq!(sample(&text, &series), Some(workers), "{doing}");
    }
    assert_eq!(sample(&text, "quantforge_worker_pool_size"), Some(4));
    families(&text);

    // What runs the jobs without a pool shows no workers at all.
    let (served, _jobs, _) = running(&Bed::new(), Work::Succeeds).await;
    let text = served.metrics.render().await;
    assert!(!text.contains("quantforge_worker"), "{text}");
}
