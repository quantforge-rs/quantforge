//! `trade run --strategy`: a Python strategy's dry run, its engine in the
//! command and the strategy in a worker that is the interpreter `--python`
//! names. No leg of the crate's own tests has a Python that holds
//! `quantforge-py`, so what is held here is everything up to the worker's
//! start: live mode refused for a Python strategy before anything is
//! opened, the interpreter named by its flag or by `QF_PYTHON` before the
//! store is opened, the flag refused for a run of the built-in strategy and
//! the variable left unread there, every other flag checked and the
//! strategy read before the exchange is asked anything, and, on each
//! backend, an interpreter that is no worker of this build named with what
//! to install before any run is recorded. The run itself, held to the
//! goldens' decisions and to the built-in strategy's journal, is the Python
//! package's suite's (`test_cli_trade.py`), and the library's part of it
//! `tests/workers/session.rs` and `tests/live_engine.rs`.

use std::path::Path;

use quantforge::{
    ENGINE_VERSION, ExchangeId, Interval, MarketId, RunJournalStore, StoreControl, Symbol,
};

use crate::harness::{
    FAKE_API_KEY, FAKE_API_SECRET, TestBed, cli_cmd, isolated_cmd, on_each_backend,
};
use crate::remote::{golden_path, stdout_lines};

/// A base URL nothing answers on: a run that reached its exchange fails on
/// a refused connection, and says so. Every command here is given it, and
/// a bound on its loop, so that one a refusal no longer stops fails here
/// at once, where it would otherwise poll a real exchange for good.
const NOWHERE: &str = "http://127.0.0.1:9/";

/// A run of the built-in strategy on BTCUSDT, bounded and sent nowhere.
const BUILT_IN: [&str; 8] = [
    "--base-url",
    NOWHERE,
    "trade",
    "run",
    "--symbol",
    "BTCUSDT",
    "--max-loops",
    "1",
];

/// Why a Python strategy is refused live mode, word for word.
const LIVE_REFUSED: &str = "a Python strategy trades in dry-run only: --mode live with \
     --strategy is not built yet, and will take the credentials and the confirmation --mode \
     live asks of the built-in strategy; leave out --mode live to run the strategy in dry-run, \
     where no order can be sent";

/// The flags of a dry run of the goldens' strategy on BTCUSDT.
fn strategy_args() -> Vec<String> {
    let strategy = golden_path("sma_cross.py");
    [
        "trade",
        "run",
        "--symbol",
        "BTCUSDT",
        "--max-loops",
        "1",
        "--strategy",
        strategy.to_str().expect("a path"),
        "--entry",
        "sma_cross.py:SmaCross",
        "--params",
        "fast=20,slow=50",
    ]
    .map(String::from)
    .to_vec()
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

#[test]
fn a_python_strategy_is_refused_live_mode_before_anything_is_opened() {
    let dir = tempfile::tempdir().expect("a directory");
    for extra in [
        // As a script asks, and as an operator confirms.
        vec![],
        vec!["--yes"],
        // With an interpreter named, and with credentials in hand.
        vec!["--python", no_python()],
        vec!["--yes", "--python", no_python()],
    ] {
        let output = isolated_cmd()
            .current_dir(dir.path())
            .env("QF_API_KEY", FAKE_API_KEY)
            .env("QF_API_SECRET", FAKE_API_SECRET)
            .args(["--log-level", "error", "--base-url", NOWHERE])
            .args(strategy_args())
            .args(["--mode", "live"])
            .args(&extra)
            .output()
            .expect("a run");
        assert_eq!(output.status.code(), Some(1), "{extra:?}: {output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!("Error: {LIVE_REFUSED}\n"),
            "{extra:?}"
        );
        // No preview of a live run and no prompt: nothing is said that a
        // script could read as a run that is about to start.
        assert!(output.stdout.is_empty(), "{extra:?}: {output:?}");
        // The default store was not created for a run that cannot start.
        assert_eq!(held(dir.path()), 0, "{extra:?}");
    }
}

#[test]
fn a_python_strategys_dry_run_names_its_interpreter_before_anything_is_opened() {
    let dir = tempfile::tempdir().expect("a directory");
    let output = isolated_cmd()
        .current_dir(dir.path())
        .args(["--log-level", "error", "--base-url", NOWHERE])
        .args(strategy_args())
        .output()
        .expect("a run");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    // A dry run has no server to run its strategy on in its place.
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "Error: a Python strategy runs here in a Python interpreter with quantforge-py of this \
         release installed beside it, such as a virtualenv's bin/python: name it with --python \
         or QF_PYTHON\n"
    );
    assert_eq!(held(dir.path()), 0);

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
        let mut cmd = isolated_cmd();
        cmd.current_dir(dir.path())
            .args(["--log-level", "error", "--base-url", NOWHERE]);
        if let Some(path) = given_variable {
            cmd.env("QF_PYTHON", path);
        }
        cmd.args(strategy_args());
        if let Some(path) = given_flag {
            cmd.arg("--python").arg(path);
        }
        let output = cmd.output().expect("a run");
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(&format!(
                "the Python interpreter for the strategy, {}, is not a file: set --python or \
                 QF_PYTHON to the interpreter of an environment that holds quantforge-py of this \
                 release, such as a virtualenv's bin/python",
                named.display()
            )),
            "{stderr}"
        );
        assert_eq!(held(dir.path()), 0, "a database was created");
    }
}

