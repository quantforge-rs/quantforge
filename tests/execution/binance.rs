//! One position's life on Binance's futures, carried through the ledger on
//! each backend: the scenarios an independent model wrote
//! (`spikes/futures-contract/order_cases.py`), on both lines and both sides.
//! The venue is played on this machine by what each step says it is asked
//! and answers, the orders go through a profile's own route, and the store
//! is asked after every step where each signal's intent stands.
//!
//! What plays the executor here does the least an executor does: it
//! records an attempt before its request, hands the order to the route, and
//! settles what the answer proves. A refusal that executed nothing ends the
//! attempt, any other failure leaves it unknown, and an acknowledgement
//! settles nothing: the order is then read back by `resume`, which sends
//! nothing.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use quantforge::automation::{Evidence, ExecutionLedger, Resumed};
use quantforge::exchange::{ApiCredentials, FuturesGateway, FuturesRoute, Lane};
use quantforge::model::execution::{
    ExecutionScope, Fence, IntentRecord, NewOperation, OperationKey, OperationKind, Stored,
};
use quantforge::model::futures::{
    ClientOrderId, CloseOrder, EntryIntent, EntryOrder, ExitIntent, ExternalSignal, IntentKind,
    OrderLeg, PolicySnapshot, ResolvedSignal, SignalAction, TickerSpelling,
};
use quantforge::model::{Environment, InstrumentId, PositionSide, Quantity, Venue as VenueName};
use quantforge::protocol::signal::Signal;
use quantforge::server::external_signal;
use quantforge::{ExecutionStore, StoreControl};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::fixtures::{Line, line};
use crate::stand_in::{Answer, StandIn, Taken};
use crate::support::{Backend, Manual, T, block_on, count};

/// The cases and scenarios `order_cases.py` writes.
const CASES: &str = include_str!("../fixtures/binance_futures_order_cases.json");

#[derive(Deserialize)]
struct Fixture {
    format: u32,
    scenario_ms: i64,
    scenarios: Vec<Scenario>,
}

#[derive(Deserialize)]
struct Scenario {
    name: String,
    line: String,
    account: String,
    instrument: InstrumentId,
    side: PositionSide,
    /// The alert that enters: the price it expects, and its stop.
    signal: Alert,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct Alert {
    price: String,
    stop: String,
}

#[derive(Deserialize)]
struct Step {
    #[serde(rename = "do")]
    does: String,
    at_ms: i64,
    intent: Option<String>,
    quantity: Option<String>,
    client_order_id: Option<String>,
    outcome: Option<Outcome>,
    resumed: Option<String>,
    asked: VecDeque<Asked>,
    states: BTreeMap<String, Stands>,
    fills: Vec<String>,
}

#[derive(Deserialize)]
struct Outcome {
    ok: Option<Value>,
    error: Option<String>,
}

/// Where one signal's intent stands after a step.
#[derive(Deserialize)]
struct Stands {
    state: String,
    order: String,
    attempts: usize,
}

/// One request a step's venue is to be sent, and what it answers.
#[derive(Clone, Deserialize)]
pub(crate) struct Asked {
    method: String,
    path: String,
    query: String,
    status: u16,
    answer: Value,
}

fn fixture() -> Fixture {
    let fixture: Fixture = serde_json::from_str(CASES).expect("the cases");
    assert_eq!(fixture.format, 1, "a format this test reads");
    fixture
}

/// What a scenario's venue is still to be sent, and what it was sent that
/// its step does not have.
#[derive(Default)]
pub(crate) struct Script {
    left: Mutex<VecDeque<Asked>>,
    wrong: Mutex<Vec<String>>,
}

impl Script {
    pub(crate) fn expect(&self, asked: VecDeque<Asked>) {
        *self.left.lock().expect("the script") = asked;
    }

    /// What the venue was sent that it was not to be, and how many of the
    /// requests it was to be sent never came.
    pub(crate) fn faults(&self) -> (Vec<String>, usize) {
        let wrong = std::mem::take(&mut *self.wrong.lock().expect("the mismatches"));
        (wrong, self.left.lock().expect("the script").len())
    }

