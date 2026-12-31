//! The job store of a [`Faulty`] store: a read, a claim or a cancel held
//! back, reads of a job out of time, a job's log held back or lost, and
//! writes that lapse, each on demand.

use crate::model::{
    BundleHash, JobId, JobOutcome, JobRecord, NewJob, NewProvenance, ProvenanceRecord, ResultHash,
    TimestampMs,
};
use crate::ports::{JobStore, StorageError};

use super::super::outages::lapsed;
use super::Faulty;

impl<S: JobStore> JobStore for Faulty<S> {
    fn store_bundle(
        &self,
        hash: &BundleHash,
        tar: &[u8],
        stored_at_ms: TimestampMs,
    ) -> Result<bool, StorageError> {
        self.fault()?;
        self.inner.store_bundle(hash, tar, stored_at_ms)
    }

    fn load_bundle(&self, hash: &BundleHash) -> Result<Option<Vec<u8>>, StorageError> {
        self.held("load_bundle");
        self.fault()?;
        self.inner.load_bundle(hash)
    }

    fn submit_job(&self, job: &NewJob) -> Result<(), StorageError> {
        self.fault()?;
        self.inner.submit_job(job)
    }

    fn job(&self, job_id: &JobId) -> Result<Option<JobRecord>, StorageError> {
        self.fault()?;
        {
            let mut left = self.busy_jobs.lock().expect("the busy reads");
            if left.0 > 0 {
                left.0 -= 1;
            } else if left.1 > 0 {
                left.1 -= 1;
                return Err(StorageError::Unavailable("busy".to_string()));
            }
        }
        self.inner.job(job_id)
    }

    fn jobs(&self, limit: usize) -> Result<Vec<JobRecord>, StorageError> {
        self.fault()?;
        self.inner.jobs(limit)
    }

    fn queued_jobs(&self) -> Result<u64, StorageError> {
        self.fault()?;
        self.inner.queued_jobs()
    }

    fn claim_job(&self, started_at_ms: TimestampMs) -> Result<Option<JobRecord>, StorageError> {
        self.held("claim_job");
        self.fault()?;
        self.inner.claim_job(started_at_ms)
    }

    fn finish_job(
        &self,
        job_id: &JobId,
        outcome: &JobOutcome,
        finished_at_ms: TimestampMs,
    ) -> Result<bool, StorageError> {
        self.fault()?;
        lapsed(&self.lapses, "finish_job", job_id, || {
            self.inner.finish_job(job_id, outcome, finished_at_ms)
        })
    }

    fn load_result(&self, hash: &ResultHash) -> Result<Option<Vec<u8>>, StorageError> {
        self.held("load_result");
        self.fault()?;
        self.inner.load_result(hash)
    }

    fn store_job_log(
        &self,
        job_id: &JobId,
        log_json: &str,
        stored_at_ms: TimestampMs,
    ) -> Result<bool, StorageError> {
        self.fault()?;
        if let Some(stall) = &self.log_stall {
            stall.wait();
        }
        if self.loses_logs {
            return Err(StorageError::Other("no room for a log".into()));
        }
        lapsed(&self.lapses, "store_job_log", job_id, || {
            self.inner.store_job_log(job_id, log_json, stored_at_ms)
        })
    }

    fn job_log(&self, job_id: &JobId) -> Result<Option<String>, StorageError> {
        self.fault()?;
        self.inner.job_log(job_id)
    }

    fn record_provenance(
        &self,
        job_id: &JobId,
        provenance: &NewProvenance,
        recorded_at_ms: TimestampMs,
    ) -> Result<bool, StorageError> {
        self.fault()?;
        lapsed(&self.lapses, "record_provenance", job_id, || {
            self.inner
                .record_provenance(job_id, provenance, recorded_at_ms)
        })
    }

    fn provenance(&self, job_id: &JobId) -> Result<Option<ProvenanceRecord>, StorageError> {
        self.fault()?;
        self.inner.provenance(job_id)
    }

    fn cancel_job(
        &self,
        job_id: &JobId,
        finished_at_ms: TimestampMs,
    ) -> Result<Option<JobRecord>, StorageError> {
        self.held("cancel_job");
        self.fault()?;
        self.inner.cancel_job(job_id, finished_at_ms)
    }

    fn fail_running_jobs(
        &self,
        failure_json: &str,
        finished_at_ms: TimestampMs,
    ) -> Result<usize, StorageError> {
        self.fault()?;
        self.inner.fail_running_jobs(failure_json, finished_at_ms)
    }
}
