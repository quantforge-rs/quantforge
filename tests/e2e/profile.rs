//! `serve run`'s `--worker-profile`: processes unless it is told
//! otherwise, the flag before its variable, and every setting of the
//! container profile checked before the store is opened: one given to a
//! server whose workers are processes, a container profile without its
//! image, and what no engine could be handed. An engine that is not there
//! stops the server before it listens. On unix a stand-in for an engine,
//! which writes down what it is asked and runs each worker as a process,
//! shows what the server asks one for and that it stops every worker by
//! its container's name. Real engines are `tests/workers/`'s
//! (`docs/worker-isolation.md`).

use predicates::prelude::*;

use crate::harness::{TestBed, unpinned_cmd};
use crate::serve::Served;

/// `serve run` with every setting but the workers' pinned, on a port of
/// its own choosing.
fn serve_cmd(bed: &TestBed) -> assert_cmd::Command {
    let mut cmd = unpinned_cmd(bed);
    cmd.args(["--log-level", "error", "--db"])
        .arg(bed.db_path())
        .args(["serve", "run", "--listen", "127.0.0.1:0"]);
    cmd
}

#[test]
fn serve_run_starts_its_workers_as_processes_unless_told_and_the_flag_beats_its_variable() {
    let bed = TestBed::new();
    let served = Served::start(&bed);
    assert_eq!(served.worker_profile, "process");
    assert!(
        !served.worker_isolation.contains("namespace"),
        "{}",
        served.worker_isolation
    );
    drop(served);

    // The variable alone asks for containers, and is refused for want of
    // an image; the flag beside it takes the server back to processes.
    serve_cmd(&bed)
        .env("QF_WORKER_PROFILE", "container")
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            "--worker-profile container needs the image its workers run in",
        ));
    let served = Served::start_with(&bed, |cmd| {
        cmd.env("QF_WORKER_PROFILE", "container")
            .args(["--worker-profile", "process"]);
    });
    assert_eq!(served.worker_profile, "process");
}

#[test]
fn a_setting_of_the_container_profile_is_refused_before_the_store_where_workers_are_processes() {
    for (flag, variable, value) in [
        ("--worker-image", "QF_WORKER_IMAGE", "quantforge-worker:0.3"),
        ("--worker-engine", "QF_WORKER_ENGINE", "podman"),
        ("--worker-runtime", "QF_WORKER_RUNTIME", "runsc"),
    ] {
        for by_flag in [true, false] {
            let bed = TestBed::new();
            let mut cmd = serve_cmd(&bed);
            if by_flag {
                cmd.args([flag, value]);
            } else {
                cmd.env(variable, value);
            }
            cmd.assert()
                .code(1)
                .stderr(predicate::str::contains(format!(
                    "{flag} is a setting of the container profile, and this server starts its \
                     job workers as processes: add --worker-profile container, or leave {flag} \
                     and its variable out"
                )));
            assert!(
                !bed.db_path().exists(),
                "{flag} without its profile created a database"
            );
        }
    }
}

#[test]
fn the_container_profile_is_refused_before_the_store_without_an_image_or_with_what_no_engine_takes()
{
    let refusals: [(&[&str], &str); 4] = [
        (
            &[],
            "--worker-profile container needs the image its workers run in: set --worker-image \
             or QF_WORKER_IMAGE to an image that holds this build's quantforge and, for Python \
             bundles, quantforge-py",
        ),
        (
            &["--worker-image=--privileged"],
            "--worker-image is \"--privileged\", which no container engine takes: a name \
             without spaces that does not start with a dash",
        ),
        (
            &["--worker-image", "image", "--worker-runtime=two words"],
            "--worker-runtime is \"two words\", which no container engine takes",
        ),
        (
            &["--worker-image", "image", "--job-python", "venv/bin/python"],
            "the Python interpreter for jobs, venv/bin/python, is no absolute path: with \
             --worker-profile container, --job-python and QF_JOB_PYTHON name the interpreter \
             in the image, such as /opt/venv/bin/python",
        ),
    ];
    for (given, refusal) in refusals {
        let bed = TestBed::new();
        serve_cmd(&bed)
            .args(["--worker-profile", "container"])
            .args(given)
            .assert()
            .code(1)
            .stderr(predicate::str::contains(refusal));
        assert!(
            !bed.db_path().exists(),
            "{given:?} with the container profile created a database"
        );
    }
}

