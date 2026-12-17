//! Spot replacements through the ledger, on each backend: one operation,
//! recorded with the new order's client ID before anything is sent; each
//! half of the change as the venue answered it; an original that filled in
//! part, cancelled and replaced by what is left; a lost answer looked up and
//! never sent again; and a replacement found unsettled, resumed by queries.

use quantforge::automation::{ExecutionLedger, LedgerError, Replaced, SpotReplacement};
use quantforge::model::execution::{
    EventKind, ExecutionScope, OperationKind, OrderPhase, OrderRef, SpotReplaceState,
};
use quantforge::model::{Asset, InstrumentId};
use quantforge::ports::{CancelReplaceOutcome, ExchangeErrorKind, Lookup, ReplaceLeg};
use quantforge::{
    Environment, ExchangeId, ExecutionStore, OrderStatus, Side, SignedConnectors, Symbol,
    SymbolRules, TimeInForce, VenueAccountId, VenueOrderId,
};

use crate::spot_venue::{SpotVenue, d, limit_order};
use crate::support::{Backend, Manual, T, block_on, on_each_backend};

const QUICK: Lookup = Lookup {
    window_ms: 200,
    pause_ms: 20,
    final_only: false,
};

fn scope() -> ExecutionScope {
    ExecutionScope::of_account(
        ExchangeId::BinanceSpot,
        Environment::Demo,
        VenueAccountId::fingerprint("a key of the tests"),
    )
}

fn instrument() -> InstrumentId {
    InstrumentId::new(
        ExchangeId::BinanceSpot,
        Symbol::new("BTCUSDT").expect("a symbol"),
        Asset::new("USDT").expect("an asset"),
    )
}

fn rules() -> SymbolRules {
    SymbolRules {
        symbol: Symbol::new("BTCUSDT").expect("a symbol"),
        base_asset: "BTC".to_string(),
        quote_asset: "USDT".to_string(),
        min_qty: Some(d("0.00001")),
        max_qty: Some(d("9000")),
        step_size: Some(d("0.00001")),
        market_min_qty: None,
        market_max_qty: None,
        market_step_size: None,
        min_notional: Some(d("5")),
        tick_size: Some(d("0.01")),
        min_price: Some(d("0.01")),
        max_price: Some(d("1000000")),
    }
}

fn original() -> OrderRef {
    OrderRef::new(None, Some(VenueOrderId::new("7").expect("an id"))).expect("a reference")
}

/// A buy of 1 BTC resting at 50000, with `executed` filled.
fn resting(status: OrderStatus, executed: &str) -> quantforge::ExchangeOrder {
    limit_order("7", "qf-place-old", Side::Buy, status, executed)
}

struct Fixture {
    scope: ExecutionScope,
    instrument: InstrumentId,
    original: OrderRef,
    rules: SymbolRules,
}

impl Fixture {
    fn new() -> Self {
        Self {
            scope: scope(),
            instrument: instrument(),
            original: original(),
            rules: rules(),
        }
    }

    /// A replacement to `quantity` at `price`.
    fn ask(&self, price: &str, quantity: &str) -> SpotReplacement<'_> {
        SpotReplacement {
            scope: &self.scope,
            instrument: &self.instrument,
            original: &self.original,
            price: d(price),
            quantity: d(quantity),
            time_in_force: TimeInForce::Gtc,
            rules: &self.rules,
            owner: "store-of-the-tests",
        }
    }
}

fn signed<'v>(venue: &'v SpotVenue<'_>) -> SignedConnectors<'v> {
    SignedConnectors {
        trading: venue,
        account: venue,
    }
}

fn state(replaced: &Replaced) -> SpotReplaceState {
    replaced
        .operation
        .record
        .replacement()
        .expect("a replacement")
        .state()
}

/// The new order's client ID, as the operation names it.
fn new_client_id(replaced: &Replaced) -> String {
    replaced
        .operation
        .record
        .replacement()
        .and_then(|replacement| replacement.replacement())
        .and_then(OrderRef::client_order_id)
        .expect("a new order")
        .to_string()
}

