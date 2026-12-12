//! The binary while its store goes away. `trade close`, whose sell fills
//! as its store stops taking calls for a while, waits for the store and
//! records the close once; a live run whose store cannot take what an
//! order's fill left waits for it, never sending the order again, and a
//! run or a close its operator stops meanwhile fails naming the order,
//! which its journal does not hold; on each backend, losing the store as
//! that backend does. And `serve run` on PostgreSQL, the server the tests may restart
//! crashing under it, answers `503` while it is down and `200` once it is
//! back, within its pool, and leaves no session and no worker once it
//! stops.

use std::any::Any;
use std::time::Duration;

use quantforge::{RunJournalStore, RunStatus};
use rust_decimal::Decimal;

use crate::faults::Unopenable;
use crate::harness::{TestBed, offline_cmd, on_each_backend};
use crate::mock_binance::{
    MockBinance, Scenario, account_response, exchange_info_btcusdt, order_full_response,
};
use crate::offline::{CLOSE_RUN_ID, seed_open_live_run};

/// Where the bed's store is, owned, for the mock's thread to take away.
enum BedPlace {
    Sqlite(std::path::PathBuf),
    #[cfg(feature = "postgres")]
    Postgres(String),
}

impl BedPlace {
    fn of(bed: &TestBed) -> Self {
        #[cfg(feature = "postgres")]
        if let Some(url) = bed.postgres_url() {
            return Self::Postgres(url.to_string());
        }
        Self::Sqlite(bed.db_path())
    }

    fn take_away(&self) -> Box<dyn Any + Send> {
        match self {
            Self::Sqlite(path) => Box::new(Unopenable::at(path)),
            #[cfg(feature = "postgres")]
            Self::Postgres(url) => Box::new(crate::faults::Unreachable::on(url)),
        }
    }
}

fn trade_close_whose_sell_fills_as_its_store_fails_waits_and_records_the_close_once(bed: &TestBed) {
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.account(account_response("BTC", "0.01000000"));
    scenario.order_response(order_full_response(
        "SELL",
        1_002,
        "0.01000000",
        "110.00000000",
        "11000.00000000",
        "0.11000000",
    ));
    // The store goes away as the venue fills the sell, for 2.5 s.
    let place = BedPlace::of(bed);
    scenario.on_request("POST", "/api/v3/order", move || {
        let away = place.take_away();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(2_500));
            drop(away);
        });
    });
    let mock = MockBinance::start(scenario);
    seed_open_live_run(bed);

    offline_cmd(bed, &mock)
        .args(["trade", "close", "--symbol", "BTCUSDT", "--run-id"])
        .args([CLOSE_RUN_ID, "--yes"])
        .assert()
        .success();
    let orders = mock
        .requests()
        .into_iter()
        .filter(|request| request.method == "POST" && request.path == "/api/v3/order")
        .count();
    assert_eq!(orders, 1, "the sell was sent once");
    let store = bed.store();
    let state = store
        .load_run_state(CLOSE_RUN_ID)
        .expect("load run")
        .expect("run state");
    assert_eq!(state.status, RunStatus::Stopped);
    assert_eq!(state.position.qty, Decimal::ZERO);
    assert_eq!(
        store
            .list_order_events(CLOSE_RUN_ID, 10)
            .expect("events")
            .len(),
        1
    );
    assert_eq!(
        store
            .list_closed_trades(CLOSE_RUN_ID, 10)
            .expect("trades")
            .len(),
        1
    );
}

on_each_backend!(trade_close_whose_sell_fills_as_its_store_fails_waits_and_records_the_close_once);

#[cfg(unix)]
mod signals {
    use std::any::Any;
    use std::io::{BufRead, BufReader, Read};
    use std::process::{Command, Stdio};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use quantforge::{RunJournalStore, RunStatus};
    use rust_decimal::Decimal;

    use super::BedPlace;
    use crate::harness::{
        FAKE_API_KEY, FAKE_API_SECRET, TestBed, isolated_std_cmd, on_each_backend,
    };
    use crate::mock_binance::{
        MockBinance, Scenario, account_response, exchange_info_btcusdt, kline_row,
        order_full_response,
    };
    use crate::offline::{CLOSE_RUN_ID, anchor_ms, seed_open_live_run};
    use crate::stand_in;

    const MINUTE: i64 = 60_000;

    const RUN: &str = "e2e-live-outage";

    /// What the run warns while it waits for its store.
    const WAITING: &str = "the store could not take the run's position";

    /// How long a step may take before the test fails instead of hanging.
    const PATIENCE: Duration = Duration::from_secs(30);

