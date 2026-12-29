//! One position's life on Binance's futures, followed on its account's
//! stream and read back into the store on each backend: the scenarios an
//! independent model wrote (`spikes/futures-contract/recovery_cases.py`),
//! on both lines and both sides. The venue is played on this machine: it
//! answers what each step says it is asked, and pushes the frames each step
//! says its stream brings. The stream and every read go through a
//! profile's own route, and the store is asked after every step what it
//! holds of the cycle, and whether its entries may go.
//!
//! What plays the executor and the protector here does the least they do:
//! an entry's, a close's and a stop's order are in the store with the
//! fills their executor settled, as each step says. Everything else the
//! store comes to hold is what [`ExecutionLedger::read_back`] and
//! [`ExecutionLedger::account`] recorded.
//!
//! Beside them, what a cycle made, held to the model's accounting cases.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use quantforge::automation::{
    Coverage, Difference, ExecutionLedger, LedgerError, PositionReaders, Prompt, Readiness,
    Reconciled, prompt_of,
};
use quantforge::exchange::{ApiCredentials, FuturesGateway, FuturesRoute, Lane};
use quantforge::model::execution::{
    Change, Commit, CycleRecord, Fence, FillRecord, NewOperation, OperationKind, OrderEvidence,
    Record,
};
use quantforge::model::futures::{
    CoverageGap, CoveredStop, CycleAccounting, Exposure, FuturesFill, FuturesOrder, HistoryRead,
    LedgerEntry, Liquidation, LiquidationGap, MarginMode, OrderLeg, PoolScope, PositionCycle,
    PositionCycleId, PositionSnapshot, RecordedStop, SignalId, StopOrder, StopRef,
};
use quantforge::model::{
    Asset, Environment, InstrumentId, Leverage, OperationId, PositionSide, Price, Quantity,
    Venue as VenueName,
};
use quantforge::ports::Clock;
use quantforge::ports::futures::PrivateEventConnector;
use quantforge::{ExecutionStore, StoreControl};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::timeout;

use crate::account_venue::{AccountVenue, Asked, BOUND};
use crate::fixtures::{Line, fenced, line};
use crate::support::{Backend, Manual, T, block_on, on_each_backend};

/// The cases and scenarios `recovery_cases.py` writes.
const CASES: &str = include_str!("../fixtures/binance_futures_recovery_cases.json");

#[derive(Deserialize)]
struct Fixture {
    format: u32,
    accounting_cases: Vec<Accounted>,
    scenarios: Vec<Scenario>,
}

/// One cycle's fills and ledger entries, and what it made.
#[derive(Deserialize)]
struct Accounted {
    name: String,
    instrument: InstrumentId,
    side: PositionSide,
    fills: Vec<FuturesFill>,
    ledger: Vec<LedgerEntry>,
    closed: bool,
    read: Option<HistoryRead>,
    settle_ms: i64,
    expected: Value,
}

#[derive(Deserialize)]
struct Scenario {
    name: String,
    line: String,
    side: PositionSide,
    account: String,
    instrument: InstrumentId,
    seed: Seed,
    steps: Vec<Step>,
}

/// What the executor and the protector left in the store before the
/// scenario's first step.
#[derive(Deserialize)]
struct Seed {
    opened_at_ms: i64,
    entry: Sent,
    stop: Option<Placed>,
}

/// An order its executor recorded, sent and settled.
#[derive(Deserialize)]
struct Sent {
    client_order_id: String,
    signal: Option<String>,
    recorded_at_ms: i64,
    order: FuturesOrder,
    fills: Vec<FuturesFill>,
}

/// The stop its protector placed and read back with the position.
#[derive(Deserialize)]
struct Placed {
    client_order_id: String,
    recorded_at_ms: i64,
    stop: StopOrder,
    recorded: RecordedStop,
    held: Held,
}

#[derive(Deserialize)]
struct Held {
    side: PositionSide,
    size: Quantity,
    entry_price: Price,
}

#[derive(Deserialize)]
struct Step {
    #[serde(rename = "do")]
    does: String,
    at_ms: i64,
    #[serde(default)]
    asked: VecDeque<Asked>,
    connection: Option<String>,
    #[serde(default)]
    frames: Vec<String>,
    #[serde(default)]
    events: Vec<Told>,
    exit: Option<Sent>,
    outcome: Option<Outcome>,
    holds: Holds,
    ready: Value,
}

