//! A rate of requests: how many of one kind the server answers in a
//! minute, and the turn each of them takes. A minute's worth pass at once,
//! and from then on one more each time a minute's share of one has gone
//! by, so a client that keeps to the rate is never refused, and one that
//! does not is told in how many seconds to ask again. A refused request
//! takes no turn: asking early costs the answer and nothing else.
//!
//! The count is the server's, over every caller its policy lets in: the
//! command line's policies know one caller each, so it is that caller's.

use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use super::refusal::Refusal;

/// A minute in nanoseconds: what one turn takes of the rate's time.
const MINUTE_NS: u128 = 60_000_000_000;

/// A second in nanoseconds.
const SECOND_NS: u128 = 1_000_000_000;

/// One kind of request, and how many of it pass in a minute.
#[derive(Debug)]
pub(super) struct Rate {
    /// The limit's name, as a refusal states it.
    name: &'static str,
    /// What is counted and by whom, as a refusal words it: `submissions
    /// and reruns this server takes`.
    counted: &'static str,
    per_min: u64,
    /// When the rate began to count.
    since: Instant,
    /// How far the turns taken reach, in nanoseconds since `since` times
    /// the rate: a minute more for each turn, so every sum is exact.
    reach: Mutex<u128>,
}

impl Rate {
    /// The rate `name` of `per_min` requests a minute, at least 1.
    pub(super) fn new(name: &'static str, counted: &'static str, per_min: u64) -> Self {
        Self {
            name,
            counted,
            per_min: per_min.max(1),
            since: Instant::now(),
            reach: Mutex::new(0),
        }
    }

    /// How many requests pass in a minute.
    pub(super) fn per_min(&self) -> u64 {
        self.per_min
    }

    /// Takes one request's turn, or refuses the request as one too many,
    /// with the seconds after which it can pass.
    pub(super) fn turn(&self) -> Result<(), Refusal> {
        self.turn_at(Instant::now())
    }

    /// [`Rate::turn`], at `now`.
    fn turn_at(&self, now: Instant) -> Result<(), Refusal> {
        self.take(now).map_err(|secs| {
            let message = format!(
                "this request is one more than the {} {} in a minute; ask again in {secs} s",
                self.per_min, self.counted
            );
            Refusal::rate_limited(message, self.name, self.per_min, secs)
        })
    }

