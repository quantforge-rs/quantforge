//! The operator's requests to stop a run, as the run's caller counts them:
//! the command line counts each Ctrl-C and SIGTERM it hears, from before
//! the run's first request, and a test asks for one itself. The engines
//! check them, and so does a strategy's session while a callback waits:
//! one count, so that they agree on which request stopped the run.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;

/// How many times a run has been asked to stop, the same for every clone.
///
/// A run stops at its first check once they are asked: before the next
/// bar it would hand its strategy, before a poll's next request, and in
/// its sleep, which they cut short. What is under way is finished first:
/// a bar's decision, the order it sends and its record. A wait with no
/// bound of its own ends on one asked while it waits: the wait for a store
/// to take what a filled order left, and a strategy's callback in a
/// worker. One asked before such a wait began does not end it: a run
/// asked to stop while its order was on its way records the fill, then
/// stops.
#[derive(Clone)]
pub struct Interrupts(Arc<watch::Sender<u64>>);

impl Interrupts {
    /// Not asked yet.
    pub fn new() -> Self {
        Self(Arc::new(watch::Sender::new(0)))
    }

    /// Asks once more.
    pub fn interrupt(&self) {
        self.0.send_modify(|count| *count = count.saturating_add(1));
    }

    /// How many times they have been asked so far.
    pub fn count(&self) -> u64 {
        *self.0.borrow()
    }

    /// Whether they have been asked at all: a run that was stops at its
    /// next check.
    pub fn asked(&self) -> bool {
        self.count() > 0
    }

    /// Returns once they have been asked more than `seen` times: at once
    /// where they already have.
    pub async fn more_than(&self, seen: u64) {
        let mut counts = self.0.subscribe();
        // Taken and let go at once: the count is read under a lock.
        let waited = counts.wait_for(|count| *count > seen).await.map(drop);
        // The channel closes only with its sender, which `self` holds.
        if waited.is_err() {
            std::future::pending::<()>().await;
        }
    }

    /// Sleeps for `duration`, and says whether they were asked: a sleep
    /// they are asked in, or before, ends at once.
    pub async fn sleep(&self, duration: Duration) -> bool {
        tokio::select! {
            () = tokio::time::sleep(duration) => self.asked(),
            () = self.more_than(0) => true,
        }
    }
}

impl Default for Interrupts {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Interrupts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Interrupts")
            .field("count", &self.count())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How long a test waits for what should come at once.
    const PATIENCE: Duration = Duration::from_secs(30);

    #[test]
    fn every_clone_counts_the_same_interrupts() {
        let interrupts = Interrupts::new();
        let clone = interrupts.clone();
        assert!(!clone.asked());
        interrupts.interrupt();
        clone.interrupt();
        assert_eq!((interrupts.count(), clone.count()), (2, 2));
        assert!(interrupts.asked());
    }

    #[tokio::test]
    async fn a_sleep_asked_before_or_during_it_ends_at_once() {
        let interrupts = Interrupts::new();
        let asked = interrupts.clone();
        let sleeping = tokio::spawn(async move { asked.sleep(PATIENCE * 10).await });
        interrupts.interrupt();
        let woke = tokio::time::timeout(PATIENCE, sleeping).await;
        assert!(woke.expect("a sleep cut short").expect("the sleep"));
        // Asked before, the next sleep does not begin.
        let again = tokio::time::timeout(PATIENCE, interrupts.sleep(PATIENCE * 10)).await;
        assert!(again.expect("a sleep that does not begin"));
    }

    #[tokio::test]
    async fn a_sleep_nobody_asks_in_lasts_its_time() {
        let interrupts = Interrupts::new();
        assert!(!interrupts.sleep(Duration::from_millis(20)).await);
    }

    #[tokio::test]
    async fn a_wait_ends_only_on_an_interrupt_asked_beyond_those_it_saw() {
        let interrupts = Interrupts::new();
        interrupts.interrupt();
        let seen = interrupts.count();
        tokio::time::timeout(PATIENCE, interrupts.more_than(seen - 1))
            .await
            .expect("one more than seen before");
        let waiting = tokio::time::timeout(Duration::from_millis(50), interrupts.more_than(seen));
        assert!(waiting.await.is_err(), "ended on an interrupt it saw");
        let asked = interrupts.clone();
        let waiting = tokio::spawn(async move { asked.more_than(seen).await });
        interrupts.interrupt();
        tokio::time::timeout(PATIENCE, waiting)
            .await
            .expect("ended on the next one")
            .expect("the wait");
    }
}