/// One event a step's stream hands on, and what it asks for.
#[derive(Deserialize)]
struct Told {
    event: Value,
    prompt: Value,
}

#[derive(Debug, Deserialize)]
struct Outcome {
    ok: Option<Value>,
    error: Option<String>,
}

/// What the store holds after a step.
#[derive(Deserialize)]
struct Holds {
    cycle: Value,
    orders: BTreeMap<String, Value>,
    fills: Vec<Value>,
    ledger: Vec<Value>,
}

fn fixture() -> Fixture {
    let fixture: Fixture = serde_json::from_str(CASES).expect("the cases");
    assert_eq!(fixture.format, 1, "a format this test reads");
    fixture
}

fn stored<T: serde::Serialize>(value: T) -> Value {
    serde_json::to_value(value).expect("the stored form")
}

fn gap_name(gap: CoverageGap) -> &'static str {
    match gap {
        CoverageGap::OtherInstrument => "other_instrument",
        CoverageGap::Flat => "flat",
        CoverageGap::WrongSide => "wrong_side",
        CoverageGap::NotActive => "not_active",
        CoverageGap::TooSmall => "too_small",
        CoverageGap::BasisUnreported => "basis_unreported",
        CoverageGap::NotAsRecorded => "not_as_recorded",
    }
}

/// What a reading back came to, as the model writes one.
fn told(reconciled: &Reconciled) -> Value {
    let coverage = reconciled.coverage.map(|coverage| match coverage {
        Coverage::Ours => "ours",
        Coverage::Operators => "operators",
        Coverage::Gap(None) => "none",
        Coverage::Gap(Some(gap)) => gap_name(gap),
    });
    let names = |differences: &[Difference]| -> Vec<&'static str> {
        differences
            .iter()
            .map(|difference| difference.as_str())
            .collect()
    };
    json!({
        "held": reconciled.held.map(|held| json!({ "side": held.side, "size": held.size })),
        "coverage": coverage,
        "closed": reconciled.closed,
        "differences": names(&reconciled.differences),
        "recorded": {
            "orders": reconciled.recorded.orders,
            "fills": reconciled.recorded.fills,
            "ledger": reconciled.recorded.ledger,
        },
        "unowned_orders": reconciled.unowned_orders,
        "unowned_stops": reconciled.unowned_stops,
        "accounting": reconciled.accounting.as_ref().map(accounting),
        "in_step": reconciled.in_step(),
    })
}

fn accounting(found: &quantforge::automation::Accounting) -> Value {
    let gaps: Vec<&str> = found.gaps.iter().map(|gap| gap.as_str()).collect();
    json!({ "status": found.status, "gaps": gaps })
}

/// What an event asks for, as the model writes it.
fn prompt(found: Option<Prompt>) -> Value {
    match found {
        None => Value::Null,
        Some(Prompt::Account) => json!("Account"),
        Some(Prompt::Settings) => json!("Settings"),
        Some(Prompt::Positions(instruments)) => json!({ "Positions": instruments }),
    }
}

fn credentials() -> ApiCredentials {
    ApiCredentials {
        api_key: "key-sentinel".to_string(),
        secret: "secret-sentinel".to_string(),
    }
}

/// What follows one position for one scenario: the process that runs, and
/// the store it writes.
struct Run<'r, S: ExecutionStore + StoreControl> {
    store: &'r S,
    line: Line,
    venue: &'r AccountVenue,
    clock: Arc<Manual>,
    told: &'r Scenario,
    fence: Fence,
    cycle: PositionCycleId,
    /// The route and the stream of the process that runs, while one does.
    running: Option<(FuturesRoute, Arc<dyn PrivateEventConnector>)>,
    readiness: Readiness,
}

