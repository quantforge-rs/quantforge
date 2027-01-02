//! The dispatcher and a job's run. The dispatcher claims the job submitted
//! first whenever a slot is free; a run reads the job's input from the
//! store and records its provenance (`inputs`), hands the input to the
//! worker on a thread of its own, and writes how it ended, a succeeded
//! job's result files in the same change, and then what is kept of its
//! log. A cancelled job's end is the cancel: the store already says so.
//!
//! A run is one `job` span, which names its `job_id` (`server::spans`):
//! every line the server logs for the job while it runs carries it, a
//! store's failure among them, and the worker's lines carry the same one.
//! As it ends, the run counts the job under the state it ended in, with
//! how long it ran (`counts`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::OwnedSemaphorePermit;
use tracing::{Instrument, error, info, warn};

use super::Jobs;
use super::counts::{millis, waited};
use super::inputs::read_input;
use super::log::JobLog;
use super::worker::{Cancel, NO_RUNTIME, WorkerOutcome};
use crate::model::{JobId, JobOutcome, JobPhase, JobRecord, StoredResult, now_utc_ms};
use crate::protocol::jobs::ResultRef;
use crate::protocol::{ErrorBody, ErrorCode};
use crate::server::refusal::Refusal;
use crate::server::results::ResultFile;
use crate::server::store::ServedStore;

/// Why a job that ran when its server stopped failed.
pub(super) const STOPPED: &str = "the server stopped while the job ran; submit it again";

/// How long the dispatcher waits, with nothing queued or the store not
/// answering, before it looks again. A submission wakes it at once.
const IDLE: Duration = Duration::from_secs(5);

/// How long a store call waits before it is made again, when the store
/// could not answer in time.
const RETRY: Duration = Duration::from_secs(1);

/// How many times a request's store call is made while the store cannot
/// answer in time.
const ATTEMPTS: u32 = 10;

/// How long a store call waits out a store that cannot answer.
#[derive(Clone, Copy, Debug)]
pub(super) enum Patience<'a> {
    /// A job's call, which no client waits on: until the store answers or
    /// the job's signal is sent, by a cancel or by the server's stop.
    UntilStopped(&'a Cancel),
    /// A request's call, whose client waits for the answer: `ATTEMPTS`
    /// times.
    Attempts,
}

/// Claims jobs, the first submitted first, while a slot is free, until the
/// server stops.
pub(super) async fn dispatch(jobs: Jobs) {
    let mut stopping = jobs.inner.stopping.subscribe();
    loop {
        // A stop comes first: a stopping server takes no slot, even a free
        // one.
        let slot = tokio::select! {
            biased;
            _ = stopping.wait_for(|stopping| *stopping) => return,
            slot = Arc::clone(&jobs.inner.slots).acquire_owned() => match slot {
                Ok(slot) => slot,
                Err(_) => return,
            },
        };
        let claimer = jobs.clone();
        let claimed = jobs
            .inner
            .store
            .call(move |store| {
                // A stop that began while the claim waited for its turn
                // claims nothing; the job a claim in progress takes is
                // stopped like any running one.
                if *claimer.inner.stopping.borrow() {
                    return Ok(None);
                }
                store
                    .claim_job(now_utc_ms())
                    .map_err(|failure| Refusal::storage("claiming a job", failure))
            })
            .await;
        match claimed {
            Ok(Some(record)) => {
                let span = crate::server::spans::job(&record.job_id);
                tokio::spawn(run(jobs.clone(), record, slot).instrument(span));
                continue;
            }
            Ok(None) => drop(slot),
            Err(refusal) => {
                drop(slot);
                warn!(error = %refusal.message, "no job could be claimed; trying again");
            }
        }
        tokio::select! {
            () = jobs.inner.wake.notified() => {}
            () = tokio::time::sleep(IDLE) => {}
            _ = stopping.wait_for(|stopping| *stopping) => return,
        }
    }
}

/// How a run ended.
pub(super) enum Ended {
    /// With an outcome to write.
    Finished(JobOutcome),
    /// Stopped by its signal, before or while the worker ran it.
    Stopped,
}

