//! How the engines go on after a stream they follow is lost: the waits
//! before its connection is opened again ([`Backoff`]), and which failures
//! pass by themselves ([`passes`]). Data sync follows a market's candles by
//! them, and a live run its account.

use std::collections::hash_map::RandomState;
use std::error::Error as StdError;
use std::hash::BuildHasher;
use std::time::Duration;

use crate::{ExchangeError, ExchangeErrorKind};

/// The wait after the first failure in a row.
pub(super) const FIRST_WAIT: Duration = Duration::from_secs(1);

/// The longest wait, however many failures came in a row.
pub(super) const LONGEST_WAIT: Duration = Duration::from_secs(60);

/// How long a connection that brought nothing has to last to count as a
/// steady one: its end starts the waits over.
pub(super) const STEADY: Duration = Duration::from_secs(60);

/// The waits before a connection is opened again: [`FIRST_WAIT`] after the
/// first failure in a row, twice the one before after each failure more,
/// up to [`LONGEST_WAIT`], each one cut to between half of that and all of
/// it at random, so that the clients one outage dropped do not all come
/// back at the same moment.
#[derive(Debug, Default)]
pub(super) struct Backoff {
    failures: u32,
}

impl Backoff {
    /// The wait a failure earns before it is cut: [`FIRST_WAIT`] doubled
    /// for every failure in a row before it, up to [`LONGEST_WAIT`].
    fn step(&self) -> Duration {
        let doublings = self.failures.saturating_sub(1).min(16);
        FIRST_WAIT.saturating_mul(1 << doublings).min(LONGEST_WAIT)
    }

    /// Counts one failure more, and returns the wait it earns, cut by
    /// `random` to between half its step and all of it.
    pub(super) fn failed(&mut self, random: u64) -> Duration {
        self.failures = self.failures.saturating_add(1);
        cut(self.step(), random)
    }

    /// The wait before a try that nothing suggests would end otherwise, as
    /// after the exchange refused the credentials: the longest one, cut by
    /// `random` alike, whatever failed before.
    pub(super) fn refused(random: u64) -> Duration {
        cut(LONGEST_WAIT, random)
    }

    /// Starts the waits over, after a connection that was a steady one.
    pub(super) fn reset(&mut self) {
        self.failures = 0;
    }
}

/// `step` cut by `random` to between half of it and all of it.
fn cut(step: Duration, random: u64) -> Duration {
    let step_ms = u64::try_from(step.as_millis()).unwrap_or(u64::MAX);
    let half_ms = step_ms / 2;
    Duration::from_millis(half_ms + random % (step_ms - half_ms + 1))
}

/// A number this process cannot foresee: the hash of nothing under keys
/// drawn for each hasher.
pub(super) fn random() -> u64 {
    RandomState::new().hash_one(())
}

/// Whether `err` passes by itself: a connection lost or never made, an
/// exchange that is busy or answered nothing it vouches for, or one that
/// asks for a pause.
pub(super) fn passes(err: &ExchangeError) -> bool {
    matches!(
        err.kind(),
        ExchangeErrorKind::Transport
            | ExchangeErrorKind::Unavailable
            | ExchangeErrorKind::OutcomeUnknown
            | ExchangeErrorKind::RateLimited
    )
}

/// An error and the errors under it, on one line, as a warning shows it.
pub(super) fn chain(err: &dyn StdError) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_waits_double_from_a_second_to_a_minute_each_cut_to_between_half_and_all() {
        let mut backoff = Backoff::default();
        for (failures, step_s) in [1_u64, 2, 4, 8, 16, 32, 60, 60, 60].into_iter().enumerate() {
            let step = Duration::from_secs(step_s);
            let failures = u32::try_from(failures).expect("a count");
            let cut = |random| Backoff { failures }.failed(random);
            assert_eq!(cut(0), step / 2);
            assert_eq!(cut(step_s * 500), step);
            assert_eq!(cut(step_s * 500 + 1), step / 2);
            backoff.failed(0);
            assert_eq!(backoff.step(), step);
        }
        backoff.reset();
        assert_eq!(backoff.step(), FIRST_WAIT);
        assert_eq!(Backoff::refused(0), LONGEST_WAIT / 2);
        assert_eq!(Backoff::refused(30_000), LONGEST_WAIT);
    }

    #[test]
    fn only_a_failure_that_passes_is_waited_out() {
        for kind in [
            ExchangeErrorKind::Transport,
            ExchangeErrorKind::Unavailable,
            ExchangeErrorKind::OutcomeUnknown,
            ExchangeErrorKind::RateLimited,
        ] {
            assert!(passes(&ExchangeError::api(kind, None, "")), "{kind}");
        }
        for kind in [
            ExchangeErrorKind::InvalidResponse,
            ExchangeErrorKind::InvalidRequest,
            ExchangeErrorKind::Unauthorized,
            ExchangeErrorKind::UnknownSymbol,
            ExchangeErrorKind::Rejected,
            ExchangeErrorKind::Other,
        ] {
            assert!(!passes(&ExchangeError::api(kind, None, "")), "{kind}");
        }
    }
}
