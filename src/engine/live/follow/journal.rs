//! What the follower of a live run's account writes: the rows of the order
//! journal a report moves an order by, and the run's account log
//! ([`AccountRecord`]).
//!
//! Each row is tried once. The store that does not take one is the stream
//! lost. An order's move and a fill a read found are then read back from
//! the exchange, and of the balances how they stand by then, not each state
//! in between. A fill the stream brought is kept instead, as one kept for
//! an order on its way stays kept with the ones after it, and is tried
//! again by the next connection or poll: the account's trades may not list
//! it yet. So is the fill of a report whose order the store did not move.
//! A row made again lands once: the journal keeps a row by the point it
//! moved an order to, and the log a fill by the exchange's IDs for it.

use tracing::{debug, warn};

use super::Follower;
use crate::{
    AccountEvent, AccountFeed, AccountRecord, AccountTrade, AssetBalance, ExchangeOrder,
    OrderLifecycle, OrderReport, OrderStatus, StorageError, TimestampMs, TransitionSource,
    now_utc_ms,
};

impl Follower<'_> {
    /// Moves the order `order` reports in the order journal, where the
    /// journal holds the order, and says whether it moved it: not where the
    /// report says nothing new, nor where another run sent the order, which
    /// has a follower of its own. The run is told of an order of its own
    /// that executed, also where whoever sent it has recorded it by now.
    pub(super) fn moved(
        &self,
        order: &ExchangeOrder,
        source: TransitionSource,
    ) -> Result<bool, StorageError> {
        let Some(client_order_id) = &order.client_order_id else {
            return Ok(false);
        };
        let rows = self
            .journal
            .list_order_transitions(&self.scope.order(client_order_id))?;
        let Some((mut lifecycle, _)) = OrderLifecycle::resumed(&rows, order.order_id.as_ref())
        else {
            return Ok(false);
        };
        let run = lifecycle.subject().run_id.clone();
        if run.as_ref().is_some_and(|run| *run != self.run_id) {
            return Ok(false);
        }
        if run.is_some()
            && order
                .executed_qty
                .is_some_and(|executed| !executed.is_zero())
        {
            self.account.executed(client_order_id);
        }
        let held = lifecycle.executed_qty();
        let row = match lifecycle.apply(&OrderReport::of(order), source, now_utc_ms()) {
            Ok(Some(row)) => row,
            Ok(None) => return Ok(false),
            Err(error) => {
                warn!(
                    run_id = self.run_id,
                    client_order_id, "a report of an order was passed over: {error}"
                );
                return Ok(false);
            }
        };
        if !self.journal.append_order_transition(&row)? {
            return Ok(false);
        }
        debug!(
            run_id = self.run_id,
            client_order_id,
            status = %row.to,
            executed_qty = %row.executed_qty,
            %source,
            "an order moved"
        );
        if Some(row.executed_qty) > held {
            // The stream carries the fill beside the report.
            if source != TransitionSource::Stream
                && let Some(order_id) = &row.venue_order_id
            {
                self.account.owe(order_id.clone(), row.executed_qty);
            }
            if run.is_some() {
                warn!(
                    run_id = self.run_id,
                    client_order_id,
                    side = %row.subject.side,
                    executed_qty = %row.executed_qty,
                    "an order of this run executed while the run was not waiting for it: the run \
                     compares its position with the exchange before it acts on it again"
                );
            }
        }
        Ok(true)
    }

    /// Whether the run trades `asset`.
    pub(super) fn trades(&self, asset: &str) -> bool {
        self.assets
            .iter()
            .any(|ours| ours.eq_ignore_ascii_case(asset))
    }

    /// The balances of the run's base and quote assets, in that order, of
    /// `balances`.
    pub(super) fn of_the_run(&self, balances: Vec<AssetBalance>) -> Vec<AssetBalance> {
        let mut balances: Vec<AssetBalance> = balances
            .into_iter()
            .filter(|balance| self.trades(&balance.asset))
            .collect();
        balances.sort_by_key(|balance| !balance.asset.eq_ignore_ascii_case(&self.assets[0]));
        balances
    }

    /// Logs the fills kept while an order was on its way, once the run has
    /// recorded it. The one the store does not take stays kept, and so do
    /// those after it.
    pub(super) fn log_held(&mut self) -> Result<(), StorageError> {
        let mut held = self.account.take_held().into_iter();
        while let Some((source, trade)) = held.next() {
            if let Err(error) = self.log_fill(source, trade.clone()) {
                let unlogged = std::iter::once((source, trade)).chain(held);
                self.account.keep_held(unlogged.collect());
                return Err(error);
            }
        }
        Ok(())
    }

    /// Takes what the stream reported of an order the run has not on its
    /// way: how `order` moved, and then `trade`, the fill the report
    /// carries. Where the store does not take the move, the fill is kept
    /// as one it did not take is.
    pub(super) fn pushed(
        &mut self,
        order: &ExchangeOrder,
        trade: Option<AccountTrade>,
    ) -> Result<(), StorageError> {
        let moved = match order.status {
            // The request's answer carries why the exchange refused an
            // order, which its report does not.
            OrderStatus::Rejected => Ok(false),
            _ => self.moved(order, TransitionSource::Stream),
        };
        match (moved, trade) {
            (Ok(_), Some(trade)) => self.log_pushed(trade),
            (Ok(_), None) => Ok(()),
            (Err(error), trade) => {
                let unlogged = trade.map(|trade| (TransitionSource::Stream, trade));
                self.account.keep_held(unlogged.into_iter().collect());
                Err(error)
            }
        }
    }

    /// Logs `trade`, which the stream brought of an order the run has not
    /// on its way. Where the store does not take it, it is kept with the
    /// fills of an order on its way, and tried again as they are: a read of
    /// the account's trades made at once may not list it yet.
    pub(super) fn log_pushed(&mut self, trade: AccountTrade) -> Result<(), StorageError> {
        let logged = self.log_fill(TransitionSource::Stream, trade.clone());
        if logged.is_err() {
            let unlogged = vec![(TransitionSource::Stream, trade)];
            self.account.keep_held(unlogged);
        }
        logged.map(|_| ())
    }

    /// Logs `trade` unless the log holds it, and says whether it did not.
    pub(super) fn log_fill(
        &self,
        source: TransitionSource,
        trade: AccountTrade,
    ) -> Result<bool, StorageError> {
        let time_ms = trade.time_ms;
        let fill = AccountEvent::Fill {
            source,
            trade: trade.clone(),
        };
        let added = self.log(fill, Some(time_ms))?;
        self.account.met(&trade);
        Ok(added)
    }

    /// Logs `balances` where they are not what the log has last.
    pub(super) fn log_balances(
        &mut self,
        balances: &[AssetBalance],
        source: TransitionSource,
        venue_time_ms: Option<TimestampMs>,
    ) -> Result<(), StorageError> {
        if self.balances.as_deref() == Some(balances) {
            return Ok(());
        }
        let event = AccountEvent::Balances {
            source,
            balances: balances.to_vec(),
        };
        self.log(event, venue_time_ms)?;
        self.balances = Some(balances.to_vec());
        Ok(())
    }

    /// Logs what feeds the run from here on. A store that does not take it
    /// is warned of: nothing the run does rests on it.
    pub(super) fn log_feed(&mut self, feed: AccountFeed) {
        match self.log(AccountEvent::Feed(feed.clone()), None) {
            Ok(_) => self.feed = Some(feed),
            Err(error) => warn!(
                run_id = self.run_id,
                %error,
                "the store did not take what feeds the run"
            ),
        }
    }

    pub(super) fn log(
        &self,
        event: AccountEvent,
        venue_time_ms: Option<TimestampMs>,
    ) -> Result<bool, StorageError> {
        let record = AccountRecord::new(&self.run_id, event, venue_time_ms, now_utc_ms());
        self.journal.append_account_event(&record)
    }

    /// The stream reported, dated `time_ms`, that the account holds
    /// `balances`. What they say of the run's assets is logged, over what
    /// the log has last of the other one. The run is not told: it asks the
    /// exchange what it has free at every exit.
    pub(super) fn reported(
        &mut self,
        balances: Vec<AssetBalance>,
        time_ms: TimestampMs,
    ) -> Result<(), StorageError> {
        let reported = self.of_the_run(balances);
        let mut held = self.balances.clone().unwrap_or_default();
        held.retain(|held| !reported.iter().any(|now| now.asset == held.asset));
        held.extend(reported);
        let held = self.of_the_run(held);
        self.log_balances(&held, TransitionSource::Stream, Some(time_ms))
    }
}
