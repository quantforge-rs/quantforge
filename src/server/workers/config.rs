//! What a pool is started with, and what a job's run on it answers: the
//! program its workers run, the limits on each job, what the workers run,
//! and each run's outcome.

use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::profile::WorkerProfile;
use super::{
    DEFAULT_JOB_CPU_SECS, DEFAULT_JOB_MEMORY_MIB, DEFAULT_JOB_WALL_SECS, JOB_PACKAGES,
    PYTHON_WORKER_MODULE, WORKER_COMMAND,
};
use crate::protocol::bundle::Runtime;
use crate::protocol::{ErrorBody, ErrorCode, Limit};
use crate::server::jobs::WorkerOutcome;

/// What a Python worker's interpreter is started with, before the module it
/// runs: UTF-8 mode, so that a bundle reads its files alike on every
/// machine; Python's traceback on a crash, which ends up in what the server
/// keeps of the worker's standard error; no bytecode written; and neither
/// the user's site-packages nor the working directory on its path.
const PYTHON_FLAGS: [&str; 7] = ["-X", "utf8", "-X", "faulthandler", "-B", "-s", "-P"];

/// The variables a Python worker gets beside its temporary directory: a
/// `str` hashes the same on every run, so that a set of them is gone
/// through in the same order, and NumPy's linear algebra runs on the job's
/// own thread, so that it starts no thread before the worker's sandbox and
/// adds up a sum in one order whatever the machine.
const PYTHON_VARIABLES: [(&str, &str); 4] = [
    ("PYTHONHASHSEED", "0"),
    ("OPENBLAS_NUM_THREADS", "1"),
    ("OMP_NUM_THREADS", "1"),
    ("MKL_NUM_THREADS", "1"),
];

/// The name a container's image has this binary under, on its path.
const IMAGE_BINARY: &str = "quantforge";

/// The program a worker runs: this binary, as `quantforge worker`, or a
/// Python interpreter running the worker of the `quantforge_py` installed
/// beside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerProgram {
    /// The executable.
    pub path: PathBuf,
    /// Its arguments, which make it a worker.
    pub args: Vec<OsString>,
    /// The variables it is started with, beside its temporary directory,
    /// which every worker gets: its environment holds nothing else.
    pub env: Vec<(OsString, OsString)>,
}

impl WorkerProgram {
    /// This process's own binary, as `quantforge worker`.
    pub fn this_binary() -> io::Result<Self> {
        Ok(Self {
            path: std::env::current_exe()?,
            args: vec![OsString::from(WORKER_COMMAND)],
            env: Vec::new(),
        })
    }

    /// The Python interpreter `python`, running the worker of the
    /// `quantforge_py` installed in its environment: `python -m
    /// quantforge_py._worker`, with the flags and variables that make a job
    /// run alike on every machine. The path is made absolute, never
    /// resolved: a virtualenv's interpreter is a link that finds its
    /// environment by where the link is.
    pub fn python(python: &Path) -> io::Result<Self> {
        let mut program = Self::python_in_image(python);
        program.path = std::path::absolute(python)?;
        program.env.extend(system_root());
        Ok(program)
    }

    /// The Python interpreter at `python` in a container's image, running
    /// the worker of the `quantforge_py` installed there, with the same
    /// flags and variables. The path is the image's, and is taken as it is
    /// written: nothing on this machine is looked at.
    pub fn python_in_image(python: &Path) -> Self {
        let mut args: Vec<OsString> = PYTHON_FLAGS.iter().map(OsString::from).collect();
        args.extend(["-m", PYTHON_WORKER_MODULE].map(OsString::from));
        let env = PYTHON_VARIABLES
            .iter()
            .map(|(name, value)| (OsString::from(name), OsString::from(value)))
            .collect();
        Self {
            path: python.to_path_buf(),
            args,
            env,
        }
    }

    /// The `quantforge` of a container's image, as `quantforge worker`:
    /// found on the image's own path.
    pub fn binary_in_image() -> Self {
        Self {
            path: PathBuf::from(IMAGE_BINARY),
            args: vec![OsString::from(WORKER_COMMAND)],
            env: Vec::new(),
        }
    }
}

