//! Binance's limits on what this process may send, as its answers report
//! them: the request weight the current minute has used, the new orders an
//! account has placed, the pause a 429 asks for, and the ban a 418
//! announces. The transport asks [`Budget::gate`] before every send, at a
//! [`Now`]: pauses and bans are kept by the steady clock, so that neither a
//! reading of the exchange's clock nor a change to the local one moves them,
//! and what is counted by the exchange's clock, whose [`Window`]s Binance
//! counts in.
//!
//! A read waits for the next minute once the minute has used its lane's
//! share of the product's weight ([`Turn::weight_share`]), so that orders
//! and cancels, which never wait for the weight, keep the rest. A 429 holds
//! back what it limits: every request when the IP's weight is spent, new
//! orders alone when the account placed too many (-1015), and every request
//! while its body, which says which it is, is on its way. A 418 refuses
//! every request until the ban ends. Nothing waits longer than
//! [`MAX_WAIT_MS`]: a longer pause fails at once. A futures order or cancel
//! waits for nothing: a pause refuses it.
//!
//! Binance counts the weight and bans per IP, and orders per account, so an
//! account's orders, and a pause of them, are kept under every ID the
//! transport knows the account by, which it hands the gate: the fingerprint
//! of the API key that signs, and the venue's own ID once it is confirmed.
//! An entry is refused once either order window has [`ENTRY_SHARE_PERCENT`]
//! of its limit, so that an order that protects a position still has room;
//! that one is refused by Binance alone.

use std::collections::HashMap;

use crate::ExchangeError;
use crate::model::VenueAccountId;

use self::refusals::{banned, held_back, kept_for_protection, never_held};
use self::window::{Window, left_ms, until_next_ms};
use super::answer::Limit;
use super::clock::Now;
use super::request::{OrderWindow, Turn};
use super::{Effect, Product};

mod refusals;
mod window;

/// The share of an order window that entries may see placed before one is
/// refused, in percent.
pub(in crate::exchange::binance) const ENTRY_SHARE_PERCENT: u64 = 80;

/// The longest pause a request waits out; a longer one fails at once.
pub(super) const MAX_WAIT_MS: i64 = 60_000;

/// How long a 418 bans when Binance's answer says neither in a header nor
/// in its message: the shortest ban Binance documents.
pub(super) const DEFAULT_BAN_MS: i64 = 120_000;

const MINUTE_MS: i64 = 60_000;

#[derive(Debug)]
pub(super) struct Budget {
    weight_per_minute: u32,
    /// The request weight of the current minute.
    used: Window,
    /// The end of a 429's pause for every request, by the steady clock.
    held_until_ms: Option<i64>,
    /// The end of a 418's ban, by the steady clock.
    banned_until_ms: Option<i64>,
    /// The ends of the pauses and bans that answers announce whose bodies
    /// are on their way, by the steady clock.
    announced: Vec<i64>,
    /// The windows new orders are counted in: none for Spot.
    order_windows: &'static [OrderWindow],
    /// Each account's new orders, under every ID it is known by.
    accounts: HashMap<VenueAccountId, Orders>,
}

/// An account's new orders.
#[derive(Debug)]
struct Orders {
    /// The end of a -1015's pause of them, by the steady clock.
    held_until_ms: Option<i64>,
    /// The end of its pause of entries, which is later where nothing says
    /// which window is spent.
    entries_held_until_ms: Option<i64>,
    /// How many were placed, in each of the product's windows.
    placed: Vec<Window>,
}

/// What a 429 holds back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scope {
    /// Every request: the IP spent its request weight.
    All,
    /// New orders alone: the account placed too many (-1015).
    Orders,
}

/// The budget's answer to a send.
#[derive(Debug)]
pub(super) enum Gate {
    Go,
    Wait {
        ms: u64,
        cause: Cause,
    },
    /// An answer announces a pause or a ban, and its body, which says whether
    /// that holds this send back, is on its way: wait for it, `ms` at most.
    AwaitBody {
        ms: u64,
    },
    Refuse(ExchangeError),
}

/// Why a send waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cause {
    /// A 429 calls for a pause.
    Held,
    /// The minute used `used` of its `limit` request weight, `share`
    /// percent of it or more.
    Spent { used: u32, limit: u32, share: u64 },
}

impl Budget {
    pub(super) fn of(product: &Product) -> Self {
        Self {
            weight_per_minute: product.weight_per_minute,
            used: Window::new(MINUTE_MS),
            held_until_ms: None,
            banned_until_ms: None,
            announced: Vec::new(),
            order_windows: product
                .futures
                .as_ref()
                .map_or(&[], |rules| rules.order_windows),
            accounts: HashMap::new(),
        }
    }

    /// Records the weight Binance reported as used in an answer that
    /// arrived at steady time `answered_ms`.
    pub(super) fn record_used(&mut self, now: Now, answered_ms: i64, weight: u32) {
        self.used.record(now, answered_ms, weight);
    }