fn events(store: &impl ExecutionStore) -> Vec<EventKind> {
    store
        .pending_events(100)
        .expect("the events")
        .iter()
        .map(|event| event.record.kind())
        .collect()
}

fn both_halves_taking_effect<B: Backend>(backend: &B) {
    let store = backend.open();
    let clock = Manual::at(T);
    let ledger = ExecutionLedger::new(&store, &clock);
    let fixture = Fixture::new();
    let venue = SpotVenue::new(&store, &fixture.scope);
    venue.answers("venue:7", vec![Ok(resting(OrderStatus::New, "0"))]);
    venue.on_cancel_replace(Ok(CancelReplaceOutcome {
        cancel: ReplaceLeg::Done(Box::new(resting(OrderStatus::Canceled, "0"))),
        new_order: ReplaceLeg::Done(Box::new(limit_order(
            "8",
            "the new one",
            Side::Buy,
            OrderStatus::New,
            "0",
        ))),
    }));
    let replaced =
        block_on(ledger.replace_spot(signed(&venue), &fixture.ask("49000.019", "1"), QUICK))
            .expect("replaced");

    assert_eq!(state(&replaced), SpotReplaceState::Accepted);
    assert_eq!(venue.sent(), ["cancel_replace"]);
    assert_eq!(
        venue.recorded_first(),
        [true],
        "recorded before it was sent"
    );
    // Fitted to the tick toward the better price, for a buy down.
    let [sent] = venue.limit_orders().try_into().expect("one order");
    assert_eq!((sent.price, sent.quantity), (d("49000.01"), d("1")));
    assert_eq!(sent.side, Side::Buy);
    let id = new_client_id(&replaced);
    assert!(id.starts_with("qf-repl-"), "{id}");
    assert_eq!(sent.new_client_order_id.as_deref(), Some(id.as_str()));

    // One operation, with the original and its replacement correlated.
    let operation = replaced.operation.record.id();
    let held = store
        .operation(operation)
        .expect("a read")
        .expect("the operation");
    assert_eq!(held.record.kind(), OperationKind::SpotReplace);
    assert_eq!(held.record.signal(), None);
    assert_eq!(held.record.cycle(), None);
    let replacement = held.record.replacement().expect("a replacement");
    assert_eq!(
        replacement
            .original()
            .venue_order_id()
            .map(VenueOrderId::as_str),
        Some("7")
    );
    let named = replacement.replacement().expect("the new order");
    assert_eq!(named.client_order_id(), Some(id.as_str()));
    assert_eq!(named.venue_order_id().map(VenueOrderId::as_str), Some("8"));
    let orders = store.orders(operation).expect("the orders");
    let [order] = orders.as_slice() else {
        panic!("one order: {orders:?}");
    };
    assert_eq!(order.record.phase(), OrderPhase::Acknowledged);
    assert_eq!(order.record.venue_order_id(), Some("8"));
    assert_eq!(
        events(&store),
        [EventKind::OrderSubmitted, EventKind::OrderSettled]
    );
    assert!(store.unsettled_replacements().expect("a read").is_empty());
}

fn a_cancel_beside_a_refused_new_order_is_partially_applied<B: Backend>(backend: &B) {
    let store = backend.open();
    let clock = Manual::at(T);
    let ledger = ExecutionLedger::new(&store, &clock);
    let fixture = Fixture::new();
    let venue = SpotVenue::new(&store, &fixture.scope);
    venue.answers("venue:7", vec![Ok(resting(OrderStatus::New, "0"))]);
    venue.on_cancel_replace(Ok(CancelReplaceOutcome {
        cancel: ReplaceLeg::Done(Box::new(resting(OrderStatus::Canceled, "0"))),
        new_order: ReplaceLeg::Failed {
            kind: ExchangeErrorKind::InsufficientBalance,
            code: Some(-2010),
            message: "Account has insufficient balance for requested action.".to_string(),
        },
    }));
    let replaced = block_on(ledger.replace_spot(signed(&venue), &fixture.ask("49000", "1"), QUICK))
        .expect("answered");

    assert_eq!(state(&replaced), SpotReplaceState::PartiallyApplied);
    let note = replaced.note.expect("a note");
    assert!(note.contains("the order was cancelled"), "{note}");
    assert!(note.contains("insufficient_balance"), "{note}");
    let orders = store
        .orders(replaced.operation.record.id())
        .expect("the orders");
    assert_eq!(orders[0].record.phase(), OrderPhase::Refused);
    assert_eq!(
        orders[0]
            .record
            .refusal()
            .map(|refusal| refusal.kind.as_str()),
        Some("insufficient_balance")
    );
    assert_eq!(venue.sent(), ["cancel_replace"], "and nothing more");
}

