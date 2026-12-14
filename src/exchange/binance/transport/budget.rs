//! Binance's limits on what this process may send, as its answers report
//! them: the request weight the current minute has used, the pause a 429
//! asks for, and the ban a 418 announces. The transport asks
//! [`WeightBudget::gate`] before every send, at a [`Now`] read by both
//! clocks: pauses and bans are kept by the local one, so that reading the
//! exchange's clock moves neither, and the minute's weight by the
//! exchange's, whose minutes Binance counts.
//!
//! A read waits for the next minute once the minute has used
//! [`READ_SHARE_PERCENT`] of the product's weight, so that orders and
//! cancels, which never wait for the weight, keep the rest. A 429 holds
//! back what it limits: every request when the IP's weight is spent, new
//! orders alone when the account placed too many (-1015). A 418 refuses
//! every request until the ban ends. Nothing waits longer than
//! [`MAX_WAIT_MS`]: a longer pause fails at once.

use crate::{ExchangeError, ExchangeErrorKind, TimestampMs, ms_to_rfc3339};

use super::Effect;
use super::clock::Now;

/// The share of a minute's request weight reads may use, in percent.
pub(super) const READ_SHARE_PERCENT: u64 = 90;

/// The longest pause a request waits out; a longer one fails at once.
pub(super) const MAX_WAIT_MS: i64 = 60_000;

/// How long a 418 bans when Binance's answer says neither in a header nor
/// in its message: the shortest ban Binance documents.
pub(super) const DEFAULT_BAN_MS: i64 = 120_000;

/// How far into the next minute a held-back read waits, so that a clock
/// read a little early still lands in Binance's next window.
const NEXT_MINUTE_MARGIN_MS: i64 = 500;

const MINUTE_MS: i64 = 60_000;

#[derive(Debug)]
pub(super) struct WeightBudget {
    weight_per_minute: u32,
    /// The highest weight Binance reported for the minute last heard of.
    used: Option<Used>,
    /// The end of a 429's pause for every request, by the local clock.
    held_until_ms: Option<TimestampMs>,
    /// The end of a 429's pause for new orders alone (-1015), by the local
    /// clock.
    orders_held_until_ms: Option<TimestampMs>,
    /// The end of a 418's ban, by the local clock.
    banned_until_ms: Option<TimestampMs>,
}

#[derive(Clone, Copy, Debug)]
struct Used {
    minute: i64,
    weight: u32,
}

/// What a 429 holds back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scope {
    /// Every request: the IP spent its request weight.
    All,
    /// New orders alone: the account placed too many (-1015).
    Orders,
}

/// The budget's answer to a send.
#[derive(Debug)]
pub(super) enum Gate {
    Go,
    Wait { ms: u64, cause: Cause },
    Refuse(ExchangeError),
}

/// Why a send waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cause {
    /// A 429 asked for a pause.
    Held,
    /// The minute used `used` of its `limit` request weight.
    Spent { used: u32, limit: u32 },
}

impl WeightBudget {
    pub(super) fn new(weight_per_minute: u32) -> Self {
        Self {
            weight_per_minute,
            used: None,
            held_until_ms: None,
            orders_held_until_ms: None,
            banned_until_ms: None,
        }
    }

    /// Records the weight Binance reported as used in the exchange's
    /// minute of `now`. Answers within one minute can arrive out of order,
    /// so the highest one counts.
    pub(super) fn record_used(&mut self, now: Now, weight: u32) {
        let minute = now.exchange_ms.div_euclid(MINUTE_MS);
        let weight = match self.used {
            Some(used) if used.minute == minute => used.weight.max(weight),
            _ => weight,
        };
        self.used = Some(Used { minute, weight });
    }

    /// Records a 429's pause, until local time `until_ms`, for what `scope`
    /// names.
    pub(super) fn hold(&mut self, until_ms: TimestampMs, scope: Scope) {
        let held = match scope {
            Scope::All => &mut self.held_until_ms,
            Scope::Orders => &mut self.orders_held_until_ms,
        };
        *held = Some(held.map_or(until_ms, |held| held.max(until_ms)));
    }

