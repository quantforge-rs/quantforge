//! `trade run` before its strategy starts, in dry-run and in live mode: the
//! engine is in the command and the strategy in a worker that is the
//! interpreter `--python` names. The interpreter is named by its flag or by
//! `QF_PYTHON` before the store is opened; every other flag is checked and
//! the strategy read before the exchange is asked anything; and, on each
//! backend and in each mode, an interpreter that is no worker of this build
//! is named with what to install before any run is recorded. And the gates
//! of a live run: without `--yes` a preview that names the strategy by its
//! entry, with nothing started; with it the credentials, asked for before a
//! worker starts; and a store that can keep its commits. What a run then
//! does, its strategy in the crate's stand-in for an interpreter, is
//! [`crate::offline`]'s and [`crate::backends`]'. With a real one it is the
//! Python package's suite's (`test_cli_trade.py`), and the library's part of
//! it `tests/workers/session.rs`'s and `tests/live_engine.rs`'s.

use std::path::Path;
use std::sync::OnceLock;

use quantforge::protocol::bundle::Runtime;
use quantforge::server::{Guard, StrategyWorker, WORKER_COMMAND, WorkerMode, WorkerProgram};
use quantforge::{
    ENGINE_VERSION, ExchangeId, Interval, MarketId, RunJournalStore, StoreControl, Symbol,
};

use crate::harness::{
    FAKE_API_KEY, FAKE_API_SECRET, TestBed, cli_cmd, isolated_cmd, on_each_backend,
};
use crate::remote::stdout_lines;
use crate::stand_in::{self, ENTRY};

/// What a live run asks for once it is confirmed, where it has none.
const NO_CREDENTIALS: &str = "trade run --mode live requires exchange credentials: pass \
     --api-key and --api-secret, or set QF_API_KEY and QF_API_SECRET";

/// A base URL nothing answers on: a run that reached its exchange fails on
/// a refused connection, and says so. Every command here is given it, and
/// a bound on its loop, so that one a refusal no longer stops fails here
/// at once, where it would otherwise poll a real exchange for good.
const NOWHERE: &str = "http://127.0.0.1:9/";

/// A run on BTCUSDT, bounded and sent nowhere, its strategy yet to be named.
const RUN: [&str; 8] = [
    "--base-url",
    NOWHERE,
    "trade",
    "run",
    "--symbol",
    "BTCUSDT",
    "--max-loops",
    "1",
];

/// The strategy's own flags, which name no interpreter.
fn bundle() -> Vec<String> {
    stand_in::bundle(&stand_in::params(&[3], &[4]))
}

/// The flags of a run of that strategy on BTCUSDT, in dry-run unless a test
/// adds a mode.
fn strategy_args() -> Vec<String> {
    let mut args = RUN[2..].iter().map(ToString::to_string).collect::<Vec<_>>();
    args.extend(bundle());
    args
}

/// Why a worker says a guard does not hold, where a host can know it before
/// it starts one.
const KNOWN_BEFORE: [&str; 2] = [
    "this kernel has no Landlock",
    "this build has no seccomp filter for",
];

/// What the preview of a live run adds on a system where the strategy's
/// worker has no sandbox, which is every system but Linux, and a Linux whose
/// kernel lacks a guard: known before a worker starts, and so said before
/// the operator confirms.
const UNGUARDED: &str = "note: the strategy's worker is not sandboxed on this system: the \
     strategy reaches what its user reaches, which can include the exchange credentials; trade \
     live only with a strategy you trust with the account";

