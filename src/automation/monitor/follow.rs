//! The loop a host runs: the stream followed, a pass whenever something
//! is asked for, and the whole account on a timer.

use std::future::Future;
use std::time::Duration;

use tokio::time::{Instant, sleep_until};
use tracing::{debug, warn};

use super::Monitor;
use crate::model::futures::PrivateEvent;
use crate::ports::ExchangeError;

/// How often a monitor reads its whole account back with nothing asking
/// for it: what finds an event that never came.
pub const READ_EVERY: Duration = Duration::from_secs(60);

/// How long a monitor waits before it reads again what it could not
/// read, so that a venue that is down is not asked in a loop.
pub const RETRY_AFTER: Duration = Duration::from_secs(5);

impl Monitor<'_> {
    /// Asks for the whole account to be read by the next pass.
    pub fn ask_account(&self) {
        self.state().due.account = true;
    }

    fn is_due(&self) -> bool {
        self.state().due.is_any()
    }

    fn heard(&self, came: &Result<PrivateEvent, ExchangeError>) {
        if let Err(error) = came {
            warn!(
                profile = %self.identity.id(),
                error_kind = %error.kind(),
                %error,
                "the account's stream could not be read, and is tried again"
            );
        }
    }

    /// Follows the account until `stop` resolves, a pass in progress
    /// left where it is: it takes each event of the stream as it comes,
    /// a reading under way or not, runs a pass whenever something is
    /// asked for, and asks for the whole account when it starts without a
    /// stream and then at least every [`READ_EVERY`], or as often as
    /// [`Monitor::reading_every`] said. What a pass could not read is read
    /// again no sooner than [`RETRY_AFTER`] later.
    pub async fn follow(&self, stop: impl Future<Output = ()>) {
        tokio::pin!(stop);
        // The stream is given a moment to come up, which asks for the
        // account by itself; without it, the account is read all the same.
        let mut whole_at = Instant::now() + RETRY_AFTER.min(self.every);
        let mut not_before = Instant::now();
        loop {
            let now = Instant::now();
            if now >= whole_at {
                self.ask_account();
                whole_at = now + self.every;
            }
            if self.is_due() && now >= not_before {
                let pass = {
                    let reading = self.reconcile();
                    tokio::pin!(reading);
                    loop {
                        tokio::select! {
                            biased;
                            () = &mut stop => return,
                            came = self.listen() => self.heard(&came),
                            pass = &mut reading => break pass,
                        }
                    }
                };
                let profile = self.identity.id();
                debug!(
                    %profile,
                    whole = pass.whole,
                    read = pass.read.len(),
                    settled = pass.settled.len(),
                    unread = pass.unread.len(),
                    "a pass over the account"
                );
                for (what, why) in &pass.unread {
                    warn!(%profile, what, why, "the monitor could not read, and reads again");
                }
                if pass.whole {
                    whole_at = Instant::now() + self.every;
                }
                if !pass.unread.is_empty() {
                    not_before = Instant::now() + RETRY_AFTER;
                }
                continue;
            }
            let wake = if self.is_due() {
                not_before.min(whole_at)
            } else {
                whole_at
            };
            tokio::select! {
                biased;
                () = &mut stop => return,
                came = self.listen() => self.heard(&came),
                () = sleep_until(wake) => {}
            }
        }
    }
}
