//! What every test here builds: a pool of real workers in the synthetic
//! mode, bundles whose parameters name a workload, the jobs that run them,
//! and what they answer.
//!
//! The workers are processes of this build's binary, unless
//! `QUANTFORGE_TEST_WORKER_PROFILE` is `container`: then each is started in
//! a container of the image `QUANTFORGE_TEST_WORKER_IMAGE` names, which
//! holds this build's binary, by the engine `QUANTFORGE_TEST_WORKER_ENGINE`
//! names, `docker` unless it names another, on the runtime
//! `QUANTFORGE_TEST_WORKER_RUNTIME` names where it names one.
//! `scripts/container-profile-check.sh` builds the image and sets them.

use std::sync::OnceLock;
use std::time::Duration;

use quantforge::protocol::bundle::{Bundle, BundleLimits, Runtime};
use quantforge::protocol::jobs::{self, JobSubmission};
use quantforge::protocol::{ErrorBody, ErrorCode, Limit};
use quantforge::server::{
    Cancel, ContainerProfile, DEFAULT_WORKER_ENGINE, Execution, Guard, JobInput, JobLog, LogLimits,
    PoolConfig, WORKER_COMMAND, WorkerLimits, WorkerMode, WorkerOutcome, WorkerPool, WorkerProfile,
    WorkerProgram,
};
use quantforge::{Candle, JobId, TimestampMs};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

/// 2026-10-20T00:00:00Z.
pub(crate) const T: TimestampMs = 1_792_454_400_000;
pub(crate) const MINUTE: TimestampMs = 60_000;

/// The profile the tests' pools start their workers in: `container`, or
/// unset or empty for processes.
pub(crate) const WORKER_PROFILE: &str = "QUANTFORGE_TEST_WORKER_PROFILE";
/// The image the container profile's workers run in.
pub(crate) const WORKER_IMAGE: &str = "QUANTFORGE_TEST_WORKER_IMAGE";
/// The engine that starts them, `docker` unless it names another.
pub(crate) const WORKER_ENGINE: &str = "QUANTFORGE_TEST_WORKER_ENGINE";
/// The runtime that runs them, the engine's own unless it names one.
pub(crate) const WORKER_RUNTIME: &str = "QUANTFORGE_TEST_WORKER_RUNTIME";

/// What a variable of the tests' own holds, an empty one as unset.
fn told(variable: &str) -> Option<String> {
    std::env::var(variable).ok().filter(|told| !told.is_empty())
}

/// How the tests' pools start their workers: as processes, or each in a
/// container, as the run was told. A profile no test knows fails the test.
pub(crate) fn profile() -> WorkerProfile {
    match told(WORKER_PROFILE).as_deref() {
        None | Some("process") => WorkerProfile::Process,
        Some("container") => WorkerProfile::Container(ContainerProfile {
            engine: told(WORKER_ENGINE)
                .unwrap_or_else(|| DEFAULT_WORKER_ENGINE.to_string())
                .into(),
            image: told(WORKER_IMAGE).unwrap_or_else(|| {
                panic!("{WORKER_PROFILE} is container, and {WORKER_IMAGE} names no image")
            }),
            runtime: told(WORKER_RUNTIME),
        }),
        Some(other) => panic!("{WORKER_PROFILE} is {other:?}: `container`, or unset"),
    }
}

/// The container profile the run was told to test, if it was.
pub(crate) fn container() -> Option<ContainerProfile> {
    match profile() {
        WorkerProfile::Process => None,
        WorkerProfile::Container(profile) => Some(profile),
    }
}

/// The binary under test, as a worker: this build's, or in a container the
/// one its image holds, which is this build's too.
pub(crate) fn program() -> WorkerProgram {
    match profile() {
        WorkerProfile::Process => process_program(),
        WorkerProfile::Container(_) => WorkerProgram::binary_in_image(),
    }
}

/// This build's binary on this machine, as a worker that is a process.
pub(crate) fn process_program() -> WorkerProgram {
    WorkerProgram {
        path: env!("CARGO_BIN_EXE_quantforge").into(),
        args: vec![WORKER_COMMAND.into()],
        env: Vec::new(),
    }
}

