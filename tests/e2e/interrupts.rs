//! The binary stopped by its operator outside a sleep: Ctrl-C, or SIGTERM,
//! sent as the mock exchange serves one of its requests. `trade run`, `data
//! sync`, `monitor watch` and `trade close` listen from before their first
//! request, so a signal never has its default action once one has started:
//! a run and a sync stop at their next check, recorded and summed up as one
//! stopped in its sleep is, the watch once the report in hand is printed,
//! and `trade close` before its sell, with nothing sent. Each command would
//! otherwise run for an hour more, which the tests do not wait for. What
//! each asserts holds wherever the signal lands after it is sent: the
//! engines' checks themselves are `tests/live_engine.rs`'s.

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use quantforge::{RunJournalStore, RunStatus, ms_to_rfc3339};
use rust_decimal::Decimal;

use crate::harness::{CliOutput, FAKE_API_KEY, FAKE_API_SECRET, TestBed, isolated_std_cmd};
use crate::mock_binance::{
    MockBinance, Scenario, account_response, exchange_info_btcusdt, kline_row, order_full_response,
};
use crate::offline::{CLOSE_RUN_ID, anchor_ms, seed_open_live_run};
use crate::stand_in;

const MINUTE: i64 = 60_000;

/// 2024-01-01T00:00:00Z: long settled.
const DAY_START: i64 = 1_704_067_200_000;

/// How long a step may take before the test fails instead of hanging.
const PATIENCE: Duration = Duration::from_secs(30);

/// The command a test runs, which the mock's hook signals once its process
/// is known: a request comes only from a command that runs.
#[derive(Clone, Default)]
struct Target {
    pid: Arc<AtomicU32>,
}

impl Target {
    /// The command's process once it is known, or `None` where it is not
    /// within [`PATIENCE`]: never 0, which `kill` reads as the test's own
    /// process group.
    fn child(&self) -> Option<u32> {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let pid = self.pid.load(Ordering::SeqCst);
            if pid != 0 {
                return Some(pid);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A hook that sends `signal` to the command the `call`th time it runs,
    /// counted from 1, and then holds that answer back for `pause`.
    fn sends(
        &self,
        signal: &'static str,
        call: usize,
        pause: Duration,
    ) -> impl FnMut() + Send + 'static {
        let target = self.clone();
        let mut calls = 0;
        move || {
            calls += 1;
            if calls != call {
                return;
            }
            let Some(pid) = target.child() else {
                return;
            };
            let _ = Command::new("kill")
                .args(["-s", signal, &pid.to_string()])
                .status();
            std::thread::sleep(pause);
        }
    }

    /// A hook that, the first time it runs, takes the write lock of the
    /// SQLite store at `db`, sends `signal` to the command once it has had
    /// [`HELD`] to come to a write that waits for the lock, and lets the
    /// lock go [`SIGNALLED`] after. A thread of its own does the waiting,
    /// which it leaves in `waiting` for the test to join.
    fn holds_the_store(
        &self,
        db: PathBuf,
        signal: &'static str,
        waiting: Arc<Mutex<Option<JoinHandle<()>>>>,
    ) -> impl FnMut() + Send + 'static {
        let target = self.clone();
        let mut calls = 0;
        move || {
            calls += 1;
            if calls != 1 {
                return;
            }
            let lock = rusqlite::Connection::open(&db).expect("the store's file");
            lock.execute_batch("BEGIN IMMEDIATE")
                .expect("the store's write lock");
            let target = target.clone();
            let thread = std::thread::spawn(move || {
                std::thread::sleep(HELD);
                let child = target.child();
                if let Some(pid) = child {
                    let _ = Command::new("kill")
                        .args(["-s", signal, &pid.to_string()])
                        .status();
                }
                std::thread::sleep(SIGNALLED);
                lock.execute_batch("ROLLBACK").expect("the lock let go");
                assert!(
                    child.is_some(),
                    "the command's process was never known, so nothing was signalled"
                );
            });
            *waiting.lock().expect("the waiting thread") = Some(thread);
        }
    }
}

/// How long the store's lock is held before the signal is sent: time
/// enough for the command to come to the write that waits for it.
const HELD: Duration = Duration::from_secs(1);

