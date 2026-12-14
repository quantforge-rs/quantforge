//! Binance's clock as this process knows it: the offset of the exchange's
//! time from the local clock. The transport reads it from the product's
//! time endpoint before the first signed request, again after Binance
//! refuses a request's timestamp (-1021), and whenever a caller asks for
//! the server time; every signed request is then timed by it. The local
//! clock, the steady clock that times pauses and bans, and the timer the
//! transport waits on are a [`Pause`]; a moment read by the steady clock and
//! by the exchange's is a [`Now`].

use std::fmt;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tracing::warn;

use crate::{TimestampMs, now_utc_ms};

/// Where the transport reads the time and waits: the system's clocks and
/// tokio's timer, or a test's own. `now_ms` is the local clock, which the
/// exchange's is read against. `steady_ms` counts milliseconds from an
/// arbitrary start and never moves when the local clock is set, so a pause
/// or a ban is timed by it.
#[async_trait]
pub(super) trait Pause: fmt::Debug + Send + Sync {
    fn now_ms(&self) -> TimestampMs;
    fn steady_ms(&self) -> i64;
    async fn sleep(&self, ms: u64);
}

#[derive(Debug)]
pub(super) struct SystemPause {
    started: Instant,
}

impl SystemPause {
    pub(super) fn new() -> Self {
        Self {
            started: Instant::now(),
        }
    }
}

#[async_trait]
impl Pause for SystemPause {
    fn now_ms(&self) -> TimestampMs {
        now_utc_ms()
    }

    fn steady_ms(&self) -> i64 {
        i64::try_from(self.started.elapsed().as_millis()).unwrap_or(i64::MAX)
    }

    async fn sleep(&self, ms: u64) {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
}

/// Binance refuses a timestamp more than a second ahead of its own clock:
/// a reading further off than this warns.
pub(super) const DRIFT_WARN_MS: i64 = 1_000;

/// A moment by the steady clock and by the exchange's, as the
/// [`ServerClock`] knows it: `reading` counts the readings of the
/// exchange's clock so far, and the exchange's time comes from the last of
/// them, or is the local time until the first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Now {
    pub(super) steady_ms: i64,
    pub(super) exchange_ms: TimestampMs,
    pub(super) reading: u32,
}

impl Now {
    /// Whether the exchange's time comes from a reading of its clock.
    pub(super) fn synced(self) -> bool {
        self.reading > 0
    }

    /// `steady_ms`, a time by the steady clock, by the exchange's.
    pub(super) fn on_exchange(self, steady_ms: i64) -> TimestampMs {
        steady_ms.saturating_add(self.exchange_ms.saturating_sub(self.steady_ms))
    }

    /// `exchange_ms`, a time by the exchange's clock, by the steady one.
    pub(super) fn on_steady(self, exchange_ms: TimestampMs) -> i64 {
        exchange_ms.saturating_sub(self.exchange_ms.saturating_sub(self.steady_ms))
    }
}

#[derive(Debug, Default)]
pub(super) struct ServerClock {
    offset_ms: Option<i64>,
    /// How many times the exchange's clock was read.
    readings: u32,
}

impl ServerClock {
    /// Whether the exchange's clock was read yet.
    pub(super) fn is_read(&self) -> bool {
        self.offset_ms.is_some()
    }

    /// Records a reading of the exchange's clock, `server_ms`, asked for at
    /// local time `sent_ms` and answered at `received_ms`: the exchange read
    /// its clock about halfway between. Returns the new offset.
    pub(super) fn record(
        &mut self,
        server_ms: TimestampMs,
        sent_ms: TimestampMs,
        received_ms: TimestampMs,
    ) -> i64 {
        let elapsed = received_ms.saturating_sub(sent_ms).max(0);
        let midpoint = sent_ms.saturating_add(elapsed / 2);
        let offset = server_ms.saturating_sub(midpoint);
        if offset.saturating_abs() > DRIFT_WARN_MS {
            let direction = if offset > 0 { "behind" } else { "ahead of" };
            warn!(
                offset_ms = offset,
                "the local clock is {} ms {direction} binance's: signed requests are timed by \
                 binance's clock, but synchronize this machine's clock",
                offset.saturating_abs()
            );
        }
        self.offset_ms = Some(offset);
        self.readings = self.readings.saturating_add(1);
        offset
    }

    /// The exchange's time at local time `local_ms`: by the offset last
    /// read, or the local time itself until the clock is read.
    pub(super) fn exchange_ms(&self, local_ms: TimestampMs) -> TimestampMs {
        local_ms.saturating_add(self.offset_ms.unwrap_or(0))
    }

    /// The moment the local clock reads `local_ms` and the steady clock
    /// `steady_ms`.
    pub(super) fn now(&self, local_ms: TimestampMs, steady_ms: i64) -> Now {
        Now {
            steady_ms,
            exchange_ms: self.exchange_ms(local_ms),
            reading: self.readings,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unread_clock_is_the_local_one() {
        let clock = ServerClock::default();
        assert!(!clock.is_read());
        assert_eq!(clock.exchange_ms(1_000), 1_000);
    }

    // The exchange answered halfway through the round trip: a 400 ms trip
    // whose answer says 10_500 puts the local clock 10_300 behind it.
    #[test]
    fn a_reading_is_placed_at_the_middle_of_its_round_trip() {
        let mut clock = ServerClock::default();
        assert_eq!(clock.record(20_500, 10_000, 10_400), 10_300);
        assert!(clock.is_read());
        assert_eq!(clock.exchange_ms(11_000), 21_300);
    }

    #[test]
    fn a_later_reading_replaces_the_offset_whichever_way_the_clock_drifted() {
        let mut clock = ServerClock::default();
        clock.record(50_000, 10_000, 10_000);
        assert_eq!(clock.record(9_000, 10_000, 10_000), -1_000);
        assert_eq!(clock.exchange_ms(10_000), 9_000);
        assert_eq!(clock.now(10_000, 0).reading, 2);
    }

    // A reply that reached the process before its request left, by the
    // local clock, counts as an instant round trip.
    #[test]
    fn a_round_trip_that_went_back_in_time_counts_as_instant() {
        let mut clock = ServerClock::default();
        assert_eq!(clock.record(5_000, 10_000, 9_000), -5_000);
    }

    // Ten minutes behind the exchange, with the steady clock at 5 s: a
    // moment converts each way, and is synced once the clock was read.
    #[test]
    fn a_moment_converts_a_time_from_either_clock_to_the_other() {
        let mut clock = ServerClock::default();
        assert!(!clock.now(100_000, 5_000).synced());
        clock.record(700_000, 100_000, 100_000);
        let now = clock.now(100_000, 5_000);
        assert!(now.synced());
        assert_eq!(now.exchange_ms, 700_000);
        assert_eq!(now.on_exchange(35_000), 730_000);
        assert_eq!(now.on_steady(730_000), 35_000);
    }

    #[test]
    fn readings_at_the_ends_of_time_saturate_rather_than_overflow() {
        let mut clock = ServerClock::default();
        let offset = clock.record(TimestampMs::MAX, TimestampMs::MIN, TimestampMs::MAX);
        assert_eq!(clock.exchange_ms(TimestampMs::MAX), TimestampMs::MAX);
        assert!(offset > 0);
    }
}