/// The runtime the synthetic workers say they offer, which admits the
/// tests' bundles.
pub(crate) fn runtime() -> Runtime {
    serde_json::from_str(r#"{"engine":"0.3.0","python":"3.12","packages":{}}"#).expect("a runtime")
}

/// Set to `1` where the workers' sandbox has to hold, as on CI's Linux legs
/// (`docs/ci.md`): a test that would skip because the workers enforce no
/// such guard here fails instead, so that no run passes for a sandbox that
/// was never there.
pub(crate) const SANDBOX_REQUIRED: &str = "QUANTFORGE_TEST_SANDBOX_REQUIRED";

/// Whether `guard`, `what` it is, holds. Where it does not, a test of it
/// has nothing to hold the workers to and skips, saying so; where the
/// sandbox has to hold, it fails instead.
pub(crate) fn holds(guard: &Guard, what: &str) -> bool {
    let Guard::Unenforced { why } = guard else {
        return true;
    };
    assert!(
        std::env::var(SANDBOX_REQUIRED).ok().as_deref() != Some("1"),
        "the workers enforce no {what} here ({why}), and {SANDBOX_REQUIRED} says the sandbox \
         has to hold"
    );
    eprintln!("skipping: the workers enforce no {what} here: {why}");
    false
}

/// Whether `mechanism`, the worker's own `seccomp` or `landlock`, is among
/// what holds `guard`: a container holds a guard by itself, and names the
/// worker's own mechanism after its own where that holds too.
pub(crate) fn enforced_by(guard: &Guard, mechanism: &str) -> bool {
    matches!(guard, Guard::Enforced { by } if by.split('+').any(|by| by == mechanism))
}

/// Whether the worker's own `mechanism` is among what holds `guard`. A
/// test of what only that mechanism answers skips where it is not on, or
/// fails where the sandbox has to hold, as `holds` does.
pub(crate) fn holds_by(guard: &Guard, mechanism: &str, what: &str) -> bool {
    if enforced_by(guard, mechanism) {
        return true;
    }
    assert!(
        std::env::var(SANDBOX_REQUIRED).ok().as_deref() != Some("1"),
        "the workers enforce no {what} here ({guard:?}), and {SANDBOX_REQUIRED} says the \
         sandbox has to hold"
    );
    eprintln!("skipping: the workers enforce no {what} here: {guard:?}");
    false
}

/// `text` as a TOML string, for a workload's parameter.
pub(crate) fn toml_string(text: &str) -> String {
    serde_json::to_string(text).expect("a string")
}

/// Limits a job runs into only when it means to.
pub(crate) fn roomy() -> WorkerLimits {
    WorkerLimits {
        cpu_secs: Some(120),
        memory_mib: Some(2048),
        wall_secs: Some(120),
    }
}

/// A started pool of workers in the synthetic mode, its scratch directories
/// in a directory of the test's own, stopped when dropped.
pub(crate) struct Pool {
    pub(crate) pool: WorkerPool,
    _parent: TempDir,
}

impl Pool {
    /// A pool in the profile the run tests.
    pub(crate) fn start(size: usize, limits: WorkerLimits) -> Self {
        Self::started(program(), profile(), size, limits)
    }

    /// A pool whose workers are processes whatever profile the run tests:
    /// for what a command's own worker is held to, which is always one.
    pub(crate) fn start_processes(size: usize, limits: WorkerLimits) -> Self {
        Self::started(process_program(), WorkerProfile::Process, size, limits)
    }

    fn started(
        program: WorkerProgram,
        profile: WorkerProfile,
        size: usize,
        limits: WorkerLimits,
    ) -> Self {
        let parent = tempfile::tempdir().expect("a directory");
        let pool = WorkerPool::start(PoolConfig {
            program,
            profile,
            size,
            limits,
            mode: WorkerMode::Synthetic { runtime: runtime() },
            scratch_parent: parent.path().to_path_buf(),
        })
        .expect("a started pool");
        Self {
            pool,
            _parent: parent,
        }
    }

    /// Runs `input` to its end.
    pub(crate) fn run(&self, input: JobInput) -> Execution {
        self.pool.execute(input, &Cancel::new(), &unread())
    }

    /// Runs `input` to its end, and answers what it wrote to a log that
    /// keeps `limits` of it.
    pub(crate) fn run_logged(&self, input: JobInput, limits: LogLimits) -> (Execution, JobLog) {
        let log = JobLog::new(limits);
        let execution = self.pool.execute(input, &Cancel::new(), &log);
        (execution, log)
    }

    /// The directory the pool keeps its scratch directories under.
    pub(crate) fn parent(&self) -> &std::path::Path {
        self._parent.path()
    }

    /// The job's worker, once it runs one, waiting up to ten seconds.
    pub(crate) fn worker_of(&self, job: &str) -> u32 {
        until(&format!("a worker running {job}"), || {
            self.pool
                .running()
                .into_iter()
                .find(|running| running.job_id == job)
                .map(|running| running.pid)
        })
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.pool.stop();
    }
}

/// A log for a job whose log no test reads.
pub(crate) fn unread() -> JobLog {
    JobLog::new(LogLimits::default())
}

/// `check`'s answer once it has one, or a failed test after ten seconds.
pub(crate) fn until<T>(what: &str, check: impl FnMut() -> Option<T>) -> T {
    until_within(Duration::from_secs(10), what, check)
}

/// `check`'s answer once it has one, or a failed test after `patience`.
pub(crate) fn until_within<T>(
    patience: Duration,
    what: &str,
    mut check: impl FnMut() -> Option<T>,
) -> T {
    let deadline = std::time::Instant::now() + patience;
    loop {
        if let Some(found) = check() {
            return found;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no {what} within {} seconds",
            patience.as_secs()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A bundle whose strategy is the synthetic workload `params`, a TOML
/// table body such as `workload = "spin"`, names.
pub(crate) fn bundle(params: &str) -> Bundle {
    let manifest = format!(
        "format = 1\nentry = \"strategy.py:Hold\"\nengine = \">=0.3.0, <0.4.0\"\n\
         python = \"3.12\"\n\n[params]\n{params}\n"
    );
    Bundle::from_files(
        [
            ("quantforge.toml", manifest.as_str()),
            ("strategy.py", "class Hold:\n    pass\n"),
        ],
        &BundleLimits::default(),
    )
    .expect("a bundle")
}

/// `count` `1m` candles from `T`, their decimals of several scales.
pub(crate) fn candles(count: i64) -> Vec<Candle> {
    (0..count)
        .map(|i| {
            let close = Decimal::new(100_000 + i, u32::try_from(i % 4).expect("a scale"));
            Candle {
                open_time_ms: T + i * MINUTE,
                close_time_ms: T + (i + 1) * MINUTE - 1,
                open: close,
                high: close,
                low: close,
                close,
                volume: Decimal::new(50_000_000, 8),
                trades: (i % 3 != 0).then(|| u64::try_from(i).expect("a count")),
            }
        })
        .collect()
}

/// The SHA-256 of the candles as text, one line each, every decimal with
/// its scale, as the `report` workload takes it.
pub(crate) fn digest(candles: &[Candle]) -> String {
    let mut hash = Sha256::new();
    for candle in candles {
        hash.update(format!(
            "{} {} {} {} {} {} {} {:?}\n",
            candle.open_time_ms,
            candle.close_time_ms,
            candle.open,
            candle.high,
            candle.low,
            candle.close,
            candle.volume,
            candle.trades
        ));
    }
    hex::encode(hash.finalize())
}

/// A job running the workload `params` names on `candles`.
pub(crate) fn input(params: &str, candles: Vec<Candle>) -> JobInput {
    let bundle = bundle(params);
    let last = candles.last().map_or(T, |candle| candle.open_time_ms);
    let submission: JobSubmission = serde_json::from_value(json!({
        "bundle": bundle.code_hash().to_string(),
        "data": {
            "exchange": "binance",
            "category": "spot",
            "symbol": "BTCUSDT",
            "interval": "1m",
            "start_open_ms": T,
            "end_open_ms": last,
        },
        "backtest": {"initial_cash": "10000", "fee_bps": "10", "close_out_at_end": true},
    }))
    .expect("a submission");
    JobInput {
        job_id: jobs::JobId::new(JobId::generate().as_str()).expect("a job id"),
        submission,
        bundle,
        candles,
    }
}

/// The report a job answered.
pub(crate) fn report(execution: &Execution) -> Value {
    let WorkerOutcome::Succeeded(results) = &execution.outcome else {
        panic!("a succeeded job, not {:?}", execution.outcome);
    };
    let [result] = results.as_slice() else {
        panic!("one result, not {results:?}");
    };
    assert_eq!(result.reference.name, "report");
    assert_eq!(result.reference.media_type, "application/json");
    assert_eq!(
        result.reference.size_bytes,
        u64::try_from(result.bytes.len()).expect("a size")
    );
    let digest: [u8; 32] = Sha256::digest(&result.bytes).into();
    assert_eq!(
        result.reference.hash.to_string(),
        format!("sha256:{}", hex::encode(digest))
    );
    serde_json::from_slice(&result.bytes).expect("a JSON report")
}

/// How a job that failed failed.
pub(crate) fn failure(execution: &Execution) -> (ErrorCode, String) {
    match &execution.outcome {
        WorkerOutcome::Failed(ErrorBody { code, message, .. }) => (*code, message.clone()),
        other => panic!("a failed job, not {other:?}"),
    }
}

/// The limit a failed job's failure names, or `None` where it names none.
pub(crate) fn named_limit(execution: &Execution) -> Option<Limit> {
    match &execution.outcome {
        WorkerOutcome::Failed(error) => error.limit.clone(),
        other => panic!("a failed job, not {other:?}"),
    }
}

/// The names of the environment a worker gets: its scratch directory as its
/// temporary directory.
pub(crate) fn worker_env() -> Vec<&'static str> {
    if cfg!(windows) {
        vec!["TEMP", "TMP"]
    } else {
        vec!["TMPDIR"]
    }
}

/// What a container's engine sets in every container it starts, whatever
/// starts it: where its programs are, its user's directory, its name, and,
/// from Podman, that it is one.
const OF_THE_ENGINE: [&str; 4] = ["HOME", "HOSTNAME", "PATH", "container"];

/// The names of the variables the image of the container profile under
/// test sets for whatever runs in it, as its engine reads them out of the
/// image: none where the run tests processes.
fn of_the_image() -> &'static [String] {
    static NAMES: OnceLock<Vec<String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let Some(profile) = container() else {
            return Vec::new();
        };
        let asked = std::process::Command::new(&profile.engine)
            .args(["image", "inspect", "--format", "{{json .Config.Env}}"])
            .arg(&profile.image)
            .output()
            .expect("the engine runs");
        assert!(asked.status.success(), "{asked:?}");
        let set: Option<Vec<String>> =
            serde_json::from_slice(&asked.stdout).expect("the image's variables");
        set.unwrap_or_default()
            .into_iter()
            .filter_map(|pair| pair.split_once('=').map(|(name, _)| name.to_string()))
            .collect()
    })
}

