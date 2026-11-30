//! Acknowledged writes outlive the process that made them: a writer reports
//! each candle once the store answered, and is killed, or the server under
//! it crashes; every candle it reported must be there. And a writer killed
//! with a transaction in flight leaves nothing of it: on SQLite, its pages
//! already spilled into the write-ahead log, which the next reader passes
//! over. This exercises an application crash and a database crash, and says
//! nothing about the operating system or the power: killing a process
//! leaves the page cache standing, so these tests pass at any `synchronous`
//! setting (`docs/storage-durability.md`, "What was exercised").

use quantforge::{
    Candle, CandleQuery, CandleStore, ExchangeId, Interval, MarketId, SqliteStore, Symbol,
};
use rust_decimal::Decimal;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// Set for the child: `sqlite:<path>` or `postgres:<url>`.
const WRITER: &str = "QF_TEST_CRASH_WRITER";

/// Set for the child that holds a transaction in flight: `sqlite:<path>`
/// or `postgres:<url>`.
const IN_FLIGHT: &str = "QF_TEST_CRASH_IN_FLIGHT";

/// What the child prints once a write is answered.
const ACKNOWLEDGED: &str = "acknowledged ";

/// What the child in flight prints once its transaction has written.
const HELD: &str = "in flight";

/// How many candles the transaction in flight writes: more than a page of
/// cache holds.
const IN_FLIGHT_CANDLES: i64 = 500;

/// How many acknowledgements a crash waits for.
const ACKNOWLEDGEMENTS: usize = 200;

/// 2026-10-20T00:00:00Z.
const OPEN: i64 = 1_792_454_400_000;

fn market() -> MarketId {
    MarketId::new(
        ExchangeId::BybitSpot,
        Symbol::new("BTCUSDT").expect("symbol"),
        Interval::M1,
    )
}

fn candle(index: i64) -> Candle {
    let close = Decimal::from_str_exact("100.10").expect("a decimal");
    Candle {
        open_time_ms: OPEN + index * 60_000,
        close_time_ms: OPEN + index * 60_000 + 59_999,
        open: close,
        high: close,
        low: close,
        close,
        volume: Decimal::ONE,
        trades: Some(3),
    }
}

/// Writes candles and reports each one, until it is stopped from outside.
fn write_until_stopped(store: &impl CandleStore) {
    let mut index = 0;
    loop {
        store
            .upsert_candles(&market(), &[candle(index)])
            .expect("a write");
        println!("{ACKNOWLEDGED}{index}");
        index += 1;
    }
}

/// Not a test: the child the tests below start, which returns at once
/// everywhere else.
#[test]
fn writer() {
    let Ok(target) = std::env::var(WRITER) else {
        return;
    };
    if let Some(path) = target.strip_prefix("sqlite:") {
        write_until_stopped(&SqliteStore::new(path));
    }
    #[cfg(feature = "postgres")]
    if let Some(url) = target.strip_prefix("postgres:") {
        let store =
            quantforge::storage::postgres::PostgresStore::connect(&crate::postgres::settings(url))
                .expect("the database");
        write_until_stopped(&store);
    }
}

/// Starts this test binary as the writer.
fn start_writer(target: &str) -> Child {
    Command::new(std::env::current_exe().expect("this test binary"))
        .args(["crash::writer", "--exact", "--nocapture"])
        .env(WRITER, target)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("the writer")
}

/// The statements of the transaction in flight: candles from `OPEN` on,
/// and their window's mark, in SQL both backends take.
fn in_flight_sql() -> String {
    let values: Vec<String> = (0..IN_FLIGHT_CANDLES)
        .map(|index| {
            let open = OPEN + index * 60_000;
            format!(
                "('bybit_spot', 'BTCUSDT', '1m', {open}, {}, '100.10', '100.10', '100.10', \
                 '100.10', '1', 3)",
                open + 59_999
            )
        })
        .collect();
    format!(
        "INSERT INTO candles (exchange, symbol, interval, open_time_ms, close_time_ms, open, \
         high, low, close, volume, trades) VALUES {}; \
         INSERT INTO segment_dirty (exchange, symbol, interval, window_start_ms) \
         VALUES ('bybit_spot', 'BTCUSDT', '1m', {OPEN});",
        values.join(", ")
    )
}

