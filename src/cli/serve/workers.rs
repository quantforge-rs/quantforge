//! `serve run`'s job workers: what runs each job's bundle (`--job-python`),
//! and how each worker is started (`--worker-profile`). The default
//! profile, `process`, starts a worker as a process of the server's own
//! user, and needs nothing the machine does not have. `container` starts
//! each in a container of its own, of `--worker-image`, through the engine
//! `--worker-engine` names, `docker` unless told otherwise, on the runtime
//! `--worker-runtime` names where one is given: no network, a read-only
//! root, and the job's limits on the container
//! (`docs/server-deployment.md`).
//!
//! In the container profile `--job-python` names the interpreter in the
//! image, and nothing on this machine. Every setting is checked before the
//! store is opened: one that belongs to the other profile is refused, never
//! ignored, so that a server meant to run its jobs in containers cannot
//! quietly run them as processes.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::builder::NonEmptyStringValueParser;
use clap::{Args, ValueEnum};
use quantforge::server::{
    ContainerProfile, DEFAULT_WORKER_ENGINE, WorkerMode, WorkerProfile, WorkerProgram,
};

/// Help section for what runs each job.
const JOB_RUNTIME_HEADING: &str = "Job runtime";

/// Help section for how each job's worker is started.
const JOB_WORKERS_HEADING: &str = "Job workers";

/// `--worker-profile`'s values: a process of the server's own user, or a
/// container of its own. Neither has a help text of its own, which would
/// have `--help` list them apart and every other setting at length.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub(crate) enum Profile {
    #[default]
    #[value(name = "process")]
    Process,
    #[value(name = "container")]
    Container,
}

/// `--job-python`, `--worker-profile`, `--worker-image`, `--worker-engine`
/// and `--worker-runtime`.
#[derive(Args, Debug)]
pub(crate) struct WorkerArgs {
    /// Python interpreter that runs each job's bundle, with quantforge-py installed beside it; omitted, jobs fail as they start
    #[arg(
        long,
        env = "QF_JOB_PYTHON",
        help_heading = JOB_RUNTIME_HEADING,
        value_name = "PATH"
    )]
    job_python: Option<PathBuf>,

    /// How each job's worker is started: a process of the server's user, or a container of its own with no network and a read-only root
    #[arg(
        long,
        env = "QF_WORKER_PROFILE",
        help_heading = JOB_WORKERS_HEADING,
        value_name = "PROFILE",
        value_enum,
        default_value_t = Profile::Process
    )]
    worker_profile: Profile,

    /// Image the container profile runs each worker in, which holds this build's quantforge and, for bundles, quantforge-py; never pulled
    #[arg(
        long,
        env = "QF_WORKER_IMAGE",
        help_heading = JOB_WORKERS_HEADING,
        value_name = "IMAGE",
        value_parser = NonEmptyStringValueParser::new()
    )]
    worker_image: Option<String>,

    /// Container engine the container profile starts workers with, by name or path; omitted, docker
    #[arg(
        long,
        env = "QF_WORKER_ENGINE",
        help_heading = JOB_WORKERS_HEADING,
        value_name = "PROGRAM"
    )]
    worker_engine: Option<PathBuf>,

    /// OCI runtime the engine runs the workers' containers with, such as runsc; omitted, the engine's own
    #[arg(
        long,
        env = "QF_WORKER_RUNTIME",
        help_heading = JOB_WORKERS_HEADING,
        value_name = "NAME",
        value_parser = NonEmptyStringValueParser::new()
    )]
    worker_runtime: Option<String>,
}

/// What a server's pool of workers is started with.
#[derive(Debug)]
pub(crate) struct WorkerPlan {
    /// What each worker runs.
    pub(crate) program: WorkerProgram,
    /// What the workers run jobs on.
    pub(crate) mode: WorkerMode,
    /// How each worker is started.
    pub(crate) profile: WorkerProfile,
}

