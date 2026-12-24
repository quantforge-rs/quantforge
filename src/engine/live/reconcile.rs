//! A live run's journal compared with what its exchange holds (QUA-364):
//! as the run starts, and again once it may have missed something, always
//! before its strategy is asked anything more. What can mean one thing only
//! is mended; anything else halts the run, with what an operator can do
//! about it. `docs/reconciliation.md` is the policy.
//!
//! - **The orders** ([`orders`]). Each order the order journal has as open
//!   is asked for, the run's own until it has had the time an order may take
//!   to reach the books, and what became of it is recorded. An order open at
//!   the exchange that the journal does not hold halts the run.
//! - **The position** ([`position`]). The orders the run sent ([`sent`]) say
//!   what it holds. A position that lacks what one of them executed takes
//!   it, booked as an order the run has just sent is ([`super::book`]); one
//!   they do not add up to halts the run. A sell that is off the position
//!   and has no closed trade is told of.
//! - **The holdings** ([`holdings`]). An account that holds less than the
//!   run's position, by more than dust, halts the run, and so does a sell
//!   made since the run's entry that the journal does not hold: it may have
//!   sold what the run holds.
//!
//! [`Reconciler::inspect`] says where the two differ and changes nothing;
//! [`heal`] does for a run what that comes to. Neither sends or cancels an
//! order. Both know the exchange and the store by their ports alone, so the
//! same exchange and the same journal come to the same, whichever backend
//! holds it.

mod heal;
mod holdings;
mod orders;
mod position;
mod sent;

use std::fmt;

use self::orders::Pending;
use self::position::Judged;
use self::sent::{Own, Record};
use crate::EngineError;
use crate::{
    AccountTrade, AssetBalance, BotRunState, Drift, ExchangeOrder, MarketId, OrderScope,
    OrderTransition, RunIdentity, RunJournalStore, Side, SignedConnectors, StorageError,
    SymbolRules, TimestampMs, now_utc_ms,
};

/// How many of a run's newest order events and closed trades it is compared
/// by, at the least ([`Reconciler::record`]).
pub(super) const NEWEST: usize = 1_000;

/// How much older than what a run's position rests on an order's row may be
/// and count as made since: an exchange dates the one, and this machine the
/// other.
const CLOCKS_APART_MS: TimestampMs = 24 * 60 * 60 * 1_000;

/// Compares a live run's journal with what its exchange holds.
#[derive(Clone, Copy)]
pub struct Reconciler<'a> {
    venue: SignedConnectors<'a>,
    journal: &'a dyn RunJournalStore,
}

impl fmt::Debug for Reconciler<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reconciler").finish_non_exhaustive()
    }
}

/// What was read of an account, for a comparison to go by.
#[derive(Clone, Copy, Debug)]
pub struct AccountView<'v> {
    /// Every order open on the run's market.
    pub open_orders: &'v [ExchangeOrder],
    pub balances: &'v [AssetBalance],
    /// The account's latest trades on the run's market, in any order:
    /// [`Reconciler::TRADES`] of them, where the run holds a position.
    pub trades: &'v [AccountTrade],
}

/// The run that is compared, with where its orders were sent and the rules
/// of its market.
#[derive(Clone, Copy)]
struct Compared<'r> {
    state: &'r BotRunState,
    scope: &'r OrderScope,
    rules: &'r SymbolRules,
}

/// What a comparison found.
#[derive(Default)]
struct Found {
    drifts: Vec<Drift>,
    /// What the run's position takes, where it lacks something that can mean
    /// one thing only.
    mend: Option<Judged>,
    /// The entry of what the run holds, with its fills, where the run's
    /// record lacks those: whatever else is found, they are to be kept while
    /// they can be read.
    newly_read: Option<ExchangeOrder>,
    /// The orders of which nothing is left to record: the one the position
    /// takes, and those the journal is to have as open still.
    settled: Vec<Own>,
    /// Whether the run halts for an amount: one read again a moment later
    /// may be another, since an exchange may list a fill, or the balance it
    /// left, a moment after it reports the order.
    unsure: bool,
}

impl<'a> Reconciler<'a> {
    /// How many of the account's latest trades a run that holds a position
    /// is compared by: the most one request returns.
    pub const TRADES: usize = 1_000;

    pub fn new(venue: SignedConnectors<'a>, journal: &'a dyn RunJournalStore) -> Self {
        Self { venue, journal }
    }

