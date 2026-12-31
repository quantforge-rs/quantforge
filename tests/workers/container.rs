//! The container profile itself: what its engine was asked for each
//! worker, what a worker finds around itself in its container, that a
//! program with no sandbox of its own reaches no one from one, and that no
//! container outlives its worker. These need an engine, and run where the
//! run tests the container profile (`support`); anywhere else each has
//! nothing to hold, and says so. What a pool says of an engine that is not
//! there needs none, and runs everywhere.

use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use quantforge::protocol::ErrorCode;
use quantforge::server::{
    CONTAINER_SCRATCH, Cancel, ContainerProfile, PoolConfig, WorkerLimits, WorkerMode,
    WorkerOutcome, WorkerPool, WorkerProfile, WorkerProgram,
};
use serde_json::{Value, json};

use crate::support::{
    Pool, candles, failure, input, kill, profile, program, report, roomy, runtime, unread,
    until_within,
};

/// How long an engine may take to start a container or to remove one: as
/// long as the server gives a worker to start in one, and then as long
/// again. A wait here is for an engine, which a slow disk slows down.
const ENGINE_PATIENCE: Duration = Duration::from_secs(60);

/// `check`'s answer once it has one, or a failed test once the engine has
/// had [`ENGINE_PATIENCE`].
fn until<T>(what: &str, check: impl FnMut() -> Option<T>) -> T {
    until_within(ENGINE_PATIENCE, what, check)
}

/// The container profile the run tests, or `None`, said, where it tests
/// processes.
fn tested() -> Option<ContainerProfile> {
    let tested = crate::support::container();
    if tested.is_none() {
        eprintln!("skipping: the run tests the process profile, which starts no container");
    }
    tested
}

