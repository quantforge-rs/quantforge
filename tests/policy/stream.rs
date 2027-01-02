//! An account's stream and its ledger on Binance's futures demo, on a run
//! told to. With an account's keys alone it sends signed reads and no
//! order: each line's stream is opened under the account's own key, and the
//! last days of its ledger are read whole. Told to trade as well, it sends
//! the smallest market entry each line's reference contract takes and its
//! reduce-only close, waits for their events on the stream, and reads the
//! ledger until it books each trade's commission, which is what
//! `docs/futures-venues.md` still lacks of an account's own stream and of
//! how soon income is written (items 11 and 41).
//!
//! Beside it, a profile's monitor on the same demo, on a run told to: it
//! follows each line's account through the profile's own route, reads the
//! account back into a store of its own, and sends no order.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use quantforge::automation::{Hold, Monitor, MonitorPorts, Ownership};
use quantforge::exchange::Lane;
use quantforge::model::execution::LeaseHolder;
use quantforge::model::futures::{
    ConnectionChange, FuturesOrderStatus, LedgerKind, LedgerRecord, PrivateEventKind, StreamState,
    TimeWindow,
};
use quantforge::model::{Category, PositionSide};
use quantforge::ports::SystemClock;
use quantforge::{ExecutionStore, StoreControl};
use tokio::time::{sleep, timeout};

use crate::account::{demo_route, turn};
use crate::orders::{DEMO_ORDERS, Ids, left_flat, listed, round_trip};
use crate::routes::demo_credentials;
use crate::support::{Backend, Sqlite};

/// How long the demo is given to open an account's stream.
const OPENS_WITHIN: Duration = Duration::from_secs(30);
/// How long an order's events are waited for once the order has ended.
const EVENTS_WITHIN: Duration = Duration::from_secs(30);
/// How long the ledger is given to book a trade's commission.
const BOOKED_WITHIN: Duration = Duration::from_secs(180);
const DAY_MS: i64 = 86_400_000;

