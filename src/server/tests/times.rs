//! A job's times stay in order while its store calls wait. The server reads
//! its clock before each call, so a claim that waits while its job is
//! submitted, or a cancel that waits while its job is claimed, carries a
//! time from before the job's last move: the store stamps the move no
//! earlier than that one. The store holds each such call back on cue here;
//! the storage conformance suite holds both backends to the rule.

use std::sync::{Mutex, mpsc};

use serde_json::json;

use super::backtesting::ended;
use super::jobs::{bundle, data, queued, runtime, submission, submit, upload};
use super::*;
use crate::model::{JobId, JobPhase, now_utc_ms};
use crate::ports::JobStore;
use crate::protocol::bundle::Runtime;

/// A worker whose every job succeeds at once.
struct Succeeding;

impl JobWorker for Succeeding {
    fn runtime(&self) -> Option<Runtime> {
        Some(runtime("3.12"))
    }

    fn run(&self, _input: JobInput, _cancel: &Cancel, _log: &JobLog) -> WorkerOutcome {
        WorkerOutcome::Succeeded(Vec::new())
    }
}

/// A worker that says when each job begins, and runs it until it is
/// cancelled, ten seconds at most.
struct UntilCancelled(Mutex<mpsc::Sender<()>>);

impl JobWorker for UntilCancelled {
    fn runtime(&self) -> Option<Runtime> {
        Some(runtime("3.12"))
    }

    fn run(&self, _input: JobInput, cancel: &Cancel, _log: &JobLog) -> WorkerOutcome {
        let _ = self.0.lock().expect("the worker's sender").send(());
        if cancel.wait(Duration::from_secs(10)) {
            WorkerOutcome::Cancelled
        } else {
            WorkerOutcome::Succeeded(Vec::new())
        }
    }
}

/// A server whose store holds back each call it names, its queue not
/// started, and a submission it takes.
struct Holding {
    address: SocketAddr,
    jobs: Jobs,
    /// Told each time the held call begins.
    begun: mpsc::Receiver<()>,
    /// Dropped, lets every held call go, now and later.
    release: mpsc::Sender<()>,
    /// A backtest of the bundle the server holds, over the bed's candles.
    body: Value,
}

/// A server over `bed`'s store, holding back each call named `call` and
/// running one job at a time on `worker`, with ten `1m` candles from `T`
/// stored and the tests' bundle uploaded.
async fn holding<W: JobWorker + 'static>(bed: &Bed, call: &'static str, worker: W) -> Holding {
    let candles: Vec<Candle> = (0..10).map(|i| candle(T + i * MINUTE, "1", None)).collect();
    bed.store
        .upsert_candles(&market(Category::Spot), &candles)
        .expect("the candles");
    let (began, begun) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let store = Faulty::holding_calls(
        bed.store.within(Duration::from_secs(2)),
        call,
        began,
        released,
    );
    let jobs = Jobs::new(
        served(store),
        worker,
        JobLimits {
            concurrency: 1,
            max_span_bars: DEFAULT_MAX_SPAN_BARS,
            log: LogLimits::default(),
            ..JobLimits::default()
        },
    );
    let address = start_with(bed.history(), jobs.clone()).await;
    let hash = upload(address, &bundle()).await;
    let body = submission(&hash, data(Some(Category::Spot), T, T + 9 * MINUTE));
    Holding {
        address,
        jobs,
        begun,
        release,
        body,
    }
}

/// Waits for `began`, and then for the clock to move on: answers a time no
/// earlier than any the server read before the call that began, and the
/// clock is past it.
async fn past_the_held_reading(began: mpsc::Receiver<()>) -> TimestampMs {
    tokio::task::spawn_blocking(move || began.recv_timeout(Duration::from_secs(10)))
        .await
        .expect("the wait")
        .expect("the held call began");
    let read_by = now_utc_ms();
    within("the clock to move on", async {
        while now_utc_ms() <= read_by {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await;
    read_by
}

#[tokio::test]
async fn a_claim_held_up_while_its_job_is_submitted_starts_the_job_no_earlier_than_its_submission()
{
    let bed = Bed::new();
    let held = holding(&bed, "claim_job", Succeeding).await;
    assert_eq!(held.jobs.start().await.expect("a started queue"), 0);
    // The dispatcher's first claim has read the clock, and waits for the
    // store, which the submission reaches first.
    let read_by = past_the_held_reading(held.begun).await;
    let status = queued(submit(held.address, &held.body).await).await;
    let submitted = status["submitted_at_ms"].as_i64().expect("a submission");
    assert!(
        submitted > read_by,
        "submitted at {submitted}, the claim read by {read_by}"
    );

    // The claim takes the job with its earlier time.
    drop(held.release);
    let job = status["job_id"].as_str().expect("a job id");
    let status = ended(held.address, job).await;
    assert_eq!(status["state"]["kind"], "succeeded", "{status}");
    assert_eq!(
        status["state"]["started_at_ms"],
        json!(submitted),
        "{status}"
    );
    let finished = status["state"]["finished_at_ms"].as_i64();
    assert!(finished >= Some(submitted), "{status}");
}

#[tokio::test]
async fn a_cancel_held_up_while_its_job_is_claimed_ends_the_job_no_earlier_than_its_start() {
    let bed = Bed::new();
    let (began, begun) = mpsc::channel();
    let held = holding(&bed, "cancel_job", UntilCancelled(Mutex::new(began))).await;
    let status = queued(submit(held.address, &held.body).await).await;
    let job = status["job_id"].as_str().expect("a job id").to_string();
    let job_id = JobId::new(job.as_str()).expect("a job id");
    let url = format!("http://{}/v1/backtests/{job}/cancel", held.address);
    let cancel = tokio::spawn(async move { client().post(url).send().await });
    // The cancel has read the clock, and waits for the store, which the
    // queue's claim reaches first; the job then runs.
    let read_by = past_the_held_reading(held.begun).await;
    assert_eq!(held.jobs.start().await.expect("a started queue"), 0);
    tokio::task::spawn_blocking(move || begun.recv_timeout(Duration::from_secs(10)))
        .await
        .expect("the wait")
        .expect("the job ran");
    let claimed = bed.store.job(&job_id).expect("a read").expect("the job");
    let started = claimed.started_at_ms.expect("a start");
    assert!(
        started > read_by,
        "started at {started}, the cancel read by {read_by}"
    );

    // The cancel ends the running job with its earlier time.
    drop(held.release);
    let response = within("the cancel", cancel)
        .await
        .expect("the cancel's task")
        .expect("a response");
    assert_eq!(response.status(), 200);
    let cancelled: Value = response.json().await.expect("a status");
    assert_eq!(
        cancelled["state"],
        json!({"kind": "cancelled", "started_at_ms": started, "finished_at_ms": started})
    );
    let stored = bed.store.job(&job_id).expect("a read").expect("the job");
    assert_eq!(
        (stored.phase, stored.finished_at_ms),
        (JobPhase::Cancelled, Some(started))
    );
}
