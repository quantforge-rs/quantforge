//! Configuration precedence for the global settings: a flag beats its
//! `QF_*` variable on either side of the subcommand, the variable beats the
//! built-in default, and an exported-but-empty variable never falls back to
//! that default, as `docs/configuration.md` states. A variable whose value
//! clap rejects fails the command even beside a valid flag: clap checks it
//! at every command level.
//!
//! `serve run`'s two settings follow the same order, but their flags go
//! after `serve run`, and clap reads their variables only when the flag is
//! absent. Each of those runs stops at the bind, on a port the test holds,
//! so that no server is left running.
//!
//! `--remote-token` follows `serve run`'s order: its flag goes after
//! `backtest`, and its variable is read only when the flag is absent. Its
//! runs end at a server that is not QuantForge, which records the token
//! each run sent.
//!
//! `--data-source-token` is read the same way, by `data sync` and `trade
//! run`, and `--server-token` by `serve run`: its servers start, and which
//! token lets a request in shows which one a server took.
//!
//! `--transport` follows that order as well: its flag goes after `data
//! sync`, and its variable is read only when the flag is absent. Its runs
//! sync from the stand-in of `streams`, which records every connection to
//! its stream, and end after two iterations: a sync by the stream connects
//! after its first pass, and one over the pages never does.
//!
//! `serve run`'s four ingestion settings follow its order too. Their
//! servers start: the markets each takes in are the ones its `ingest:`
//! lines name, the product line is the one a store bound to no environment
//! is refused for, and the transport and the pace of the pages show in the
//! connections and the requests the stand-in of `streams` records.
//!
//! The renamed `--binance-base-url` and `QF_BINANCE_BASE_URL` are refused
//! here too, from either source.
//!
//! Every command starts from [`unpinned_cmd`]: a cleared environment with
//! the bed as working directory, so the setting under test has no source
//! but the ones a case supplies, and even the default `data/market.sqlite`
//! lands inside the bed. The other settings are pinned by flag.
//!
//! The credential settings are asserted on the wire in `offline`, where the
//! mock names the key and secret that signed each request:
//! `credential_flags_override_env_vars_on_either_side_of_the_subcommand`,
//! `a_credential_flag_overrides_only_its_own_env_var`, and
//! `missing_credentials_name_both_the_flags_and_the_env_vars`.

use crate::harness::{TestBed, unpinned_cmd};
use crate::history::fetch;
use crate::live::Session;
use crate::serve::{Served, get};
use crate::stand_in;
use crate::streams::StandIn;
use assert_cmd::Command;
use predicates::prelude::*;
use quantforge::protocol::stream::ServerFrame;
use quantforge::{
    CandleStore, ExchangeId, Interval, MarketId, Symbol, exchange, ms_to_rfc3339, now_utc_ms,
};
use std::ffi::OsString;
use std::time::{Duration, Instant};

const DATA_VALIDATE: [&str; 6] = [
    "data",
    "validate",
    "--symbol",
    "BTCUSDT",
    "--interval",
    "1m",
];
const UNROUTABLE_URL: &str = "http://127.0.0.1:9/";

// --db: the database file a run creates names the path that won.

const FLAG_DB: &str = "from-flag.sqlite";
const ENV_DB: &str = "from-env.sqlite";
const DEFAULT_DB: &str = "data/market.sqlite";

/// Every setting but `--db` pinned.
fn db_cmd(bed: &TestBed) -> Command {
    let mut cmd = unpinned_cmd(bed);
    cmd.args(["--log-level", "error", "--base-url", UNROUTABLE_URL]);
    cmd
}

/// Which candidate database files exist in the bed after a run.
fn created_databases(bed: &TestBed) -> Vec<&'static str> {
    [FLAG_DB, ENV_DB, DEFAULT_DB]
        .into_iter()
        .filter(|name| bed.dir().join(name).exists())
        .collect()
}

#[test]
fn db_flag_beats_qf_db_and_qf_db_beats_the_default() {
    for flag_first in [true, false] {
        let bed = TestBed::new();
        let flag: [OsString; 2] = ["--db".into(), bed.dir().join(FLAG_DB).into()];
        let mut cmd = db_cmd(&bed);
        cmd.env("QF_DB", bed.dir().join(ENV_DB));
        if flag_first {
            cmd.args(&flag).args(DATA_VALIDATE);
        } else {
            cmd.args(DATA_VALIDATE).args(&flag);
        }
        cmd.assert().success();
        assert_eq!(
            created_databases(&bed),
            [FLAG_DB],
            "flag and QF_DB, flag first: {flag_first}"
        );
    }

    let bed = TestBed::new();
    let mut cmd = db_cmd(&bed);
    cmd.env("QF_DB", bed.dir().join(ENV_DB)).args(DATA_VALIDATE);
    cmd.assert().success();
    assert_eq!(created_databases(&bed), [ENV_DB], "QF_DB alone");

    let bed = TestBed::new();
    let mut cmd = db_cmd(&bed);
    cmd.args(DATA_VALIDATE);
    cmd.assert().success();
    assert_eq!(created_databases(&bed), [DEFAULT_DB], "neither");
}

// --base-url: `trade run --mode live` without `--yes` on piped
// stdio prints where REAL orders would go, then exits before the
// credential check and before any request.

const FLAG_URL: &str = "http://127.0.0.1:9/from-flag/";
const ENV_URL: &str = "http://127.0.0.1:9/from-env/";

fn live_preview() -> Vec<String> {
    let mut args = ["trade", "run", "--symbol", "BTCUSDT", "--mode", "live"]
        .map(String::from)
        .to_vec();
    args.extend(stand_in::strategy(&[3], &[4]));
    args
}

/// Every setting but `--base-url` pinned.
fn base_url_cmd(bed: &TestBed) -> Command {
    let mut cmd = unpinned_cmd(bed);
    cmd.arg("--db")
        .arg(bed.db_path())
        .args(["--log-level", "error"]);
    cmd
}

/// The endpoint the live preview names, production marker included.
fn previewed_endpoint(cmd: &mut Command) -> String {
    let assert = cmd.assert().success();
    let stdout = String::from_utf8_lossy(&assert.get_output().stdout);
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("with REAL orders via "))
        .map(str::to_string)
        .unwrap_or_else(|| panic!("no live preview in stdout:\n{stdout}"))
}

#[test]
fn base_url_flag_beats_its_env_var_and_the_env_var_beats_the_default() {
    for flag_first in [true, false] {
        let bed = TestBed::new();
        let flag = ["--base-url", FLAG_URL];
        let mut cmd = base_url_cmd(&bed);
        cmd.env("QF_BASE_URL", ENV_URL);
        if flag_first {
            cmd.args(flag).args(live_preview());
        } else {
            cmd.args(live_preview()).args(flag);
        }
        assert_eq!(
            previewed_endpoint(&mut cmd),
            FLAG_URL,
            "flag and QF_BASE_URL, flag first: {flag_first}"
        );
    }

    let bed = TestBed::new();
    let mut cmd = base_url_cmd(&bed);
    cmd.env("QF_BASE_URL", ENV_URL).args(live_preview());
    assert_eq!(previewed_endpoint(&mut cmd), ENV_URL, "QF_BASE_URL alone");

    // The default is the exchange's production endpoint, so no unroutable
    // URL can back this case up; the cleared environment does instead:
    // without credentials, a run that skipped the preview would stop at the
    // credential gate.
    let bed = TestBed::new();
    let mut cmd = base_url_cmd(&bed);
    cmd.args(live_preview());
    assert_eq!(
        previewed_endpoint(&mut cmd),
        "https://api.binance.com/ (PRODUCTION)",
        "neither"
    );
}

