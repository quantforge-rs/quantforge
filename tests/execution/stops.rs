//! One position's life with its stop on Binance's futures, kept in the
//! store on each backend: the scenarios an independent model wrote
//! (`spikes/futures-contract/stop_cases.py`), on both lines and both sides.
//! The venue is played on this machine by what each step says it is asked
//! and answers, every stop goes through a profile's own route, and the store
//! is asked after every step what it holds of each stop and where the
//! position's protection stands.
//!
//! What plays the protector here does the least one does. It records a
//! stop's identity before its request, and what Binance called it once that
//! is known: the client ID, Binance's own number, and the order a stop
//! became where it triggered. It calls a position protected only on a stop
//! read back with the position, by the shared contract's own coverage. And
//! it says why a position closed by the fill that ended it: a stop's own
//! order, an exit's, one Binance placed itself, or anyone else's.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use quantforge::exchange::{ApiCredentials, FuturesGateway, FuturesRoute, Lane};
use quantforge::model::execution::{
    Change, Commit, CycleRecord, Fence, NewOperation, OperationKind, OrderEvidence, OrderRecord,
    OrderRefusal, Record, Stored,
};
use quantforge::model::futures::{
    ClientOrderId, CloseOrder, CloseReason, CoverageGap, CoveredStop, Liquidation, OperatorRemoval,
    OrderLeg, OrderOrigin, PositionCycle, PositionCycleId, PositionSnapshot, PriceProtection,
    ProtectionState, RecordedStop, StopLookup, StopOrder, StopPlacement, StopRef, StopRequest,
    StopScope, StopStatus, TimeWindow, TriggerBasis,
};
use quantforge::model::{
    Environment, InstrumentId, OperationId, PositionSide, Price, Quantity, Venue as VenueName,
};
use quantforge::ports::Clock;
use quantforge::{ExecutionStore, StoreControl};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::binance::{Asked, Script};
use crate::fixtures::{Line, fenced, line};
use crate::stand_in::StandIn;
use crate::support::{Backend, Manual, T, block_on, count};

/// The cases and scenarios `stop_cases.py` writes.
const CASES: &str = include_str!("../fixtures/binance_futures_stop_cases.json");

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
    steps: Vec<Step>,
}

#[derive(Deserialize)]
struct Step {
    #[serde(rename = "do")]
    does: String,
    at_ms: i64,
    trigger: Option<Price>,
    bridge_quantity: Option<String>,
    quantity: Option<String>,
    reason: Option<String>,
    client_order_id: Option<String>,
    bridge_client_order_id: Option<String>,
    outcome: Option<Outcome>,
    coverage: Option<String>,
    cancelled: Option<Vec<String>>,
    asked: VecDeque<Asked>,
    /// What the step's last read of the position said of its liquidation:
    /// Binance's own price, or why it gave none.
    liquidation: Option<Liquidation>,
    protection: String,
    close_reason: Option<String>,
    stops: BTreeMap<String, Held>,
}

#[derive(Debug, Deserialize)]
struct Outcome {
    ok: Option<Value>,
    error: Option<String>,
    remaining: Option<Vec<StopRef>>,
}

/// What the store is to hold of one stop after a step.
#[derive(Deserialize)]
struct Held {
    phase: String,
    venue_order_id: Option<String>,
    refusal: Option<String>,
    status: Option<StopStatus>,
    triggered_order: Option<String>,
}

fn fixture() -> Fixture {
    let fixture: Fixture = serde_json::from_str(CASES).expect("the cases");
    assert_eq!(fixture.format, 1, "a format this test reads");
    fixture
}

fn decimal(text: &str) -> Decimal {
    Decimal::from_str_exact(text).expect("a decimal")
}

fn stored<T: serde::Serialize>(value: T) -> Value {
    serde_json::to_value(value).expect("the stored form")
}

/// A coverage gap by the name the model gives it.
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

fn recorded(request: &StopRequest) -> RecordedStop {
    RecordedStop {
        trigger_price: request.trigger_price(),
        basis: request.basis(),
        price_protection: request.price_protection(),
    }
}