fn a_failed_cancel_places_nothing<B: Backend>(backend: &B) {
    let store = backend.open();
    let clock = Manual::at(T);
    let ledger = ExecutionLedger::new(&store, &clock);
    let fixture = Fixture::new();
    let venue = SpotVenue::new(&store, &fixture.scope);
    // Read as new, and filled whole by the time the change arrives.
    venue.answers(
        "venue:7",
        vec![
            Ok(resting(OrderStatus::New, "0")),
            Ok(resting(OrderStatus::Filled, "1")),
        ],
    );
    venue.on_cancel_replace(Ok(CancelReplaceOutcome {
        cancel: ReplaceLeg::Failed {
            kind: ExchangeErrorKind::UnknownOrder,
            code: Some(-2011),
            message: "Unknown order sent.".to_string(),
        },
        new_order: ReplaceLeg::NotAttempted,
    }));
    let replaced = block_on(ledger.replace_spot(signed(&venue), &fixture.ask("49000", "1"), QUICK))
        .expect("answered");

    assert_eq!(state(&replaced), SpotReplaceState::Rejected);
    let note = replaced.note.expect("a note");
    assert!(note.contains("no new order was placed"), "{note}");
    assert!(note.contains("FILLED"), "{note}");
    assert_eq!(venue.sent(), ["cancel_replace"], "no second order");
}

// The original has filled 0.4 of its 1 BTC, and fills 0.1 more before its
// cancel lands: of the new total of 0.8, only 0.3 is placed, under the
// client ID recorded before the cancel.
fn a_part_filled_original_is_cancelled_then_replaced_by_what_is_left<B: Backend>(backend: &B) {
    let store = backend.open();
    let clock = Manual::at(T);
    let ledger = ExecutionLedger::new(&store, &clock);
    let fixture = Fixture::new();
    let venue = SpotVenue::new(&store, &fixture.scope);
    venue.answers(
        "venue:7",
        vec![
            Ok(resting(OrderStatus::PartiallyFilled, "0.4")),
            Ok(resting(OrderStatus::Canceled, "0.5")),
        ],
    );
    venue.on_cancel(Ok(resting(OrderStatus::Canceled, "0.5")));
    venue.on_limit(Ok(limit_order(
        "9",
        "the rest",
        Side::Buy,
        OrderStatus::New,
        "0",
    )));
    let replaced =
        block_on(ledger.replace_spot(signed(&venue), &fixture.ask("49000", "0.8"), QUICK))
            .expect("replaced");

    assert_eq!(state(&replaced), SpotReplaceState::Accepted);
    assert_eq!(venue.sent(), ["cancel", "limit"]);
    assert_eq!(venue.recorded_first(), [true]);
    let [rest] = venue.limit_orders().try_into().expect("one order");
    assert_eq!(rest.quantity, d("0.3"));
    assert_eq!(
        rest.new_client_order_id.as_deref(),
        Some(new_client_id(&replaced).as_str())
    );
}

/// A clock that moves on by `step` each time it is read: time that passes
/// between one step of a replacement and the next, as a store slow to
/// commit or a process held still lets it.
struct Ticking {
    now_ms: std::sync::atomic::AtomicI64,
    step_ms: i64,
}

impl quantforge::ports::Clock for Ticking {
    fn now_ms(&self) -> i64 {
        self.now_ms
            .fetch_add(self.step_ms, std::sync::atomic::Ordering::SeqCst)
    }
}

