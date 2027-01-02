//! The monitor of one profile's account (`docs/futures-monitor.md`), on
//! each backend, against an account `monitor_venue` plays in memory: what
//! a monitor that starts holds back, what a lost, a restored and a quiet
//! stream do to a position's entries, what is recorded and told of a
//! position changed and closed by hand, a position that is nobody's shown
//! and left alone, a reading that fails and one another writer's lease
//! holds up, and the same symbol on two accounts kept apart.

use std::sync::Arc;
use std::time::Duration;

use quantforge::automation::{
    Difference, Evidence, ExecutionLedger, Hold, Monitor, MonitorError, Monitors, Ownership,
};
use quantforge::model::execution::{EventKind, LeaseHolder, OutboxEvent};
use quantforge::model::futures::{
    ConnectionChange, Exposure, FuturesFill, FuturesOrderStatus, Liquidation, LiquidationGap,
    MarginMode, OrderOrigin, PoolScope, PositionCycleId, PositionSnapshot, PositionUpdate,
    PriceProtection, PrivateEventKind, ProfileIdentity, ProfilePolicy, RecordSource, StopOrder,
    StopRef, StopScope, StopStatus, TriggerBasis, WalletCause, WalletUpdate,
};
use quantforge::model::{
    Asset, InstrumentId, Leverage, Money, PositionSide, Price, Quantity, VenueAlgoId, VenueOrderId,
    VenueTradeId,
};
use quantforge::ports::Clock;
use quantforge::{ExecutionStore, PolicyStore, Side, StoreControl};
use rust_decimal::Decimal;
use serde_json::json;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep};

use crate::fixtures::{Line, line, reported};
use crate::monitor_venue::{Played, QUIET_MS};
use crate::orders::started;
use crate::support::{Backend, Manual, T, block_on, on_each_backend};

/// Long enough for anything on this machine to happen.
const BOUND: Duration = Duration::from_secs(20);

fn holder(name: &str) -> LeaseHolder {
    LeaseHolder::new(name).expect("a holder")
}

fn decimal(text: &str) -> Decimal {
    Decimal::from_str_exact(text).expect("a decimal")
}

fn usdt(amount: &str) -> Money {
    Money::new(decimal(amount), Asset::new("USDT").expect("an asset"))
}

/// What `line`'s account holds on its instrument: `size` on `side`,
/// entered at `entry`.
fn holding(line: &Line, side: PositionSide, size: &str, entry: &str) -> PositionSnapshot {
    let size = Quantity::for_category(line.identity.category(), decimal(size)).expect("a quantity");
    PositionSnapshot {
        instrument: line.instrument(),
        exposure: Some(Exposure {
            side,
            size,
            entry_price: Price::new(decimal(entry)).expect("a price"),
        }),
        notional: Some(usdt("1025.9274")),
        leverage: Leverage::new(Decimal::from(5)).expect("a leverage"),
        margin_mode: MarginMode::Cross,
        mark_price: Some(Price::new(decimal("234.23")).expect("a price")),
        liquidation: Liquidation::Unavailable(LiquidationGap::ReportedZero),
        unrealized_pnl: Some(usdt("-0.0876")),
        margin: Some(usdt("205.18548")),
        observed_at_ms: 0,
    }
}

/// A fill of an order that is none of the store's, as the venue's trade
/// records list it.
fn by_hand(line: &Line, trade: &str, side: Side, quantity: &str, time_ms: i64) -> FuturesFill {
    FuturesFill {
        trade_id: VenueTradeId::new(trade).expect("a trade id"),
        venue_order_id: VenueOrderId::new("7700000001").expect("an order id"),
        client_id: None,
        instrument: line.instrument(),
        origin: OrderOrigin::Client,
        side,
        price: Price::new(decimal("236.10")).expect("a price"),
        quantity: Quantity::for_category(line.identity.category(), decimal(quantity))
            .expect("a quantity"),
        fee: usdt("0.0472"),
        realized_pnl: Some(usdt("3.7")),
        time_ms,
        source: RecordSource::Query,
    }
}

/// A stop the account's operator placed, which covers all of a `side`
/// position on `instrument`.
fn operators_stop(instrument: &InstrumentId, side: PositionSide, at_ms: i64) -> StopOrder {
    StopOrder {
        stop: StopRef::Algo {
            algo_id: VenueAlgoId::new("4400000009").expect("an algo id"),
            client_id: Some("web_stop_1".to_string()),
        },
        instrument: instrument.clone(),
        position_side: side,
        trigger_price: Price::new(decimal("251.00")).expect("a price"),
        basis: Some(TriggerBasis::Mark),
        price_protection: PriceProtection::Disabled,
        scope: StopScope::WholePosition,
        status: StopStatus::Active,
        triggered_order: None,
        updated_at_ms: at_ms,
    }
}