/// Whether the gate has to say that a worker has no sandbox on this system:
/// what a host can know before it starts one. Off Linux no worker has one.
/// On Linux a worker of this build is started, with no strategy, and says
/// why a guard does not hold: a kernel without Landlock and a CPU this
/// build has no seccomp filter for are known before a worker starts. A
/// guard that a kernel refuses only as the worker puts it on is not, and is
/// for the run's warning to say, not for the gate.
fn no_sandbox_is_known() -> bool {
    static HELD: OnceLock<bool> = OnceLock::new();
    *HELD.get_or_init(|| {
        if !cfg!(target_os = "linux") {
            return true;
        }
        let scratch = tempfile::tempdir().expect("a directory");
        let program = WorkerProgram {
            path: env!("CARGO_BIN_EXE_quantforge").into(),
            args: vec![WORKER_COMMAND.into()],
            env: Vec::new(),
        };
        let runtime: Runtime =
            serde_json::from_str(r#"{"engine":"0.3.0","python":"3.12","packages":{}}"#)
                .expect("a runtime");
        let worker =
            StrategyWorker::start(&program, &WorkerMode::Synthetic { runtime }, scratch.path())
                .expect("a started worker");
        let posture = worker.posture();
        [&posture.files, &posture.network].into_iter().any(|guard| {
            matches!(guard, Guard::Unenforced { why } if KNOWN_BEFORE.iter().any(|reason| why.starts_with(reason)))
        })
    })
}

/// What `trade run --mode live` prints without `--yes` where no terminal
/// asks: the run it would start, of the strategy `named`, sent to `url`,
/// with the notes of the flags given and of a system without a sandbox.
fn preview(named: &str, url: &str, note: &[&str]) -> Vec<String> {
    let mut lines = vec![
        "refusing to start live trading without --yes".to_string(),
        format!("would run strategy {named} on binance_spot BTCUSDT 1m"),
        format!("with REAL orders via {url}"),
    ];
    lines.extend(note.iter().map(ToString::to_string));
    if no_sandbox_is_known() {
        lines.push(UNGUARDED.to_string());
    }
    lines.push("re-run with --yes to confirm, or use --mode dry-run".to_string());
    lines
}

/// What `dir` holds.
fn held(dir: &Path) -> usize {
    std::fs::read_dir(dir).expect("the directory").count()
}

/// A file that is there and is no Python: this build's binary, which
/// refuses an interpreter's flags as it starts.
fn no_python() -> &'static str {
    env!("CARGO_BIN_EXE_quantforge")
}

fn market() -> MarketId {
    MarketId::new(
        ExchangeId::BinanceSpot,
        Symbol::new("BTCUSDT").expect("a symbol"),
        Interval::M1,
    )
}