// Signed reads of Binance's futures demo, on a run told to, and orders only
// on one told twice. It answers two items of docs/futures-venues.md for the
// account of the keys: that each line's stream is served where the adapter
// opens it, under the account's own key, and brings its orders' events
// (11); and how long after a trade its income record is written, which the
// test prints (41). Each contract has to be flat with no order open before
// it trades, and is left flat.
#[tokio::test]
async fn on_the_futures_demo_an_accounts_stream_brings_its_orders_and_its_ledger_books_them() {
    let _turn = turn().await;
    let Some(credentials) = demo_credentials() else {
        return;
    };
    let trades = std::env::var(DEMO_ORDERS).is_ok_and(|told| told == "1");
    for (category, traded) in [
        (Category::Linear, "BTCUSDT"),
        (Category::Inverse, "BTCUSD_PERP"),
    ] {
        let (_gateway, route) = demo_route(&credentials, category).await;
        let instrument = listed(&route, traded).await;
        let id = instrument.id();

        // The stream opens under the account's own key, on the line's route.
        let events = route.events(Lane::Monitoring);
        let first = timeout(OPENS_WITHIN, events.next_event()).await;
        let first = first
            .unwrap_or_else(|_| panic!("{traded}: the stream did not open in time"))
            .unwrap_or_else(|error| panic!("{traded}: {error}"));
        assert_eq!(
            first.kind,
            PrivateEventKind::Connection(ConnectionChange::Connected),
            "{traded}"
        );
        let health = events.health();
        assert_eq!(health.state, StreamState::Connected, "{traded}");
        assert!(
            health
                .subscription_until_ms
                .is_some_and(|until| until > first.meta.received_at_ms),
            "{traded}: a key that is held: {health:?}"
        );

        // The last days of its ledger, read whole: signed reads, no order.
        let orders = route.orders(Lane::Protective);
        let now_ms = quantforge::now_utc_ms();
        let days = TimeWindow::new(now_ms - 6 * DAY_MS, now_ms).expect("a window");
        let ledger = orders.ledger(id, days).await;
        let ledger = ledger.unwrap_or_else(|error| panic!("{traded}: {error}"));
        let mut known = HashSet::new();
        for record in &ledger {
            let LedgerRecord::Entry(entry) = record else {
                panic!("{traded}: binance has no summary of a close: {record:?}");
            };
            assert_eq!(entry.instrument.as_ref(), Some(id), "{traded}");
            assert!(
                (days.start_ms()..=days.end_ms()).contains(&entry.time_ms),
                "{traded}: {entry:?}"
            );
            let key = (entry.kind.as_str().to_string(), entry.id.clone());
            assert!(known.insert(key), "{traded}: listed twice: {entry:?}");
        }
        eprintln!(
            "the futures demo, {traded}: its stream is open, and its ledger holds {} entries of \
             the last six days",
            ledger.len()
        );
        if !trades {
            eprintln!("skipping its orders: {DEMO_ORDERS} is unset");
            continue;
        }

        let before = route.account(Lane::Protective).position(id).await;
        assert!(
            before.expect("the position").is_flat(),
            "{traded} has to be flat before this test trades it"
        );
        let open = orders.open_orders(id).await;
        assert!(
            open.expect("the open orders").is_empty(),
            "{traded} has to have no order open before this test trades it"
        );
        let began_ms = quantforge::now_utc_ms();
        let mut ids = Ids {
            route: &route,
            next: 0,
        };
        let mut unsettled = None;
        let side = PositionSide::Long;
        let round = round_trip(&route, &instrument, side, &mut ids, &mut unsettled).await;
        let left = left_flat(&route, &instrument, unsettled, &mut ids).await;
        let told = match (round, left) {
            (Ok(told), Ok(())) => told,
            (round, left) => panic!("{traded} {side}: {round:?}; left flat: {left:?}"),
        };

        // The round trip's own orders and trades, as the account's trade
        // records name them: what the stream has to have told of.
        let since = |end_ms: i64| TimeWindow::new(began_ms - 1_000, end_ms).expect("a window");
        // A minute past this machine's clock, as the round trip's own
        // lookups read: Binance dates a trade by its own, which may be ahead.
        let made = orders.fills(id, since(quantforge::now_utc_ms() + 60_000));
        let made = made.await;
        let made = made.unwrap_or_else(|error| panic!("{traded}: {error}"));
        let mut unfilled: HashSet<_> = made.iter().map(|fill| &fill.venue_order_id).collect();
        let mut untold: HashSet<_> = made.iter().map(|fill| &fill.trade_id).collect();
        let (placed, dealt) = (unfilled.len(), untold.len());
        assert!(placed >= 2, "{traded}: the trades of {placed} orders");

        // Their events came on the stream: each order as filled, each of
        // its trades as a fill, and the position they moved. Each is told
        // by Binance's own ID for it, so that neither an event that comes
        // twice nor one of the other order stands in for one that never
        // came.
        let mut moved = 0;
        let until = Instant::now() + EVENTS_WITHIN;
        while !unfilled.is_empty() || !untold.is_empty() || moved < 1 {
            let left = until.saturating_duration_since(Instant::now());
            let Ok(event) = timeout(left, events.next_event()).await else {
                break;
            };
            let event = event.unwrap_or_else(|error| panic!("{traded}: {error}"));
            match event.kind {
                PrivateEventKind::Order(order)
                    if &order.instrument == id && order.status == FuturesOrderStatus::Filled =>
                {
                    unfilled.remove(&order.venue_order_id);
                }
                PrivateEventKind::Fill(fill) if &fill.instrument == id => {
                    untold.remove(&fill.trade_id);
                }
                PrivateEventKind::Position(position) if &position.instrument == id => moved += 1,
                _ => {}
            }
        }
        assert!(
            unfilled.is_empty() && untold.is_empty() && moved >= 1,
            "{traded}: of {placed} orders and {dealt} trades, the stream did not tell of {} orders \
             as filled nor of {} trades, and brought {moved} updates of the position",
            unfilled.len(),
            untold.len()
        );

        // The ledger books each trade's commission, a while after the
        // trade: how long is what no page says.
        let asked = Instant::now();
        let lag_ms = loop {
            let read_ms = quantforge::now_utc_ms();
            let ledger = orders.ledger(id, since(read_ms)).await;
            let ledger = ledger.unwrap_or_else(|error| panic!("{traded}: {error}"));
            let booked = |trade| {
                ledger.iter().any(|record| {
                    matches!(record, LedgerRecord::Entry(entry)
                        if entry.kind == LedgerKind::Fee && entry.trade_id.as_ref() == Some(trade))
                })
            };
            if made.iter().all(|fill| booked(&fill.trade_id)) {
                let last = made
                    .iter()
                    .map(|fill| fill.time_ms)
                    .max()
                    .unwrap_or(read_ms);
                break read_ms - last;
            }
            assert!(
                asked.elapsed() < BOOKED_WITHIN,
                "{traded}: the ledger does not book every trade's commission after {} s",
                BOOKED_WITHIN.as_secs()
            );
            sleep(Duration::from_secs(2)).await;
        };
        eprintln!(
            "the futures demo, {told}; its stream told of each of its {placed} orders as filled \
             and of each of their {dealt} trades, with {moved} updates of the position, and its \
             ledger held every trade's commission on a reading {lag_ms} ms after the last trade"
        );
    }
}

