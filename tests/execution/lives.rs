//! Every life the three models wrote, carried whole on each backend, and
//! what a cycle made held to the accounting cases: the tests of `binance`,
//! `stops` and `recovery`. They stand apart from those harnesses so that the
//! futures conformance gate (`tests/futures_gate/`), which compiles the
//! three and runs the lives its plan names for a cell, does not run these
//! as well.

use std::sync::Arc;

use quantforge::automation::{Difference, ExecutionLedger, PositionReaders};
use quantforge::exchange::{FuturesGateway, Lane};
use quantforge::model::futures::PoolScope;
use quantforge::model::{Asset, Environment, Venue as VenueName};
use quantforge::{ExecutionStore, StoreControl};

use crate::account_venue::AccountVenue;
use crate::fixtures::line;
use crate::support::{Backend, Manual, T, block_on, on_each_backend};
use crate::{binance, recovery, stops};

/// Each of `scenarios` on a store of its own, until the backend has no
/// server to make one on.
fn each<B: Backend, S>(scenarios: &[S], new: impl Fn() -> Option<B>, run: impl Fn(&B, &S)) {
    for told in scenarios {
        let Some(backend) = new() else {
            return;
        };
        run(&backend, told);
    }
}

fn every_order_scenario_on<B: Backend>(new: impl Fn() -> Option<B>) {
    let fixture = binance::fixture();
    assert!(fixture.scenarios.len() >= 26, "{}", fixture.scenarios.len());
    each(&fixture.scenarios, new, |backend, told| {
        binance::scenario_on(backend, &fixture, told)
    });
}

// The five the story names, on both lines and both sides, and what follows
// an answer that is lost while Binance does not know the order yet, an
// entry Binance ends unfilled, and one it ends partly filled: each carried
// through the ledger on a store of its own.
#[test]
fn every_scenario_is_carried_through_the_ledger_on_sqlite() {
    every_order_scenario_on(|| Some(crate::support::Sqlite::new()));
}

#[cfg(feature = "postgres")]
#[test]
fn every_scenario_is_carried_through_the_ledger_on_postgres() {
    every_order_scenario_on(crate::support::postgres::Postgres::new);
}

fn every_stop_scenario_on<B: Backend>(new: impl Fn() -> Option<B>) {
    let fixture = stops::fixture();
    assert!(fixture.scenarios.len() >= 42, "{}", fixture.scenarios.len());
    each(&fixture.scenarios, new, |backend, told| {
        stops::scenario_on(backend, &fixture, told)
    });
}

// The five every line and side has, and eleven more on one side of each
// line: a stop read back before its position counts as protected, one that
// triggers while nothing runs, an exit that finds its position closed by the
// stop, a replacement through a bridge, a liquidation and a deleveraging,
// what an operator does to a stop and to a position by hand, a stop Binance
// refuses as it triggers, and what is cleaned up once a position is gone.
#[test]
fn every_stop_scenario_is_kept_in_the_store_on_sqlite() {
    every_stop_scenario_on(|| Some(crate::support::Sqlite::new()));
}

#[cfg(feature = "postgres")]
#[test]
fn every_stop_scenario_is_kept_in_the_store_on_postgres() {
    every_stop_scenario_on(crate::support::postgres::Postgres::new);
}

fn every_recovery_scenario_on<B: Backend>(new: impl Fn() -> Option<B>) {
    let fixture = recovery::fixture();
    assert!(fixture.scenarios.len() >= 39, "{}", fixture.scenarios.len());
    each(&fixture.scenarios, new, recovery::scenario_on);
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
    every_recovery_scenario_on(|| Some(crate::support::Sqlite::new()));
}

#[cfg(feature = "postgres")]
#[test]
fn every_recovery_scenario_is_read_back_into_the_store_on_postgres() {
    every_recovery_scenario_on(crate::support::postgres::Postgres::new);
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
        let route = gateway.open(&line.identity, recovery::credentials()).await;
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
    let fixture = recovery::fixture();
    assert!(fixture.accounting_cases.len() >= 31, "the cases");
    for case in &fixture.accounting_cases {
        assert_eq!(recovery::made(case), case.expected, "{}", case.name);
    }
}