    /// Records how many new orders Binance reported of the account
    /// `accounts` name, in each window whose header an answer that arrived
    /// at steady time `answered_ms` carried.
    pub(super) fn record_placed(
        &mut self,
        now: Now,
        answered_ms: i64,
        accounts: &[VenueAccountId],
        placed: &[Option<u32>],
    ) {
        if placed.iter().all(Option::is_none) {
            return;
        }
        for account in accounts {
            for (window, placed) in self.orders_of(account).placed.iter_mut().zip(placed) {
                if let Some(placed) = placed {
                    window.record(now, answered_ms, *placed);
                }
            }
        }
    }

    /// Holds back every request while the body of an answer that announces
    /// `limit` is on its way, since its headers do not say whether a 429 is
    /// of new orders alone. Returns the end they give, by the steady clock,
    /// which [`Self::settle`] is told once the body has come, or once nobody
    /// waits for it.
    pub(super) fn announce(&mut self, now: Now, limit: Limit) -> i64 {
        let until_ms = match limit {
            Limit::Hold { until_ms, .. } | Limit::Ban { until_ms } => until_ms,
            Limit::Unstated { answered_ms, .. } => unstated_end_ms(now, answered_ms, MINUTE_MS),
        };
        self.announced.push(until_ms);
        until_ms
    }

    /// Takes back one of the pauses that [`Self::announce`] dated to
    /// `until_ms`: what its answer limits, if anything, is recorded.
    pub(super) fn settle(&mut self, until_ms: i64) {
        if let Some(index) = self.announced.iter().position(|end| *end == until_ms) {
            self.announced.swap_remove(index);
        }
    }

    /// Records a 429's pause of every request, until steady time
    /// `until_ms`.
    pub(super) fn hold(&mut self, until_ms: i64) {
        extend(&mut self.held_until_ms, until_ms);
    }

    /// Records a -1015's pause of the new orders of the account `accounts`
    /// name, until steady time `until_ms`.
    pub(super) fn hold_orders(&mut self, accounts: &[VenueAccountId], until_ms: i64) {
        for account in accounts {
            extend(&mut self.orders_of(account).held_until_ms, until_ms);
        }
    }

    /// Records the pause of a 429 that names none, whose headers arrived at
    /// steady time `answered_ms`: what `scope` limits is held back until the
    /// window they found spent ends, and no longer than [`MAX_WAIT_MS`] from
    /// then. For new orders that is the longest window whose limit Binance
    /// `named`, or whose count shows no place left. Where neither tells which
    /// it was, an entry is held until the longest window ends, and an order
    /// that protects a position only until the shortest does: Binance may
    /// refuse that one again, but no guess holds it back for longer.
    pub(super) fn hold_spent(
        &mut self,
        now: Now,
        answered_ms: i64,
        scope: Scope,
        named: Option<u32>,
        accounts: &[VenueAccountId],
    ) {
        let until_ms = |length_ms| unstated_end_ms(now, answered_ms, length_ms);
        if scope == Scope::All {
            return self.hold(until_ms(MINUTE_MS));
        }
        let answered = now.at(answered_ms);
        let lengths = self.order_windows.iter().map(|window| window.length_ms);
        let spent = self
            .order_windows
            .iter()
            .enumerate()
            .filter(|(index, window)| {
                named == Some(window.limit)
                    || self.placed(answered, accounts, *index) >= window.limit
            })
            .map(|(_, window)| window.length_ms)
            .max();
        let (shortest, longest) = (lengths.clone().min(), lengths.max());
        if let Some(length_ms) = spent.or(shortest) {
            self.hold_orders(accounts, until_ms(length_ms));
        }
        if let Some(length_ms) = spent.or(longest) {
            for account in accounts {
                let entries = &mut self.orders_of(account).entries_held_until_ms;
                extend(entries, until_ms(length_ms));
            }
        }
    }

    /// Records a 418's ban, until steady time `until_ms`.
    pub(super) fn ban(&mut self, until_ms: i64) {
        extend(&mut self.banned_until_ms, until_ms);
    }