impl<S: ExecutionStore + StoreControl> Run<'_, S> {
    fn apply(&self, changes: Vec<Change>) {
        let mut unit = fenced(&self.fence, self.clock.now_ms());
        unit.changes = changes;
        let applied = self.store.commit(&unit).expect("a commit");
        assert_eq!(applied, Commit::Applied, "{}", self.told.name);
    }

    /// Numbers an operation of `kind` on the position, for `signal` where
    /// one asked for it.
    fn numbered(&self, kind: OperationKind, signal: Option<&str>, at_ms: i64) -> OperationId {
        let operation = NewOperation {
            scope: self.line.scope(),
            kind,
            key: None,
            instrument: self.line.instrument(),
            signal: signal.map(|id| SignalId::new(id).expect("a signal id")),
            cycle: (kind != OperationKind::Entry).then_some(self.cycle),
            replacement: None,
        };
        let numbered = self.store.begin_operation(&operation, at_ms);
        numbered.expect("numbered").record.id()
    }

    /// An order as its executor leaves it: recorded before it was sent,
    /// and settled with what the venue reported of it and its fills.
    fn settled(&self, operation: OperationId, leg: OrderLeg, sent: &Sent) -> Vec<Change> {
        let epoch = self.store.store_identity().expect("identity");
        let id = self
            .line
            .client_order_id(epoch.activation_epoch, operation, leg, 1);
        assert_eq!(id.to_string(), sent.client_order_id, "{}", self.told.name);
        let order = self.line.order(operation, &id, sent.recorded_at_ms);
        let evidence = OrderEvidence::Futures(Box::new(sent.order.clone()));
        let order = order.reported(evidence).expect("reported");
        let mut changes = vec![Change::new(Record::Order(order))];
        for fill in &sent.fills {
            let fill = FillRecord::new(
                self.line.scope(),
                fill.clone(),
                Some(operation),
                Some(self.cycle),
            );
            changes.push(Change::new(Record::Fill(fill.expect("a fill record"))));
        }
        changes
    }

    /// The entry its executor settled, the cycle its first fill opened,
    /// and the stop its protector placed and read back.
    fn seed(&self, entry: OperationId) {
        let seed = &self.told.seed;
        let mut changes = self.settled(entry, OrderLeg::Entry, &seed.entry);
        let mut cycle = PositionCycle::open(
            self.cycle,
            self.line.key(),
            self.line.identity.id().clone(),
            self.told.side,
            entry,
            seed.opened_at_ms,
        );
        let held = self.store.operation(entry).expect("read").expect("held");
        let bound = held.record.in_cycle(self.cycle).expect("bound");
        changes.push(Change::replace(Record::Operation(bound), held.revision));
        if let Some(placed) = &seed.stop {
            let operation = self.numbered(OperationKind::Stop, None, placed.recorded_at_ms);
            let epoch = self.store.store_identity().expect("identity");
            let id =
                self.line
                    .client_order_id(epoch.activation_epoch, operation, OrderLeg::Stop, 1);
            assert_eq!(id.to_string(), placed.client_order_id, "{}", self.told.name);
            let StopRef::Algo { algo_id, .. } = &placed.stop.stop else {
                panic!("binance holds a stop as an algo order");
            };
            let order = self.line.order(operation, &id, placed.recorded_at_ms);
            let order = order.acknowledged(algo_id.as_str()).expect("acknowledged");
            let evidence = OrderEvidence::Stop(Box::new(placed.stop.clone()));
            let order = order.reported(evidence).expect("reported");
            changes.push(Change::new(Record::Order(order)));
            let snapshot = PositionSnapshot {
                instrument: self.line.instrument(),
                exposure: Some(Exposure {
                    side: placed.held.side,
                    size: placed.held.size,
                    entry_price: placed.held.entry_price,
                }),
                notional: None,
                leverage: Leverage::new(Decimal::from(5)).expect("a leverage"),
                margin_mode: MarginMode::Cross,
                mark_price: None,
                liquidation: Liquidation::Unavailable(LiquidationGap::ReportedZero),
                unrealized_pnl: None,
                margin: None,
                observed_at_ms: placed.recorded_at_ms,
            };
            cycle.record_stop(placed.recorded);
            let covered = CoveredStop::ours(&placed.stop, &snapshot, &placed.recorded);
            cycle
                .verified(&covered.expect("a covering stop"))
                .expect("protected");
        }
        let cycle = CycleRecord::new(cycle).expect("a cycle record");
        changes.push(Change::new(Record::Cycle(cycle)));
        self.apply(changes);
    }

    /// A process starts: it opens the profile's route, and follows the
    /// account's stream. Its gateway is its own, as nothing a process read
    /// is another's to be answered with.
    async fn start(&mut self) {
        self.readiness = Readiness::new();
        let gateway =
            FuturesGateway::at_stand_in(VenueName::Binance, Environment::Demo, &self.venue.url)
                .expect("a gateway")
                .timed_by(self.clock.clone());
        let route = gateway.open(&self.line.identity, credentials()).await;
        let route = route.unwrap_or_else(|error| panic!("{}: {error}", self.told.name));
        let events = route.events(Lane::Monitoring);
        self.running = Some((route, events));
    }

    /// Hands on every event the step says its stream brings, each held to
    /// what the step says it is and asks for.
    async fn hear(&mut self, step: &Step, at: &str) {
        let (_, events) = self.running.as_ref().expect("a process that runs");
        for (number, expected) in step.events.iter().enumerate() {
            let event = timeout(BOUND, events.next_event()).await;
            let event = event
                .unwrap_or_else(|_| panic!("{at}: event {number} never came"))
                .unwrap_or_else(|error| panic!("{at}: event {number}: {error}"));
            assert_eq!(stored(&event.kind), expected.event, "{at}: event {number}");
            assert_eq!(
                prompt(prompt_of(&event.kind)),
                expected.prompt,
                "{at}: what event {number} asks for"
            );
            assert_eq!(
                event.meta.received_at_ms, step.at_ms,
                "{at}: event {number}"
            );
            self.readiness.told(&event);
        }
    }

    fn readers(&self) -> (FuturesRoute, PositionCycleId) {
        let (route, _) = self.running.as_ref().expect("a process that runs");
        (route.clone(), self.cycle)
    }

    /// What a step's reading came to, as the model writes it.
    async fn read(&mut self, step: &Step) -> Result<Value, LedgerError> {
        let ledger = ExecutionLedger::new(self.store, self.clock.as_ref());
        let (route, cycle) = self.readers();
        // Reconciling an account is the protective lane's, whose answers
        // are Binance's own, now: a monitoring read may be an answer
        // another was given a moment ago.
        let (account, orders) = (
            route.account(Lane::Protective),
            route.orders(Lane::Protective),
        );
        let protection = route.protection();
        if step.does == "account" {
            let made = ledger.account(&self.fence, cycle, orders.as_ref()).await?;
            return Ok(json!({
                "recorded": made.recorded,
                "accounting": accounting(&made.accounting),
            }));
        }
        let venue = PositionReaders {
            account: account.as_ref(),
            orders: orders.as_ref(),
            protection: protection.as_ref(),
        };
        let scope = self.line.scope();
        let read = ledger.read_back(&self.fence, &scope, venue).await?;
        assert_eq!(read.read_at_ms, step.at_ms, "{}", self.told.name);
        self.readiness.reconciled(&self.line.instrument(), &read);
        Ok(told(&read))
    }

    /// What the store holds of the cycle, as the model writes it.
    fn holds(&self, step: &Step, at: &str) {
        let scope = self.line.scope();
        let held = self.store.cycle(self.cycle).expect("read").expect("held");
        let cycle = held.record.cycle();
        let found = json!({
            "protection": cycle.protection(),
            "close_reason": cycle.close_reason(),
            "closed_at_ms": cycle.closed_at_ms(),
            "pnl": cycle.pnl(),
        });
        assert_eq!(found, step.holds.cycle, "{at}: the cycle");
        for (client_id, expected) in &step.holds.orders {
            let order = self.store.order(&scope, client_id).expect("read");
            let order = order.unwrap_or_else(|| panic!("{at}: no order {client_id}"));
            let (status, became) = match order.record.evidence() {
                Some(OrderEvidence::Futures(order)) => (stored(order.status), Value::Null),
                Some(OrderEvidence::Stop(stop)) => {
                    (stored(stop.status), stored(&stop.triggered_order))
                }
                _ => (Value::Null, Value::Null),
            };
            let found = json!({
                "operation": order.record.operation().get(),
                "status": status,
                "triggered_order": became,
            });
            assert_eq!(&found, expected, "{at}: the order {client_id}");
        }
        let fills = self.store.fills(self.cycle).expect("read");
        let fills: Vec<Value> = fills
            .iter()
            .map(|fill| {
                json!({
                    "trade_id": fill.trade_id(),
                    "operation": fill.operation().map(OperationId::get),
                    "origin": fill.fill().origin,
                })
            })
            .collect();
        assert_eq!(fills, step.holds.fills, "{at}: the fills");
        let ledger = self.store.ledger_entries(self.cycle).expect("read");
        let ledger: Vec<Value> = ledger
            .iter()
            .map(|entry| json!({ "kind": entry.kind().as_str(), "id": entry.id() }))
            .collect();
        assert_eq!(ledger, step.holds.ledger, "{at}: the ledger");
        let ready = match self.readiness.hold(&self.line.instrument()) {
            None => json!(true),
            Some(hold) => json!(hold.as_str()),
        };
        assert_eq!(ready, step.ready, "{at}: whether entries may go");
    }
}