// --exchange: with one registered exchange no two valid values differ, so
// precedence shows through refusal instead. An unregistered name fails the
// command from whichever source supplied it, before anything is created.

/// Every setting but `--exchange` pinned.
fn exchange_cmd(bed: &TestBed) -> Command {
    let mut cmd = unpinned_cmd(bed);
    cmd.arg("--db")
        .arg(bed.db_path())
        .args(["--log-level", "error", "--base-url", UNROUTABLE_URL]);
    cmd
}

/// The registry's names as clap lists them in its error.
fn registered_exchanges() -> String {
    let names: Vec<&str> = exchange::registered()
        .iter()
        .map(|&id| exchange::name(id))
        .collect();
    format!("[possible values: {}]", names.join(", "))
}

#[test]
fn the_default_exchange_is_selected_by_flag_by_qf_exchange_or_by_default() {
    for flag_first in [true, false] {
        let bed = TestBed::new();
        let flag = ["--exchange", DEFAULT_EXCHANGE];
        let mut cmd = exchange_cmd(&bed);
        if flag_first {
            cmd.args(flag).args(DATA_VALIDATE);
        } else {
            cmd.args(DATA_VALIDATE).args(flag);
        }
        cmd.assert().success();
    }

    let bed = TestBed::new();
    let mut cmd = exchange_cmd(&bed);
    cmd.env("QF_EXCHANGE", DEFAULT_EXCHANGE).args(DATA_VALIDATE);
    cmd.assert().success();

    let bed = TestBed::new();
    let mut cmd = exchange_cmd(&bed);
    cmd.args(DATA_VALIDATE);
    cmd.assert().success();
}

/// The default exchange's name, spelled as a flag value.
const DEFAULT_EXCHANGE: &str = exchange::name(exchange::DEFAULT_EXCHANGE);

/// Where a case supplies a setting from: an exported variable, if any, and
/// the arguments placed before and after the subcommand.
struct Source {
    case: &'static str,
    env: Option<&'static str>,
    before: &'static [&'static str],
    after: &'static [&'static str],
}

#[test]
fn an_unregistered_exchange_fails_listing_the_registered_ones_before_anything_is_created() {
    // clap checks an exported value at every command level, so a valid flag
    // on either side of the subcommand cannot rescue an invalid variable:
    // the command fails closed.
    let sources = [
        Source {
            case: "--exchange nosuch",
            env: None,
            before: &["--exchange", "nosuch"],
            after: &[],
        },
        Source {
            case: "QF_EXCHANGE=nosuch",
            env: Some("nosuch"),
            before: &[],
            after: &[],
        },
        Source {
            case: "QF_EXCHANGE=nosuch with a valid flag first",
            env: Some("nosuch"),
            before: &["--exchange", DEFAULT_EXCHANGE],
            after: &[],
        },
        Source {
            case: "QF_EXCHANGE=nosuch with a valid flag last",
            env: Some("nosuch"),
            before: &[],
            after: &["--exchange", DEFAULT_EXCHANGE],
        },
    ];
    for source in sources {
        let bed = TestBed::new();
        let mut cmd = exchange_cmd(&bed);
        if let Some(value) = source.env {
            cmd.env("QF_EXCHANGE", value);
        }
        cmd.args(source.before)
            .args(DATA_VALIDATE)
            .args(source.after);
        cmd.assert()
            .code(2)
            .stderr(predicate::str::contains(
                "invalid value 'nosuch' for '--exchange <EXCHANGE>'",
            ))
            .stderr(predicate::str::contains(registered_exchanges()));
        assert!(
            !bed.db_path().exists(),
            "{}: created a database",
            source.case
        );
    }
}

/// Bybit's names are reserved for a later release (SC-3), with no adapter
/// registered: `bybit` is refused from the flag and from the variable as
/// any unregistered name is, before anything is created.
#[test]
fn bybit_is_refused_as_an_exchange_before_anything_is_created() {
    for exported in [false, true] {
        let bed = TestBed::new();
        let mut cmd = exchange_cmd(&bed);
        if exported {
            cmd.env("QF_EXCHANGE", "bybit");
        } else {
            cmd.args(["--exchange", "bybit"]);
        }
        cmd.args(DATA_VALIDATE);
        cmd.assert()
            .code(2)
            .stderr(predicate::str::contains(
                "invalid value 'bybit' for '--exchange <EXCHANGE>'",
            ))
            .stderr(predicate::str::contains(registered_exchanges()));
        assert!(!bed.db_path().exists(), "created a database");
    }
}

// The released name of --base-url and its variable are refused with their
// new names, before anything is created, so an exported testnet URL can
// never leave the production default quietly in charge. The value is never
// repeated: a URL can carry credentials.

const LEGACY_URL: &str = "https://legacy-user:legacy-secret@testnet.binance.vision/";

#[test]
fn the_released_base_url_names_are_refused_with_their_new_names() {
    const RENAMED_VARIABLE: &str =
        "QF_BINANCE_BASE_URL is no longer read; rename it to QF_BASE_URL";
    const RENAMED_FLAG: &str = "--binance-base-url was renamed to --base-url";
    let sources = [
        (
            Source {
                case: "QF_BINANCE_BASE_URL",
                env: Some(LEGACY_URL),
                before: &[],
                after: &[],
            },
            RENAMED_VARIABLE,
        ),
        (
            Source {
                case: "empty QF_BINANCE_BASE_URL",
                env: Some(""),
                before: &[],
                after: &[],
            },
            RENAMED_VARIABLE,
        ),
        (
            Source {
                case: "--binance-base-url first",
                env: None,
                before: &["--binance-base-url", LEGACY_URL],
                after: &[],
            },
            RENAMED_FLAG,
        ),
        (
            Source {
                case: "--binance-base-url last",
                env: None,
                before: &[],
                after: &["--binance-base-url", LEGACY_URL],
            },
            RENAMED_FLAG,
        ),
    ];
    for (source, refusal) in sources {
        let bed = TestBed::new();
        let mut cmd = base_url_cmd(&bed);
        if let Some(value) = source.env {
            cmd.env("QF_BINANCE_BASE_URL", value);
        }
        cmd.args(source.before)
            .args(live_preview())
            .args(source.after);
        let assert = cmd
            .assert()
            .code(2)
            .stderr(predicate::str::contains(refusal));
        let output = assert.get_output();
        let printed = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !printed.contains("legacy-secret") && !printed.contains("api.binance.com"),
            "{}: printed the URL or the production default",
            source.case
        );
        assert!(
            !bed.db_path().exists(),
            "{}: created a database",
            source.case
        );
    }
}

// --log-level: the INFO line every command logs at startup (on stdout)
// shows whether the info level is on.

const STARTUP_INFO: &str = "using exchange base URL";

/// Every setting but `--log-level` pinned.
fn log_level_cmd(bed: &TestBed) -> Command {
    let mut cmd = unpinned_cmd(bed);
    cmd.arg("--db")
        .arg(bed.db_path())
        .args(["--base-url", UNROUTABLE_URL]);
    cmd
}

fn logs_startup_info(cmd: &mut Command) -> bool {
    let assert = cmd.assert().success();
    String::from_utf8_lossy(&assert.get_output().stdout).contains(STARTUP_INFO)
}