/// Says that the transaction has written, and waits to be killed.
fn held() -> ! {
    println!("{HELD}");
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

/// Not a test: the child that begins a transaction, writes in it, says so,
/// and waits to be killed; it returns at once everywhere else.
#[test]
fn in_flight_writer() {
    let Ok(target) = std::env::var(IN_FLIGHT) else {
        return;
    };
    if let Some(path) = target.strip_prefix("sqlite:") {
        let connection = rusqlite::Connection::open(path).expect("the file");
        // A cache of one page spills the transaction's pages into the
        // write-ahead log before anything commits.
        connection
            .execute_batch(&format!(
                "PRAGMA cache_size = 1; BEGIN IMMEDIATE; {}",
                in_flight_sql()
            ))
            .expect("the writes");
        held();
    }
    #[cfg(feature = "postgres")]
    if let Some(url) = target.strip_prefix("postgres:") {
        crate::postgres::block_on(async {
            let client = crate::postgres::client(url).await;
            client
                .batch_execute(&format!("BEGIN; {}", in_flight_sql()))
                .await
                .expect("the writes");
            held();
        });
    }
}

/// Starts the child in flight on `target`, and kills it once its
/// transaction has written.
fn kill_in_flight(target: &str) {
    let mut child = Command::new(std::env::current_exe().expect("this test binary"))
        .args(["crash::in_flight_writer", "--exact", "--nocapture"])
        .env(IN_FLIGHT, target)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("the writer in flight");
    let stdout = child.stdout.take().expect("its stdout");
    let said = BufReader::new(stdout)
        .lines()
        .map_while(Result::ok)
        .any(|line| line == HELD);
    child.kill().expect("killed");
    child.wait().expect("its end");
    assert!(said, "the writer never had its transaction in flight");
}

/// Nothing of the killed transaction is in `store`, which writes the same
/// candles itself.
fn nothing_was_left_in_flight(store: &impl CandleStore) {
    let stored = store
        .load_candles(&market(), CandleQuery::default())
        .expect("the candles");
    assert!(
        stored.is_empty(),
        "the killed transaction left {} candles",
        stored.len()
    );
    let candles: Vec<Candle> = (0..IN_FLIGHT_CANDLES).map(candle).collect();
    store
        .upsert_candles(&market(), &candles)
        .expect("the same candles");
    assert_eq!(
        store
            .load_candles(&market(), CandleQuery::default())
            .expect("the candles")
            .len(),
        candles.len()
    );
}

/// Reads the writer's acknowledgements, crashes it with `crash` once there
/// are enough, and returns all it reported.
fn acknowledged_until_crash(mut child: Child, crash: impl FnOnce(&mut Child)) -> Vec<i64> {
    let stdout = child.stdout.take().expect("the writer's stdout");
    let mut lines = BufReader::new(stdout).lines();
    let mut acknowledged = Vec::new();
    let read = |line: String, acknowledged: &mut Vec<i64>| {
        if let Some(index) = line.strip_prefix(ACKNOWLEDGED) {
            acknowledged.push(index.parse().expect("an index"));
        }
    };
    for line in lines.by_ref() {
        read(line.expect("a line"), &mut acknowledged);
        if acknowledged.len() == ACKNOWLEDGEMENTS {
            break;
        }
    }
    assert_eq!(acknowledged.len(), ACKNOWLEDGEMENTS, "the writer stopped");
    crash(&mut child);
    // What it had reported by the time it died counts too.
    for line in lines.map_while(Result::ok) {
        read(line, &mut acknowledged);
    }
    child.wait().expect("the writer's end");
    acknowledged
}

fn every_acknowledged_candle_is_stored(store: &impl CandleStore, acknowledged: &[i64]) {
    let stored: Vec<i64> = store
        .load_candles(&market(), CandleQuery::default())
        .expect("the candles")
        .iter()
        .map(|candle| (candle.open_time_ms - OPEN) / 60_000)
        .collect();
    let missing: Vec<&i64> = acknowledged
        .iter()
        .filter(|index| !stored.contains(index))
        .collect();
    assert!(missing.is_empty(), "lost: {missing:?} of {stored:?}");
}

#[test]
fn acknowledged_writes_survive_killing_the_process_on_sqlite() {
    let tempdir = tempfile::tempdir().expect("tempdir");
    let path = tempdir.path().join("market.sqlite");
    let store = SqliteStore::new(&path);
    CandleStore::init(&store).expect("init");
    let child = start_writer(&format!("sqlite:{}", path.display()));
    let acknowledged = acknowledged_until_crash(child, |child| {
        child.kill().expect("killed");
    });
    every_acknowledged_candle_is_stored(&store, &acknowledged);
}

#[test]
fn a_transaction_in_flight_dies_with_its_writer_on_sqlite() {
    let tempdir = tempfile::tempdir().expect("tempdir");
    let path = tempdir.path().join("market.sqlite");
    let store = SqliteStore::new(&path);
    CandleStore::init(&store).expect("init");
    kill_in_flight(&format!("sqlite:{}", path.display()));
    // Its pages reached the log, uncommitted, for the next reader to pass.
    let log = tempdir.path().join("market.sqlite-wal");
    let spilled = std::fs::metadata(&log).map(|log| log.len()).unwrap_or(0);
    assert!(
        spilled > 32,
        "no page of the transaction reached the log: {spilled} bytes"
    );
    nothing_was_left_in_flight(&store);
    let connection = rusqlite::Connection::open(&path).expect("the file");
    let check: String = connection
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .expect("the check");
    assert_eq!(check, "ok");
}

#[cfg(feature = "postgres")]
mod postgres {
    use super::*;
    use crate::conformance::Backend;
    use crate::faults::{RESTART_URL, RestartServer};
    use crate::postgres::{IsolatedDatabase, Postgres, Restartable, VARIABLE, server_url};

    fn url_of(fixture: &crate::conformance::Fixture<impl Sized>) -> String {
        fixture
            .guard
            .downcast_ref::<IsolatedDatabase>()
            .expect("an isolated database")
            .url
            .clone()
    }

    #[test]
    fn acknowledged_writes_survive_killing_the_process_on_postgres() {
        if server_url().is_none() {
            eprintln!("skipping: {VARIABLE} is unset");
            return;
        }
        let fixture = Postgres::fresh();
        let child = start_writer(&format!("postgres:{}", url_of(&fixture)));
        let acknowledged = acknowledged_until_crash(child, |child| {
            child.kill().expect("killed");
        });
        every_acknowledged_candle_is_stored(&fixture.store, &acknowledged);
    }

    /// Every process of the server ends at once under the writer, as in a
    /// crash, and the server stays down until the writer has died of it;
    /// started again, it recovers from its write-ahead log. On the server
    /// the tests may restart, which no other test uses.
    #[test]
    fn acknowledged_writes_survive_the_server_crashing() {
        let Some(server) = RestartServer::from_env() else {
            eprintln!("skipping: {RESTART_URL} is unset");
            return;
        };
        let _one = server.exclusive();
        let fixture = Restartable::fresh();
        let child = start_writer(&format!("postgres:{}", url_of(&fixture)));
        let mut down = None;
        let acknowledged = acknowledged_until_crash(child, |_| {
            down = Some(server.crashed());
        });
        drop(down);
        every_acknowledged_candle_is_stored(&fixture.store, &acknowledged);
    }

    #[test]
    fn a_transaction_in_flight_dies_with_its_writer_on_postgres() {
        if server_url().is_none() {
            eprintln!("skipping: {VARIABLE} is unset");
            return;
        }
        let fixture = Postgres::fresh();
        kill_in_flight(&format!("postgres:{}", url_of(&fixture)));
        nothing_was_left_in_flight(&fixture.store);
    }
}