#[test]
fn a_profile_no_server_has_and_an_empty_setting_of_one_are_usage_errors() {
    let bed = TestBed::new();
    serve_cmd(&bed)
        .args(["--worker-profile", "machine"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "invalid value 'machine' for '--worker-profile <PROFILE>'",
        ))
        .stderr(predicate::str::contains(
            "[possible values: process, container]",
        ));
    // An empty variable is none, and never the default it stands before.
    for (variable, named) in [
        (
            "QF_WORKER_PROFILE",
            "a value is required for '--worker-profile <PROFILE>'",
        ),
        (
            "QF_WORKER_IMAGE",
            "a value is required for '--worker-image <IMAGE>'",
        ),
        (
            "QF_WORKER_ENGINE",
            "a value is required for '--worker-engine <PROGRAM>'",
        ),
        (
            "QF_WORKER_RUNTIME",
            "a value is required for '--worker-runtime <NAME>'",
        ),
    ] {
        serve_cmd(&bed)
            .env(variable, "")
            .assert()
            .code(2)
            .stderr(predicate::str::contains(named));
    }
    assert!(!bed.db_path().exists(), "a usage error created a database");
}

#[test]
fn an_engine_that_is_not_there_stops_serve_run_before_it_listens() {
    let bed = TestBed::new();
    let engine = bed.dir().join("no-such-engine");
    serve_cmd(&bed)
        .args(["--worker-profile", "container"])
        .args(["--worker-image", "quantforge-worker:0.3"])
        .arg("--worker-engine")
        .arg(&engine)
        .assert()
        .code(1)
        .stdout(predicate::str::contains("listening:").not())
        .stderr(predicate::str::contains("failed to start the job workers"))
        .stderr(predicate::str::contains(format!(
            "the container engine {} could not be started",
            engine.display()
        )))
        .stderr(predicate::str::contains(
            "install it, or name another with --worker-engine",
        ));
}

#[cfg(unix)]
mod stand_in_engine {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use super::*;

    /// A stand-in for a container engine. It writes down each thing it is
    /// asked, an argument a line and an empty line after the last, so that
    /// an argument keeps its spaces, one of them at a time, so that two
    /// asked together stay apart, and whatever setting of the server's it
    /// was started with; and it runs a worker as a process of this
    /// machine, in the directory it was told to mount: nothing of a
    /// container, but all a server sees of one. `kill` stops the worker it
    /// started under that name, unless its state holds `refuse-kill`: then
    /// it fails as an engine that cannot, and `rm` is what stops the worker.
    const ENGINE: &str = r#"#!/bin/sh
until mkdir "$ENGINE_STATE/writing" 2>/dev/null; do sleep 0.01; done
printf '%s\n' "$@" '' >>"$ENGINE_STATE/asked"
rmdir "$ENGINE_STATE/writing"
env | grep '^QF_' >>"$ENGINE_STATE/settings"
verb=$1
shift
case "$verb" in
run)
    for argument in "$@"; do
        case "$argument" in
        --name=*) name=${argument#--name=} ;;
        --volume=*)
            scratch=${argument#--volume=}
            scratch=${scratch%%:*}
            ;;
        esac
    done
    cd "$scratch" || exit 125
    echo $$ >"$ENGINE_STATE/$name"
    TMPDIR=$scratch exec "$ENGINE_WORKER" worker
    ;;
kill | rm)
    for name in "$@"; do :; done
    if [ "$verb" = kill ] && [ -e "$ENGINE_STATE/refuse-kill" ]; then
        echo "Error response from daemon: cannot kill container: $name: the engine is busy" >&2
        exit 1
    fi
    if [ ! -f "$ENGINE_STATE/$name" ]; then
        echo "Error: No such container: $name" >&2
        exit 1
    fi
    kill -KILL "$(cat "$ENGINE_STATE/$name")"
    rm "$ENGINE_STATE/$name"
    ;;
