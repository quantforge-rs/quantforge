//! A worker in a container of its own: the container profile, for a server
//! that runs bundles of people it does not know. The server starts each
//! worker through a container engine's command line, `docker run` or
//! `podman run`, which take the same arguments, and speaks to it over the
//! engine's client as it speaks to a process: three pipes, the same frames.
//! The worker inside is the worker of the process profile, which puts its
//! own limits and sandbox on itself as ever; the container holds it from
//! outside, before a line of it runs, and whatever it does:
//!
//! - no network: a network namespace with a loopback of its own and no
//!   other interface;
//! - a read-only root, the image's, and one directory to write: the
//!   worker's scratch directory, mounted at [`CONTAINER_SCRATCH`];
//! - the job's memory as a limit on the container, with no swap beyond it,
//!   and its CPU time as a resource limit the runtime sets;
//! - no capability, no way to gain one, at most [`PIDS`] processes and
//!   threads, and no process of the machine's in sight.
//!
//! An engine's client that is killed leaves its container running, so a
//! worker is stopped by its container's name, and the client after it. A
//! container is removed by its engine as it stops.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use tracing::warn;
use uuid::Uuid;

use super::config::WorkerProgram;
use super::process::{ALLOCATION_FAILED, Stop};

/// Where a worker's scratch directory is mounted in its container: its
/// working directory and its temporary directory there.
pub const CONTAINER_SCRATCH: &str = "/scratch";

/// The engine a container profile starts its workers with, unless it is
/// told another.
pub const DEFAULT_WORKER_ENGINE: &str = "docker";

/// The most processes and threads a worker's container holds at once, its
/// own first process among them.
pub(super) const PIDS: u32 = 512;

/// How long a worker in a container may take to start and say it is ready.
pub(super) const READY_PATIENCE: Duration = Duration::from_secs(30);

/// How long the engine may take to stop or remove a container.
const ENGINE_PATIENCE: Duration = Duration::from_secs(10);

/// What every container of a worker is named by, before a name of its own.
const NAME_PREFIX: &str = "quantforge-worker-";

/// The most an engine's client is given as a number: what it reads as one.
const MOST: u64 = i64::MAX as u64;

/// The container profile: the engine that starts each worker's container,
/// the image it starts, and the runtime that runs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerProfile {
    /// The engine's command line: `docker`, `podman`, or a path to one.
    pub engine: PathBuf,
    /// The image every worker runs in. It holds what the workers run: this
    /// build's `quantforge` for workers that run no bundle, and for Python
    /// bundles an interpreter with `quantforge-py` of this build.
    pub image: String,
    /// The OCI runtime the engine runs the containers with, such as
    /// `runsc`, gVisor's; `None` for the engine's own.
    pub runtime: Option<String>,
}