/// One stop QuantForge recorded: the order's record as the store holds it,
/// what Binance calls the stop once that is known, and its newest report.
struct Kept {
    id: ClientOrderId,
    record: Stored<OrderRecord>,
    held_as: Option<StopRef>,
    evidence: Option<StopOrder>,
}

/// What a call came to: its answer in the stored form, or the kind of its
/// error with the stops a replacement that failed left in place.
type Answered = Result<Value, (String, Option<Vec<StopRef>>)>;

/// What a step came to, beside what the store then holds.
#[derive(Default)]
struct Came {
    outcome: Option<Answered>,
    coverage: Option<String>,
    cancelled: Option<Vec<String>>,
}

/// What plays the protector for one scenario.
struct Run<'r, S: ExecutionStore + StoreControl> {
    store: &'r S,
    line: Line,
    route: FuturesRoute,
    fence: Fence,
    clock: Arc<Manual>,
    told: &'r Scenario,
    cycle: Stored<CycleRecord>,
    /// The stop QuantForge holds as the position's, with what it asked for.
    current: Option<(StopRef, StopRequest)>,
    stops: Vec<Kept>,
    asked_to_cancel: HashSet<String>,
    /// Why each close was sent, by Binance's ID for its order.
    closes: HashMap<String, CloseReason>,
    /// What the latest read of the position said of its liquidation.
    liquidation: Option<Liquidation>,
}