/// How long the lock is held after the signal, for the command to count
/// it before its write lands.
const SIGNALLED: Duration = Duration::from_millis(300);

/// How a command ended, and what it printed.
struct Ended {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

impl Ended {
    fn printed(&self) -> CliOutput {
        CliOutput::parse(self.stdout.as_bytes())
    }
}

/// The binary on `bed`'s store against `mock`, with the fake credentials.
fn command(bed: &TestBed, mock: &MockBinance) -> Command {
    let mut cmd = isolated_std_cmd();
    cmd.current_dir(bed.dir());
    match bed.postgres_url() {
        Some(url) => cmd
            .args(["--storage", "postgres"])
            .env("QF_POSTGRES_URL", url),
        None => cmd.arg("--db").arg(bed.db_path()),
    };
    cmd.args(["--log-level", "error", "--base-url", &mock.base_url()])
        .env("QF_API_KEY", FAKE_API_KEY)
        .env("QF_API_SECRET", FAKE_API_SECRET);
    cmd
}

/// Runs `cmd` to its end, telling `target` its process, and kills it where
/// it has not ended within `PATIENCE`.
fn run_to_end(mut cmd: Command, target: &Target) -> Ended {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("the command starts");
    target.pid.store(child.id(), Ordering::SeqCst);
    let mut stdout = child.stdout.take().expect("its stdout");
    let mut stderr = child.stderr.take().expect("its stderr");
    let out = std::thread::spawn(move || {
        let mut read = String::new();
        let _ = stdout.read_to_string(&mut read);
        read
    });
    let err = std::thread::spawn(move || {
        let mut read = String::new();
        let _ = stderr.read_to_string(&mut read);
        read
    });
    let deadline = Instant::now() + PATIENCE;
    let status = loop {
        if let Some(status) = child.try_wait().expect("its status") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the command did not stop");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Ended {
        status,
        stdout: out.join().expect("its stdout"),
        stderr: err.join().expect("its stderr"),
    }
}

/// A run that would poll every hour, signalled with `signal` as the
/// exchange serves its first request, the symbol's rules, in dry-run or,
/// `live`, in live mode. It stops as one stopped in its sleep does: its
/// process is not ended by the signal, its run is recorded as stopped, and
/// its summary is printed. Its warm-up decides nothing, so no order is due
/// whenever it stops.
fn a_run_signalled_at_its_first_request(signal: &'static str, live: bool) {
    let bed = TestBed::new();
    let anchor = anchor_ms();
    let target = Target::default();
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.klines_page(vec![
        kline_row(anchor, "100.00000000"),
        kline_row(anchor + MINUTE, "100.00000000"),
    ]);
    scenario.on_request(
        "GET",
        "/api/v3/exchangeInfo",
        target.sends(signal, 1, Duration::ZERO),
    );
    let mock = MockBinance::start(scenario);

    let mut cmd = command(&bed, &mock);
    cmd.args(["trade", "run", "--symbol", "BTCUSDT", "--interval", "1m"])
        .args(["--bootstrap-bars", "5", "--poll-secs", "3600"])
        .args(["--run-id", "e2e-signalled"])
        .args(stand_in::strategy(&[3], &[4]));
    if live {
        cmd.args(["--mode", "live", "--yes"]);
    }
    let ended = run_to_end(cmd, &target);
    assert_eq!(ended.status.code(), Some(0), "{}", ended.stderr);
    let printed = ended.printed();
    assert_eq!(printed.get("run_id"), Some("e2e-signalled"));
    assert_eq!(printed.get("submitted_orders"), Some("0"));
    let state = bed
        .store()
        .load_run_state("e2e-signalled")
        .expect("a read")
        .expect("the run");
    assert_eq!((state.status, state.last_error), (RunStatus::Stopped, None));
}

#[test]
fn ctrl_c_before_a_dry_runs_first_sleep_stops_it_as_one_in_its_sleep_does() {
    a_run_signalled_at_its_first_request("INT", false);
}

#[test]
fn ctrl_c_before_a_live_runs_first_sleep_stops_it_as_one_in_its_sleep_does() {
    a_run_signalled_at_its_first_request("INT", true);
}

#[test]
fn sigterm_stops_a_run_as_ctrl_c_does() {
    a_run_signalled_at_its_first_request("TERM", false);
}

#[test]
fn ctrl_c_during_a_polls_requests_stops_a_run_in_the_sleep_that_follows_at_once() {
    let bed = TestBed::new();
    let anchor = anchor_ms();
    let target = Target::default();
    // The warm-up's two bars, in the window the run syncs before it, and
    // then nothing: the sync before the warm-up asks twice, and the first
    // poll asks once more, finds no bar, and would sleep for an hour.
    let warm_up = [anchor + 6 * MINUTE, anchor + 7 * MINUTE];
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.klines_page(
        warm_up
            .iter()
            .map(|open| kline_row(*open, "100.00000000"))
            .collect(),
    );
    scenario.klines_page(Vec::new());
    scenario.on_request(
        "GET",
        "/api/v3/klines",
        target.sends("INT", 3, Duration::ZERO),
    );
    let mock = MockBinance::start(scenario);

    let mut cmd = command(&bed, &mock);
    cmd.args(["trade", "run", "--symbol", "BTCUSDT", "--interval", "1m"])
        .args(["--bootstrap-bars", "5", "--poll-secs", "3600"])
        .args(["--run-id", "e2e-polled"])
        .args(stand_in::strategy(&[3], &[4]));
    let ended = run_to_end(cmd, &target);
    assert_eq!(ended.status.code(), Some(0), "{}", ended.stderr);
    // The run had recorded its warm-up when the poll was interrupted.
    let printed = ended.printed();
    assert_eq!(printed.get("processed_bars"), Some("0"));
    let last = ms_to_rfc3339(warm_up[1]);
    assert_eq!(printed.get("last_processed_open_time"), Some(last.as_str()));
    let state = bed
        .store()
        .load_run_state("e2e-polled")
        .expect("a read")
        .expect("the run");
    assert_eq!((state.status, state.last_error), (RunStatus::Stopped, None));
}

#[test]
fn ctrl_c_during_a_syncs_page_stops_it_with_what_it_stored_and_its_summary() {
    let bed = TestBed::new();
    let target = Target::default();
    let mut scenario = Scenario::new();
    scenario.klines_page(
        (0..5)
            .map(|index| kline_row(DAY_START + index * MINUTE, "100.00000000"))
            .collect(),
    );
    scenario.on_request(
        "GET",
        "/api/v3/klines",
        target.sends("INT", 1, Duration::ZERO),
    );
    let mock = MockBinance::start(scenario);

    // Without an end, the sync follows the market for ever.
    let mut cmd = command(&bed, &mock);
    cmd.args(["data", "sync", "--symbol", "BTCUSDT", "--interval", "1m"])
        .args(["--start", "2024-01-01T00:00:00Z", "--poll-secs", "3600"]);
    let ended = run_to_end(cmd, &target);
    assert_eq!(ended.status.code(), Some(0), "{}", ended.stderr);
    let printed = ended.printed();
    assert_eq!(printed.get("iterations"), Some("1"));
    assert_eq!(printed.get("written"), Some("5"));
    assert_eq!(printed.get("last_open_time"), Some("2024-01-01T00:04:00Z"));
}

#[test]
fn ctrl_c_during_a_watchs_report_stops_it_once_the_report_is_printed() {
    let bed = TestBed::new();
    let target = Target::default();
    // One report's answers: a second report would find none, and fail.
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.account(account_response("BTC", "0.05000000"));
    scenario.open_orders(serde_json::json!([]));
    scenario.my_trades(serde_json::json!([]));
    scenario.on_request(
        "GET",
        "/api/v3/account",
        target.sends("INT", 1, Duration::ZERO),
    );
    let mock = MockBinance::start(scenario);

    let mut cmd = command(&bed, &mock);
    cmd.args([
        "monitor",
        "watch",
        "--symbol",
        "BTCUSDT",
        "--poll-secs",
        "3600",
    ]);
    let ended = run_to_end(cmd, &target);
    assert_eq!(ended.status.code(), Some(0), "{}", ended.stderr);
    assert_eq!(
        ended.stdout.lines().filter(|line| *line == "---").count(),
        1
    );
    assert_eq!(ended.printed().get("symbol"), Some("BTCUSDT"));
}

#[test]
fn ctrl_c_before_trade_close_sends_its_sell_stops_it_with_nothing_sent() {
    let bed = TestBed::new();
    seed_open_live_run(&bed);
    let target = Target::default();
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.account(account_response("BTC", "0.01000000"));
    // The sell would fill, were it sent.
    scenario.order_response(order_full_response(
        "SELL",
        1_002,
        "0.01000000",
        "110.00000000",
        "11000.00000000",
        "0.11000000",
    ));
    // Ctrl-C as the first request is served, which is held back long
    // enough for the command to count it before it reaches its sell.
    scenario.on_request(
        "GET",
        "/api/v3/exchangeInfo",
        target.sends("INT", 1, Duration::from_millis(500)),
    );
    let mock = MockBinance::start(scenario);

    let mut cmd = command(&bed, &mock);
    cmd.args([
        "trade",
        "close",
        "--symbol",
        "BTCUSDT",
        "--run-id",
        CLOSE_RUN_ID,
    ])
    .arg("--yes");
    let ended = run_to_end(cmd, &target);
    assert_eq!(ended.status.code(), Some(1), "{}", ended.stdout);
    assert_eq!(
        ended.stderr,
        "Error: interrupted before the sell was sent; no order sent\n"
    );
    let sells = mock
        .requests()
        .into_iter()
        .filter(|request| request.method == "POST" && request.path == "/api/v3/order")
        .count();
    assert_eq!(sells, 0, "no sell was sent");
    let state = bed
        .store()
        .load_run_state(CLOSE_RUN_ID)
        .expect("a read")
        .expect("the run");
    assert_eq!(state.position.qty, Decimal::new(1, 2));
    assert_eq!(state.status, RunStatus::Running);
}

// Ctrl-C as `trade close` writes its sell's row in the order journal: the
// sell is not sent once the row is written, and the command stops as one
// stopped before the row does. The store's lock is taken as the account is
// read, the last request before the row, so that the row's write waits for
// it while the signal comes, and it is let go after.
#[test]
fn ctrl_c_while_trade_close_journals_its_sell_stops_it_with_nothing_sent() {
    let bed = TestBed::new();
    seed_open_live_run(&bed);
    let target = Target::default();
    let waiting = Arc::new(Mutex::new(None));
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.account(account_response("BTC", "0.01000000"));
    // The sell would fill, were it sent.
    scenario.order_response(order_full_response(
        "SELL",
        1_002,
        "0.01000000",
        "110.00000000",
        "11000.00000000",
        "0.11000000",
    ));
    scenario.on_request(
        "GET",
        "/api/v3/account",
        target.holds_the_store(bed.db_path(), "INT", Arc::clone(&waiting)),
    );
    let mock = MockBinance::start(scenario);

    let mut cmd = command(&bed, &mock);
    cmd.args([
        "trade",
        "close",
        "--symbol",
        "BTCUSDT",
        "--run-id",
        CLOSE_RUN_ID,
    ])
    .arg("--yes");
    let ended = run_to_end(cmd, &target);
    let thread = waiting.lock().expect("the waiting thread").take();
    thread
        .expect("the store's lock was taken")
        .join()
        .expect("the lock let go");
    assert_eq!(ended.status.code(), Some(1), "{}", ended.stdout);
    assert_eq!(
        ended.stderr,
        "Error: interrupted before the sell was sent; no order sent\n"
    );
    let sells = mock
        .requests()
        .into_iter()
        .filter(|request| request.method == "POST" && request.path == "/api/v3/order")
        .count();
    assert_eq!(sells, 0, "no sell was sent");
    let state = bed
        .store()
        .load_run_state(CLOSE_RUN_ID)
        .expect("a read")
        .expect("the run");
    assert_eq!(state.position.qty, Decimal::new(1, 2));
    assert_eq!(state.status, RunStatus::Running);
}
