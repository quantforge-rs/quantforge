//! The job store: the bundles a server was sent and the jobs that run them,
//! kept in the store the host selected, beside the candles they run on.
//! `docs/storage-schema.md` is the schema, `docs/storage-conformance.md`
//! the behavior every backend passes.

use super::storage::StorageError;
use crate::model::{
    BundleHash, JobId, JobOutcome, JobRecord, NewJob, NewProvenance, ProvenanceRecord, ResultHash,
    TimestampMs,
};

/// Bundles, jobs and their results. A bundle is stored once under its name
/// and never changed; a job moves from queued to running to one final
/// phase, or from queued or running straight to cancelled, and each move is
/// one guarded change, so a job never leaves a final phase and is never
/// claimed twice. Each move is stamped no earlier than the one before it,
/// whatever time the call is given: a server reads its clock before a call
/// that can wait while the job moves, so a job starts no earlier than it
/// was submitted and ends no earlier than it started, or was submitted. A
/// succeeded job's results are stored in the change that ends it, each
/// once under its name, and never changed; what a server kept of a job's
/// log is stored once, under the job; and so is a job's provenance, with
/// the segments the server packed for it.
pub trait JobStore: Send + Sync {
    /// Stores a bundle's canonical tar under its name. Answers whether it
    /// was new: a bundle stored again changes nothing.
    fn store_bundle(
        &self,
        hash: &BundleHash,
        tar: &[u8],
        stored_at_ms: TimestampMs,
    ) -> Result<bool, StorageError>;

    /// A bundle's canonical tar, or `None` when no bundle has that name.
    fn load_bundle(&self, hash: &BundleHash) -> Result<Option<Vec<u8>>, StorageError>;

    /// Records a job, queued. Refuses a job ID already recorded, and a
    /// bundle the store does not hold.
    fn submit_job(&self, job: &NewJob) -> Result<(), StorageError>;

    /// A job by its ID, or `None` when there is none.
    fn job(&self, job_id: &JobId) -> Result<Option<JobRecord>, StorageError>;

    /// Up to `limit` jobs, the last submitted first.
    fn jobs(&self, limit: usize) -> Result<Vec<JobRecord>, StorageError>;

    /// How many jobs are queued: submitted, and neither claimed nor
    /// cancelled since. What a server holds its queue's length to.
    fn queued_jobs(&self) -> Result<u64, StorageError>;

    /// The job submitted first of those still queued, now running since
    /// `started_at_ms`, or since its submission when that is later, or
    /// `None` when none is queued. Stores claiming at once each get a job
    /// of their own.
    fn claim_job(&self, started_at_ms: TimestampMs) -> Result<Option<JobRecord>, StorageError>;

    /// Ends a running job with its outcome, at `finished_at_ms` or at its
    /// start when that is later, and in the same change stores each result
    /// of a succeeded one under its name; a result the store holds already
    /// stays as it is. Answers `false`, changing and storing nothing, when
    /// the job is not running, such as one cancelled while it ran.
    fn finish_job(
        &self,
        job_id: &JobId,
        outcome: &JobOutcome,
        finished_at_ms: TimestampMs,
    ) -> Result<bool, StorageError>;

    /// What the store keeps of a result, as [`StoredResult::data`] gave it,
    /// or `None` when no result has that name.
    ///
    /// [`StoredResult::data`]: crate::model::StoredResult::data
    fn load_result(&self, hash: &ResultHash) -> Result<Option<Vec<u8>>, StorageError>;

    /// Stores what a server kept of a job's log, as the server's JSON,
    /// under the job. Answers whether it was new: a job's log is stored
    /// once, and one stored again changes nothing. Refuses a job the store
    /// does not hold.
    fn store_job_log(
        &self,
        job_id: &JobId,
        log_json: &str,
        stored_at_ms: TimestampMs,
    ) -> Result<bool, StorageError>;

    /// A job's log as it was stored, or `None` when none was: the job
    /// never ran, wrote nothing, or ran in a server that was killed.
    fn job_log(&self, job_id: &JobId) -> Result<Option<String>, StorageError>;

    /// Records a job's provenance, as the server's JSON, under the job,
    /// with the identity of its inputs, when, and this store's own backend
    /// and schema version; and in the same change stores each segment the
    /// server packed for the job, one the store holds already staying as it
    /// is. Answers whether it was new: a job's provenance is recorded once,
    /// and one recorded again changes nothing, its segments included.
    /// Refuses a job the store does not hold, and a provenance that names a
    /// segment the store neither holds nor was handed, storing nothing.
    fn record_provenance(
        &self,
        job_id: &JobId,
        provenance: &NewProvenance,
        recorded_at_ms: TimestampMs,
    ) -> Result<bool, StorageError>;

    /// A job's provenance as it was recorded, or `None` when none was: the
    /// job never started, ended before the server read its inputs, or ran
    /// on a build that recorded none.
    fn provenance(&self, job_id: &JobId) -> Result<Option<ProvenanceRecord>, StorageError>;

    /// Cancels a queued or running job, at `finished_at_ms` or at its
    /// submission or its start when that is later, and answers its record:
    /// cancelled, or unchanged when it had already ended. `None` when there
    /// is no such job.
    fn cancel_job(
        &self,
        job_id: &JobId,
        finished_at_ms: TimestampMs,
    ) -> Result<Option<JobRecord>, StorageError>;

    /// Fails every running job with `failure_json`, each at `finished_at_ms`
    /// or at its start when that is later: what a server does as it starts,
    /// for the jobs that ran when it stopped. Answers how many.
    fn fail_running_jobs(
        &self,
        failure_json: &str,
        finished_at_ms: TimestampMs,
    ) -> Result<usize, StorageError>;
}