fn moved(instrument: &InstrumentId) -> PrivateEventKind {
    PrivateEventKind::Position(Box::new(PositionUpdate {
        instrument: instrument.clone(),
        side: None,
        size: None,
        entry_price: None,
        unrealized_pnl: None,
    }))
}

fn connection(change: ConnectionChange) -> PrivateEventKind {
    PrivateEventKind::Connection(change)
}

/// An entry of `line`'s profile filled whole, 4.38 at 234.25, as its
/// executor leaves it: its order recorded before it was sent and settled
/// by the venue's evidence, and the cycle its first fill opened. The
/// venue holds the trade too.
fn opened<S: ExecutionStore + StoreControl>(
    store: &S,
    clock: &Manual,
    line: &Line,
    venue: &Played,
) -> PositionCycleId {
    clock.set(T + 6_000);
    let ledger = ExecutionLedger::new(store, clock);
    let entry = started(store, &ledger, line, "entry", "trend", 0);
    let lease = line.lease(store, "executor-a", T + 7_000);
    let pool = PoolScope::Asset(Asset::new("USDT").expect("an asset"));
    let revision = store
        .pool(line.identity.account_ref(), &pool)
        .expect("the pool")
        .revision;
    clock.set(T + 8_000);
    let held = line.reservation(entry.operation, "205.18548", T + 8_000);
    let sent = ledger
        .record_attempt(
            &lease.fence(),
            &entry.intent,
            &entry.id,
            Some((held, revision)),
        )
        .expect("recorded");
    clock.set(T + 9_500);
    let whole = reported(line, &entry.id, FuturesOrderStatus::Filled, "4.38", "4.38");
    let fill = line.fill("1001", &entry.id, "4.38", "234.25", entry.operation, None);
    let fills = [fill.fill().clone()];
    let settled = ledger.settle(
        &lease.fence(),
        &sent,
        Evidence::Order {
            order: &whole,
            fills: &fills,
        },
    );
    let cycle = settled.expect("settled").record.cycle().expect("a cycle");
    assert!(store.release_lease(&lease.fence()).expect("released"));
    venue.fills.lock().expect("the fills").extend(fills);
    cycle
}

/// The events of `kind` the outbox holds, oldest first.
fn told(store: &impl ExecutionStore, kind: EventKind) -> Vec<OutboxEvent> {
    let pending = store.pending_events(1_000).expect("the events");
    pending
        .into_iter()
        .map(|event| event.record)
        .filter(|event| event.kind() == kind)
        .collect()
}

fn fact<'e>(event: &'e OutboxEvent, name: &str) -> &'e str {
    event
        .facts()
        .get(name)
        .unwrap_or_else(|| panic!("{} states no {name}: {:?}", event.kind(), event.facts()))
}

/// One account and its monitor's clock, ready at `T + 20 s`.
struct Account {
    line: Line,
    clock: Arc<Manual>,
    venue: Arc<Played>,
}

impl Account {
    fn of(line: Line) -> Self {
        let clock = Arc::new(Manual::at(T + 6_000));
        let venue = Played::new(&line.identity, clock.clone());
        Self { line, clock, venue }
    }

    fn monitor<'a>(&'a self, store: &'a dyn ExecutionStore, name: &str) -> Monitor<'a> {
        let clock: &dyn Clock = self.clock.as_ref();
        Monitor::new(
            store,
            clock,
            self.line.identity.clone(),
            holder(name),
            self.venue.ports(),
        )
        .expect("a monitor")
    }

    /// The stream comes up, and the monitor hears it.
    async fn connect(&self, monitor: &Monitor<'_>) {
        self.venue.push(connection(ConnectionChange::Connected));
        monitor.listen().await.expect("the stream is up");
    }
}

// A process that starts knows nothing: every entry waits for the stream,
// and then for a reading that began after it came up. The reading shows
// the position whole, and sends nothing.
fn a_monitor_that_starts_holds_every_entry_until_its_stream_is_up_and_its_account_was_read<
    B: Backend,
