//! What a live run and the follower of its account tell each other
//! ([`RunAccount`]). The run says which order it has on its way, and what
//! became of it. The follower ([`super::follow`]) says what the exchange's
//! stream reports of that order, and when the run is to be compared with
//! what the exchange holds before it acts on its position again
//! ([`super::reconcile`]). What the stream reports the account to hold is
//! the account log's alone: the run asks the exchange what it has free at
//! every exit, since a report may lag a lock or a withdrawal.
//!
//! An order on its way ([`OrderWatch`]) is the run's alone: its reports go
//! to the run, which settles the order by them, and the fills they carry
//! wait here until the run has recorded what the order left, or has failed
//! to. So do the fills found meanwhile by a read of the account's trades,
//! any of which may be the order's. Only then does the account log take
//! them, so that nothing is written of an executed order while its position
//! is still to be. What an order executed is then owed to the log until its
//! fills are in it, by the stream or by a read of the account's trades. A
//! read that lists less of it puts it off, once: it is owed from then on.
//!
//! Both sides run in one task, and the lock is let go before anything is
//! waited for.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use rust_decimal::Decimal;
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::{
    AccountTrade, ExchangeOrder, OrderUpdate, ReconciliationTrigger, TransitionSource, VenueOrderId,
};

/// A live run's account, as the follower keeps it for the run. Where
/// nothing follows it, no report comes: the run goes by its own requests.
#[derive(Default)]
pub(super) struct RunAccount {
    state: Mutex<State>,
    /// Told of each change either side waits for.
    changed: Notify,
}

#[derive(Default)]
struct State {
    /// Whether anything follows the account.
    followed: bool,
    /// Whether the stream's first connection is up, or has failed.
    tried: bool,
    /// Whether the run has begun, after it waited for that connection.
    begun: bool,
    /// What the run is to be compared with its exchange for, before it acts
    /// on its position again.
    due: Option<ReconciliationTrigger>,
    /// The client IDs of the orders whose requests the run has recorded since
    /// it started, and whether it sent each.
    asked: HashMap<String, bool>,
    /// The order on its way.
    watched: Option<Watched>,
    /// The fills met while an order was on its way, each with what brought
    /// it: the ones the stream reported of that order, and any a read found.
    /// And the ones the stream brought that the store did not take.
    held: Vec<(TransitionSource, AccountTrade)>,
    /// The executions the account log may lack fills of, oldest first.
    owed: Vec<Owed>,
}

struct Watched {
    client_order_id: String,
    /// What the stream reported of it, oldest first.
    reports: VecDeque<OrderUpdate>,
}

/// What an order executed, until the account log holds its fills.
struct Owed {
    order_id: VenueOrderId,
    /// How much it executed in all.
    executed: Decimal,
    /// How much each of its trades met since filled, by the trade's ID.
    met: BTreeMap<String, Decimal>,
    /// Since when: its execution, or the read that put it off.
    since: Instant,
    /// Whether a read of the account's trades listed less of it, and one
    /// more is what it waits for.
    put_off: bool,
}

impl Owed {
    fn is_paid(&self) -> bool {
        let met = self
            .met
            .values()
            .try_fold(Decimal::ZERO, |sum, qty| sum.checked_add(*qty));
        met.is_some_and(|met| met >= self.executed)
    }
}

/// The run's side.
impl RunAccount {
    /// Watches the order the run is about to send as `client_order_id`,
    /// until what this returns is dropped, once the run has recorded what
    /// the order left.
    pub(super) fn watch(&self, client_order_id: &str) -> OrderWatch<'_> {
        let mut state = self.state();
        state.asked.insert(client_order_id.to_string(), true);
        state.watched = Some(Watched {
            client_order_id: client_order_id.to_string(),
            reports: VecDeque::new(),
        });
        drop(state);
        OrderWatch {
            account: self,
            settled: None,
        }
    }

    /// Returns once the stream's first connection is up, or has failed.
    pub(super) async fn tried(&self) {
        self.until(|state| state.tried).await;
    }

    /// The run goes on from here, whether its stream is up or not.
    pub(super) fn begin(&self) {
        self.state().begun = true;
    }

    /// What the run is to be compared with its exchange for, once.
    pub(super) fn take_due(&self) -> Option<ReconciliationTrigger> {
        self.state().due.take()
    }

    /// Whether the run is to be compared with its exchange before it sends
    /// anything more.
    pub(super) fn is_due(&self) -> bool {
        self.state().due.is_some()
    }

    /// Whether the run recorded the request of `client_order_id` and did not
    /// send it ([`OrderWatch::kept_back`]).
    pub(super) fn has_kept_back(&self, client_order_id: &str) -> bool {
        self.state().asked.get(client_order_id) == Some(&false)
    }

    /// Returns once the account log owes nothing.
    pub(super) async fn paid(&self) {
        self.until(|state| state.held.is_empty() && state.owed.is_empty())
            .await;
    }
}