    /// Where the journal of `run`, a live run recorded under `identity`, and
    /// its exchange differ, going by `seen`: what a start of the run now
    /// would come to. It asks the exchange for each order the journal has as
    /// open, and for no more than that and the few sells it cannot place; it
    /// writes nothing, and waits for nothing, so an order sent moments ago,
    /// which may still be on its way, is passed over.
    pub async fn inspect(
        &self,
        run: &BotRunState,
        identity: &RunIdentity,
        rules: &SymbolRules,
        seen: AccountView<'_>,
    ) -> Result<Vec<Drift>, EngineError> {
        let scope = scope_of(&run.market, identity);
        let compared = Compared {
            state: run,
            scope: &scope,
            rules,
        };
        let mut drifts = self.unknown_orders(&scope, seen.open_orders)?;
        let pending = self.pending(&scope, &run.run_id, seen.open_orders).await?;
        let found = self.compare(compared, &pending, seen.balances, seen.trades);
        drifts.extend(found.await?.drifts);
        Ok(drifts)
    }

    /// Where the journal of `run` and its exchange differ: `pending` are the
    /// orders the journal has as open, as the exchange has them, and
    /// `balances` and `trades` what the account holds and traded, which only
    /// a run with a position is held to.
    async fn compare(
        &self,
        run: Compared<'_>,
        pending: &[Pending],
        balances: &[AssetBalance],
        trades: &[AccountTrade],
    ) -> Result<Found, EngineError> {
        let run_id = &run.state.run_id;
        let since_ms = self.since(run.state)?;
        let rows = self
            .journal
            .list_order_transitions_since(run.scope, since_ms)?;
        let record = self.record(run_id, &rows, pending)?;
        // What an order of its own that has not ended will leave is not
        // known, nor then what the position is to be.
        let judged = match pending.iter().any(Pending::holds_up) {
            true => None,
            false => Some(record.judge(run, trades)?),
        };

        let mut found = Found {
            newly_read: record.newly_read(&run.state.position, trades),
            settled: judged.as_ref().map_or(Vec::new(), Judged::settles),
            ..Found::default()
        };
        let stands = !matches!(&judged, None | Some(Judged::Differs { .. }));
        let latest = rows
            .iter()
            .rfind(|row| row.subject.run_id.as_ref() == Some(run_id));
        for order in pending {
            let last = latest.is_some_and(|row| row.key() == order.row.key());
            // One is told of once: these are, by what they are to the
            // position.
            if !found.settled.iter().any(|own| own.is_of(order)) {
                found.drifts.extend(order.drift(run, stands, last));
            }
        }
        match judged {
            None => {}
            Some(Judged::InStep) => {
                found.drifts.extend(record.unclosed());
                if run.state.position.is_open() {
                    let known = record.venue_ids(&rows, pending);
                    let held = self.holdings(run, &known, balances, trades).await?;
                    found.drifts.extend(held.drifts);
                    found.unsure = held.unsure;
                }
            }
            Some(Judged::Differs { drifts, amount, .. }) => {
                found.drifts.extend(drifts);
                found.unsure = amount;
            }
            Some(mend) => {
                found.drifts.extend(mend.drift(run));
                found.mend = Some(mend);
            }
        }
        Ok(found)
    }

    /// What the journal holds of the orders of run `run_id`: its `rows` of
    /// the order journal, the `pending` ones among them, and its newest order
    /// events and closed trades, back to its last entry at the least. The
    /// event of that says what fee came off it, and a run may send many
    /// orders after it that sell a part of it, or nothing.
    fn record(
        &self,
        run_id: &str,
        rows: &[OrderTransition],
        pending: &[Pending],
    ) -> Result<Record, StorageError> {
        let entered = |row: &&OrderTransition| {
            row.subject.run_id.as_deref() == Some(run_id)
                && row.subject.side == Side::Buy
                && !row.executed_qty.is_zero()
        };
        // An order leaves more rows than events, and one closed trade at most.
        let since = rows.iter().rev().take_while(|row| !entered(row)).count();
        let newest = since.max(NEWEST);
        let events = self.journal.list_order_events(run_id, newest)?;
        let closed = self.journal.list_closed_trades(run_id, newest)?;
        Ok(Record::of(run_id, rows, pending, events, closed))
    }

    /// The time from which on the orders matter that `run` may have sent
    /// since its position was last known to be right: a day before its
    /// entry, or, where it holds nothing, before the last round trip it
    /// closed or its start.
    fn since(&self, run: &BotRunState) -> Result<TimestampMs, StorageError> {
        let entered = run
            .position
            .entry_time_ms
            .filter(|_| run.position.is_open());
        let from_ms = match entered {
            Some(entry_time_ms) => entry_time_ms,
            None => self
                .journal
                .list_closed_trades(&run.run_id, 1)?
                .first()
                .map_or(run.started_at_ms, |trade| trade.exit_time_ms),
        };
        Ok(from_ms.min(now_utc_ms()).saturating_sub(CLOCKS_APART_MS))
    }
}

/// The orders of a run on `market` under `identity`: the market's that the
/// run's account placed.
pub(super) fn scope_of(market: &MarketId, identity: &RunIdentity) -> OrderScope {
    OrderScope {
        exchange: market.exchange,
        environment: identity.environment,
        account: identity.account.clone(),
        symbol: market.symbol.clone(),
    }
}

#[cfg(test)]
mod tests;