// A window passes between the new order's record and the cancel-replace
// that would carry it: a resume, which counts from that record, could take
// it for never placed while it is still on its way. Nothing is sent, and
// the change is rejected.
fn a_cancel_replace_a_window_after_its_record_is_not_sent<B: Backend>(backend: &B) {
    let store = backend.open();
    let clock = Ticking {
        now_ms: std::sync::atomic::AtomicI64::new(T),
        step_ms: 30_000,
    };
    let ledger = ExecutionLedger::new(&store, &clock);
    let fixture = Fixture::new();
    let venue = SpotVenue::new(&store, &fixture.scope);
    venue.answers("venue:7", vec![Ok(resting(OrderStatus::New, "0"))]);
    let replaced = block_on(ledger.replace_spot(
        signed(&venue),
        &fixture.ask("49000", "1"),
        Lookup::PROPAGATION,
    ))
    .expect("answered");

    assert_eq!(state(&replaced), SpotReplaceState::Rejected);
    assert!(venue.sent().is_empty(), "nothing sent: {:?}", venue.sent());
    assert_eq!(
        replaced.note.as_deref(),
        Some(
            "nothing was sent: 30 s had passed since the new order was recorded, and a lookup \
             could not tell one sent so late from one never placed; run the command again"
        )
    );
    assert!(store.unsettled_replacements().expect("a read").is_empty());
}

// The cancel took a whole window to answer, so the new order would leave a
// window after its client ID was recorded: a resume, which counts from that
// record, could take it for never placed while it is still on its way. It
// is not sent, and the change is partially applied.
fn a_new_order_a_window_after_its_record_is_not_sent<B: Backend>(backend: &B) {
    let store = backend.open();
    let clock = Manual::at(T);
    let ledger = ExecutionLedger::new(&store, &clock);
    let fixture = Fixture::new();
    let venue = SpotVenue::new(&store, &fixture.scope);
    venue.answers(
        "venue:7",
        vec![
            Ok(resting(OrderStatus::PartiallyFilled, "0.4")),
            Ok(resting(OrderStatus::Canceled, "0.5")),
        ],
    );
    venue.on_cancel(Ok(resting(OrderStatus::Canceled, "0.5")));
    venue.cancels_take(&clock, 30_000);
    let replaced = block_on(ledger.replace_spot(
        signed(&venue),
        &fixture.ask("49000", "0.8"),
        Lookup::PROPAGATION,
    ))
    .expect("answered");

    assert_eq!(state(&replaced), SpotReplaceState::PartiallyApplied);
    assert_eq!(venue.sent(), ["cancel"], "no new order");
    assert_eq!(
        replaced.note.as_deref(),
        Some(
            "the order was cancelled, and the new order was not sent: 30 s had passed since it \
             was recorded, and a lookup could not tell one sent so late from one never placed; \
             place what is left, BUY 0.30000 at 49000.00, with `monitor place-order`"
        )
    );
    assert!(store.unsettled_replacements().expect("a read").is_empty());
}

fn a_change_its_fills_already_meet_cancels_the_rest_and_places_nothing<B: Backend>(backend: &B) {
    let store = backend.open();
    let clock = Manual::at(T);
    let ledger = ExecutionLedger::new(&store, &clock);
    let fixture = Fixture::new();
    let venue = SpotVenue::new(&store, &fixture.scope);
    venue.answers(
        "venue:7",
        vec![
            Ok(resting(OrderStatus::PartiallyFilled, "0.6")),
            Ok(resting(OrderStatus::Canceled, "0.6")),
        ],
    );
    venue.on_cancel(Ok(resting(OrderStatus::Canceled, "0.6")));
    let replaced =
        block_on(ledger.replace_spot(signed(&venue), &fixture.ask("49000", "0.5"), QUICK))
            .expect("replaced");

    assert_eq!(state(&replaced), SpotReplaceState::Accepted);
    assert_eq!(venue.sent(), ["cancel"]);
    let note = replaced.note.expect("a note");
    assert!(note.contains("meet the new quantity"), "{note}");
    assert!(
        store
            .orders(replaced.operation.record.id())
            .expect("the orders")
            .is_empty(),
        "no new order was recorded"
    );
}