/// On Windows, where its own libraries, which Python loads, find
/// themselves: the server's `SYSTEMROOT`, passed on. Nothing elsewhere.
fn system_root() -> Option<(OsString, OsString)> {
    #[cfg(windows)]
    {
        std::env::var_os("SYSTEMROOT").map(|root| (OsString::from("SYSTEMROOT"), root))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// The limits on each job: its CPU time, its memory, and its wall-clock
/// time, each `None` where the job has no such limit. A server limits all
/// three; a command that runs one job of its own limits none
/// ([`WorkerLimits::NONE`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkerLimits {
    /// The CPU time a job may use, in seconds.
    pub cpu_secs: Option<u64>,
    /// The memory a job may use, in MiB of address space.
    pub memory_mib: Option<u64>,
    /// How long a job may run, in seconds, before it is stopped.
    pub wall_secs: Option<u64>,
}

impl WorkerLimits {
    /// No limit: a job runs until it ends or is cancelled, within whatever
    /// its process was started under.
    pub const NONE: Self = Self {
        cpu_secs: None,
        memory_mib: None,
        wall_secs: None,
    };

    /// Why a job whose CPU time ran out failed: within its own limit, which
    /// the failure names, or, for a job that has none, within one its
    /// process was started under, such as its user's.
    pub(super) fn out_of_cpu(&self) -> ErrorBody {
        let message = match self.cpu_secs {
            Some(secs) => {
                format!("the job used the {secs} s of CPU time it may use, and was stopped")
            }
            None => "the job used all the CPU time its process may use, and was stopped".into(),
        };
        stopped_at(Limit::JOB_CPU_SECS, self.cpu_secs, message)
    }

    /// Why a job that could not have the memory it asked for failed, as
    /// [`WorkerLimits::out_of_cpu`] words its CPU time.
    pub(super) fn out_of_memory(&self) -> ErrorBody {
        let message = match self.memory_mib {
            Some(mib) => format!(
                "the job needed more than the {mib} MiB of memory it may use, and was stopped"
            ),
            None => "the job needed more memory than its process may use, and was stopped".into(),
        };
        stopped_at(Limit::JOB_MEMORY_MIB, self.memory_mib, message)
    }

    /// Why a job that ran for the `secs` of wall-clock time it may run
    /// failed.
    pub(super) fn out_of_time(secs: u64) -> ErrorBody {
        let message =
            format!("the job ran for the {secs} s of wall-clock time it may run, and was stopped");
        stopped_at(Limit::JOB_WALL_SECS, Some(secs), message)
    }
}

/// A job's failure at the limit `name`, which it names with `value` where
/// the server set one: the request's fault, since the same job fails the
/// same way again.
fn stopped_at(name: &str, value: Option<u64>, message: String) -> ErrorBody {
    ErrorBody {
        code: ErrorCode::InvalidRequest,
        message,
        supported: None,
        limit: value.map(|value| Limit::new(name, value)),
    }
}

/// A server's limits, unless it is told otherwise.
impl Default for WorkerLimits {
    fn default() -> Self {
        Self {
            cpu_secs: Some(DEFAULT_JOB_CPU_SECS),
            memory_mib: Some(DEFAULT_JOB_MEMORY_MIB),
            wall_secs: Some(DEFAULT_JOB_WALL_SECS),
        }
    }
}

/// `cpu 600 s, memory 4096 MiB, wall clock 1800 s`, with `none` for a limit
/// the job does not have.
impl fmt::Display for WorkerLimits {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let limit = |limit: Option<u64>, unit: &str| match limit {
            Some(limit) => format!("{limit} {unit}"),
            None => "none".to_string(),
        };
        write!(
            f,
            "cpu {}, memory {}, wall clock {}",
            limit(self.cpu_secs, "s"),
            limit(self.memory_mib, "MiB"),
            limit(self.wall_secs, "s")
        )
    }
}

/// What a server's workers run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkerMode {
    /// Nothing yet: the workers offer no runtime, so the server fails each
    /// job as it starts and never hands one over.
    NoRuntime,
    /// The synthetic workloads the tests try a worker's isolation and a
    /// job's results with, offering `runtime` so that the tests' bundles
    /// are admitted.
    /// `serve run` never starts its workers in this mode.
    Synthetic {
        /// The runtime the workers say they offer.
        runtime: Runtime,
    },
    /// Python bundles, run by workers that are a Python interpreter with
    /// `quantforge_py` installed ([`WorkerProgram::python`]). Each offers
    /// its own Python and engine, and those of `packages` its environment
    /// holds, at the version it holds: a bundle may import those and no
    /// other. This binary runs no Python, and offers no runtime in this
    /// mode.
    Python {
        /// The packages a bundle may import, by the names a manifest's
        /// `deps` gives them.
        packages: Vec<String>,
    },
}

