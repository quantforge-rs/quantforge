//! The adapter's ledger and its account stream held to the cases an
//! independent model wrote (`spikes/futures-contract/recovery_cases.py`):
//! for each read of an account's history, the requests it must send, in
//! order, signed, with its query as it is encoded, the answer Binance gives
//! each, and what the read must come to; and for each frame of an account's
//! stream, the events it is, in the shared contract's stored form. Beside
//! them, what the adapter is built on held to what the model was written
//! from: where each line keeps its income and its stream key, how long a
//! key and a connection last, and how far back a history is read.

use std::collections::{BTreeMap, HashMap, VecDeque};

use serde::Deserialize;
use serde_json::{Value, json};

use super::super::event_wire::{self, Listing, Said};
use super::super::income::{self, LEDGER_SETTLE_MS};
use super::super::lookup::{HISTORY_KEPT_MS, INCOME_PER_PAGE, TRADES_SPAN_MS};
use super::super::private_stream::LIMITS;
use super::script::{Asked, Played, Script};
use super::{LINES, line_of};
use crate::exchange::Lane;
use crate::exchange::futures::LinePorts;
use crate::model::futures::TimeWindow;
use crate::model::{Environment, InstrumentId, TimestampMs};
use crate::ports::ExchangeError;

/// The fixture `recovery_cases.py` writes.
const CASES: &str =
    include_str!("../../../../../tests/fixtures/binance_futures_recovery_cases.json");

#[derive(Deserialize)]
pub(super) struct Fixture {
    format: u32,
    now_ms: TimestampMs,
    tick_ms: i64,
    pub(super) read: String,
    pub(super) requests: HashMap<String, BTreeMap<String, At>>,
    /// The request that ends an account's key, which is never sent.
    close_key: HashMap<String, String>,
    pub(super) stream: Stream,
    pub(super) history: History,
    pub(super) accounting: Accounting,
    ledger_cases: Vec<Case>,
    event_cases: Vec<Frame>,
}

/// Where a line is asked one thing, and what that weighs.
#[derive(Deserialize)]
pub(super) struct At {
    pub(super) method: String,
    pub(super) path: String,
    pub(super) weight: u32,
    pub(super) signed: bool,
}