    /// Whether a request of `turn`, signed for the account `accounts` name,
    /// may go at `now`. A refusal dates the end of what refuses by the
    /// exchange's clock.
    pub(super) fn gate(&self, now: Now, turn: Turn, accounts: &[VenueAccountId]) -> Gate {
        let steady_ms = now.steady_ms;
        if let Some(until_ms) = self.banned_until_ms.filter(|until| steady_ms < *until) {
            return Gate::Refuse(banned(now.on_exchange(until_ms)));
        }
        let orders_held = accounts
            .iter()
            .filter(|_| turn.effect == Effect::Order)
            .filter_map(|account| self.accounts.get(account))
            .flat_map(|orders| {
                let entries = orders.entries_held_until_ms.filter(|_| turn.is_entry());
                orders.held_until_ms.into_iter().chain(entries)
            });
        let held = self.held_until_ms.into_iter().chain(orders_held).max();
        if let Some(until_ms) = held.filter(|until| steady_ms < *until) {
            let wait_ms = until_ms.saturating_sub(steady_ms);
            if !turn.may_wait() {
                return Gate::Refuse(never_held(now.on_exchange(until_ms)));
            }
            if wait_ms > MAX_WAIT_MS {
                return Gate::Refuse(held_back(now.on_exchange(until_ms)));
            }
            return Gate::Wait {
                ms: millis(wait_ms),
                cause: Cause::Held,
            };
        }
        let announced = self.announced.iter().copied().max();
        if let Some(until_ms) = announced.filter(|until| steady_ms < *until) {
            if !turn.may_wait() {
                return Gate::Refuse(never_held(now.on_exchange(until_ms)));
            }
            return Gate::AwaitBody {
                ms: millis(until_ms.saturating_sub(steady_ms).min(MAX_WAIT_MS)),
            };
        }
        if turn.is_entry()
            && let Some(refusal) = self.no_room_for_an_entry(now, accounts)
        {
            return Gate::Refuse(refusal);
        }
        if let Some(share) = turn.weight_share() {
            let used = self.used.count(now);
            if reaches(used, share, self.weight_per_minute) {
                return Gate::Wait {
                    ms: millis(until_next_ms(MINUTE_MS, now)),
                    cause: Cause::Spent {
                        used,
                        limit: self.weight_per_minute,
                        share,
                    },
                };
            }
        }
        Gate::Go
    }

    /// Counts a new order of a futures product as it is about to go, if the
    /// gate still lets it: `false`, and nothing counted, where another took
    /// the last place meanwhile. An order is counted before its answer can
    /// report it, so that several sent at once see each other.
    pub(super) fn count_order(
        &mut self,
        now: Now,
        turn: Turn,
        accounts: &[VenueAccountId],
    ) -> bool {
        if !matches!(self.gate(now, turn, accounts), Gate::Go) {
            return false;
        }
        for account in accounts {
            for window in &mut self.orders_of(account).placed {
                window.add(now);
            }
        }
        true
    }

    /// The refusal of an entry, where the account's orders leave none of
    /// the places entries may take: it names the window that ends last.
    fn no_room_for_an_entry(&self, now: Now, accounts: &[VenueAccountId]) -> Option<ExchangeError> {
        self.order_windows
            .iter()
            .enumerate()
            .map(|(index, window)| (window, self.placed(now, accounts, index)))
            .filter(|(window, placed)| reaches(*placed, ENTRY_SHARE_PERCENT, window.limit))
            .map(|(window, placed)| (left_ms(window.length_ms, now), window, placed))
            .max_by_key(|(left_ms, _, _)| *left_ms)
            .map(|(left_ms, window, placed)| {
                kept_for_protection(window, placed, now.exchange_ms.saturating_add(left_ms))
            })
    }

    /// The new orders placed in the current one of the windows at `index`,
    /// by the account `accounts` name.
    fn placed(&self, now: Now, accounts: &[VenueAccountId], index: usize) -> u32 {
        accounts
            .iter()
            .filter_map(|account| self.accounts.get(account)?.placed.get(index))
            .map(|window| window.count(now))
            .max()
            .unwrap_or(0)
    }

    fn orders_of(&mut self, account: &VenueAccountId) -> &mut Orders {
        let windows = self.order_windows;
        self.accounts
            .entry(account.clone())
            .or_insert_with(|| Orders {
                held_until_ms: None,
                entries_held_until_ms: None,
                placed: windows
                    .iter()
                    .map(|window| Window::new(window.length_ms))
                    .collect(),
            })
    }
}

/// Whether `count` is `share` percent of `limit` or more.
fn reaches(count: u32, share: u64, limit: u32) -> bool {
    u64::from(count) * 100 >= u64::from(limit) * share
}

/// The end, by the steady clock, of the pause of a 429 that names none, whose
/// headers arrived at steady time `answered_ms`: the end of the window of
/// `length_ms` they arrived in, and no more than [`MAX_WAIT_MS`] from then.
fn unstated_end_ms(now: Now, answered_ms: i64, length_ms: i64) -> i64 {
    let pause_ms = until_next_ms(length_ms, now.at(answered_ms)).min(MAX_WAIT_MS);
    answered_ms.saturating_add(pause_ms)
}

/// Moves the end of a pause or a ban to `until_ms` where that is later: a
/// shorter one never shortens a longer one.
fn extend(end: &mut Option<i64>, until_ms: i64) {
    *end = Some(end.map_or(until_ms, |end| end.max(until_ms)));
}

fn millis(ms: i64) -> u64 {
    u64::try_from(ms).unwrap_or(0)
}

#[cfg(test)]
mod tests;