impl ContainerProfile {
    /// Refuses what no engine could be handed: an image or a runtime that
    /// is empty, holds a space, or would be read as an option, and a
    /// scratch directory a mount cannot name.
    pub(super) fn check(&self, scratch_parent: &Path) -> io::Result<()> {
        let named = |what: &str, value: &str| {
            if value.is_empty() || value.starts_with('-') || value.contains(char::is_whitespace) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{value:?} is no {what} a container engine could be given"),
                ));
            }
            Ok(())
        };
        named("image", &self.image)?;
        if let Some(runtime) = &self.runtime {
            named("runtime", runtime)?;
        }
        // A mount is written as source:target, so a `:` in the source would
        // be read as the end of it. Windows writes a drive with one, which
        // an engine there reads as such.
        if cfg!(not(windows)) && scratch_parent.to_string_lossy().contains(':') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "the scratch directories would be in {}, whose `:` a container's mount \
                     cannot name: give the server a temporary directory without one",
                    scratch_parent.display()
                ),
            ));
        }
        Ok(())
    }

    /// The engine's client for one worker, not yet started: the container
    /// `name`, running `program` on the scratch directory `scratch`, held
    /// to `limits`.
    pub(super) fn command(
        &self,
        name: &str,
        program: &WorkerProgram,
        scratch: &Path,
        limits: ContainerLimits,
    ) -> Command {
        let mut command = engine(&self.engine);
        command.args(self.arguments(name, program, scratch, limits, user()));
        command
    }

    /// What the engine is asked: one container, removed as it stops, its
    /// input kept open, with an init as its first process, so that the
    /// worker is stopped by a signal as any process is, and nothing pulled.
    fn arguments(
        &self,
        name: &str,
        program: &WorkerProgram,
        scratch: &Path,
        limits: ContainerLimits,
        user: Option<String>,
    ) -> Vec<OsString> {
        let mut arguments: Vec<OsString> = [
            "run",
            "--rm",
            "--interactive",
            "--init",
            "--pull=never",
            "--network=none",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--log-driver=none",
        ]
        .map(OsString::from)
        .to_vec();
        let mut flag = |name: &str, value: &OsStr| {
            let mut flag = OsString::from(format!("--{name}="));
            flag.push(value);
            arguments.push(flag);
        };
        flag("name", OsStr::new(name));
        flag("pids-limit", OsStr::new(&PIDS.to_string()));
        if let Some(bytes) = limits.memory_bytes {
            let bytes = bytes.min(MOST).to_string();
            flag("memory", OsStr::new(&bytes));
            // The same again as memory and swap together: no swap.
            flag("memory-swap", OsStr::new(&bytes));
        }
        if let Some(secs) = limits.cpu_secs {
            // As the worker limits itself: stopped at `secs`, and killed a
            // second of CPU time later where it would not stop.
            let (soft, hard) = (secs.min(MOST), secs.saturating_add(1).min(MOST));
            flag("ulimit", OsStr::new(&format!("cpu={soft}:{hard}")));
        }
        if let Some(user) = user {
            flag("user", OsStr::new(&user));
        }
        if let Some(runtime) = &self.runtime {
            flag("runtime", OsStr::new(runtime));
        }
        // `Z`: on a system with SELinux the directory is labelled for this
        // container alone; elsewhere it says nothing.
        let mut mount = scratch.as_os_str().to_os_string();
        mount.push(format!(":{CONTAINER_SCRATCH}:Z"));
        flag("volume", &mount);
        flag("workdir", OsStr::new(CONTAINER_SCRATCH));
        flag("env", OsStr::new(&format!("TMPDIR={CONTAINER_SCRATCH}")));
        for (variable, value) in &program.env {
            let mut pair = variable.clone();
            pair.push("=");
            pair.push(value);
            flag("env", &pair);
        }
        flag("entrypoint", program.path.as_os_str());
        arguments.push(OsString::from(&self.image));
        arguments.extend(program.args.iter().cloned());
        arguments
    }
}

/// `docker, image quantforge-worker:0.3`, with the runtime before the image
/// where one is named.
impl fmt::Display for ContainerProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.engine.display())?;
        if let Some(runtime) = &self.runtime {
            write!(f, ", runtime {runtime}")?;
        }
        write!(f, ", image {}", self.image)
    }
}

/// What a container holds its worker to, of the limits on its job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ContainerLimits {
    /// The CPU time a job may use, in seconds.
    pub(super) cpu_secs: Option<u64>,
    /// The memory a job may use, in bytes.
    pub(super) memory_bytes: Option<u64>,
}

/// A name for one worker's container, which no other has.
pub(super) fn name() -> String {
    format!("{NAME_PREFIX}{}", Uuid::new_v4().simple())
}