/// Without `--yes`, where no terminal asks, a live run is previewed and
/// the command exits 0: the strategy by its entry, the name its run would
/// be recorded under, whether a flag names it or its directory's own
/// manifest; the endpoint, marked where it is a production one; and a note
/// for each thing the operator has to know first. No worker is started,
/// nothing is asked of the exchange, and no run is recorded.
#[test]
fn a_live_run_without_yes_is_previewed_by_its_strategys_entry_and_starts_nothing() {
    const PRODUCTION: &str = "https://api.binance.com/";
    const NOTE: &str = "note: --bootstrap-enter may place an order on the first loop";
    const SERVER: &str = "http://reader:hunter@127.0.0.1:9/lab";
    const BARS: &str = "on bars from the QuantForge server at http://127.0.0.1:9/lab/, which \
         nothing checks against the exchange's";
    let bed = TestBed::new();
    let scratch = tempfile::tempdir().expect("a directory");
    // A directory with a manifest of its own names its strategy there.
    let bundled = tempfile::tempdir().expect("a directory");
    std::fs::write(bundled.path().join("mine.py"), "class Mine:\n    pass\n").expect("a file");
    std::fs::write(
        bundled.path().join("quantforge.toml"),
        "format = 1\nentry = \"mine.py:Mine\"\nengine = \">=0.1.0\"\npython = \"3.12\"\n",
    )
    .expect("a manifest");
    let bundled = bundled.path().to_str().expect("a path");
    let of_a_file = bundle();
    let of_a_file: Vec<&str> = of_a_file.iter().map(String::as_str).collect();
    let run = |url: &str, strategy: &[&str], extra: &[&str], credentials: bool| {
        let mut cmd = cli_cmd(&bed, "error");
        for variable in ["TMPDIR", "TMP", "TEMP"] {
            cmd.env(variable, scratch.path());
        }
        if credentials {
            cmd.env("QF_API_KEY", FAKE_API_KEY)
                .env("QF_API_SECRET", FAKE_API_SECRET);
        }
        cmd.args(["--base-url", url, "trade", "run", "--symbol", "BTCUSDT"])
            .args(["--max-loops", "1", "--mode", "live"])
            .args(strategy)
            .args(["--python", no_python()])
            .args(extra);
        let output = cmd.output().expect("a run");
        assert_eq!(output.status.code(), Some(0), "{strategy:?}: {output:?}");
        assert!(output.stderr.is_empty(), "{strategy:?}: {output:?}");
        stdout_lines(&output)
    };

    for credentials in [false, true] {
        assert_eq!(
            run(NOWHERE, &of_a_file, &[], credentials),
            preview(ENTRY, NOWHERE, &[])
        );
    }
    assert_eq!(
        run(NOWHERE, &["--strategy", bundled], &[], false),
        preview("mine.py:Mine", NOWHERE, &[])
    );
    // The note of an order on the first loop comes before the sandbox's. A
    // production endpoint is marked, and never contacted.
    assert_eq!(
        run(NOWHERE, &of_a_file, &["--bootstrap-enter"], false),
        preview(ENTRY, NOWHERE, &[NOTE])
    );
    assert_eq!(
        run(PRODUCTION, &of_a_file, &[], false),
        preview(ENTRY, &format!("{PRODUCTION} (PRODUCTION)"), &[])
    );
    // A run on another instance's bars says whose they are, right after
    // where its orders go and without the password a URL can carry: by the
    // flag, or by the variable where the flag is left out. The server is
    // not asked anything either.
    assert_eq!(
        run(
            NOWHERE,
            &of_a_file,
            &["--data-source", SERVER, "--bootstrap-enter"],
            false
        ),
        preview(ENTRY, NOWHERE, &[BARS, NOTE])
    );
    let exported = cli_cmd(&bed, "error")
        .env("QF_DATA_SOURCE", SERVER)
        .args(["--base-url", NOWHERE, "trade", "run", "--symbol", "BTCUSDT"])
        .args(["--max-loops", "1", "--mode", "live"])
        .args(&of_a_file)
        .args(["--python", no_python()])
        .output()
        .expect("a run");
    assert_eq!(exported.status.code(), Some(0), "{exported:?}");
    assert_eq!(stdout_lines(&exported), preview(ENTRY, NOWHERE, &[BARS]));

    // Nothing was started and nothing recorded.
    assert_eq!(held(scratch.path()), 0, "a worker's scratch directory");
    let store = bed.store();
    for named in [ENTRY, "mine.py:Mine"] {
        assert!(
            store
                .latest_run_for_market(&market(), named)
                .expect("lookup")
                .is_none(),
            "{named}: a run was recorded"
        );
    }
}

/// Confirmed, a live run asks for its credentials before its worker is
/// started: the interpreter named here is no worker, and a run that reached
/// it would say so.
#[test]
fn a_live_run_with_yes_needs_credentials_before_its_worker_starts() {
    let bed = TestBed::new();
    let scratch = tempfile::tempdir().expect("a directory");
    for (key, secret) in [
        (None, None),
        (Some(FAKE_API_KEY), None),
        (Some(" "), Some("x")),
    ] {
        let mut cmd = cli_cmd(&bed, "error");
        for variable in ["TMPDIR", "TMP", "TEMP"] {
            cmd.env(variable, scratch.path());
        }
        if let Some(key) = key {
            cmd.env("QF_API_KEY", key);
        }
        if let Some(secret) = secret {
            cmd.env("QF_API_SECRET", secret);
        }
        let output = cmd
            .args(["--base-url", NOWHERE])
            .args(strategy_args())
            .args(["--mode", "live", "--yes", "--python", no_python()])
            .args(["--run-id", "never-started"])
            .output()
            .expect("a run");
        assert_eq!(output.status.code(), Some(1), "{key:?}: {output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!("Error: {NO_CREDENTIALS}\n"),
            "{key:?}"
        );
        assert!(output.stdout.is_empty(), "{key:?}: {output:?}");
    }
    assert_eq!(held(scratch.path()), 0, "a worker's scratch directory");
    assert!(
        bed.store()
            .load_run_state("never-started")
            .expect("lookup")
            .is_none(),
        "a run that never started was recorded"
    );
}