impl<S: ExecutionStore + StoreControl> Run<'_, S> {
    fn instrument(&self) -> InstrumentId {
        self.line.instrument()
    }

    fn apply(&self, change: Change) {
        let unit = fenced(&self.fence, self.clock.now_ms()).with(change);
        let applied = self.store.commit(&unit).expect("a commit");
        assert_eq!(applied, Commit::Applied, "{}", self.told.name);
    }

    /// Numbers an operation of `kind` on the position's cycle.
    fn numbered(&self, kind: OperationKind) -> OperationId {
        let operation = NewOperation {
            scope: self.line.scope(),
            kind,
            key: None,
            instrument: self.instrument(),
            signal: None,
            cycle: Some(self.cycle.record.id()),
            replacement: None,
        };
        let numbered = self.store.begin_operation(&operation, self.clock.now_ms());
        numbered.expect("numbered").record.id()
    }

    fn id_of(&self, operation: OperationId, leg: OrderLeg) -> ClientOrderId {
        let epoch = self.store.store_identity().expect("identity");
        self.line
            .client_order_id(epoch.activation_epoch, operation, leg, 1)
    }

    /// Records a stop's identity, before anything is sent for it.
    fn record(&mut self, operation: OperationId, id: &ClientOrderId) {
        let record = self.line.order(operation, id, self.clock.now_ms());
        self.apply(Change::new(Record::Order(record.clone())));
        self.stops.push(Kept {
            id: id.clone(),
            record: Stored {
                record,
                revision: 1,
            },
            held_as: None,
            evidence: None,
        });
    }

    fn kept(&mut self, id: &ClientOrderId) -> &mut Kept {
        let kept = self.stops.iter_mut().find(|kept| kept.id == *id);
        kept.expect("a stop whose identity was recorded")
    }

    /// Replaces the record of the stop `id` with `next`, where that says
    /// more than the store holds.
    fn learn(&mut self, id: &ClientOrderId, next: OrderRecord) {
        let held = self.kept(id).record.clone();
        if next == held.record {
            return;
        }
        self.apply(Change::replace(Record::Order(next.clone()), held.revision));
        self.kept(id).record = Stored {
            record: next,
            revision: held.revision + 1,
        };
    }

    /// Binance took the stop `id`, and calls it `held_as`.
    fn acknowledge(&mut self, id: &ClientOrderId, held_as: &StopRef) {
        let StopRef::Algo { algo_id, .. } = held_as else {
            panic!("binance holds a stop as an algo order, not as {held_as:?}");
        };
        let kept = self.kept(id);
        kept.held_as = Some(held_as.clone());
        if kept.record.record.venue_order_id().is_none() {
            let next = kept.record.record.acknowledged(algo_id.as_str());
            self.learn(id, next.expect("acknowledged"));
        }
    }

    /// Binance's newest report of the stop `id`. One that says a stop is
    /// waiting after it was reported ended is an older one, and is dropped.
    fn report(&mut self, id: &ClientOrderId, stop: &StopOrder) {
        let ended =
            |stop: &StopOrder| !matches!(stop.status, StopStatus::Active | StopStatus::Triggered);
        let held = self.kept(id).evidence.as_ref().map(ended);
        if held == Some(true) && !ended(stop) {
            return;
        }
        self.acknowledge(id, &stop.stop);
        let kept = self.kept(id);
        kept.evidence = Some(stop.clone());
        let evidence = OrderEvidence::Stop(Box::new(stop.clone()));
        let next = kept.record.record.reported(evidence);
        self.learn(id, next.expect("reported"));
    }

    fn refuse(&mut self, id: &ClientOrderId, kind: &str) {
        let refusal = OrderRefusal {
            kind: kind.to_string(),
            message: format!("the stop {id} was not placed"),
        };
        let next = self.kept(id).record.record.refused(refusal);
        self.learn(id, next.expect("refused"));
    }

    /// Writes the cycle as `change` leaves it, where it changed it.
    fn turn(&mut self, change: impl FnOnce(&mut PositionCycle)) {
        let mut cycle = self.cycle.record.cycle().clone();
        change(&mut cycle);
        if cycle == *self.cycle.record.cycle() {
            return;
        }
        let next = self.cycle.record.with_cycle(cycle).expect("a successor");
        self.apply(Change::replace(
            Record::Cycle(next.clone()),
            self.cycle.revision,
        ));
        self.cycle = Stored {
            record: next,
            revision: self.cycle.revision + 1,
        };
    }

    /// A move of the position's protection that needs no evidence.
    fn move_to(&mut self, to: ProtectionState) {
        self.turn(|cycle| {
            if cycle.protection() != to {
                cycle.move_protection(to).expect("a move the matrix allows");
            }
        });
    }

    fn request(&self, trigger: Price, id: ClientOrderId, scope: StopScope) -> StopRequest {
        StopRequest::new(
            self.instrument(),
            self.told.side,
            trigger,
            TriggerBasis::Mark,
            PriceProtection::Disabled,
            scope,
            id,
        )
        .expect("a stop request")
    }

    async fn position(&mut self) -> PositionSnapshot {
        let account = self.route.account(Lane::Protective);
        let position = account.position(&self.instrument()).await;
        let position = position.expect("the position");
        self.liquidation = Some(position.liquidation);
        position
    }

    /// Reads the stop of `request` back with its position: it protects it,
    /// or why not.
    async fn read_back(&mut self, request: &StopRequest, found: Option<StopOrder>) -> String {
        let id = request.client_order_id().clone();
        let found = match found {
            Some(found) => Some(found),
            None => {
                let protection = self.route.protection();
                let looked = protection.stop_sent_as(&self.instrument(), &id).await;
                match looked.expect("a lookup") {
                    StopLookup::Found(found) => Some(*found),
                    StopLookup::NotFound { .. } => None,
                }
            }
        };
        let position = self.position().await;
        let Some(found) = found else {
            return "not_found".to_string();
        };
        self.report(&id, &found);
        match CoveredStop::ours(&found, &position, &recorded(request)) {
            Ok(covered) => {
                self.current = Some((found.stop.clone(), request.clone()));
                self.turn(|cycle| {
                    cycle.record_stop(recorded(request));
                    cycle.verified(&covered).expect("a covering stop protects");
                });
                "ours".to_string()
            }
            Err(gap) => gap_name(gap).to_string(),
        }
    }

    async fn protect(&mut self, step: &Step) -> Came {
        let operation = self.numbered(OperationKind::Stop);
        let id = self.id_of(operation, OrderLeg::Stop);
        assert_eq!(
            Some(id.to_string()),
            step.client_order_id,
            "{}",
            self.told.name
        );
        let trigger = step.trigger.expect("the step's trigger");
        let request = self.request(trigger, id.clone(), StopScope::WholePosition);
        self.record(operation, &id);
        let protection = self.route.protection();
        let mut came = Came::default();
        match protection.place_stop(&request).await {
            Ok(StopPlacement::Placed(placed)) => {
                came.outcome = Some(Ok(json!({ "Placed": stored(&placed) })));
                self.acknowledge(&id, &placed);
                came.coverage = Some(self.read_back(&request, None).await);
            }
            // Final: the position goes to its protective close.
            Ok(StopPlacement::PriceCrossed) => {
                came.outcome = Some(Ok(json!("PriceCrossed")));
                self.refuse(&id, "price_crossed");
                self.move_to(ProtectionState::Closing);
            }
            Err(error) => {
                came.outcome = Some(Err((error.kind().as_str().to_string(), None)));
                if let Some(refusal) = error.rejection(&id) {
                    self.refuse(&id, refusal.kind());
                    return came;
                }
                // It may stand: it is looked up before anything else is placed.
                let next = self.kept(&id).record.record.unknown();
                self.learn(&id, next.expect("unknown"));
                let looked = protection.stop_sent_as(&self.instrument(), &id).await;
                came.coverage = Some(match looked.expect("a lookup") {
                    StopLookup::NotFound { .. } => {
                        self.move_to(ProtectionState::ProtectionUnknown);
                        "not_found".to_string()
                    }
                    StopLookup::Found(found) => {
                        self.acknowledge(&id, &found.stop);
                        self.read_back(&request, Some(*found)).await
                    }
                });
            }
        }
        came
    }

    /// Whether a stop that is not QuantForge's covers the position.
    fn operators(&mut self, listed: &[StopOrder], position: &PositionSnapshot) -> &'static str {
        let ours: Vec<String> = self.stops.iter().map(|kept| kept.id.to_string()).collect();
        let theirs = listed.iter().find_map(|stop| {
            let StopRef::Algo { client_id, .. } = &stop.stop else {
                return None;
            };
            let foreign = client_id.as_ref().is_none_or(|id| !ours.contains(id));
            foreign
                .then(|| CoveredStop::operators(stop, position).ok())
                .flatten()
        });
        match theirs {
            Some(covered) => {
                self.turn(|cycle| cycle.verified(&covered).expect("an operator's stop"));
                "operators"
            }
            None => "none",
        }
    }

    async fn check(&mut self) -> Came {
        let position = self.position().await;
        if position.side() != Some(self.told.side) {
            return self.closure(&position).await;
        }
        let protection = self.route.protection();
        let listed = protection
            .stops(&self.instrument())
            .await
            .expect("the stops");
        let coverage = match self.current.clone() {
            None => self.operators(&listed, &position).to_string(),
            Some((held_as, request)) => {
                let id = request.client_order_id().clone();
                match listed.iter().find(|stop| stop.stop == held_as) {
                    Some(mine) => {
                        self.report(&id, mine);
                        match CoveredStop::ours(mine, &position, &recorded(&request)) {
                            Ok(covered) => {
                                self.turn(|cycle| cycle.verified(&covered).expect("protected"));
                                "ours".to_string()
                            }
                            Err(gap) => {
                                self.move_to(ProtectionState::ProtectionPending);
                                gap_name(gap).to_string()
                            }
                        }
                    }
                    None => self.vanished(&held_as, &id, &listed, &position).await,
                }
            }
        };
        Came {
            coverage: Some(coverage),
            ..Came::default()
        }
    }

    /// The position's stop is no longer among the open ones: how it ended
    /// says what its position is left with.
    async fn vanished(
        &mut self,
        held_as: &StopRef,
        id: &ClientOrderId,
        listed: &[StopOrder],
        position: &PositionSnapshot,
    ) -> String {
        let protection = self.route.protection();
        let looked = protection.stop(&self.instrument(), held_as).await;
        let found = match looked.expect("a lookup") {
            StopLookup::NotFound { .. } => {
                self.move_to(ProtectionState::ProtectionUnknown);
                return "not_found".to_string();
            }
            StopLookup::Found(found) => *found,
        };
        self.report(id, &found);
        if found.status == StopStatus::Triggered {
            self.move_to(ProtectionState::Closing);
            return "not_active".to_string();
        }
        self.current = None;
        let by_hand = OperatorRemoval::user_cancel(&found).ok();
        match by_hand.filter(|_| !self.asked_to_cancel.contains(&id.to_string())) {
            // The operator's intent: the stop is not restored.
            Some(removal) => match self.operators(listed, position) {
                "operators" => "operators".to_string(),
                _ => {
                    self.turn(|cycle| {
                        cycle
                            .removed_by_operator(&removal)
                            .expect("removed by its operator");
                    });
                    "removed_by_operator".to_string()
                }
            },
            None => {
                self.move_to(ProtectionState::ProtectionPending);
                "not_active".to_string()
            }
        }
    }

    /// The position is gone: every stop of QuantForge's is read back, the
    /// fill that ended the position says why, and what still waits of
    /// QuantForge's stops is cancelled.
    async fn closure(&mut self, position: &PositionSnapshot) -> Came {
        let instrument = self.instrument();
        let protection = self.route.protection();
        let waiting = |kept: &Kept| {
            let ended = kept.evidence.as_ref().is_some_and(|stop| {
                !matches!(stop.status, StopStatus::Active | StopStatus::Triggered)
            });
            kept.held_as.clone().filter(|_| !ended)
        };
        let open: Vec<(ClientOrderId, StopRef)> = self
            .stops
            .iter()
            .filter_map(|kept| Some((kept.id.clone(), waiting(kept)?)))
            .collect();
        for (id, held_as) in open {
            let looked = protection.stop(&instrument, &held_as).await;
            if let StopLookup::Found(found) = looked.expect("a lookup") {
                self.report(&id, &found);
            }
        }
        let opened_at_ms = self.cycle.record.cycle().opened_at_ms();
        let window = TimeWindow::new(opened_at_ms, self.clock.now_ms()).expect("a window");
        let orders = self.route.orders(Lane::Protective);
        let fills = orders.fills(&instrument, window).await.expect("the fills");
        let forced = orders.forced_orders(&instrument, window).await;
        let forced = forced.expect("the orders binance placed itself");
        let closing_side = self.told.side.closing_side();
        let last = fills
            .into_iter()
            .filter(|fill| fill.side == closing_side)
            .map(|fill| fill.told_by(&forced))
            .next_back();
        let became: Vec<String> = self
            .stops
            .iter()
            .filter_map(|kept| kept.evidence.as_ref()?.triggered_order.as_ref())
            .map(ToString::to_string)
            .collect();
        let reason = match last {
            None => CloseReason::Unknown,
            Some(last) => match last.origin {
                OrderOrigin::Liquidation => CloseReason::Liquidation,
                OrderOrigin::Adl => CloseReason::Adl,
                OrderOrigin::Client => {
                    let order = last.venue_order_id.to_string();
                    if became.contains(&order) {
                        CloseReason::StopLoss
                    } else {
                        let ours = self.closes.get(&order).copied();
                        ours.unwrap_or(CloseReason::Manual)
                    }
                }
            },
        };
        self.turn(|cycle| cycle.close(position, reason).expect("closed"));
        self.current = None;
        // Cleanup, only now that the position is read to be gone.
        let left: Vec<(ClientOrderId, StopRef)> = self
            .stops
            .iter()
            .filter(|kept| {
                let status = kept.evidence.as_ref().map(|stop| stop.status);
                status == Some(StopStatus::Active)
            })
            .filter_map(|kept| Some((kept.id.clone(), kept.held_as.clone()?)))
            .collect();
        let mut cancelled = Vec::new();
        for (id, held_as) in left {
            self.asked_to_cancel.insert(id.to_string());
            let cancel = protection.cancel_stop(&instrument, &held_as).await;
            cancel.expect("a stop of a closed position is cancelled");
            let looked = protection.stop(&instrument, &held_as).await;
            if let StopLookup::Found(found) = looked.expect("a lookup") {
                self.report(&id, &found);
            }
            cancelled.push(id.to_string());
        }
        Came {
            coverage: Some("flat".to_string()),
            cancelled: Some(cancelled),
            ..Came::default()
        }
    }

    async fn replace(&mut self, step: &Step) -> Came {
        let name = &self.told.name;
        let (held_as, old) = self.current.clone().expect("a stop to replace");
        let old_id = old.client_order_id().clone();
        // What the bridge is sized by, unless the step hands it a size read
        // before the position changed.
        let position = self.position().await;
        let held = position.exposure.expect("a position to protect").size;
        let asked = step.bridge_quantity.as_deref().expect("the bridge's size");
        let category = self.line.identity.category();
        let size = Quantity::for_category(category, decimal(asked)).expect("a quantity");
        assert!(
            size.value() <= held.value(),
            "{name}: a bridge sized on what is held"
        );
        let operation = self.numbered(OperationKind::Stop);
        let new_id = self.id_of(operation, OrderLeg::Stop);
        let bridge_id = self.id_of(operation, OrderLeg::Bridge);
        assert_eq!(Some(new_id.to_string()), step.client_order_id, "{name}");
        assert_eq!(
            Some(bridge_id.to_string()),
            step.bridge_client_order_id,
            "{name}"
        );
        let trigger = step.trigger.expect("the step's trigger");
        let replacement = self.request(trigger, new_id.clone(), StopScope::WholePosition);
        let bridge = self.request(trigger, bridge_id.clone(), StopScope::Quantity(size));
        self.record(operation, &new_id);
        self.record(operation, &bridge_id);
        self.asked_to_cancel
            .extend([old_id.to_string(), bridge_id.to_string()]);
        let protection = self.route.protection();
        let replaced = protection
            .replace_stop(&held_as, &replacement, &bridge)
            .await;
        // What the replacement left of each of its three stops is read back.
        for id in [&bridge_id, &new_id, &old_id] {
            let looked = protection.stop_sent_as(&self.instrument(), id).await;
            if let StopLookup::Found(found) = looked.expect("a lookup") {
                self.report(id, &found);
            }
        }
        let mut came = Came::default();
        match replaced {
            Ok(placed) => {
                came.outcome = Some(Ok(stored(&placed)));
                let found = self.kept(&new_id).evidence.clone();
                came.coverage = Some(self.read_back(&replacement, found).await);
            }
            Err(left) => {
                let kind = left.source.kind().as_str().to_string();
                came.outcome = Some(Err((kind, Some(left.remaining))));
            }
        }
        came
    }

    async fn cancel(&mut self, step: &Step) -> Came {
        let named = step.client_order_id.as_deref().expect("the stop to cancel");
        let id: ClientOrderId = named.parse().expect("a client order id");
        let held_as = self.kept(&id).held_as.clone().expect("a stop binance took");
        self.asked_to_cancel.insert(id.to_string());
        let protection = self.route.protection();
        let cancelled = protection.cancel_stop(&self.instrument(), &held_as).await;
        let outcome = cancelled
            .map(|()| json!("cancelled"))
            .map_err(|error| (error.kind().as_str().to_string(), None));
        let looked = protection.stop(&self.instrument(), &held_as).await;
        if let StopLookup::Found(found) = looked.expect("a lookup") {
            self.report(&id, &found);
        }
        Came {
            outcome: Some(outcome),
            ..Came::default()
        }
    }

    async fn close(&mut self, step: &Step) -> Came {
        let operation = self.numbered(OperationKind::Close);
        let id = self.id_of(operation, OrderLeg::Close);
        assert_eq!(
            Some(id.to_string()),
            step.client_order_id,
            "{}",
            self.told.name
        );
        let asked = step.quantity.as_deref().expect("the step's quantity");
        let category = self.line.identity.category();
        let quantity = Quantity::for_category(category, decimal(asked)).expect("a quantity");
        let order = CloseOrder::new(self.instrument(), self.told.side, quantity, id);
        let reason = match step.reason.as_deref() {
            Some("exit_signal") => CloseReason::ExitSignal,
            Some("protective") => CloseReason::Protective,
            other => panic!("no close is sent for {other:?}"),
        };
        let protection = self.route.protection();
        let sent = protection
            .submit_close(&order.expect("a close order"))
            .await;
        let outcome = match sent {
            Ok(ack) => {
                let order = ack.venue_order_id.as_ref().expect("binance's id");
                self.closes.insert(order.to_string(), reason);
                self.move_to(ProtectionState::Closing);
                Ok(stored(ack))
            }
            Err(error) => Err((error.kind().as_str().to_string(), None)),
        };
        Came {
            outcome: Some(outcome),
            ..Came::default()
        }
    }

    /// What the store holds after a step, held to what the model says.
    fn holds(&self, step: &Step, at: &str) {
        let cycle = self.store.cycle(self.cycle.record.id()).expect("a read");
        let cycle = cycle.expect("the cycle").record;
        let cycle = cycle.cycle();
        assert_eq!(cycle.protection().as_str(), step.protection, "{at}");
        let reason = cycle
            .close_reason()
            .map(|reason| reason.as_str().to_string());
        assert_eq!(reason, step.close_reason, "{at}");
        let current = self.current.as_ref().map(|(_, request)| recorded(request));
        if cycle.protection() == ProtectionState::Protected {
            assert_eq!(cycle.recorded_stop(), current, "{at}: the stop recorded");
        }
        assert_eq!(
            self.stops.len(),
            step.stops.len(),
            "{at}: the stops recorded"
        );
        let scope = self.line.scope();
        for (id, expected) in &step.stops {
            let held = self.store.order(&scope, id).expect("a read");
            let held = held.unwrap_or_else(|| panic!("{at}: no record of the stop {id}"));
            let record = &held.record;
            assert_eq!(record.client_order_id(), id, "{at}");
            assert_eq!(record.phase().as_str(), expected.phase, "{at}: {id}");
            assert_eq!(
                record.venue_order_id(),
                expected.venue_order_id.as_deref(),
                "{at}: binance's number for {id}"
            );
            let refusal = record.refusal().map(|refusal| refusal.kind.clone());
            assert_eq!(refusal, expected.refusal, "{at}: {id}");
            let reported = match record.evidence() {
                Some(OrderEvidence::Stop(stop)) => Some(stop),
                Some(other) => panic!("{at}: {id} was reported as {other:?}"),
                None => None,
            };
            assert_eq!(
                reported.map(|stop| stop.status),
                expected.status,
                "{at}: {id}"
            );
            let became = reported.and_then(|stop| stop.triggered_order.as_ref());
            assert_eq!(
                became.map(ToString::to_string),
                expected.triggered_order,
                "{at}: the order {id} became"
            );
            // Both names of a stop that was reported are kept: the client
            // ID it was sent under, and Binance's number for it.
            if let Some(stop) = reported {
                let StopRef::Algo { algo_id, client_id } = &stop.stop else {
                    panic!("{at}: {id} is held as {:?}", stop.stop);
                };
                assert_eq!(client_id.as_deref(), Some(id.as_str()), "{at}");
                assert_eq!(Some(algo_id.as_str()), record.venue_order_id(), "{at}");
            }
        }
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
        let lease = line.lease(&store, "protector-a", fixture.scenario_ms);
        // The cycle an entry's first fill opened, numbered as its operation.
        let entry = NewOperation {
            scope: line.scope(),
            kind: OperationKind::Entry,
            key: None,
            instrument: line.instrument(),
            signal: None,
            cycle: None,
            replacement: None,
        };
        let entry = store.begin_operation(&entry, fixture.scenario_ms);
        let entry = entry.expect("numbered").record.id();
        let cycle = CycleRecord::new(PositionCycle::open(
            PositionCycleId::new(entry.get()).expect("a cycle id"),
            line.key(),
            line.identity.id().clone(),
            told.side,
            entry,
            fixture.scenario_ms,
        ))
        .expect("a cycle record");
        let opened = fenced(&lease.fence(), fixture.scenario_ms)
            .with(Change::new(Record::Cycle(cycle.clone())));
        assert_eq!(store.commit(&opened).expect("a commit"), Commit::Applied);
        let mut run = Run {
            store: &store,
            fence: lease.fence(),
            line,
            route,
            clock: clock.clone(),
            told,
            cycle: Stored {
                record: cycle,
                revision: 1,
            },
            current: None,
            stops: Vec::new(),
            asked_to_cancel: HashSet::new(),
            closes: HashMap::new(),
            liquidation: None,
        };
        for (number, step) in told.steps.iter().enumerate() {
            let at = format!("{name}, step {number}: {}", step.does);
            clock.set(step.at_ms);
            script.expect(step.asked.clone());
            run.liquidation = None;
            let came = match step.does.as_str() {
                // What the market, Binance and the operator do is the
                // venue's to know: the answers of the steps after say so.
                "fill" | "operator" | "operator_cancels" | "operator_places" | "mark"
                | "liquidation" | "adl" | "away" => Came::default(),
                "protect" => run.protect(step).await,
                "check" => run.check().await,
                "replace" => run.replace(step).await,
                "cancel" => run.cancel(step).await,
                "close" => run.close(step).await,
                other => panic!("{at}: no step does {other}"),
            };
            let (wrong, left) = script.faults();
            assert!(wrong.is_empty(), "{at}: {wrong:?}");
            assert_eq!(left, 0, "{at}: requests of the step that were never sent");
            match (came.outcome, &step.outcome) {
                (None, None) => {}
                (Some(Ok(answer)), Some(expected)) => {
                    assert_eq!(Some(&answer), expected.ok.as_ref(), "{at}: {expected:?}");
                }
                (Some(Err((kind, remaining))), Some(expected)) => {
                    assert_eq!(Some(&kind), expected.error.as_ref(), "{at}: {expected:?}");
                    assert_eq!(remaining, expected.remaining, "{at}: what it left in place");
                }
                (came, expected) => panic!("{at}: it came to {came:?}, not {expected:?}"),
            }
            assert_eq!(came.coverage, step.coverage, "{at}: the coverage");
            // Binance's own figure, read with the position: never the stop,
            // and never worked out.
            assert_eq!(run.liquidation, step.liquidation, "{at}: the liquidation");
            assert_eq!(came.cancelled, step.cancelled, "{at}: what was cleaned up");
            run.holds(step, &at);
            assert_eq!(count(backend, "execution_orders"), step.stops.len(), "{at}");
        }
    });
}

fn every_scenario_on<B: Backend>(new: impl Fn() -> Option<B>) {
    let fixture = fixture();
    assert!(fixture.scenarios.len() >= 42, "{}", fixture.scenarios.len());
    for told in &fixture.scenarios {
        let Some(backend) = new() else {
            return;
        };
        scenario_on(&backend, &fixture, told);
    }
}

// The five every line and side has, and eleven more on one side of each
// line: a stop read back before its position counts as protected, one that
// triggers while nothing runs, an exit that finds its position closed by the
// stop, a replacement through a bridge, a liquidation and a deleveraging,
// what an operator does to a stop and to a position by hand, a stop Binance
// refuses as it triggers, and what is cleaned up once a position is gone.
#[test]
fn every_stop_scenario_is_kept_in_the_store_on_sqlite() {
    every_scenario_on(|| Some(crate::support::Sqlite::new()));
}

#[cfg(feature = "postgres")]
#[test]
fn every_stop_scenario_is_kept_in_the_store_on_postgres() {
    every_scenario_on(crate::support::postgres::Postgres::new);
}
