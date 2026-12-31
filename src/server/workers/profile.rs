//! How a pool starts each of its workers, its profile: as a process of the
//! server's own user, the default, which needs nothing the machine does not
//! have; or in a container of its own (`container`), for a server that runs
//! bundles of people it does not know. Either way the worker is the same
//! program, speaks the same frames over three pipes, and puts the same
//! limits and sandbox on itself; a container holds it from outside as well.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::config::{PoolConfig, WorkerLimits, WorkerMode, WorkerProgram};
use super::container::{self, Container, ContainerLimits, ContainerProfile};
use super::frames::{self, ToWorker};
use super::isolation::Posture;
use super::pool::READY_PATIENCE;

/// How a pool starts its workers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WorkerProfile {
    /// Each worker a process of the server's own user, on its machine.
    #[default]
    Process,
    /// Each worker in a container of its own, with no network, a read-only
    /// root and the job's limits on the container.
    Container(ContainerProfile),
}

impl WorkerProfile {
    /// Where a pool of this profile makes its scratch directories, given
    /// `parent`: there, for processes. For containers, there by its path
    /// from the root, since an engine reads a mount's source so and takes
    /// any other for a volume's name; or a refusal, before a worker is
    /// tried, of a profile that could start none.
    pub(super) fn scratch_parent(&self, parent: &Path) -> io::Result<PathBuf> {
        match self {
            Self::Process => Ok(parent.to_path_buf()),
            Self::Container(profile) => {
                let parent = std::path::absolute(parent)?;
                profile.check(&parent)?;
                Ok(parent)
            }
        }
    }

    /// How long a worker may take to start and say it is ready: a
    /// container is made first.
    pub(super) fn patience(&self) -> Duration {
        match self {
            Self::Process => READY_PATIENCE,
            Self::Container(_) => container::READY_PATIENCE,
        }
    }

    /// What holds a worker that says it enforces `own` on itself, under
    /// `limits`: in a process, that and nothing else. In a container each
    /// guard is the container's first, which holds whatever the worker
    /// does, and then the worker's own where that holds too: the memory
    /// limit is the container's control group's, the CPU time a resource
    /// limit its runtime sets, and the network and the files are behind
    /// namespaces of its own. A job without a limit has none in a container
    /// either.
    pub(super) fn posture(&self, own: Posture, limits: &WorkerLimits) -> Posture {
        if matches!(self, Self::Process) {
            return own;
        }
        Posture {
            cpu: match limits.cpu_secs {
                Some(_) => own.cpu.within("rlimit"),
                None => own.cpu,
            },
            memory: match limits.memory_mib {
                Some(_) => own.memory.within("cgroup"),
                None => own.memory,
            },
            network: own.network.within("namespace"),
            files: own.files.within("namespace"),
        }
    }
}

/// `process`, or `container` and what its workers' containers are started
/// with: `container, docker, image quantforge-worker:0.3`.
impl fmt::Display for WorkerProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Process => f.write_str("process"),
            Self::Container(profile) => write!(f, "container, {profile}"),
        }
    }
}

/// One worker's start: the profile that starts it, the program it runs,
/// and the limits on its job that a container holds from outside.
#[derive(Clone, Copy, Debug)]
pub(super) struct Launch<'a> {
    pub(super) profile: &'a WorkerProfile,
    pub(super) program: &'a WorkerProgram,
    pub(super) cpu_secs: Option<u64>,
    pub(super) memory_bytes: Option<u64>,
}

impl<'a> Launch<'a> {
    /// A worker of the pool `config` starts, held to its limits.
    pub(super) fn of(config: &'a PoolConfig) -> Self {
        Self {
            profile: &config.profile,
            program: &config.program,
            cpu_secs: config.limits.cpu_secs,
            memory_bytes: config
                .limits
                .memory_mib
                .map(|mib| mib.saturating_mul(1 << 20)),
        }
    }

    /// A worker of a command's own, which is a process of it and has no
    /// limit.
    pub(super) fn process(program: &'a WorkerProgram) -> Self {
        Self {
            profile: &WorkerProfile::Process,
            program,
            cpu_secs: None,
            memory_bytes: None,
        }
    }

    /// What the worker is told first: this build, what it runs, and the
    /// limits it puts on itself, which a container holds it to as well.
    pub(super) fn setup(&self, mode: &WorkerMode) -> ToWorker {
        ToWorker::Setup {
            build: frames::build(),
            mode: mode.clone(),
            cpu_secs: self.cpu_secs,
            memory_bytes: self.memory_bytes,
        }
    }