/// Runs one claimed job to its end, holding `slot` until that and its log
/// are written. The job's log stays here, for whoever follows it, until
/// the store holds it. The job is counted as it starts, by how long it
/// waited, and as it ends, by how it ended and how long it ran.
async fn run(jobs: Jobs, record: JobRecord, slot: OwnedSemaphorePermit) {
    let job_id = record.job_id.clone();
    let started = Instant::now();
    let waited = waited(&record);
    jobs.counts().waited(waited);
    info!(waited_ms = millis(waited), "a job started");
    let (cancel, log) = jobs.register(&job_id);
    let outcome = match execute(&jobs, record, &cancel, &log).await {
        Ended::Finished(outcome) => Some(outcome),
        // A client's cancel is written already; the server's stop is not.
        Ended::Stopped if *jobs.inner.stopping.borrow() => {
            Some(failed(ErrorCode::Internal, STOPPED))
        }
        Ended::Stopped => None,
    };
    // The job's run is over, and its log takes no more. The log is stored
    // before the job's end is, so that whoever reads the end from the store
    // finds the log there too; and whoever follows the log here is told
    // that it has ended only once the store holds it and says how the job
    // did.
    log.close();
    keep_log(&jobs, &job_id, &log, &cancel).await;
    let ended = match outcome {
        Some(outcome) => finish(&jobs, &job_id, outcome, &cancel, started).await,
        None => {
            info!(ran_ms = millis(started.elapsed()), "a job was cancelled");
            Some(JobPhase::Cancelled)
        }
    };
    if let Some(phase) = ended {
        jobs.counts().ran(phase, started.elapsed());
    }
    log.end();
    jobs.unregister(&job_id);
    drop(slot);
}

/// Stores what is kept of a job's log, when anything was written to it. A
/// log that cannot be stored, because the store refused it, or the job was
/// cancelled or the server stopped while the store could not answer, is
/// lost with the server's memory of it.
async fn keep_log(jobs: &Jobs, job_id: &JobId, log: &JobLog, cancel: &Cancel) {
    let Some(log_json) = log.stored_json() else {
        return;
    };
    let (id, log_json) = (job_id.clone(), Arc::new(log_json));
    let stored = patiently(jobs, Patience::UntilStopped(cancel), move |store| {
        store
            .store_job_log(&id, &log_json, now_utc_ms())
            .map_err(|failure| Refusal::storage("storing a job's log", failure))
    })
    .await;
    if let Err(refusal) = stored {
        error!(error = %refusal.message, "a job's log could not be stored, and is lost");
    }
}

/// Reads the job's input and runs it on the worker, which writes what the
/// job says into `log`.
async fn execute(jobs: &Jobs, record: JobRecord, cancel: &Cancel, log: &JobLog) -> Ended {
    let Some(runtime) = jobs.inner.worker.runtime() else {
        return Ended::Finished(failed(ErrorCode::Unavailable, NO_RUNTIME));
    };
    let input = match read_input(jobs, &record, &runtime, cancel).await {
        Ok(Some(input)) => input,
        Ok(None) => return Ended::Stopped,
        Err(ended) => return ended,
    };
    let worker = Arc::clone(&jobs.inner.worker);
    let (signal, said) = (cancel.clone(), log.clone());
    // The files are packed for the store on the worker's thread too.
    let ran = tokio::task::spawn_blocking(move || match worker.run(input, &signal, &said) {
        WorkerOutcome::Succeeded(files) => Ran::Succeeded(succeeded(&files)),
        WorkerOutcome::Failed(error) => Ran::Failed(error),
        WorkerOutcome::Cancelled => Ran::Cancelled,
    })
    .await;
    match ran {
        Ok(Ran::Succeeded(Ok(outcome))) => Ended::Finished(outcome),
        Ok(Ran::Succeeded(Err(failure))) => {
            error!(%failure, "a job's results cannot be written");
            Ended::Finished(failed(
                ErrorCode::Internal,
                "the server cannot write the job's results",
            ))
        }
        Ok(Ran::Failed(error)) => Ended::Finished(written(error)),
        Ok(Ran::Cancelled) if cancel.is_cancelled() => Ended::Stopped,
        Ok(Ran::Cancelled) => Ended::Finished(failed(
            ErrorCode::Internal,
            "the worker stopped the job without being asked to",
        )),
        Err(failure) => {
            error!(%failure, "the worker failed while it ran a job");
            Ended::Finished(failed(
                ErrorCode::Internal,
                "the worker failed while it ran the job",
            ))
        }
    }
}

/// How a worker's run ended, a succeeded one's files already packed.
enum Ran {
    Succeeded(std::io::Result<JobOutcome>),
    Failed(ErrorBody),
    Cancelled,
}

/// A succeeded job's outcome: the list its record shows, and each file as
/// the store keeps it.
fn succeeded(files: &[ResultFile]) -> std::io::Result<JobOutcome> {
    let listed: Vec<&ResultRef> = files.iter().map(|file| &file.reference).collect();
    let results_json = serde_json::to_string(&listed)?;
    let results: Vec<StoredResult> = files
        .iter()
        .map(ResultFile::stored)
        .collect::<Result<_, _>>()?;
    Ok(JobOutcome::Succeeded {
        results_json,
        results,
    })
}

