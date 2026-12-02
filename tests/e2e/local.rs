//! `backtest --strategy` without `--remote`: a Python strategy run on this
//! machine, in a worker that is the interpreter `--python` names. No leg of
//! the crate's own tests has a Python that holds `quantforge-py`, so what
//! is held here is everything up to the worker's start: the interpreter
//! named by its flag or by `QF_PYTHON` before anything is opened, the flag
//! refused where no run reads it and the variable left unread there, every
//! other flag checked and the strategy read before the store is asked
//! anything, a range that holds no candles refused before a worker starts,
//! and, on each backend, an interpreter that is no worker of this build
//! named with what to install, with nothing left behind. The run itself,
//! held to the goldens, is the Python package's suite's
//! (`test_cli_backtest.py`), and the library's part of it
//! `tests/workers/own.rs`.

use std::path::Path;

use quantforge::ENGINE_VERSION;

use crate::harness::{TestBed, cli_cmd, isolated_cmd, on_each_backend};
use crate::remote::{golden_path, seed, stdout_lines};

/// The flags of a run of the goldens' strategy on BTCUSDT.
fn strategy_args() -> Vec<String> {
    let strategy = golden_path("sma_cross.py");
    [
        "backtest",
        "--symbol",
        "BTCUSDT",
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

/// The binary runs a Python strategy in a worker that is an interpreter of
/// its own, and links none: the crate names no PyO3 among what it depends
/// on, on any platform, and has no feature for one, so that every build is
/// the build that runs without Python.
#[test]
fn the_binary_links_no_python_to_run_one() {
    let manifest: toml::Table = include_str!("../../Cargo.toml")
        .parse()
        .expect("the manifest");
    let mut tables = Vec::new();
    for name in ["dependencies", "dev-dependencies", "build-dependencies"] {
        tables.extend(manifest.get(name).and_then(toml::Value::as_table));
        let targets = manifest.get("target").and_then(toml::Value::as_table);
        for target in targets.into_iter().flat_map(toml::Table::values) {
            tables.extend(target.get(name).and_then(toml::Value::as_table));
        }
    }
    assert!(tables.len() >= 4, "{} dependency tables", tables.len());
    let named: Vec<&String> = tables.into_iter().flat_map(toml::Table::keys).collect();
    assert!(named.iter().any(|name| *name == "rusqlite"), "{named:?}");
    assert!(!named.iter().any(|name| name.contains("pyo3")), "{named:?}");
    let features = manifest["features"].as_table().expect("the features");
    assert!(features.contains_key("postgres"), "{features:?}");
    assert!(
        !features
            .keys()
            .any(|name| name.contains("python") || name.contains("pyo3")),
        "{features:?}"
    );
}

#[test]
fn a_python_strategy_run_here_names_its_interpreter_before_anything_is_opened() {
    let dir = tempfile::tempdir().expect("a directory");
    let output = isolated_cmd()
        .current_dir(dir.path())
        .args(["--log-level", "error"])
        .args(strategy_args())
        .output()
        .expect("a run");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(
            "a Python strategy runs here in a Python interpreter with quantforge-py of this \
             release installed beside it, such as a virtualenv's bin/python: name it with \
             --python or QF_PYTHON, or run the strategy on a server with --remote"
        ),
        "{stderr}"
    );
    // The default store was not created for a run that could not start.
    assert_eq!(held(dir.path()), 0);
}

#[test]
fn python_flag_beats_its_variable_and_an_interpreter_that_is_no_file_is_refused_first() {
    // Neither path is there: the refusal names the one that was read, and
    // comes before the store is created.
    let dir = tempfile::tempdir().expect("a directory");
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
        cmd.current_dir(dir.path()).args(["--log-level", "error"]);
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
/// interpreter, and is no way to say there is none. Every `backtest` reads
/// it where its flag is absent, whichever strategy it runs and `jobs`
/// among them; beside the flag it is not read at all.
#[test]
fn an_empty_python_variable_is_a_usage_error_and_never_no_interpreter() {
    let job = "0123456789abcdef0123456789abcdef";
    let dir = tempfile::tempdir().expect("a directory");
    for args in [
        strategy_args(),
        ["backtest", "--symbol", "BTCUSDT"]
            .map(String::from)
            .to_vec(),
        [
            "backtest",
            "jobs",
            "status",
            job,
            "--remote",
            "http://127.0.0.1:9",
        ]
        .map(String::from)
        .to_vec(),
    ] {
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
    // Beside its flag the variable is not read: the flag's path is.
    let output = isolated_cmd()
        .current_dir(dir.path())
        .env("QF_PYTHON", "")
        .args(strategy_args())
        .args(["--python", "no-such-python"])
        .output()
        .expect("a run");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("the Python interpreter for the strategy, no-such-python, is not a file"),
        "{stderr}"
    );
    assert_eq!(held(dir.path()), 0);
}

/// An exported `QF_PYTHON` names the interpreter for the runs that read
/// one. A run of the built-in strategy, a run on a server and a look at a
/// server's job read none, and go on as if it were not set: to the store,
/// which holds no candles, and to the server, which is not there.
#[test]
fn an_exported_python_is_left_unread_by_the_runs_that_take_none() {
    let job = "0123456789abcdef0123456789abcdef";
    let remote = ["--remote", "http://127.0.0.1:9"];
    let dir = tempfile::tempdir().expect("a directory");
    let built_in = ["backtest", "--symbol", "BTCUSDT"];
    let mut on_a_server: Vec<String> = strategy_args();
    on_a_server.extend(remote.map(String::from));
    let looked_at = ["backtest", "jobs", "status", job, remote[0], remote[1]];
    for (args, said) in [
        (built_in.map(String::from).to_vec(), "no candles provided"),
        (
            on_a_server,
            "could not reach the server at http://127.0.0.1:9/",
        ),
        (
            looked_at.map(String::from).to_vec(),
            "could not reach the server at http://127.0.0.1:9/",
        ),
    ] {
        let output = isolated_cmd()
            .current_dir(dir.path())
            .env("QF_PYTHON", dir.path().join("no-such-python"))
            .args(["--log-level", "error", "--db", "market.sqlite"])
            .args(&args)
            .output()
            .expect("a run");
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(said), "{args:?}: {stderr}");
        assert!(!stderr.contains("interpreter"), "{args:?}: {stderr}");
    }
}

#[test]
fn the_python_flag_is_refused_where_no_run_reads_it() {
    let job = "0123456789abcdef0123456789abcdef";
    let dir = tempfile::tempdir().expect("a directory");
    let mut on_a_server = strategy_args();
    on_a_server.extend(["--remote", "http://127.0.0.1:9", "--python", "python3"].map(String::from));
    for (args, said) in [
        // A server runs the strategy in a Python of its own.
        (
            on_a_server,
            "the argument '--python <PATH>' cannot be used with '--remote <REMOTE>'",
        ),
        // Without a strategy the built-in one would run in its place.
        (
            ["backtest", "--symbol", "BTCUSDT", "--python", "python3"]
                .map(String::from)
                .to_vec(),
            "the following required arguments were not provided:\n  --strategy <STRATEGY>",
        ),
        // Before `jobs` it is a run's flag, as every other.
        (
            [
                "backtest",
                "--python",
                "python3",
                "jobs",
                "status",
                job,
                "--remote",
                "http://127.0.0.1:9",
            ]
            .map(String::from)
            .to_vec(),
            "the subcommand 'jobs' cannot be used with '--python <PATH>'",
        ),
    ] {
        let output = isolated_cmd()
            .current_dir(dir.path())
            .args(&args)
            .output()
            .expect("a run");
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(said), "{args:?}: {stderr}");
        assert!(
            stderr.contains("Usage: quantforge backtest"),
            "{args:?}: {stderr}"
        );
    }
    assert_eq!(held(dir.path()), 0);
}