// The cancel-replace's answer is lost. The new order is looked up by its
// client ID until it shows; nothing is sent again.
fn a_lost_answer_is_looked_up_and_never_sent_again<B: Backend>(backend: &B) {
    let store = backend.open();
    let clock = Manual::at(T);
    let ledger = ExecutionLedger::new(&store, &clock);
    let fixture = Fixture::new();
    let venue = SpotVenue::new(&store, &fixture.scope);
    venue.answers("venue:7", vec![Ok(resting(OrderStatus::New, "0"))]);
    venue.on_cancel_replace(Err(ExchangeErrorKind::OutcomeUnknown));
    // The operation is numbered 1 in a fresh store, so its ID is known.
    let id = quantforge::SpotClientOrderId::new(
        quantforge::SpotOrderLeg::Replacement,
        "store-of-the-tests",
        1,
    );
    venue.answers(
        &format!("client:{id}"),
        vec![
            Err(ExchangeErrorKind::UnknownOrder),
            Ok(limit_order(
                "8",
                id.as_str(),
                Side::Buy,
                OrderStatus::New,
                "0",
            )),
        ],
    );
    let replaced = block_on(ledger.replace_spot(signed(&venue), &fixture.ask("49000", "1"), QUICK))
        .expect("reconciled");

    assert_eq!(state(&replaced), SpotReplaceState::Accepted);
    assert_eq!(new_client_id(&replaced), id.as_str());
    assert_eq!(venue.sent(), ["cancel_replace"], "sent once");
    assert_eq!(
        events(&store),
        [
            EventKind::OrderSubmitted,
            EventKind::OutcomeUnknown,
            EventKind::OrderSettled
        ]
    );
}

// Lost, never found, and the original cancelled: the cancel took effect
// and the new order did not.
fn a_lost_answer_never_found_beside_a_cancelled_original_is_partially_applied<B: Backend>(
    backend: &B,
) {
    let store = backend.open();
    let clock = Manual::at(T);
    let ledger = ExecutionLedger::new(&store, &clock);
    let fixture = Fixture::new();
    let venue = SpotVenue::new(&store, &fixture.scope);
    venue.answers(
        "venue:7",
        vec![
            Ok(resting(OrderStatus::New, "0")),
            Ok(resting(OrderStatus::Canceled, "0")),
        ],
    );
    venue.on_cancel_replace(Err(ExchangeErrorKind::OutcomeUnknown));
    let replaced = block_on(ledger.replace_spot(signed(&venue), &fixture.ask("49000", "1"), QUICK))
        .expect("reconciled");

    assert_eq!(state(&replaced), SpotReplaceState::PartiallyApplied);
    assert_eq!(venue.sent(), ["cancel_replace"], "sent once");
    let orders = store
        .orders(replaced.operation.record.id())
        .expect("the orders");
    assert_eq!(orders[0].record.phase(), OrderPhase::Refused);
}

/// Starts a replacement whose cancel-replace never answers, and drops it
/// once the request has left: what a process that dies there leaves.
fn crashed_while_sending<B: Backend>(backend: &B, clock: &Manual, fixture: &Fixture) {
    let store = backend.open();
    let ledger = ExecutionLedger::new(&store, clock);
    let venue = SpotVenue::new(&store, &fixture.scope);
    venue.answers("venue:7", vec![Ok(resting(OrderStatus::New, "0"))]);
    venue.stalls();
    let cut = block_on(async {
        tokio::time::timeout(
            std::time::Duration::from_millis(200),
            ledger.replace_spot(signed(&venue), &fixture.ask("49000", "1"), QUICK),
        )
        .await
    });
    assert!(cut.is_err(), "the replacement never finished");
    assert_eq!(venue.sent(), ["cancel_replace"]);
    assert_eq!(venue.recorded_first(), [true]);
}