#[test]
fn log_level_flag_beats_qf_log_and_qf_log_beats_the_default() {
    // The flag wins in both directions, so precedence is not "the most
    // restrictive filter wins".
    for (flag_level, env_level, logs_info) in [("error", "info", false), ("info", "error", true)] {
        for flag_first in [true, false] {
            let bed = TestBed::new();
            let flag = ["--log-level", flag_level];
            let mut cmd = log_level_cmd(&bed);
            cmd.env("QF_LOG", env_level);
            if flag_first {
                cmd.args(flag).args(DATA_VALIDATE);
            } else {
                cmd.args(DATA_VALIDATE).args(flag);
            }
            assert_eq!(
                logs_startup_info(&mut cmd),
                logs_info,
                "--log-level {flag_level} with QF_LOG={env_level}, flag first: {flag_first}"
            );
        }
    }

    let bed = TestBed::new();
    let mut cmd = log_level_cmd(&bed);
    cmd.env("QF_LOG", "error").args(DATA_VALIDATE);
    assert!(
        !logs_startup_info(&mut cmd),
        "QF_LOG=error alone still logged at info"
    );

    let bed = TestBed::new();
    let mut cmd = log_level_cmd(&bed);
    cmd.args(DATA_VALIDATE);
    assert!(
        logs_startup_info(&mut cmd),
        "the default level does not log at info"
    );
}

// The filter is built with `EnvFilter::try_new`, never from `RUST_LOG`;
// this pins that against a switch to `EnvFilter::from_default_env`.
#[test]
fn rust_log_never_sets_the_log_filter() {
    let bed = TestBed::new();
    let mut cmd = log_level_cmd(&bed);
    cmd.env("RUST_LOG", "error").args(DATA_VALIDATE);
    assert!(
        logs_startup_info(&mut cmd),
        "RUST_LOG=error overrode the default info level"
    );
}

// A log line is plain where stdout is no terminal, as here, with no
// variable set: a log kept in a file, a journal or a container's is searched
// for its fields, which colour's escape codes would split.
#[test]
fn log_lines_written_to_no_terminal_carry_no_colour_and_their_fields_read_whole() {
    let bed = TestBed::new();
    let mut cmd = log_level_cmd(&bed);
    cmd.args(DATA_VALIDATE);
    let assert = cmd.assert().success();
    let stdout = String::from_utf8_lossy(&assert.get_output().stdout);
    assert!(stdout.contains(STARTUP_INFO), "{stdout}");
    assert!(!stdout.contains('\u{1b}'), "{stdout:?}");
    // A field is its name, `=` and its value, and nothing between them.
    let field = format!(" base_url={UNROUTABLE_URL}");
    assert!(stdout.contains(&field), "{stdout}");
}

// serve run: the address a failed bind names, and the limit a refused range
// names, show which source won.

const SERVE_RUN: [&str; 2] = ["serve", "run"];

/// A loopback port held for the rest of the test, so that `serve run`
/// fails to bind it.
fn held_port() -> std::net::TcpListener {
    std::net::TcpListener::bind("127.0.0.1:0").expect("a listener")
}

fn address_of(port: &std::net::TcpListener) -> String {
    port.local_addr().expect("its address").to_string()
}

/// Every setting but `serve run`'s pinned.
fn serve_cmd(bed: &TestBed) -> Command {
    let mut cmd = unpinned_cmd(bed);
    cmd.args(["--log-level", "error", "--db"])
        .arg(bed.db_path());
    cmd
}

#[test]
fn listen_flag_beats_qf_listen_and_qf_listen_is_read_without_it() {
    let held = [held_port(), held_port()];
    let [flag, env] = held.each_ref().map(address_of);

    let bed = TestBed::new();
    let mut cmd = serve_cmd(&bed);
    cmd.env("QF_LISTEN", &env)
        .args(SERVE_RUN)
        .args(["--listen", &flag]);
    cmd.assert()
        .code(1)
        .stderr(predicate::str::contains(format!(
            "failed to listen on {flag}"
        )));

    let bed = TestBed::new();
    let mut cmd = serve_cmd(&bed);
    cmd.env("QF_LISTEN", &env).args(SERVE_RUN);
    cmd.assert()
        .code(1)
        .stderr(predicate::str::contains(format!(
            "failed to listen on {env}"
        )));

    // Unlike a global's, the variable is not even read beside the flag.
    let bed = TestBed::new();
    let mut cmd = serve_cmd(&bed);
    cmd.env("QF_LISTEN", "nonsense")
        .args(SERVE_RUN)
        .args(["--listen", &flag]);
    cmd.assert()
        .code(1)
        .stderr(predicate::str::contains(format!(
            "failed to listen on {flag}"
        )));
}

#[test]
fn max_span_bars_flag_beats_its_variable_and_the_variable_beats_the_default() {
    for (flag, env, expected) in [
        (Some("5"), Some("7"), 5_i64),
        (None, Some("7"), 7),
        (None, None, 527_040),
        // Unlike a global's, the variable is not even read beside the flag.
        (Some("5"), Some("nonsense"), 5),
    ] {
        let bed = TestBed::new();
        let served = Served::start_with(&bed, |cmd| {
            if let Some(env) = env {
                cmd.env("QF_MAX_SPAN_BARS", env);
            }
            if let Some(flag) = flag {
                cmd.args(["--max-span-bars", flag]);
            }
        });
        // One bar more than the limit, which the refusal names.
        let end = expected * 60_000;
        let (status, body) = get(
            served.address,
            &format!(
                "/v1/candles?exchange=binance&category=spot&symbol=BTCUSDT&interval=1m\
                 &start_open_ms=0&end_open_ms={end}"
            ),
        );
        assert_eq!(status, 400, "flag {flag:?}, variable {env:?}: {body}");
        assert!(
            body.contains(&format!(
                "the range spans {} bars of 1m, more than the {expected} this server serves",
                expected + 1
            )),
            "flag {flag:?}, variable {env:?}: {body}"
        );
    }
}

/// The flags of the limits on what callers ask, each with its variable.
const REQUEST_LIMITS: [(&str, &str); 4] = [
    ("--max-queued-jobs", "QF_MAX_QUEUED_JOBS"),
    ("--max-submissions-per-min", "QF_MAX_SUBMISSIONS_PER_MIN"),
    (
        "--max-history-requests-per-min",
        "QF_MAX_HISTORY_REQUESTS_PER_MIN",
    ),
    ("--max-subscriptions", "QF_MAX_SUBSCRIPTIONS"),
];

#[test]
fn history_rate_flag_beats_its_variable_and_the_refusal_names_the_one_that_won() {
    for (flag, env, expected) in [
        (Some("2"), Some("3"), 2_u64),
        (None, Some("3"), 3),
        // Unlike a global's, the variable is not even read beside the flag.
        (Some("2"), Some("nonsense"), 2),
    ] {
        let bed = TestBed::new();
        let served = Served::start_with(&bed, |cmd| {
            if let Some(env) = env {
                cmd.env("QF_MAX_HISTORY_REQUESTS_PER_MIN", env);
            }
            if let Some(flag) = flag {
                cmd.args(["--max-history-requests-per-min", flag]);
            }
        });
        // A minute's worth pass at once, and the next is one too many.
        for turn in 1..=expected {
            let (status, body) = get(served.address, "/v1/markets");
            assert_eq!(
                status, 200,
                "turn {turn}, flag {flag:?}, variable {env:?}: {body}"
            );
        }
        let refused = fetch(served.address, "/v1/markets", &[]);
        assert_eq!(refused.status, 429, "{}", refused.text());
        let envelope: serde_json::Value = refused.json();
        assert_eq!(envelope["error"]["code"], "rate_limited");
        assert_eq!(
            envelope["error"]["limit"],
            serde_json::json!({"name": "max_history_requests_per_min", "value": expected}),
            "flag {flag:?}, variable {env:?}"
        );
        // Whole seconds, at most one request's share of the minute.
        let wait: u64 = refused
            .header("retry-after")
            .and_then(|seconds| seconds.parse().ok())
            .unwrap_or_else(|| panic!("no seconds to wait: {}", refused.text()));
        assert!((1..=60 / expected).contains(&wait), "{wait} s");
        // What is no history request is answered all the same.
        assert_eq!(get(served.address, "/healthz").0, 200);
        assert_eq!(get(served.address, "/v1/runtime").0, 200);
    }
}