#[test]
fn every_flag_of_a_python_run_here_is_checked_before_the_store_is_asked_or_a_worker_starts() {
    let bed = TestBed::new();
    let strategy = golden_path("sma_cross.py");
    let strategy = strategy.to_str().expect("a path");
    for (args, said) in [
        (
            vec!["--strategy", strategy, "--entry", "sma_cross.py:SmaCross"],
            Some("--cash must be greater than 0"),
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
            Some("--params must be TOML key = value pairs"),
        ),
        (
            vec!["--strategy", strategy, "--entry", "sma_cross:SmaCross"],
            Some("--entry: invalid entry"),
        ),
        (
            vec!["--strategy", strategy],
            Some("--entry must name the strategy, as in --entry sma_cross.py:MyStrategy"),
        ),
        (
            vec!["--strategy", "no-such.py", "--entry", "no-such.py:X"],
            Some("cannot read --strategy no-such.py"),
        ),
        (
            vec![
                "--strategy",
                strategy,
                "--entry",
                "sma_cross.py:SmaCross",
                "--start",
                "yesterday",
            ],
            Some("failed to parse --start"),
        ),
        // Then the store, which holds no candles: no worker starts for a
        // range of none.
        (
            vec!["--strategy", strategy, "--entry", "sma_cross.py:SmaCross"],
            None,
        ),
    ] {
        let mut cmd = cli_cmd(&bed, "error");
        cmd.args(["backtest", "--symbol", "BTCUSDT", "--python", no_python()])
            .args(&args);
        if said == Some("--cash must be greater than 0") {
            cmd.args(["--cash", "0"]);
        }
        let output = cmd.output().expect("a run");
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(said.unwrap_or("no candles provided")),
            "{args:?}: {stderr}"
        );
        assert!(!stderr.contains("worker"), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
    }
}

/// The candles are read through the selected store, on each backend, and
/// only then is the worker started: an interpreter that is no worker of
/// this build is named with what to install, its own last words beneath,
/// and nothing is printed of a run that never ran, nor left where workers
/// keep their scratch directories.
fn an_interpreter_that_is_no_worker_of_this_build_is_named_with_what_to_install(bed: &TestBed) {
    seed(bed);
    let scratch = tempfile::tempdir().expect("a directory");
    let mut cmd = cli_cmd(bed, "error");
    for variable in ["TMPDIR", "TMP", "TEMP"] {
        cmd.env(variable, scratch.path());
    }
    let output = cmd
        .args(strategy_args())
        .args(["--python", no_python()])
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
    assert_eq!(stdout_lines(&output), Vec::<String>::new());
    assert_eq!(held(scratch.path()), 0, "a scratch directory was left");
}

on_each_backend!(an_interpreter_that_is_no_worker_of_this_build_is_named_with_what_to_install);