/// What the engine answers `arguments`, or `None` where it fails: a
/// container asked after can have gone meanwhile.
fn asked(engine: &ContainerProfile, arguments: &[&str]) -> Option<String> {
    let output = Command::new(&engine.engine)
        .args(arguments)
        .output()
        .expect("the engine runs");
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The containers whose scratch directory is one of the pool's that keeps
/// them in `root`, each as its engine describes it.
fn containers_of(engine: &ContainerProfile, root: &Path) -> Vec<Value> {
    let listed = asked(
        engine,
        &[
            "ps",
            "--all",
            "--quiet",
            "--filter",
            "name=quantforge-worker-",
        ],
    )
    .expect("the engine lists its containers");
    listed
        .lines()
        .filter_map(|id| asked(engine, &["inspect", id.trim()]))
        .filter_map(|described| serde_json::from_str::<Value>(&described).ok())
        .filter_map(|described| described.get(0).cloned())
        .filter(|container| scratch_of(container).is_some_and(|source| source.starts_with(root)))
        .collect()
}

/// Where the scratch directory a container mounts is on this machine.
fn scratch_of(container: &Value) -> Option<&Path> {
    container["Mounts"]
        .as_array()?
        .iter()
        .find(|mount| mount["Destination"] == CONTAINER_SCRATCH)
        .and_then(|mount| mount["Source"].as_str())
        .map(Path::new)
}

fn names(containers: &[Value]) -> Vec<String> {
    let mut names: Vec<String> = containers
        .iter()
        .filter_map(|container| container["Name"].as_str())
        .map(|name| name.trim_start_matches('/').to_string())
        .collect();
    names.sort();
    names
}

/// The pool's containers once it has exactly `count`.
fn settled(engine: &ContainerProfile, pool: &Pool, count: usize) -> Vec<Value> {
    until(&format!("{count} containers of the pool"), || {
        let found = containers_of(engine, pool.pool.scratch_root());
        (found.len() == count).then_some(found)
    })
}

/// Limits no test here runs into, each with a value of its own to find.
fn limits() -> WorkerLimits {
    WorkerLimits {
        cpu_secs: Some(90),
        memory_mib: Some(768),
        wall_secs: Some(120),
    }
}

#[test]
fn the_engine_is_asked_for_a_container_with_no_network_a_read_only_root_and_the_jobs_memory() {
    let Some(engine) = tested() else { return };
    let pool = Pool::start(1, limits());
    assert_eq!(
        pool.pool.profile(),
        &WorkerProfile::Container(engine.clone())
    );
    let [worker] = settled(&engine, &pool, 1)
        .try_into()
        .expect("one container");
    let asked = &worker["HostConfig"];
    assert_eq!(asked["NetworkMode"], "none", "{asked}");
    assert_eq!(asked["ReadonlyRootfs"], true, "{asked}");
    assert_eq!(asked["Privileged"], false, "{asked}");
    assert_eq!(asked["AutoRemove"], true, "{asked}");
    assert_eq!(asked["Memory"], 768_u64 << 20, "{asked}");
    assert_eq!(asked["MemorySwap"], 768_u64 << 20, "{asked}");
    assert_eq!(asked["PidsLimit"], 512, "{asked}");
    // One directory of this machine, and it is the worker's own.
    let mounts = worker["Mounts"].as_array().expect("its mounts");
    let of_this_machine: Vec<&Value> = mounts
        .iter()
        .filter(|mount| mount["Type"] == "bind")
        .collect();
    let [scratch] = of_this_machine.as_slice() else {
        panic!("one directory of this machine, not {mounts:?}");
    };
    assert_eq!(scratch["Destination"], CONTAINER_SCRATCH);
    assert_eq!(scratch["RW"], true);
    assert_eq!(
        scratch_of(&worker).and_then(Path::parent),
        Some(pool.pool.scratch_root())
    );
    assert_eq!(worker["Config"]["WorkingDir"], CONTAINER_SCRATCH);
}

#[test]
fn a_worker_finds_no_network_a_read_only_root_no_capability_and_its_jobs_limits_around_it() {
    let Some(engine) = tested() else { return };
    let pool = Pool::start(1, limits());
    let seen = report(&pool.run(input(r#"workload = "inspect""#, candles(1))));
    let around = &seen["around"];
    // What it saw before it put anything on itself is its container's.
    assert_eq!(around["root_read_only"], true, "{around}");
    assert_eq!(around["capabilities"], "0000000000000000", "{around}");
    assert_eq!(around["no_new_privileges"], "1", "{around}");
    assert_eq!(around["cpu_limit"], json!([90, 91]), "{around}");
    #[cfg(unix)]
    {
        // The server's own user, which owns the scratch directory.
        assert_eq!(around["user"], rustix::process::getuid().as_raw());
        assert_eq!(around["group"], rustix::process::getgid().as_raw());
    }
    // Its interfaces and its control group's files are its runtime's to
    // show: one that keeps a kernel of its own, as gVisor does, shows what
    // that kernel has of them, which is neither.
    if engine.runtime.is_none() {
        // Its own loopback is the one interface it has up.
        assert_eq!(around["interfaces_up"], json!(["lo"]), "{around}");
        assert_eq!(around["memory_max"], (768_u64 << 20).to_string());
        assert_eq!(around["swap_max"], "0", "{around}");
        assert_eq!(around["pids_max"], "512", "{around}");
    }
    assert_eq!(seen["cwd"], CONTAINER_SCRATCH);
    // An init is the container's first process, so that a signal stops the
    // worker as it stops any process.
    assert_ne!(seen["pid"], 1, "{seen}");
    assert_eq!(
        pool.pool.posture().to_string().split(", ").count(),
        4,
        "{}",
        pool.pool.posture()
    );
    for held in [&pool.pool.posture().network, &pool.pool.posture().files] {
        assert!(held.to_string().starts_with("namespace"), "{held}");
    }
    assert!(pool.pool.posture().memory.to_string().starts_with("cgroup"));
    assert_eq!(pool.pool.posture().cpu.to_string(), "rlimit");
}

/// What a worker's container runs before its worker, in the test below: a
/// shell, which has no sandbox of its own. It tries the listener the test
/// keeps, on this machine's loopback and on its own address, says how each
/// went, lists the interfaces it has up, and then becomes the worker.
const UNSANDBOXED: &str = r#"
reach() {
    if timeout 5 bash -c "exec 3<>/dev/tcp/$1/$2" 2>>reach.errors; then
        echo "$1 reached"
    else
        echo "$1 not reached"
    fi
}
{
    reach 127.0.0.1 "$1"
    reach "$0" "$1"
    for flags in /sys/class/net/*/flags; do
        if (( $(cat "$flags") & 1 )); then basename "$(dirname "$flags")"; fi
    done
} >reach.txt
exec quantforge worker
"#;

/// An address of this machine's that is not its loopback: the one a
/// packet for another network would leave from. Nothing is sent.
fn own_address() -> String {
    let socket = UdpSocket::bind("0.0.0.0:0").expect("a socket");
    socket.connect("192.0.2.1:9").expect("a route");
    socket.local_addr().expect("its address").ip().to_string()
}

#[test]
fn a_program_with_no_sandbox_of_its_own_reaches_no_one_from_a_workers_container() {
    let Some(engine) = tested() else { return };
    let listener = TcpListener::bind("0.0.0.0:0").expect("a listener");
    let port = listener.local_addr().expect("its address").port();
    let address = own_address();
    // From this machine the listener is reached on both addresses.
    for host in ["127.0.0.1", address.as_str()] {
        TcpStream::connect((host, port)).expect("a connection from this machine");
        listener.accept().expect("the connection");
    }
    let parent = tempfile::tempdir().expect("a directory");
    let pool = WorkerPool::start(PoolConfig {
        program: WorkerProgram {
            path: "/bin/bash".into(),
            args: vec![
                "-c".into(),
                UNSANDBOXED.into(),
                address.clone().into(),
                port.to_string().into(),
            ],
            env: Vec::new(),
        },
        profile: WorkerProfile::Container(engine.clone()),
        size: 1,
        limits: roomy(),
        mode: WorkerMode::Synthetic { runtime: runtime() },
        scratch_parent: parent.path().to_path_buf(),
    })
    .expect("a started pool");
    // The worker is ready, so the shell before it has said what it found,
    // in the scratch directory the two share.
    let scratch = until("the worker's scratch directory", || {
        std::fs::read_dir(pool.scratch_root())
            .ok()?
            .flatten()
            .map(|entry| entry.path())
            .next()
    });
    let found = std::fs::read_to_string(scratch.join("reach.txt")).expect("what it found");
    // Neither address, and no interface up but a loopback of its own. A
    // runtime that keeps a kernel of its own lists none at all.
    let up = if engine.runtime.is_none() { "lo\n" } else { "" };
    assert_eq!(
        found,
        format!("127.0.0.1 not reached\n{address} not reached\n{up}")
    );
    let errors = std::fs::read_to_string(scratch.join("reach.errors")).expect("how each failed");
    // Its own loopback, where no one listens, and no way to any other.
    assert!(errors.contains("Connection refused"), "{errors}");
    assert!(errors.contains("Network is unreachable"), "{errors}");
    listener.set_nonblocking(true).expect("a listener to ask");
    let reached = listener.accept().map(drop);
    assert_eq!(
        reached.expect_err("no connection").kind(),
        std::io::ErrorKind::WouldBlock
    );
    // And the worker after it runs its job as any other.
    let ran = pool.execute(
        input(r#"workload = "inspect""#, candles(1)),
        &Cancel::new(),
        &unread(),
    );
    assert_eq!(report(&ran)["around"]["root_read_only"], true);
    pool.stop();
}

#[test]
fn no_container_outlives_its_worker_however_the_worker_ends() {
    let Some(engine) = tested() else { return };
    let pool = Pool::start(1, roomy());
    let before = names(&settled(&engine, &pool, 1));

    // A job that ends: its container goes, and the next worker has another.
    let ran = pool.run(input(r#"workload = "report""#, candles(3)));
    assert_eq!(report(&ran)["bars"], 3);
    let after = until("another container in the place of the job's", || {
        let found = names(&containers_of(&engine, pool.pool.scratch_root()));
        (found.len() == 1 && found != before).then_some(found)
    });

    // A job that is cancelled.
    let held = input(r#"workload = "sleep""#, candles(1));
    let job = held.job_id.to_string();
    let cancel = Cancel::new();
    std::thread::scope(|scope| {
        let running = scope.spawn(|| pool.pool.execute(held, &cancel, &unread()));
        pool.worker_of(&job);
        cancel.cancel();
        let ran = running.join().expect("the run");
        assert_eq!(ran.outcome, WorkerOutcome::Cancelled);
    });
    let after_cancel = until(
        "another container in the place of the cancelled job's",
        || {
            let found = names(&containers_of(&engine, pool.pool.scratch_root()));
            (found.len() == 1 && found != after).then_some(found)
        },
    );

    // A worker whose engine's client is killed from outside, which leaves
    // its container running: the server kills that by its name.
    let held = input(r#"workload = "sleep""#, candles(1));
    let job = held.job_id.to_string();
    std::thread::scope(|scope| {
        let running = scope.spawn(|| pool.run(held));
        kill(pool.worker_of(&job));
        let ran = running.join().expect("the run");
        assert_eq!(failure(&ran).0, ErrorCode::Internal);
    });
    until(
        "another container in the place of the killed client's",
        || {
            let found = names(&containers_of(&engine, pool.pool.scratch_root()));
            (found.len() == 1 && found != after_cancel).then_some(found)
        },
    );

    // And a pool that stops leaves none.
    let root = pool.pool.scratch_root().to_path_buf();
    drop(pool);
    until("the pool's last container to go", || {
        containers_of(&engine, &root).is_empty().then_some(())
    });
}

/// What a worker's container runs in the test below: a worker whose input
/// never ends. It reads the frames of its server through a pipe that a
/// second writer holds open for good, so that it finds no end of its input
/// once its engine's client has gone, as a job that means to run on would
/// see to. The first writer is told to read the container's own input: a
/// shell gives a command it leaves running an empty one otherwise.
const DEAF_TO_ITS_END: &str = r#"
mkfifo input
cat <&0 >input &
tail -f /dev/null >input &
exec quantforge worker <input
"#;

#[test]
fn a_container_whose_client_was_killed_is_killed_by_its_name_though_its_worker_runs_on() {
    let Some(engine) = tested() else { return };
    let parent = tempfile::tempdir().expect("a directory");
    let pool = WorkerPool::start(PoolConfig {
        program: WorkerProgram {
            path: "/bin/bash".into(),
            args: vec!["-c".into(), DEAF_TO_ITS_END.into()],
            env: Vec::new(),
        },
        profile: WorkerProfile::Container(engine.clone()),
        size: 1,
        limits: roomy(),
        mode: WorkerMode::Synthetic { runtime: runtime() },
        scratch_parent: parent.path().to_path_buf(),
    })
    .expect("a started pool");
    let root = pool.scratch_root().to_path_buf();
    let held = input(r#"workload = "sleep""#, candles(1));
    let job = held.job_id.to_string();
    let before = std::thread::scope(|scope| {
        let running = scope.spawn(|| pool.execute_last(held, &Cancel::new(), &unread()));
        let client = until("the job's worker", || {
            let running = pool.running();
            running
                .into_iter()
                .find(|running| running.job_id == job)
                .map(|running| running.pid)
        });
        let before = names(&containers_of(&engine, &root));
        assert_eq!(before.len(), 1, "{before:?}");
        // The engine's client goes, and its container stays: the worker in
        // it sleeps on, and nothing tells it that its server has gone.
        kill(client);
        let ran = running.join().expect("the run");
        assert_eq!(failure(&ran).0, ErrorCode::Internal);
        before
    });
    // The server asked the engine to kill it by its name, which is all
    // that ends it.
    until("the killed client's container to go", || {
        let left = names(&containers_of(&engine, &root));
        left.iter().all(|name| !before.contains(name)).then_some(())
    });
    pool.stop();
}

#[test]
fn an_image_that_is_not_there_fails_the_pool_in_the_engines_own_words_and_is_never_pulled() {
    let Some(engine) = tested() else { return };
    let parent = tempfile::tempdir().expect("a directory");
    let missing = "quantforge-worker-no-such-image:none";
    let failed = WorkerPool::start(PoolConfig {
        program: program(),
        profile: WorkerProfile::Container(ContainerProfile {
            image: missing.to_string(),
            ..engine
        }),
        size: 1,
        limits: roomy(),
        mode: WorkerMode::Synthetic { runtime: runtime() },
        scratch_parent: parent.path().to_path_buf(),
    })
    .expect_err("no image, no pool");
    let said = failed.to_string();
    assert!(
        said.starts_with("the worker stopped as it started (exit status: 125): "),
        "{said}"
    );
    assert!(said.contains(missing), "{said}");
    assert_eq!(
        std::fs::read_dir(parent.path())
            .expect("the directory")
            .count(),
        0,
        "a scratch directory was left"
    );
}

#[test]
fn an_engine_that_is_not_there_fails_the_pool_and_says_which_and_what_to_do() {
    let parent = tempfile::tempdir().expect("a directory");
    let engine = parent.path().join("no-such-engine");
    let failed = WorkerPool::start(PoolConfig {
        program: WorkerProgram::binary_in_image(),
        profile: WorkerProfile::Container(ContainerProfile {
            engine: engine.clone(),
            image: "quantforge-worker:0.3".to_string(),
            runtime: None,
        }),
        size: 2,
        limits: roomy(),
        mode: WorkerMode::NoRuntime,
        scratch_parent: parent.path().to_path_buf(),
    })
    .expect_err("no engine, no pool");
    assert_eq!(failed.kind(), std::io::ErrorKind::NotFound);
    let said = failed.to_string();
    assert!(
        said.starts_with(&format!(
            "the container engine {} could not be started (",
            engine.display()
        )) && said.ends_with("): install it, or name another with --worker-engine"),
        "{said}"
    );
    // Nothing is left of a pool that never started: not a scratch directory.
    assert_eq!(
        std::fs::read_dir(parent.path())
            .expect("the directory")
            .count(),
        0
    );
    // What no engine could be handed is refused before one is looked for.
    let refused = WorkerPool::start(PoolConfig {
        program: WorkerProgram::binary_in_image(),
        profile: WorkerProfile::Container(ContainerProfile {
            engine,
            image: "--privileged".to_string(),
            runtime: None,
        }),
        size: 1,
        limits: roomy(),
        mode: WorkerMode::NoRuntime,
        scratch_parent: parent.path().to_path_buf(),
    })
    .expect_err("no image");
    assert_eq!(refused.kind(), std::io::ErrorKind::InvalidInput);
    assert_eq!(
        refused.to_string(),
        r#""--privileged" is no image a container engine could be given"#
    );
}

/// The profile the run tests is the one every pool of `support` starts in.
#[test]
fn the_run_says_which_profile_it_tests_and_every_pool_starts_in_it() {
    let pool = Pool::start(1, roomy());
    assert_eq!(pool.pool.profile(), &profile());
}