    /// Records a 418's ban, until local time `until_ms`.
    pub(super) fn ban(&mut self, until_ms: TimestampMs) {
        self.banned_until_ms = Some(
            self.banned_until_ms
                .map_or(until_ms, |banned| banned.max(until_ms)),
        );
    }

    /// Whether a request that does `effect` may go at `now`. A `metered`
    /// request is a read the weight budget may hold back; a read of the
    /// exchange's clock is not, since an order may be waiting on it. A
    /// refusal dates the end of what refuses by the exchange's clock.
    pub(super) fn gate(&self, now: Now, effect: Effect, metered: bool) -> Gate {
        let local_ms = now.local_ms;
        if let Some(until_ms) = self.banned_until_ms.filter(|until| local_ms < *until) {
            return Gate::Refuse(banned(now.on_exchange(until_ms)));
        }
        let orders_held = self
            .orders_held_until_ms
            .filter(|_| effect == Effect::Order);
        let held = self.held_until_ms.into_iter().chain(orders_held).max();
        if let Some(until_ms) = held.filter(|until| local_ms < *until) {
            let wait_ms = until_ms.saturating_sub(local_ms);
            if wait_ms > MAX_WAIT_MS {
                return Gate::Refuse(held_back(now.on_exchange(until_ms)));
            }
            return Gate::Wait {
                ms: millis(wait_ms),
                cause: Cause::Held,
            };
        }
        if metered && let Some(used) = self.used {
            let spent = u64::from(used.weight) * 100
                >= u64::from(self.weight_per_minute) * READ_SHARE_PERCENT;
            if spent && used.minute == now.exchange_ms.div_euclid(MINUTE_MS) {
                let next_ms = used
                    .minute
                    .saturating_add(1)
                    .saturating_mul(MINUTE_MS)
                    .saturating_add(NEXT_MINUTE_MARGIN_MS);
                return Gate::Wait {
                    ms: millis(next_ms.saturating_sub(now.exchange_ms)),
                    cause: Cause::Spent {
                        used: used.weight,
                        limit: self.weight_per_minute,
                    },
                };
            }
        }
        Gate::Go
    }
}

fn millis(ms: i64) -> u64 {
    u64::try_from(ms).unwrap_or(0)
}

/// The refusal of a request while a ban lasts, until `until_ms` by the
/// exchange's clock.
fn banned(until_ms: TimestampMs) -> ExchangeError {
    ExchangeError::api(
        ExchangeErrorKind::RateLimited,
        None,
        format!(
            "binance has banned this ip until {} for exceeding its request limits, and no \
             request is sent to it before then",
            ms_to_rfc3339(until_ms)
        ),
    )
}