    pub(crate) fn answer(&self, account: &str, taken: &Taken) -> Answer {
        if taken.path.ends_with("/time") {
            return (200, Vec::new(), json!({ "serverTime": T }));
        }
        // Asked once, as the route is opened: whose account the key opens.
        if taken.path.ends_with("/balance") {
            let balances = json!([{ "accountAlias": account, "asset": "USDT" }]);
            return (200, Vec::new(), balances);
        }
        let mut wrong = self.wrong.lock().expect("the mismatches");
        let Some(next) = self.left.lock().expect("the script").pop_front() else {
            wrong.push(format!("an unexpected {} {}", taken.method, taken.path));
            return (500, Vec::new(), json!({}));
        };
        // A signed query ends with the receive window, the time and the
        // signature, which the step does not state.
        let params = match taken.query.find("recvWindow=") {
            Some(0) => "",
            Some(at) => &taken.query[..at - 1],
            None => taken.query.as_str(),
        };
        let sent = (taken.method.as_str(), taken.path.as_str(), params);
        let due = (
            next.method.as_str(),
            next.path.as_str(),
            next.query.as_str(),
        );
        if sent != due {
            wrong.push(format!("{sent:?} was sent where {due:?} was due"));
        }
        if taken.api_key.is_empty() || !taken.query.contains("&signature=") {
            wrong.push(format!("{} {} went unsigned", taken.method, taken.path));
        }
        (next.status, Vec::new(), next.answer)
    }
}

fn decimal(text: &str) -> Decimal {
    Decimal::from_str_exact(text).expect("a decimal")
}

/// One signal of a scenario, as the webhook route reads it and as the
/// signal service resolves it for the line's profile.
struct Delivered {
    signal: ExternalSignal,
    payload: String,
    resolved: ResolvedSignal,
}

/// The `ordinal`th alert of a scenario: its entry first, then each exit,
/// every one fired later than the one before.
fn delivered(line: &Line, told: &Scenario, kind: &str, ordinal: u32) -> Delivered {
    let side = told.side.as_str();
    let mut body = json!({
        "version": 1,
        "kind": kind,
        "profile": line.identity.id(),
        "source": format!("{kind}-{ordinal}"),
        "ticker": format!("{}.P", told.instrument.symbol),
        "side": side,
        "bar_time": format!("2026-10-20T00:{ordinal:02}:00Z"),
        "fire_time": format!("2026-10-20T00:{ordinal:02}:05Z"),
    });
    if kind == "entry" {
        body["price"] = json!(told.signal.price);
        body["stop"] = json!(told.signal.stop);
    }
    let read = Signal::read(body.to_string().as_bytes()).expect("a signal");
    let signal = external_signal(&read).expect("the model's signal");
    let (intent, policy) = match signal.action {
        SignalAction::Entry {
            expected_price,
            stop,
        } => {
            let entry = EntryIntent {
                profile: line.identity.id().clone(),
                signal: signal.id.clone(),
                signal_time_ms: signal.fire_time_ms,
                key: line.key(),
                side: signal.side,
                expected_price,
                stop,
            };
            (IntentKind::Entry(entry), Some(snapshot(line)))
        }
        SignalAction::Exit => {
            let exit = ExitIntent {
                profile: line.identity.id().clone(),
                signal: signal.id.clone(),
                signal_time_ms: signal.fire_time_ms,
                key: line.key(),
                side: signal.side,
            };
            (IntentKind::Exit(exit), None)
        }
    };
    Delivered {
        payload: read.canonical(),
        resolved: ResolvedSignal {
            intent,
            policy,
            spelling: TickerSpelling::TradingView,
        },
        signal,
    }
}

/// The policy an entry on the line's instrument is admitted under, its
/// capital in the asset the instrument settles in.
fn snapshot(line: &Line) -> PolicySnapshot {
    let instrument = line.instrument();
    serde_json::from_value(json!({
        "format": 1,
        "profile": line.identity.id(),
        "account": line.identity.account_ref(),
        "revision": 4,
        "instrument": instrument,
        "risk_percent": {"value": "1", "source": "Defaults"},
        "stop_percent": {"value": "3", "source": "Defaults"},
        "leverage": {"value": "5", "source": "Defaults"},
        "capital": {"amount": "15000", "asset": instrument.settle},
        "capital_revision": 4,
    }))
    .expect("a policy snapshot")
}

/// One signal of a scenario once it is admitted: its intent as the store
/// holds it, and the operation that carries it out.
struct Carried {
    delivered: Delivered,
    kind: OperationKind,
    leg: OrderLeg,
}

/// What plays the executor for one scenario.
struct Run<'r, S: ExecutionStore + StoreControl> {
    store: &'r S,
    ledger: ExecutionLedger<'r>,
    line: Line,
    route: FuturesRoute,
    fence: Fence,
    told: &'r Scenario,
    carried: BTreeMap<String, Carried>,
}

