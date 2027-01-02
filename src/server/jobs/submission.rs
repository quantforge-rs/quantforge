//! What an upload and a submission must pass, in the order the protocol
//! states it: a bundle's name, its strict reading, the spec and admission;
//! a submission's market and range in their canonical forms, its settings,
//! whether its caller may run a job on them, the bundle, the candles that
//! must cover the whole range, and room in the queue. Nothing is stored
//! until everything passed.

use std::sync::PoisonError;

use rust_decimal::Decimal;
use sha2::{Digest, Sha256};

use super::Jobs;
use crate::model::{
    BundleHash, Category, JobId, JobRecord, MarketId, NewJob, ms_to_rfc3339, now_utc_ms,
};
use crate::ports::{Access, JobKind};
use crate::protocol::bundle::Bundle;
use crate::protocol::jobs::{BacktestSettings, JobSubmission};
use crate::protocol::{ContentHash, Limit};
use crate::server::access::Caller;
use crate::server::history::stored_span;
use crate::server::refusal::Refusal;
use crate::server::selection::{Selection, named};
use crate::server::store::ServedStore;

/// What a stored upload answers: whether the bundle is new.
pub(super) struct Stored {
    pub(super) new: bool,
    pub(super) size_bytes: u64,
}

/// Checks an upload sent under `name` and stores it once.
pub(super) async fn upload(
    jobs: &Jobs,
    name: ContentHash,
    tar: Vec<u8>,
) -> Result<Stored, Refusal> {
    let (limits, runtime) = (jobs.inner.limits, jobs.inner.worker.runtime());
    // Hashing and reading megabytes is work for a blocking thread.
    let (digest, tar) = tokio::task::spawn_blocking(move || {
        let digest: [u8; 32] = Sha256::digest(&tar).into();
        if digest != *name.digest() {
            return Err(Refusal::invalid(format!(
                "the upload hashes to {}, not to {name}, the name it was sent under; send a \
                 bundle's canonical tar under its code hash",
                ContentHash::sha256(digest)
            )));
        }
        let bundle = Bundle::from_canonical_tar(&tar, &limits)
            .map_err(|refused| Refusal::invalid(refused.to_string()))?;
        if let Some(runtime) = &runtime {
            bundle
                .admit(runtime)
                .map_err(|refused| Refusal::invalid(refused.to_string()))?;
        }
        Ok((digest, tar))
    })
    .await
    .map_err(|_| Refusal::internal("the server failed while reading the upload"))??;
    let hash = BundleHash::from_digest(digest);
    let size_bytes = u64::try_from(tar.len()).unwrap_or(u64::MAX);
    let new = jobs
        .inner
        .store
        .call(move |store| {
            store
                .store_bundle(&hash, &tar, now_utc_ms())
                .map_err(|failure| Refusal::storage("storing a bundle", failure))
        })
        .await?;
    Ok(Stored { new, size_bytes })
}

/// Why `selection`'s range is more than this server runs one job on, when
/// it is: its span counted in bars of its interval, gaps and all.
pub(super) fn beyond_span(jobs: &Jobs, selection: &Selection) -> Option<String> {
    let (bars, most) = (selection.bars(), jobs.inner.job_limits.max_span_bars);
    (bars > most).then(|| {
        format!(
            "the range spans {bars} bars of {}, more than the {most} this server runs one job on",
            selection.interval.as_str()
        )
    })
}

/// `selection`'s market in `category`, once the policy lets `caller` run a
/// job on its range of it: a submission's, and a rerun's, which runs a job
/// again on what it ran on.
pub(super) fn permitted(
    caller: &Caller,
    selection: &Selection,
    category: Category,
) -> Result<MarketId, Refusal> {
    let market = selection.market(category);
    caller.may(Access::Job {
        kind: JobKind::Backtest,
        market: &market,
        start_open_ms: selection.start_open_ms,
        end_open_ms: selection.end_open_ms,
    })?;
    Ok(market)
}