fn scenario_on<B: Backend>(backend: &B, told: &Scenario) {
    let name = &told.name;
    let store = backend.open();
    store.activate(T).expect("activated");
    let seed = &told.seed;
    let clock = Arc::new(Manual::at(seed.entry.recorded_at_ms));
    block_on(async {
        let venue = AccountVenue::start(&told.account, T).await;
        let line = line(&format!("binance {}", told.line)).trading(told.instrument.symbol.as_str());
        assert_eq!(line.instrument(), told.instrument, "{name}");
        let lease = line.lease(&store, "monitor-a", seed.entry.recorded_at_ms);
        let mut run = Run {
            store: &store,
            fence: lease.fence(),
            line,
            venue: &venue,
            clock: clock.clone(),
            told,
            // A cycle takes the number of the operation that opened it,
            // and the entry is the store's first.
            cycle: PositionCycleId::new(1).expect("a cycle id"),
            running: None,
            readiness: Readiness::new(),
        };
        let entry = run.numbered(
            OperationKind::Entry,
            seed.entry.signal.as_deref(),
            seed.entry.recorded_at_ms,
        );
        assert_eq!(entry.get(), run.cycle.get(), "{name}");
        run.seed(entry);
        for (number, step) in told.steps.iter().enumerate() {
            let at = format!("{name}, step {number}: {}", step.does);
            clock.set(step.at_ms);
            venue.expect(step.asked.clone());
            let came = match step.does.as_str() {
                "start" | "restart" => {
                    run.start().await;
                    run.hear(step, &at).await;
                    None
                }
                "halt" => {
                    // A process that stops takes its stream with it, and
                    // one that starts knows nothing of what was ready.
                    run.running = None;
                    run.readiness = Readiness::new();
                    None
                }
                // What happens while no connection is up comes on none.
                "unseen" => None,
                "lose" => {
                    venue.close();
                    run.hear(step, &at).await;
                    None
                }
                "restore" => {
                    run.hear(step, &at).await;
                    None
                }
                "tell" | "exit" => {
                    if let Some(sent) = &step.exit {
                        let operation = run.numbered(
                            OperationKind::Close,
                            sent.signal.as_deref(),
                            sent.recorded_at_ms,
                        );
                        run.apply(run.settled(operation, OrderLeg::Close, sent));
                    }
                    for frame in &step.frames {
                        venue.push(frame);
                    }
                    run.hear(step, &at).await;
                    None
                }
                "reconcile" | "account" => Some(run.read(step).await),
                other => panic!("{at}: no step does {other}"),
            };
            let (wrong, left) = venue.faults();
            assert!(wrong.is_empty(), "{at}: {wrong:?}");
            assert_eq!(left, 0, "{at}: requests of the step that were never sent");
            if let Some(path) = &step.connection {
                assert_eq!(venue.opened().last(), Some(path), "{at}: the stream");
            }
            match (came, &step.outcome) {
                (None, None) => {}
                (Some(Ok(found)), Some(expected)) => {
                    assert_eq!(Some(&found), expected.ok.as_ref(), "{at}");
                }
                (Some(Err(LedgerError::Exchange(error))), Some(expected)) => {
                    let kind = error.kind().as_str().to_string();
                    assert_eq!(Some(&kind), expected.error.as_ref(), "{at}: {error}");
                }
                (Some(Err(error)), _) => panic!("{at}: {error}"),
                (came, expected) => panic!("{at}: it came to {came:?}, not {expected:?}"),
            }
            run.holds(step, &at);
        }
    });
}