>(
    backend: &B,
) {
    let store = backend.open();
    store.activate(T).expect("activated");
    let account = Account::of(line("binance linear"));
    let cycle = opened(&store, &account.clock, &account.line, &account.venue);
    let (sol, btc) = (
        account.line.instrument(),
        account.line.trading("BTCUSDT").instrument(),
    );
    account.clock.set(T + 20_000);
    let held = holding(&account.line, PositionSide::Long, "4.38", "234.25");
    account.venue.holds(&sol, Some(held));
    block_on(async {
        let monitor = account
            .monitor(&store, "monitor-a")
            .watching([btc.clone()])
            .expect("watched");
        assert_eq!(monitor.hold(&sol), Some(Hold::StreamDown));
        assert!(monitor.view().stale && monitor.view().positions.is_empty());

        account.connect(&monitor).await;
        assert_eq!(monitor.hold(&sol), Some(Hold::Unreconciled));
        account.clock.set(T + 21_000);
        let pass = monitor.reconcile().await;
        assert!(pass.whole && pass.unread.is_empty(), "{:?}", pass.unread);
        let read: Vec<&str> = pass
            .read
            .iter()
            .map(|(instrument, _)| instrument.symbol.as_str())
            .collect();
        assert_eq!(
            read,
            ["BTCUSDT", "SOLUSDT"],
            "what it may enter, and what is held"
        );
        assert_eq!(monitor.hold(&sol), None);
        assert_eq!(monitor.hold(&btc), None, "flat, and read to be");

        let view = monitor.view();
        assert!(!view.stale);
        assert_eq!(view.profile, account.line.identity);
        let balances = view.balances.as_ref().expect("the balances");
        assert_eq!(balances.observed_at_ms, T + 21_000);
        let shown = view.position(&sol).expect("the position");
        assert_eq!(shown.ownership, Ownership::Owned(cycle));
        assert!(!shown.ownership.is_read_only());
        let snapshot = shown.snapshot.as_ref().expect("a snapshot");
        let exposure = snapshot.exposure.expect("held");
        assert_eq!(
            (
                exposure.side,
                exposure.size.to_string(),
                exposure.size.unit(),
                exposure.entry_price.to_string(),
            ),
            (
                PositionSide::Long,
                "4.38".to_string(),
                "base quantity",
                "234.25".to_string()
            )
        );
        assert_eq!(snapshot.observed_at_ms, T + 21_000);
        assert_eq!(shown.read_at_ms, Some(T + 21_000));
        // What the venue gave no liquidation price for stays without one.
        assert_eq!(
            snapshot.liquidation.to_string(),
            "N/A (the venue reports none)"
        );
        assert_eq!(shown.hold, None);
        let flat = view.position(&btc).expect("the watched instrument");
        assert_eq!(flat.ownership, Ownership::Flat);
        assert!(!flat.is_held());
        let unrealized = view.unrealized().expect("a total for each asset");
        assert_eq!(unrealized.len(), 1);
        assert_eq!(unrealized[0].total, usdt("-0.0876"));
        assert_eq!(unrealized[0].unreported, 0);
        assert_eq!(account.venue.sent(), Vec::<String>::new());
    });
}

// ADR 0002 §10: a position no cycle is of is shown read-only and holds
// its instrument's entries back. Nothing of it is written, and the outbox
// is told once it stood for two readings, and once more when it is gone.
fn a_position_that_is_nobodys_is_shown_read_only_holds_its_entries_and_is_told_once_it_stands<
    B: Backend,
>(
    backend: &B,
) {
    let store = backend.open();
    store.activate(T).expect("activated");
    let account = Account::of(line("binance linear"));
    let sol = account.line.instrument();
    account.clock.set(T + 20_000);
    let held = holding(&account.line, PositionSide::Short, "3", "240.00");
    account.venue.holds(&sol, Some(held));
    let stop = operators_stop(&sol, PositionSide::Short, T + 15_000);
    account.venue.stops.lock().expect("the stops").push(stop);
    block_on(async {
        let monitor = account.monitor(&store, "monitor-a");
        account.connect(&monitor).await;
        account.clock.set(T + 21_000);
        let pass = monitor.reconcile().await;
        let [(_, read)] = pass.read.as_slice() else {
            panic!("the one position the account holds: {:?}", pass.read);
        };
        assert_eq!(read.differences, [Difference::UnownedPosition]);
        assert_eq!(
            (read.cycle, read.unowned_stops, read.open_stops),
            (None, 1, 1)
        );
        assert_eq!(monitor.hold(&sol), Some(Hold::Differs));
        let view = monitor.view();
        let shown = view.position(&sol).expect("the position");
        assert_eq!(shown.ownership, Ownership::Unowned);
        assert!(shown.ownership.is_read_only());
        assert_eq!(shown.hold, Some(Hold::Differs));
        let covering = shown.stop.as_ref().expect("the operator's stop");
        assert_eq!(covering.trigger_price.to_string(), "251.00");
        assert_eq!(
            shown.protection, None,
            "no cycle, so no protection of the store's"
        );
        assert!(told(&store, EventKind::PositionDiffers).is_empty());
        assert!(store.open_cycles().expect("a read").is_empty());

        // A second reading finds it again: it stands, and is told once.
        for at_ms in [T + 22_000, T + 23_000] {
            account.clock.set(at_ms);
            monitor.ask_account();
            monitor.reconcile().await;
        }
        let differs = told(&store, EventKind::PositionDiffers);
        let [event] = differs.as_slice() else {
            panic!("told once: {differs:?}");
        };
        assert_eq!(event.instrument(), Some(&sol));
        assert_eq!(fact(event, "differences"), "unowned_position");
        assert_eq!(
            (
                fact(event, "side"),
                fact(event, "size"),
                fact(event, "since_ms")
            ),
            ("short", "3", (T + 21_000).to_string().as_str())
        );

        // Its operator closes it: the event asks for a reading, which
        // finds the account and the store in step again.
        account.clock.set(T + 30_000);
        account.venue.holds(&sol, None);
        account.venue.stops.lock().expect("the stops").clear();
        account.venue.push(moved(&sol));
        monitor.listen().await.expect("an event");
        assert_eq!(monitor.hold(&sol), Some(Hold::Unreconciled));
        account.clock.set(T + 31_000);
        monitor.reconcile().await;
        assert_eq!(monitor.hold(&sol), None);
        assert_eq!(
            monitor.view().position(&sol).expect("shown").ownership,
            Ownership::Flat
        );
        assert_eq!(told(&store, EventKind::PositionInStep).len(), 1);
        assert_eq!(account.venue.sent(), Vec::<String>::new());
    });
}

