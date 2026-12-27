//! A count Binance keeps over windows of one length, as this process knows
//! it: the request weight of a minute, or an account's new orders in ten
//! seconds. A window starts at a multiple of its length by the exchange's
//! clock, so a count belongs to whichever window the latest reading of that
//! clock puts its moment in.

use super::super::clock::Now;

/// How far into the next window a wait for it reaches, so that a clock read
/// a little early still lands in Binance's next one.
const NEXT_WINDOW_MARGIN_MS: i64 = 500;

#[derive(Clone, Copy, Debug)]
pub(super) struct Window {
    length_ms: i64,
    /// The highest count of the window last heard of.
    latest: Option<Counted>,
}

#[derive(Clone, Copy, Debug)]
struct Counted {
    /// When the answer that reported it arrived, by the steady clock.
    at_ms: i64,
    count: u32,
}

impl Window {
    pub(super) fn new(length_ms: i64) -> Self {
        Self {
            length_ms,
            latest: None,
        }
    }

    /// Records the count Binance reported in an answer that arrived at
    /// steady time `answered_ms`. Its window is the exchange's, as the
    /// reading of the exchange's clock at `now` places that moment, and so
    /// is the window of the count recorded before it: a reading that moves
    /// the clock across the start of a window moves both alike. Answers
    /// within one window can arrive out of order, so the highest count
    /// stands, and one from a window before the one recorded, read late or
    /// behind another thread's, changes nothing.
    pub(super) fn record(&mut self, now: Now, answered_ms: i64, count: u32) {
        let window = |steady_ms| self.index(now, steady_ms);
        let latest = match self.latest {
            Some(latest) if window(latest.at_ms) > window(answered_ms) => return,
            Some(latest) if window(latest.at_ms) == window(answered_ms) => Counted {
                at_ms: latest.at_ms.max(answered_ms),
                count: latest.count.max(count),
            },
            _ => Counted {
                at_ms: answered_ms,
                count,
            },
        };
        self.latest = Some(latest);
    }

    /// Counts one more, now.
    pub(super) fn add(&mut self, now: Now) {
        let count = self.count(now).saturating_add(1);
        self.record(now, now.steady_ms, count);
    }

    /// The count of the window `now` falls in, 0 where none was recorded.
    pub(super) fn count(&self, now: Now) -> u32 {
        self.latest
            .filter(|latest| self.index(now, latest.at_ms) == self.index(now, now.steady_ms))
            .map_or(0, |latest| latest.count)
    }

    fn index(&self, now: Now, steady_ms: i64) -> i64 {
        now.on_exchange(steady_ms).div_euclid(self.length_ms)
    }
}

/// How long the window of `length_ms` that `now` falls in still lasts, in
/// milliseconds.
pub(super) fn left_ms(length_ms: i64, now: Now) -> i64 {
    length_ms - now.exchange_ms.rem_euclid(length_ms)
}

/// How long a wait at `now` for the next window of `length_ms` lasts, in
/// milliseconds.
pub(super) fn until_next_ms(length_ms: i64, now: Now) -> i64 {
    left_ms(length_ms, now).saturating_add(NEXT_WINDOW_MARGIN_MS)
}