    /// Takes a turn at `now`, or answers in how many whole seconds, 1 at
    /// the least, one is free.
    fn take(&self, now: Instant) -> Result<(), u64> {
        let rate = u128::from(self.per_min);
        let elapsed = now.saturating_duration_since(self.since).as_nanos();
        // Time is counted in nanoseconds times the rate, in which a turn
        // takes a minute whatever the rate is, and a minute's worth of
        // turns is all that is ever ahead of the clock.
        let at = elapsed.saturating_mul(rate);
        let room = at.saturating_add(MINUTE_NS.saturating_mul(rate));
        let mut reach = self.reach.lock().unwrap_or_else(PoisonError::into_inner);
        let taken = (*reach).max(at).saturating_add(MINUTE_NS);
        if taken <= room {
            *reach = taken;
            return Ok(());
        }
        let wait_ns = (taken - room).div_ceil(rate);
        let secs = wait_ns.div_ceil(SECOND_NS).max(1);
        Err(u64::try_from(secs).unwrap_or(u64::MAX))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{ErrorCode, Limit};
    use std::time::Duration;

    fn rate(per_min: u64) -> Rate {
        Rate::new(
            Limit::MAX_SUBMISSIONS_PER_MIN,
            "tests this server runs",
            per_min,
        )
    }

    fn after(rate: &Rate, millis: u64) -> Instant {
        rate.since + Duration::from_millis(millis)
    }

    #[test]
    fn a_minutes_worth_passes_at_once_and_the_next_waits_its_share_of_the_minute() {
        let rate = rate(4);
        let start = after(&rate, 0);
        for turn in 1..=4 {
            assert_eq!(rate.take(start), Ok(()), "turn {turn}");
        }
        // A quarter of a minute for each turn.
        assert_eq!(rate.take(start), Err(15));
        assert_eq!(rate.take(after(&rate, 14_000)), Err(1));
        assert_eq!(rate.take(after(&rate, 14_999)), Err(1));
        assert_eq!(rate.take(after(&rate, 15_000)), Ok(()));
        assert_eq!(rate.take(after(&rate, 15_000)), Err(15));
        // Two shares later, two turns and no more.
        assert_eq!(rate.take(after(&rate, 45_000)), Ok(()));
        assert_eq!(rate.take(after(&rate, 45_000)), Ok(()));
        assert_eq!(rate.take(after(&rate, 45_000)), Err(15));
    }

    #[test]
    fn a_refused_request_takes_no_turn() {
        let rate = rate(1);
        assert_eq!(rate.take(after(&rate, 0)), Ok(()));
        for early in [1, 20_000, 59_999] {
            assert!(rate.take(after(&rate, early)).is_err(), "{early} ms");
        }
        // However often it was asked meanwhile, the minute ends on time.
        assert_eq!(rate.take(after(&rate, 60_000)), Ok(()));
    }

    #[test]
    fn a_wait_is_whole_seconds_rounded_up_and_never_none() {
        let rate = rate(1);
        assert_eq!(rate.take(after(&rate, 0)), Ok(()));
        assert_eq!(rate.take(after(&rate, 0)), Err(60));
        assert_eq!(rate.take(after(&rate, 1)), Err(60));
        assert_eq!(rate.take(after(&rate, 1_000)), Err(59));
        assert_eq!(rate.take(after(&rate, 59_001)), Err(1));
        // A share shorter than a second still waits one.
        let fast = self::rate(6_000);
        let start = after(&fast, 0);
        for _ in 0..6_000 {
            assert_eq!(fast.take(start), Ok(()));
        }
        assert_eq!(fast.take(start), Err(1));
        assert_eq!(fast.take(after(&fast, 10)), Ok(()));
    }

    #[test]
    fn an_idle_rate_never_saves_more_than_a_minutes_worth() {
        let rate = rate(3);
        let late = after(&rate, 3_600_000);
        for _ in 0..3 {
            assert_eq!(rate.take(late), Ok(()));
        }
        assert_eq!(rate.take(late), Err(20));
    }

    #[test]
    fn a_rate_that_does_not_divide_the_minute_lets_exactly_its_count_through() {
        // 60 s / 7 is no whole number of nanoseconds.
        let rate = rate(7);
        let start = after(&rate, 0);
        let passed = (0..20).filter(|_| rate.take(start).is_ok()).count();
        assert_eq!(passed, 7);
        // Over the next minute, seven more and not eight.
        let passed = (1..=60_000)
            .filter(|ms| rate.take(after(&rate, *ms)).is_ok())
            .count();
        assert_eq!(passed, 7);
    }

    #[test]
    fn a_rate_of_none_is_one_and_the_largest_never_overflows() {
        let least = rate(0);
        assert_eq!(least.per_min(), 1);
        assert_eq!(least.take(after(&least, 0)), Ok(()));
        assert_eq!(least.take(after(&least, 0)), Err(60));
        // A century on, at the largest rate there is.
        let most = rate(u64::MAX);
        let late = most.since + Duration::from_secs(3_200_000_000);
        assert_eq!(most.take(late), Ok(()));
        assert_eq!(most.take(late), Ok(()));
    }

    #[test]
    fn a_time_before_the_rate_began_counts_as_its_beginning() {
        let rate = rate(1);
        let before = rate.since.checked_sub(Duration::from_secs(5));
        assert_eq!(rate.take(before.unwrap_or(rate.since)), Ok(()));
        assert_eq!(rate.take(rate.since), Err(60));
    }

    #[test]
    fn a_refusal_names_the_rate_its_value_and_the_seconds_to_wait() {
        let rate = rate(2);
        let start = after(&rate, 0);
        assert!(rate.turn_at(start).is_ok());
        assert!(rate.turn_at(start).is_ok());
        let refusal = rate.turn_at(start).expect_err("one too many");
        assert_eq!(refusal.code, ErrorCode::RateLimited);
        assert_eq!(
            refusal.message,
            "this request is one more than the 2 tests this server runs in a minute; ask again \
             in 30 s"
        );
        let body = refusal.into_body();
        assert_eq!(
            body.limit,
            Some(Limit::new(Limit::MAX_SUBMISSIONS_PER_MIN, 2))
        );
    }
}