// Whoever starts next finds the replacement pending, asks the venue for
// its new order by the client ID recorded for it, and sends nothing.
fn a_replacement_found_after_a_restart_is_settled_by_queries<B: Backend>(backend: &B) {
    let clock = Manual::at(T);
    let fixture = Fixture::new();
    crashed_while_sending(backend, &clock, &fixture);

    let store = backend.open();
    let ledger = ExecutionLedger::new(&store, &clock);
    let [held] = store
        .unsettled_replacements()
        .expect("a read")
        .try_into()
        .expect("one unsettled replacement");
    let id = held
        .record
        .replacement()
        .and_then(|replacement| replacement.replacement())
        .and_then(OrderRef::client_order_id)
        .expect("its new order, recorded before the request")
        .to_string();
    let venue = SpotVenue::new(&store, &fixture.scope);

    // Too soon to conclude anything from an order not found: its outcome
    // is unknown, and nothing is sent.
    let unknown = block_on(ledger.resume_replacement(signed(&venue), &held, QUICK)).expect("asked");
    assert_eq!(state(&unknown), SpotReplaceState::OutcomeUnknown);
    let note = unknown.note.clone().expect("a note");
    assert!(
        note.contains(&format!("the new order {id} is not found yet")),
        "{note}"
    );
    let soon = Lookup {
        window_ms: 60_000,
        pause_ms: 0,
        final_only: false,
    };

    // It shows: the replacement took effect.
    venue.answers(
        &format!("client:{id}"),
        vec![Ok(limit_order("8", &id, Side::Buy, OrderStatus::New, "0"))],
    );
    let found = block_on(ledger.resume_replacement(signed(&venue), &unknown.operation, soon))
        .expect("asked");
    assert_eq!(state(&found), SpotReplaceState::Accepted);
    assert!(venue.sent().is_empty(), "nothing sent: {:?}", venue.sent());
    assert!(store.unsettled_replacements().expect("a read").is_empty());
}

// Past the propagation window, no new order and the original cancelled:
// the cancel took effect and the new order never did.
fn a_restart_long_after_finds_a_cancel_without_its_new_order<B: Backend>(backend: &B) {
    let clock = Manual::at(T);
    let fixture = Fixture::new();
    crashed_while_sending(backend, &clock, &fixture);
    let store = backend.open();
    let ledger = ExecutionLedger::new(&store, &clock);
    let [held] = store
        .unsettled_replacements()
        .expect("a read")
        .try_into()
        .expect("one unsettled replacement");
    let venue = SpotVenue::new(&store, &fixture.scope);
    venue.answers("venue:7", vec![Ok(resting(OrderStatus::Canceled, "0"))]);
    clock.advance(60_000);
    let settled = block_on(ledger.resume_replacement(signed(&venue), &held, Lookup::PROPAGATION))
        .expect("asked");
    assert_eq!(state(&settled), SpotReplaceState::PartiallyApplied);
    let note = settled.note.expect("a note");
    assert!(
        note.starts_with("the order is CANCELED, and no new order"),
        "{note}"
    );
    assert!(venue.sent().is_empty());
}

// A controlled replacement may send its new order up to a window after its
// record, and the order may reach the books a window after that: a resume
// takes a new order not found as never placed only two windows after the
// record.
fn a_resume_takes_a_new_order_as_never_placed_only_two_windows_after_its_record<B: Backend>(
    backend: &B,
) {
    let clock = Manual::at(T);
    let fixture = Fixture::new();
    crashed_while_sending(backend, &clock, &fixture);
    let store = backend.open();
    let ledger = ExecutionLedger::new(&store, &clock);
    let [held] = store
        .unsettled_replacements()
        .expect("a read")
        .try_into()
        .expect("one unsettled replacement");
    let venue = SpotVenue::new(&store, &fixture.scope);
    venue.answers("venue:7", vec![Ok(resting(OrderStatus::Canceled, "0"))]);

    clock.advance(59_999);
    let early = block_on(ledger.resume_replacement(signed(&venue), &held, Lookup::PROPAGATION))
        .expect("asked");
    assert_eq!(state(&early), SpotReplaceState::OutcomeUnknown);
    let note = early.note.clone().expect("a note");
    assert!(note.contains("is not found yet"), "{note}");

    clock.advance(1);
    let settled =
        block_on(ledger.resume_replacement(signed(&venue), &early.operation, Lookup::PROPAGATION))
            .expect("asked");
    assert_eq!(state(&settled), SpotReplaceState::PartiallyApplied);
    assert!(venue.sent().is_empty(), "nothing sent: {:?}", venue.sent());
}