/// The names of the environment an `inspect` report saw, but the one
/// CoreFoundation sets as a macOS process that links it starts, which holds
/// the user's text encoding and was given by no one; and in a container
/// but those its engine sets in every one and those its image sets, which
/// are the image's own and none of the server's.
pub(crate) fn given_env(seen: &Value) -> Vec<&str> {
    let in_container = container().is_some();
    seen["env"]
        .as_array()
        .expect("the names")
        .iter()
        .filter_map(Value::as_str)
        .filter(|name| !(cfg!(target_os = "macos") && *name == "__CF_USER_TEXT_ENCODING"))
        .filter(|name| !(in_container && OF_THE_ENGINE.contains(name)))
        .filter(|name| !of_the_image().iter().any(|set| set == name))
        .collect()
}

/// The worker an `inspect` report came from: its process, on the machine
/// it saw itself on. Two workers that are processes of one machine differ
/// in the first, and two in containers in the second, where each is one of
/// the first processes of a machine of its own.
pub(crate) fn worker_id(seen: &Value) -> Value {
    json!([seen["host"], seen["pid"]])
}

/// Kills the process `pid` from outside, as an operator or the system
/// might.
pub(crate) fn kill(pid: u32) {
    assert!(try_kill(pid), "process {pid} was not killed");
}

/// Kills the process `pid` from outside, and says whether it did: a process
/// that has just gone by itself is none to kill.
pub(crate) fn try_kill(pid: u32) -> bool {
    let pid = pid.to_string();
    #[cfg(unix)]
    let (tool, arguments) = ("kill", ["-s", "KILL", pid.as_str()]);
    #[cfg(windows)]
    let (tool, arguments) = ("taskkill", ["/F", "/PID", pid.as_str()]);
    std::process::Command::new(tool)
        .args(arguments)
        .status()
        .is_ok_and(|status| status.success())
}

/// Whether the process `pid` still runs.
#[cfg(unix)]
pub(crate) fn alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}