// ADR 0002 §10: a reduction by hand keeps the cycle, and is recorded and
// told with the trade it was; a close by hand ends the cycle as `manual`,
// and what it made is read on until it is final.
fn a_position_reduced_and_then_closed_by_hand_is_recorded_and_told_with_its_cycle<B: Backend>(
    backend: &B,
) {
    let store = backend.open();
    store.activate(T).expect("activated");
    let account = Account::of(line("binance linear"));
    let cycle = opened(&store, &account.clock, &account.line, &account.venue);
    let sol = account.line.instrument();
    account.clock.set(T + 20_000);
    block_on(async {
        let monitor = account.monitor(&store, "monitor-a");
        // Sold by hand while nothing ran: no event ever told of it.
        let reduced = by_hand(&account.line, "1002", Side::Sell, "2", T + 15_000);
        account.venue.fills.lock().expect("the fills").push(reduced);
        let left = holding(&account.line, PositionSide::Long, "2.38", "234.25");
        account.venue.holds(&sol, Some(left));
        account.connect(&monitor).await;
        account.clock.set(T + 21_000);
        let pass = monitor.reconcile().await;
        let [(_, read)] = pass.read.as_slice() else {
            panic!("the one position: {:?}", pass.read);
        };
        assert_eq!(read.differences, [Difference::ManualReduction]);
        assert_eq!((read.cycle, read.recorded.fills), (Some(cycle), 1));
        assert_eq!(monitor.hold(&sol), None, "recorded, it is the cycle's own");
        let changed = told(&store, EventKind::PositionChanged);
        let [event] = changed.as_slice() else {
            panic!("told with its fill: {changed:?}");
        };
        assert_eq!(event.cycle(), Some(cycle));
        assert_eq!(
            (
                fact(event, "change"),
                fact(event, "trade_id"),
                fact(event, "side"),
                fact(event, "quantity"),
                fact(event, "unit"),
                fact(event, "price"),
            ),
            (
                "manual_reduction",
                "1002",
                "SELL",
                "2",
                "base quantity",
                "236.10"
            )
        );

        // The same account read again records and tells nothing twice.
        account.clock.set(T + 22_000);
        monitor.ask_account();
        let again = monitor.reconcile().await;
        assert_eq!(again.read[0].1.recorded.fills, 0);
        assert_eq!(told(&store, EventKind::PositionChanged).len(), 1);

        // The rest is sold by hand, and this time the stream says so.
        account.clock.set(T + 30_000);
        let closing = by_hand(&account.line, "1003", Side::Sell, "2.38", T + 29_000);
        account.venue.fills.lock().expect("the fills").push(closing);
        account.venue.holds(&sol, None);
        account.venue.push(moved(&sol));
        monitor.listen().await.expect("an event");
        account.clock.set(T + 31_000);
        let pass = monitor.reconcile().await;
        assert!(!pass.whole, "an event asks for its own position alone");
        let closed = told(&store, EventKind::CycleClosed);
        let [event] = closed.as_slice() else {
            panic!("a cycle closes once: {closed:?}");
        };
        assert_eq!(
            (fact(event, "reason"), fact(event, "side"), event.cycle()),
            ("manual", "long", Some(cycle))
        );
        assert_eq!(fact(event, "accounting"), "provisional");
        assert!(
            store
                .open_cycle(&account.line.key())
                .expect("a read")
                .is_none()
        );
        assert_eq!(
            monitor.view().position(&sol).expect("shown").ownership,
            Ownership::Flat
        );
        assert_eq!(monitor.hold(&sol), None);

        // A closed cycle that is not final is taken up with the account.
        account.clock.set(T + 32_000);
        monitor.ask_account();
        let pass = monitor.reconcile().await;
        let [(settled, _)] = pass.settled.as_slice() else {
            panic!("the closed cycle's ledger is read on: {:?}", pass.settled);
        };
        assert_eq!(*settled, cycle);
        assert_eq!(account.venue.sent(), Vec::<String>::new());
    });
}

