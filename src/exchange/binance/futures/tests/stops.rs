//! The adapter's stops held to the cases an independent model wrote
//! (`spikes/futures-contract/stop_cases.py`): for each call of a port, the
//! requests it must send, in order, signed, with its query as it is
//! encoded; the answer Binance gives each; and what the call must come to,
//! in the shared contract's stored form. A replacement that stops part-way
//! is held to the stops the model says it left in place. Beside them, where
//! each line holds a stop, held to the same cases.

use std::collections::{BTreeMap, HashMap, VecDeque};

use serde::Deserialize;
use serde_json::{Value, json};

use super::super::lookup::{FORCED_ORDERS_PER_PAGE, TRADES_SPAN_MS};
use super::LINES;
use super::script::{Asked, Played, Script};
use crate::exchange::Lane;
use crate::exchange::futures::LinePorts;
use crate::model::futures::{
    ClientOrderId, PriceProtection, StopRef, StopRequest, StopScope, TimeWindow, TriggerBasis,
};
use crate::model::{Environment, InstrumentId, PositionSide, Price, TimestampMs};
use crate::ports::ExchangeError;

/// The fixture `stop_cases.py` writes.
const CASES: &str = include_str!("../../../../../tests/fixtures/binance_futures_stop_cases.json");

#[derive(Deserialize)]
pub(super) struct Fixture {
    format: u32,
    now_ms: TimestampMs,
    tick_ms: i64,
    pub(super) read: String,
    pub(super) requests: HashMap<String, BTreeMap<String, At>>,
    /// The request that cancels every conditional order of a symbol.
    pub(super) never_sent: HashMap<String, String>,
    pub(super) forced_orders: Paged,
    cases: Vec<Case>,
}

/// Where a line is sent or asked one thing, and what that weighs.
#[derive(Deserialize)]
pub(super) struct At {
    pub(super) method: String,
    pub(super) path: String,
    pub(super) weight: u32,
    pub(super) orders: u32,
}

#[derive(Deserialize)]
pub(super) struct Paged {
    pub(super) per_page: usize,
    span_ms: i64,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    line: String,
    environment: String,
    call: String,
    lane: String,
    account: String,
    instrument: Option<InstrumentId>,
    stop: Option<Wanted>,
    #[serde(rename = "ref")]
    reference: Option<StopRef>,
    client_order_id: Option<ClientOrderId>,
    current: Option<StopRef>,
    replacement: Option<Wanted>,
    bridge: Option<Wanted>,
    window: Option<TimeWindow>,
    venue: VecDeque<Asked>,
    expected: Expected,
}

/// A stop as a case's caller asks for it.
#[derive(Deserialize)]
struct Wanted {
    instrument: InstrumentId,
    position_side: PositionSide,
    trigger_price: Price,
    basis: TriggerBasis,
    price_protection: PriceProtection,
    scope: StopScope,
    client_order_id: ClientOrderId,
}

impl Wanted {
    fn request(&self) -> StopRequest {
        StopRequest::new(
            self.instrument.clone(),
            self.position_side,
            self.trigger_price,
            self.basis,
            self.price_protection,
            self.scope,
            self.client_order_id.clone(),
        )
        .expect("a stop request")
    }
}