impl<S: ExecutionStore + StoreControl> Run<'_, S> {
    fn scope(&self) -> ExecutionScope {
        self.line.scope()
    }

    /// The intent of the signal a step calls `name`, as the store holds it.
    fn intent(&self, name: &str) -> Stored<IntentRecord> {
        let signal = &self.carried[name].delivered.signal.id;
        let held = self.store.intent(&self.scope(), signal).expect("a read");
        held.unwrap_or_else(|| panic!("{}: no intent of {name}", self.told.name))
    }

    /// Admits the signal a step calls `name`, the first time it is named.
    fn admit(&mut self, name: &str, kind: &str) {
        if self.carried.contains_key(name) {
            return;
        }
        let ordinal = u32::try_from(self.carried.len()).expect("a few signals");
        let delivered = delivered(&self.line, self.told, kind, ordinal);
        self.ledger
            .admit(
                &self.line.identity,
                &delivered.signal,
                &delivered.payload,
                &Ok(delivered.resolved.clone()),
            )
            .expect("admitted");
        let (kind, leg) = match kind {
            "entry" => (OperationKind::Entry, OrderLeg::Entry),
            _ => (OperationKind::Close, OrderLeg::Close),
        };
        let carried = Carried {
            delivered,
            kind,
            leg,
        };
        self.carried.insert(name.to_string(), carried);
    }

    /// The client order ID of the next attempt of the signal `name`, under
    /// the operation the store numbers for it.
    fn next_id(&self, name: &str, at_ms: i64) -> ClientOrderId {
        let carried = &self.carried[name];
        let signal = &carried.delivered.signal.id;
        let operation = NewOperation {
            scope: self.scope(),
            kind: carried.kind,
            key: Some(OperationKey::of_signal(self.line.identity.id(), signal, 1)),
            instrument: self.line.instrument(),
            signal: Some(signal.clone()),
            cycle: None,
            replacement: None,
        };
        let numbered = self.store.begin_operation(&operation, at_ms);
        let operation = numbered.expect("numbered").record.id();
        let epoch = self.store.store_identity().expect("identity");
        let attempt = self.intent(name).record.intent().attempts().len() + 1;
        let attempt = u16::try_from(attempt).expect("a few attempts");
        self.line
            .client_order_id(epoch.activation_epoch, operation, carried.leg, attempt)
    }

    /// Records the attempt, sends its order by the route and settles what
    /// the answer proves. Answers the stored form of an acknowledgement, or
    /// the kind the order failed with.
    async fn send(&mut self, step: &Step, name: &str) -> Result<Value, String> {
        let entering = step.does == "entry";
        self.admit(name, if entering { "entry" } else { "exit" });
        let id = self.next_id(name, step.at_ms);
        let recorded = self
            .ledger
            .record_attempt(&self.fence, &self.intent(name), &id, None)
            .expect("an attempt recorded before its request");
        let asked = step.quantity.as_deref().expect("the step's quantity");
        let category = self.line.identity.category();
        let quantity = Quantity::for_category(category, decimal(asked)).expect("a quantity");
        let answered = if entering {
            let listed = self.line.listed(self.told.instrument.symbol.as_str());
            let order = EntryOrder::new(listed, self.told.side, quantity, id.clone(), None);
            let order = order.expect("an entry order");
            self.route.entry().submit_entry(&order).await
        } else {
            let instrument = self.line.instrument();
            let order = CloseOrder::new(instrument, self.told.side, quantity, id.clone());
            let order = order.expect("a close order");
            self.route.protection().submit_close(&order).await
        };
        match answered {
            Ok(ack) => Ok(serde_json::to_value(ack).expect("the stored form")),
            Err(error) => {
                let evidence = error.rejection(&id);
                let evidence = match &evidence {
                    Some(refusal) => Evidence::Rejection(refusal),
                    None => Evidence::Unknown,
                };
                self.ledger
                    .settle(&self.fence, &recorded, evidence)
                    .expect("settled");
                Err(error.kind().as_str().to_string())
            }
        }
    }

    /// Asks the venue what became of the latest attempt of `name`, and
    /// sends nothing.
    async fn resume(&self, name: &str) -> &'static str {
        let orders = self.route.orders(Lane::Protective);
        let account = self.route.account(Lane::Protective);
        let resumed = self
            .ledger
            .resume(
                &self.fence,
                &self.intent(name),
                orders.as_ref(),
                account.as_ref(),
            )
            .await
            .expect("resumed");
        match resumed {
            Resumed::Settled(_) => "settled",
            Resumed::Unknown(_) => "unknown",
            Resumed::MayRetry(_) => "may_retry",
        }
    }

    async fn cancel(&self, name: &str) -> Result<Value, String> {
        let intent = self.intent(name);
        let latest = intent.record.intent().attempts().last().cloned();
        let id = latest.expect("an attempt").client_order_id;
        let cancelled = self.route.protection();
        let cancelled = cancelled.cancel_order(&self.line.instrument(), &id).await;
        cancelled
            .map(|()| json!("cancelled"))
            .map_err(|error| error.kind().as_str().to_string())
    }
}