// ADR 0002 §11: the loss and the restoration of a connection are both
// told, entries wait while it is gone, and what moved meanwhile is read
// back before they go on.
fn a_lost_stream_holds_entries_and_a_restored_one_is_read_back_before_they_go_on<B: Backend>(
    backend: &B,
) {
    let store = backend.open();
    store.activate(T).expect("activated");
    let account = Account::of(line("binance linear"));
    let cycle = opened(&store, &account.clock, &account.line, &account.venue);
    let sol = account.line.instrument();
    account.clock.set(T + 20_000);
    let held = holding(&account.line, PositionSide::Long, "4.38", "234.25");
    account.venue.holds(&sol, Some(held));
    block_on(async {
        let monitor = account.monitor(&store, "monitor-a");
        account.connect(&monitor).await;
        account.clock.set(T + 21_000);
        monitor.reconcile().await;
        assert_eq!(monitor.hold(&sol), None);
        assert!(told(&store, EventKind::StreamRestored).is_empty());

        account.clock.set(T + 30_000);
        account.venue.push(connection(ConnectionChange::Lost));
        monitor.listen().await.expect("the loss");
        assert_eq!(monitor.hold(&sol), Some(Hold::StreamDown));
        let lost = told(&store, EventKind::StreamLost);
        let [event] = lost.as_slice() else {
            panic!("a loss is told: {lost:?}");
        };
        assert_eq!(
            (fact(event, "loss"), fact(event, "at_ms")),
            ("broken", (T + 30_000).to_string().as_str())
        );
        // A reading made while the stream is down keeps the store in
        // step, and makes nothing ready.
        account.clock.set(T + 31_000);
        monitor.ask_account();
        monitor.reconcile().await;
        assert_eq!(monitor.hold(&sol), Some(Hold::StreamDown));

        // Sold by hand while the stream was down.
        let reduced = by_hand(&account.line, "1002", Side::Sell, "2", T + 33_000);
        account.venue.fills.lock().expect("the fills").push(reduced);
        let left = holding(&account.line, PositionSide::Long, "2.38", "234.25");
        account.venue.holds(&sol, Some(left));
        account.clock.set(T + 40_000);
        account.venue.push(connection(ConnectionChange::Restored));
        monitor.listen().await.expect("the restoration");
        assert_eq!(monitor.hold(&sol), Some(Hold::Unreconciled));
        let restored = told(&store, EventKind::StreamRestored);
        let [event] = restored.as_slice() else {
            panic!("a restoration is told: {restored:?}");
        };
        assert_eq!(
            (fact(event, "lost_at_ms"), fact(event, "down_ms")),
            ((T + 30_000).to_string().as_str(), "10000")
        );
        account.clock.set(T + 41_000);
        let pass = monitor.reconcile().await;
        assert!(pass.whole, "a stream that came up asks for the account");
        assert_eq!(pass.read[0].1.differences, [Difference::ManualReduction]);
        assert_eq!(monitor.hold(&sol), None);
        assert_eq!(store.fills(cycle).expect("the fills").len(), 2);
    });
}

// A stream that is connected and says nothing for longer than its venue
// keeps one quiet may have lost the account: its entries wait, and the
// view says so, until something comes on it again.
fn a_stream_gone_quiet_marks_the_account_stale_and_holds_its_entries<B: Backend>(backend: &B) {
    let store = backend.open();
    store.activate(T).expect("activated");
    let account = Account::of(line("binance linear"));
    let sol = account.line.instrument();
    account.clock.set(T + 20_000);
    block_on(async {
        let monitor = account
            .monitor(&store, "monitor-a")
            .watching([sol.clone()])
            .expect("watched");
        account.connect(&monitor).await;
        account.clock.set(T + 21_000);
        monitor.reconcile().await;
        assert_eq!(monitor.hold(&sol), None);

        account.clock.set(T + 20_000 + QUIET_MS);
        assert_eq!(
            monitor.hold(&sol),
            None,
            "as long as a venue keeps one quiet"
        );
        account.clock.advance(1);
        assert!(monitor.is_stale());
        assert_eq!(monitor.hold(&sol), Some(Hold::StreamStale));
        let view = monitor.view();
        assert!(view.stale);
        assert_eq!(
            view.position(&sol).expect("shown").hold,
            Some(Hold::StreamStale)
        );

        // A wallet that moved is something on the stream: it asks for no
        // position, and for the balances.
        let wallet = WalletUpdate {
            balance: usdt("15000"),
            available: None,
            change: None,
            cause: WalletCause::Other("TRANSFER".to_string()),
        };
        account
            .venue
            .push(PrivateEventKind::Wallet(Box::new(wallet)));
        monitor.listen().await.expect("an event");
        assert_eq!(monitor.hold(&sol), None);
        account.venue.asked();
        let pass = monitor.reconcile().await;
        assert!(!pass.whole && pass.read.is_empty());
        assert_eq!(account.venue.asked(), ["account"]);
    });
}