impl WorkerMode {
    /// Python bundles, with the packages this build lets a bundle import,
    /// [`JOB_PACKAGES`].
    pub fn python() -> Self {
        Self::Python {
            packages: JOB_PACKAGES.map(String::from).to_vec(),
        }
    }

    /// The runtime this binary offers in this mode, as a worker.
    pub(super) fn runtime(&self) -> Option<Runtime> {
        match self {
            Self::NoRuntime | Self::Python { .. } => None,
            Self::Synthetic { runtime } => Some(runtime.clone()),
        }
    }
}

/// How a pool starts.
#[derive(Clone, Debug)]
pub struct PoolConfig {
    /// What its workers run.
    pub program: WorkerProgram,
    /// How each worker is started: a process, or a container of its own.
    pub profile: WorkerProfile,
    /// How many workers it keeps, as many as the server runs jobs at once;
    /// at least 1.
    pub size: usize,
    /// The limits on each job.
    pub limits: WorkerLimits,
    /// What its workers run.
    pub mode: WorkerMode,
    /// Where it makes its own scratch directory, which holds its workers':
    /// the system's temporary directory, say.
    pub scratch_parent: PathBuf,
}

/// A job's run on a worker.
#[derive(Debug)]
pub struct Execution {
    /// How it ended: a succeeded run with the result files it produced.
    pub outcome: WorkerOutcome,
    /// The process of the worker that ran it, if one did.
    pub pid: Option<u32>,
}

/// A job running on a worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningWorker {
    /// The job.
    pub job_id: String,
    /// The worker's process.
    pub pid: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_python_worker_runs_the_packages_worker_module_with_flags_and_variables_of_its_own() {
        let program = WorkerProgram::python(Path::new("venv/bin/python")).expect("a program");
        // Made absolute, and never resolved: a virtualenv's interpreter is a
        // link that finds its environment by where the link is.
        assert!(program.path.is_absolute());
        assert!(program.path.ends_with("venv/bin/python"));
        let args: Vec<&str> = program
            .args
            .iter()
            .map(|arg| arg.to_str().expect("text"))
            .collect();
        assert_eq!(
            args,
            [
                "-X",
                "utf8",
                "-X",
                "faulthandler",
                "-B",
                "-s",
                "-P",
                "-m",
                "quantforge_py._worker"
            ]
        );
        let env: Vec<(&str, &str)> = program
            .env
            .iter()
            .map(|(name, value)| (name.to_str().expect("text"), value.to_str().expect("text")))
            .filter(|(name, _)| *name != "SYSTEMROOT")
            .collect();
        assert_eq!(
            env,
            [
                ("PYTHONHASHSEED", "0"),
                ("OPENBLAS_NUM_THREADS", "1"),
                ("OMP_NUM_THREADS", "1"),
                ("MKL_NUM_THREADS", "1"),
            ]
        );
        assert_eq!(
            program.env.len(),
            if cfg!(windows) { 5 } else { 4 },
            "SYSTEMROOT on Windows alone"
        );
        // This binary's own worker gets nothing beside its scratch directory.
        assert!(
            WorkerProgram::this_binary()
                .expect("a program")
                .env
                .is_empty()
        );
    }

    #[test]
    fn limits_are_shown_each_with_its_unit_and_one_a_job_does_not_have_as_none() {
        assert_eq!(
            WorkerLimits::default().to_string(),
            "cpu 600 s, memory 4096 MiB, wall clock 1800 s"
        );
        assert_eq!(
            WorkerLimits::NONE.to_string(),
            "cpu none, memory none, wall clock none"
        );
        let cpu_only = WorkerLimits {
            cpu_secs: Some(2),
            ..WorkerLimits::NONE
        };
        assert_eq!(
            cpu_only.to_string(),
            "cpu 2 s, memory none, wall clock none"
        );
    }

    #[test]
    fn the_python_mode_names_the_packages_a_bundle_may_import_and_this_binary_offers_it_nothing() {
        let mode = WorkerMode::python();
        assert_eq!(
            serde_json::to_string(&mode).expect("json"),
            r#"{"kind":"python","packages":["numpy","pandas"]}"#
        );
        assert_eq!(mode.runtime(), None);
        assert_eq!(
            serde_json::from_str::<WorkerMode>(r#"{"kind":"no_runtime"}"#).expect("a mode"),
            WorkerMode::NoRuntime
        );
    }
}