#[test]
fn max_subscriptions_flag_beats_its_variable_and_a_session_reads_it_in_its_welcome() {
    for (flag, env, expected) in [
        (Some("2"), Some("5"), 2_u32),
        (None, Some("5"), 5),
        (None, None, 16),
        // Unlike a global's, the variable is not even read beside the flag.
        (Some("2"), Some("nonsense"), 2),
    ] {
        let bed = TestBed::new();
        let served = Served::start_with(&bed, |cmd| {
            if let Some(env) = env {
                cmd.env("QF_MAX_SUBSCRIPTIONS", env);
            }
            if let Some(flag) = flag {
                cmd.args(["--max-subscriptions", flag]);
            }
        });
        let mut session = Session::greeting(served.address, "test-token");
        let ServerFrame::Welcome(welcome) = session.frame() else {
            panic!("no welcome, flag {flag:?}, variable {env:?}");
        };
        assert_eq!(
            welcome.limits.max_subscriptions, expected,
            "flag {flag:?}, variable {env:?}"
        );
    }
}

#[test]
fn a_request_limit_of_none_is_refused_before_anything_is_opened() {
    for (flag, _) in REQUEST_LIMITS {
        let bed = TestBed::new();
        let mut cmd = serve_cmd(&bed);
        cmd.args(SERVE_RUN).args([flag, "0"]);
        cmd.assert()
            .code(2)
            .stderr(predicate::str::contains(format!(
                "invalid value '0' for '{flag} <COUNT>'"
            )));
        assert!(!bed.db_path().exists(), "{flag} 0 created a database");
    }
}

#[test]
fn job_concurrency_flag_beats_its_variable_and_the_variable_beats_the_default() {
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let default = (cores / 2).max(1).to_string();
    for (flag, env, expected) in [
        (Some("3"), Some("5"), "3"),
        (None, Some("5"), "5"),
        (None, None, default.as_str()),
        // Unlike a global's, the variable is not even read beside the flag.
        (Some("3"), Some("nonsense"), "3"),
    ] {
        let bed = TestBed::new();
        let served = Served::start_with(&bed, |cmd| {
            if let Some(env) = env {
                cmd.env("QF_JOB_CONCURRENCY", env);
            }
            if let Some(flag) = flag {
                cmd.args(["--job-concurrency", flag]);
            }
        });
        assert_eq!(
            served.job_concurrency, expected,
            "flag {flag:?}, variable {env:?}"
        );
    }

    // No server runs no jobs at all.
    let bed = TestBed::new();
    let mut cmd = serve_cmd(&bed);
    cmd.args(SERVE_RUN).args(["--job-concurrency", "0"]);
    cmd.assert().code(2).stderr(predicate::str::contains(
        "invalid value '0' for '--job-concurrency <COUNT>'",
    ));
    assert!(
        !bed.db_path().exists(),
        "a concurrency of 0 created a database"
    );
}

/// The flags of the per-job limits, each with its variable.
const JOB_LIMITS: [(&str, &str); 3] = [
    ("--job-cpu-secs", "QF_JOB_CPU_SECS"),
    ("--job-memory-mib", "QF_JOB_MEMORY_MIB"),
    ("--job-wall-secs", "QF_JOB_WALL_SECS"),
];

#[test]
fn job_limit_flags_beat_their_variables_and_the_variables_beat_the_defaults() {
    for (flags, variables, expected) in [
        (
            Some(["7", "3000", "9"]),
            Some(["70", "3500", "90"]),
            "cpu 7 s, memory 3000 MiB, wall clock 9 s",
        ),
        (
            None,
            Some(["70", "3500", "90"]),
            "cpu 70 s, memory 3500 MiB, wall clock 90 s",
        ),
        (None, None, "cpu 600 s, memory 4096 MiB, wall clock 1800 s"),
        // Unlike a global's, a variable is not even read beside its flag.
        (
            Some(["7", "3000", "9"]),
            Some(["nonsense"; 3]),
            "cpu 7 s, memory 3000 MiB, wall clock 9 s",
        ),
    ] {
        let bed = TestBed::new();
        let served = Served::start_with(&bed, |cmd| {
            for (index, (flag, variable)) in JOB_LIMITS.iter().enumerate() {
                if let Some(values) = variables {
                    cmd.env(variable, values[index]);
                }
                if let Some(values) = flags {
                    cmd.args([flag, values[index]]);
                }
            }
        });
        assert_eq!(
            served.job_limits, expected,
            "flags {flags:?}, variables {variables:?}"
        );
    }

    // A limit of nothing is no limit.
    for (flag, _) in JOB_LIMITS {
        let bed = TestBed::new();
        let mut cmd = serve_cmd(&bed);
        cmd.args(SERVE_RUN).args([flag, "0"]);
        let placeholder = if flag == "--job-memory-mib" {
            "MIB"
        } else {
            "SECS"
        };
        cmd.assert()
            .code(2)
            .stderr(predicate::str::contains(format!(
                "invalid value '0' for '{flag} <{placeholder}>'"
            )));
        assert!(!bed.db_path().exists(), "{flag} 0 created a database");
    }
}

#[test]
fn job_python_flag_beats_its_variable_and_an_interpreter_that_is_no_file_is_refused_first() {
    // Neither path is there: the refusal names the one that was read, and
    // comes before the store is created.
    let bed = TestBed::new();
    let (flag, variable) = (bed.dir().join("flag-python"), bed.dir().join("env-python"));
    for (given_flag, given_variable, named) in [
        (Some(&flag), Some(&variable), &flag),
        (None, Some(&variable), &variable),
    ] {
        let mut cmd = serve_cmd(&bed);
        if let Some(path) = given_variable {
            cmd.env("QF_JOB_PYTHON", path);
        }
        cmd.args(SERVE_RUN);
        if let Some(path) = given_flag {
            cmd.arg("--job-python").arg(path);
        }
        cmd.assert()
            .code(1)
            .stderr(predicate::str::contains(format!(
                "the Python interpreter for jobs, {}, is not a file: set --job-python or \
                 QF_JOB_PYTHON to the interpreter of the environment jobs run in",
                named.display()
            )));
        assert!(
            !bed.db_path().exists(),
            "an interpreter that is no file created a database"
        );
    }

    // Neither given, the workers run no bundle.
    let served = Served::start(&bed);
    assert_eq!(served.job_runtime, "none");
}