/// An exported variable that is empty is still set: it names no
/// interpreter, and is no way to say there is none. Every `trade run` reads
/// it where its flag is absent, whichever strategy it runs.
#[test]
fn an_empty_python_variable_is_a_usage_error_for_every_trade_run() {
    let dir = tempfile::tempdir().expect("a directory");
    let mut of_a_strategy = vec!["--base-url".to_string(), NOWHERE.to_string()];
    of_a_strategy.extend(strategy_args());
    for args in [of_a_strategy, BUILT_IN.map(String::from).to_vec()] {
        let output = isolated_cmd()
            .current_dir(dir.path())
            .env("QF_PYTHON", "")
            .args(&args)
            .output()
            .expect("a run");
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("a value is required for '--python <PATH>' but none was supplied"),
            "{args:?}: {stderr}"
        );
    }
    assert_eq!(held(dir.path()), 0);
}

/// An exported `QF_PYTHON` names the interpreter for the runs that read
/// one. A run of the built-in strategy reads none, and goes on as if it
/// were not set: to its exchange, which is not there.
#[test]
fn an_exported_python_is_left_unread_by_a_run_of_the_built_in_strategy() {
    let dir = tempfile::tempdir().expect("a directory");
    let output = isolated_cmd()
        .current_dir(dir.path())
        .env("QF_PYTHON", dir.path().join("no-such-python"))
        .args(["--log-level", "error", "--db", "market.sqlite"])
        .args(BUILT_IN)
        .output()
        .expect("a run");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("interpreter"), "{stderr}");
    assert!(stderr.contains("127.0.0.1:9"), "{stderr}");
}