// A reading that fails decides nothing: the position stays to be read,
// its entries wait, and the view says why. A position another writer
// holds the lease of is not read until that writer lets it go.
fn a_position_that_cannot_be_read_stays_unreconciled_and_is_read_again<B: Backend>(backend: &B) {
    let store = backend.open();
    store.activate(T).expect("activated");
    let account = Account::of(line("binance linear"));
    opened(&store, &account.clock, &account.line, &account.venue);
    let sol = account.line.instrument();
    account.clock.set(T + 20_000);
    let held = holding(&account.line, PositionSide::Long, "4.38", "234.25");
    account.venue.holds(&sol, Some(held));
    block_on(async {
        let monitor = account
            .monitor(&store, "monitor-a")
            .watching([sol.clone()])
            .expect("watched");
        account.connect(&monitor).await;
        account.venue.down(true);
        account.clock.set(T + 21_000);
        let pass = monitor.reconcile().await;
        assert!(pass.read.is_empty());
        let unread: Vec<&str> = pass.unread.iter().map(|(what, _)| what.as_str()).collect();
        assert_eq!(unread, ["the balances", "the account's positions"]);
        assert_eq!(monitor.hold(&sol), Some(Hold::Unreconciled));

        // The venue answers again, and the account is still asked for.
        account.venue.down(false);
        // Its executor is at work on the position meanwhile.
        let lease = account.line.lease(&store, "executor-a", T + 22_000);
        account.clock.set(T + 22_000);
        let pass = monitor.reconcile().await;
        let [(what, why)] = pass.unread.as_slice() else {
            panic!("the leased position alone: {:?}", pass.unread);
        };
        assert_eq!(what, "SOLUSDT");
        assert!(why.contains("is leased to executor-a"), "{why}");
        assert_eq!(monitor.hold(&sol), Some(Hold::Unreconciled));
        let shown = monitor.view();
        let shown = shown.position(&sol).expect("shown");
        assert!(
            shown
                .unread
                .as_deref()
                .is_some_and(|why| why.contains("leased"))
        );
        let refused = monitor.read(&sol).await.expect_err("leased");
        assert!(matches!(refused, MonitorError::Leased { .. }), "{refused}");

        assert!(store.release_lease(&lease.fence()).expect("released"));
        account.clock.set(T + 23_000);
        let pass = monitor.reconcile().await;
        assert!(pass.unread.is_empty() && !pass.whole, "{:?}", pass.unread);
        assert_eq!(monitor.hold(&sol), None);
        let shown = monitor.view();
        assert_eq!(shown.position(&sol).expect("shown").unread, None);
        // The monitor gives each reading's lease back.
        let lease = store.lease(&account.line.key()).expect("a read");
        assert!(
            lease
                .as_ref()
                .is_none_or(|lease| lease.holder != holder("monitor-a")),
            "{lease:?}"
        );
    });
}

// A pass that is dropped before its end, as a host that stops waiting for
// a silent venue drops one, forgets nothing it was asked for: the next
// pass reads the whole account all the same.
fn a_pass_dropped_before_its_end_leaves_what_it_had_not_read_to_the_next<B: Backend>(backend: &B) {
    let store = backend.open();
    store.activate(T).expect("activated");
    let account = Account::of(line("binance linear"));
    let cycle = opened(&store, &account.clock, &account.line, &account.venue);
    let (sol, btc) = (
        account.line.instrument(),
        account.line.trading("BTCUSDT").instrument(),
    );
    account.clock.set(T + 20_000);
    let held = holding(&account.line, PositionSide::Long, "4.38", "234.25");
    account.venue.holds(&sol, Some(held));
    block_on(async {
        let monitor = account
            .monitor(&store, "monitor-a")
            .watching([btc.clone()])
            .expect("watched");
        account.connect(&monitor).await;
        // One position is named by an event of its own as well.
        account.venue.push(moved(&btc));
        monitor.listen().await.expect("an event");
        account.clock.set(T + 21_000);

        // The venue lists the positions and then says nothing more: the
        // pass is given up part-way, its first position not yet read.
        account.venue.silent(true);
        let given_up = tokio::time::timeout(Duration::from_millis(100), monitor.reconcile());
        assert!(given_up.await.is_err(), "a venue that never answers");
        assert_eq!(monitor.hold(&sol), Some(Hold::Unreconciled));
        assert_eq!(monitor.hold(&btc), Some(Hold::Unreconciled));

        account.venue.silent(false);
        account.clock.set(T + 22_000);
        let pass = monitor.reconcile().await;
        assert!(
            pass.whole && pass.unread.is_empty(),
            "the account is still asked for: {:?}",
            pass.unread
        );
        let read: Vec<&str> = pass
            .read
            .iter()
            .map(|(instrument, _)| instrument.symbol.as_str())
            .collect();
        assert_eq!(read, ["BTCUSDT", "SOLUSDT"]);
        assert_eq!((monitor.hold(&sol), monitor.hold(&btc)), (None, None));
        assert_eq!(
            monitor.view().position(&sol).expect("shown").ownership,
            Ownership::Owned(cycle)
        );
        // Nothing is left to ask for: the next pass reads nothing.
        let pass = monitor.reconcile().await;
        assert!(!pass.whole && pass.read.is_empty() && pass.unread.is_empty());
    });
}

