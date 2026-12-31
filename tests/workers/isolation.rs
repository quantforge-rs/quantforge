//! What a job can reach: its bundle in a scratch directory of its own,
//! which goes with its worker; nothing of another job's scratch directory,
//! of other files or of the network, where the worker enforces it; no
//! environment or descriptor of the server's; and nothing an earlier job
//! left, since every job gets a fresh worker. And the worker command
//! itself: a server of another build refused, and an end of its input
//! before any job ending it.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use quantforge::protocol::ErrorCode;
use quantforge::server::{
    CONTAINER_SCRATCH, Cancel, Guard, JobWorker, PoolConfig, WORKER_COMMAND, WorkerMode, WorkerPool,
};
use serde_json::{Value, json};

use crate::support::{
    Pool, candles, container, enforced_by, failure, given_env, holds, holds_by, input, profile,
    program, report, roomy, toml_string, unread, until, worker_env, worker_id,
};

/// The guard's reason, when it does not hold.
fn unenforced(guard: &Guard) -> Option<&str> {
    match guard {
        Guard::Enforced { .. } => None,
        Guard::Unenforced { why } => Some(why),
    }
}

#[test]
fn a_job_sees_its_bundle_alone_in_a_scratch_directory_that_goes_with_it() {
    let pool = Pool::start(1, roomy());
    let ran = pool.run(input(r#"workload = "inspect""#, candles(5)));
    let seen = report(&ran);
    assert_eq!(
        seen["scratch"],
        json!(["bundle/quantforge.toml", "bundle/strategy.py"])
    );
    let cwd = PathBuf::from(seen["cwd"].as_str().expect("a working directory"));
    if container().is_some() {
        // Mounted at one path in every container, whose own directory here
        // went with its worker: the pool's holds the next worker's alone,
        // which has no bundle yet.
        assert_eq!(cwd, Path::new(CONTAINER_SCRATCH));
        let left: Vec<PathBuf> = std::fs::read_dir(pool.pool.scratch_root())
            .expect("the pool's directory")
            .flatten()
            .map(|entry| entry.path().join("bundle"))
            .filter(|bundle| bundle.exists())
            .collect();
        assert!(left.is_empty(), "{left:?} outlived its worker");
        return;
    }
    // By name: the system may spell the same directory two ways.
    assert_eq!(
        cwd.parent().and_then(Path::file_name),
        pool.pool.scratch_root().file_name(),
        "{} is not in {}",
        cwd.display(),
        pool.pool.scratch_root().display()
    );
    assert!(!cwd.exists(), "{} outlived its worker", cwd.display());
}

#[test]
fn a_worker_gets_no_environment_and_no_descriptor_of_the_server() {
    // A descriptor the server holds without close-on-exec, as whatever
    // started it may hand it one.
    #[cfg(unix)]
    let _given = {
        let dir = tempfile::tempdir().expect("a directory");
        let file = std::fs::File::create(dir.path().join("given")).expect("a file");
        rustix::io::fcntl_setfd(&file, rustix::io::FdFlags::empty()).expect("an inheritable file");
        (file, dir)
    };
    let pool = Pool::start(1, roomy());
    let seen = report(&pool.run(input(r#"workload = "inspect""#, candles(5))));
    assert_eq!(given_env(&seen), worker_env());
    if cfg!(unix) {
        assert_eq!(seen["descriptors"], json!([0, 1, 2]));
    }
}

#[test]
fn every_job_gets_a_fresh_worker_that_holds_nothing_of_the_last() {
    let pool = Pool::start(1, roomy());
    let planted = report(&pool.run(input(r#"workload = "plant""#, candles(5))));
    assert_eq!(planted["written"], true);
    assert_eq!(planted["seen"]["planted"], true);
    assert_eq!(planted["seen"]["planted_file"], true);

    let next = report(&pool.run(input(r#"workload = "inspect""#, candles(5))));
    assert_eq!(next["planted"], false, "{next}");
    assert_eq!(next["planted_file"], false, "{next}");
    assert_ne!(worker_id(&next), worker_id(&planted["seen"]));
    // Each container mounts its own scratch directory at the same path.
    if container().is_none() {
        assert_ne!(next["cwd"], planted["seen"]["cwd"]);
    }
}

#[test]
fn a_job_reads_neither_another_jobs_scratch_directory_nor_any_file_outside_its_own() {
    let pool = Pool::start(2, roomy());
    let files = &pool.pool.posture().files;
    if let Some(why) = unenforced(files) {
        assert!(
            std::env::consts::OS != "linux" || why == "this kernel has no Landlock",
            "{why}"
        );
    }
    if !holds(files, "file guard") {
        return;
    }
    // A file of the system's. A process is refused the machine's. A
    // container has none of the machine's files: that path is its image's
    // own there, which the worker's Landlock refuses it too.
    let system_file = container().is_none() || holds_by(files, "landlock", "Landlock");
    let held = input(r#"workload = "hold""#, candles(5));
    let job = held.job_id.to_string();
    let cancel = Cancel::new();
    std::thread::scope(|scope| {
        let holding = scope.spawn(|| pool.pool.execute(held, &cancel, &unread()));
        pool.worker_of(&job);
        let other = until("the held job's file", || {
            held_file(pool.pool.scratch_root(), &job)
        });

        let read = |path: &str| -> Value {
            let ran = pool.run(input(
                &format!("workload = \"read\"\npath = {}", toml_string(path)),
                candles(1),
            ));
            report(&ran)
        };
        let own = read("bundle/quantforge.toml");
        assert_eq!(own["allowed"], true, "{own}");
        let mut outside = vec![
            other.to_string_lossy().into_owned(),
            pool.pool.scratch_root().to_string_lossy().into_owned(),
        ];
        if system_file {
            outside.push("/etc/passwd".to_string());
        }
        for path in outside {
            let refused = read(&path);
            assert_eq!(refused["allowed"], false, "{refused}");
            assert!(
                refused["outcome"]
                    .as_str()
                    .is_some_and(|outcome| outcome.starts_with("refused: ")),
                "{refused}"
            );
        }
        cancel.cancel();
        holding.join().expect("the held job's run");
    });
}

/// The `held` file of the running job `job`, in its scratch directory.
fn held_file(root: &Path, job: &str) -> Option<PathBuf> {
    std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|entry| entry.path().join("held"))
        .find(|held| std::fs::read_to_string(held).is_ok_and(|text| text == job))
}

#[test]
fn a_job_reaches_no_network() {
    let pool = Pool::start(1, roomy());
    let network = pool.pool.posture().network.clone();
    if !holds(&network, "network guard") {
        return;
    }
    // The worker's own filter refuses the socket itself. A container whose
    // worker has none lets it make one, which reaches no one
    // (`container.rs`).
    let filtered = holds_by(&network, "seccomp", "seccomp filter");
    let listener = TcpListener::bind("127.0.0.1:0").expect("a listener");
    let address = listener.local_addr().expect("its address").to_string();
    let reached = report(&pool.run(input(
        &format!(
            "workload = \"connect\"\naddress = {}",
            toml_string(&address)
        ),
        candles(1),
    )));
    assert_eq!(reached["allowed"], false, "{reached}");
    if !filtered {
        return;
    }
    assert_eq!(
        reached["outcome"], "refused: Permission denied (os error 13)",
        "{reached}"
    );

    // A local service on a Unix socket, as a database may listen: Landlock
    // leaves a connection to one open, and only the refused socket stops it.
    #[cfg(unix)]
    {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("service.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&path).expect("a listener");
        let reached = report(&pool.run(input(
            &format!(
                "workload = \"connect_unix\"\npath = {}",
                toml_string(&path.to_string_lossy())
            ),
            candles(1),
        )));
        assert_eq!(reached["allowed"], false, "{reached}");
        assert_eq!(
            reached["outcome"], "refused: Permission denied (os error 13)",
            "{reached}"
        );
    }
}

#[test]
fn a_job_cannot_leave_its_workers_process_group_where_seccomp_holds() {
    let pool = Pool::start(1, roomy());
    if !holds_by(&pool.pool.posture().network, "seccomp", "seccomp filter") {
        return;
    }
    let left = report(&pool.run(input(r#"workload = "leave""#, candles(1))));
    // Without the filter `setpgid` is allowed, and `setsid` fails with
    // EPERM, a worker leading its own group.
    let refused = "refused: Permission denied (os error 13)";
    assert_eq!(left, json!({"setsid": refused, "setpgid": refused}));
}

/// Why a guard does not hold, where a host can know it before it starts a
/// worker: a kernel without Landlock, and a CPU this build has no seccomp
/// filter for. Any other reason is one a kernel gives only as a worker
/// puts the guard on.
const KNOWN_BEFORE: [&str; 2] = [
    "this kernel has no Landlock",
    "this build has no seccomp filter for",
];

/// What `trade run` says before a live run of a Python strategy is
/// confirmed rests on it: a host that knows of no sandbox says so at the
/// gate, and one that knows of one says nothing there. Its no is certain.
/// Its yes is no promise: a kernel can refuse a guard as a worker puts it
/// on, which the worker says, and a live run's warning after it.
#[test]
fn what_a_host_knows_of_the_sandbox_before_a_worker_starts_is_what_its_workers_then_say() {
    let known = quantforge::server::sandbox_exists();
    assert_eq!(
        known,
        quantforge::server::sandbox_exists(),
        "asking changes nothing"
    );
    // A command's own worker is a process, whatever profile a server has.
    let pool = Pool::start_processes(1, roomy());
    let posture = pool.pool.posture();
    if std::env::consts::OS == "linux" {
        // A worker gives one of the reasons a host can know before, for
        // either guard, exactly where the host said that no sandbox exists.
        let foreseen = [&posture.files, &posture.network]
            .into_iter()
            .filter_map(unenforced)
            .any(|why| KNOWN_BEFORE.iter().any(|reason| why.starts_with(reason)));
        assert_eq!(
            known,
            !foreseen,
            "the host knew of {} sandbox before its workers started, which say: {posture:?}",
            if known { "a" } else { "no" }
        );
    } else {
        assert!(!known, "no worker has a sandbox on this system");
        assert!(
            !posture.files.is_enforced() && !posture.network.is_enforced(),
            "{posture:?}"
        );
    }
    // The workers start after the host asked, and run as before: the
    // question restricted nothing in this process.
    let ran = pool.run(input(r#"workload = "inspect""#, candles(1)));
    assert_eq!(
        report(&ran)["scratch"],
        json!(["bundle/quantforge.toml", "bundle/strategy.py"])
    );
}

#[cfg(unix)]
#[test]
fn a_program_a_job_starts_goes_with_its_worker_or_never_starts() {
    let pool = Pool::start(1, roomy());
    let started = report(&pool.run(input(
        "workload = \"spawn\"\nprogram = \"/bin/sleep\"\nargs = [\"3600\"]",
        candles(1),
    )));
    let posture = pool.pool.posture();
    if enforced_by(&posture.network, "seccomp") || enforced_by(&posture.files, "landlock") {
        // The seccomp filter refuses a job a process of its own, and
        // Landlock to run anything outside the scratch directory.
        assert_eq!(started["allowed"], false, "{started}");
        return;
    }
    if container().is_some() {
        // A process in a container is none of this machine's to look for:
        // it goes with its container, as every one does (`container.rs`).
        return;
    }
    assert_eq!(started["allowed"], true, "{started}");
    let child = u32::try_from(started["pid"].as_u64().expect("a process")).expect("a pid");
    until("the job's own process to go with its worker", || {
        (!crate::support::alive(child)).then_some(())
    });
}

/// A frame as a server writes it: its length, then its JSON.
fn frame(json: &Value) -> Vec<u8> {
    let body = json.to_string().into_bytes();
    let mut bytes = u32::try_from(body.len())
        .expect("a length")
        .to_be_bytes()
        .to_vec();
    bytes.extend(body);
    bytes
}

fn worker() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_quantforge"));
    command
        .arg(WORKER_COMMAND)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

#[test]
fn a_worker_refuses_whatever_started_it_from_another_build() {
    // A setup as this build writes one, and two as another build might:
    // one whose limits this build reads as no number, and one of members
    // this build has never heard of. Each is refused for its build, never
    // for a frame the worker could not read.
    for setup in [
        json!({
            "type": "setup",
            "build": "quantforge 0.0.0 frames 0",
            "mode": {"kind": "no_runtime"},
            "cpu_secs": 60,
            "memory_bytes": 1_u64 << 31,
        }),
        json!({
            "type": "setup",
            "build": "quantforge 0.0.0 frames 0",
            "mode": {"kind": "no_runtime"},
            "cpu_secs": "a minute",
            "memory_bytes": {"gib": 2},
        }),
        json!({"type": "setup", "build": "quantforge 0.0.0 frames 0", "limits": []}),
    ] {
        let mut child = worker().spawn().expect("a worker");
        let mut stdin = child.stdin.take().expect("its input");
        stdin.write_all(&frame(&setup)).expect("the setup");
        drop(stdin);
        let output = child.wait_with_output().expect("its end");
        assert!(!output.status.success(), "{setup}");
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(
            said.contains(&format!(
                "this worker is quantforge {} frames 6, and was started by quantforge 0.0.0 \
                 frames 0; a worker runs only for a QuantForge of its own build",
                env!("CARGO_PKG_VERSION")
            )),
            "{setup}: {said}"
        );
        assert!(
            output.stdout.is_empty(),
            "a refusing worker said it was ready: {setup}"
        );
    }
}

#[test]
fn a_setup_of_this_build_that_does_not_read_is_refused_as_a_frame() {
    let mut child = worker().spawn().expect("a worker");
    let mut stdin = child.stdin.take().expect("its input");
    stdin
        .write_all(&frame(&json!({
            "type": "setup",
            "build": format!("quantforge {} frames 6", env!("CARGO_PKG_VERSION")),
            "mode": {"kind": "no_runtime"},
            "cpu_secs": "a minute",
            "memory_bytes": null,
        })))
        .expect("the setup");
    drop(stdin);
    let output = child.wait_with_output().expect("its end");
    assert!(!output.status.success());
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains("frames failed"), "{said}");
    assert!(output.stdout.is_empty(), "it said it was ready");
}

/// The report of one job, `params` its workload's, on a worker started
/// here in `dir` with whatever this process holds open, as a server would
/// start it.
#[cfg(unix)]
fn alone(dir: &Path, params: Value) -> Value {
    let mut child = worker().current_dir(dir).spawn().expect("a worker");
    let mut stdin = child.stdin.take().expect("its input");
    let mut stdout = child.stdout.take().expect("its output");
    stdin
        .write_all(&frame(&json!({
            "type": "setup",
            "build": format!("quantforge {} frames 6", env!("CARGO_PKG_VERSION")),
            "mode": {"kind": "synthetic", "runtime": {"engine": "0.3.0", "python": "3.12", "packages": {}}},
            "cpu_secs": 60,
            "memory_bytes": 1_u64 << 31,
        })))
        .expect("the setup");
    let ready = read_frame(&mut stdout);
    assert_eq!(ready["type"], "ready", "{ready}");
    let job = input(r#"workload = "inspect""#, candles(1));
    stdin
        .write_all(&frame(&json!({
            "type": "job",
            "job_id": job.job_id.to_string(),
            "submission": job.submission,
            "entry": "strategy.py:Hold",
            "module": "strategy",
            "class": "Hold",
            "params": params,
            "deps": {},
            "bars": 0,
        })))
        .expect("the job");
    let finished = read_frame(&mut stdout);
    let text = finished["outcome"]["results"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("a report, not {finished}"));
    drop(stdin);
    assert!(exited(&mut child).success());
    serde_json::from_str(text).expect("a JSON report")
}

/// `path` opened here and left inheritable, as a descriptor still being
/// opened by another thread is as its server starts a worker: nothing
/// marked it close-on-exec.
#[cfg(unix)]
fn inheritable(path: &Path) -> std::fs::File {
    let file = std::fs::File::open(path).expect("a descriptor");
    rustix::io::fcntl_setfd(&file, rustix::io::FdFlags::empty()).expect("an inheritable one");
    file
}

#[cfg(unix)]
#[test]
fn a_worker_given_a_descriptor_closes_it_before_it_runs_anything() {
    let dir = tempfile::tempdir().expect("a directory");
    std::fs::write(dir.path().join("given"), b"given").expect("a file");
    let _given = inheritable(&dir.path().join("given"));
    let seen = alone(dir.path(), json!({"workload": "inspect"}));
    assert_eq!(seen["descriptors"], json!([0, 1, 2]), "{seen}");
}

#[cfg(unix)]
#[test]
fn a_worker_given_a_directory_closes_it_even_the_one_it_lists_descriptors_in() {
    use std::os::fd::AsRawFd;

    let dir = tempfile::tempdir().expect("a directory");
    let listed = if cfg!(target_os = "linux") {
        "/proc/self/fd"
    } else {
        "/dev/fd"
    };
    // One at a time: a descriptor given alone is the one a worker might
    // miss, since any other makes it close them all.
    for path in [Path::new(listed), dir.path()] {
        let given = inheritable(path);
        let number = u64::try_from(given.as_raw_fd()).expect("a descriptor");
        // Looked up by number, apart from any listing: its standard input
        // is open, and what it was given is not.
        let probed = alone(dir.path(), json!({"workload": "probe", "fds": [0, number]}));
        assert_eq!(
            probed["open"],
            json!([{"fd": 0, "open": true}, {"fd": number, "open": false}]),
            "{}: {probed}",
            path.display()
        );
        let seen = alone(dir.path(), json!({"workload": "inspect"}));
        assert_eq!(
            seen["descriptors"],
            json!([0, 1, 2]),
            "{}: {seen}",
            path.display()
        );
    }
}

#[test]
fn a_worker_whose_server_goes_away_mid_job_exits() {
    let mut child = worker().spawn().expect("a worker");
    let mut stdin = child.stdin.take().expect("its input");
    let mut stdout = child.stdout.take().expect("its output");
    stdin
        .write_all(&frame(&json!({
            "type": "setup",
            "build": format!("quantforge {} frames 6", env!("CARGO_PKG_VERSION")),
            "mode": {"kind": "synthetic", "runtime": {"engine": "0.3.0", "python": "3.12", "packages": {}}},
            "cpu_secs": 60,
            "memory_bytes": 1_u64 << 31,
        })))
        .expect("the setup");
    let ready = read_frame(&mut stdout);
    assert_eq!(ready["type"], "ready", "{ready}");
    let job = input(r#"workload = "sleep""#, candles(1));
    stdin
        .write_all(&frame(&json!({
            "type": "job",
            "job_id": job.job_id.to_string(),
            "submission": job.submission,
            "entry": "strategy.py:Hold",
            "module": "strategy",
            "class": "Hold",
            "params": {"workload": "sleep"},
            "deps": {},
            "bars": 0,
        })))
        .expect("the job");
    // The job sleeps for an hour; the end of its input ends it at once.
    std::thread::sleep(Duration::from_millis(200));
    drop(stdin);
    let status = exited(&mut child);
    assert!(status.success(), "{status}");
}

/// The next frame a worker wrote.
fn read_frame(stdout: &mut impl Read) -> Value {
    let mut length = [0_u8; 4];
    stdout.read_exact(&mut length).expect("a frame's length");
    let mut body = vec![0; usize::try_from(u32::from_be_bytes(length)).expect("a length")];
    stdout.read_exact(&mut body).expect("a frame");
    serde_json::from_slice(&body).expect("a frame's JSON")
}

/// How the worker exited, within ten seconds.
fn exited(child: &mut std::process::Child) -> std::process::ExitStatus {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().expect("its status") {
            return status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the worker outlived its input"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_worker_given_no_job_exits_once_its_input_ends() {
    let mut child = worker().spawn().expect("a worker");
    let mut stdin = child.stdin.take().expect("its input");
    let mut stdout = child.stdout.take().expect("its output");
    stdin
        .write_all(&frame(&json!({
            "type": "setup",
            "build": format!("quantforge {} frames 6", env!("CARGO_PKG_VERSION")),
            "mode": {"kind": "no_runtime"},
            "cpu_secs": 60,
            "memory_bytes": 1_u64 << 31,
        })))
        .expect("the setup");
    let ready = read_frame(&mut stdout);
    assert_eq!(ready["type"], "ready", "{ready}");
    assert_eq!(ready["runtime"], Value::Null, "{ready}");
    drop(stdin);
    let status = exited(&mut child);
    assert!(status.success(), "{status}");
}

#[test]
fn this_binary_asked_for_python_bundles_offers_no_runtime_and_fails_each_job_as_it_starts() {
    let parent = tempfile::tempdir().expect("a directory");
    // Python bundles run in a worker that is a Python interpreter; this
    // binary runs none, and says so as its workers start.
    let pool = WorkerPool::start(PoolConfig {
        program: program(),
        profile: profile(),
        size: 1,
        limits: roomy(),
        mode: WorkerMode::python(),
        scratch_parent: parent.path().to_path_buf(),
    })
    .expect("a started pool");
    assert_eq!(pool.runtime(), None);
    let ran = pool.execute(
        input(r#"workload = "report""#, candles(2)),
        &Cancel::new(),
        &unread(),
    );
    assert_eq!(
        failure(&ran),
        (
            ErrorCode::Unavailable,
            "this server runs no Python bundles: it was started without --job-python".to_string()
        )
    );
    pool.stop();
}
