//! The store on the server the tests may restart, for what only a server
//! that goes away can show: a write waiting on a lock when its server
//! crashes is never acknowledged, leaves nothing, and lands once when it is
//! made again; and a store whose server is down fails each call within its
//! budget and answers again once the server is back, without being opened
//! again. The shared `restart` group holds what both backends answer.

use std::time::{Duration, Instant};

use quantforge::storage::postgres::PostgresStore;
use quantforge::{
    Candle, CandleQuery, CandleStore, ExchangeId, Interval, JobStore, MarketId, StorageErrorKind,
    Symbol,
};
use rust_decimal::Decimal;

use super::{IsolatedDatabase, Restartable, wait_for_a_lock};
use crate::conformance::{Backend, Fixture};
use crate::faults::{RESTART_URL, RestartServer};

/// 2026-10-20T00:00:00Z.
const OPEN: i64 = 1_792_454_400_000;

const BUDGET: Duration = Duration::from_secs(2);

/// A call of the store, named for its failure report.
type Call<'a> = (
    &'static str,
    &'a dyn Fn() -> Result<(), quantforge::StorageError>,
);

/// What a loaded machine may add to a budget before a call is seen to end.
const SCHEDULING: Duration = Duration::from_secs(1);

fn market() -> MarketId {
    MarketId::new(
        ExchangeId::BybitSpot,
        Symbol::new("BTCUSDT").expect("symbol"),
        Interval::M1,
    )
}

fn candles(count: i64) -> Vec<Candle> {
    let close = Decimal::from_str_exact("100.10").expect("a decimal");
    (0..count)
        .map(|index| Candle {
            open_time_ms: OPEN + index * 60_000,
            close_time_ms: OPEN + index * 60_000 + 59_999,
            open: close,
            high: close,
            low: close,
            close,
            volume: Decimal::ONE,
            trades: Some(3),
        })
        .collect()
}

/// The server the tests may restart; `None` to skip.
fn restart_server() -> Option<RestartServer> {
    let server = RestartServer::from_env();
    if server.is_none() {
        eprintln!("skipping: {RESTART_URL} is unset");
    }
    server
}

fn url_of(fixture: &Fixture<PostgresStore>) -> String {
    fixture
        .guard
        .downcast_ref::<IsolatedDatabase>()
        .expect("an isolated database")
        .url
        .clone()
}

fn count(fixture: &Fixture<PostgresStore>, table: &str) -> String {
    fixture
        .raw
        .select(&format!("SELECT CAST(COUNT(*) AS TEXT) FROM {table}"))[0][0]
        .clone()
        .expect("a count")
}

#[test]
fn a_write_waiting_on_a_lock_when_its_server_crashes_is_unknown_and_lands_once_made_again() {
    let Some(server) = restart_server() else {
        return;
    };
    // Held before the fixture is made, and after it is dropped.
    let _one = server.exclusive();
    let fixture = Restartable::fresh();
    let batch = candles(30);
    let held = fixture.raw.hold_writes("candles");
    let bounded = fixture.store.within(Duration::from_secs(30));
    let outcome = std::thread::scope(|scope| {
        let writer = scope.spawn(|| bounded.upsert_candles(&market(), &batch));
        wait_for_a_lock(&url_of(&fixture));
        server.crash();
        writer.join().expect("the writer")
    });
    drop(held);
    let failure = outcome.expect_err("no answer from a server that crashed");
    assert_eq!(
        failure.kind(),
        StorageErrorKind::OutcomeUnknown,
        "{failure}"
    );
    assert_eq!(count(&fixture, "candles"), "0", "the write never committed");
    assert_eq!(count(&fixture, "segment_dirty"), "0");

    fixture
        .store
        .upsert_candles(&market(), &batch)
        .expect("the same write, once its outcome is known");
    assert_eq!(count(&fixture, "candles"), "30");
    assert_eq!(count(&fixture, "segment_dirty"), "1");
}

#[test]
fn a_store_whose_server_is_down_fails_in_time_and_answers_again_once_it_is_back() {
    let Some(server) = restart_server() else {
        return;
    };
    let _one = server.exclusive();
    let fixture = Restartable::fresh();
    let store = &fixture.store;
    store
        .upsert_candles(&market(), &candles(1))
        .expect("a candle");
    let bounded = store.within(BUDGET);
    let down = server.down();
    let calls: [Call<'_>; 3] = [
        ("upsert_candles", &|| {
            bounded.upsert_candles(&market(), &candles(2)).map(drop)
        }),
        ("load_candles", &|| {
            bounded
                .load_candles(&market(), CandleQuery::default())
                .map(drop)
        }),
        ("claim_job", &|| bounded.claim_job(1).map(drop)),
    ];
    for (name, call) in calls {
        let began = Instant::now();
        let failure = call().expect_err(name);
        let took = began.elapsed();
        assert_eq!(
            failure.kind(),
            StorageErrorKind::Unavailable,
            "{name}: {failure}"
        );
        assert!(took < BUDGET + SCHEDULING, "{name} took {took:?}");
    }
    drop(down);
    for (name, call) in calls {
        call().unwrap_or_else(|failure| panic!("{name} once the server is back: {failure}"));
    }
    assert_eq!(
        store
            .load_candles(&market(), CandleQuery::default())
            .expect("the candles")
            .len(),
        2,
        "the candle from before, and the one written once the server was back"
    );
}
