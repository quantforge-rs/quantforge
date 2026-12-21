//! What the follower of a live run's account writes: the rows of the order
//! journal a report moves an order by, and the run's account log
//! ([`AccountRecord`]).
//!
//! Each row is tried once. The store that does not take one is the stream
//! lost. An order's move and a fill are then read back from the exchange,
//! and of the balances how they stand by then, not each state in between. A
//! fill kept for an order on its way stays kept instead, with the ones
//! after it, and is tried again by the next connection or poll. A row made
//! again lands once: the journal keeps a row by the point it moved an order
//! to, and the log a fill by the exchange's IDs for it.

use tokio::time::Instant;
use tracing::{debug, warn};

use super::{Follower, QUIET};
use crate::{
    AccountEvent, AccountFeed, AccountRecord, AccountTrade, AssetBalance, ExchangeOrder,
    OrderLifecycle, OrderReport, StorageError, TimestampMs, TransitionSource, now_utc_ms,
};

impl Follower<'_> {
    /// Moves the order `order` reports in the order journal, where the
    /// journal holds the order, and says whether it moved it: not where the
    /// report says nothing new, nor where another run sent the order, which
    /// has a follower of its own.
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
                    "an order of this run executed while the run was not waiting for it, so the \
                     position the run records may not hold it: compare the two with `monitor \
                     status --symbol {} --run-id {}`",
                    self.scope.symbol,
                    self.run_id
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

    /// Keeps what the account holds of the run's assets, of `balances`: in
    /// the log, and for the run once the stream has brought what it had.
    pub(super) fn keep(
        &mut self,
        balances: Vec<AssetBalance>,
        source: TransitionSource,
        venue_time_ms: Option<TimestampMs>,
    ) -> Result<(), StorageError> {
        let balances = self.of_the_run(balances);
        self.log_balances(&balances, source, venue_time_ms)?;
        if self.quiet.is_none() {
            self.account.holds(balances);
        }
        Ok(())
    }

    /// The stream has brought nothing for [`QUIET`]: the run goes by the
    /// balances the log has last, and by each report from here on.
    pub(super) fn settle(&mut self) {
        self.quiet = None;
        if let Some(balances) = &self.balances {
            self.account.holds(balances.clone());
        }
    }

    /// The balances are asked for, and a report the stream brings after the
    /// answer may be older than it: the run goes by none until the stream
    /// has brought nothing for [`QUIET`].
    pub(super) fn unsettle(&mut self) {
        self.quiet = Some(Instant::now() + QUIET);
        self.account.unsure();
    }
}
