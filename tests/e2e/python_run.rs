//! `trade run --strategy`: a Python strategy's run, in dry-run and in live
//! mode, its engine in the command and the strategy in a worker that is the
//! interpreter `--python` names. No leg of the crate's own tests has a
//! Python that holds `quantforge-py`, so what is held here is everything up
//! to the worker's start: the interpreter named by its flag or by
//! `QF_PYTHON` before the store is opened, the flag refused for a run of
//! the built-in strategy and the variable left unread there, every other
//! flag checked and the strategy read before the exchange is asked
//! anything, and, on each backend and in each mode, an interpreter that is
//! no worker of this build named with what to install before any run is
//! recorded. And the gates of a live run, which are the built-in
//! strategy's own: without `--yes` the same preview, naming the strategy by
//! its entry, with nothing started; with it the credentials, asked for
//! before a worker starts; and a store that can keep its commits. The run
//! itself, held to the goldens' decisions and to the built-in strategy's
//! journal, and a live session against an exchange of the test's own, are
//! the Python package's suite's (`test_cli_trade.py`), and the library's
//! part of it `tests/workers/session.rs` and `tests/live_engine.rs`.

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
use crate::remote::{golden_path, stdout_lines};

/// The name a run of the goldens' strategy is recorded under: its entry.
const ENTRY: &str = "sma_cross.py:SmaCross";

/// What a live run asks for once it is confirmed, where it has none.
const NO_CREDENTIALS: &str = "trade run --mode live requires exchange credentials: pass \
     --api-key and --api-secret, or set QF_API_KEY and QF_API_SECRET";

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

/// The flags of a run of the goldens' strategy on BTCUSDT, in dry-run
/// unless a test adds a mode.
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
        ENTRY,
        "--params",
        "fast=20,slow=50",
    ]
    .map(String::from)
    .to_vec()
}

/// Why a worker says a guard does not hold, where a host can know it before
/// it starts one.
const KNOWN_BEFORE: [&str; 2] = [
    "this kernel has no Landlock",
    "this build has no seccomp filter for",
];

/// What the preview of a Python strategy's live run adds on a system where
/// its worker has no sandbox, which is every system but Linux, and a Linux
/// whose kernel lacks a guard: known before a worker starts, and so said
/// before the operator confirms.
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
/// with the notes of the flags given and, for a Python strategy, of a
/// system without a sandbox.
fn preview(named: &str, url: &str, note: &[&str], python: bool) -> Vec<String> {
    let mut lines = vec![
        "refusing to start live trading without --yes".to_string(),
        format!("would run strategy {named} on binance_spot BTCUSDT 1m"),
        format!("with REAL orders via {url}"),
    ];
    lines.extend(note.iter().map(ToString::to_string));
    if python && no_sandbox_is_known() {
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

/// The confirmation of a live run is the one the built-in strategy's run
/// passes, line for line but for the strategy's name, which is the entry
/// its run would be recorded under, and for one note more where the
/// strategy's worker has no sandbox, which the built-in strategy has no
/// need of. Without `--yes`, where no terminal asks, it is the preview and
/// exit status 0: no worker is started, nothing is asked of the exchange,
/// and no run is recorded.
#[test]
fn a_python_strategys_live_run_without_yes_is_previewed_as_the_built_in_strategys_is() {
    const PRODUCTION: &str = "https://api.binance.com/";
    const NOTE: &str = "note: --bootstrap-enter may place an order on the first loop";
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
    let of_the_goldens = strategy_args();
    let of_the_goldens: Vec<&str> = of_the_goldens[6..].iter().map(String::as_str).collect();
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
            .args(extra);
        if !strategy.is_empty() {
            cmd.args(["--python", no_python()]);
        }
        let output = cmd.output().expect("a run");
        assert_eq!(output.status.code(), Some(0), "{strategy:?}: {output:?}");
        assert!(output.stderr.is_empty(), "{strategy:?}: {output:?}");
        stdout_lines(&output)
    };

    for credentials in [false, true] {
        // The built-in strategy's preview, and a Python strategy's: the
        // same lines, the one naming `sma_cross` and the other the entry.
        assert_eq!(
            run(NOWHERE, &[], &[], credentials),
            preview("sma_cross", NOWHERE, &[], false)
        );
        assert_eq!(
            run(NOWHERE, &of_the_goldens, &[], credentials),
            preview(ENTRY, NOWHERE, &[], true)
        );
    }
    assert_eq!(
        run(NOWHERE, &["--strategy", bundled], &[], false),
        preview("mine.py:Mine", NOWHERE, &[], true)
    );
    // What the built-in strategy's preview adds, a Python strategy's adds,
    // before its own note: the note of an order on the first loop, and the
    // mark of a production endpoint, which is never contacted.
    assert_eq!(
        run(NOWHERE, &of_the_goldens, &["--bootstrap-enter"], false),
        preview(ENTRY, NOWHERE, &[NOTE], true)
    );
    assert_eq!(
        run(PRODUCTION, &of_the_goldens, &[], false),
        preview(ENTRY, &format!("{PRODUCTION} (PRODUCTION)"), &[], true)
    );
    assert_eq!(
        run(PRODUCTION, &[], &[], false),
        preview(
            "sma_cross",
            &format!("{PRODUCTION} (PRODUCTION)"),
            &[],
            false
        )
    );

    // Nothing was started and nothing recorded.
    assert_eq!(held(scratch.path()), 0, "a worker's scratch directory");
    let store = bed.store();
    for named in ["sma_cross", ENTRY, "mine.py:Mine"] {
        assert!(
            store
                .latest_run_for_market(&market(), named)
                .expect("lookup")
                .is_none(),
            "{named}: a run was recorded"
        );
    }
}

/// Confirmed, a live run of a Python strategy asks for the credentials a
/// live run of the built-in strategy asks for, in the same words, before
/// its worker is started: the interpreter named here is no worker, and a
/// run that reached it would say so.
#[test]
fn a_python_strategys_live_run_with_yes_needs_credentials_before_its_worker_starts() {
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

/// A live run records what must survive, whichever strategy drives it: a
/// store that cannot keep its commits is refused as the context is built,
/// before the confirmation is looked at, while a dry run of the same
/// strategy goes on to its worker.
#[cfg(unix)]
#[test]
fn a_python_strategys_live_run_refuses_a_store_that_cannot_keep_its_commits() {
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

/// Each mode a run of a Python strategy is asked for: dry-run, live mode
/// as a script asks for it, and live mode confirmed, the credentials in
/// hand for all three.
const MODES: [&[&str]; 3] = [&[], &["--mode", "live"], &["--mode", "live", "--yes"]];

#[test]
fn a_python_strategys_run_names_its_interpreter_before_anything_is_opened() {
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

/// In live mode the checks come before the confirmation as well: a run
/// whose flags are refused is not previewed, and asks for no credential.
#[test]
fn every_flag_of_a_python_run_is_checked_before_the_exchange_is_asked_or_a_worker_starts() {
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
        for mode in MODES {
            let mut cmd = cli_cmd(&bed, "error");
            cmd.args(BUILT_IN)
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

on_each_backend!(an_interpreter_that_is_no_worker_of_this_build_is_named_before_a_run_is_recorded);