esac
"#;

    /// The stand-in, in a bed: its program, and the directory it keeps its
    /// state in.
    struct Engine {
        program: PathBuf,
        state: PathBuf,
    }

    impl Engine {
        fn in_bed(bed: &TestBed) -> Self {
            let state = bed.dir().join("engine-state");
            std::fs::create_dir(&state).expect("the engine's state");
            let program = bed.dir().join("engine");
            std::fs::write(&program, ENGINE).expect("the engine");
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
                .expect("an engine to run");
            Self { program, state }
        }

        /// Has `serve run` start two workers in containers of this engine,
        /// held to limits of the test's own.
        fn serve(&self, cmd: &mut Command) {
            cmd.args(["--worker-profile", "container"])
                .args(["--worker-image", "stand-in-image"])
                .arg("--worker-engine")
                .arg(&self.program)
                .args(["--job-concurrency", "2"])
                .args(["--job-cpu-secs", "90", "--job-memory-mib", "768"])
                // A setting of the server's, which its engine is never
                // handed, beside what the stand-in itself needs.
                .env("QF_SERVER_TOKEN", "a-token-of-the-servers-own")
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("ENGINE_STATE", &self.state)
                .env("ENGINE_WORKER", env!("CARGO_BIN_EXE_quantforge"));
        }

        /// What the stand-in wrote into `file` of its state.
        fn written(&self, file: &str) -> String {
            std::fs::read_to_string(self.state.join(file)).unwrap_or_default()
        }

        /// Everything it was asked so far, each time with its arguments as
        /// it was handed them.
        fn asked(&self) -> Vec<Vec<String>> {
            self.written("asked")
                .split("\n\n")
                .filter(|asked| !asked.trim().is_empty())
                .map(|asked| {
                    asked
                        .trim_start_matches('\n')
                        .lines()
                        .map(String::from)
                        .collect()
                })
                .collect()
        }

        /// The containers it was asked to run, each by its arguments.
        fn runs(&self) -> Vec<Vec<String>> {
            let mut runs = self.asked();
            runs.retain(|asked| asked[0] == "run");
            runs
        }
    }

    /// What follows `--<flag>=` among `arguments`.
    fn flag<'a>(arguments: &'a [String], flag: &str) -> &'a str {
        let flag = format!("--{flag}=");
        arguments
            .iter()
            .find_map(|argument| argument.strip_prefix(flag.as_str()))
            .unwrap_or_else(|| panic!("no {flag} in {arguments:?}"))
    }

    /// Stops the server as an operator does, and holds it to a clean stop.
    fn stop(served: &mut Served) {
        served.signal("TERM");
        let status = served.wait();
        assert!(status.success(), "{status}: {}", served.stderr());
        assert_eq!(
            served.rest_of_stdout(),
            [
                "shutdown: SIGTERM".to_string(),
                "stopped: requests in progress finished".to_string()
            ]
        );
    }

    #[test]
    fn serve_run_asks_its_engine_for_a_container_for_each_worker_and_stops_each_by_its_name() {
        let bed = TestBed::new();
        let engine = Engine::in_bed(&bed);
        let mut served = Served::start_with(&bed, |cmd| engine.serve(cmd));
        assert_eq!(
            served.worker_profile,
            format!(
                "container, {}, image stand-in-image",
                engine.program.display()
            )
        );
        // The container's guard first, whatever the worker in it enforces.
        let guards: Vec<&str> = served.worker_isolation.split(", ").collect();
        assert_eq!(guards[0], "cpu rlimit", "{guards:?}");
        for (guard, held) in [
            (1, "memory cgroup"),
            (2, "network namespace"),
            (3, "files namespace"),
        ] {
            assert!(guards[guard].starts_with(held), "{guards:?}");
        }
        assert_eq!(served.job_runtime, "none");

        // One container for each worker, each with no network, a read-only
        // root, no capability and the job's limits, on a scratch directory
        // of its own, running the image's own `quantforge worker`.
        let runs = engine.runs();
        assert_eq!(runs.len(), 2, "{runs:?}");
        let mut names = Vec::new();
        for run in &runs {
            assert_eq!(
                run[..10],
                [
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
                ],
                "{run:?}"
            );
            for limit in [
                "--pids-limit=512",
                "--memory=805306368",
                "--memory-swap=805306368",
                "--ulimit=cpu=90:91",
                "--workdir=/scratch",
                "--env=TMPDIR=/scratch",
            ] {
                assert!(
                    run.iter().any(|argument| argument == limit),
                    "{limit} in {run:?}"
                );
            }
            assert_eq!(
                run[run.len() - 3..],
                ["--entrypoint=quantforge", "stand-in-image", "worker"],
                "{run:?}"
            );
            let mounted = flag(run, "volume");
            assert!(mounted.ends_with(":/scratch:Z"), "{mounted}");
            names.push(flag(run, "name").to_string());
        }
        assert_ne!(names[0], names[1]);
        for name in &names {
            assert!(name.starts_with("quantforge-worker-"), "{name}");
            assert!(engine.state.join(name).exists(), "{name} runs");
        }
        // No setting of the server's reached its engine.
        assert_eq!(engine.written("settings"), "");

        // A server that stops kills every worker by its container's name,
        // and has none to remove after a kill that was taken.
        stop(&mut served);
        let asked = engine.asked();
        for name in &names {
            assert!(
                asked.contains(&vec!["kill".to_string(), name.clone()]),
                "{asked:?}"
            );
            assert!(
                !engine.state.join(name).exists(),
                "{name} outlived its server"
            );
        }
        assert!(asked.iter().all(|asked| asked[0] != "rm"), "{asked:?}");
        assert_eq!(engine.written("settings"), "");
    }

    #[test]
    fn a_relative_temporary_directory_reaches_the_engine_as_a_mount_from_the_root() {
        // An engine takes a mount's source that does not start at the root
        // for a volume's name, and would mount no directory of the server's.
        let bed = TestBed::new();
        let engine = Engine::in_bed(&bed);
        std::fs::create_dir(bed.dir().join("scratch")).expect("a directory");
        let mut served = Served::start_with(&bed, |cmd| {
            engine.serve(cmd);
            cmd.env("TMPDIR", "scratch");
        });
        let runs = engine.runs();
        assert_eq!(runs.len(), 2, "{runs:?}");
        for run in &runs {
            let source = flag(run, "volume")
                .strip_suffix(":/scratch:Z")
                .expect("a mount at /scratch");
            assert!(Path::new(source).is_absolute(), "{source}");
            // The server's own directory, where it was started.
            let scratch = Path::new(source);
            assert!(scratch.is_dir(), "{source}");
            assert_eq!(
                scratch
                    .parent()
                    .and_then(Path::parent)
                    .and_then(Path::file_name),
                Some(std::ffi::OsStr::new("scratch")),
                "{source}"
            );
            assert!(engine.state.join(flag(run, "name")).exists(), "{run:?}");
        }
        stop(&mut served);
    }

    #[test]
    fn a_container_its_engine_would_not_kill_is_removed_by_its_name_as_its_worker_is_retired() {
        let bed = TestBed::new();
        let engine = Engine::in_bed(&bed);
        let mut served = Served::start_with(&bed, |cmd| engine.serve(cmd));
        let names: Vec<String> = engine
            .runs()
            .iter()
            .map(|run| flag(run, "name").to_string())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");
        // From here on the engine fails every kill, as one that is busy or
        // gone does, and still takes a removal.
        std::fs::write(engine.state.join("refuse-kill"), b"").expect("a busy engine");
        stop(&mut served);
        let asked = engine.asked();
        for name in &names {
            let at = |wanted: &[&str]| {
                asked
                    .iter()
                    .position(|asked| asked.iter().map(String::as_str).eq(wanted.iter().copied()))
            };
            let killed = at(&["kill", name]).unwrap_or_else(|| panic!("no kill of {name}"));
            let removed = at(&["rm", "--force", name])
                .unwrap_or_else(|| panic!("no removal of {name} in {asked:?}"));
            assert!(killed < removed, "{asked:?}");
            assert!(
                !engine.state.join(name).exists(),
                "{name} outlived its server"
            );
        }
    }
}
