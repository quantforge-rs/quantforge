use assert_cmd::Command;
use predicates::prelude::*;
use quantforge::{Candle, CandleStore, ExchangeId, Interval, MarketId, SqliteStore, Symbol};
use rust_decimal::Decimal;
use tempfile::tempdir;

/// The binary with every exchange, server and storage setting a shell could
/// leak in removed, so each test supplies the ones it needs by flag. The renamed
/// `QF_BINANCE_BASE_URL` goes too: the binary refuses to run while it is
/// set.
fn quantforge() -> Command {
    let mut cmd = Command::cargo_bin("quantforge").expect("binary");
    for variable in [
        "QF_EXCHANGE",
        "QF_BASE_URL",
        "QF_BINANCE_BASE_URL",
        "QF_API_KEY",
        "QF_API_SECRET",
        "QF_LISTEN",
        "QF_MAX_SPAN_BARS",
        "QF_JOB_CONCURRENCY",
        "QF_JOB_CPU_SECS",
        "QF_JOB_MEMORY_MIB",
        "QF_JOB_WALL_SECS",
        "QF_JOB_PYTHON",
        "QF_PYTHON",
        "QF_STORAGE",
        "QF_POSTGRES_URL",
        "QF_POSTGRES_POOL_SIZE",
        "QF_POSTGRES_CONNECT_TIMEOUT_SECS",
        "QF_REMOTE_TOKEN",
    ] {
        cmd.env_remove(variable);
    }
    cmd
}

#[test]
fn help_lists_v020_command_groups() {
    let mut cmd = quantforge();
    cmd.arg("--help");
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("data"))
        .stdout(predicate::str::contains("backtest"))
        .stdout(predicate::str::contains("trade"))
        .stdout(predicate::str::contains("monitor"));
}

#[test]
fn data_validate_reports_the_requested_interval() {
    let tempdir = tempdir().expect("tempdir");
    let db_path = tempdir.path().join("market.sqlite");

    let mut cmd = quantforge();
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("error")
        .args([
            "data",
            "validate",
            "--symbol",
            "BTCUSDT",
            "--interval",
            "8h",
        ]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("market: binance_spot BTCUSDT 8h"))
        .stdout(predicate::str::contains("candles: 0"))
        .stdout(predicate::str::contains("issues: 0"));
}

#[test]
fn data_validate_exits_non_zero_when_issues_found() {
    let tempdir = tempdir().expect("tempdir");
    let db_path = tempdir.path().join("market.sqlite");

    let store = SqliteStore::new(&db_path);
    CandleStore::init(&store).expect("init store");
    let market = MarketId::new(
        ExchangeId::BinanceSpot,
        Symbol::new("BTCUSDT").expect("symbol"),
        Interval::M1,
    );
    // Two otherwise-valid 1m candles with one missing bar between them:
    // exactly one Gap issue, deterministically.
    let candles: Vec<Candle> = [0i64, 120_000]
        .iter()
        .map(|&open_time_ms| Candle {
            open_time_ms,
            close_time_ms: open_time_ms + 59_999,
            open: Decimal::ONE,
            high: Decimal::ONE,
            low: Decimal::ONE,
            close: Decimal::ONE,
            volume: Decimal::ONE,
            trades: Some(1),
        })
        .collect();
    store
        .upsert_candles(&market, &candles)
        .expect("seed candles");

    let mut cmd = quantforge();
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("error")
        .args([
            "data",
            "validate",
            "--symbol",
            "BTCUSDT",
            "--interval",
            "1m",
        ]);
    cmd.assert()
        .failure()
        .stdout(predicate::str::contains("candles: 2"))
        .stdout(predicate::str::contains("issues: 1"))
        .stdout(predicate::str::contains("Gap"))
        .stderr(predicate::str::contains("data validate found 1 issue(s)"));
}

#[test]
fn backtest_rejects_zero_cash() {
    let tempdir = tempdir().expect("tempdir");
    let db_path = tempdir.path().join("market.sqlite");

    let mut cmd = quantforge();
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("error")
        .args([
            "backtest",
            "--symbol",
            "BTCUSDT",
            "--interval",
            "1m",
            "--cash",
            "0",
        ]);
    cmd.assert().failure().stderr(predicate::str::contains(
        "--cash must be greater than 0, got 0",
    ));
}

