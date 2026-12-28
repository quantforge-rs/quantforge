//! The pause of a 429 that names none: what it limits is held back until the
//! window its headers arrived in ends. New orders are counted in two, and a
//! -1015 does not always say which it met. The counts tell then, as they
//! stood when those headers arrived.

use super::super::clock::Now;
use super::orders::Orders;
use super::window::until_next_ms;
use super::{Budget, MAX_WAIT_MS, MINUTE_MS, Scope, extend};
use crate::model::VenueAccountId;

/// What the counts of new orders say as an answer's headers arrive, by the
/// lengths of the windows. By default they say nothing.
#[derive(Clone, Copy, Debug, Default)]
pub(in super::super) struct Spent {
    /// The longest window that a count shows full.
    full_ms: Option<i64>,
    /// The longest one that the answer does not show a place left in.
    unclear_ms: Option<i64>,
}

impl Budget {
    /// What the counts say of the new orders of the account `accounts` name,
    /// once an answer that arrived at `now` and states `placed` is recorded.
    pub(in super::super) fn spent(
        &self,
        now: Now,
        accounts: &[VenueAccountId],
        placed: &[Option<u32>],
    ) -> Spent {
        let mut spent = Spent::default();
        for (index, window) in self.order_windows.iter().enumerate() {
            let length_ms = Some(window.length_ms);
            let is_full = |orders: &Orders| orders.reported(now, index) >= window.limit;
            if self.orders(accounts).any(is_full) {
                spent.full_ms = spent.full_ms.max(length_ms);
            }
            let stated = placed.get(index).copied().flatten();
            if stated.is_none_or(|stated| stated >= window.limit) {
                spent.unclear_ms = spent.unclear_ms.max(length_ms);
            }
        }
        spent
    }

    /// Records the pause of a 429 that names none, whose headers arrived at
    /// steady time `answered_ms`: it ends with the window they arrived in,
    /// and no later than [`MAX_WAIT_MS`] from then. For new orders that is
    /// the window whose limit Binance `named`, or a longer one that `spent`
    /// shows full. Where neither tells, an order that protects a position is
    /// held for the shortest window alone: Binance may refuse it again, but
    /// no guess holds it back for longer. Where Binance named none, an entry
    /// is held for the longest window that its answer does not show a place
    /// left in, or for the longest there is where it shows one in each.
    pub(in super::super) fn hold_spent(
        &mut self,
        now: Now,
        answered_ms: i64,
        scope: Scope,
        named: Option<u32>,
        spent: Spent,
        accounts: &[VenueAccountId],
    ) {
        let until_ms = |length_ms| end_ms(now, answered_ms, length_ms);
        if scope == Scope::All {
            return self.hold(until_ms(MINUTE_MS));
        }
        let windows = self.order_windows.iter();
        let lengths = windows.clone().map(|window| window.length_ms);
        let named = windows
            .filter(|window| named == Some(window.limit))
            .map(|window| window.length_ms)
            .max();
        if let Some(length_ms) = named.max(spent.full_ms).or(lengths.clone().min()) {
            self.hold_orders(accounts, until_ms(length_ms));
        }
        if let Some(length_ms) = named.or(spent.unclear_ms).or(lengths.max()) {
            for account in accounts {
                let entries = &mut self.orders_of(account).entries_held_until_ms;
                extend(entries, until_ms(length_ms));
            }
        }
    }
}

/// The end, by the steady clock, of the pause of a 429 that names none, whose
/// headers arrived at steady time `answered_ms`: the end of the window of
/// `length_ms` they arrived in, and no more than [`MAX_WAIT_MS`] from then.
pub(super) fn end_ms(now: Now, answered_ms: i64, length_ms: i64) -> i64 {
    let pause_ms = until_next_ms(length_ms, now.at(answered_ms)).min(MAX_WAIT_MS);
    answered_ms.saturating_add(pause_ms)
}
