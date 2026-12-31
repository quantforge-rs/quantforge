//! Workers: one process per job, started from this binary, that runs the
//! job it is handed and nothing else. A server keeps a pool of them started
//! ahead of its jobs, hands each job to one over the worker's standard
//! input, reads how the job ended from its standard output, and kills the
//! worker once the job is over, so that no job ever runs where another
//! did. A worker gets a scratch directory of its own, its working and
//! temporary directory, which is removed once it stops, and an environment
//! with nothing of the server's in it: no store, no database URL or
//! credentials, and no descriptor but its three pipes. The server reads
//! everything a job runs on and writes how it ended. A command that runs
//! one job of its own, as a local backtest of a Python strategy does,
//! starts a pool of one worker in a server's place, with no limit on the
//! job, runs the job as the pool's last ([`WorkerPool::execute_last`]), and
//! follows what it says a page at a time
//! ([`JobLog::page`](crate::server::JobLog::page)). A command whose own
//! engine drives a strategy, as a dry run of a Python strategy does, starts
//! one worker for the strategy alone ([`StrategyWorker`]) and asks it one
//! callback at a time ([`StrategySession`]): the engine, the store and the
//! exchange stay with the command, and the worker is handed each bar and
//! says what the strategy decided.
//!
//! The limits are per job: the CPU time and memory a worker puts on itself
//! as it starts, and the wall-clock time the server allows before it kills
//! the worker. What a worker enforces depends on its operating system, and
//! it reports what it did as a [`Posture`]:
//!
//! | Guard | Linux | macOS | Windows |
//! | --- | --- | --- | --- |
//! | CPU time | `RLIMIT_CPU` | `RLIMIT_CPU` | none |
//! | memory | `RLIMIT_AS` | none | none |
//! | network | seccomp refuses every socket | none | none |
//! | processes and signals | the same filter refuses a process of the job's own, and a signal or a limit for any other | none | none |
//! | files | Landlock leaves only the scratch directory, where the kernel has it | none | none |
//! | wall clock | the server kills the worker | the server kills the worker | the server kills the worker |
//!
//! `docs/worker-isolation.md` says what each guard covers and what none
//! does yet, and `docs/security/remote-execution.md` who a worker is
//! defended against.
//!
//! How a pool starts its workers is its [`WorkerProfile`]. A process, the
//! default, is held by what the table says and nothing else. In the
//! container profile ([`ContainerProfile`]) each worker runs in a
//! container of its own, started through a container engine's command
//! line: the same worker, with the same guards of its own, behind a
//! network namespace with no interface but a loopback, a read-only root
//! with the scratch directory as the one place to write, and the job's
//! memory and CPU time as limits of the container, whatever the worker
//! enforces and on every system the engine runs on. A pool's [`Posture`]
//! names the container's mechanism for each guard first.
//!
//! A backtest that ran to its end sends its server its summary and the
//! rows of its trades and its equity curve, never files: the server checks
//! every row as it reads it, and writes the result files itself. A job's
//! code runs in its worker's process and can write its frames, so nothing
//! a worker says is taken on trust: what it sends is held to its job, and
//! a frame no worker of its kind sends ends the job. While a
//! job runs, its worker sends each line the job writes to its log and how
//! many bars it has run; the server keeps the newest lines within the
//! log's limits, and never holds more than a few of a worker's frames at
//! once, so a job that writes without end fills no memory of the server's.
//!
//! A worker is this binary, as `quantforge worker`, which runs no Python:
//! it offers no runtime, or runs the tests' synthetic workloads. Python
//! bundles run in workers that are the Python interpreter of the
//! environment the server was given, running the worker of the
//! `quantforge_py` installed there ([`WorkerProgram::python`]): the same
//! frames, limits and sandbox, compiled into that package, with the job
//! run by its own [`WorkerRuntime`]. `docs/python-worker.md` says how.
//!
//! - `pool`: the workers a server keeps, and a job's run on one.
//! - `config`: what a pool starts with, and what a run answers.
//! - `profile`: how a pool starts each worker, as a process or in a
//!   container, and what holds it then.
//! - `container`: a worker in a container of its own, by its engine.
//! - `job`: one job's run on a worker.
//! - `process`: a worker's process, and why it stopped.
//! - `frames`: what a server and a worker say to each other.
//! - `scratch`: the scratch directories.
//! - `child`: the worker's side.
//! - `runtime`: what a worker runs its job in, or its session.
//! - `session`: a strategy that answers from a worker, one callback at a
//!   time, as its host drives it.
//! - `backtest`: the engine's run over a job's candles, in the worker.
//! - `report`: what a job says to its server while it runs.
//! - `isolation`: the limits and sandbox a worker puts on itself.
//! - `synthetic`: workloads the tests run in place of a strategy.

mod backtest;
mod child;
mod config;
mod container;
mod frames;
mod isolation;
mod job;
mod pool;
mod process;
mod profile;
mod report;
mod runtime;
mod scratch;
mod session;
mod synthetic;

pub use child::{WorkerError, run_worker, run_worker_with};
pub use config::{Execution, PoolConfig, RunningWorker, WorkerLimits, WorkerMode, WorkerProgram};
pub use container::{CONTAINER_SCRATCH, ContainerProfile, DEFAULT_WORKER_ENGINE};
pub use isolation::{Guard, Posture, protect_server, sandbox_exists};
pub use pool::WorkerPool;
pub use profile::WorkerProfile;
pub use report::Reporter;
pub use runtime::{
    JobEnd, Prepared, WorkerJob, WorkerRuntime, WorkerSession, run_backtest, run_session,
};
pub use session::{SessionLine, SessionLines, StrategySession, StrategyWorker};

/// The command that makes this binary a worker: `quantforge worker`.
pub const WORKER_COMMAND: &str = "worker";

/// The module of `quantforge_py` a Python interpreter runs as a worker:
/// `python -m quantforge_py._worker`.
pub const PYTHON_WORKER_MODULE: &str = "quantforge_py._worker";

/// The packages a Python bundle may import beside the standard library and
/// `quantforge_py`, by the names a manifest's `deps` gives them: a server
/// offers those its environment holds, each at the version it holds.
pub const JOB_PACKAGES: [&str; 2] = ["numpy", "pandas"];

/// The CPU time a job may use unless the server says otherwise: 10 minutes.
pub const DEFAULT_JOB_CPU_SECS: u64 = 600;

/// The memory a job may use unless the server says otherwise, in MiB of
/// address space: 4 GiB.
pub const DEFAULT_JOB_MEMORY_MIB: u64 = 4096;

/// How long a job may run unless the server says otherwise: 30 minutes.
pub const DEFAULT_JOB_WALL_SECS: u64 = 1800;