#[test]
fn backtest_rejects_negative_fee_bps() {
    let tempdir = tempdir().expect("tempdir");
    let db_path = tempdir.path().join("market.sqlite");

    let mut cmd = quantforge();
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("error")
        .args([
            "backtest",
            "--symbol",
            "BTCUSDT",
            "--interval",
            "1m",
            "--fee-bps=-1",
        ]);
    cmd.assert().failure().stderr(predicate::str::contains(
        "--fee-bps must be zero or greater, got -1",
    ));
}

#[test]
fn trade_run_rejects_zero_quote_order_qty_before_any_network() {
    let tempdir = tempdir().expect("tempdir");
    let db_path = tempdir.path().join("market.sqlite");

    let mut cmd = quantforge();
    // Unroutable base URL: if argument validation ever regresses, this test
    // fails on a refused connection instead of touching the real API.
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("error")
        .arg("--base-url")
        .arg("http://127.0.0.1:9/")
        .args([
            "trade",
            "run",
            "--symbol",
            "BTCUSDT",
            "--interval",
            "1m",
            "--quote-order-qty",
            "0",
        ]);
    cmd.assert().failure().stderr(predicate::str::contains(
        "--quote-order-qty must be greater than 0, got 0",
    ));
}

#[test]
fn data_sync_rejects_zero_poll_secs() {
    let tempdir = tempdir().expect("tempdir");
    let db_path = tempdir.path().join("market.sqlite");

    let mut cmd = quantforge();
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("error")
        .arg("--base-url")
        .arg("http://127.0.0.1:9/")
        .args(["data", "sync", "--symbol", "BTCUSDT", "--poll-secs", "0"]);
    cmd.assert().failure().stderr(predicate::str::contains(
        "invalid value '0' for '--poll-secs",
    ));
}

#[test]
fn monitor_watch_rejects_zero_poll_secs_without_credentials() {
    let tempdir = tempdir().expect("tempdir");
    let db_path = tempdir.path().join("market.sqlite");

    let mut cmd = quantforge();
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("error")
        .args([
            "monitor",
            "watch",
            "--symbol",
            "BTCUSDT",
            "--poll-secs",
            "0",
        ]);
    cmd.assert().failure().stderr(predicate::str::contains(
        "invalid value '0' for '--poll-secs",
    ));
}

// --listen takes an IP address, never a name to resolve.
#[test]
fn serve_run_rejects_a_listen_address_that_is_not_an_ip_and_port_before_creating_anything() {
    let tempdir = tempdir().expect("tempdir");
    let db_path = tempdir.path().join("market.sqlite");

    let mut cmd = quantforge();
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("error")
        .args(["serve", "run", "--listen", "localhost:9600"]);
    cmd.assert().code(2).stderr(predicate::str::contains(
        "invalid value 'localhost:9600' for '--listen <LISTEN>': invalid socket address syntax",
    ));
    assert!(!db_path.exists(), "a refused address created a database");
}