/// The follower's side.
impl RunAccount {
    /// Something follows the account from here on.
    pub(super) fn follow(&self) {
        self.state().followed = true;
    }

    /// The stream's first connection is up, and what it missed made up
    /// for, or it has failed: the run waits for it no more.
    pub(super) fn tried_once(&self) {
        self.state().tried = true;
        self.changed.notify_waiters();
    }

    /// The stream is up, and what it missed made up for: a run that went on
    /// without it is compared with its exchange. One that has not begun was,
    /// just before.
    pub(super) fn reconnected(&self) {
        let mut state = self.state();
        if state.begun {
            state.due = Some(ReconciliationTrigger::Reconnect);
        }
    }

    /// An order of the run's, sent as `client_order_id`, has executed. The
    /// run is compared with its exchange where it has not sent the order
    /// itself since it started, and so does not know of it.
    pub(super) fn executed(&self, client_order_id: &str) {
        let mut state = self.state();
        if state.asked.get(client_order_id) != Some(&true) && state.due.is_none() {
            state.due = Some(ReconciliationTrigger::Execution);
        }
    }

    /// Whether the order sent as `client_order_id` is on its way.
    pub(super) fn is_watched(&self, client_order_id: &str) -> bool {
        self.state().watches(client_order_id)
    }

    /// Hands `update` to the run where it is of the order on its way, and
    /// keeps the fill it carries until the run has recorded the order; or
    /// gives it back, where the follower is to take it.
    pub(super) fn hand_over(&self, update: OrderUpdate) -> Option<OrderUpdate> {
        let mut state = self.state();
        let id = update.order.client_order_id.as_deref();
        let ours = id.is_some_and(|id| state.watches(id));
        if !ours {
            return Some(update);
        }
        let fill = update.trade.clone();
        state
            .held
            .extend(fill.map(|trade| (TransitionSource::Stream, trade)));
        if let Some(watched) = &mut state.watched {
            watched.reports.push_back(update);
        }
        drop(state);
        self.changed.notify_waiters();
        None
    }

    /// Keeps `trade`, which a read of the account's trades found, until the
    /// run has recorded the order on its way, whose it may be; or gives it
    /// back, where none is.
    pub(super) fn hold(&self, trade: AccountTrade) -> Option<AccountTrade> {
        let mut state = self.state();
        if state.watched.is_none() {
            return Some(trade);
        }
        state.held.push((TransitionSource::Query, trade));
        None
    }

    /// The fills kept while an order was on its way, once the run has
    /// recorded it.
    pub(super) fn take_held(&self) -> Vec<(TransitionSource, AccountTrade)> {
        let mut state = self.state();
        if state.watched.is_some() {
            return Vec::new();
        }
        std::mem::take(&mut state.held)
    }

    /// Keeps `held`, again or for the first time, ahead of any kept since:
    /// the log did not take them.
    pub(super) fn keep_held(&self, held: Vec<(TransitionSource, AccountTrade)>) {
        let mut state = self.state();
        let since = std::mem::replace(&mut state.held, held);
        state.held.extend(since);
    }

    /// The log owes the fills of `order_id`, which executed `executed` in
    /// all.
    pub(super) fn owe(&self, order_id: VenueOrderId, executed: Decimal) {
        self.state().owe(order_id, executed);
        self.changed.notify_waiters();
    }

    /// The log holds `trade`, or need not.
    pub(super) fn met(&self, trade: &AccountTrade) {
        let mut state = self.state();
        for owed in &mut state.owed {
            if owed.order_id == trade.order_id {
                owed.met.insert(trade.trade_id.to_string(), trade.qty);
            }
        }
        state.owed.retain(|owed| !owed.is_paid());
        drop(state);
        self.changed.notify_waiters();
    }

    /// The orders the log owes fills of, and since when, the oldest first.
    pub(super) fn owed(&self) -> Vec<(VenueOrderId, Instant)> {
        let state = self.state();
        let owed = state.owed.iter();
        owed.map(|owed| (owed.order_id.clone(), owed.since))
            .collect()
    }

    /// A read of the account's trades listed less than the orders the log
    /// has owed since `before` executed. Each is put off once, and owed
    /// from now, after the ones that executed since, so that the trades are
    /// read for it again; the ones put off since `before` are forgotten
    /// instead. Names each, with whether it is forgotten.
    pub(super) fn put_off(&self, before: Instant) -> Vec<(VenueOrderId, bool)> {
        let mut state = self.state();
        let mut unlisted = Vec::new();
        state.owed.retain_mut(|owed| {
            if owed.since > before {
                return true;
            }
            let forgotten = owed.put_off;
            unlisted.push((owed.order_id.clone(), forgotten));
            (owed.put_off, owed.since) = (true, Instant::now());
            !forgotten
        });
        // Oldest first still: what reads the first and the last goes by it.
        state.owed.sort_by_key(|owed| owed.since);
        drop(state);
        self.changed.notify_waiters();
        unlisted
    }

