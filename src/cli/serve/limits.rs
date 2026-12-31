//! `serve run`'s limits on what its callers ask of it: how many jobs wait
//! to run, how many submissions and how many history requests it takes in
//! a minute, and how many markets one session of its stream follows. Each
//! is the server's, counted over every caller it answers, and a request
//! past one is refused with the limit's name and its value here.

use clap::Args;
use quantforge::server::{self, HistoryLimits, JobLimits, LiveLimits, LogLimits};

/// Help section for the limits on what callers ask.
const HEADING: &str = "Request limits";

/// `--max-queued-jobs`, `--max-submissions-per-min`,
/// `--max-history-requests-per-min` and `--max-subscriptions`.
#[derive(Args, Debug)]
pub(crate) struct LimitArgs {
    /// Most backtest jobs that wait to run at once; a submission that finds as many waiting is refused
    #[arg(
        long,
        env = "QF_MAX_QUEUED_JOBS",
        help_heading = HEADING,
        value_name = "COUNT",
        default_value_t = server::DEFAULT_MAX_QUEUED_JOBS,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    max_queued_jobs: u64,

    /// Most backtest submissions and reruns taken in a minute; one more is refused with the seconds to wait
    #[arg(
        long,
        env = "QF_MAX_SUBMISSIONS_PER_MIN",
        help_heading = HEADING,
        value_name = "COUNT",
        default_value_t = server::DEFAULT_MAX_SUBMISSIONS_PER_MIN,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    max_submissions_per_min: u64,

    /// Most requests for markets, candles and segments answered in a minute; one more is refused with the seconds to wait
    #[arg(
        long,
        env = "QF_MAX_HISTORY_REQUESTS_PER_MIN",
        help_heading = HEADING,
        value_name = "COUNT",
        default_value_t = server::DEFAULT_MAX_HISTORY_REQUESTS_PER_MIN,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    max_history_requests_per_min: u64,

    /// Most markets one /stream session follows at once; a subscribe beyond it is refused
    #[arg(
        long,
        env = "QF_MAX_SUBSCRIPTIONS",
        help_heading = HEADING,
        value_name = "COUNT",
        default_value_t = server::DEFAULT_MAX_SUBSCRIPTIONS,
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    max_subscriptions: u32,
}

impl LimitArgs {
    /// The history routes' limits: ranges of `max_span_bars` at most.
    pub(crate) fn history(&self, max_span_bars: u64) -> HistoryLimits {
        HistoryLimits {
            max_span_bars,
            max_requests_per_min: self.max_history_requests_per_min,
            ..HistoryLimits::default()
        }
    }

    /// The job routes' limits: `concurrency` jobs at once, each on a range
    /// of `max_span_bars` at most.
    pub(crate) fn jobs(&self, concurrency: usize, max_span_bars: u64) -> JobLimits {
        JobLimits {
            concurrency,
            max_span_bars,
            log: LogLimits::default(),
            max_queued: self.max_queued_jobs,
            max_submissions_per_min: self.max_submissions_per_min,
        }
    }

    /// A session's limits.
    pub(crate) fn live(&self) -> LiveLimits {
        LiveLimits {
            max_subscriptions: self.max_subscriptions,
            ..LiveLimits::default()
        }
    }
}