#[test]
fn trade_run_live_without_yes_prints_preview_and_exits_zero_before_any_network() {
    let tempdir = tempdir().expect("tempdir");
    let db_path = tempdir.path().join("market.sqlite");

    let mut cmd = quantforge();
    // Credentials are removed so a gate regression degrades to the offline
    // credentials error instead of reaching the network; the unroutable URL
    // backstops that. Piped stdio means the non-interactive preview branch.
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("error")
        .arg("--base-url")
        .arg("http://127.0.0.1:9/")
        .args(["trade", "run", "--symbol", "BTCUSDT", "--mode", "live"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains(
            "refusing to start live trading without --yes",
        ))
        .stdout(predicate::str::contains(
            "would run strategy sma_cross on binance_spot BTCUSDT 1m",
        ))
        .stdout(predicate::str::contains(
            "with REAL orders via http://127.0.0.1:9/",
        ))
        .stdout(predicate::str::contains(
            "re-run with --yes to confirm, or use --mode dry-run",
        ))
        .stdout(predicate::str::contains("run_id:").not());
}

#[test]
fn trade_run_live_preview_marks_production_endpoints() {
    let tempdir = tempdir().expect("tempdir");
    let db_path = tempdir.path().join("market.sqlite");

    let mut cmd = quantforge();
    // The preview returns before any client use, so the production URL is
    // never contacted.
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("error")
        .arg("--base-url")
        .arg("https://api.binance.com/")
        .args(["trade", "run", "--symbol", "BTCUSDT", "--mode", "live"]);
    cmd.assert().success().stdout(predicate::str::contains(
        "with REAL orders via https://api.binance.com/ (PRODUCTION)",
    ));
}

#[test]
fn trade_run_live_with_yes_requires_credentials_before_any_network() {
    let tempdir = tempdir().expect("tempdir");
    let db_path = tempdir.path().join("market.sqlite");

    let mut cmd = quantforge();
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("error")
        .arg("--base-url")
        .arg("http://127.0.0.1:9/")
        .args([
            "trade", "run", "--symbol", "BTCUSDT", "--mode", "live", "--yes",
        ]);
    cmd.assert().failure().stderr(predicate::str::contains(
        "trade run --mode live requires exchange credentials",
    ));
}

#[test]
fn trade_run_live_with_yes_warns_on_production_endpoint_and_still_requires_credentials() {
    let tempdir = tempdir().expect("tempdir");
    let db_path = tempdir.path().join("market.sqlite");

    let mut cmd = quantforge();
    // The credentials error fires while constructing the engine, before any
    // request, so the production URL is never contacted.
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("warn")
        .arg("--base-url")
        .arg("https://api.binance.com/")
        .args([
            "trade", "run", "--symbol", "BTCUSDT", "--mode", "live", "--yes",
        ]);
    // The tracing fmt subscriber writes to stdout; the anyhow error goes to
    // stderr.
    cmd.assert()
        .failure()
        .stdout(predicate::str::contains(
            "live trading against a PRODUCTION endpoint",
        ))
        .stderr(predicate::str::contains(
            "trade run --mode live requires exchange credentials",
        ));
}

#[test]
fn trade_run_defaults_to_dry_run_and_never_engages_live_gates() {
    let tempdir = tempdir().expect("tempdir");
    let db_path = tempdir.path().join("market.sqlite");

    let mut cmd = quantforge();
    // Dry-run proceeds to the bootstrap sync and dies on the unroutable URL;
    // the connection-error text differs per OS, so only the absence of the
    // live gates is asserted.
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("error")
        .arg("--base-url")
        .arg("http://127.0.0.1:9/")
        .args(["trade", "run", "--symbol", "BTCUSDT", "--max-loops", "1"]);
    cmd.assert()
        .failure()
        .stdout(predicate::str::contains("refusing to start live trading").not())
        .stderr(predicate::str::contains("requires exchange credentials").not());
}

#[test]
fn trade_run_help_documents_dry_run_as_the_default_mode() {
    let mut cmd = quantforge();
    cmd.args(["trade", "run", "--help"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("[default: dry-run]"))
        .stdout(predicate::str::contains("--yes"));
}

#[test]
fn data_validate_rejects_invalid_interval_with_clear_error() {
    let tempdir = tempdir().expect("tempdir");
    let db_path = tempdir.path().join("market.sqlite");

    let mut cmd = quantforge();
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("error")
        .args([
            "data",
            "validate",
            "--symbol",
            "BTCUSDT",
            "--interval",
            "7m",
        ]);
    cmd.assert()
        .failure()
        .stderr(predicate::str::contains("invalid interval: 7m"));
}

#[test]
fn backtest_reproduces_pinned_summary_for_seeded_fixture() {
    let tempdir = tempdir().expect("tempdir");
    let db_path = tempdir.path().join("market.sqlite");

    let store = SqliteStore::new(&db_path);
    CandleStore::init(&store).expect("init store");
    let market = MarketId::new(
        ExchangeId::BinanceSpot,
        Symbol::new("BTCUSDT").expect("symbol"),
        Interval::M1,
    );
    // Same regression fixture as the engine-level test in `src/engine/backtest.rs`
    // (see `sma_cross_fixture` there for the design notes): with fast=2,
    // slow=3, cash=10010, and fee 10 bps, every division behind the pinned
    // output is exact in `Decimal`, producing one fee-driven losing trade,
    // one winning trade closed out at the end, and a 10% max drawdown.
    let candles: Vec<Candle> = [
        ("96", "97"),
        ("97", "99"),
        ("99", "101"),
        ("100", "103"),
        ("103", "105"),
        ("105", "110"),
        ("110", "103"),
        ("103", "99"),
        ("100.1", "98"),
        ("98", "97"),
        ("97", "99"),
        ("99", "101"),
        ("99.9", "103"),
        ("103", "105"),
        ("105", "110.11"),
    ]
    .iter()
    .enumerate()
    .map(|(index, (open, close))| {
        let open: Decimal = open.parse().expect("decimal");
        let close: Decimal = close.parse().expect("decimal");
        let open_time_ms = index as i64 * 60_000;
        Candle {
            open_time_ms,
            close_time_ms: open_time_ms + 59_999,
            open,
            high: open.max(close),
            low: open.min(close),
            close,
            volume: Decimal::ONE,
            trades: Some(1),
        }
    })
    .collect();
    store
        .upsert_candles(&market, &candles)
        .expect("seed candles");

    let mut cmd = quantforge();
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("error")
        .args([
            "backtest",
            "--symbol",
            "BTCUSDT",
            "--interval",
            "1m",
            "--fast",
            "2",
            "--slow",
            "3",
            "--cash",
            "10010",
            "--fee-bps",
            "10",
        ]);
    // Full lines pinned verbatim, newline-anchored: the summary decimals'
    // trailing zeros are deterministic `Decimal` scale propagation and part
    // of the stdout contract.
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("strategy: sma_cross\n"))
        .stdout(predicate::str::contains("final_equity: 10999.98900\n"))
        .stdout(predicate::str::contains("total_return_pct: 9.89000\n"))
        .stdout(predicate::str::contains("max_drawdown_pct: 10.00\n"))
        .stdout(predicate::str::contains("trade_count: 2\n"))
        .stdout(predicate::str::contains(
            "trade: entry=180000 @ 100 exit=480000 @ 100.1 qty=100 gross_pnl=-10.0100\n",
        ))
        .stdout(predicate::str::contains(
            "trade: entry=720000 @ 99.9 exit=899999 @ 110.11 qty=100 gross_pnl=999.99900\n",
        ));
}

/// A database whose VFS has no shared memory: asking for WAL there leaves
/// the journal as it was, and no error says so.
#[cfg(unix)]
const WEAK_DB: &str = "file:market.sqlite?vfs=unix-dotfile";

#[cfg(unix)]
#[test]
fn a_live_run_refuses_a_store_that_cannot_keep_its_commits_before_any_request() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut command = quantforge();
    command
        .current_dir(dir.path())
        .args(["--db", WEAK_DB, "--log-level", "error"])
        .args(["--base-url", "http://127.0.0.1:9/"])
        .args(["--api-key", "key", "--api-secret", "secret"])
        .args([
            "trade", "run", "--symbol", "BTCUSDT", "--mode", "live", "--yes",
        ]);
    command
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "storage cannot keep its commits: journal_mode is delete, and needs wal",
        ))
        .stderr(predicate::str::contains("local disk"))
        .stderr(predicate::str::contains("secret").not());
}

