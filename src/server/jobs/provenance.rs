//! `GET /v1/backtests/{job_id}/provenance`: what a job ran on, as the
//! server recorded it before the job ran, read back and checked against the
//! identity it was recorded under; and the ledger a rerun runs a job again
//! from. A record that no longer matches its identity is refused, logged,
//! rather than shown as what the job ran on. A provenance names the
//! segments its job's bars came from, each fetched whole by that name, so
//! it is answered only to a caller the policy lets read their market and
//! every bar they hold, as a range's answer is.

use axum::Json;
use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::response::Response;
use serde::{Deserialize, Serialize};
use tracing::error;

use super::Jobs;
use super::results::listed;
use super::routes::{job_named, no_job};
use crate::model::{ExchangeId, JobId, JobPhase, JobRecord, MarketId, TimestampMs};
use crate::ports::Access;
use crate::protocol::ContentHash;
use crate::protocol::jobs::{
    self, PROVENANCE_FORMAT, Provenance, ProvenanceInputs, ProvenanceRecorded, ProvenanceRuntime,
    ProvenanceStrategy,
};
use crate::server::access::Caller;
use crate::server::history::fresh;
use crate::server::refusal::Refusal;
use crate::server::selection::names;
use crate::server::store::ServedStore;

/// What a store keeps of a job's provenance, as the server's JSON: its
/// format, its inputs and its strategy. The identity, the store and the
/// time are the store's own columns, and the results the job's record.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct StoredProvenance {
    pub(super) format: u32,
    pub(super) inputs: ProvenanceInputs,
    pub(super) strategy: ProvenanceStrategy,
}

/// What a job ran on, as a refusal names it: `engine 0.2.0, Python 3.11,
/// numpy 2.4.6`.
pub(super) fn described(runtime: &ProvenanceRuntime) -> String {
    let mut parts = vec![
        format!("engine {}", runtime.engine),
        format!("Python {}", runtime.python),
    ];
    parts.extend(
        runtime
            .deps
            .iter()
            .map(|(name, version)| format!("{} {}", name.as_str(), version.as_str())),
    );
    parts.join(", ")
}

/// A job's record and its provenance, checked against the identity it was
/// recorded under.
pub(super) struct Ledger {
    pub(super) record: JobRecord,
    pub(super) stored: StoredProvenance,
    pub(super) identity: ContentHash,
    pub(super) recorded: ProvenanceRecorded,
}

/// The job's ledger, or the refusal of a job the store lacks, or that has
/// recorded no provenance.
pub(super) fn ledger(store: &dyn ServedStore, job_id: &JobId) -> Result<Ledger, Refusal> {
    let record = store
        .job(job_id)
        .map_err(|failure| Refusal::storage("reading a job", failure))?
        .ok_or_else(|| no_job(job_id.as_str()))?;
    let row = store
        .provenance(job_id)
        .map_err(|failure| Refusal::storage("reading a job's provenance", failure))?;
    let Some(row) = row else {
        let why = match record.phase {
            JobPhase::Queued => "is still queued; its provenance is recorded as it starts",
            JobPhase::Running => {
                "is still reading its inputs; its provenance is recorded before it runs"
            }
            JobPhase::Succeeded | JobPhase::Failed | JobPhase::Cancelled => {
                "has no provenance: it ended before the server read its inputs, or a build that \
                 recorded none ran it"
            }
        };
        return Err(Refusal::conflict(format!("job {job_id} {why}")));
    };
    let damaged = |why: String| {
        error!(job = %job_id, %why, "a stored provenance does not match its identity");
        Refusal::internal(format!(
            "the server's copy of job {job_id}'s provenance is damaged"
        ))
    };
    let stored: StoredProvenance = serde_json::from_str(&row.provenance_json)
        .map_err(|failure| damaged(failure.to_string()))?;
    if stored.format != PROVENANCE_FORMAT {
        return Err(damaged(format!(
            "it is of provenance format {}, which this build does not read",
            stored.format
        )));
    }
    let identity = stored
        .inputs
        .identity()
        .map_err(|failure| damaged(failure.to_string()))?;
    if identity.digest() != row.identity.digest() {
        return Err(damaged(format!(
            "its inputs hash to {identity}, not to {}, the identity it was recorded under",
            row.identity
        )));
    }
    Ok(Ledger {
        record,
        stored,
        identity,
        recorded: ProvenanceRecorded {
            at_ms: row.recorded_at_ms,
            backend: row.backend,
            schema_version: row.schema_version,
        },
    })
}

/// The market `inputs` name, and the open times of the first and the last
/// bar that whoever is given them can fetch: those of the job's range, or
/// of its first and its last segment where one reaches further.
fn readable(
    job_id: &JobId,
    inputs: &ProvenanceInputs,
) -> Result<(MarketId, TimestampMs, TimestampMs), Refusal> {
    let data = &inputs.data;
    let unreadable = || Refusal::internal(format!("the server cannot read job {job_id}'s market"));
    let (venue, category, symbol, interval) = names(
        &data.exchange,
        Some(&data.category),
        &data.symbol,
        &data.interval,
    )
    .map_err(|_| unreadable())?;
    let line = ExchangeId::from_parts(venue, category.ok_or_else(unreadable)?);
    let first = data.segments.iter().map(|segment| segment.first_open_ms);
    let last = data.segments.iter().map(|segment| segment.last_open_ms);
    Ok((
        MarketId::new(line, symbol, interval),
        first.fold(data.start_open_ms, TimestampMs::min),
        last.fold(data.end_open_ms, TimestampMs::max),
    ))
}

/// `GET /v1/backtests/{job_id}/provenance`.
pub(in crate::server) async fn provenance(
    State(jobs): State<Jobs>,
    caller: Caller,
    id: Result<Path<String>, PathRejection>,
) -> Result<Response, Refusal> {
    let Path(text) = id.map_err(|rejection| Refusal::invalid(rejection.body_text()))?;
    let job_id = job_named(text)?;
    let lookup = job_id.clone();
    let ledger = jobs
        .inner
        .store
        .call(move |store| ledger(store, &lookup))
        .await?;
    let (market, start_open_ms, end_open_ms) = readable(&job_id, &ledger.stored.inputs)?;
    caller.may(Access::History {
        market: &market,
        start_open_ms,
        end_open_ms,
    })?;
    let results = match ledger.record.phase {
        JobPhase::Succeeded => Some(listed(&ledger.record)?),
        _ => None,
    };
    let job_id = jobs::JobId::new(job_id.as_str())
        .map_err(|_| Refusal::internal(format!("the server cannot read job {job_id}")))?;
    Ok(fresh(Json(Provenance {
        job_id,
        format: PROVENANCE_FORMAT,
        identity: ledger.identity,
        inputs: ledger.stored.inputs,
        strategy: ledger.stored.strategy,
        recorded: ledger.recorded,
        results,
    })))
}