/// Checks a submission, then queues its job.
pub(super) async fn submit(
    jobs: &Jobs,
    caller: Caller,
    submission: JobSubmission,
) -> Result<JobRecord, Refusal> {
    let selection = Selection::read_data(&submission.data)?;
    if let Some(beyond) = beyond_span(jobs, &selection) {
        let most = jobs.inner.job_limits.max_span_bars;
        return Err(
            Refusal::invalid(format!("{beyond}; ask for a shorter range"))
                .naming(Limit::MAX_SPAN_BARS, most),
        );
    }
    settings(&submission.backtest)?;
    let (limits, runtime) = (jobs.inner.limits, jobs.inner.worker.runtime());
    let queue = jobs.clone();
    let record = jobs
        .inner
        .store
        .call(move |store| {
            // Asked before the bundle is looked for: a caller that may not
            // run the job is told so, and nothing of what the server holds.
            let category = selection.category(store)?;
            let market = permitted(&caller, &selection, category)?;
            let hash = BundleHash::from_digest(*submission.bundle.digest());
            let tar = store
                .load_bundle(&hash)
                .map_err(|failure| Refusal::storage("loading a bundle", failure))?
                .ok_or_else(|| {
                    Refusal::invalid(format!(
                        "the server holds no bundle {hash}; upload it first with PUT \
                         /v1/bundles/{hash}"
                    ))
                })?;
            let bundle = Bundle::from_canonical_tar(&tar, &limits).map_err(|refused| {
                tracing::error!(bundle = %hash, %refused, "a stored bundle cannot be read back");
                Refusal::internal(format!("the server's copy of bundle {hash} is damaged"))
            })?;
            if let Some(runtime) = &runtime {
                bundle
                    .admit(runtime)
                    .map_err(|refused| Refusal::invalid(refused.to_string()))?;
            }
            covered(store, &market, &selection)?;
            let mut accepted = submission;
            accepted.data.category = Some(category.as_str().to_string());
            let job = NewJob {
                job_id: JobId::generate(),
                bundle: hash,
                request_json: serde_json::to_string(&accepted)
                    .map_err(|failure| Refusal::internal(failure.to_string()))?,
                submitted_at_ms: now_utc_ms(),
            };
            // Last, once the job is one the server would run: the queue is
            // counted and joined in one step here, so that its last place
            // goes to one submission.
            let admission = queue.inner.admission.lock();
            let _admission = admission.unwrap_or_else(PoisonError::into_inner);
            room(store, queue.inner.job_limits.max_queued)?;
            store
                .submit_job(&job)
                .map_err(|failure| Refusal::storage("queuing a job", failure))?;
            tracing::info!(job_id = %job.job_id, %market, bundle = %job.bundle, "a job was queued");
            store
                .job(&job.job_id)
                .map_err(|failure| Refusal::storage("reading a job", failure))?
                .ok_or_else(|| Refusal::internal("the server lost the job it queued"))
        })
        .await?;
    jobs.inner.wake.notify_one();
    Ok(record)
}

/// Refuses a submission that finds `most` jobs waiting to run, or more:
/// the queue has room again once one of them starts or is cancelled.
fn room(store: &dyn ServedStore, most: u64) -> Result<(), Refusal> {
    let queued = store
        .queued_jobs()
        .map_err(|failure| Refusal::storage("counting the queued jobs", failure))?;
    if queued < most {
        return Ok(());
    }
    Err(Refusal::limit_exceeded(
        format!(
            "{queued} jobs wait to run, and this server queues no more than {most}; submit \
             again once one has started, or cancel one"
        ),
        Limit::MAX_QUEUED_JOBS,
        most,
    ))
}

/// The settings a backtest runs with: cash above zero, fees zero or more.
fn settings(backtest: &BacktestSettings) -> Result<(), Refusal> {
    let cash = backtest.initial_cash.get();
    if cash <= Decimal::ZERO {
        return Err(Refusal::invalid(format!(
            "initial_cash is {cash}; a backtest starts with cash above zero"
        )));
    }
    let fee = backtest.fee_bps.get();
    if fee < Decimal::ZERO {
        return Err(Refusal::invalid(format!(
            "fee_bps is {fee}; a fee is zero or more basis points"
        )));
    }
    Ok(())
}

/// Refuses a range outside the bars the store holds of `market`, from its
/// first to its last.
fn covered(
    store: &dyn ServedStore,
    market: &MarketId,
    selection: &Selection,
) -> Result<(), Refusal> {
    let (start, end) = (selection.start_open_ms, selection.end_open_ms);
    let Some((first, last)) = stored_span(store, market)? else {
        return Err(Refusal::invalid(format!(
            "the server stores no bars of {}; a job runs only on candles the server holds",
            named(market)
        )));
    };
    if start < first || end > last {
        return Err(Refusal::invalid(format!(
            "the server stores {} from {} to {}, which does not cover the job's range from {} \
             to {}; ask for a range inside it",
            named(market),
            ms_to_rfc3339(first),
            ms_to_rfc3339(last),
            ms_to_rfc3339(start),
            ms_to_rfc3339(end)
        )));
    }
    Ok(())
}