fn every_scenario_on<B: Backend>(new: impl Fn() -> Option<B>) {
    let fixture = fixture();
    assert!(fixture.scenarios.len() >= 39, "{}", fixture.scenarios.len());
    for told in &fixture.scenarios {
        let Some(backend) = new() else {
            return;
        };
        scenario_on(&backend, told);
    }
}

// Funding across a restart and a stop that triggers while nothing runs, on
// every line and side; and on one side of each line: events that come
// twice and out of order, events that never came, a snapshot older than the
// trades, a position changed and closed by hand, a stop Binance refuses and
// one that triggers and trades nothing, a position added to ahead of its
// snapshot, a stop's report older than the store's own, a stop listed
// after it ended, a stop its operator moved, a liquidation and a
// deleveraging, readings cut short where Binance does not answer, and the
// protector's own close. Then a position sold through flat, one closed and
// opened again by hand, and one older than Binance keeps.
#[test]
fn every_recovery_scenario_is_read_back_into_the_store_on_sqlite() {
    every_scenario_on(|| Some(crate::support::Sqlite::new()));
}

#[cfg(feature = "postgres")]
#[test]
fn every_recovery_scenario_is_read_back_into_the_store_on_postgres() {
    every_scenario_on(crate::support::postgres::Postgres::new);
}

