//! What a futures product adds to the budget: each lane's share of the
//! weight, the windows its accounts' new orders are counted in, and pauses
//! that refuse an order rather than hold it.

use super::*;
use crate::exchange::binance::futures::tests::LINEAR;

const LANES: [Lane; 3] = [Lane::Monitoring, Lane::Ordinary, Lane::Protective];

/// The futures products' budget, of 2,400 a minute, 300 orders in ten
/// seconds and 1,200 a minute.
fn budget() -> Budget {
    Budget::of(&LINEAR.product)
}

const fn turn(effect: Effect, lane: Lane) -> Turn {
    Turn {
        effect,
        lane,
        futures: true,
    }
}

const ENTRY: Turn = turn(Effect::Order, Lane::Ordinary);
const CLOSE: Turn = turn(Effect::Order, Lane::Protective);

/// An account known by the key it is signed with and by the venue's ID.
fn account(key: &str, id: &str) -> [VenueAccountId; 2] {
    [
        VenueAccountId::fingerprint(key),
        VenueAccountId::issued(id).expect("an id"),
    ]
}

#[test]
fn monitoring_waits_at_half_of_the_weight_an_ordinary_read_at_nine_tenths_and_nothing_else_does() {
    for (used, monitoring_waits, ordinary_waits) in [
        (1_199, false, false),
        (1_200, true, false),
        (2_159, true, false),
        (2_160, true, true),
        (2_400, true, true),
    ] {
        let mut budget = budget();
        budget.record_used(at(NOW), NOW, used);
        for (lane, waits) in [
            (Lane::Monitoring, monitoring_waits),
            (Lane::Ordinary, ordinary_waits),
            (Lane::Protective, false),
        ] {
            let gate = budget.gate(at(NOW), turn(Effect::Read, lane), &[]);
            assert_eq!(wait_ms(gate), waits.then_some(40_500), "{lane:?} at {used}");
            for effect in [Effect::Order, Effect::Cancel, Effect::Setting] {
                let gate = budget.gate(at(NOW), turn(effect, lane), &[]);
                assert!(matches!(gate, Gate::Go), "{effect:?} {lane:?} at {used}");
            }
        }
    }
}

#[test]
fn an_entry_is_refused_at_four_fifths_of_either_order_window_and_a_protective_order_never_is() {
    let trader = account("key", "SgsR");
    let ten_seconds = "placed 240 of the 300 new orders binance takes in 10 seconds: the last \
                       20% are kept for orders that protect a position, so this entry was not \
                       sent; the window ends at 2027-01-15T08:00:30Z";
    let a_minute = "placed 960 of the 1200 new orders binance takes in 60 seconds: the last 20% \
                    are kept for orders that protect a position, so this entry was not sent; \
                    the window ends at 2027-01-15T08:01:00Z";
    for (placed, refused) in [
        ([Some(239), Some(959)], None),
        ([Some(240), Some(240)], Some(ten_seconds)),
        ([Some(10), Some(960)], Some(a_minute)),
        // Both are full: an entry has to wait for the later end.
        ([Some(240), Some(960)], Some(a_minute)),
    ] {
        let mut budget = budget();
        budget.record_placed(at(NOW), NOW, &trader, &placed);
        for lane in [Lane::Ordinary, Lane::Monitoring] {
            let gate = budget.gate(at(NOW), turn(Effect::Order, lane), &trader);
            match (refusal(gate), refused) {
                (None, None) => {}
                (Some(message), Some(refused)) => {
                    assert!(message.ends_with(refused), "{message}");
                }
                (found, expected) => panic!("{placed:?}: {found:?}, not {expected:?}"),
            }
        }
        for turn in [CLOSE, turn(Effect::Cancel, Lane::Ordinary)] {
            let gate = budget.gate(at(NOW), turn, &trader);
            assert!(matches!(gate, Gate::Go), "{turn:?} {placed:?}");
        }
    }
}

/// The answer to an order of `trader` comes at `now_ms` and states `placed`.
fn answer(budget: &mut Budget, now_ms: i64, trader: &[VenueAccountId], placed: [Option<u32>; 2]) {
    budget.record_placed(at(now_ms), now_ms, trader, &placed);
    budget.land_order(at(now_ms), trader, &placed);
}

/// What an entry of `trader` is refused with.
fn refused(budget: &Budget, now_ms: i64, trader: &[VenueAccountId]) -> String {
    refusal(budget.gate(at(now_ms), ENTRY, trader)).expect("a refusal")
}