fn held_back(until_ms: TimestampMs) -> ExchangeError {
    ExchangeError::api(
        ExchangeErrorKind::RateLimited,
        None,
        format!(
            "binance asked for no requests until {}, more than a minute away: try again then",
            ms_to_rfc3339(until_ms)
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: TimestampMs = 1_800_000_020_000; // 20 s into a minute
    const NEXT_MINUTE: TimestampMs = 1_800_000_060_000;

    fn budget() -> WeightBudget {
        WeightBudget::new(6_000)
    }

    /// A moment at which the two clocks agree.
    fn at(ms: TimestampMs) -> Now {
        Now {
            local_ms: ms,
            exchange_ms: ms,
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
        assert!(matches!(budget.gate(at(NOW), Effect::Read, true), Gate::Go));
        budget.record_used(at(NOW), 5_400);
        let spent = Cause::Spent {
            used: 5_400,
            limit: 6_000,
        };
        assert!(matches!(
            budget.gate(at(NOW), Effect::Read, true),
            Gate::Wait { ms: 40_500, cause } if cause == spent
        ));
        assert!(matches!(
            budget.gate(at(NEXT_MINUTE), Effect::Read, true),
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
                matches!(budget.gate(at(NOW), effect, metered), Gate::Go),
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
            wait_ms(budget.gate(at(NOW + 1), Effect::Read, true)),
            Some(40_499)
        );
        budget.record_used(at(NEXT_MINUTE), 12);
        assert!(matches!(
            budget.gate(at(NEXT_MINUTE), Effect::Read, true),
            Gate::Go
        ));
    }

    #[test]
    fn a_429_for_the_weight_holds_back_every_request_until_it_passes() {
        let mut budget = budget();
        budget.hold(NOW + 3_000, Scope::All);
        for effect in [Effect::Read, Effect::Order, Effect::Cancel] {
            assert_eq!(wait_ms(budget.gate(at(NOW), effect, false)), Some(3_000));
            assert!(matches!(
                budget.gate(at(NOW + 3_000), effect, true),
                Gate::Go
            ));
        }
    }

    #[test]
    fn a_429_for_the_order_count_holds_back_new_orders_alone() {
        let mut budget = budget();
        budget.hold(NOW + 5_000, Scope::Orders);
        assert_eq!(
            wait_ms(budget.gate(at(NOW), Effect::Order, false)),
            Some(5_000)
        );
        assert!(matches!(
            budget.gate(at(NOW), Effect::Cancel, false),
            Gate::Go
        ));
        assert!(matches!(budget.gate(at(NOW), Effect::Read, true), Gate::Go));
    }

    #[test]
    fn a_pause_longer_than_a_minute_fails_at_once_and_names_its_end() {
        let mut budget = budget();
        budget.hold(NOW + 60_001, Scope::All);
        let message = refusal(budget.gate(at(NOW), Effect::Read, true)).expect("a refusal");
        assert!(
            message.contains("no requests until 2027-01-15T08:01:20.001Z"),
            "{message}"
        );
        budget.hold(NOW + 60_000, Scope::All);
        assert!(refusal(budget.gate(at(NOW), Effect::Read, true)).is_some());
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
            let message = refusal(budget.gate(at(NOW), effect, metered)).expect("a refusal");
            assert!(
                message.contains("banned this ip until 2027-01-15T08:02:20Z"),
                "{message}"
            );
        }
        assert!(matches!(
            budget.gate(at(NOW + 120_000), Effect::Order, false),
            Gate::Go
        ));
    }

    #[test]
    fn a_shorter_pause_or_ban_never_shortens_a_longer_one() {
        let mut budget = budget();
        budget.hold(NOW + 9_000, Scope::All);
        budget.hold(NOW + 1_000, Scope::All);
        budget.ban(NOW + 200_000);
        budget.ban(NOW + 1_000);
        assert!(refusal(budget.gate(at(NOW + 150_000), Effect::Read, true)).is_some());
        let mut budget = WeightBudget::new(6_000);
        budget.hold(NOW + 9_000, Scope::All);
        budget.hold(NOW + 1_000, Scope::All);
        assert_eq!(
            wait_ms(budget.gate(at(NOW), Effect::Read, true)),
            Some(9_000)
        );
    }

    // The local clock runs ten minutes behind the exchange's: a pause or a
    // ban lasts as long by either, the weight goes by the exchange's
    // minutes, and every refusal names the exchange's time.
    #[test]
    fn pauses_and_bans_keep_local_time_and_the_weight_keeps_the_exchanges() {
        let skewed = |local_ms: TimestampMs| Now {
            local_ms,
            exchange_ms: local_ms + 600_000,
        };
        let local = NOW - 600_000;
        let mut budget = budget();
        budget.hold(local + 3_000, Scope::All);
        assert_eq!(
            wait_ms(budget.gate(skewed(local), Effect::Read, true)),
            Some(3_000)
        );
        budget.hold(local + 90_000, Scope::All);
        let message = refusal(budget.gate(skewed(local), Effect::Read, true)).expect("held");
        assert!(message.contains("until 2027-01-15T08:01:50Z"), "{message}");
        budget.ban(local + 120_000);
        let message = refusal(budget.gate(skewed(local), Effect::Read, true)).expect("banned");
        assert!(message.contains("until 2027-01-15T08:02:20Z"), "{message}");
        assert!(matches!(
            budget.gate(skewed(local + 120_000), Effect::Read, true),
            Gate::Go
        ));

        budget.record_used(skewed(local + 120_000), 5_400);
        assert_eq!(
            wait_ms(budget.gate(skewed(local + 120_000), Effect::Read, true)),
            Some(40_500)
        );
    }
}