#[test]
fn an_exported_but_empty_variable_never_falls_back_to_the_default() {
    // clap rejects the empty path before anything is opened or created.
    let bed = TestBed::new();
    let mut cmd = db_cmd(&bed);
    cmd.env("QF_DB", "").args(DATA_VALIDATE);
    cmd.assert().code(2).stderr(predicate::str::contains(
        "a value is required for '--db <DB>'",
    ));
    assert!(
        created_databases(&bed).is_empty(),
        "an empty QF_DB created a database"
    );

    // An empty URL fails to parse, before the database is created; it never
    // becomes the production default.
    let bed = TestBed::new();
    let mut cmd = base_url_cmd(&bed);
    cmd.env("QF_BASE_URL", "").args(live_preview());
    cmd.assert()
        .code(1)
        .stdout(predicate::str::contains("api.binance.com").not())
        .stderr(predicate::str::contains("failed to parse --base-url"));
    assert!(
        !bed.db_path().exists(),
        "an empty QF_BASE_URL created a database"
    );

    // An empty name is no exchange.
    let bed = TestBed::new();
    let mut cmd = exchange_cmd(&bed);
    cmd.env("QF_EXCHANGE", "").args(DATA_VALIDATE);
    cmd.assert()
        .code(2)
        .stderr(predicate::str::contains(
            "a value is required for '--exchange <EXCHANGE>'",
        ))
        .stderr(predicate::str::contains(registered_exchanges()));
    assert!(
        !bed.db_path().exists(),
        "an empty QF_EXCHANGE created a database"
    );

    // An empty filter turns logging off rather than restoring info.
    let bed = TestBed::new();
    let mut cmd = log_level_cmd(&bed);
    cmd.env("QF_LOG", "").args(DATA_VALIDATE);
    assert!(
        !logs_startup_info(&mut cmd),
        "an empty QF_LOG fell back to the default info level"
    );

    // An empty address is no address, and an empty limit no limit: clap
    // refuses both before anything is opened or bound.
    let bed = TestBed::new();
    let mut cmd = serve_cmd(&bed);
    cmd.env("QF_LISTEN", "").args(SERVE_RUN);
    cmd.assert().code(2).stderr(predicate::str::contains(
        "invalid value '' for '--listen <LISTEN>'",
    ));
    assert!(
        !bed.db_path().exists(),
        "an empty QF_LISTEN created a database"
    );

    let bed = TestBed::new();
    let held = held_port();
    let mut cmd = serve_cmd(&bed);
    cmd.env("QF_MAX_SPAN_BARS", "")
        .args(SERVE_RUN)
        .args(["--listen", &address_of(&held)]);
    cmd.assert().code(2).stderr(predicate::str::contains(
        "invalid value '' for '--max-span-bars <MAX_SPAN_BARS>'",
    ));
    assert!(
        !bed.db_path().exists(),
        "an empty QF_MAX_SPAN_BARS created a database"
    );

    let bed = TestBed::new();
    let held = held_port();
    let mut cmd = serve_cmd(&bed);
    cmd.env("QF_JOB_CONCURRENCY", "")
        .args(SERVE_RUN)
        .args(["--listen", &address_of(&held)]);
    cmd.assert().code(2).stderr(predicate::str::contains(
        "invalid value '' for '--job-concurrency <COUNT>'",
    ));
    assert!(
        !bed.db_path().exists(),
        "an empty QF_JOB_CONCURRENCY created a database"
    );

    for (flag, variable) in JOB_LIMITS {
        let bed = TestBed::new();
        let held = held_port();
        let mut cmd = serve_cmd(&bed);
        cmd.env(variable, "")
            .args(SERVE_RUN)
            .args(["--listen", &address_of(&held)]);
        let placeholder = if flag == "--job-memory-mib" {
            "MIB"
        } else {
            "SECS"
        };
        cmd.assert()
            .code(2)
            .stderr(predicate::str::contains(format!(
                "invalid value '' for '{flag} <{placeholder}>'"
            )));
        assert!(
            !bed.db_path().exists(),
            "an empty {variable} created a database"
        );
    }

    for (flag, variable) in REQUEST_LIMITS {
        let bed = TestBed::new();
        let held = held_port();
        let mut cmd = serve_cmd(&bed);
        cmd.env(variable, "")
            .args(SERVE_RUN)
            .args(["--listen", &address_of(&held)]);
        cmd.assert()
            .code(2)
            .stderr(predicate::str::contains(format!(
                "invalid value '' for '{flag} <COUNT>'"
            )));
        assert!(
            !bed.db_path().exists(),
            "an empty {variable} created a database"
        );
    }

    // An empty interpreter is none, and never the server running no bundle.
    let bed = TestBed::new();
    let held = held_port();
    let mut cmd = serve_cmd(&bed);
    cmd.env("QF_JOB_PYTHON", "")
        .args(SERVE_RUN)
        .args(["--listen", &address_of(&held)]);
    cmd.assert().code(2).stderr(predicate::str::contains(
        "a value is required for '--job-python <PATH>'",
    ));
    assert!(
        !bed.db_path().exists(),
        "an empty QF_JOB_PYTHON created a database"
    );

    // An empty transport is none, and never the default's pages.
    let bed = TestBed::new();
    let mut cmd = transport_cmd(&bed, UNROUTABLE_URL);
    cmd.env("QF_TRANSPORT", "");
    cmd.assert().code(2).stderr(predicate::str::contains(
        "a value is required for '--transport <TRANSPORT>'",
    ));
    assert!(
        !bed.db_path().exists(),
        "an empty QF_TRANSPORT created a database"
    );

    // An empty data source is no server's URL, and never the exchange's
    // own bars: it fails as a flag's does, before the database is created.
    for command in BARS_FROM {
        let bed = TestBed::new();
        let mut cmd = data_source_cmd(&bed, command);
        cmd.env("QF_DATA_SOURCE", "");
        cmd.assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains(
                "--data-source: invalid server URL: relative URL without a base",
            ));
        assert!(
            !bed.db_path().exists(),
            "an empty QF_DATA_SOURCE created a database"
        );
    }
}

/// The `Authorization` header of the one request a `--remote` run sends to
/// a server that is not QuantForge: it answers `GET /version` with `404`,
/// which ends the run.
fn remote_authorization(configure: impl FnOnce(&mut Command)) -> Option<String> {
    authorization_sent(|bed, address| {
        let mut cmd = unpinned_cmd(bed);
        cmd.args(["--log-level", "error", "backtest", "--symbol", "BTCUSDT"])
            .args(["--remote", &format!("http://{address}")])
            .args(["--strategy", stand_in::FILE, "--entry", stand_in::ENTRY]);
        configure(&mut cmd);
        cmd
    })
}

/// The `Authorization` header of the one request the command `run` builds
/// sends to the address it is given, where something that is not QuantForge
/// listens: it answers `GET /version` with `404`, which ends the command.
fn authorization_sent(
    run: impl FnOnce(&TestBed, std::net::SocketAddr) -> Command,
) -> Option<String> {
    use std::io::{BufRead, BufReader, Write};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let address = listener.local_addr().expect("its address");
    let recorder = std::thread::spawn(move || {
        let stream = accept_within(&listener)?;
        let mut reader = BufReader::new(stream.try_clone().expect("the stream"));
        let mut authorization = None;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).expect("a header");
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(": ")
                && name.eq_ignore_ascii_case("authorization")
            {
                authorization = Some(value.to_string());
            }
        }
        let mut stream = stream;
        stream
            .write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
            .expect("an answer");
        Some(authorization)
    });
    let bed = TestBed::new();
    run(&bed, address)
        .assert()
        .code(1)
        .stderr(predicate::str::contains("is it a QuantForge server?"))
        .stderr(predicate::str::contains("flag-token").not())
        .stderr(predicate::str::contains("env-token").not())
        .stderr(predicate::str::contains("hunter").not());
    recorder
        .join()
        .expect("the recorder")
        .expect("the run reached the server")
}

