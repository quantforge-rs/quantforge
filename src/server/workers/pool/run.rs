//! A job's run on one of the pool's workers, and the pool as what runs a
//! server's jobs: the runtime its workers offer, and how many of them are
//! idle, starting and busy, which the server's metrics show.
//!
//! A run is one `worker` span, which names the job's `job_id` and the
//! worker's `worker_pid`: every line logged of that worker while it runs
//! the job carries both, so the job a server's queue names is found again
//! here, with the process that ran it.

use tracing::{debug, info, info_span};

use super::WorkerPool;
use crate::protocol::bundle::Runtime;
use crate::server::jobs::{Cancel, JobInput, JobLog, JobWorker, WorkerLoad, WorkerOutcome};
use crate::server::workers::config::Execution;
use crate::server::workers::job;

impl WorkerPool {
    /// The workers the pool has now, by what each is doing, and how many
    /// it keeps.
    pub fn load(&self) -> WorkerLoad {
        let state = self.state();
        WorkerLoad {
            size: self.inner.config.size,
            idle: state.idle.len(),
            starting: state.starting,
            busy: state.running.len(),
        }
    }

    /// Runs the job on a worker of its own, which is killed once the job
    /// ends, and starts another in its place. Blocks until the job ends, or
    /// soon after `cancel` is sent. What the job says while it runs goes
    /// into `log`.
    pub fn execute(&self, input: JobInput, cancel: &Cancel, log: &JobLog) -> Execution {
        self.run_on_worker(input, cancel, log, false)
    }

    /// Runs the job as [`WorkerPool::execute`] does, and starts no worker
    /// in the place of the one that ran it: the pool runs nothing after
    /// it. A command that starts a pool for one job of its own, as a local
    /// backtest of a Python strategy does, runs it this way, and no
    /// interpreter is started for a job that never comes.
    pub fn execute_last(&self, input: JobInput, cancel: &Cancel, log: &JobLog) -> Execution {
        self.run_on_worker(input, cancel, log, true)
    }

    fn run_on_worker(
        &self,
        input: JobInput,
        cancel: &Cancel,
        log: &JobLog,
        last: bool,
    ) -> Execution {
        let job = input.job_id.to_string();
        let (running, mut worker) = match self.take(&job, cancel) {
            Ok(taken) => taken,
            Err(outcome) => return Execution { outcome, pid: None },
        };
        if last {
            // From here on no worker starts, in this one's place or for
            // another job.
            self.state().stopping = true;
        }
        let pid = worker.process.pid;
        // Written as the queue writes it, bare: one search finds both.
        let span = info_span!("worker", job_id = %job, worker_pid = pid);
        let outcome = span.in_scope(|| {
            // A server says which worker ran each of its jobs. A command
            // that runs one job of its own prints that job's report.
            if last {
                debug!("a worker took the job");
            } else {
                info!("a worker took the job");
            }
            let outcome = job::run(&mut worker, input, cancel, &self.inner.config, log);
            let ended = outcome.name();
            if last {
                debug!(outcome = %ended, "the worker's run ended");
            } else {
                info!(outcome = %ended, "the worker's run ended");
            }
            outcome
        });
        worker.process.retire();
        drop(worker);
        drop(running);
        self.replenish();
        Execution {
            outcome,
            pid: Some(pid),
        }
    }
}

impl JobWorker for WorkerPool {
    fn runtime(&self) -> Option<Runtime> {
        self.inner.runtime.clone()
    }

    fn run(&self, input: JobInput, cancel: &Cancel, log: &JobLog) -> WorkerOutcome {
        self.execute(input, cancel, log).outcome
    }

    fn load(&self) -> Option<WorkerLoad> {
        Some(WorkerPool::load(self))
    }
}