/// Writes a job's end unless it has ended already, and answers the state
/// the job ended in, for its count. A job whose end is never written,
/// because the server stopped while its store could not answer, stays
/// running until the next start fails it, and is `None` here; one
/// cancelled meanwhile ends as the cancel wrote it.
async fn finish(
    jobs: &Jobs,
    job_id: &JobId,
    outcome: JobOutcome,
    cancel: &Cancel,
    started: Instant,
) -> Option<JobPhase> {
    let phase = match &outcome {
        JobOutcome::Succeeded { .. } => JobPhase::Succeeded,
        JobOutcome::Failed { .. } => JobPhase::Failed,
    };
    // A client's cancel, which a server that stops does not send.
    let cancelled = || cancel.is_cancelled() && !*jobs.inner.stopping.borrow();
    // Shared with every attempt: an outcome holds the job's result files.
    let (id, end) = (job_id.clone(), Arc::new(outcome));
    let written = patiently(jobs, Patience::UntilStopped(cancel), move |store| {
        store
            .finish_job(&id, &end, now_utc_ms())
            .map_err(|failure| Refusal::storage("ending a job", failure))
    })
    .await;
    let ran_ms = millis(started.elapsed());
    match written {
        Ok(true) => {
            info!(state = %phase, ran_ms, "a job ended");
            Some(phase)
        }
        // Whoever ended the job first said how it ended, and the store
        // holds that: a cancel that came as the job ended, whose signal
        // may not have been sent yet, or an attempt at this end whose
        // answer was lost.
        Ok(false) => {
            let stored = ended_as(jobs, job_id).await;
            let state = stored.unwrap_or(if cancelled() {
                JobPhase::Cancelled
            } else {
                phase
            });
            info!(%state, ran_ms, "a job's end was written already");
            Some(state)
        }
        // A client's cancel, which the store holds: that is the job's end.
        Err(_) if cancelled() => {
            info!(
                ran_ms,
                "a job was cancelled before its end could be written"
            );
            Some(JobPhase::Cancelled)
        }
        Err(refusal) => {
            error!(
                error = %refusal.message,
                "a job's end could not be written; the server fails it when it next starts"
            );
            None
        }
    }
}

/// The final state the store holds a job in, or `None` where it holds the
/// job in none, or does not answer. It is asked once: the job's end is
/// written, and its slot does not wait on a store for the sake of a count.
async fn ended_as(jobs: &Jobs, job_id: &JobId) -> Option<JobPhase> {
    let id = job_id.clone();
    let reading = |failure| Refusal::storage("reading a job's end", failure);
    let read = jobs
        .inner
        .store
        .call(move |store| store.job(&id).map_err(reading));
    let phase = read.await.ok().flatten()?.phase;
    phase.is_final().then_some(phase)
}

/// Makes `work`'s store call, and makes it again, a second apart, while the
/// store cannot answer in time or a write's outcome is unknown, for as long
/// as `patience` says: a job waits out a store that cannot answer rather
/// than fail. Every call made through it reads, or writes what lands once
/// however often it is made: a job's end ends only a running job, and its
/// provenance and its log are each recorded once. So asking again after an
/// unknown outcome finds out what the call before did.
pub(super) async fn patiently<T, F>(
    jobs: &Jobs,
    patience: Patience<'_>,
    work: F,
) -> Result<T, Refusal>
where
    T: Send + 'static,
    F: Fn(&dyn ServedStore) -> Result<T, Refusal> + Clone + Send + 'static,
{
    let mut stopping = jobs.inner.stopping.subscribe();
    let mut attempts: u32 = 1;
    loop {
        let refusal = match jobs.inner.store.call(work.clone()).await {
            Err(refusal) if refusal.worth_asking_again() => refusal,
            done => return done,
        };
        match patience {
            // A job whose signal was sent gives up, and lets its slot go:
            // a cancel is in the store already, and a stop sends the
            // signal too. Its first try is made all the same, so that a
            // stopping server's job still writes how it ended when the
            // store can take it.
            Patience::UntilStopped(signal) if signal.is_cancelled() => return Err(refusal),
            // A server that stops gives up at once, so that its stop never
            // waits on a store that cannot answer; a signal sent while the
            // job waited ends the wait without another try.
            Patience::UntilStopped(signal) => {
                tokio::select! {
                    biased;
                    _ = stopping.wait_for(|stopping| *stopping) => return Err(refusal),
                    () = tokio::time::sleep(RETRY) => {}
                }
                if signal.is_cancelled() {
                    return Err(refusal);
                }
            }
            Patience::Attempts if attempts < ATTEMPTS => tokio::time::sleep(RETRY).await,
            Patience::Attempts => return Err(refusal),
        }
        attempts = attempts.saturating_add(1);
    }
}

/// A failed outcome with `code` and `message`.
pub(super) fn failed(code: ErrorCode, message: impl Into<String>) -> JobOutcome {
    written(ErrorBody {
        code,
        message: message.into(),
        supported: None,
        limit: None,
    })
}

/// A failed outcome with `error`, as JSON.
fn written(error: ErrorBody) -> JobOutcome {
    let failure_json = serde_json::to_string(&error).unwrap_or_else(|_| {
        r#"{"code":"internal","message":"the server cannot write why the job failed"}"#.to_string()
    });
    JobOutcome::Failed { failure_json }
}
