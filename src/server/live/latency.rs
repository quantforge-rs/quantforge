//! How long a bar takes on its way through the server: from the moment its
//! ingester took it in, and from the moment the store answered for it, each
//! to the moment the bar had been handed to every session that follows its
//! market. Both are counted in buckets as bars are handed on, without a
//! lock, and read as a [`PublishLatency`], whose buckets a metrics route
//! writes out as they are.
//!
//! Handed to a session means on its queue, or, for a session that has
//! fallen behind, counted among the bars it is told it lost as it is
//! closed: the hand-over is over either way, and a slow client takes no
//! bar's time out of the count. The time a frame then waits in a queue, and
//! on its way to the client, is not part of it.
//!
//! A time says nothing of where a bar went or came from: no market, no
//! session and nothing of the store is kept with it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::ports::Arrival;

/// The upper bounds of the buckets, in microseconds: from a tenth of a
/// millisecond, below which a bar that has no one to go to is handed on, to
/// ten seconds, more than a write is given.
const BOUNDS_US: [u64; 16] = [
    100, 250, 500, 1_000, 2_500, 5_000, 10_000, 25_000, 50_000, 100_000, 250_000, 500_000,
    1_000_000, 2_500_000, 5_000_000, 10_000_000,
];

/// One bucket for each bound, and one for the times beyond the last.
const BUCKETS: usize = BOUNDS_US.len() + 1;

/// Times counted as they are measured.
#[derive(Debug, Default)]
struct Counted {
    buckets: [AtomicU64; BUCKETS],
    sum_us: AtomicU64,
}

impl Counted {
    fn record(&self, took: Duration) {
        let took_us = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
        let bucket = BOUNDS_US.partition_point(|bound| *bound < took_us);
        self.buckets[bucket].fetch_add(1, Ordering::Relaxed);
        self.sum_us.fetch_add(took_us, Ordering::Relaxed);
    }

    fn read(&self) -> LatencyHistogram {
        LatencyHistogram {
            counts: std::array::from_fn(|bucket| self.buckets[bucket].load(Ordering::Relaxed)),
            sum: Duration::from_micros(self.sum_us.load(Ordering::Relaxed)),
        }
    }
}

/// The two times of every bar a server handed on.
#[derive(Debug, Default)]
pub(super) struct Latency {
    ingest_to_publish: Counted,
    commit_to_publish: Counted,
}

impl Latency {
    /// Counts a bar that arrived as `arrival` says and was handed on at
    /// `published`.
    pub(super) fn record(&self, arrival: &Arrival, published: Instant) {
        self.ingest_to_publish
            .record(published.saturating_duration_since(arrival.ingested));
        self.commit_to_publish
            .record(published.saturating_duration_since(arrival.committed));
    }

    pub(super) fn read(&self) -> PublishLatency {
        PublishLatency {
            ingest_to_publish: self.ingest_to_publish.read(),
            commit_to_publish: self.commit_to_publish.read(),
        }
    }
}

/// How long the bars a server handed on took, as it stood when it was read:
/// [`LiveBars::latency`](super::LiveBars::latency).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishLatency {
    /// From the moment the server took a bar in to the moment the bar had
    /// been handed to every session that follows its market: on its queue,
    /// or among what a session that fell behind lost. The store's commit
    /// lies in between, and for a bar that came in a page, the commit of
    /// the whole page.
    pub ingest_to_publish: LatencyHistogram,
    /// From the moment the store answered that it holds a bar to the moment
    /// the bar had been handed to those sessions: what handing a bar on
    /// costs by itself.
    pub commit_to_publish: LatencyHistogram,
}

/// Times counted in buckets, each bucket the times no longer than its
/// bound, as a Prometheus histogram counts them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LatencyHistogram {
    /// How many times fell in each bucket, and beyond the last bound.
    counts: [u64; BUCKETS],
    sum: Duration,
}

impl LatencyHistogram {
    /// How many times were counted.
    pub fn count(&self) -> u64 {
        self.counts.iter().sum()
    }

    /// All the times counted, added up.
    pub fn sum(&self) -> Duration {
        self.sum
    }