/// A live run records what must survive: a store that cannot keep its
/// commits is refused as the context is built, before the confirmation is
/// looked at, while a dry run of the same strategy goes on to its worker.
#[cfg(unix)]
#[test]
fn a_live_run_refuses_a_store_that_cannot_keep_its_commits_and_a_dry_run_goes_on() {
    // A database whose VFS has no shared memory: asking for WAL there
    // leaves the journal as it was, and no error says so.
    const WEAK_DB: &str = "file:market.sqlite?vfs=unix-dotfile";
    let dir = tempfile::tempdir().expect("a directory");
    let run = |mode: &[&str]| {
        isolated_cmd()
            .current_dir(dir.path())
            .env("QF_API_KEY", FAKE_API_KEY)
            .env("QF_API_SECRET", FAKE_API_SECRET)
            .args(["--db", WEAK_DB, "--log-level", "error"])
            .args(["--base-url", NOWHERE])
            .args(strategy_args())
            .args(["--python", no_python()])
            .args(mode)
            .output()
            .expect("a run")
    };
    for mode in [vec!["--mode", "live"], vec!["--mode", "live", "--yes"]] {
        let output = run(&mode);
        assert_eq!(output.status.code(), Some(1), "{mode:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("storage cannot keep its commits: journal_mode is delete"),
            "{mode:?}: {stderr}"
        );
        assert!(output.stdout.is_empty(), "{mode:?}: {output:?}");
    }
    // The same strategy in dry-run is not held to it: it reaches its worker.
    let output = run(&[]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("did not start as a worker of this build"),
        "{stderr}"
    );
}

/// Each mode a run is asked for: dry-run, live mode as a script asks for
/// it, and live mode confirmed, the credentials in hand for all three.
const MODES: [&[&str]; 3] = [&[], &["--mode", "live"], &["--mode", "live", "--yes"]];

#[test]
fn a_run_names_its_strategys_interpreter_before_anything_is_opened() {
    let dir = tempfile::tempdir().expect("a directory");
    // In live mode too, where it comes before the preview and the
    // credentials: a run that could not start is not previewed.
    for mode in MODES {
        let output = isolated_cmd()
            .current_dir(dir.path())
            .env("QF_API_KEY", FAKE_API_KEY)
            .env("QF_API_SECRET", FAKE_API_SECRET)
            .args(["--log-level", "error", "--base-url", NOWHERE])
            .args(strategy_args())
            .args(mode)
            .output()
            .expect("a run");
        assert_eq!(output.status.code(), Some(1), "{mode:?}: {output:?}");
        // A run of the bot has no server to run its strategy on in its
        // place.
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            "Error: a Python strategy runs here in a Python interpreter with quantforge-py of \
             this release installed beside it, such as a virtualenv's bin/python: name it with \
             --python or QF_PYTHON\n",
            "{mode:?}"
        );
        assert!(output.stdout.is_empty(), "{mode:?}: {output:?}");
        assert_eq!(held(dir.path()), 0, "{mode:?}");
    }

    // Neither path is there: the refusal names the one that was read, the
    // flag's before its variable's, and comes before the store is created.
    let (flag, variable) = (
        dir.path().join("flag-python"),
        dir.path().join("env-python"),
    );
    for (given_flag, given_variable, named) in [
        (Some(&flag), Some(&variable), &flag),
        (None, Some(&variable), &variable),
        (Some(&flag), None, &flag),
    ] {
        for mode in MODES {
            let mut cmd = isolated_cmd();
            cmd.current_dir(dir.path())
                .args(["--log-level", "error", "--base-url", NOWHERE]);
            if let Some(path) = given_variable {
                cmd.env("QF_PYTHON", path);
            }
            cmd.args(strategy_args()).args(mode);
            if let Some(path) = given_flag {
                cmd.arg("--python").arg(path);
            }
            let output = cmd.output().expect("a run");
            assert_eq!(output.status.code(), Some(1), "{mode:?}: {output:?}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains(&format!(
                    "the Python interpreter for the strategy, {}, is not a file: set --python \
                     or QF_PYTHON to the interpreter of an environment that holds quantforge-py \
                     of this release, such as a virtualenv's bin/python",
                    named.display()
                )),
                "{mode:?}: {stderr}"
            );
            assert!(output.stdout.is_empty(), "{mode:?}: {output:?}");
            assert_eq!(held(dir.path()), 0, "a database was created");
        }
    }
}

