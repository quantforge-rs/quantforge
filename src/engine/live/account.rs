//! What a live run and the follower of its account tell each other
//! ([`RunAccount`]). The run says which order it has on its way, and what
//! became of it. The follower ([`super::follow`]) says what the exchange's
//! stream reports of that order, and what the account holds, for as long as
//! the stream keeps that up to date.
//!
//! An order on its way ([`OrderWatch`]) is the run's alone: its reports go
//! to the run, which settles the order by them, and the fills they carry
//! wait here until the run has recorded what the order left, or has failed
//! to. So do the fills found meanwhile by a read of the account's trades,
//! any of which may be the order's. Only then does the account log take
//! them, so that nothing is written of an executed order while its position
//! is still to be. What an order executed is then owed to the log until its
//! fills are in it, by the stream or by a read of the account's trades.
//!
//! Both sides run in one task, and the lock is let go before anything is
//! waited for.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use rust_decimal::Decimal;
use tokio::sync::Notify;
use tokio::time::Instant;

use crate::{
    AccountTrade, AssetBalance, ExchangeOrder, OrderUpdate, TransitionSource, VenueOrderId,
};

/// A live run's account, as the follower keeps it for the run. Where
/// nothing follows it, no report comes and no balance is known: the run
/// goes by its own requests.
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
    /// The order on its way.
    watched: Option<Watched>,
    /// The fills met while an order was on its way, each with what brought
    /// it: the ones the stream reported of that order, and any a read found.
    held: Vec<(TransitionSource, AccountTrade)>,
    /// The executions the account log may lack fills of, oldest first.
    owed: Vec<Owed>,
    /// The balances of the run's assets, for as long as the stream keeps
    /// them up to date.
    balances: Option<Vec<AssetBalance>>,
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
    since: Instant,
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
        self.state().watched = Some(Watched {
            client_order_id: client_order_id.to_string(),
            reports: VecDeque::new(),
        });
        OrderWatch {
            account: self,
            settled: None,
        }
    }

    /// How much of `asset` the account has free, where the stream keeps it
    /// up to date.
    pub(super) fn free(&self, asset: &str) -> Option<Decimal> {
        let state = self.state();
        let balances = state.balances.as_ref()?;
        balances
            .iter()
            .find(|balance| balance.asset.eq_ignore_ascii_case(asset))
            .map(|balance| balance.free)
    }

    /// Returns once the stream's first connection is up, or has failed.
    pub(super) async fn tried(&self) {
        self.until(|state| state.tried).await;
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

    /// The stream is up, and what it missed made up for. What the account
    /// holds comes once the stream has brought what it had
    /// ([`Self::holds`]).
    pub(super) fn live(&self) {
        self.state().tried = true;
        self.changed.notify_waiters();
    }

    /// The account holds `balances` of the run's assets, and the stream
    /// keeps them so.
    pub(super) fn holds(&self, balances: Vec<AssetBalance>) {
        self.state().balances = Some(balances);
    }

    /// What the stream brings next may be older than what the account holds
    /// by now: the balances are not to be gone by.
    pub(super) fn unsure(&self) {
        self.state().balances = None;
    }

    /// The stream is down: nothing keeps the balances up to date.
    pub(super) fn lost(&self) {
        let mut state = self.state();
        state.tried = true;
        state.balances = None;
        drop(state);
        self.changed.notify_waiters();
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
        let ours = update
            .order
            .client_order_id
            .as_deref()
            .is_some_and(|id| state.watches(id));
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

    /// Keeps `held` again, ahead of any kept since: the log did not take
    /// them.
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

    /// Forgets what the log has owed since `before`, and names those
    /// orders: a read of the account's trades listed no more of them.
    pub(super) fn forgive(&self, before: Instant) -> Vec<VenueOrderId> {
        let mut state = self.state();
        let (old, owed) = std::mem::take(&mut state.owed)
            .into_iter()
            .partition(|owed: &Owed| owed.since <= before);
        state.owed = owed;
        drop(state);
        self.changed.notify_waiters();
        old.into_iter().map(|owed| owed.order_id).collect()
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
