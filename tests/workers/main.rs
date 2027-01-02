//! Black-box tests for the job workers: this build's binary, started as
//! `quantforge worker` by a `WorkerPool` in the synthetic mode, whose
//! workloads stand in for a strategy: as a process, or, where the run is
//! told to test the container profile, in a container of its own
//! (`support`). Each limit is run into and named, a
//! crash or a kill fails only its own job, scratch directories are kept
//! apart and removed, every job gets a fresh worker, and a worker sees
//! nothing of the store its server holds, with a SQLite parent and, where
//! `QUANTFORGE_TEST_POSTGRES_URL` names a server, a PostgreSQL one. A
//! backtest run in a worker answers the result files a local run writes,
//! and a server keeps and serves them from either store. What a job writes
//! while it runs reaches its log, within the log's limits however much it
//! writes, and a client follows it from either store.
//!
//! - `support`: the pool, bundles naming a workload, jobs, and reports.
//! - `limits`: CPU time, memory and wall-clock time, crashes, kills and
//!   cancels.
//! - `isolation`: scratch directories, the network, the environment and
//!   descriptors a worker gets, recycling, and the worker command itself.
//! - `hostile`: what a job that means harm tries, and is refused: a way
//!   out of its scratch directory, and the processes around it.
//! - `container`: the container profile itself, where the run tests it:
//!   what each worker's container is, that nothing reaches out of one
//!   whatever runs in it, and that none outlives its worker.
//! - `results`: a backtest in a worker, and the files its rows become.
//! - `own`: a job of a command's own: a pool started for one job without
//!   limits, its last, its log read a page at a time while it runs.
//! - `session`: a strategy session, one worker asked one callback at a
//!   time: what it is handed and answers, and each way it ends.
//! - `logs`: what a job writes to its log, a line too long, and a flood.
//! - `docs`: the threat model, held to the tests it names and to what a
//!   worker started here enforces.
//! - `backends`: jobs through the queue to real workers on each backend.
//! - `correlation`: one job followed through the server's log by its
//!   `job_id`, from its submission to its worker's end, and the pool's
//!   workers as a scrape counts them.
//! - `provenance`: what a job records it ran on, and its rerun, on each
//!   backend, across both, and on a store copied or restored.
//! - `frozen`: the goldens' frozen day through a server on each backend,
//!   from history to a verified rerun, and the same bytes from both.
//! - `artifacts`: what a server answers once its store no longer holds a
//!   segment, a bundle, a result, a provenance or a log as it was recorded,
//!   the same on each backend.
//! - `ingestion`: jobs that start while their candles are written, each
//!   on what its provenance names, its rerun verified, on each backend.
//! - `outages`: a server whose store goes away while one job runs and
//!   another waits, each backend losing it its own way, and nothing left of
//!   its workers or its connections once it stops.

use quantforge::{Candle, Strategy, StrategyContext, StrategyError, TargetPosition};

mod artifacts;
mod backends;
mod container;
mod correlation;
mod docs;
#[path = "../../src/sdk/double.rs"]
mod double;
#[allow(
    dead_code,
    unused_imports,
    reason = "the storage tests use the rest of it"
)]
#[path = "../storage/faults.rs"]
mod faults;
mod frozen;
mod hostile;
mod ingestion;
mod isolation;
mod limits;
mod logs;
mod outages;
mod own;
mod provenance;
mod results;
mod session;
mod support;
