//! The adapter's orders held to the cases an independent model wrote
//! (`spikes/futures-contract/order_cases.py`): for each call of a port,
//! the requests it must send, in order, signed, with its query as it is
//! encoded; the answer Binance gives each; and what the call must come to,
//! in the shared contract's stored form. Beside them, where each line sends
//! and asks, held to the same cases.

use std::collections::{BTreeMap, HashMap, VecDeque};

use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};

use super::super::lookup::{TRADES_PER_PAGE, TRADES_SPAN_MS, UNFILLED_ORDER_KEPT_MS};
use super::LINES;
use super::script::{Asked, Played, Script};
use crate::exchange::Lane;
use crate::exchange::futures::LinePorts;
use crate::model::futures::{
    AttachedStop, ClientOrderId, CloseOrder, ContractKind, EntryOrder, FaceValueSource,
    FuturesInstrument, InstrumentSpec, InverseContract, TimeWindow, TradingStatus,
};
use crate::model::{
    Asset, Category, Environment, FaceValue, InstrumentId, PositionSide, Price, Quantity,
    TimestampMs,
};
use crate::ports::ExchangeError;

/// The fixture `order_cases.py` writes.
const CASES: &str = include_str!("../../../../../tests/fixtures/binance_futures_order_cases.json");

#[derive(Deserialize)]
pub(super) struct Fixture {
    format: u32,
    now_ms: TimestampMs,
    tick_ms: i64,
    pub(super) read: String,
    pub(super) requests: HashMap<String, BTreeMap<String, At>>,
    trades: Trades,
    unfilled_order_kept_ms: i64,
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
struct Trades {
    per_page: usize,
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
    instrument: InstrumentId,
    order: Option<Sent>,
    client_order_id: Option<ClientOrderId>,
    window: Option<TimeWindow>,
    venue: VecDeque<Asked>,
    expected: Expected,
}

/// The order a case's caller hands the port.
#[derive(Deserialize)]
struct Sent {
    side: Option<PositionSide>,
    closes: Option<PositionSide>,
    quantity: String,
    client_order_id: ClientOrderId,
    attached_stop: Option<AttachedStop>,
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

pub(super) fn decimal(text: &str) -> Decimal {
    Decimal::from_str_exact(text).expect("a decimal")
}

/// `id` as its venue lists it for the tests: a perpetual in trading status,
/// whose market orders step by the finest step a case trades at.
pub(super) fn listed(id: &InstrumentId) -> FuturesInstrument {
    let category = id.category();
    let quantity = |text: &str| Quantity::for_category(category, decimal(text)).expect("quantity");
    let asset = |code: &str| Asset::new(code).expect("an asset");
    let inverse = category == Category::Inverse;
    let step = quantity(if inverse { "1" } else { "0.001" });
    FuturesInstrument::try_from(InstrumentSpec {
        id: id.clone(),
        base: if inverse {
            id.settle.clone()
        } else {
            asset("COIN")
        },
        quote: if inverse {
            asset("USD")
        } else {
            id.settle.clone()
        },
        contract: ContractKind::Perpetual,
        status: TradingStatus::Trading,
        delist_at_ms: None,
        inverse: inverse.then(|| InverseContract {
            face_value: FaceValue::new(decimal("100")).expect("a face value"),
            source: FaceValueSource::Metadata,
        }),
        tick: Price::new(decimal("0.01")).expect("a tick"),
        step,
        market_step: step,
        min_qty: step,
        market_min_qty: step,
        market_max_qty: quantity("1000000"),
        min_notional: None,
        leverage: None,
        observed_at_ms: 0,
    })
    .expect("an instrument")
}

fn stored<T: serde::Serialize>(value: T) -> Value {
    serde_json::to_value(value).expect("the stored form")
}

/// What the case's call comes to, in the contract's stored form.
async fn call(case: &Case, ports: &LinePorts) -> Result<Value, ExchangeError> {
    let instrument = &case.instrument;
    let quantity = |text: &str| {
        Quantity::for_category(instrument.category(), decimal(text)).expect("a quantity")
    };
    let sent = || case.order.as_ref().expect("the case's order");
    let id = || case.client_order_id.as_ref().expect("the case's order id");
    match case.call.as_str() {
        "submit_entry" => {
            let order = sent();
            let entry = EntryOrder::new(
                &listed(instrument),
                order.side.expect("the side an entry opens"),
                quantity(&order.quantity),
                order.client_order_id.clone(),
                order.attached_stop,
            )
            .expect("an entry order");
            ports.entry.submit_entry(&entry).await.map(stored)
        }
        "submit_close" => {
            let order = sent();
            let close = CloseOrder::new(
                instrument.clone(),
                order.closes.expect("the side a close closes"),
                quantity(&order.quantity),
                order.client_order_id.clone(),
            )
            .expect("a close order");
            ports.protection.submit_close(&close).await.map(stored)
        }
        "cancel_order" => {
            let cancelled = ports.protection.cancel_order(instrument, id()).await;
            cancelled.map(|()| json!("cancelled"))
        }
        "order" => ports.orders.order(instrument, id()).await.map(stored),
        "open_orders" => ports.orders.open_orders(instrument).await.map(stored),
        "fills" => {
            let window = case.window.expect("the case's window");
            ports.orders.fills(instrument, window).await.map(stored)
        }
        other => panic!("no port has a call {other}"),
    }
}

#[tokio::test]
async fn every_order_call_asks_what_the_cases_say_and_comes_to_what_they_say() {
    let fixture = fixture();
    assert!(fixture.cases.len() >= 100, "found {}", fixture.cases.len());
    for case in &fixture.cases {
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
        match (&case.expected.ok, &case.expected.error) {
            (Some(expected), None) => {
                let answer = outcome.unwrap_or_else(|err| panic!("{name}: {err}"));
                assert_eq!(&answer, expected, "{name}");
            }
            (None, Some(kind)) => {
                let error = outcome.expect_err(name);
                assert_eq!(error.kind().as_str(), kind, "{name}: {error}");
            }
            other => panic!("{name}: a case comes to one thing, not {other:?}"),
        }
    }
}

// An order whose outcome is not known is never taken for one Binance
// refused: only a refusal settles an intent as rejected.
#[tokio::test]
async fn no_case_that_leaves_an_outcome_open_reads_as_a_refusal_of_the_order() {
    let fixture = fixture();
    let mut open = 0;
    for case in &fixture.cases {
        let (Some(kind), Some(order)) = (&case.expected.error, &case.order) else {
            continue;
        };
        let script = Script::of(case.venue.clone());
        let (rest, wallet) = (script.host("rest").await, script.host("account_info").await);
        let clock = script.clock(fixture.now_ms, fixture.tick_ms);
        let line = Played {
            environment: Environment::Demo,
            line: &case.line,
            account: &case.account,
            lane: lane(&case.lane),
        };
        let ports = line.ports(&rest, &wallet, clock);
        let error = call(case, &ports).await.expect_err(&case.name);
        let refusal = error.rejection(&order.client_order_id);
        if kind == "outcome_unknown" {
            open += 1;
            assert!(refusal.is_none(), "{}: {error}", case.name);
        } else {
            let refusal = refusal.unwrap_or_else(|| panic!("{}: {error}", case.name));
            assert_eq!(refusal.kind(), kind, "{}", case.name);
        }
    }
    assert!(open >= 8, "{open} cases leave an outcome open");
}

#[test]
fn each_line_sends_and_asks_at_the_paths_the_cases_were_written_for() {
    let fixture = fixture();
    for (name, line) in LINES {
        let paths = &line.paths;
        let found: BTreeMap<&str, (&str, &str)> = [
            ("place", ("POST", paths.order)),
            ("cancel", ("DELETE", paths.order)),
            ("order", ("GET", paths.order)),
            ("trades", ("GET", paths.trades)),
            ("open_orders", ("GET", paths.open_orders)),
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
            assert_eq!(at.orders, u32::from(role == "place"), "{name} {role}");
        }
    }
    assert_eq!(TRADES_PER_PAGE, fixture.trades.per_page);
    assert_eq!(TRADES_SPAN_MS, fixture.trades.span_ms);
    assert_eq!(UNFILLED_ORDER_KEPT_MS, fixture.unfilled_order_kept_ms);
}