// Signed reads of Binance's futures demo, on a run told to, and no order:
// a profile's monitor follows each line's account through the profile's
// own route, over a store that holds no cycle. Its stream comes up, its
// account is read whole, whatever the account holds is shown read-only and
// holds its entries back, a flat contract its profile may enter is ready,
// and nothing is written of a position that is none of the store's.
#[tokio::test]
async fn on_the_futures_demo_a_monitor_reads_each_lines_account_and_writes_nothing_of_it() {
    let _turn = turn().await;
    let Some(credentials) = demo_credentials() else {
        return;
    };
    for (category, traded) in [
        (Category::Linear, "BTCUSDT"),
        (Category::Inverse, "BTCUSD_PERP"),
    ] {
        let (_gateway, route) = demo_route(&credentials, category).await;
        let instrument = listed(&route, traded).await;
        let id = instrument.id();
        let backend = Sqlite::new();
        let store = backend.open();
        store
            .activate(quantforge::now_utc_ms())
            .expect("an active store");
        let clock = SystemClock;
        // A monitor is handed the ports a route reconciles by, and none
        // that sends: of the protection port it keeps the reads alone.
        let ports = MonitorPorts {
            events: route.events(Lane::Monitoring),
            account: route.account(Lane::Protective),
            orders: route.orders(Lane::Protective),
            protection: route.protection(),
        };
        let holder = LeaseHolder::new("demo-monitor").expect("a holder");
        let monitor = Monitor::new(&store, &clock, route.profile().clone(), holder, ports)
            .expect("a monitor of the profile's own route")
            .watching([id.clone()])
            .expect("a contract of the profile's line");
        assert_eq!(monitor.hold(id), Some(Hold::StreamDown), "{traded}");

        let first = timeout(OPENS_WITHIN, monitor.listen()).await;
        let first = first
            .unwrap_or_else(|_| panic!("{traded}: the stream did not open in time"))
            .unwrap_or_else(|error| panic!("{traded}: {error}"));
        assert_eq!(
            first.kind,
            PrivateEventKind::Connection(ConnectionChange::Connected),
            "{traded}"
        );
        assert_eq!(monitor.hold(id), Some(Hold::Unreconciled), "{traded}");
        let pass = monitor.reconcile().await;
        assert!(
            pass.whole && pass.unread.is_empty(),
            "{traded}: {:?}",
            pass.unread
        );

        let view = monitor.view();
        assert!(!view.stale, "{traded}: {:?}", view.stream);
        assert!(view.balances.is_some(), "{traded}: the balances");
        let mut held = 0;
        for position in &view.positions {
            let symbol = &position.instrument.symbol;
            if position.is_held() {
                held += 1;
                assert_eq!(position.ownership, Ownership::Unowned, "{symbol}");
                assert_eq!(position.hold, Some(Hold::Differs), "{symbol}");
            } else {
                assert_eq!(position.ownership, Ownership::Flat, "{symbol}");
                assert_eq!(position.hold, None, "{symbol}");
            }
        }
        assert!(
            view.position(id).is_some(),
            "{traded}: the watched contract"
        );
        // The store held no cycle, and holds none: what the account holds
        // is shown, and is nobody's to record.
        assert!(store.open_cycles().expect("a read").is_empty(), "{traded}");
        assert!(
            store.pending_events(10).expect("a read").is_empty(),
            "{traded}: one reading tells nothing"
        );
        eprintln!(
            "the futures demo, {traded}: a monitor followed the account's stream and read {} \
             positions, {held} of them held and shown read-only",
            view.positions.len()
        );
    }
}