// An entry whose order was recorded and not settled is its executor's: its
// fills are recorded as the intent is settled, by `resume` after a restart.
// Until then the position is not read back, and nothing is asked.
fn a_position_whose_intent_is_unsettled_is_not_read_back<B: Backend>(backend: &B) {
    let store = backend.open();
    store.activate(T).expect("activated");
    let clock = Arc::new(Manual::at(T + 6_000));
    let line = line("binance linear");
    block_on(async {
        let venue = AccountVenue::start("9001234", T).await;
        let gateway =
            FuturesGateway::at_stand_in(VenueName::Binance, Environment::Demo, &venue.url)
                .expect("a gateway")
                .timed_by(clock.clone());
        let route = gateway.open(&line.identity, credentials()).await;
        let route = route.expect("a route");
        let ledger = ExecutionLedger::new(&store, clock.as_ref());
        let entry = crate::orders::started(&store, &ledger, &line, "entry", "trend", 0);
        let lease = line.lease(&store, "executor-a", T + 7_000);
        let usdt = PoolScope::Asset(Asset::new("USDT").expect("an asset"));
        let pool = store.pool(line.identity.account_ref(), &usdt);
        let held = line.reservation(entry.operation, "205.18548", T + 8_000);
        let revision = pool.expect("the pool").revision;
        ledger
            .record_attempt(
                &lease.fence(),
                &entry.intent,
                &entry.id,
                Some((held, revision)),
            )
            .expect("recorded");
        let (account, orders) = (
            route.account(Lane::Protective),
            route.orders(Lane::Protective),
        );
        let protection = route.protection();
        let readers = PositionReaders {
            account: account.as_ref(),
            orders: orders.as_ref(),
            protection: protection.as_ref(),
        };
        clock.set(T + 9_000);
        let read = ledger
            .read_back(&lease.fence(), &line.scope(), readers)
            .await;
        let read = read.expect("an answer");
        assert_eq!(read.differences, [Difference::UnsettledIntent]);
        assert!(!read.in_step());
        assert_eq!(
            (read.cycle, read.held, read.read_at_ms),
            (None, None, T + 9_000)
        );
        let (wrong, left) = venue.faults();
        assert!(wrong.is_empty() && left == 0, "nothing is asked: {wrong:?}");
        // Another profile's scope is not this position's to read by.
        let other = crate::fixtures::line("binance inverse");
        let refused = ledger
            .read_back(&lease.fence(), &other.scope(), readers)
            .await;
        let refused = refused.expect_err("a scope of another line");
        assert!(
            refused
                .to_string()
                .contains("the scope is not of the position that is read"),
            "{refused}"
        );
    });
}

on_each_backend!(a_position_whose_intent_is_unsettled_is_not_read_back);

#[test]
fn what_a_cycle_made_is_what_the_accounting_cases_say() {
    let fixture = fixture();
    assert!(fixture.accounting_cases.len() >= 31, "the cases");
    for case in &fixture.accounting_cases {
        let name = &case.name;
        let made = CycleAccounting::derive(
            &case.instrument,
            case.side,
            &case.fills,
            &case.ledger,
            case.closed,
            case.read.as_ref(),
            case.settle_ms,
        )
        .unwrap_or_else(|error| panic!("{name}: {error}"));
        let gaps: Vec<&str> = made.gaps.iter().map(|gap| gap.as_str()).collect();
        let found = json!({
            "pnl": made.pnl,
            "gaps": gaps,
            "trades": made.trades,
            "closing_trade": made.closing_trade,
            "held": made.held.map(|held| held.to_string()),
            "adjustments": made.adjustments,
        });
        assert_eq!(found, case.expected, "{name}");
    }
}