// An original that expired is named as it read, never as cancelled: the
// replacement did not cancel it.
fn a_restart_long_after_names_the_original_as_it_reads<B: Backend>(backend: &B) {
    let clock = Manual::at(T);
    let fixture = Fixture::new();
    crashed_while_sending(backend, &clock, &fixture);
    let store = backend.open();
    let ledger = ExecutionLedger::new(&store, &clock);
    let [held] = store
        .unsettled_replacements()
        .expect("a read")
        .try_into()
        .expect("one unsettled replacement");
    let venue = SpotVenue::new(&store, &fixture.scope);
    venue.answers("venue:7", vec![Ok(resting(OrderStatus::Expired, "0"))]);
    clock.advance(60_000);
    let settled = block_on(ledger.resume_replacement(signed(&venue), &held, Lookup::PROPAGATION))
        .expect("asked");
    assert_eq!(state(&settled), SpotReplaceState::PartiallyApplied);
    let note = settled.note.expect("a note");
    assert!(
        note.starts_with("the order is EXPIRED, and no new order"),
        "{note}"
    );
    assert!(!note.contains("cancelled"), "{note}");
}

// The same command again while the first is unsettled resumes the first,
// and sends nothing new.
fn a_second_command_for_an_order_being_replaced_resumes_the_first<B: Backend>(backend: &B) {
    let clock = Manual::at(T);
    let fixture = Fixture::new();
    crashed_while_sending(backend, &clock, &fixture);
    let store = backend.open();
    let ledger = ExecutionLedger::new(&store, &clock);
    let venue = SpotVenue::new(&store, &fixture.scope);
    venue.answers("venue:7", vec![Ok(resting(OrderStatus::New, "0"))]);
    clock.advance(60_000);
    let again = block_on(ledger.replace_spot(signed(&venue), &fixture.ask("49000", "1"), QUICK))
        .expect("resumed");
    assert_eq!(
        state(&again),
        SpotReplaceState::Rejected,
        "neither took effect"
    );
    assert!(again.resumed, "the first was resumed in its place");
    let note = again.note.expect("a note");
    assert!(note.contains("was already replacing this order"), "{note}");
    assert!(venue.sent().is_empty(), "nothing new: {:?}", venue.sent());
    let operation = again.operation.record.id();
    assert_eq!(operation.get(), 1, "the first operation, and no second one");
}

// The first took effect: the second command's answer is the first's, and
// says it was resumed, since its own terms were never sent.
fn a_second_command_finding_the_first_accepted_says_it_resumed_the_first<B: Backend>(backend: &B) {
    let clock = Manual::at(T);
    let fixture = Fixture::new();
    crashed_while_sending(backend, &clock, &fixture);
    let store = backend.open();
    let ledger = ExecutionLedger::new(&store, &clock);
    let [held] = store
        .unsettled_replacements()
        .expect("a read")
        .try_into()
        .expect("one unsettled replacement");
    let id = held
        .record
        .replacement()
        .and_then(|replacement| replacement.replacement())
        .and_then(OrderRef::client_order_id)
        .expect("its new order")
        .to_string();
    let venue = SpotVenue::new(&store, &fixture.scope);
    venue.answers(
        &format!("client:{id}"),
        vec![Ok(limit_order("9", &id, Side::Buy, OrderStatus::New, "0"))],
    );
    let again = block_on(ledger.replace_spot(signed(&venue), &fixture.ask("48000", "2"), QUICK))
        .expect("resumed");
    assert_eq!(state(&again), SpotReplaceState::Accepted);
    assert!(again.resumed, "the terms asked for were not sent");
    assert!(venue.sent().is_empty(), "nothing new: {:?}", venue.sent());
}

