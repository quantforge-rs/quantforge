//! What stays open until an answer comes: a futures order on its way, which
//! counts beside what other answers report until its own does, and the pause
//! or the ban that an answer's headers announce, which holds back every
//! request until its body says what it limits. Each is settled as it is
//! dropped, so that a caller who gives a request up leaves neither open.

use super::Transport;
use super::answer::Limit;
use super::budget::{Budget, Spent};
use super::clock::Now;
use super::request::Turn;

/// A futures order that counts as on its way, until its answer comes or
/// nobody waits for it.
pub(super) struct OnItsWay<'a> {
    transport: &'a Transport,
    answered: bool,
}

impl OnItsWay<'_> {
    /// Takes the order off its way: the headers of its answer arrived at
    /// `now`, and state `placed`.
    pub(super) fn land(mut self, budget: &mut Budget, now: Now, placed: &[Option<u32>]) {
        self.answered = true;
        budget.land_order(now, &self.transport.accounts, placed);
    }
}

impl Drop for OnItsWay<'_> {
    fn drop(&mut self) {
        if !self.answered {
            let accounts = &self.transport.accounts;
            self.transport
                .with_budget(|budget, now| budget.land_order(now, accounts, &[]));
        }
    }
}

/// The pause or the ban that an answer announces while its body is on its
/// way, kept as this is dropped: once the body has said which it is, or
/// before, where the request's caller gives it up. Until then the budget
/// holds back every request, as far as `held_until_ms`, and what waits for
/// the body goes on from here.
pub(super) struct Announced<'a> {
    pub(super) transport: &'a Transport,
    pub(super) limit: Option<Limit>,
    pub(super) held_until_ms: Option<i64>,
    /// What the counts said as the headers came: by the time the body does,
    /// they may be of the next window.
    pub(super) spent: Spent,
}

impl Drop for Announced<'_> {
    fn drop(&mut self) {
        self.transport.keep_limit(self.limit, self.spent);
        if let Some(until_ms) = self.held_until_ms {
            self.transport
                .with_budget(|budget, _| budget.settle(until_ms));
            self.transport.quota.settled.notify_waiters();
        }
    }
}

impl Transport {
    /// Counts a futures order of `turn` as it is about to go: `None` where
    /// another took the last place, or met a pause, since its turn came.
    pub(super) fn count_order(&self, turn: Turn) -> Option<OnItsWay<'_>> {
        self.with_budget(|budget, now| budget.count_order(now, turn, &self.accounts))
            .then(|| OnItsWay {
                transport: self,
                answered: false,
            })
    }
}
