//! Binance's limits on what this process may send, as its answers report
//! them: the request weight the current minute has used, the pause a 429
//! asks for, and the ban a 418 announces. The transport asks
//! [`WeightBudget::gate`] before every send, at a [`Now`]: pauses and bans
//! are kept by the steady clock, so that neither a reading of the
//! exchange's clock nor a change to the local one moves them, and the
//! minute's weight by the exchange's clock, whose minutes Binance counts.
//!
//! A read waits for the next minute once the minute has used
//! [`READ_SHARE_PERCENT`] of the product's weight, so that orders and
//! cancels, which never wait for the weight, keep the rest. A 429 holds
//! back what it limits: every request when the IP's weight is spent, new
//! orders alone when the account placed too many (-1015). Binance counts
//! the weight and bans per IP, and orders per account, so the transport
//! keeps an account's pause of new orders beside its credentials and hands
//! it to the gate. A 418 refuses every request until the ban ends. Nothing
//! waits longer than [`MAX_WAIT_MS`]: a longer pause fails at once.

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
    /// The end of a 429's pause for every request, by the steady clock.
    held_until_ms: Option<i64>,
    /// The end of a 418's ban, by the steady clock.
    banned_until_ms: Option<i64>,
}

#[derive(Clone, Copy, Debug)]
struct Used {
    /// The reading of the exchange's clock that dated it, as [`Now`]
    /// counts them.
    reading: u32,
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
            banned_until_ms: None,
        }
    }

    /// Records the weight Binance reported as used in the exchange's
    /// minute of `now`. Answers within one minute can arrive out of order,
    /// so the highest one counts, and one dated to a minute before the one
    /// recorded, read late or behind another thread's, changes nothing. A
    /// later reading of the exchange's clock dates a weight better than an
    /// earlier one, or than the local clock before the first, which may
    /// have put it in a minute yet to come: a weight it dates replaces
    /// theirs, and one they date never replaces its.
    pub(super) fn record_used(&mut self, now: Now, weight: u32) {
        let minute = now.exchange_ms.div_euclid(MINUTE_MS);
        let dated = (now.reading, minute);
        let weight = match self.used {
            Some(used) if (used.reading, used.minute) > dated => return,
            Some(used) if (used.reading, used.minute) == dated => used.weight.max(weight),
            _ => weight,
        };
        self.used = Some(Used {
            reading: now.reading,
            minute,
            weight,
        });
    }

    /// Records a 429's pause of every request, until steady time
    /// `until_ms`.
    pub(super) fn hold(&mut self, until_ms: i64) {
        extend(&mut self.held_until_ms, until_ms);
    }

    /// Records a 418's ban, until steady time `until_ms`.
    pub(super) fn ban(&mut self, until_ms: i64) {
        extend(&mut self.banned_until_ms, until_ms);
    }

    /// Whether a request that does `effect` may go at `now`. A `metered`
    /// request is a read the weight budget may hold back; a read of the
    /// exchange's clock is not, since an order may be waiting on it.
    /// `orders_held_until_ms` is the end of the pause the account's new
    /// orders are under. A refusal dates the end of what refuses by the
    /// exchange's clock.
    pub(super) fn gate(
        &self,
        now: Now,
        effect: Effect,
        metered: bool,
        orders_held_until_ms: Option<i64>,
    ) -> Gate {
        let steady_ms = now.steady_ms;
        if let Some(until_ms) = self.banned_until_ms.filter(|until| steady_ms < *until) {
            return Gate::Refuse(banned(now.on_exchange(until_ms)));
        }
        let orders_held = orders_held_until_ms.filter(|_| effect == Effect::Order);
        let held = self.held_until_ms.into_iter().chain(orders_held).max();
        if let Some(until_ms) = held.filter(|until| steady_ms < *until) {
            let wait_ms = until_ms.saturating_sub(steady_ms);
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
            // A weight an earlier reading of the clock dated may stand in a
            // minute that is not its own, until the next answer dates one.
            let current =
                used.reading == now.reading && used.minute == now.exchange_ms.div_euclid(MINUTE_MS);
            if spent && current {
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

/// Moves the end of a pause or a ban to `until_ms` where that is later: a
/// shorter one never shortens a longer one.
pub(super) fn extend(end: &mut Option<i64>, until_ms: i64) {
    *end = Some(end.map_or(until_ms, |end| end.max(until_ms)));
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
mod tests;
