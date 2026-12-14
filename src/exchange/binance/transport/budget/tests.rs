use super::*;

const NOW: TimestampMs = 1_800_000_020_000; // 20 s into a minute
const NEXT_MINUTE: TimestampMs = 1_800_000_060_000;

fn budget() -> WeightBudget {
    WeightBudget::new(6_000)
}

/// A moment at which the steady clock and the exchange's agree.
fn at(ms: TimestampMs) -> Now {
    Now {
        steady_ms: ms,
        exchange_ms: ms,
        reading: 1,
    }
}

fn wait_ms(gate: Gate) -> Option<u64> {
    match gate {
        Gate::Wait { ms, .. } => Some(ms),
        _ => None,
    }
}

fn refusal(gate: Gate) -> Option<String> {
    match gate {
        Gate::Refuse(error) => Some(error.to_string()),
        _ => None,
    }
}

#[test]
fn a_read_waits_for_the_next_minute_once_the_minute_has_used_its_read_share() {
    let mut budget = budget();
    budget.record_used(at(NOW), 5_399);
    assert!(matches!(
        budget.gate(at(NOW), Effect::Read, true, None),
        Gate::Go
    ));
    budget.record_used(at(NOW), 5_400);
    let spent = Cause::Spent {
        used: 5_400,
        limit: 6_000,
    };
    assert!(matches!(
        budget.gate(at(NOW), Effect::Read, true, None),
        Gate::Wait { ms: 40_500, cause } if cause == spent
    ));
    assert!(matches!(
        budget.gate(at(NEXT_MINUTE), Effect::Read, true, None),
        Gate::Go
    ));
}

#[test]
fn orders_cancels_and_clock_reads_never_wait_for_the_weight() {
    let mut budget = budget();
    budget.record_used(at(NOW), 5_999);
    for (effect, metered) in [
        (Effect::Order, false),
        (Effect::Cancel, false),
        (Effect::Read, false),
    ] {
        assert!(
            matches!(budget.gate(at(NOW), effect, metered, None), Gate::Go),
            "{effect:?}"
        );
    }
}

#[test]
fn the_highest_weight_of_a_minute_counts_and_a_new_minute_starts_afresh() {
    let mut budget = budget();
    budget.record_used(at(NOW), 5_500);
    budget.record_used(at(NOW + 1), 12);
    assert_eq!(
        wait_ms(budget.gate(at(NOW + 1), Effect::Read, true, None)),
        Some(40_499)
    );
    budget.record_used(at(NEXT_MINUTE), 12);
    assert!(matches!(
        budget.gate(at(NEXT_MINUTE), Effect::Read, true, None),
        Gate::Go
    ));
}

// An answer dated to the minute before, whose thread was overtaken between
// reading the clock and recording it, or which arrived late.
#[test]
fn a_weight_dated_to_an_earlier_minute_never_replaces_a_later_ones() {
    let mut budget = budget();
    budget.record_used(at(NEXT_MINUTE), 5_400);
    budget.record_used(at(NOW), 12);
    assert_eq!(
        wait_ms(budget.gate(at(NEXT_MINUTE), Effect::Read, true, None)),
        Some(60_500)
    );
}

// Until Binance's clock is read, the local clock dates a weight, and here
// runs ahead, into the next minute; a later reading may move the clock
// back across the start of a minute as well. The weight so dated holds
// back no read, in its minute or at the one it names, and the next one
// that reading dates counts at once; one the earlier dating gives, late,
// changes nothing.
#[test]
fn a_weight_dated_by_a_later_reading_of_the_clock_replaces_one_dated_before_it() {
    let mut budget = budget();
    let ahead = Now {
        reading: 0,
        ..at(NEXT_MINUTE)
    };
    budget.record_used(ahead, 5_400);
    for now in [at(NOW), at(NEXT_MINUTE)] {
        assert!(matches!(
            budget.gate(now, Effect::Read, true, None),
            Gate::Go
        ));
    }
    budget.record_used(at(NOW), 5_400);
    budget.record_used(ahead, 12);
    assert_eq!(
        wait_ms(budget.gate(at(NOW), Effect::Read, true, None)),
        Some(40_500)
    );
}