#[derive(Deserialize)]
struct Expected {
    ok: Option<Value>,
    error: Option<String>,
    /// The stops a replacement that stopped part-way left in place.
    remaining: Option<Vec<StopRef>>,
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

/// What a call failed with: its error, and the stops a replacement left.
struct Failed {
    error: ExchangeError,
    remaining: Option<Vec<StopRef>>,
}

impl From<ExchangeError> for Failed {
    fn from(error: ExchangeError) -> Self {
        Self {
            error,
            remaining: None,
        }
    }
}

/// What the case's call comes to, in the contract's stored form.
async fn call(case: &Case, ports: &LinePorts) -> Result<Value, Failed> {
    let instrument = || case.instrument.as_ref().expect("the case's instrument");
    let reference = || case.reference.as_ref().expect("the case's stop");
    let wanted = |stop: &Option<Wanted>| stop.as_ref().expect("the case's stop").request();
    let protection = &ports.protection;
    Ok(match case.call.as_str() {
        "place_stop" => stored(protection.place_stop(&wanted(&case.stop)).await?),
        "stops" => stored(protection.stops(instrument()).await?),
        "stop" => stored(protection.stop(instrument(), reference()).await?),
        "stop_sent_as" => {
            let id = case.client_order_id.as_ref().expect("the case's id");
            stored(protection.stop_sent_as(instrument(), id).await?)
        }
        "cancel_stop" => {
            protection.cancel_stop(instrument(), reference()).await?;
            json!("cancelled")
        }
        "replace_stop" => {
            let current = case.current.as_ref().expect("the stop there is");
            let (replacement, bridge) = (wanted(&case.replacement), wanted(&case.bridge));
            let replaced = protection
                .replace_stop(current, &replacement, &bridge)
                .await;
            stored(replaced.map_err(|left| Failed {
                error: left.source,
                remaining: Some(left.remaining),
            })?)
        }
        "forced_orders" => {
            let window = case.window.expect("the case's window");
            stored(ports.orders.forced_orders(instrument(), window).await?)
        }
        other => panic!("no port has a call {other}"),
    })
}

/// The case's call, made of a venue that plays its script: what it came to,
/// once every request of the case was sent and nothing else.
async fn replayed(fixture: &Fixture, case: &Case) -> Result<Value, Failed> {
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
    outcome
}

#[tokio::test]
async fn every_stop_call_asks_what_the_cases_say_and_comes_to_what_they_say() {
    let fixture = fixture();
    assert!(fixture.cases.len() >= 150, "found {}", fixture.cases.len());
    for case in &fixture.cases {
        let name = &case.name;
        let outcome = replayed(&fixture, case).await;
        match (&case.expected.ok, &case.expected.error) {
            (Some(expected), None) => {
                let answer = outcome.unwrap_or_else(|failed| panic!("{name}: {}", failed.error));
                assert_eq!(&answer, expected, "{name}");
            }
            (None, Some(kind)) => {
                let Err(failed) = outcome else {
                    panic!("{name}: it came to {outcome:?}", outcome = outcome.ok());
                };
                let error = &failed.error;
                assert_eq!(error.kind().as_str(), kind, "{name}: {error}");
                assert_eq!(failed.remaining, case.expected.remaining, "{name}: {error}");
            }
            other => panic!("{name}: a case comes to one thing, not {other:?}"),
        }
    }
}

// A stop whose outcome is not known is never taken for one Binance refused:
// only a refusal says that nothing stands under its client ID.
#[tokio::test]
async fn no_placement_that_leaves_an_outcome_open_reads_as_a_refusal_of_the_stop() {
    let fixture = fixture();
    let mut open = 0;
    for case in &fixture.cases {
        let (Some(kind), Some(stop), "place_stop") =
            (&case.expected.error, &case.stop, case.call.as_str())
        else {
            continue;
        };
        let Err(failed) = replayed(&fixture, case).await else {
            panic!("{}: a placement that fails", case.name);
        };
        let refusal = failed.error.rejection(&stop.client_order_id);
        if kind == "outcome_unknown" {
            open += 1;
            assert!(refusal.is_none(), "{}: {}", case.name, failed.error);
        } else {
            let refusal = refusal.unwrap_or_else(|| panic!("{}: {}", case.name, failed.error));
            assert_eq!(refusal.kind(), kind, "{}", case.name);
        }
    }
    assert!(open >= 7, "{open} cases leave an outcome open");
}

#[test]
fn each_line_holds_a_stop_at_the_paths_the_cases_were_written_for() {
    let fixture = fixture();
    for (name, line) in LINES {
        let paths = &line.paths;
        let found: BTreeMap<&str, (&str, &str)> = [
            ("place_stop", ("POST", paths.stop)),
            ("cancel_stop", ("DELETE", paths.stop)),
            ("stop", ("GET", paths.stop)),
            ("open_stops", ("GET", paths.open_stops)),
            ("forced_orders", ("GET", paths.forced_orders)),
            ("positions", ("GET", paths.positions)),
        ]
        .into_iter()
        .collect();
        for (role, (method, path)) in found {
            let at = &fixture.requests[name][role];
            assert_eq!(
                (at.method.as_str(), at.path.as_str()),
                (method, path),
                "{name} {role}"
            );
            assert_eq!(at.orders, u32::from(role == "place_stop"), "{name} {role}");
        }
        // Every stop of a symbol at once is no request of this adapter's:
        // no case asks for it, and a replay fails on a request that its case
        // does not have.
        let all_at_once = fixture.never_sent[name].as_str();
        let asks_it = |case: &&Case| {
            let at_once = |asked: &Asked| asked.path.ends_with(all_at_once);
            case.line == name && case.venue.iter().any(at_once)
        };
        let asking = fixture.cases.iter().filter(asks_it);
        let asking: Vec<&str> = asking.map(|case| case.name.as_str()).collect();
        assert!(
            asking.is_empty(),
            "{name}: {asking:?} ask for {all_at_once}"
        );
        let held = [paths.stop, paths.open_stops, paths.order, paths.open_orders];
        assert!(!held.contains(&all_at_once), "{name}: {all_at_once}");
    }
    assert_eq!(FORCED_ORDERS_PER_PAGE, fixture.forced_orders.per_page);
    assert_eq!(TRADES_SPAN_MS, fixture.forced_orders.span_ms);
}
