//! What a stream missed, read back from the exchange: the orders that moved
//! while nothing was pushed, the fills made meanwhile, and the balances as
//! they stand. A new connection makes up for all three before the run goes
//! by it; while none is up, the polls ask for the orders, and for the fills
//! of one that executed, once more where the trades list less than it did.
//!
//! Nothing here sends or cancels anything. An order the journal holds as
//! requested and never answered, whose request was sent and its answer
//! lost, is looked up by its client ID like any other, so what became of it
//! is recorded by the first connection that finds it.

use std::collections::HashSet;

use tokio::time::{Instant, sleep_until};
use tracing::{debug, warn};

use super::loss::Loss;
use super::{Follower, LISTED};
use crate::{
    AccountEvent, AccountEventKind, AccountRecord, ExchangeErrorKind, ExchangeOrder, Lookup,
    OrderQueryRequest, OrderTransition, TransitionSource, now_utc_ms,
};

/// How many of the account's latest trades on the market are read for the
/// fills the log lacks: the most one request returns.
const TRADES: usize = 1_000;

/// What a connection made up for.
pub(super) struct MadeUp {
    /// How many orders had moved.
    pub(super) orders: u64,
    /// How many fills the log lacked.
    pub(super) fills: u64,
}

impl Follower<'_> {
    /// Brings the journal and the log up to what the exchange holds now.
    pub(super) async fn catch_up(&mut self) -> Result<MadeUp, Loss> {
        self.log_held()?;
        let orders = self.look_up_orders().await?;
        // The stream brings no fill made before it, so the trades are read
        // once they list those of every order known to have executed.
        if let Some((_, since)) = self.account.owed().last() {
            sleep_until(*since + LISTED).await;
        }
        let fills = self.read_fills().await?;
        self.read_balances().await?;
        Ok(MadeUp { orders, fills })
    }

    /// Asks what the account holds, and logs it of the run's assets. The
    /// run goes by none of it, and by no report of the stream until one is
    /// known to be newer than this answer (`RunAccount::unsure`): one the
    /// stream brings after it may have been made before it.
    pub(super) async fn read_balances(&mut self) -> Result<(), Loss> {
        let held = self.venue.account.account_balances().await?;
        // At once, before the run goes on: an order it sends from here on
        // fills after this answer.
        self.account.unsure();
        let balances = self.of_the_run(held);
        self.log_balances(&balances, TransitionSource::Query, None)?;
        Ok(())
    }

    /// One poll, in the stream's place.
    pub(super) async fn poll(&mut self) -> Result<(), Loss> {
        self.log_held()?;
        self.look_up_orders().await?;
        let due = match self.account.owed().first() {
            Some((_, since)) => *since + LISTED <= Instant::now(),
            None => self.unread,
        };
        if due {
            self.read_fills().await?;
            // The run may have recorded its order in the meantime.
            self.log_held()?;
        }
        Ok(())
    }

    /// Asks for the orders whose end the journal does not hold, the run's
    /// own and an operator's, and records how each one moved: how many did.
    /// With none, nothing is asked. The order on its way is left to the run.
    async fn look_up_orders(&mut self) -> Result<u64, Loss> {
        let unsettled: Vec<OrderTransition> = self
            .journal
            .unsettled_orders(&self.scope)?
            .into_iter()
            .filter(|row| {
                let run = row.subject.run_id.as_ref();
                run.is_none_or(|run| *run == self.run_id)
                    && !self.unknown.contains(&row.key())
                    && !self.account.is_watched(&row.subject.client_order_id)
            })
            .collect();
        if unsettled.is_empty() {
            return Ok(0);
        }
        let trading = self.venue.trading;
        let open = trading.open_orders(Some(&self.scope.symbol)).await?;
        let mut moved = 0;
        for row in unsettled {
            let found = match open.iter().find(|order| is_of(&row, order)) {
                Some(order) => Ok(order.clone()),
                None => trading.query_order(&lookup(&row)).await,
            };
            match found {
                Ok(order) => {
                    if self.moved(&order, TransitionSource::Query)? {
                        moved += 1;
                    }
                }
                Err(error) if error.kind() == ExchangeErrorKind::UnknownOrder => {
                    self.not_found(&row);
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(moved)
    }

    /// The exchange knows no order of `row`. One sent a moment ago may not
    /// have reached its books yet, so it is asked for again; an older one
    /// never did, or is no longer kept, and is not.
    fn not_found(&mut self, row: &OrderTransition) {
        let age_ms = now_utc_ms().saturating_sub(row.recorded_at_ms);
        if u64::try_from(age_ms).is_ok_and(|age_ms| age_ms > Lookup::PROPAGATION.window_ms) {
            debug!(
                run_id = self.run_id,
                client_order_id = row.subject.client_order_id,
                "the exchange knows no such order: it is not asked for again"
            );
            self.unknown.insert(row.key());
        }
    }

    /// Reads the account's latest trades and logs the fills the log lacks,
    /// or keeps them until the run has recorded the order on its way, whose
    /// they may be. Answers how many there were.
    async fn read_fills(&mut self) -> Result<u64, Loss> {
        let asked = Instant::now();
        let trades = self
            .venue
            .account
            .recent_trades(&self.scope.symbol, TRADES)
            .await?;
        let logged: HashSet<String> = self
            .journal
            .list_account_events(&self.run_id, AccountEventKind::Fill, TRADES)?
            .into_iter()
            .map(|row| row.key)
            .collect();
        let mut complete = trades.len() < TRADES;
        let mut added = 0;
        for trade in trades {
            let fill = AccountEvent::Fill {
                source: TransitionSource::Query,
                trade: trade.clone(),
            };
            let key = AccountRecord::new(&self.run_id, fill, None, 0).key;
            if trade.time_ms < self.since_ms || logged.contains(&key) {
                complete = true;
                self.account.met(&trade);
            } else {
                let lacked = match self.account.hold(trade) {
                    Some(trade) => self.log_fill(TransitionSource::Query, trade)?,
                    None => true,
                };
                added += u64::from(lacked);
                // A page of fills is as many writes: the run goes on
                // between them.
                tokio::task::yield_now().await;
            }
        }
        self.unread = false;
        if !complete {
            self.gap = true;
            warn!(
                run_id = self.run_id,
                "the account's latest {TRADES} trades on {} do not reach back to the fills the \
                 run's account log holds: any between them are missing from it",
                self.scope.symbol
            );
        }
        if let Some(read) = asked.checked_sub(LISTED) {
            let (unlisted, waiting) = self.account.put_off(read);
            // A trade may be listed later than this: the next poll reads
            // them again, or the next connection.
            self.unread = waiting;
            for (order_id, forgotten) in unlisted {
                self.gap |= forgotten;
                let then = match forgotten {
                    false => "they are read once more, at the next poll or connection",
                    true => "a fill may be missing from the run's account log",
                };
                warn!(
                    run_id = self.run_id,
                    %order_id,
                    "the account's trades list less than the order executed: {then}"
                );
            }
        }
        Ok(added)
    }
}

/// Whether `order` is the one `row` is of: by the exchange's ID for it,
/// where the row has one, or else by its client ID.
fn is_of(row: &OrderTransition, order: &ExchangeOrder) -> bool {
    match &row.venue_order_id {
        Some(id) => order.order_id.as_ref() == Some(id),
        None => order.client_order_id.as_ref() == Some(&row.subject.client_order_id),
    }
}

/// The lookup that finds the order `row` is of.
fn lookup(row: &OrderTransition) -> OrderQueryRequest {
    OrderQueryRequest {
        symbol: row.subject.symbol.clone(),
        order_id: row.venue_order_id.clone(),
        client_order_id: match &row.venue_order_id {
            Some(_) => None,
            None => Some(row.subject.client_order_id.clone()),
        },
    }
}