/// The next connection to `listener`, or `None` after 30 seconds, so that a
/// run that went elsewhere fails its test rather than hanging it.
fn accept_within(listener: &std::net::TcpListener) -> Option<std::net::TcpStream> {
    listener.set_nonblocking(true).expect("nonblocking");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).expect("blocking");
                return Some(stream);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => panic!("accept: {error}"),
        }
    }
    None
}

#[test]
fn a_remote_token_over_http_to_this_machine_never_goes_through_a_proxy() {
    let proxy = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let address = format!("http://{}", proxy.local_addr().expect("its address"));
    proxy.set_nonblocking(true).expect("nonblocking");
    let authorization = remote_authorization(|cmd| {
        cmd.args(["--remote-token", "flag-token"]);
        for variable in ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
            cmd.env(variable, &address);
        }
    });
    assert_eq!(authorization.as_deref(), Some("Bearer flag-token"));
    assert!(proxy.accept().is_err(), "the proxy was asked");
}

// A user and a password in a `--data-source` URL go with every request as
// HTTP Basic authentication, and are kept on their way as a token is.
#[test]
fn a_data_sources_user_and_password_over_http_to_this_machine_never_go_through_a_proxy() {
    let proxy = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let proxied = format!("http://{}", proxy.local_addr().expect("its address"));
    proxy.set_nonblocking(true).expect("nonblocking");
    for command in BARS_FROM {
        let authorization = authorization_sent(|bed, address| {
            let mut cmd = data_source_cmd(bed, command);
            cmd.args(["--data-source", &format!("http://reader:hunter@{address}")]);
            for variable in ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
                cmd.env(variable, &proxied);
            }
            cmd
        });
        // The server itself was asked, with the two as its own header.
        assert!(
            authorization
                .as_deref()
                .is_some_and(|sent| sent.starts_with("Basic ")),
            "{command}: {authorization:?}"
        );
        assert!(proxy.accept().is_err(), "{command}: the proxy was asked");
    }
}

#[test]
fn remote_token_flag_beats_its_variable_and_an_empty_one_sends_none() {
    for (flag, variable, sent) in [
        (
            Some("flag-token"),
            Some("env-token"),
            Some("Bearer flag-token"),
        ),
        (None, Some("env-token"), Some("Bearer env-token")),
        (Some("flag-token"), None, Some("Bearer flag-token")),
        (Some(""), Some("env-token"), None),
        (None, Some("  "), None),
        (None, None, None),
    ] {
        let authorization = remote_authorization(|cmd| {
            if let Some(flag) = flag {
                cmd.args(["--remote-token", flag]);
            }
            if let Some(variable) = variable {
                cmd.env("QF_REMOTE_TOKEN", variable);
            }
        });
        assert_eq!(
            authorization.as_deref(),
            sent,
            "flag {flag:?}, variable {variable:?}"
        );
    }
}

// --data-source-token: read as `--remote-token` is, by the commands that
// name a `--data-source`, and theirs alone.
#[test]
fn data_source_token_flag_beats_its_variable_and_an_empty_one_sends_none() {
    for command in BARS_FROM {
        for (flag, variable, sent) in [
            (
                Some("flag-token"),
                Some("env-token"),
                Some("Bearer flag-token"),
            ),
            (None, Some("env-token"), Some("Bearer env-token")),
            (Some("flag-token"), None, Some("Bearer flag-token")),
            (Some(""), Some("env-token"), None),
            (None, Some("  "), None),
            (None, None, None),
        ] {
            let authorization = authorization_sent(|bed, address| {
                let mut cmd = data_source_cmd(bed, command);
                cmd.args(["--data-source", &format!("http://{address}")]);
                if let Some(flag) = flag {
                    cmd.args(["--data-source-token", flag]);
                }
                if let Some(variable) = variable {
                    cmd.env("QF_DATA_SOURCE_TOKEN", variable);
                }
                // What a backtest's server is sent goes to no other.
                cmd.env("QF_REMOTE_TOKEN", "remote-token");
                cmd
            });
            assert_eq!(
                authorization.as_deref(),
                sent,
                "{command}: flag {flag:?}, variable {variable:?}"
            );
        }
    }
}

// serve run --server-token: its flag goes after `serve run`, and its
// variable is read only when the flag is absent. A server says whether it
// took a token, and which one lets a request in shows which it took.

/// The status `GET /version` is answered with at `address` to `token`.
fn let_in(address: std::net::SocketAddr, token: &str) -> u16 {
    let sent = format!("Bearer {token}");
    crate::history::fetch(address, "/version", &[("Authorization", &sent)]).status
}

#[test]
fn server_token_flag_beats_qf_server_token_and_without_either_the_server_is_open() {
    for (flag, variable, taken) in [
        (None, None, None),
        (None, Some("env-token"), Some("env-token")),
        (Some("flag-token"), Some("env-token"), Some("flag-token")),
        (Some("flag-token"), None, Some("flag-token")),
        // Unlike a global's, the variable is not even read beside the flag.
        (Some("flag-token"), Some("two words"), Some("flag-token")),
        // The space around a token is not part of it.
        (None, Some("  env-token "), Some("env-token")),
    ] {
        let bed = TestBed::new();
        let served = Served::start_with(&bed, |cmd| {
            if let Some(variable) = variable {
                cmd.env("QF_SERVER_TOKEN", variable);
            }
            if let Some(flag) = flag {
                cmd.args(["--server-token", flag]);
            }
        });
        let case = format!("flag {flag:?}, variable {variable:?}");
        let said = if taken.is_some() { "token" } else { "open" };
        assert_eq!(served.access, said, "{case}");
        for token in ["flag-token", "env-token"] {
            let answered = if taken.is_none_or(|taken| taken == token) {
                200
            } else {
                401
            };
            assert_eq!(let_in(served.address, token), answered, "{case}: {token}");
        }
    }
}

#[test]
fn a_server_token_that_is_empty_or_that_no_client_can_send_is_refused_before_the_store() {
    let empty = "--server-token is empty, and a server given a token never starts without one";
    let unsendable = "--server-token holds a character other than printable ASCII, or a space \
                      inside it: a client sends the token in a header";
    for (flag, variable, said) in [
        // An empty flag never falls back to the variable, nor to no token.
        (Some(""), Some("env-token"), empty),
        (Some("   "), None, empty),
        (None, Some(""), empty),
        (None, Some("  "), empty),
        (Some("two words"), None, unsendable),
        (None, Some("two words"), unsendable),
    ] {
        let bed = TestBed::new();
        let mut cmd = unpinned_cmd(&bed);
        cmd.args(["--log-level", "error", "--db"])
            .arg(bed.db_path())
            .args(["serve", "run", "--listen", "127.0.0.1:0"]);
        if let Some(variable) = variable {
            cmd.env("QF_SERVER_TOKEN", variable);
        }
        if let Some(flag) = flag {
            cmd.args(["--server-token", flag]);
        }
        let case = format!("flag {flag:?}, variable {variable:?}");
        let output = cmd
            .timeout(Duration::from_secs(60))
            .output()
            .expect("a run");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{case}: {output:?}");
        assert!(stderr.contains(said), "{case}: {stderr}");
        assert!(!stderr.contains("two words"), "{case}: {stderr}");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "", "{case}");
        assert!(!bed.db_path().exists(), "{case}: it created a database");
    }
}