    /// The command that starts the worker on `scratch`, and its container
    /// where it has one. A process gets nothing of the server's
    /// environment: only the variables its program names and its scratch
    /// directory as its temporary directory, which is its working directory
    /// too. A container gets the same, by its engine's client.
    pub(super) fn command(&self, scratch: &Path) -> (Command, Option<Container>) {
        match self.profile {
            WorkerProfile::Process => {
                let mut command = Command::new(&self.program.path);
                command
                    .args(&self.program.args)
                    .env_clear()
                    .envs(self.program.env.iter().map(|(name, value)| (name, value)))
                    .current_dir(scratch);
                #[cfg(unix)]
                command.env("TMPDIR", scratch);
                #[cfg(windows)]
                command.env("TMP", scratch).env("TEMP", scratch);
                (command, None)
            }
            WorkerProfile::Container(profile) => {
                let name = container::name();
                let limits = ContainerLimits {
                    cpu_secs: self.cpu_secs,
                    memory_bytes: self.memory_bytes,
                };
                let command = profile.command(&name, self.program, scratch, limits);
                (command, Some(Container::named(profile, name)))
            }
        }
    }

    /// Why the command could not be started, for an operator: a container's
    /// engine that is not there is named.
    pub(super) fn unstarted(&self, error: io::Error) -> io::Error {
        match self.profile {
            WorkerProfile::Process => error,
            WorkerProfile::Container(profile) => container::unstarted(&profile.engine, &error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::workers::isolation::Guard;

    fn container() -> WorkerProfile {
        WorkerProfile::Container(ContainerProfile {
            engine: PathBuf::from("docker"),
            image: "quantforge-worker:0.3".to_string(),
            runtime: None,
        })
    }

    fn held(by: &str) -> Guard {
        Guard::Enforced { by: by.to_string() }
    }

    fn not(why: &str) -> Guard {
        Guard::Unenforced {
            why: why.to_string(),
        }
    }

    #[test]
    fn a_process_is_held_by_what_its_worker_enforces_and_nothing_else() {
        let own = Posture {
            cpu: held("rlimit"),
            memory: held("rlimit"),
            network: held("seccomp"),
            files: not("this kernel has no Landlock"),
        };
        assert_eq!(
            WorkerProfile::Process.posture(own.clone(), &WorkerLimits::default()),
            own
        );
        assert_eq!(WorkerProfile::default().to_string(), "process");
    }

    #[test]
    fn a_container_holds_each_guard_first_and_its_workers_own_is_named_after_it() {
        let own = Posture {
            cpu: held("rlimit"),
            memory: held("rlimit"),
            network: held("seccomp"),
            files: held("landlock"),
        };
        assert_eq!(
            container()
                .posture(own, &WorkerLimits::default())
                .to_string(),
            "cpu rlimit, memory cgroup+rlimit, network namespace+seccomp, files namespace+landlock"
        );
        // A worker that enforces nothing of its own, as on a kernel that
        // has neither mechanism, is held by its container all the same.
        let bare = Posture {
            cpu: not("the kernel refused the limit"),
            memory: not("the kernel refused the limit"),
            network: not("the kernel refused the seccomp filter"),
            files: not("this kernel has no Landlock"),
        };
        assert_eq!(
            container()
                .posture(bare, &WorkerLimits::default())
                .to_string(),
            "cpu rlimit, memory cgroup, network namespace, files namespace"
        );
        assert_eq!(
            container().to_string(),
            "container, docker, image quantforge-worker:0.3"
        );
    }

    #[test]
    fn a_job_without_a_limit_has_none_in_a_container_either() {
        let own = Posture {
            cpu: not("the job has no CPU-time limit"),
            memory: not("the job has no memory limit"),
            network: held("seccomp"),
            files: held("landlock"),
        };
        assert_eq!(
            container().posture(own, &WorkerLimits::NONE).to_string(),
            "cpu none, memory none, network namespace+seccomp, files namespace+landlock"
        );
    }

    #[test]
    fn a_containers_scratch_directories_are_named_from_the_root_and_a_processs_as_given() {
        let given = Path::new("scratch/of-a-server");
        assert_eq!(
            WorkerProfile::Process
                .scratch_parent(given)
                .expect("a parent"),
            given
        );
        // An engine reads a mount's source from the root, and takes any
        // other for a volume's name.
        let mounted = container().scratch_parent(given).expect("a parent");
        assert!(mounted.is_absolute(), "{}", mounted.display());
        assert!(mounted.ends_with(given), "{}", mounted.display());
        assert_eq!(
            mounted,
            std::env::current_dir().expect("a directory").join(given)
        );
        // What a mount could not name is refused as it was.
        if cfg!(not(windows)) {
            let refused = container()
                .scratch_parent(Path::new("a:b"))
                .expect_err("no mount's source");
            assert_eq!(refused.kind(), io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn a_container_is_given_longer_to_start_than_a_process() {
        assert!(container().patience() > WorkerProfile::Process.patience());
    }
}