/// An exported variable that is empty is still set: it names no
/// interpreter, and is no way to say there is none. Every `trade run` reads
/// it where its flag is absent.
#[test]
fn an_empty_python_variable_is_a_usage_error_and_never_no_interpreter() {
    let dir = tempfile::tempdir().expect("a directory");
    let output = isolated_cmd()
        .current_dir(dir.path())
        .env("QF_PYTHON", "")
        .args(RUN)
        .args(bundle())
        .output()
        .expect("a run");
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("a value is required for '--python <PATH>' but none was supplied"),
        "{stderr}"
    );
    assert_eq!(held(dir.path()), 0);
}

/// There is no strategy but the one a run names, whatever else it is given,
/// and the flags of the one the binary once had are no flags any more: a
/// script that still passes them is told so, in either mode, and trades
/// nothing in its place.
#[test]
fn a_trade_run_names_its_strategy_and_takes_none_of_the_released_windows() {
    const NO_STRATEGY: &str =
        "the following required arguments were not provided:\n  --strategy <STRATEGY>";
    let dir = tempfile::tempdir().expect("a directory");
    for (extra, said) in [
        (vec![], NO_STRATEGY),
        (vec!["--python", "python3"], NO_STRATEGY),
        (vec!["--entry", ENTRY], NO_STRATEGY),
        (vec!["--mode", "live", "--yes"], NO_STRATEGY),
        (
            vec!["--fast", "5", "--slow", "9"],
            "unexpected argument '--fast' found",
        ),
        (
            vec!["--strategy", stand_in::FILE, "--slow", "9"],
            "unexpected argument '--slow' found",
        ),
    ] {
        let output = isolated_cmd()
            .current_dir(dir.path())
            .args(RUN)
            .args(&extra)
            .output()
            .expect("a run");
        assert_eq!(output.status.code(), Some(2), "{extra:?}: {output:?}");
        // clap names the program as it was started: `quantforge.exe` on
        // Windows, in the refusals that are its own.
        let stderr =
            String::from_utf8_lossy(&output.stderr).replace("quantforge.exe", "quantforge");
        assert!(stderr.contains(said), "{extra:?}: {stderr}");
        assert!(
            stderr.contains("Usage: quantforge trade run"),
            "{extra:?}: {stderr}"
        );
    }
    assert_eq!(held(dir.path()), 0);
}

/// In live mode the checks come before the confirmation as well: a run
/// whose flags are refused is not previewed, and asks for no credential.
#[test]
fn every_flag_of_a_run_is_checked_before_the_exchange_is_asked_or_a_worker_starts() {
    let bed = TestBed::new();
    let strategy = stand_in::FILE;
    for (args, said) in [
        (
            vec![
                "--strategy",
                strategy,
                "--entry",
                ENTRY,
                "--quote-order-qty",
                "0",
            ],
            "--quote-order-qty must be greater than 0",
        ),
        (
            vec!["--strategy", strategy, "--entry", ENTRY, "--params", "long"],
            "--params must be TOML key = value pairs",
        ),
        (
            vec!["--strategy", strategy, "--entry", "on_bars:OnBars"],
            "--entry: invalid entry",
        ),
        (
            vec!["--strategy", strategy],
            "--entry must name the strategy, as in --entry on_bars.py:MyStrategy",
        ),
        (
            vec!["--strategy", "no-such.py", "--entry", "no-such.py:X"],
            "cannot read --strategy no-such.py",
        ),
        (
            vec!["--strategy", strategy, "--entry", ENTRY, "--interval", "7m"],
            "invalid interval",
        ),
        (
            vec![
                "--strategy",
                strategy,
                "--entry",
                ENTRY,
                "--data-source",
                "qf.example:9600",
            ],
            "--data-source: invalid server URL: a server's URL starts with http:// or https://",
        ),
    ] {
        for mode in MODES {
            let mut cmd = cli_cmd(&bed, "error");
            cmd.args(RUN)
                .args(["--python", no_python()])
                .args(&args)
                .args(mode);
            let output = cmd.output().expect("a run");
            assert_eq!(
                output.status.code(),
                Some(1),
                "{args:?} {mode:?}: {output:?}"
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains(said), "{args:?} {mode:?}: {stderr}");
            assert!(!stderr.contains("worker"), "{args:?} {mode:?}: {stderr}");
            assert!(
                !stderr.contains("credentials"),
                "{args:?} {mode:?}: {stderr}"
            );
            assert!(
                !stderr.contains("127.0.0.1:9"),
                "{args:?} {mode:?}: {stderr}"
            );
            assert!(output.stdout.is_empty(), "{args:?} {mode:?}: {output:?}");
        }
    }
    assert!(
        bed.store()
            .latest_run_for_market(&market(), ENTRY)
            .expect("lookup")
            .is_none()
    );
}