    /// Each bucket in turn: its upper bound, which the last one, of every
    /// time counted, has none of, and how many times were no longer.
    pub fn buckets(&self) -> impl Iterator<Item = (Option<Duration>, u64)> + '_ {
        let bounds = BOUNDS_US
            .iter()
            .map(|bound| Some(Duration::from_micros(*bound)))
            .chain(std::iter::once(None));
        let mut no_longer = 0;
        bounds.zip(&self.counts).map(move |(bound, count)| {
            no_longer += count;
            (bound, no_longer)
        })
    }

    /// A time that `percent` of the times counted were no longer than: the
    /// bound of the bucket that one of them fell in, so the time itself may
    /// have been shorter. `None` where nothing was counted, and where that
    /// time was longer than the last bound.
    pub fn percentile(&self, percent: u8) -> Option<Duration> {
        let count = self.count();
        if count == 0 {
            return None;
        }
        // The rank of the time asked for, the first being 1.
        let rank = count
            .saturating_mul(u64::from(percent.min(100)))
            .div_ceil(100)
            .max(1);
        self.buckets()
            .find(|(_, no_longer)| *no_longer >= rank)
            .and_then(|(bound, _)| bound)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn micros(micros: u64) -> Duration {
        Duration::from_micros(micros)
    }

    #[test]
    fn a_time_is_counted_in_the_first_bucket_whose_bound_it_does_not_pass() {
        let counted = Counted::default();
        for took in [0, 100, 101, 250, 9_999, 10_000, 10_000_000, 10_000_001] {
            counted.record(micros(took));
        }
        // A time no clock could have measured is counted beyond the last.
        counted.record(Duration::MAX);
        let read = counted.read();
        assert_eq!(read.count(), 9);
        let no_longer: Vec<(Option<Duration>, u64)> = read.buckets().collect();
        assert_eq!(no_longer.len(), 17);
        assert_eq!(no_longer[0], (Some(micros(100)), 2));
        assert_eq!(no_longer[1], (Some(micros(250)), 4));
        assert_eq!(no_longer[5], (Some(micros(5_000)), 4));
        assert_eq!(no_longer[6], (Some(micros(10_000)), 6));
        assert_eq!(no_longer[15], (Some(micros(10_000_000)), 7));
        assert_eq!(no_longer[16], (None, 9));
        // Each bucket holds the ones before it.
        assert!(no_longer.windows(2).all(|pair| pair[0].1 <= pair[1].1));
    }

    #[test]
    fn a_percentile_is_the_bound_of_the_bucket_its_time_fell_in() {
        let counted = Counted::default();
        assert_eq!(counted.read().percentile(50), None, "nothing counted");
        // Ninety-eight bars in 0.3 ms, one in 4 ms, one in 30 s.
        for _ in 0..98 {
            counted.record(micros(300));
        }
        counted.record(micros(4_000));
        counted.record(Duration::from_secs(30));
        let read = counted.read();
        assert_eq!(read.count(), 100);
        assert_eq!(read.percentile(0), Some(micros(500)), "the shortest");
        assert_eq!(read.percentile(50), Some(micros(500)));
        assert_eq!(read.percentile(98), Some(micros(500)));
        assert_eq!(read.percentile(99), Some(micros(5_000)));
        assert_eq!(read.percentile(100), None, "longer than any bound");
        assert_eq!(read.percentile(200), None, "no more than all of them");
        let sum = micros(98 * 300 + 4_000) + Duration::from_secs(30);
        assert_eq!(read.sum(), sum);
    }

    #[test]
    fn a_bar_is_counted_from_when_it_came_in_and_from_when_the_store_had_it() {
        let latency = Latency::default();
        let ingested = Instant::now();
        let arrival = Arrival {
            ingest_ms: 0,
            ingested,
            committed: ingested + micros(6_000),
        };
        latency.record(&arrival, ingested + micros(6_200));
        // A clock that read earlier than the bar's own counts as no time.
        latency.record(&arrival, ingested);
        let read = latency.read();
        assert_eq!(read.ingest_to_publish.sum(), micros(6_200));
        assert_eq!(read.ingest_to_publish.percentile(100), Some(micros(10_000)));
        assert_eq!(read.commit_to_publish.sum(), micros(200));
        assert_eq!(read.commit_to_publish.percentile(100), Some(micros(250)));
        assert_eq!(read.commit_to_publish.count(), 2);
    }
}
