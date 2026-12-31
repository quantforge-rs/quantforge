//! What a container profile asks of its engine, what it refuses before it
//! asks, how it reads, and how a container's status is read back as the
//! signal that stopped its worker.

use super::*;

fn profile() -> ContainerProfile {
    ContainerProfile {
        engine: PathBuf::from("docker"),
        image: "quantforge-worker:0.3".to_string(),
        runtime: None,
    }
}

fn python() -> WorkerProgram {
    WorkerProgram {
        path: PathBuf::from("/opt/venv/bin/python"),
        args: vec!["-m".into(), "quantforge_py._worker".into()],
        env: vec![("PYTHONHASHSEED".into(), "0".into())],
    }
}

fn written(arguments: &[OsString]) -> Vec<&str> {
    arguments
        .iter()
        .map(|argument| argument.to_str().expect("text"))
        .collect()
}

#[test]
fn a_workers_container_has_no_network_a_read_only_root_and_its_jobs_limits() {
    let limits = ContainerLimits {
        cpu_secs: Some(600),
        memory_bytes: Some(4096 << 20),
    };
    let arguments = profile().arguments(
        "quantforge-worker-one",
        &python(),
        Path::new("/tmp/quantforge-jobs-a/b"),
        limits,
        Some("1000:1000".to_string()),
    );
    assert_eq!(
        written(&arguments),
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
            "--name=quantforge-worker-one",
            "--pids-limit=512",
            "--memory=4294967296",
            "--memory-swap=4294967296",
            "--ulimit=cpu=600:601",
            "--user=1000:1000",
            "--volume=/tmp/quantforge-jobs-a/b:/scratch:Z",
            "--workdir=/scratch",
            "--env=TMPDIR=/scratch",
            "--env=PYTHONHASHSEED=0",
            "--entrypoint=/opt/venv/bin/python",
            "quantforge-worker:0.3",
            "-m",
            "quantforge_py._worker",
        ]
    );
}

#[test]
fn a_job_without_a_limit_has_none_on_its_container_and_a_runtime_is_named_to_the_engine() {
    let unlimited = ContainerLimits {
        cpu_secs: None,
        memory_bytes: None,
    };
    let gvisor = ContainerProfile {
        runtime: Some("runsc".to_string()),
        ..profile()
    };
    let arguments = gvisor.arguments("one", &python(), Path::new("/s"), unlimited, None);
    let written = written(&arguments);
    assert!(written.contains(&"--runtime=runsc"), "{written:?}");
    assert!(written.contains(&"--network=none"), "{written:?}");
    for limit in ["--memory", "--memory-swap", "--ulimit", "--user"] {
        assert!(
            !written.iter().any(|argument| argument.starts_with(limit)),
            "{limit} in {written:?}"
        );
    }
    // A limit past what an engine reads as a number is the most it reads.
    let most = ContainerLimits {
        cpu_secs: Some(u64::MAX),
        memory_bytes: Some(u64::MAX),
    };
    let arguments = profile().arguments("one", &python(), Path::new("/s"), most, None);
    let written = self::written(&arguments);
    assert!(written.contains(&"--memory=9223372036854775807"));
    assert!(written.contains(&"--ulimit=cpu=9223372036854775807:9223372036854775807"));
}

#[test]
fn what_no_engine_could_be_given_is_refused_before_one_is_asked() {
    let scratch = Path::new("/tmp");
    assert!(profile().check(scratch).is_ok());
    for image in ["", "--privileged", "an image", "-v"] {
        let refused = ContainerProfile {
            image: image.to_string(),
            ..profile()
        }
        .check(scratch)
        .expect_err("no image");
        assert_eq!(refused.kind(), io::ErrorKind::InvalidInput, "{image:?}");
        assert_eq!(
            refused.to_string(),
            format!("{image:?} is no image a container engine could be given")
        );
    }
    let refused = ContainerProfile {
        runtime: Some("--privileged".to_string()),
        ..profile()
    }
    .check(scratch)
    .expect_err("no runtime");
    assert_eq!(
        refused.to_string(),
        r#""--privileged" is no runtime a container engine could be given"#
    );
    if cfg!(not(windows)) {
        let refused = profile()
            .check(Path::new("/tmp/a:b"))
            .expect_err("no mount's source");
        assert!(
            refused.to_string().starts_with(
                "the scratch directories would be in /tmp/a:b, whose `:` a container's \
                 mount cannot name"
            ),
            "{refused}"
        );
    }
}

#[test]
fn a_profile_reads_as_its_engine_its_runtime_and_its_image() {
    assert_eq!(profile().to_string(), "docker, image quantforge-worker:0.3");
    let gvisor = ContainerProfile {
        engine: PathBuf::from("/usr/bin/podman"),
        runtime: Some("runsc".to_string()),
        ..profile()
    };
    assert_eq!(
        gvisor.to_string(),
        "/usr/bin/podman, runtime runsc, image quantforge-worker:0.3"
    );
}

#[test]
fn a_containers_status_past_128_is_read_back_as_the_signal_that_stopped_its_worker() {
    assert_eq!(stopped(Some(128 + 24), ""), Some(Stop::Cpu));
    assert_eq!(
        stopped(Some(134), "memory allocation of 33554432 bytes failed"),
        Some(Stop::Memory)
    );
    assert_eq!(
        stopped(Some(134), "it gave up"),
        Some(Stop::Crash(
            "it was stopped by signal 6 (SIGABRT)".to_string()
        ))
    );
    assert_eq!(
        stopped(Some(137), ""),
        Some(Stop::Crash(
            "it was stopped by signal 9 (SIGKILL)".to_string()
        ))
    );
    assert_eq!(
        stopped(Some(128 + 50), ""),
        Some(Stop::Crash("it was stopped by signal 50".to_string()))
    );
    // A status of the worker's own, or the engine's, or none at all.
    for code in [Some(0), Some(3), Some(125), Some(128), Some(193), None] {
        assert_eq!(stopped(code, ""), None, "{code:?}");
    }
}

#[test]
fn two_containers_never_share_a_name() {
    let (one, other) = (name(), name());
    assert!(one.starts_with("quantforge-worker-"), "{one}");
    assert_ne!(one, other);
}