#[test]
fn a_429_for_the_weight_holds_back_every_request_until_it_passes() {
    let mut budget = budget();
    budget.hold(NOW + 3_000);
    for effect in [Effect::Read, Effect::Order, Effect::Cancel] {
        assert_eq!(
            wait_ms(budget.gate(at(NOW), effect, false, None)),
            Some(3_000)
        );
        assert!(matches!(
            budget.gate(at(NOW + 3_000), effect, true, None),
            Gate::Go
        ));
    }
}

#[test]
fn an_accounts_pause_of_new_orders_holds_back_its_new_orders_alone() {
    let budget = budget();
    let held = Some(NOW + 5_000);
    assert_eq!(
        wait_ms(budget.gate(at(NOW), Effect::Order, false, held)),
        Some(5_000)
    );
    assert!(matches!(
        budget.gate(at(NOW), Effect::Cancel, false, held),
        Gate::Go
    ));
    assert!(matches!(
        budget.gate(at(NOW), Effect::Read, true, held),
        Gate::Go
    ));
}

#[test]
fn a_pause_of_a_minute_is_waited_out_and_a_longer_one_fails_at_once_naming_its_end() {
    let mut budget = budget();
    budget.hold(NOW + 60_000);
    assert_eq!(
        wait_ms(budget.gate(at(NOW), Effect::Read, true, None)),
        Some(60_000)
    );
    let mut budget = WeightBudget::new(6_000);
    budget.hold(NOW + 60_001);
    let message = refusal(budget.gate(at(NOW), Effect::Read, true, None)).expect("a refusal");
    assert!(
        message.contains("no requests until 2027-01-15T08:01:20.001Z"),
        "{message}"
    );
}

#[test]
fn a_ban_refuses_every_request_until_it_ends() {
    let mut budget = budget();
    budget.ban(NOW + 120_000);
    for (effect, metered) in [
        (Effect::Read, true),
        (Effect::Read, false),
        (Effect::Order, false),
        (Effect::Cancel, false),
    ] {
        let message = refusal(budget.gate(at(NOW), effect, metered, None)).expect("a refusal");
        assert!(
            message.contains("banned this ip until 2027-01-15T08:02:20Z"),
            "{message}"
        );
    }
    assert!(matches!(
        budget.gate(at(NOW + 120_000), Effect::Order, false, None),
        Gate::Go
    ));
}

#[test]
fn a_shorter_pause_or_ban_never_shortens_a_longer_one() {
    let mut budget = budget();
    budget.hold(NOW + 9_000);
    budget.hold(NOW + 1_000);
    budget.ban(NOW + 200_000);
    budget.ban(NOW + 1_000);
    assert!(refusal(budget.gate(at(NOW + 150_000), Effect::Read, true, None)).is_some());
    let mut budget = WeightBudget::new(6_000);
    budget.hold(NOW + 9_000);
    budget.hold(NOW + 1_000);
    assert_eq!(
        wait_ms(budget.gate(at(NOW), Effect::Read, true, None)),
        Some(9_000)
    );
}

// The steady clock counts from its own start, far from the exchange's
// time: a pause or a ban lasts as long by either, the weight goes by the
// exchange's minutes, and every refusal names the exchange's time.
#[test]
fn pauses_and_bans_keep_steady_time_and_the_weight_keeps_the_exchanges() {
    let skewed = |steady_ms: i64| Now {
        steady_ms,
        exchange_ms: steady_ms + NOW,
        reading: 1,
    };
    let mut budget = budget();
    budget.hold(3_000);
    assert_eq!(
        wait_ms(budget.gate(skewed(0), Effect::Read, true, None)),
        Some(3_000)
    );
    budget.hold(90_000);
    let message = refusal(budget.gate(skewed(0), Effect::Read, true, None)).expect("held");
    assert!(message.contains("until 2027-01-15T08:01:50Z"), "{message}");
    budget.ban(120_000);
    let message = refusal(budget.gate(skewed(0), Effect::Read, true, None)).expect("banned");
    assert!(message.contains("until 2027-01-15T08:02:20Z"), "{message}");
    assert!(matches!(
        budget.gate(skewed(120_000), Effect::Read, true, None),
        Gate::Go
    ));

    budget.record_used(skewed(120_000), 5_400);
    assert_eq!(
        wait_ms(budget.gate(skewed(120_000), Effect::Read, true, None)),
        Some(40_500)
    );
}