/// The server's own user and group, as the engine takes them: the worker
/// runs as the user that owns its scratch directory, so that whatever it
/// leaves there is the server's to remove. An engine on Windows runs the
/// image's own user.
fn user() -> Option<String> {
    #[cfg(unix)]
    {
        let (user, group) = (rustix::process::getuid(), rustix::process::getgid());
        Some(format!("{}:{}", user.as_raw(), group.as_raw()))
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// The engine's client, with the server's environment but for its own
/// settings: the client finds its engine by variables of its own, and no
/// `QF_*` variable, a store's URL or a token among them, leaves the server.
/// Nothing of the client's environment reaches a container.
fn engine(program: &Path) -> Command {
    let mut command = Command::new(program);
    for (variable, _) in std::env::vars_os() {
        if variable.to_string_lossy().starts_with("QF_") {
            command.env_remove(variable);
        }
    }
    command
}

/// Why an engine that could not be started could not, for an operator.
pub(super) fn unstarted(engine: &Path, error: &io::Error) -> io::Error {
    io::Error::new(
        error.kind(),
        format!(
            "the container engine {} could not be started ({error}): install it, or name \
             another with --worker-engine",
            engine.display()
        ),
    )
}

/// One worker's container, by the engine that runs it and its name.
#[derive(Debug)]
pub(super) struct Container {
    engine: PathBuf,
    name: String,
}

impl Container {
    pub(super) fn named(profile: &ContainerProfile, name: String) -> Self {
        Self {
            engine: profile.engine.clone(),
            name,
        }
    }

    /// Kills every process in the container, which its engine then
    /// removes, and says whether it is stopped: one that has gone already
    /// is. One the engine would not kill is its caller's to remove.
    pub(super) fn kill(&self) -> bool {
        self.ask("kill", &[])
    }

    /// Removes the container, in whatever state: one whose client was
    /// stopped while it started may never have run, and one the engine
    /// would not kill still runs.
    pub(super) fn remove(&self) {
        self.ask("rm", &["--force"]);
    }

    /// Asks the engine to `verb` the container, waits for it within
    /// [`ENGINE_PATIENCE`], and says whether the container is stopped. One
    /// that is not there any more is what the caller wanted; anything else
    /// is said, with the name an operator removes it by.
    fn ask(&self, verb: &str, options: &[&str]) -> bool {
        let failure = match self.asked(verb, options) {
            Ok(()) => return true,
            Err(failure) => failure,
        };
        let gone = failure.to_ascii_lowercase();
        if gone.contains("no such container") || gone.contains("is not running") {
            return true;
        }
        warn!(
            container = self.name,
            engine = %self.engine.display(),
            failure = failure.trim(),
            "a worker's container could not be stopped: `{} rm --force {}` removes it",
            self.engine.display(),
            self.name
        );
        false
    }

    fn asked(&self, verb: &str, options: &[&str]) -> Result<(), String> {
        let mut child = engine(&self.engine)
            .arg(verb)
            .args(options)
            .arg(&self.name)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| error.to_string())?;
        let deadline = Instant::now() + ENGINE_PATIENCE;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "the engine did not answer within {} s",
                        ENGINE_PATIENCE.as_secs()
                    ));
                }
                Err(error) => return Err(error.to_string()),
            }
        };
        if status.success() {
            return Ok(());
        }
        // It has ended: what it wrote is all there is to read.
        let mut said = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = stderr.read_to_string(&mut said);
        }
        Err(format!("{status}: {said}"))
    }
}

/// The signals a worker in a container is stopped by, as Linux numbers
/// them, whatever system the server runs on: the container is Linux's.
const XCPU: i32 = 24;
const ABORT: i32 = 6;
const SIGNALS: [(i32, &str); 9] = [
    (9, " (SIGKILL)"),
    (11, " (SIGSEGV)"),
    (7, " (SIGBUS)"),
    (4, " (SIGILL)"),
    (8, " (SIGFPE)"),
    (ABORT, " (SIGABRT)"),
    (15, " (SIGTERM)"),
    (31, " (SIGSYS)"),
    (25, " (SIGXFSZ)"),
];

/// Why a worker in a container stopped, from the status its engine's
/// client exited with: a container whose process was stopped by the signal
/// `n` ends with the status `128 + n`, which is read back as that signal.
/// `None` for any other status, which says as much as a process's own. A
/// worker that exits with such a status itself reads as stopped by the
/// signal: a job that says it was stopped is believed no further than one
/// that sends itself the signal.
pub(super) fn stopped(code: Option<i32>, said: &str) -> Option<Stop> {
    let signal = code.filter(|code| (129..=192).contains(code))? - 128;
    Some(match signal {
        XCPU => Stop::Cpu,
        ABORT if said.contains(ALLOCATION_FAILED) => Stop::Memory,
        signal => {
            let name = SIGNALS
                .iter()
                .find_map(|(known, name)| (*known == signal).then_some(*name))
                .unwrap_or("");
            Stop::Crash(format!("it was stopped by signal {signal}{name}"))
        }
    })
}

#[cfg(test)]
mod tests;
