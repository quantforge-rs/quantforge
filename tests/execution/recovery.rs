//! One position's life on Binance's futures, followed on its account's
//! stream and read back into the store on each backend: the scenarios an
//! independent model wrote (`spikes/futures-contract/recovery_cases.py`),
//! on both lines and both sides. The venue is played on this machine: it
//! answers what each step says it is asked, and pushes the frames each step
//! says its stream brings. The stream and every read go through a
//! profile's own route, and the store is asked after every step what it
//! holds of the cycle, and whether its entries may go.
//!
//! The process that runs is the profile's [`Monitor`], built from the
//! ports of the profile's own route: it hears each event, reads the
//! position back where a step says so, and says whether entries may go.
//!
//! What plays the executor and the protector here does the least they do:
//! an entry's, a close's and a stop's order are in the store with the
//! fills their executor settled, as each step says, each written under a
//! lease of its own. Everything else the store comes to hold is what the
//! monitor's readings recorded, and what they told the outbox is held to
//! what the store then holds.
//!
//! Beside them, what a cycle made, held to the model's accounting cases.
//!
//! The tests that carry every scenario whole are in `lives`; the futures
//! conformance gate (`tests/futures_gate/`) carries the ones its plan names
//! for a cell by the same harness.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use async_trait::async_trait;
use quantforge::automation::{
    Coverage, Difference, Hold, LedgerError, Monitor, MonitorError, MonitorPorts, Prompt,
    Reconciled, prompt_of,
};
use quantforge::exchange::{ApiCredentials, FuturesGateway, Lane};
use quantforge::model::execution::{
    Change, Commit, CycleRecord, EventKind, FillRecord, LeaseHolder, NewOperation, OperationKind,
    OrderEvidence, Record,
};
use quantforge::model::futures::{
    AccountingStatus, CoverageGap, CoveredStop, CycleAccounting, CycleFills, Exposure, FuturesFill,
    FuturesOrder, HistoryRead, LedgerEntry, Liquidation, LiquidationGap, MarginMode, OrderLeg,
    OrderOrigin, PositionCycle, PositionCycleId, PositionSnapshot, PrivateEvent, ProtectionState,
    RecordedStop, SignalId, StopOrder, StopRef, StreamHealth,
};
use quantforge::model::{
    Environment, ExchangeId, InstrumentId, Leverage, OperationId, PositionSide, Price, Quantity,
    Venue as VenueName,
};
use quantforge::ports::futures::{FuturesCapabilities, FuturesConnector, PrivateEventConnector};
use quantforge::ports::{Clock, ExchangeError};
use quantforge::{ExecutionStore, StoreControl};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::timeout;

use crate::account_venue::{AccountVenue, Asked, BOUND};
use crate::fixtures::{Line, fenced, line};
use crate::support::{Backend, Manual, T, block_on};

/// The cases and scenarios `recovery_cases.py` writes.
const CASES: &str = include_str!("../fixtures/binance_futures_recovery_cases.json");

#[derive(Deserialize)]
pub(crate) struct Fixture {
    format: u32,
    pub(crate) accounting_cases: Vec<Accounted>,
    pub(crate) scenarios: Vec<Scenario>,
}

/// One cycle's fills and ledger entries, and what it made.
#[derive(Deserialize)]
pub(crate) struct Accounted {
    pub(crate) name: String,
    instrument: InstrumentId,
    side: PositionSide,
    fills: Vec<FuturesFill>,
    ledger: Vec<LedgerEntry>,
    closed: bool,
    read: Option<HistoryRead>,
    settle_ms: i64,
    pub(crate) expected: Value,
}