// serve run --ingest and its three settings: what a server says it takes
// in, the line it is refused for, and what it asks of the stand-in.

#[test]
fn ingest_flag_beats_qf_ingest_and_a_market_that_cannot_be_read_is_refused_before_the_store() {
    let three = [
        "binance_spot BTCUSDT 1m",
        "binance_spot ETHUSDT 1m",
        "binance_spot SOLUSDT 15m",
    ];
    let cases: [(&[&str], Option<&str>, &[&str]); 5] = [
        (&[], None, &[]),
        (&[], Some("ETHUSDT:1m,solusdt:15m"), &three[1..]),
        (&["BTCUSDT:1m"], Some("ETHUSDT:1m"), &three[..1]),
        // Given again, and several at once.
        (&["BTCUSDT:1m", "ETHUSDT:1m,SOLUSDT:15m"], None, &three),
        // Unlike a global's, the variable is not even read beside the flag.
        (&["BTCUSDT:1m"], Some("nonsense"), &three[..1]),
    ];
    for (flags, variable, markets) in cases {
        let bed = TestBed::new();
        let served = Served::start_with(&bed, |cmd| {
            cmd.args(["--base-url", UNROUTABLE_URL]);
            if let Some(variable) = variable {
                cmd.env("QF_INGEST", variable);
            }
            for flag in flags {
                cmd.args(["--ingest", flag]);
            }
        });
        assert_eq!(
            served.ingest, markets,
            "flags {flags:?}, variable {variable:?}"
        );
    }

    // From either source, a market that cannot be read, or that is named
    // twice, is refused before anything is created.
    for (given, refusal) in [
        (
            "BTCUSDT",
            "--ingest takes a market as SYMBOL:INTERVAL, such as BTCUSDT:1m, and `BTCUSDT` is \
             not one",
        ),
        (":1m", "and `:1m` is not one"),
        ("BTCUSDT:7m", "failed to parse --ingest BTCUSDT:7m"),
        (
            "BTCUSDT:1m,btcusdt:1m",
            "--ingest names BTCUSDT 1m twice: a server takes a market in once",
        ),
    ] {
        for by_flag in [true, false] {
            let bed = TestBed::new();
            let mut cmd = serve_cmd(&bed);
            cmd.args(["--base-url", UNROUTABLE_URL]);
            if by_flag {
                cmd.args(SERVE_RUN).args(["--ingest", given]);
            } else {
                cmd.env("QF_INGEST", given).args(SERVE_RUN);
            }
            cmd.assert()
                .code(1)
                .stdout("")
                .stderr(predicate::str::contains(refusal));
            assert!(!bed.db_path().exists(), "{given} created a database");
        }
    }
}

#[test]
fn ingest_category_flag_beats_its_variable_and_the_variable_beats_spot() {
    // A store bound to no environment takes Spot in, and is refused a
    // futures line, by name, before it listens.
    for (flag, variable, line) in [
        (Some("inverse"), Some("linear"), "inverse"),
        (None, Some("linear"), "linear"),
        // Unlike a global's, the variable is not even read beside the flag.
        (Some("linear"), Some("nonsense"), "linear"),
    ] {
        let bed = TestBed::new();
        let mut cmd = serve_cmd(&bed);
        cmd.args(["--base-url", UNROUTABLE_URL]);
        if let Some(variable) = variable {
            cmd.env("QF_INGEST_CATEGORY", variable);
        }
        cmd.args(SERVE_RUN).args(["--ingest", "BTCUSDT:1m"]);
        if let Some(flag) = flag {
            cmd.args(["--ingest-category", flag]);
        }
        cmd.assert()
            .code(1)
            .stdout("")
            .stderr(predicate::str::contains(format!(
                "is not bound to an environment, and binance's {line} line is read from the \
                 hosts of one"
            )));
    }
    for (flag, variable) in [(None, None), (Some("spot"), Some("linear"))] {
        let bed = TestBed::new();
        let served = Served::start_with(&bed, |cmd| {
            cmd.args(["--base-url", UNROUTABLE_URL]);
            if let Some(variable) = variable {
                cmd.env("QF_INGEST_CATEGORY", variable);
            }
            cmd.args(["--ingest", "BTCUSDT:1m"]);
            if let Some(flag) = flag {
                cmd.args(["--ingest-category", flag]);
            }
        });
        assert_eq!(served.ingest, ["binance_spot BTCUSDT 1m"]);
    }

    let bed = TestBed::new();
    let mut cmd = serve_cmd(&bed);
    cmd.env("QF_INGEST_CATEGORY", "futures").args(SERVE_RUN);
    cmd.assert().code(2).stderr(predicate::str::contains(
        "invalid value 'futures' for '--ingest-category <CATEGORY>'",
    ));
    assert!(!bed.db_path().exists(), "a category created a database");
}

/// The stand-in's market, which a server takes in a bar of every second.
fn seconds() -> MarketId {
    MarketId::new(
        ExchangeId::BinanceSpot,
        Symbol::new("BTCUSDT").expect("a symbol"),
        Interval::S1,
    )
}

/// A server on `bed` that takes the stand-in's market in, with the
/// ingestion settings `configure` adds, once its store holds a bar of it.
fn ingesting(
    bed: &TestBed,
    stand_in: &StandIn,
    configure: impl FnOnce(&mut std::process::Command),
) -> Served {
    let served = Served::start_with(bed, |cmd| {
        cmd.args(["--base-url", &stand_in.url, "--ingest", "BTCUSDT:1s"]);
        configure(cmd);
    });
    let store = bed.store();
    let deadline = Instant::now() + Duration::from_secs(30);
    while store
        .max_open_time_ms(&seconds())
        .expect("a read")
        .is_none()
    {
        assert!(Instant::now() < deadline, "the server stored no bar");
        std::thread::sleep(Duration::from_millis(20));
    }
    served
}

#[test]
fn ingest_transport_flag_beats_its_variable_and_the_variable_beats_the_pages() {
    for (flag, variable, streamed) in [
        (None, None, false),
        (None, Some("ws"), true),
        (Some("rest"), Some("ws"), false),
        (Some("ws"), Some("rest"), true),
        // Unlike a global's, the variable is not even read beside the flag.
        (Some("rest"), Some("nonsense"), false),
    ] {
        let stand_in = StandIn::pushing();
        let bed = TestBed::new();
        let _served = ingesting(&bed, &stand_in, |cmd| {
            cmd.args(["--ingest-poll-secs", "1"]);
            if let Some(variable) = variable {
                cmd.env("QF_INGEST_TRANSPORT", variable);
            }
            if let Some(flag) = flag {
                cmd.args(["--ingest-transport", flag]);
            }
        });
        // A bar is stored: a server that follows the stream has connected
        // to it by then, and one that reads the pages never does.
        assert_eq!(
            !stand_in.upgrades().is_empty(),
            streamed,
            "flag {flag:?}, variable {variable:?}"
        );
    }

    let bed = TestBed::new();
    let mut cmd = serve_cmd(&bed);
    cmd.env("QF_INGEST_TRANSPORT", "WS").args(SERVE_RUN);
    cmd.assert().code(2).stderr(predicate::str::contains(
        "invalid value 'WS' for '--ingest-transport <TRANSPORT>'",
    ));
    assert!(!bed.db_path().exists(), "a transport created a database");
}