#[derive(Deserialize)]
pub(super) struct Stream {
    /// Where each line's account stream is served under its host, before
    /// the key.
    pub(super) paths: HashMap<String, String>,
    pub(super) key_held_ms: u128,
    pub(super) keep_every_ms: u128,
    pub(super) lifetime_ms: u128,
    pub(super) quiet_ms: u128,
    pub(super) events: Events,
    /// What each status of an algo order is, of a stop, in the stored form.
    pub(super) stop_statuses: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
pub(super) struct Events {
    pub(super) read: Vec<String>,
    pub(super) passed_over: Vec<String>,
}

/// What a cycle's accounting is told by, as the model names each.
#[derive(Deserialize)]
pub(super) struct Accounting {
    pub(super) gaps: Vec<String>,
    /// Who made the fill that took the last of a position, and why the
    /// cycle then closed.
    pub(super) close_reasons: BTreeMap<String, String>,
}

#[derive(Deserialize)]
pub(super) struct History {
    pub(super) income_per_page: usize,
    span_ms: i64,
    pub(super) kept_ms: i64,
    pub(super) settle_ms: i64,
    pub(super) kinds: BTreeMap<String, String>,
    pub(super) types: HashMap<String, Vec<String>>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    line: String,
    environment: String,
    call: String,
    lane: String,
    account: String,
    instrument: InstrumentId,
    window: TimeWindow,
    venue: VecDeque<Asked>,
    expected: Expected,
}

#[derive(Deserialize)]
struct Frame {
    name: String,
    line: String,
    owner: Option<String>,
    listing: Vec<InstrumentId>,
    frame: String,
    expected: Expected,
}

#[derive(Deserialize)]
struct Expected {
    ok: Option<Value>,
    error: Option<String>,
}

pub(super) fn fixture() -> Fixture {
    let fixture: Fixture = serde_json::from_str(CASES).expect("the cases");
    assert_eq!(fixture.format, 1, "a format this test reads");
    fixture
}

fn lane(name: &str) -> Lane {
    match name {
        "monitoring" => Lane::Monitoring,
        "ordinary" => Lane::Ordinary,
        "protective" => Lane::Protective,
        other => panic!("no lane is called {other}"),
    }
}

fn stored<T: serde::Serialize>(value: T) -> Value {
    serde_json::to_value(value).expect("the stored form")
}

/// What the case's read comes to, in the contract's stored form.
async fn call(case: &Case, ports: &LinePorts) -> Result<Value, ExchangeError> {
    let (instrument, window, orders) = (&case.instrument, case.window, &ports.orders);
    Ok(match case.call.as_str() {
        "ledger" => stored(orders.ledger(instrument, window).await?),
        "fills" => stored(orders.fills(instrument, window).await?),
        "forced_orders" => stored(orders.forced_orders(instrument, window).await?),
        other => panic!("no port has a call {other}"),
    })
}

/// Holds what a case came to against what it says it comes to.
fn held_to(name: &str, expected: &Expected, outcome: Result<Value, ExchangeError>) {
    match (&expected.ok, &expected.error) {
        (Some(expected), None) => {
            let answer = outcome.unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(&answer, expected, "{name}");
        }
        (None, Some(kind)) => {
            let Err(error) = outcome else {
                panic!("{name}: it came to {outcome:?}");
            };
            assert_eq!(error.kind().as_str(), kind, "{name}: {error}");
        }
        other => panic!("{name}: a case comes to one thing, not {other:?}"),
    }
}

#[tokio::test]
async fn every_read_of_an_accounts_history_asks_what_the_cases_say_and_comes_to_what_they_say() {
    let fixture = fixture();
    assert!(fixture.ledger_cases.len() >= 28, "the cases");
    for case in &fixture.ledger_cases {
        let name = &case.name;
        assert_eq!(case.environment, "demo", "{name}");
        let script = Script::of(case.venue.clone());
        let (rest, wallet) = (script.host("rest").await, script.host("account_info").await);
        let clock = script.clock(fixture.now_ms, fixture.tick_ms);
        let line = Played {
            environment: Environment::Demo,
            line: &case.line,
            account: &case.account,
            lane: lane(&case.lane),
        };
        let outcome = call(case, &line.ports(&rest, &wallet, clock)).await;
        let (wrong, left) = script.faults();
        assert!(wrong.is_empty(), "{name}: {wrong:?}");
        assert_eq!(left, 0, "{name}: requests of the case that were never sent");
        held_to(name, &case.expected, outcome);
    }
}

#[test]
fn every_frame_of_an_accounts_stream_is_the_events_the_cases_say() {
    let fixture = fixture();
    assert!(fixture.event_cases.len() >= 92, "the cases");
    let (mut read, mut refused) = (0, 0);
    let mut named = Vec::new();
    for case in &fixture.event_cases {
        if let Ok(frame) = serde_json::from_str::<Value>(&case.frame)
            && let Some(name) = frame.get("e").and_then(Value::as_str)
        {
            named.push(name.to_string());
        }
        let line = LINES
            .iter()
            .find(|(name, _)| *name == case.line)
            .map(|(_, line)| *line)
            .unwrap_or_else(|| panic!("{}: no line is called {}", case.name, case.line));
        let listing: Listing = case
            .listing
            .iter()
            .map(|instrument| (instrument.symbol.to_string(), instrument.clone()))
            .collect();
        let told = event_wire::read(&case.frame, line, &listing, case.owner.as_deref());
        let outcome = told.map(|told| match told.said {
            Said::Events(events) => json!({
                "venue_time_ms": told.venue_time_ms,
                "events": events,
                "unlisted": told.unlisted,
            }),
            Said::KeyExpired => json!({
                "venue_time_ms": told.venue_time_ms,
                "key_expired": true,
                "unlisted": told.unlisted,
            }),
        });
        match outcome {
            Ok(_) => read += 1,
            Err(_) => refused += 1,
        }
        held_to(&case.name, &case.expected, outcome);
    }
    assert!(
        read >= 70 && refused >= 15,
        "{read} read, {refused} refused"
    );
    // Every event Binance's pages list for an account has a case: the ones
    // that are read, and the ones that are passed over.
    let events = &fixture.stream.events;
    for name in events.read.iter().chain(&events.passed_over) {
        assert!(named.contains(name), "no case is of {name}");
    }
}

// What the adapter is built on is what the model was written from: a path,
// a limit or a word that moves in one of them alone fails here.
#[test]
fn each_line_keeps_its_income_and_its_stream_key_where_the_cases_were_written_for() {
    let fixture = fixture();
    for (name, line) in LINES {
        let paths = &line.paths;
        let found = [
            ("income", "GET", paths.income, true),
            ("listen_key", "POST", paths.listen_key, false),
            ("keep_listen_key", "PUT", paths.listen_key, false),
            ("trades", "GET", paths.trades, true),
            ("forced_orders", "GET", paths.forced_orders, true),
            ("positions", "GET", paths.positions, true),
            ("open_orders", "GET", paths.open_orders, true),
            ("open_stops", "GET", paths.open_stops, true),
            ("stop", "GET", paths.stop, true),
        ];
        for (role, method, path, signed) in found {
            let at = &fixture.requests[name][role];
            assert_eq!(
                (at.method.as_str(), at.path.as_str(), at.signed),
                (method, path, signed),
                "{name} {role}"
            );
            assert!(at.weight >= 1, "{name} {role}");
        }
        // The key is the account's, and is asked for at the path it would
        // be ended at: no request of the adapter's ends it.
        assert_eq!(fixture.close_key[name], paths.listen_key, "{name}");
    }
    let stream = &fixture.stream;
    assert_eq!(LIMITS.key_held.as_millis(), stream.key_held_ms);
    assert_eq!(LIMITS.keep_every.as_millis(), stream.keep_every_ms);
    assert_eq!(LIMITS.socket.lifetime.as_millis(), stream.lifetime_ms);
    assert_eq!(LIMITS.socket.silence.as_millis(), stream.quiet_ms);
    let history = &fixture.history;
    assert_eq!(INCOME_PER_PAGE, history.income_per_page);
    assert_eq!(TRADES_SPAN_MS, history.span_ms);
    assert_eq!(HISTORY_KEPT_MS, history.kept_ms);
    assert_eq!(LEDGER_SETTLE_MS, history.settle_ms);
    // A type of income the contract has a kind for is that kind, and every
    // other keeps Binance's own name for it: an ID is unique within a type.
    for types in history.types.values() {
        for word in types {
            let kind = income::kind(word);
            match history.kinds.get(word) {
                Some(named) => assert_eq!(&stored(&kind), &json!(named), "{word}"),
                None => assert_eq!(stored(&kind), json!({ "Other": word }), "{word}"),
            }
        }
    }
}

// Where each line's account stream is served, under its own stream host:
// the route of a profile joins a key to it.
#[test]
fn each_lines_account_stream_is_served_where_the_cases_say() {
    use super::super::endpoints::endpoints;
    let fixture = fixture();
    for environment in [Environment::Mainnet, Environment::Demo] {
        let documented = endpoints(environment).expect("the endpoints");
        for (name, _) in LINES {
            let route = &line_of(&documented, name).private_stream;
            let path = format!("{}ws/", route.path().trim_start_matches('/'));
            assert_eq!(path, fixture.stream.paths[name], "{name} {environment}");
        }
    }
}