/// The strategy is built in its worker before the engine starts, so one
/// that cannot be built is refused in its own words before the exchange is
/// asked anything, in either mode, and no run is left behind recorded as
/// starting.
fn a_strategy_that_cannot_be_built_is_refused_before_any_request_and_records_no_run(bed: &TestBed) {
    for mode in [&[][..], &["--mode", "live", "--yes"][..]] {
        let output = cli_cmd(bed, "error")
            .env("QF_API_KEY", FAKE_API_KEY)
            .env("QF_API_SECRET", FAKE_API_SECRET)
            .args(RUN)
            .args(stand_in::with_params("fast=20"))
            .args(["--run-id", "never-started"])
            .args(mode)
            .output()
            .expect("a run");
        assert_eq!(output.status.code(), Some(1), "{mode:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("the strategy takes no fast=20"),
            "{mode:?}: {stderr}"
        );
        assert!(!stderr.contains("127.0.0.1:9"), "{mode:?}: {stderr}");
        assert!(
            bed.store()
                .load_run_state("never-started")
                .expect("lookup")
                .is_none(),
            "{mode:?}: a run that never started was recorded"
        );
    }
}

/// The worker is started, and the strategy built in it, before the engine
/// is: an interpreter that is no worker of this build is named with what to
/// install, its own last words beneath, and no run is recorded, nothing is
/// asked of the exchange, and nothing is left where workers keep their
/// scratch directories. A live run that passed its gates comes to the same
/// end as a dry run: the gates start no engine either.
fn an_interpreter_that_is_no_worker_of_this_build_is_named_before_a_run_is_recorded(bed: &TestBed) {
    for mode in [&[][..], &["--mode", "live", "--yes"][..]] {
        let scratch = tempfile::tempdir().expect("a directory");
        let mut cmd = cli_cmd(bed, "error");
        for variable in ["TMPDIR", "TMP", "TEMP"] {
            cmd.env(variable, scratch.path());
        }
        let output = cmd
            .env("QF_API_KEY", FAKE_API_KEY)
            .env("QF_API_SECRET", FAKE_API_SECRET)
            .args(["--base-url", NOWHERE])
            .args(strategy_args())
            .args(["--python", no_python(), "--run-id", "never-started"])
            .args(mode)
            .output()
            .expect("a run");
        assert_eq!(output.status.code(), Some(1), "{mode:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!(
                "the Python interpreter {} did not start as a worker of this build: install \
                 the quantforge-py of this release, {ENGINE_VERSION}, in its environment, or \
                 name the interpreter of an environment that holds it with --python or QF_PYTHON",
                no_python()
            )),
            "{mode:?}: {stderr}"
        );
        assert!(
            stderr.contains("the worker stopped as it started"),
            "{mode:?}: {stderr}"
        );
        assert!(!stderr.contains("127.0.0.1:9"), "{mode:?}: {stderr}");
        assert_eq!(stdout_lines(&output), Vec::<String>::new(), "{mode:?}");
        assert_eq!(held(scratch.path()), 0, "a scratch directory was left");
        let store = bed.store();
        assert!(
            store
                .load_run_state("never-started")
                .expect("lookup")
                .is_none(),
            "{mode:?}: a run that never started was recorded"
        );
        // The store is as a command that ran nothing leaves it.
        assert!(store.legacy_runs().expect("runs").is_empty());
    }
}

on_each_backend!(
    a_strategy_that_cannot_be_built_is_refused_before_any_request_and_records_no_run,
    an_interpreter_that_is_no_worker_of_this_build_is_named_before_a_run_is_recorded,
);