    /// Returns at the next change either side makes.
    pub(super) async fn changed(&self) {
        self.changed.notified().await;
    }

    /// Returns once `holds`.
    async fn until(&self, holds: impl Fn(&State) -> bool) {
        loop {
            // Made before the state is read: a change after that wakes it.
            let changed = self.changed.notified();
            if holds(&self.state()) {
                return;
            }
            changed.await;
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    fn watches(&self, client_order_id: &str) -> bool {
        self.watched
            .as_ref()
            .is_some_and(|watched| watched.client_order_id == client_order_id)
    }

    fn owe(&mut self, order_id: VenueOrderId, executed: Decimal) {
        if !self.followed || executed <= Decimal::ZERO {
            return;
        }
        self.owed.retain(|owed| owed.order_id != order_id);
        self.owed.push(Owed {
            order_id,
            executed,
            met: BTreeMap::new(),
            since: Instant::now(),
            put_off: false,
        });
    }
}

/// An order from before its request until the run has recorded what it left,
/// or has failed to, which is when this is dropped.
pub(super) struct OrderWatch<'a> {
    account: &'a RunAccount,
    /// The exchange's ID for the order and how much it executed, once it is
    /// known to fill no more.
    settled: Option<(VenueOrderId, Decimal)>,
}

impl OrderWatch<'_> {
    /// The next report of the order the stream brings. Dropped before it
    /// answers, it loses none.
    pub(super) async fn report(&mut self) -> OrderUpdate {
        loop {
            let changed = self.account.changed.notified();
            if let Some(update) = self.next_report() {
                return update;
            }
            changed.await;
        }
    }

    /// The oldest report the stream has brought of the order that was not
    /// taken yet.
    pub(super) fn next_report(&mut self) -> Option<OrderUpdate> {
        self.account.state().watched.as_mut()?.reports.pop_front()
    }

    /// The order can fill no more, as `order` has it.
    pub(super) fn settled(&mut self, order: &ExchangeOrder) {
        self.settled = order.order_id.clone().zip(order.executed_qty);
    }

    /// The order was not sent after its request was recorded.
    pub(super) fn kept_back(self) {
        let mut state = self.account.state();
        if let Some(watched) = state.watched.take() {
            state.asked.insert(watched.client_order_id, false);
        }
        drop(state);
    }
}

impl Drop for OrderWatch<'_> {
    fn drop(&mut self) {
        let mut state = self.account.state();
        state.watched = None;
        if let Some((order_id, executed)) = self.settled.take() {
            state.owe(order_id, executed);
        }
        drop(state);
        self.account.changed.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::time::advance;

    fn order(id: &str) -> VenueOrderId {
        VenueOrderId::new(id).expect("an order id")
    }

    // An order the run sent is its own to record. One whose request it
    // recorded and kept back is not, should one under its ID execute all the
    // same: somebody else sent that.
    #[test]
    fn an_order_kept_back_is_not_the_runs_own_until_it_is_sent() {
        let account = RunAccount::default();
        drop(account.watch("sent"));
        account.watch("kept").kept_back();
        for (id, kept_back) in [("sent", false), ("kept", true), ("another's", false)] {
            assert_eq!(account.has_kept_back(id), kept_back, "{id}");
        }
        assert!(!account.is_watched("kept"));
        account.executed("sent");
        assert_eq!(account.take_due(), None);
        let execution = Some(ReconciliationTrigger::Execution);
        account.executed("kept");
        assert_eq!(account.take_due(), execution);
        account.executed("another's");
        assert_eq!(account.take_due(), execution);

        drop(account.watch("kept"));
        assert!(!account.has_kept_back("kept"));
        account.executed("kept");
        assert_eq!(account.take_due(), None);
    }

    // One order executed 4 s before a read that listed nothing of it, and
    // another 1 s before it, of which that read was not expected to list
    // anything yet. The first is owed from the read on, and so after the
    // second, whose trades are due first.
    #[tokio::test(start_paused = true)]
    async fn an_order_put_off_is_owed_after_the_ones_that_executed_since() {
        let account = RunAccount::default();
        account.follow();
        let start = Instant::now();
        account.owe(order("1"), Decimal::ONE);
        advance(Duration::from_secs(3)).await;
        account.owe(order("2"), Decimal::ONE);
        advance(Duration::from_secs(1)).await;

        let read = Instant::now();
        let unlisted = account.put_off(read - Duration::from_secs(2));
        assert_eq!(unlisted, [(order("1"), false)]);
        assert_eq!(
            account.owed(),
            [
                (order("2"), start + Duration::from_secs(3)),
                (order("1"), read),
            ]
        );
    }
}
