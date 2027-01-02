//! What a webhook listener counts: every delivery it answered, by what
//! it came to. The counts are the listener's own, read by whoever hosts
//! it, and name no profile.

use std::sync::atomic::{AtomicU64, Ordering};

/// How many deliveries a listener answered, by what each came to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeliveryCounts {
    /// Recorded for the first time, and not refused.
    pub recorded: u64,
    /// Recorded for the first time, and refused: stale, or for another
    /// profile than its URL's.
    pub rejected: u64,
    /// A delivery already recorded.
    pub duplicate: u64,
    /// Another payload under a recorded signal's ID.
    pub conflict: u64,
    /// A body that is not a signal.
    pub invalid: u64,
    /// A delivery its edge did not verify.
    pub unverified: u64,
    /// A URL of no profile.
    pub unknown_route: u64,
    /// One more than a profile's address takes in a minute.
    pub rate_limited: u64,
    /// Not known to be recorded, and answered for its sender to deliver
    /// again.
    pub not_recorded: u64,
}

/// What a delivery came to, as it is counted.
#[derive(Clone, Copy)]
pub(super) enum Outcome {
    Recorded,
    Rejected,
    Duplicate,
    Conflict,
    Invalid,
    Unverified,
    UnknownRoute,
    RateLimited,
    NotRecorded,
}

/// The counts as a listener keeps them, one for each outcome.
#[derive(Debug, Default)]
pub(super) struct Counts([AtomicU64; 9]);

impl Counts {
    pub(super) fn count(&self, outcome: Outcome) {
        self.0[outcome as usize].fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn read(&self) -> DeliveryCounts {
        let read = |outcome: Outcome| self.0[outcome as usize].load(Ordering::Relaxed);
        DeliveryCounts {
            recorded: read(Outcome::Recorded),
            rejected: read(Outcome::Rejected),
            duplicate: read(Outcome::Duplicate),
            conflict: read(Outcome::Conflict),
            invalid: read(Outcome::Invalid),
            unverified: read(Outcome::Unverified),
            unknown_route: read(Outcome::UnknownRoute),
            rate_limited: read(Outcome::RateLimited),
            not_recorded: read(Outcome::NotRecorded),
        }
    }
}