impl WorkerArgs {
    /// The program, the mode and the profile of the server's workers, or
    /// why the settings name none: an interpreter that is no file, a
    /// setting of the container profile given to the process profile, a
    /// container profile without its image, or an image, a runtime or an
    /// interpreter in the image that no engine could be handed. Nothing is
    /// started and nothing asked.
    pub(crate) fn plan(&self) -> Result<WorkerPlan> {
        let profile = self.profile()?;
        let (program, mode) = match (&self.job_python, &profile) {
            (Some(python), WorkerProfile::Process) => {
                if !python.is_file() {
                    bail!(
                        "the Python interpreter for jobs, {}, is not a file: set --job-python \
                         or QF_JOB_PYTHON to the interpreter of the environment jobs run in, \
                         such as a virtualenv's bin/python",
                        python.display()
                    );
                }
                let program = WorkerProgram::python(python).with_context(|| {
                    format!("failed to find the Python interpreter {}", python.display())
                })?;
                (program, WorkerMode::python())
            }
            (Some(python), WorkerProfile::Container(_)) => {
                if !in_image(python) {
                    bail!(
                        "the Python interpreter for jobs, {}, is no absolute path: with \
                         --worker-profile container, --job-python and QF_JOB_PYTHON name the \
                         interpreter in the image, such as /opt/venv/bin/python",
                        python.display()
                    );
                }
                (WorkerProgram::python_in_image(python), WorkerMode::python())
            }
            (None, WorkerProfile::Process) => (
                WorkerProgram::this_binary()
                    .context("failed to find this binary to start the job workers from")?,
                WorkerMode::NoRuntime,
            ),
            (None, WorkerProfile::Container(_)) => {
                (WorkerProgram::binary_in_image(), WorkerMode::NoRuntime)
            }
        };
        Ok(WorkerPlan {
            program,
            mode,
            profile,
        })
    }

    fn profile(&self) -> Result<WorkerProfile> {
        if self.worker_profile == Profile::Process {
            let given = [
                ("--worker-image", self.worker_image.is_some()),
                ("--worker-engine", self.worker_engine.is_some()),
                ("--worker-runtime", self.worker_runtime.is_some()),
            ];
            if let Some((flag, _)) = given.into_iter().find(|(_, given)| *given) {
                bail!(
                    "{flag} is a setting of the container profile, and this server starts its \
                     job workers as processes: add --worker-profile container, or leave {flag} \
                     and its variable out"
                );
            }
            return Ok(WorkerProfile::Process);
        }
        let Some(image) = self.worker_image.as_deref().map(str::trim) else {
            bail!(
                "--worker-profile container needs the image its workers run in: set \
                 --worker-image or QF_WORKER_IMAGE to an image that holds this build's \
                 quantforge and, for Python bundles, quantforge-py"
            );
        };
        let runtime = self.worker_runtime.as_deref().map(str::trim);
        for (flag, value) in [
            ("--worker-image", Some(image)),
            ("--worker-runtime", runtime),
        ] {
            if let Some(value) = value
                && (value.is_empty()
                    || value.starts_with('-')
                    || value.contains(char::is_whitespace))
            {
                bail!(
                    "{flag} is {value:?}, which no container engine takes: a name without \
                     spaces that does not start with a dash"
                );
            }
        }
        Ok(WorkerProfile::Container(ContainerProfile {
            engine: self
                .worker_engine
                .clone()
                .unwrap_or_else(|| PathBuf::from(DEFAULT_WORKER_ENGINE)),
            image: image.to_string(),
            runtime: runtime.map(str::to_string),
        }))
    }
}