fn scenario_on<B: Backend>(backend: &B, fixture: &Fixture, told: &Scenario) {
    let name = &told.name;
    let store = backend.open();
    store.activate(T).expect("activated");
    let clock = Arc::new(Manual::at(fixture.scenario_ms));
    let script = Arc::new(Script::default());
    block_on(async {
        let venue = {
            let (script, account) = (script.clone(), told.account.clone());
            StandIn::answering(move |taken| script.answer(&account, taken)).await
        };
        let line = line(&format!("binance {}", told.line)).trading(told.instrument.symbol.as_str());
        assert_eq!(line.instrument(), told.instrument, "{name}");
        let gateway =
            FuturesGateway::at_stand_in(VenueName::Binance, Environment::Demo, &venue.url)
                .expect("a gateway")
                .timed_by(clock.clone());
        let credentials = ApiCredentials {
            api_key: "key-sentinel".to_string(),
            secret: "secret-sentinel".to_string(),
        };
        let route = gateway.open(&line.identity, credentials).await;
        let route = route.unwrap_or_else(|error| panic!("{name}: {error}"));
        let lease = line.lease(&store, "executor-a", fixture.scenario_ms);
        let mut run = Run {
            store: &store,
            ledger: ExecutionLedger::new(&store, clock.as_ref()),
            fence: lease.fence(),
            line,
            route,
            told,
            carried: BTreeMap::new(),
        };
        for (number, step) in told.steps.iter().enumerate() {
            let at = format!("{name}, step {number}: {}", step.does);
            clock.set(step.at_ms);
            script.expect(step.asked.clone());
            let intent = step.intent.as_deref().unwrap_or("entry");
            match step.does.as_str() {
                // What its operator does elsewhere is the venue's to know:
                // the answers of the steps after it say so.
                "operator" => {}
                "entry" | "close" => {
                    let outcome = run.send(step, intent).await;
                    let expected = step.outcome.as_ref().expect("the step's outcome");
                    match (outcome, &expected.ok, &expected.error) {
                        (Ok(ack), Some(expected), None) => assert_eq!(&ack, expected, "{at}"),
                        (Err(kind), None, Some(expected)) => assert_eq!(&kind, expected, "{at}"),
                        (outcome, ..) => panic!("{at}: it came to {outcome:?}"),
                    }
                    let latest = run
                        .intent(intent)
                        .record
                        .intent()
                        .attempts()
                        .last()
                        .cloned();
                    let sent = latest.expect("an attempt").client_order_id.to_string();
                    assert_eq!(Some(&sent), step.client_order_id.as_ref(), "{at}");
                }
                "cancel" => {
                    let outcome = run.cancel(intent).await;
                    let expected = step.outcome.as_ref().expect("the step's outcome");
                    assert_eq!(outcome.ok(), expected.ok.clone(), "{at}");
                }
                "resume" => {
                    let resumed = run.resume(intent).await;
                    assert_eq!(Some(resumed), step.resumed.as_deref(), "{at}");
                }
                other => panic!("{at}: no step does {other}"),
            }
            let (wrong, left) = script.faults();
            assert!(wrong.is_empty(), "{at}: {wrong:?}");
            assert_eq!(left, 0, "{at}: requests of the step that were never sent");

            // Where each signal's intent stands, by what the store holds.
            for (signal, stands) in &step.states {
                let held = run.intent(signal);
                let intent = held.record.intent();
                assert_eq!(intent.state().as_str(), stands.state, "{at}: {signal}");
                assert_eq!(intent.attempts().len(), stands.attempts, "{at}: {signal}");
                let latest = intent.attempts().last().expect("an attempt");
                let order = run
                    .store
                    .order(&run.scope(), &latest.client_order_id.to_string())
                    .expect("a read")
                    .expect("the order recorded before its request");
                assert_eq!(
                    order.record.phase().as_str(),
                    stands.order,
                    "{at}: {signal}"
                );
            }
            // What ties a fill to its intent: the operation its order was
            // sent under, the venue's own ID for that order, and the cycle.
            assert_eq!(count(backend, "execution_fills"), step.fills.len(), "{at}");
            let mut orders_filled = Vec::new();
            for trade in &step.fills {
                let trade = quantforge::model::VenueTradeId::new(trade.as_str()).expect("an id");
                let held = run.store.fill(&run.scope(), &told.instrument, &trade);
                let held = held.expect("a read");
                let held = held.unwrap_or_else(|| panic!("{at}: no fill {trade}"));
                let operation = held.operation().expect("the operation of its order");
                assert!(held.cycle().is_some(), "{at}: {trade} belongs to no cycle");
                orders_filled.push((operation, held.fill().venue_order_id.to_string()));
            }
            for signal in step.states.keys() {
                let held = run.intent(signal);
                let operation = held.record.operation();
                let latest = held.record.intent().attempts().last().expect("an attempt");
                let order = run
                    .store
                    .order(&run.scope(), &latest.client_order_id.to_string())
                    .expect("a read")
                    .expect("the order");
                for (of, venue_order_id) in &orders_filled {
                    if Some(*of) == operation {
                        let reported = order.record.venue_order_id();
                        assert_eq!(reported, Some(venue_order_id.as_str()), "{at}: {signal}");
                    }
                }
            }
            // The position's cycle opens with the entry's first fill.
            let opened = matches!(
                step.states["entry"].state.as_str(),
                "partially_filled" | "filled"
            );
            let cycle = run.store.open_cycle(&run.line.key()).expect("a read");
            assert_eq!(cycle.is_some(), opened, "{at}: the position's cycle");
        }
    });
}

fn every_scenario_on<B: Backend>(new: impl Fn() -> Option<B>) {
    let fixture = fixture();
    assert!(fixture.scenarios.len() >= 26, "{}", fixture.scenarios.len());
    for told in &fixture.scenarios {
        let Some(backend) = new() else {
            return;
        };
        scenario_on(&backend, &fixture, told);
    }
}

// The five the story names, on both lines and both sides, and what follows
// an answer that is lost while Binance does not know the order yet, an
// entry Binance ends unfilled, and one it ends partly filled: each carried
// through the ledger on a store of its own.
#[test]
fn every_scenario_is_carried_through_the_ledger_on_sqlite() {
    every_scenario_on(|| Some(crate::support::Sqlite::new()));
}

#[cfg(feature = "postgres")]
#[test]
fn every_scenario_is_carried_through_the_ledger_on_postgres() {
    every_scenario_on(crate::support::postgres::Postgres::new);
}
