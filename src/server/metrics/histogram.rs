//! Times counted in buckets as they are measured, without a lock, and read
//! as a Prometheus histogram writes them: for each bound, how many times
//! were no longer, then all of them, and their sum.
//!
//! A time is kept in microseconds, and a bound is a whole number of them,
//! so a histogram's sum is exact and is written without a float.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Times counted under the bounds it was made with.
#[derive(Debug)]
pub(in crate::server) struct Histogram {
    /// The upper bound of each bucket but the last, in microseconds, rising.
    bounds_us: &'static [u64],
    /// One count for each bound, and one for the times beyond the last.
    buckets: Box<[AtomicU64]>,
    sum_us: AtomicU64,
}

impl Histogram {
    /// A histogram with a bucket for each of `bounds_us`, which rise, and
    /// one for the times beyond the last.
    pub(in crate::server) fn new(bounds_us: &'static [u64]) -> Self {
        Self {
            bounds_us,
            buckets: (0..=bounds_us.len()).map(|_| AtomicU64::new(0)).collect(),
            sum_us: AtomicU64::new(0),
        }
    }

    /// Counts one time, in the first bucket whose bound it does not pass.
    pub(in crate::server) fn record(&self, took: Duration) {
        let took_us = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
        let bucket = self.bounds_us.partition_point(|bound| *bound < took_us);
        if let Some(count) = self.buckets.get(bucket) {
            count.fetch_add(1, Ordering::Relaxed);
        }
        self.sum_us.fetch_add(took_us, Ordering::Relaxed);
    }

    /// The times counted so far.
    pub(in crate::server) fn read(&self) -> Times {
        Times {
            bounds_us: self.bounds_us,
            counts: self
                .buckets
                .iter()
                .map(|count| count.load(Ordering::Relaxed))
                .collect(),
            sum: Duration::from_micros(self.sum_us.load(Ordering::Relaxed)),
        }
    }
}

/// What a [`Histogram`] had counted when it was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::server) struct Times {
    bounds_us: &'static [u64],
    counts: Vec<u64>,
    sum: Duration,
}

impl Times {
    /// How many times were counted.
    pub(in crate::server) fn count(&self) -> u64 {
        self.counts.iter().sum()
    }

    /// All the times counted, added up.
    pub(in crate::server) fn sum(&self) -> Duration {
        self.sum
    }

    /// Each bucket in turn: its upper bound, which the last one, of every
    /// time counted, has none of, and how many times were no longer.
    pub(in crate::server) fn buckets(&self) -> impl Iterator<Item = (Option<Duration>, u64)> + '_ {
        let bounds = self
            .bounds_us
            .iter()
            .map(|bound| Some(Duration::from_micros(*bound)))
            .chain(std::iter::once(None));
        let mut no_longer = 0;
        bounds.zip(&self.counts).map(move |(bound, count)| {
            no_longer += count;
            (bound, no_longer)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOUNDS_US: [u64; 3] = [1_000, 10_000, 1_000_000];

    #[test]
    fn a_time_is_counted_in_the_first_bucket_whose_bound_it_does_not_pass() {
        let histogram = Histogram::new(&BOUNDS_US);
        for took_us in [0, 1_000, 1_001, 10_000, 999_999, 1_000_001] {
            histogram.record(Duration::from_micros(took_us));
        }
        // A time no clock could have measured is counted beyond the last.
        histogram.record(Duration::MAX);
        let read = histogram.read();
        assert_eq!(read.count(), 7);
        let no_longer: Vec<(Option<Duration>, u64)> = read.buckets().collect();
        assert_eq!(
            no_longer,
            [
                (Some(Duration::from_millis(1)), 2),
                (Some(Duration::from_millis(10)), 4),
                (Some(Duration::from_secs(1)), 5),
                (None, 7),
            ]
        );
    }

    #[test]
    fn a_histogram_that_counted_nothing_reads_as_empty_buckets() {
        let read = Histogram::new(&BOUNDS_US).read();
        assert_eq!(read.count(), 0);
        assert_eq!(read.sum(), Duration::ZERO);
        assert!(read.buckets().all(|(_, no_longer)| no_longer == 0));
        assert_eq!(read.buckets().count(), 4);
    }
}