#[test]
fn ingest_poll_secs_flag_beats_its_variable_and_the_variable_beats_five_seconds() {
    // Over six seconds, a server that reads the pages every second asks for
    // them many times, and one that waits a minute, or five seconds, has
    // made its first pass and one more at most.
    for (flag, variable, often) in [
        (Some("1"), Some("60"), true),
        (None, Some("1"), true),
        (Some("60"), Some("1"), false),
        (None, None, false),
        // Unlike a global's, the variable is not even read beside the flag.
        (Some("1"), Some("nonsense"), true),
    ] {
        let stand_in = StandIn::pushing();
        let bed = TestBed::new();
        let served = Served::start_with(&bed, |cmd| {
            cmd.args(["--base-url", &stand_in.url, "--ingest", "BTCUSDT:1s"]);
            if let Some(variable) = variable {
                cmd.env("QF_INGEST_POLL_SECS", variable);
            }
            if let Some(flag) = flag {
                cmd.args(["--ingest-poll-secs", flag]);
            }
        });
        std::thread::sleep(Duration::from_secs(6));
        let asked = stand_in.pages().len();
        drop(served);
        assert_eq!(
            asked >= 4,
            often,
            "flag {flag:?}, variable {variable:?}: {asked} pages"
        );
    }

    let bed = TestBed::new();
    let mut cmd = serve_cmd(&bed);
    cmd.args(SERVE_RUN).args(["--ingest-poll-secs", "0"]);
    cmd.assert().code(2).stderr(predicate::str::contains(
        "invalid value '0' for '--ingest-poll-secs <SECS>'",
    ));
    assert!(!bed.db_path().exists(), "a pace of 0 created a database");
}

// --transport: a sync by the stream connects to it, which the stand-in of
// `streams` records; a sync over the pages connects to nothing.

/// Every setting but `--transport` pinned: a sync from `base_url` of the
/// seconds from five ago, ended after two iterations, which a sync by the
/// stream spends on its first pass and on the pass after it connects.
fn transport_cmd(bed: &TestBed, base_url: &str) -> Command {
    let mut cmd = unpinned_cmd(bed);
    cmd.args(["--log-level", "error", "--base-url", base_url, "--db"])
        .arg(bed.db_path())
        .args(["data", "sync", "--symbol", "BTCUSDT", "--interval", "1s"])
        .args(["--start", &ms_to_rfc3339(now_utc_ms() - 5_000)])
        .args(["--max-loops", "2", "--poll-secs", "1"]);
    cmd
}

#[test]
fn transport_flag_beats_qf_transport_and_qf_transport_beats_the_default() {
    for (flag, variable, streamed) in [
        (None, None, false),
        (None, Some("ws"), true),
        (None, Some("rest"), false),
        (Some("rest"), Some("ws"), false),
        (Some("ws"), Some("rest"), true),
        // Read only where the flag is absent, the variable is not checked
        // beside it either.
        (Some("rest"), Some("nonsense"), false),
    ] {
        let stand_in = StandIn::pushing();
        let bed = TestBed::new();
        let mut cmd = transport_cmd(&bed, &stand_in.url);
        if let Some(variable) = variable {
            cmd.env("QF_TRANSPORT", variable);
        }
        if let Some(flag) = flag {
            cmd.args(["--transport", flag]);
        }
        cmd.timeout(Duration::from_secs(60)).assert().success();
        assert_eq!(
            !stand_in.upgrades().is_empty(),
            streamed,
            "flag {flag:?}, variable {variable:?}"
        );
    }

    // Without its flag, a value the flag would refuse fails the command
    // before anything is created: only the wire form names a transport.
    for variable in ["nonsense", "WS"] {
        let bed = TestBed::new();
        let mut cmd = transport_cmd(&bed, UNROUTABLE_URL);
        cmd.env("QF_TRANSPORT", variable);
        cmd.assert()
            .code(2)
            .stderr(predicate::str::contains(format!(
                "invalid value '{variable}' for '--transport <TRANSPORT>'"
            )));
        assert!(
            !bed.db_path().exists(),
            "QF_TRANSPORT={variable} created a database"
        );
    }
}

// --data-source: a command connects to the server it names before it asks
// for a bar, and a server that is not there is named in its failure. Without
// one the exchange is asked, which is not there either, and says so in
// other words.

/// The commands that read a market's bars from a server.
const BARS_FROM: [&str; 2] = ["data sync", "trade run"];

const FLAG_SERVER: &str = "http://127.0.0.1:9/from-flag/";
const ENV_SERVER: &str = "http://127.0.0.1:9/from-env/";

/// Every setting but `--data-source` pinned: `command`, a sync or a dry
/// run, of BTCUSDT, at an exchange nothing answers for.
fn data_source_cmd(bed: &TestBed, command: &str) -> Command {
    let mut cmd = unpinned_cmd(bed);
    cmd.args(["--log-level", "error", "--base-url", UNROUTABLE_URL, "--db"])
        .arg(bed.db_path())
        .args(command.split(' '))
        .args(["--symbol", "BTCUSDT", "--max-loops", "1"]);
    if command == "trade run" {
        cmd.args(stand_in::strategy(&[3], &[4]));
    }
    cmd
}

#[test]
fn data_source_flag_beats_qf_data_source_and_qf_data_source_beats_the_default() {
    for command in BARS_FROM {
        for (flag, variable, asked) in [
            (None, None, None),
            (None, Some(ENV_SERVER), Some(ENV_SERVER)),
            (Some(FLAG_SERVER), Some(ENV_SERVER), Some(FLAG_SERVER)),
            // Read only where the flag is absent, the variable is not
            // checked beside it either.
            (Some(FLAG_SERVER), Some("nonsense"), Some(FLAG_SERVER)),
        ] {
            let bed = TestBed::new();
            let mut cmd = data_source_cmd(&bed, command);
            if let Some(variable) = variable {
                cmd.env("QF_DATA_SOURCE", variable);
            }
            if let Some(flag) = flag {
                cmd.args(["--data-source", flag]);
            }
            let output = cmd
                .timeout(Duration::from_secs(60))
                .output()
                .expect("a run");
            assert_eq!(output.status.code(), Some(1), "{command}: {output:?}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            let of_a_server = "could not reach the server at ";
            match asked {
                Some(server) => assert!(
                    stderr.contains(&format!("{of_a_server}{server}: "))
                        && stderr.contains("check --data-source"),
                    "{command}, flag {flag:?}, variable {variable:?}: {stderr}"
                ),
                // The exchange's failure, which names no server.
                None => assert!(
                    !stderr.contains(of_a_server) && stderr.contains("transport error"),
                    "{command}: {stderr}"
                ),
            }
        }

        // Without its flag, a value the flag would refuse fails the command
        // before anything is created, and is not repeated: a URL can hold
        // a password.
        let bed = TestBed::new();
        let mut cmd = data_source_cmd(&bed, command);
        cmd.env("QF_DATA_SOURCE", "ftp://reader:hunter@qf.example");
        cmd.assert()
            .code(1)
            .stderr(predicate::str::contains(
                "--data-source: invalid server URL: a server's URL starts with http:// or https://",
            ))
            .stderr(predicate::str::contains("hunter").not());
        assert!(
            !bed.db_path().exists(),
            "{command}: a QF_DATA_SOURCE that is no server's URL created a database"
        );
    }
}