    /// The binary on the bed's store against `mock`, with the fake
    /// credentials, saying what it waits for, its output piped.
    fn command(bed: &TestBed, mock: &MockBinance) -> Command {
        let mut cmd = isolated_std_cmd();
        cmd.current_dir(bed.dir());
        match bed.postgres_url() {
            Some(url) => cmd
                .args(["--storage", "postgres"])
                .env("QF_POSTGRES_URL", url),
            None => cmd.arg("--db").arg(bed.db_path()),
        };
        cmd.args(["--log-level", "warn", "--base-url", &mock.base_url()])
            .env("QF_API_KEY", FAKE_API_KEY)
            .env("QF_API_SECRET", FAKE_API_SECRET)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// `trade run --mode live` on the bed's store against `mock`.
    fn live_run(bed: &TestBed, mock: &MockBinance) -> Command {
        let mut cmd = command(bed, mock);
        cmd.args(["trade", "run", "--symbol", "BTCUSDT", "--interval", "1m"])
            .args(["--mode", "live", "--yes", "--bootstrap-bars", "5"])
            .args(["--poll-secs", "1", "--max-loops", "2"])
            .args(["--quote-order-qty", "100", "--run-id", RUN])
            .args(stand_in::strategy(&[3], &[4]));
        cmd
    }

    /// Runs `cmd` until it says it waits for its store, then stops it as
    /// its operator would, with one Ctrl-C: one that comes while it waits
    /// ends the wait, wherever in it it lands. Answers how the command
    /// ended and what it wrote to its standard error.
    fn stopped_while_it_waits(mut cmd: Command) -> (std::process::ExitStatus, String) {
        let mut child = cmd.spawn().expect("the command starts");
        let stdout = child.stdout.take().expect("its stdout");
        let mut stderr = child.stderr.take().expect("its stderr");
        let (sender, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let deadline = Instant::now() + PATIENCE;
        loop {
            let line = lines
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|error| panic!("the command never waited for its store: {error}"));
            if line.contains(WAITING) {
                break;
            }
        }

        let pid = child.id().to_string();
        let sent = Command::new("kill").args(["-s", "INT", &pid]).status();
        assert!(sent.is_ok_and(|status| status.success()), "SIGINT sent");
        let deadline = Instant::now() + PATIENCE;
        let status = loop {
            if let Some(status) = child.try_wait().expect("its status") {
                break status;
            }
            assert!(Instant::now() < deadline, "the command did not stop");
            std::thread::sleep(Duration::from_millis(50));
        };
        let mut said = String::new();
        stderr.read_to_string(&mut said).expect("its stderr");
        (status, said)
    }

    /// How many orders `mock` was sent.
    fn orders_sent(mock: &MockBinance) -> usize {
        mock.requests()
            .into_iter()
            .filter(|request| request.method == "POST" && request.path == "/api/v3/order")
            .count()
    }

    fn a_live_run_stopped_while_its_store_cannot_take_a_fill_names_the_order(bed: &TestBed) {
        let anchor = anchor_ms();
        let mut scenario = Scenario::new();
        scenario.exchange_info(exchange_info_btcusdt());
        scenario.klines_page(vec![
            kline_row(anchor, "100.00000000"),
            kline_row(anchor + MINUTE, "100.00000000"),
        ]);
        scenario.klines_page(vec![kline_row(anchor + 2 * MINUTE, "110.00000000")]);
        scenario.order_response(order_full_response(
            "BUY",
            7,
            "0.00090000",
            "99.00000000",
            "110.00000000",
            "0.00000090",
        ));
        // The store goes away as the venue fills the order.
        let away: Arc<Mutex<Option<Box<dyn Any + Send>>>> = Arc::default();
        let (slot, owner) = (Arc::clone(&away), BedPlace::of(bed));
        scenario.on_request("POST", "/api/v3/order", move || {
            *slot.lock().expect("the fault") = Some(owner.take_away());
        });
        let mock = MockBinance::start(scenario);

        let (status, said) = stopped_while_it_waits(live_run(bed, &mock));
        assert_eq!(status.code(), Some(1), "{said}");
        for part in [
            "order BUY mock-7 (venue order 7) executed, but the store did not take the run's new \
             position before the run was stopped (",
            "run e2e-live-outage does not record it: reconcile manually with `monitor status` \
             before resuming the run",
        ] {
            assert!(said.contains(part), "{part:?} is not in {said}");
        }
        assert_eq!(orders_sent(&mock), 1, "the order was sent once");

        // Back, the store holds the run as it stood before the fill, as the
        // message says.
        drop(away.lock().expect("the fault").take());
        let state = bed
            .store()
            .load_run_state(RUN)
            .expect("a read")
            .expect("the run");
        assert_eq!(state.position.qty, Decimal::ZERO);
        assert_eq!(state.status, RunStatus::Running);
    }

    on_each_backend!(a_live_run_stopped_while_its_store_cannot_take_a_fill_names_the_order);

    fn trade_close_stopped_while_its_store_cannot_take_its_sell_names_the_order(bed: &TestBed) {
        let mut scenario = Scenario::new();
        scenario.exchange_info(exchange_info_btcusdt());
        scenario.account(account_response("BTC", "0.01000000"));
        scenario.order_response(order_full_response(
            "SELL",
            1_002,
            "0.01000000",
            "110.00000000",
            "11000.00000000",
            "0.11000000",
        ));
        // The store goes away as the venue fills the sell, and stays away.
        let away: Arc<Mutex<Option<Box<dyn Any + Send>>>> = Arc::default();
        let (slot, owner) = (Arc::clone(&away), BedPlace::of(bed));
        scenario.on_request("POST", "/api/v3/order", move || {
            *slot.lock().expect("the fault") = Some(owner.take_away());
        });
        let mock = MockBinance::start(scenario);
        seed_open_live_run(bed);

        let mut close = command(bed, &mock);
        close
            .args(["trade", "close", "--symbol", "BTCUSDT", "--run-id"])
            .args([CLOSE_RUN_ID, "--yes"]);
        let (status, said) = stopped_while_it_waits(close);
        assert_eq!(status.code(), Some(1), "{said}");
        for part in [
            "order SELL mock-1002 (venue order 1002) executed, but the store did not take the \
             run's new position before the run was stopped (",
            "run e2e-close-guard does not record it: reconcile manually with `monitor status` \
             before resuming the run",
        ] {
            assert!(said.contains(part), "{part:?} is not in {said}");
        }
        assert_eq!(orders_sent(&mock), 1, "the sell was sent once");

        // Back, the store holds the run as it stood before the sell.
        drop(away.lock().expect("the fault").take());
        let state = bed
            .store()
            .load_run_state(CLOSE_RUN_ID)
            .expect("a read")
            .expect("the run");
        assert_eq!(state.position.qty, Decimal::new(1, 2));
        assert_eq!(state.status, RunStatus::Running);
    }

    on_each_backend!(trade_close_stopped_while_its_store_cannot_take_its_sell_names_the_order);

    #[cfg(feature = "postgres")]
    mod postgres {
        use super::*;
        use crate::faults::{RESTART_URL, RestartServer};
        use crate::serve::{Served, get};
        use crate::server::query;

        /// How many connections `serve run`'s store keeps at most.
        const POOL_SIZE: usize = 8;

        /// The sessions `serve run` holds on `bed`'s database.
        fn sessions(server: &RestartServer, bed: &TestBed) -> usize {
            let name = url::Url::parse(bed.postgres_url().expect("a PostgreSQL bed"))
                .expect("the bed's URL")
                .path()
                .trim_start_matches('/')
                .to_string();
            let rows = query(
                &server.url,
                &format!(
                    "SELECT CAST(COUNT(*) AS TEXT) FROM pg_stat_activity \
                     WHERE datname = '{name}' AND application_name = 'quantforge'"
                ),
            );
            rows[0][0]
                .as_deref()
                .and_then(|count| count.parse().ok())
                .expect("a count")
        }

        /// The status of `/v1/markets` once it is `wanted`, asked again
        /// until then.
        fn markets_until(served: &Served, wanted: u16) {
            let deadline = Instant::now() + PATIENCE;
            loop {
                let (status, body) = get(served.address, "/v1/markets");
                if status == wanted {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "/v1/markets is {status}, not {wanted}: {body}"
                );
                std::thread::sleep(Duration::from_millis(100));
            }
        }

        #[test]
        fn serve_run_through_a_crashed_postgresql_answers_again_and_leaves_nothing() {
            let Some(server) = RestartServer::from_env() else {
                eprintln!("skipping: {RESTART_URL} is unset");
                return;
            };
            let _one = server.exclusive();
            let bed = TestBed::on_server(&server.url);
            let mut served = Served::start(&bed);
            markets_until(&served, 200);
            assert!((1..=POOL_SIZE).contains(&sessions(&server, &bed)));

            let down = server.crashed();
            let (status, body) = get(served.address, "/v1/markets");
            assert_eq!(status, 503, "{body}");
            assert!(body.contains("\"unavailable\""), "{body}");
            drop(down);
            markets_until(&served, 200);
            let held = sessions(&server, &bed);
            assert!((1..=POOL_SIZE).contains(&held), "{held} sessions");

            let pid = served.pid().to_string();
            let sent = Command::new("kill").args(["-s", "TERM", &pid]).status();
            assert!(sent.is_ok_and(|status| status.success()));
            assert!(served.wait().success(), "serve run stopped");
            let deadline = Instant::now() + PATIENCE;
            while sessions(&server, &bed) > 0 {
                assert!(
                    Instant::now() < deadline,
                    "the stopped server's sessions stayed"
                );
                std::thread::sleep(Duration::from_millis(50));
            }
            let left: Vec<_> = std::fs::read_dir(served.temp())
                .expect("its temporary directory")
                .map(|entry| entry.expect("an entry").file_name())
                .filter(|name| name.to_string_lossy().starts_with("quantforge-jobs-"))
                .collect();
            assert!(left.is_empty(), "workers' scratch left behind: {left:?}");
            assert_eq!(bed.created(), Vec::<std::ffi::OsString>::new());
        }
    }
}