#[test]
fn orders_on_their_way_count_before_an_answer_reports_them() {
    let trader = account("key", "SgsR");
    let mut budget = budget();
    budget.record_placed(at(NOW), NOW, &trader, &[Some(238), Some(238)]);
    assert!(budget.count_order(at(NOW), ENTRY, &trader));
    assert!(budget.count_order(at(NOW), ENTRY, &trader));
    assert!(!budget.count_order(at(NOW), ENTRY, &trader));
    // An order that protects goes on, and is counted with the entries.
    assert!(budget.count_order(at(NOW), CLOSE, &trader));
    for placed in [239, 240, 241] {
        answer(&mut budget, NOW, &trader, [Some(placed); 2]);
        let message = refused(&budget, NOW, &trader);
        assert!(message.contains("placed 241 of the 300"), "{message}");
    }
    // The next ten seconds start afresh, and the minute goes on.
    let next = NOW + 10_000;
    assert!(budget.count_order(at(next), ENTRY, &trader));
    answer(&mut budget, next, &trader, [None, Some(960)]);
    assert!(!budget.count_order(at(next), ENTRY, &trader));
}

// Two keys of one account send an order each, beside a process that placed
// 238. Whichever Binance takes first, and whichever answer comes first, the
// other one keeps its place, and in the end the count is Binance's.
#[test]
fn an_order_on_its_way_counts_beside_what_another_process_is_seen_to_have_placed() {
    let (one, two) = (account("one", "SgsR"), account("two", "SgsR"));
    for keys in [[&one, &two], [&two, &one]] {
        // What each answer states, and what is counted once it has come.
        for answers in [[(239, 240), (240, 240)], [(240, 241), (239, 240)]] {
            let mut budget = budget();
            for key in keys {
                assert!(budget.count_order(at(NOW), ENTRY, key));
            }
            for (key, (placed, counted)) in keys.into_iter().zip(answers) {
                answer(&mut budget, NOW, key, [Some(placed); 2]);
                let counted = format!("placed {counted} of the 300");
                for key in keys {
                    let message = refused(&budget, NOW, key);
                    assert!(message.contains(&counted), "{message}");
                }
            }
        }
    }
}

// The answer to an order that Binance rejected need not carry the counts, and
// one that never comes carries none. Binance may have taken it, before or
// after what the next answer reports.
#[test]
fn an_order_that_its_own_answer_does_not_count_counts_beside_the_others_until_its_window_ends() {
    let trader = account("key", "SgsR");
    let (ten_seconds, a_minute) = ("placed 240 of the 300", "placed 960 of the 1200");
    for (stated, others, refusal) in [
        (&[][..], [Some(238), Some(238)], ten_seconds),
        (&[None, None], [Some(238), Some(238)], ten_seconds),
        (&[None, Some(1)], [Some(238), Some(238)], ten_seconds),
        (&[], [Some(7), Some(958)], a_minute),
        (&[Some(1), None], [Some(7), Some(958)], a_minute),
    ] {
        let mut budget = budget();
        for _ in 0..2 {
            assert!(budget.count_order(at(NOW), ENTRY, &trader));
            budget.record_placed(at(NOW), NOW, &trader, stated);
            budget.land_order(at(NOW), &trader, stated);
        }
        assert!(matches!(budget.gate(at(NOW), ENTRY, &trader), Gate::Go));
        budget.record_placed(at(NOW), NOW, &trader, &others);
        let message = refused(&budget, NOW, &trader);
        assert!(message.contains(refusal), "{stated:?}: {message}");
        // Neither is on its way any longer.
        let next = NOW + 60_000;
        budget.record_placed(at(next), next, &trader, &[Some(239), Some(959)]);
        assert!(matches!(budget.gate(at(next), ENTRY, &trader), Gate::Go));
    }
}

// Binance counts by account, whichever of its keys signs.
#[test]
fn an_accounts_orders_count_for_every_key_of_it_and_for_no_other_account() {
    let (one, two) = (account("one", "SgsR"), account("two", "SgsR"));
    let other = account("other", "FzFz");
    let mut budget = budget();
    budget.record_placed(at(NOW), NOW, &one, &[Some(240), Some(240)]);
    assert!(refusal(budget.gate(at(NOW), ENTRY, &two)).is_some());
    assert!(matches!(budget.gate(at(NOW), ENTRY, &other), Gate::Go));
    budget.hold_orders(&one, NOW + 5_000);
    assert!(refusal(budget.gate(at(NOW), CLOSE, &two)).is_some());
    assert!(matches!(budget.gate(at(NOW), CLOSE, &other), Gate::Go));
}