// The cancel took effect, and the original reads back without its fills:
// what is left to place cannot be told, so nothing is, and the change is
// partially applied, never a refusal that claims nothing was sent.
fn a_cancel_whose_fills_go_unreported_places_nothing_and_is_partially_applied<B: Backend>(
    backend: &B,
) {
    let store = backend.open();
    let clock = Manual::at(T);
    let ledger = ExecutionLedger::new(&store, &clock);
    let fixture = Fixture::new();
    let venue = SpotVenue::new(&store, &fixture.scope);
    let mut unreported = resting(OrderStatus::Canceled, "0.4");
    unreported.executed_qty = None;
    venue.answers(
        "venue:7",
        vec![
            Ok(resting(OrderStatus::PartiallyFilled, "0.4")),
            Ok(unreported),
        ],
    );
    venue.on_cancel(Ok(resting(OrderStatus::Canceled, "0.4")));
    let replaced =
        block_on(ledger.replace_spot(signed(&venue), &fixture.ask("49000", "0.8"), QUICK))
            .expect("answered");

    assert_eq!(state(&replaced), SpotReplaceState::PartiallyApplied);
    assert_eq!(venue.sent(), ["cancel"], "no new order");
    let note = replaced.note.expect("a note");
    assert!(
        note.contains("the order was cancelled, and the venue did not report what it filled"),
        "{note}"
    );
    assert!(store.unsettled_replacements().expect("a read").is_empty());
}

fn what_cannot_be_replaced_is_refused_before_anything_is_recorded<B: Backend>(backend: &B) {
    let store = backend.open();
    let clock = Manual::at(T);
    let ledger = ExecutionLedger::new(&store, &clock);
    let fixture = Fixture::new();
    let venue = SpotVenue::new(&store, &fixture.scope);
    venue.answers("venue:7", vec![Ok(resting(OrderStatus::Filled, "1"))]);
    let filled = block_on(ledger.replace_spot(signed(&venue), &fixture.ask("49000", "1"), QUICK))
        .expect_err("refused");
    assert_eq!(
        filled.to_string(),
        "order 7 is FILLED, so there is nothing to replace; nothing was sent"
    );

    let venue = SpotVenue::new(&store, &fixture.scope);
    venue.answers("venue:7", vec![Ok(resting(OrderStatus::New, "0"))]);
    venue.holds(&[("USDT", "1000", "500")]);
    let poor = block_on(ledger.replace_spot(signed(&venue), &fixture.ask("49000", "1"), QUICK))
        .expect_err("refused");
    assert!(matches!(poor, LedgerError::NotSent(_)), "{poor:?}");
    assert_eq!(
        poor.to_string(),
        "insufficient balance: the order needs 49000 USDT, and the account holds 1000 free \
         and 500 locked, which a cancel may release; nothing was sent"
    );

    let tiny =
        block_on(ledger.replace_spot(signed(&venue), &fixture.ask("49000", "0.00001"), QUICK))
            .expect_err("refused");
    assert!(
        tiny.to_string()
            .starts_with("replacement 0.49 is below BTCUSDT's minimum notional of 5"),
        "{tiny}"
    );
    assert!(venue.sent().is_empty());
    assert!(store.unsettled_replacements().expect("a read").is_empty());
    assert!(
        store
            .operation(quantforge::model::OperationId::new(1).expect("an id"))
            .expect("a read")
            .is_none(),
        "nothing recorded"
    );
}

on_each_backend!(
    both_halves_taking_effect,
    a_cancel_beside_a_refused_new_order_is_partially_applied,
    a_failed_cancel_places_nothing,
    a_part_filled_original_is_cancelled_then_replaced_by_what_is_left,
    a_cancel_replace_a_window_after_its_record_is_not_sent,
    a_new_order_a_window_after_its_record_is_not_sent,
    a_change_its_fills_already_meet_cancels_the_rest_and_places_nothing,
    a_lost_answer_is_looked_up_and_never_sent_again,
    a_lost_answer_never_found_beside_a_cancelled_original_is_partially_applied,
    a_replacement_found_after_a_restart_is_settled_by_queries,
    a_restart_long_after_finds_a_cancel_without_its_new_order,
    a_resume_takes_a_new_order_as_never_placed_only_two_windows_after_its_record,
    a_restart_long_after_names_the_original_as_it_reads,
    a_second_command_for_an_order_being_replaced_resumes_the_first,
    a_second_command_finding_the_first_accepted_says_it_resumed_the_first,
    a_cancel_whose_fills_go_unreported_places_nothing_and_is_partially_applied,
    what_cannot_be_replaced_is_refused_before_anything_is_recorded,
);