/// `line`'s profile on another account of the same venue, under another
/// name.
fn second_account(line: &Line) -> Line {
    let identity = json!({
        "id": "second",
        "account_ref": {
            "venue": "Binance",
            "environment": "Demo",
            "venue_account_id": {"Venue": "9005678"},
        },
        "category": "Linear",
        "owner_tag": "m4n5b6",
    });
    let identity: ProfileIdentity = serde_json::from_value(identity).expect("an identity");
    Line {
        name: "binance linear, second account".to_string(),
        identity,
        ..line.clone()
    }
}

// The same symbol on two accounts, and the two lines of one account, are
// owned, monitored and held apart: each monitor reads its own account
// through its own ports, and refuses another's.
fn the_same_symbol_on_two_accounts_is_monitored_owned_and_held_apart<B: Backend>(backend: &B) {
    let store = backend.open();
    store.activate(T).expect("activated");
    let first = Account::of(line("binance linear"));
    let second = Account::of(second_account(&first.line));
    let inverse = Account::of(line("binance inverse").trading("BTCUSD_PERP"));
    let cycle = opened(&store, &first.clock, &first.line, &first.venue);
    let sol = first.line.instrument();
    assert_eq!(sol, second.line.instrument(), "one symbol on one line");
    for account in [&first, &second, &inverse] {
        account.clock.set(T + 20_000);
    }
    let held = holding(&first.line, PositionSide::Long, "4.38", "234.25");
    first.venue.holds(&sol, Some(held));
    // On the second account the same symbol is held short, by hand.
    let by_hand = holding(&second.line, PositionSide::Short, "3", "240.00");
    second.venue.holds(&sol, Some(by_hand));
    block_on(async {
        let (a, b) = (
            first.monitor(&store, "monitor-a"),
            second.monitor(&store, "monitor-b"),
        );
        for (account, monitor) in [(&first, &a), (&second, &b)] {
            account.connect(monitor).await;
            account.clock.set(T + 21_000);
            let pass = monitor.reconcile().await;
            assert!(pass.unread.is_empty(), "{:?}", pass.unread);
        }
        assert_eq!(a.hold(&sol), None);
        assert_eq!(b.hold(&sol), Some(Hold::Differs));
        let (shown_a, shown_b) = (a.view(), b.view());
        assert_eq!(
            shown_a.position(&sol).expect("shown").ownership,
            Ownership::Owned(cycle)
        );
        assert_eq!(
            shown_b.position(&sol).expect("shown").ownership,
            Ownership::Unowned
        );
        assert_ne!(shown_a.profile.account_ref(), shown_b.profile.account_ref());
        // The second account's reading wrote nothing of the first's cycle.
        assert_eq!(store.fills(cycle).expect("the fills").len(), 1);
        let open = store.open_cycles().expect("a read");
        assert_eq!(open.len(), 1, "one cycle, on the first account");
        assert!(
            store
                .open_cycle(&second.line.key())
                .expect("a read")
                .is_none()
        );

        // One account's stream is its own: losing it holds its own
        // entries, and is told under its own account.
        second.clock.set(T + 30_000);
        second.venue.push(connection(ConnectionChange::Lost));
        b.listen().await.expect("the loss");
        assert_eq!(b.hold(&sol), Some(Hold::StreamDown));
        assert_eq!(a.hold(&sol), None);
        let lost = told(&store, EventKind::StreamLost);
        let [event] = lost.as_slice() else {
            panic!("one loss: {lost:?}");
        };
        assert_eq!(event.scope().profile(), Some(second.line.identity.id()));
        assert_eq!(
            event.scope().account(),
            second.line.identity.account_ref().venue_account_id()
        );

        // The other line of the first account is another monitor's: its
        // own instruments, and none of the linear line's.
        let c = inverse.monitor(&store, "monitor-c");
        let perp = inverse.line.instrument();
        inverse.connect(&c).await;
        assert_eq!(c.hold(&perp), Some(Hold::Unreconciled));
        assert_eq!(a.hold(&sol), None, "the linear line was told nothing");
        let refused = c.read(&sol).await.expect_err("another line's");
        assert!(
            refused
                .to_string()
                .contains("SOLUSDT does not trade on binance_inverse"),
            "{refused}"
        );
        // A monitor is built from its own profile's ports, or not at all.
        let clock: &dyn Clock = first.clock.as_ref();
        let wrong = Monitor::new(
            &store,
            clock,
            first.line.identity.clone(),
            holder("monitor-d"),
            inverse.venue.ports(),
        );
        let wrong = wrong.expect_err("ports of another line");
        assert_eq!(
            wrong.to_string(),
            "profile main trades binance_linear demo, and its monitor was given the stream of \
             binance_inverse demo: a monitor follows its own profile's route alone"
        );
        for account in [&first, &second, &inverse] {
            assert_eq!(account.venue.sent(), Vec::<String>::new());
        }
    });
}