#[test]
fn a_pause_refuses_an_order_or_a_cancel_at_once_and_a_read_waits_it_out() {
    let mut budget = budget();
    budget.hold(NOW + 3_000);
    for lane in LANES {
        let gate = budget.gate(at(NOW), turn(Effect::Read, lane), &[]);
        assert_eq!(wait_ms(gate), Some(3_000), "{lane:?}");
        for (effect, what) in [
            (Effect::Order, "order or cancel"),
            (Effect::Cancel, "order or cancel"),
            (Effect::Setting, "setting change"),
        ] {
            let gate = budget.gate(at(NOW), turn(effect, lane), &[]);
            let message = refusal(gate).expect("a refusal");
            assert!(
                message.ends_with(&format!(
                    "binance's rate limit holds this back until 2027-01-15T08:00:23Z, and a \
                     futures {what} never waits, so it was not sent"
                )),
                "{message}"
            );
        }
    }
}

#[test]
fn a_429_for_the_weight_that_names_no_pause_holds_until_the_minute_ends() {
    for (now_ms, wait) in [
        (NOW, 40_500),
        (NEXT_MINUTE - 1, 501),
        // No longer than a request may wait.
        (NEXT_MINUTE, 60_000),
    ] {
        let mut budget = budget();
        let spent = Spent::default();
        budget.hold_spent(at(now_ms), now_ms, Scope::All, None, spent, &[]);
        let gate = budget.gate(at(now_ms), turn(Effect::Read, Lane::Protective), &[]);
        assert_eq!(wait_ms(gate), Some(wait));
        assert!(refusal(budget.gate(at(now_ms), CLOSE, &[])).is_some());
    }
}

// An answer's body can take longer than its window has left. What the
// headers found spent is then over, and the next window is held by nothing.
#[test]
fn a_429_that_names_no_pause_ends_with_the_window_of_its_headers_however_late_it_is_read() {
    let trader = account("key", "SgsR");
    for (scope, placed, read_after_ms, wait) in [
        (Scope::All, [None, None], 10_000, Some(30_500)),
        (Scope::All, [None, None], 40_499, Some(1)),
        (Scope::All, [None, None], 40_500, None),
        (Scope::Orders, [Some(300), Some(300)], 4_000, Some(6_500)),
        (Scope::Orders, [Some(300), Some(300)], 11_000, None),
        (Scope::Orders, [None, Some(1_200)], 11_000, Some(29_500)),
        // The minute is over, and its margin is not.
        (Scope::Orders, [None, Some(1_200)], 40_200, Some(300)),
        (Scope::Orders, [None, Some(1_200)], 41_000, None),
    ] {
        let mut budget = budget();
        budget.record_placed(at(NOW), NOW, &trader, &placed);
        let spent = budget.spent(at(NOW), &trader, &placed);
        let read = at(NOW + read_after_ms);
        budget.hold_spent(read, NOW, scope, None, spent, &trader);
        // A Spot order waits for what would refuse one of the futures'.
        let order = Turn {
            futures: false,
            ..CLOSE
        };
        let gate = budget.gate(read, order, &trader);
        assert_eq!(wait_ms(gate), wait, "{scope:?} {placed:?} {read_after_ms}");
    }
}

#[test]
fn a_1015_that_names_no_pause_holds_new_orders_until_the_window_they_spent_ends() {
    let trader = account("key", "SgsR");
    let (ten_seconds, a_minute) = (
        "until 2027-01-15T08:00:30.5Z",
        "until 2027-01-15T08:01:00.5Z",
    );
    let nothing = [None, None];
    for (known, stated, named, close_until, entry_until) in [
        (
            nothing,
            [Some(300), Some(300)],
            None,
            ten_seconds,
            ten_seconds,
        ),
        (nothing, [Some(300), Some(1_200)], None, a_minute, a_minute),
        (nothing, [Some(7), Some(1_200)], None, a_minute, a_minute),
        // Another process placed them, and Binance's message says which.
        (nothing, nothing, Some(300), ten_seconds, ten_seconds),
        (nothing, nothing, Some(1_200), a_minute, a_minute),
        (
            nothing,
            [Some(300), Some(300)],
            Some(1_200),
            a_minute,
            a_minute,
        ),
        (
            nothing,
            [Some(7), Some(1_200)],
            Some(300),
            a_minute,
            a_minute,
        ),
        // The answer does not say that the minute has room: an entry waits
        // for it to end, and a close only where it is known to be full.
        (nothing, nothing, None, ten_seconds, a_minute),
        (nothing, nothing, Some(50), ten_seconds, a_minute),
        (nothing, [Some(300), None], None, ten_seconds, a_minute),
        ([Some(300), Some(300)], nothing, None, ten_seconds, a_minute),
        ([Some(7), Some(1_200)], nothing, None, a_minute, a_minute),
        // It says that both have, which cannot be.
        (nothing, [Some(7), Some(7)], None, ten_seconds, a_minute),
    ] {
        let mut budget = budget();
        budget.record_placed(at(NOW), NOW, &trader, &known);
        budget.record_placed(at(NOW), NOW, &trader, &stated);
        let spent = budget.spent(at(NOW), &trader, &stated);
        budget.hold_spent(at(NOW), NOW, Scope::Orders, named, spent, &trader);
        for (turn, until) in [(CLOSE, close_until), (ENTRY, entry_until)] {
            let message = refusal(budget.gate(at(NOW), turn, &trader)).expect("a refusal");
            assert!(
                message.contains(until),
                "{known:?} {stated:?} {named:?}: {message}"
            );
        }
        for free in [
            turn(Effect::Cancel, Lane::Ordinary),
            turn(Effect::Read, Lane::Ordinary),
        ] {
            assert!(matches!(budget.gate(at(NOW), free, &trader), Gate::Go));
        }
        let other = account("other", "FzFz");
        assert!(matches!(budget.gate(at(NOW), CLOSE, &other), Gate::Go));
    }
}