/// Whether `path` names a file in a container's image: from its root, as
/// Linux writes one, whatever system the server runs on.
fn in_image(path: &Path) -> bool {
    path.to_string_lossy().starts_with('/')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn given() -> WorkerArgs {
        WorkerArgs {
            job_python: None,
            worker_profile: Profile::Process,
            worker_image: None,
            worker_engine: None,
            worker_runtime: None,
        }
    }

    fn container() -> WorkerArgs {
        WorkerArgs {
            worker_profile: Profile::Container,
            worker_image: Some("quantforge-worker:0.3".to_string()),
            ..given()
        }
    }

    fn refused(args: &WorkerArgs) -> String {
        args.plan().expect_err("a refusal").to_string()
    }

    #[test]
    fn a_server_starts_its_workers_as_processes_of_this_binary_unless_told_otherwise() {
        let plan = given().plan().expect("a plan");
        assert_eq!(plan.profile, WorkerProfile::Process);
        assert_eq!(plan.mode, WorkerMode::NoRuntime);
        assert_eq!(
            plan.program,
            WorkerProgram::this_binary().expect("this binary")
        );
    }

    #[test]
    fn the_container_profile_runs_the_images_own_programs_with_docker_unless_told_otherwise() {
        let plan = container().plan().expect("a plan");
        assert_eq!(
            plan.profile.to_string(),
            "container, docker, image quantforge-worker:0.3"
        );
        assert_eq!(plan.mode, WorkerMode::NoRuntime);
        assert_eq!(plan.program, WorkerProgram::binary_in_image());

        // An interpreter is the image's, and no file here is looked for.
        let python = Path::new("/opt/venv/bin/python");
        let plan = WorkerArgs {
            job_python: Some(python.to_path_buf()),
            worker_engine: Some(PathBuf::from("/usr/bin/podman")),
            worker_runtime: Some("runsc".to_string()),
            ..container()
        }
        .plan()
        .expect("a plan");
        assert_eq!(
            plan.profile.to_string(),
            "container, /usr/bin/podman, runtime runsc, image quantforge-worker:0.3"
        );
        assert_eq!(plan.mode, WorkerMode::python());
        assert_eq!(plan.program, WorkerProgram::python_in_image(python));
    }

    #[test]
    fn a_setting_of_the_container_profile_is_refused_where_workers_are_processes() {
        for (flag, args) in [
            (
                "--worker-image",
                WorkerArgs {
                    worker_image: Some("quantforge-worker:0.3".to_string()),
                    ..given()
                },
            ),
            (
                "--worker-engine",
                WorkerArgs {
                    worker_engine: Some(PathBuf::from("podman")),
                    ..given()
                },
            ),
            (
                "--worker-runtime",
                WorkerArgs {
                    worker_runtime: Some("runsc".to_string()),
                    ..given()
                },
            ),
        ] {
            assert_eq!(
                refused(&args),
                format!(
                    "{flag} is a setting of the container profile, and this server starts its \
                     job workers as processes: add --worker-profile container, or leave {flag} \
                     and its variable out"
                )
            );
        }
    }

    #[test]
    fn the_container_profile_is_refused_without_an_image_or_with_what_no_engine_takes() {
        assert_eq!(
            refused(&WorkerArgs {
                worker_image: None,
                ..container()
            }),
            "--worker-profile container needs the image its workers run in: set --worker-image \
             or QF_WORKER_IMAGE to an image that holds this build's quantforge and, for Python \
             bundles, quantforge-py"
        );
        for image in ["--privileged", "two words", "  "] {
            let said = refused(&WorkerArgs {
                worker_image: Some(image.to_string()),
                ..container()
            });
            assert!(
                said.starts_with("--worker-image is ")
                    && said.ends_with(
                        "which no container engine takes: a name without spaces that does not \
                         start with a dash"
                    ),
                "{image:?}: {said}"
            );
        }
        assert_eq!(
            refused(&WorkerArgs {
                worker_runtime: Some("--privileged".to_string()),
                ..container()
            }),
            "--worker-runtime is \"--privileged\", which no container engine takes: a name \
             without spaces that does not start with a dash"
        );
        assert_eq!(
            refused(&WorkerArgs {
                job_python: Some(PathBuf::from("venv/bin/python")),
                ..container()
            }),
            "the Python interpreter for jobs, venv/bin/python, is no absolute path: with \
             --worker-profile container, --job-python and QF_JOB_PYTHON name the interpreter in \
             the image, such as /opt/venv/bin/python"
        );
    }
}