#[test]
fn the_strategy_flags_are_refused_where_a_trade_run_does_not_read_them() {
    let dir = tempfile::tempdir().expect("a directory");
    let strategy = golden_path("sma_cross.py");
    let strategy = strategy.to_str().expect("a path");
    for (extra, said) in [
        // Without a strategy the built-in one would run in its place.
        (
            vec!["--python", "python3"],
            "the following required arguments were not provided:\n  --strategy <STRATEGY>",
        ),
        (
            vec!["--entry", "sma_cross.py:SmaCross"],
            "the following required arguments were not provided:\n  --strategy <STRATEGY>",
        ),
        // The built-in strategy's windows are not a Python strategy's.
        (
            vec!["--strategy", strategy, "--fast", "5"],
            "the argument '--strategy <STRATEGY>' cannot be used with '--fast <FAST>'",
        ),
        (
            vec!["--strategy", strategy, "--slow", "9"],
            "the argument '--strategy <STRATEGY>' cannot be used with '--slow <SLOW>'",
        ),
    ] {
        let output = isolated_cmd()
            .current_dir(dir.path())
            .args(BUILT_IN)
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

#[test]
fn every_flag_of_a_python_dry_run_is_checked_before_the_exchange_is_asked_or_a_worker_starts() {
    let bed = TestBed::new();
    let strategy = golden_path("sma_cross.py");
    let strategy = strategy.to_str().expect("a path");
    for (args, said) in [
        (
            vec![
                "--strategy",
                strategy,
                "--entry",
                "sma_cross.py:SmaCross",
                "--quote-order-qty",
                "0",
            ],
            "--quote-order-qty must be greater than 0",
        ),
        (
            vec![
                "--strategy",
                strategy,
                "--entry",
                "sma_cross.py:SmaCross",
                "--params",
                "fast",
            ],
            "--params must be TOML key = value pairs",
        ),
        (
            vec!["--strategy", strategy, "--entry", "sma_cross:SmaCross"],
            "--entry: invalid entry",
        ),
        (
            vec!["--strategy", strategy],
            "--entry must name the strategy, as in --entry sma_cross.py:MyStrategy",
        ),
        (
            vec!["--strategy", "no-such.py", "--entry", "no-such.py:X"],
            "cannot read --strategy no-such.py",
        ),
        (
            vec![
                "--strategy",
                strategy,
                "--entry",
                "sma_cross.py:SmaCross",
                "--interval",
                "7m",
            ],
            "invalid interval",
        ),
    ] {
        let mut cmd = cli_cmd(&bed, "error");
        cmd.args(BUILT_IN)
            .args(["--python", no_python()])
            .args(&args);
        let output = cmd.output().expect("a run");
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(said), "{args:?}: {stderr}");
        assert!(!stderr.contains("worker"), "{args:?}: {stderr}");
        assert!(!stderr.contains("127.0.0.1:9"), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
    }
    assert!(
        bed.store()
            .latest_run_for_market(&market(), "sma_cross.py:SmaCross")
            .expect("lookup")
            .is_none()
    );
}

/// The built-in strategy is built before the store or the exchange is
/// asked anything: windows that cannot cross are refused there, and no run
/// is left behind recorded as starting.
#[test]
fn trade_run_rejects_windows_that_cannot_cross_before_any_network_and_records_no_run() {
    let bed = TestBed::new();
    for (fast, slow, said) in [
        ("50", "20", "fast window must be smaller than slow window"),
        ("0", "20", "fast and slow windows must be greater than zero"),
    ] {
        let output = cli_cmd(&bed, "error")
            .args(BUILT_IN)
            .args(["--fast", fast, "--slow", slow, "--run-id", "never-started"])
            .output()
            .expect("a run");
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!("Error: {said}\n")
        );
        assert!(output.stdout.is_empty(), "{output:?}");
    }
    assert!(
        bed.store()
            .load_run_state("never-started")
            .expect("lookup")
            .is_none(),
        "a run that never started was recorded"
    );
}

/// The worker is started, and the strategy built in it, before the engine
/// is: an interpreter that is no worker of this build is named with what to
/// install, its own last words beneath, and no run is recorded, nothing is
/// asked of the exchange, and nothing is left where workers keep their
/// scratch directories.
fn an_interpreter_that_is_no_worker_of_this_build_is_named_before_a_run_is_recorded(bed: &TestBed) {
    let scratch = tempfile::tempdir().expect("a directory");
    let mut cmd = cli_cmd(bed, "error");
    for variable in ["TMPDIR", "TMP", "TEMP"] {
        cmd.env(variable, scratch.path());
    }
    let output = cmd
        .args(["--base-url", NOWHERE])
        .args(strategy_args())
        .args(["--python", no_python(), "--run-id", "never-started"])
        .output()
        .expect("a run");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!(
            "the Python interpreter {} did not start as a worker of this build: install the \
             quantforge-py of this release, {ENGINE_VERSION}, in its environment, or name the \
             interpreter of an environment that holds it with --python or QF_PYTHON",
            no_python()
        )),
        "{stderr}"
    );
    assert!(
        stderr.contains("the worker stopped as it started"),
        "{stderr}"
    );
    assert!(!stderr.contains("127.0.0.1:9"), "{stderr}");
    assert_eq!(stdout_lines(&output), Vec::<String>::new());
    assert_eq!(held(scratch.path()), 0, "a scratch directory was left");
    let store = bed.store();
    assert!(
        store
            .load_run_state("never-started")
            .expect("lookup")
            .is_none(),
        "a run that never started was recorded"
    );
    // The store is as a command that ran nothing leaves it.
    assert!(store.legacy_runs().expect("runs").is_empty());
}

on_each_backend!(an_interpreter_that_is_no_worker_of_this_build_is_named_before_a_run_is_recorded);