/// Waits, bounded, until `met`.
async fn until(what: &str, mut met: impl FnMut() -> bool) {
    let by = Instant::now() + BOUND;
    while !met() {
        assert!(Instant::now() < by, "{what} never happened");
        sleep(Duration::from_millis(10)).await;
    }
}

// What a host runs: every stored profile's monitor on its own route,
// beside the others. A profile the host has no route for gets no monitor,
// and its entries never go. A followed account is read when its stream
// comes up and again on its timer, which finds what no event told of.
fn monitors_follow_each_stored_profile_on_its_own_route_and_read_on_a_timer<B: Backend>(backend: &B)
where
    B::Store: PolicyStore,
{
    let store = backend.open();
    store.activate(T).expect("activated");
    let first = Account::of(line("binance linear"));
    let unrouted = second_account(&first.line);
    for identity in [&first.line.identity, &unrouted.identity] {
        let policy = ProfilePolicy::new(identity.clone());
        store.create_profile(&policy, T).expect("a profile");
    }
    let cycle = opened(&store, &first.clock, &first.line, &first.venue);
    let sol = first.line.instrument();
    first.clock.set(T + 20_000);
    let held = holding(&first.line, PositionSide::Long, "4.38", "234.25");
    first.venue.holds(&sol, Some(held));
    let routed = first.line.identity.clone();
    let venue = first.venue.clone();
    let venues = move |identity: &ProfileIdentity| (identity == &routed).then(|| venue.ports());
    block_on(async {
        let clock: &dyn Clock = first.clock.as_ref();
        let monitors = Monitors::open(&store, &store, clock, &holder("monitors"), &venues);
        let monitors = monitors
            .expect("the monitors")
            .reading_every(Duration::from_millis(50));
        assert_eq!(monitors.iter().count(), 1);
        assert_eq!(monitors.unrouted(), [unrouted.identity.id().clone()]);
        let (main, second) = (first.line.identity.id(), unrouted.identity.id());
        assert_eq!(monitors.hold(second, &sol), Some(Hold::StreamDown));
        assert_eq!(monitors.hold(main, &sol), Some(Hold::StreamDown));
        assert!(monitors.of(main).is_some() && monitors.of(second).is_none());
        let told_to_stop = Notify::new();
        let followed = monitors.follow(told_to_stop.notified());
        let scenario = async {
            // The stream comes up: the account is read, and entries go.
            first.venue.push(connection(ConnectionChange::Connected));
            until("a reading after the stream came up", || {
                monitors.hold(main, &sol).is_none()
            })
            .await;
            assert_eq!(monitors.views().len(), 1);
            // Sold by hand, and no event tells of it: the timer's pass
            // finds the trade.
            first.clock.advance(5_000);
            let reduced = by_hand(&first.line, "1002", Side::Sell, "2", T + 22_000);
            first.venue.fills.lock().expect("the fills").push(reduced);
            let left = holding(&first.line, PositionSide::Long, "2.38", "234.25");
            first.venue.holds(&sol, Some(left));
            until("the timer's reading", || {
                store.fills(cycle).expect("the fills").len() == 2
            })
            .await;
            told_to_stop.notify_waiters();
        };
        tokio::join!(followed, scenario);
        assert_eq!(told(&store, EventKind::PositionChanged).len(), 1);
        assert_eq!(first.venue.sent(), Vec::<String>::new());
    });
}

on_each_backend!(
    a_monitor_that_starts_holds_every_entry_until_its_stream_is_up_and_its_account_was_read,
    a_position_that_is_nobodys_is_shown_read_only_holds_its_entries_and_is_told_once_it_stands,
    a_position_reduced_and_then_closed_by_hand_is_recorded_and_told_with_its_cycle,
    a_lost_stream_holds_entries_and_a_restored_one_is_read_back_before_they_go_on,
    a_stream_gone_quiet_marks_the_account_stale_and_holds_its_entries,
    a_position_that_cannot_be_read_stays_unreconciled_and_is_read_again,
    a_pass_dropped_before_its_end_leaves_what_it_had_not_read_to_the_next,
    the_same_symbol_on_two_accounts_is_monitored_owned_and_held_apart,
    monitors_follow_each_stored_profile_on_its_own_route_and_read_on_a_timer,
);