// Binance reported 1,199. It may refuse the one on its way too, and has
// refused the other, for the limit of the ten seconds.
#[test]
fn an_order_that_no_answer_counted_is_no_sign_that_the_minute_is_full() {
    let trader = account("key", "SgsR");
    let mut budget = budget();
    budget.record_placed(at(NOW), NOW, &trader, &[Some(7), Some(1_199)]);
    assert!(budget.count_order(at(NOW), CLOSE, &trader));
    assert!(budget.count_order(at(NOW), CLOSE, &trader));
    budget.land_order(at(NOW), &trader, &[None, None]);
    let spent = budget.spent(at(NOW), &trader, &[None, None]);
    budget.hold_spent(at(NOW), NOW, Scope::Orders, None, spent, &trader);
    let message = refusal(budget.gate(at(NOW), CLOSE, &trader)).expect("a refusal");
    assert!(
        message.contains("until 2027-01-15T08:00:30.5Z"),
        "{message}"
    );
}

// Its headers say until when, and only its body for whom: a pause may be of
// another account's orders, and a ban may end sooner.
#[test]
fn a_limit_whose_body_is_on_its_way_holds_back_every_request_until_it_is_settled() {
    let hold = |after_ms| Limit::Hold {
        until_ms: NOW + after_ms,
        scope: Scope::All,
    };
    let unstated = Limit::Unstated {
        answered_ms: NOW,
        scope: Scope::All,
        named: None,
    };
    let ban = Limit::Ban {
        until_ms: NOW + 120_000,
    };
    for (limit, after_ms, wait) in [
        (hold(7_000), 7_000, 7_000),
        // Too long a pause fails nothing before it is known for whom it is.
        (hold(90_000), 90_000, 60_000),
        (unstated, 40_500, 40_500),
        (ban, 120_000, 60_000),
    ] {
        let mut budget = budget();
        let end = budget.announce(at(NOW), limit);
        assert_eq!(end, NOW + after_ms, "{limit:?}");
        for lane in LANES {
            let gate = budget.gate(at(NOW), turn(Effect::Read, lane), &[]);
            assert!(
                matches!(gate, Gate::AwaitBody { ms } if ms == wait),
                "{limit:?} {lane:?}: {gate:?}"
            );
            for effect in [Effect::Order, Effect::Cancel, Effect::Setting] {
                let gate = budget.gate(at(NOW), turn(effect, lane), &[]);
                let message = refusal(gate).expect("a refusal");
                assert!(message.contains("never waits"), "{message}");
            }
        }
        budget.settle(end);
        for effect in [Effect::Read, Effect::Order, Effect::Cancel, Effect::Setting] {
            let gate = budget.gate(at(NOW), turn(effect, Lane::Ordinary), &[]);
            assert!(matches!(gate, Gate::Go), "{limit:?} {effect:?}: {gate:?}");
        }
    }
}

#[test]
fn a_limit_is_settled_for_itself_alone_and_otherwise_over_at_the_end_it_announced() {
    let read = turn(Effect::Read, Lane::Protective);
    let limit = Limit::Hold {
        until_ms: NOW + 7_000,
        scope: Scope::All,
    };
    let mut budget = budget();
    let end = budget.announce(at(NOW), limit);
    assert_eq!(budget.announce(at(NOW), limit), end);
    budget.settle(end);
    let held = budget.gate(at(NOW + 6_999), read, &[]);
    assert!(matches!(held, Gate::AwaitBody { ms: 1 }), "{held:?}");
    assert!(matches!(budget.gate(at(NOW + 7_000), read, &[]), Gate::Go));
}