#[cfg(unix)]
#[test]
fn trade_close_refuses_a_store_that_cannot_keep_its_commits() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut command = quantforge();
    command
        .current_dir(dir.path())
        .args(["--db", WEAK_DB, "--log-level", "error"])
        .args(["--base-url", "http://127.0.0.1:9/"])
        .args(["--api-key", "key", "--api-secret", "secret"])
        .args([
            "trade", "close", "--symbol", "BTCUSDT", "--run-id", "run-1", "--yes",
        ]);
    command.assert().failure().stderr(predicate::str::contains(
        "storage cannot keep its commits: journal_mode is delete, and needs wal",
    ));
}

#[cfg(unix)]
#[test]
fn any_other_command_on_such_a_store_runs_and_warns() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut command = quantforge();
    command
        .current_dir(dir.path())
        .args(["--db", WEAK_DB, "--log-level", "warn"])
        .args(["store", "status"]);
    command
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "this store's commits may not survive a crash, and live trading refuses it",
        ))
        .stdout(predicate::str::contains(
            "durability: weakened (journal_mode=delete synchronous=full fullfsync=on)",
        ));
}

#[test]
fn store_status_reports_a_fresh_store_as_unbound_and_inactive() {
    let tempdir = tempdir().expect("tempdir");
    let db_path = tempdir.path().join("market.sqlite");

    let mut cmd = quantforge();
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("error")
        .args(["store", "status"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains(format!(
            "schema_version: {}",
            quantforge::storage::sqlite::SCHEMA_VERSION
        )))
        .stdout(predicate::str::contains("environment: undeclared"))
        .stdout(predicate::str::contains("activation: inactive"))
        .stdout(predicate::str::contains("activation_epoch: 0"))
        .stdout(predicate::str::contains("migrations: 1"))
        .stdout(predicate::str::contains(format!(
            "  0 -> {} at ",
            quantforge::storage::sqlite::SCHEMA_VERSION
        )))
        .stdout(predicate::str::contains("legacy_runs: 0"));
}

// Binding is verified against the endpoint, before any request: mainnet is
// a production endpoint and nothing else is. The unroutable base URL proves
// no request is sent.
#[test]
fn store_bind_refuses_an_environment_the_base_url_does_not_reach() {
    let tempdir = tempdir().expect("tempdir");
    let db_path = tempdir.path().join("market.sqlite");

    let mut cmd = quantforge();
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("error")
        .args([
            "--base-url",
            "http://127.0.0.1:9/",
            "store",
            "bind",
            "--environment",
            "mainnet",
            "--yes",
        ]);
    cmd.assert().failure().stderr(predicate::str::contains(
        "is a test endpoint, so this invocation cannot bind the store to mainnet",
    ));

    let mut cmd = quantforge();
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("error")
        .args(["store", "bind", "--environment", "testnet", "--yes"]);
    cmd.assert().failure().stderr(predicate::str::contains(
        "is a production endpoint, so this invocation cannot bind the store to testnet",
    ));
}

#[test]
fn store_bind_binds_once_for_life_and_the_binding_gates_every_connector_use() {
    let tempdir = tempdir().expect("tempdir");
    let db_path = tempdir.path().join("market.sqlite");
    let bind = |environment: &str, yes: bool| {
        let mut cmd = quantforge();
        cmd.arg("--db")
            .arg(&db_path)
            .arg("--log-level")
            .arg("error")
            .args(["--base-url", "http://127.0.0.1:9/", "store", "bind"])
            .args(["--environment", environment]);
        if yes {
            cmd.arg("--yes");
        }
        cmd
    };
    bind("testnet", false)
        .assert()
        .success()
        .stdout(predicate::str::contains("environment: testnet"))
        .stdout(predicate::str::contains("No binding written"));
    bind("testnet", true)
        .assert()
        .success()
        .stdout(predicate::str::contains("bound: testnet"));
    bind("testnet", true)
        .assert()
        .success()
        .stdout(predicate::str::contains("already bound; nothing changed"));
    bind("demo", true)
        .assert()
        .failure()
        .stderr(predicate::str::contains("is bound to testnet"));

    // The default base URL is production: a command that would reach the
    // exchange is refused before credentials are even asked for, while one
    // that only reads the store runs.
    let mut cmd = quantforge();
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("error")
        .args(["monitor", "status", "--symbol", "BTCUSDT"]);
    cmd.assert()
        .failure()
        .stderr(predicate::str::contains("is bound to testnet, but"))
        .stderr(predicate::str::contains("is a production endpoint"));
    let mut cmd = quantforge();
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("error")
        .args(["data", "validate", "--symbol", "BTCUSDT"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("candles: 0"));
    let mut cmd = quantforge();
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("error")
        .args(["store", "status"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("environment: testnet"));
}

#[test]
fn store_adopt_run_needs_a_bound_store_and_a_legacy_run() {
    let tempdir = tempdir().expect("tempdir");
    let db_path = tempdir.path().join("market.sqlite");
    let adopt = || {
        let mut cmd = quantforge();
        cmd.arg("--db")
            .arg(&db_path)
            .arg("--log-level")
            .arg("error")
            .args([
                "--base-url",
                "http://127.0.0.1:9/",
                "store",
                "adopt-run",
                "--run-id",
                "run-legacy",
                "--yes",
            ]);
        cmd
    };
    adopt()
        .assert()
        .failure()
        .stderr(predicate::str::contains("is not bound to an environment"));

    let mut cmd = quantforge();
    cmd.arg("--db")
        .arg(&db_path)
        .arg("--log-level")
        .arg("error")
        .args([
            "--base-url",
            "http://127.0.0.1:9/",
            "store",
            "bind",
            "--environment",
            "testnet",
            "--yes",
        ]);
    cmd.assert().success();
    adopt().assert().failure().stderr(predicate::str::contains(
        "run run-legacy is not a legacy run of this store",
    ));
}