#[derive(Deserialize)]
pub(crate) struct Scenario {
    pub(crate) name: String,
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

pub(crate) fn fixture() -> Fixture {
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

pub(crate) fn credentials() -> ApiCredentials {
    ApiCredentials {
        api_key: "key-sentinel".to_string(),
        secret: "secret-sentinel".to_string(),
    }
}

/// A route's stream, with its health as of the step's own time. A
/// scenario's clock is set from step to step, hours at once, while the
/// stream keeps its key and counts its silence by the machine's: read
/// against the scenario's clock, its health would call every such step a
/// stream gone quiet. What a quiet stream does to entries is the monitor's
/// own tests' (`monitor`).
struct Steady {
    events: Arc<dyn PrivateEventConnector>,
    clock: Arc<Manual>,
}

impl FuturesConnector for Steady {
    fn exchange_id(&self) -> ExchangeId {
        self.events.exchange_id()
    }

    fn environment(&self) -> Environment {
        self.events.environment()
    }

    fn capabilities(&self) -> FuturesCapabilities {
        self.events.capabilities()
    }
}

#[async_trait]
impl PrivateEventConnector for Steady {
    async fn next_event(&self) -> Result<PrivateEvent, ExchangeError> {
        self.events.next_event().await
    }

    fn health(&self) -> StreamHealth {
        StreamHealth {
            last_frame_ms: Some(self.clock.now_ms()),
            subscription_until_ms: None,
            ..self.events.health()
        }
    }
}

/// What follows one position for one scenario: the process that runs, and
/// the store it writes.
struct Run<'r, S: ExecutionStore + StoreControl> {
    store: &'r S,
    line: Line,
    venue: &'r AccountVenue,
    clock: &'r Arc<Manual>,
    told: &'r Scenario,
    cycle: PositionCycleId,
    /// The monitor of the process that runs, while one does.
    running: Option<Monitor<'r>>,
    /// How often a reading moved the held cycle's protection.
    protection_moved: usize,
}

impl<'r, S: ExecutionStore + StoreControl> Run<'r, S> {
    /// What the executor and the protector write, under a lease of their
    /// own that they give back: the monitor takes the position's lease
    /// for each of its readings.
    fn apply(&self, changes: Vec<Change>) {
        let now_ms = self.clock.now_ms();
        let lease = self.line.lease(self.store, "executor-a", now_ms);
        let mut unit = fenced(&lease.fence(), now_ms);
        unit.changes = changes;
        let applied = self.store.commit(&unit).expect("a commit");
        assert_eq!(applied, Commit::Applied, "{}", self.told.name);
        let released = self.store.release_lease(&lease.fence());
        assert!(released.expect("released"), "{}", self.told.name);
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

    /// A process starts: it opens the profile's route, and its monitor
    /// follows the account's stream through that route's own ports. Its
    /// gateway is its own, as nothing a process read is another's to be
    /// answered with.
    async fn start(&mut self) {
        let gateway =
            FuturesGateway::at_stand_in(VenueName::Binance, Environment::Demo, &self.venue.url)
                .expect("a gateway")
                .timed_by(self.clock.clone());
        let route = gateway.open(&self.line.identity, credentials()).await;
        let route = route.unwrap_or_else(|error| panic!("{}: {error}", self.told.name));
        // Reconciling an account is the protective lane's, whose answers
        // are Binance's own, now: a monitoring read may be an answer
        // another was given a moment ago.
        let ports = MonitorPorts {
            events: Arc::new(Steady {
                events: route.events(Lane::Monitoring),
                clock: self.clock.clone(),
            }),
            account: route.account(Lane::Protective),
            orders: route.orders(Lane::Protective),
            protection: route.protection(),
        };
        let store: &'r dyn ExecutionStore = self.store;
        let clock: &'r dyn Clock = self.clock.as_ref();
        let holder = LeaseHolder::new("monitor-a").expect("a holder");
        let monitor = Monitor::new(store, clock, self.line.identity.clone(), holder, ports);
        let monitor = monitor.unwrap_or_else(|error| panic!("{}: {error}", self.told.name));
        self.running = Some(monitor);
    }

    /// Hands on every event the step says its stream brings, each held to
    /// what the step says it is and asks for.
    async fn hear(&mut self, step: &Step, at: &str) {
        let monitor = self.running.as_ref().expect("a process that runs");
        for (number, expected) in step.events.iter().enumerate() {
            let event = timeout(BOUND, monitor.listen()).await;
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
        }
    }

    /// What a step's reading came to, as the model writes it.
    async fn read(&mut self, step: &Step) -> Result<Value, MonitorError> {
        let monitor = self.running.as_ref().expect("a process that runs");
        if step.does == "account" {
            let made = monitor.settle(self.cycle).await?;
            return Ok(json!({
                "recorded": made.recorded,
                "accounting": accounting(&made.accounting),
            }));
        }
        let before = self.store.cycle(self.cycle).expect("read").expect("held");
        let read = monitor.read(&self.line.instrument()).await?;
        assert_eq!(read.read_at_ms, step.at_ms, "{}", self.told.name);
        let after = self.store.cycle(self.cycle).expect("read").expect("held");
        let (before, after) = (
            before.record.cycle().protection(),
            after.record.cycle().protection(),
        );
        if before != after && after != ProtectionState::Closed {
            self.protection_moved += 1;
        }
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
        // A process that does not run follows no stream.
        let hold = match &self.running {
            Some(monitor) => monitor.hold(&self.line.instrument()),
            None => Some(Hold::StreamDown),
        };
        let ready = match hold {
            None => json!(true),
            Some(hold) => json!(hold.as_str()),
        };
        assert_eq!(ready, step.ready, "{at}: whether entries may go");
    }

    /// What the readings told the outbox, held to what the store holds of
    /// the cycle: a close told once with its reason, a final figure told
    /// once, a fill by hand that the cycle keeps told with its trade, and
    /// each move of a held cycle's protection.
    fn tells(&self) {
        let name = &self.told.name;
        let events = self.store.pending_events(10_000).expect("the events");
        let of = |kind: EventKind| -> Vec<_> {
            let of_kind = events.iter().filter(|event| event.record.kind() == kind);
            of_kind.map(|event| &event.record).collect()
        };
        let held = self.store.cycle(self.cycle).expect("read").expect("held");
        let cycle = held.record.cycle();
        let closed = of(EventKind::CycleClosed);
        match cycle.close_reason() {
            None => assert!(closed.is_empty(), "{name}: {closed:?}"),
            Some(reason) => {
                let [event] = closed.as_slice() else {
                    panic!("{name}: a close is told once: {closed:?}");
                };
                assert_eq!(event.cycle(), Some(self.cycle), "{name}");
                let told = event.facts().get("reason").map(String::as_str);
                assert_eq!(told, Some(reason.as_str()), "{name}");
            }
        }
        let is_final = cycle
            .pnl()
            .is_some_and(|pnl| pnl.status() == AccountingStatus::Final);
        let settled = of(EventKind::AccountingFinal);
        assert_eq!(settled.len(), usize::from(is_final), "{name}: {settled:?}");
        if let (Some(pnl), [event]) = (cycle.pnl(), settled.as_slice()) {
            let net = pnl.net().map(|net| net.amount.amount().to_string());
            assert_eq!(event.facts().get("net"), net.as_ref(), "{name}");
        }
        // A fill of no order of the store's, unless it took the last of
        // the position: that one closes the cycle, and is told as its
        // close.
        let records = self.store.fills(self.cycle).expect("read");
        let fills: Vec<FuturesFill> = records.iter().map(|held| held.fill().clone()).collect();
        let walked = CycleFills::walk(cycle.side(), &fills).expect("the cycle's fills");
        let last = walked.last.map(|fill| &fill.trade_id);
        let mut by_hand: Vec<&str> = records
            .iter()
            .filter(|held| {
                let fill = held.fill();
                held.operation().is_none()
                    && fill.origin == OrderOrigin::Client
                    && Some(&fill.trade_id) != last
            })
            .map(|held| held.fill().trade_id.as_str())
            .collect();
        let changed = of(EventKind::PositionChanged);
        let mut told: Vec<&str> = changed
            .iter()
            .filter_map(|event| event.facts().get("trade_id").map(String::as_str))
            .collect();
        by_hand.sort_unstable();
        told.sort_unstable();
        assert_eq!(told, by_hand, "{name}: the fills by hand that are told");
        let moved = of(EventKind::ProtectionChanged).len();
        assert_eq!(moved, self.protection_moved, "{name}: protection moves");
    }
}

/// Follows `told` on its account's stream and reads it back into the
/// store of `backend`, and fails where a step comes to anything but what it
/// says.
pub(crate) fn scenario_on<B: Backend>(backend: &B, told: &Scenario) {
    let name = &told.name;
    let store = backend.open();
    store.activate(T).expect("activated");
    let seed = &told.seed;
    let clock = Arc::new(Manual::at(seed.entry.recorded_at_ms));
    block_on(async {
        let venue = AccountVenue::start(&told.account, T).await;
        let line = line(&format!("binance {}", told.line)).trading(told.instrument.symbol.as_str());
        assert_eq!(line.instrument(), told.instrument, "{name}");
        let mut run = Run {
            store: &store,
            line,
            venue: &venue,
            clock: &clock,
            told,
            // A cycle takes the number of the operation that opened it,
            // and the entry is the store's first.
            cycle: PositionCycleId::new(1).expect("a cycle id"),
            running: None,
            protection_moved: 0,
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
                (Some(Err(MonitorError::Ledger(LedgerError::Exchange(error)))), Some(expected)) => {
                    let kind = error.kind().as_str().to_string();
                    assert_eq!(Some(&kind), expected.error.as_ref(), "{at}: {error}");
                }
                (Some(Err(error)), _) => panic!("{at}: {error}"),
                (came, expected) => panic!("{at}: it came to {came:?}, not {expected:?}"),
            }
            run.holds(step, &at);
        }
        run.tells();
    });
}

/// What `case`'s fills and ledger entries made, as the model's cases state
/// it.
pub(crate) fn made(case: &Accounted) -> Value {
    made_of(case, &case.fills)
}

/// What `case`'s cycle made of `fills` and of its own ledger entries: of
/// the fills a store holds, where they are read back from one.
pub(crate) fn made_of(case: &Accounted, fills: &[FuturesFill]) -> Value {
    let name = &case.name;
    let made = CycleAccounting::derive(
        &case.instrument,
        case.side,
        fills,
        &case.ledger,
        case.closed,
        case.read.as_ref(),
        case.settle_ms,
    )
    .unwrap_or_else(|error| panic!("{name}: {error}"));
    let gaps: Vec<&str> = made.gaps.iter().map(|gap| gap.as_str()).collect();
    json!({
        "pnl": made.pnl,
        "gaps": gaps,
        "trades": made.trades,
        "closing_trade": made.closing_trade,
        "held": made.held.map(|held| held.to_string()),
        "adjustments": made.adjustments,
    })
}
