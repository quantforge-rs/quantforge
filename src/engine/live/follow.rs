//! A live run's account followed beside the run (ALG-691): by the
//! exchange's stream of its orders and balances ([`UserDataStream`]), and
//! by the run's own requests while no stream is up.
//!
//! - **Live.** A connection subscribes, and then what it missed is made up
//!   for ([`catch_up`]): what moves meanwhile waits on the stream. From
//!   there on each report moves its order in the order journal and each
//!   fill and balance enters the run's account log, one event at a time, as
//!   the stream brings it. The run goes by those balances once the stream
//!   has brought nothing for [`QUIET`]: a report it had not read yet may be
//!   older than the balances the connection asked for.
//! - **Polling.** Once the stream has ended or failed, and until the next
//!   connection has caught up, the orders whose end the journal does not
//!   hold are asked for at each poll, and the account's trades once one of
//!   them has executed. The first poll reads the trades either way, and so
//!   does the one after a poll that failed: the log may lack some that the
//!   stream, the run's last session or that poll left out. The next
//!   connection is opened at once after a steady one, and after a wait that
//!   grows with each failure in a row otherwise ([`Backoff`]).
//! - **What feeds the run is logged.** Each change between the two is a row
//!   of the account log, with why the stream was lost, and so is the end.
//!
//! The follower never ends the run nor fails it. A stream it cannot open, a
//! report it cannot read and a store that does not take a row are all the
//! stream lost, and made up for by the next connection. An order on its way
//! is the run's alone ([`RunAccount`]).

mod catch_up;
mod journal;
mod loss;

use std::collections::HashSet;
use std::convert::Infallible;
use std::future::Future;
use std::time::Duration;

use tokio::time::{Instant, sleep, sleep_until};
use tracing::{debug, info, warn};

use self::loss::Loss;
use super::account::RunAccount;
use super::{LiveTradeConfig, LiveTradeEngine};
use crate::engine::Interrupts;
use crate::engine::backoff::{Backoff, STEADY, passes, random};
use crate::{
    AccountEvent, AccountFeed, AssetBalance, BotRunState, ExecutionMode, OrderScope, OrderStatus,
    OrderUpdate, RunJournalStore, SignedConnectors, StreamEnd, SymbolRules, TimestampMs,
    TransitionSource, UserDataEvent, UserDataStream, UserDataUpdate, VenueOrderId,
};

/// How long a run waits for its stream before it starts without one: it
/// polls until the stream is up.
const FIRST_TRY: Duration = Duration::from_secs(15);

/// How long after an order executed its trades are read, where no stream
/// brings them: a trade may be listed a moment after its order reads as
/// filled.
const LISTED: Duration = Duration::from_secs(2);

/// How long the stream may take to bring the fills of an order that
/// executed before it is given up for lost.
const OVERDUE: Duration = Duration::from_secs(10);

/// How long a run that ended waits for the fills of its last order.
const LAST_FILLS: Duration = Duration::from_secs(5);

/// How long a stream has to bring nothing, after its connection caught up
/// or funds were moved, before the run goes by the balances it keeps.
const QUIET: Duration = Duration::from_secs(1);

/// How much older than its run a trade may be and count as made during it:
/// the exchange dates the one, and this machine's clock the other.
const CLOCKS_APART_MS: TimestampMs = 60_000;

/// Follows the account of one live run.
pub(super) struct Follower<'a> {
    venue: SignedConnectors<'a>,
    journal: &'a dyn RunJournalStore,
    interrupts: Interrupts,
    account: &'a RunAccount,
    run_id: String,
    /// The account's orders on the run's market.
    scope: OrderScope,
    /// The assets the run trades, base and quote.
    assets: [String; 2],
    /// The time a trade has to have been made since to be logged.
    since_ms: TimestampMs,
    poll_interval: Duration,
    next_poll: Instant,
    /// Whether the last poll failed.
    failing: bool,
    /// Whether the account's trades are still to be read since the run
    /// started, a stream was lost or a poll failed: the log may lack some
    /// that no order is known to owe it.
    unread: bool,
    /// Whether a read of them did not reach back to what the log held: it
    /// may lack some for good, as no later read reaches further.
    gap: bool,
    /// When the stream will have brought nothing for [`QUIET`], until which
    /// the run is told of no balance; `None` once it goes by them.
    quiet: Option<Instant>,
    /// How many connections have caught up.
    connections: u64,
    /// What feeds the run, and its balances, as the log has them last.
    feed: Option<AccountFeed>,
    balances: Option<Vec<AssetBalance>>,
    /// The rows of the orders the exchange does not know, which are not
    /// asked for again.
    unknown: HashSet<String>,
}

impl<'a> LiveTradeEngine<'a> {
    /// What follows the account of a live run whose exchange pushes one's
    /// orders and balances, and tells `account` of them; `None` for any
    /// other run, which goes by its own requests alone.
    pub(super) fn follower<'f>(
        &'f self,
        cfg: &LiveTradeConfig,
        run_state: &BotRunState,
        rules: &SymbolRules,
        account: &'f RunAccount,
    ) -> Option<Follower<'f>> {
        let venue = self.signed?;
        if cfg.execution_mode != ExecutionMode::Live
            || !venue.account.capabilities().streams.user_data
        {
            return None;
        }
        account.follow();
        Some(Follower {
            venue,
            journal: self.journal_store,
            interrupts: self.interrupts.clone(),
            account,
            run_id: run_state.run_id.clone(),
            scope: OrderScope {
                exchange: cfg.market.exchange,
                environment: cfg.identity.environment,
                account: cfg.identity.account.clone(),
                symbol: cfg.market.symbol.clone(),
            },
            assets: [rules.base_asset.clone(), rules.quote_asset.clone()],
            since_ms: run_state.started_at_ms.saturating_sub(CLOCKS_APART_MS),
            poll_interval: cfg.poll_interval,
            next_poll: Instant::now() + cfg.poll_interval,
            failing: false,
            unread: true,
            gap: false,
            quiet: None,
            connections: 0,
            feed: None,
            balances: None,
            unknown: HashSet::new(),
        })
    }
}

impl Follower<'_> {
    /// Follows the account beside `run` until `run` ends, and answers what
    /// it did. The run starts once the first connection has caught up or
    /// failed, or after [`FIRST_TRY`], or once it is asked to stop; and the
    /// fills of an order it sent last are waited for after it, for
    /// [`LAST_FILLS`] at most.
    pub(super) async fn beside<T>(mut self, run: impl Future<Output = T>) -> T {
        let account = self.account;
        let interrupts = self.interrupts.clone();
        let ended = {
            let following = self.follow();
            tokio::pin!(following);
            let running = async {
                tokio::select! {
                    () = account.tried() => {}
                    () = sleep(FIRST_TRY) => {}
                    () = interrupts.more_than(0) => {}
                }
                run.await
            };
            let ended = tokio::select! {
                biased;
                ended = running => ended,
                never = &mut following => match never {},
            };
            let asked = interrupts.count();
            tokio::select! {
                biased;
                () = account.paid() => {}
                () = sleep(LAST_FILLS) => {}
                () = interrupts.more_than(asked) => {}
                never = &mut following => match never {},
            }
            ended
        };
        if self.feed.is_some() {
            self.log_feed(AccountFeed::Ended);
        }
        ended
    }

    /// Follows the account, a connection after the other, until dropped.
    async fn follow(&mut self) -> Infallible {
        let mut backoff = Backoff::default();
        loop {
            let (loss, steady) = self.connection().await;
            self.account.lost();
            if steady {
                backoff.reset();
            }
            let wait = match &loss {
                Loss::Ended(_) if steady => Duration::ZERO,
                // As the credentials stand, the next try ends the same.
                Loss::Exchange(error) if !passes(error) => Backoff::refused(random()),
                _ => backoff.failed(random()),
            };
            self.lost(&loss, wait);
            if !wait.is_zero() {
                self.polling(sleep(wait)).await;
            }
        }
    }

    /// Logs that the run polls from here on because of `loss`, and warns of
    /// it the first time.
    fn lost(&mut self, loss: &Loss, wait: Duration) {
        let feed = loss.feed();
        let run_id = &self.run_id;
        let wait_ms = wait.as_millis();
        if self.feed.as_ref() == Some(&feed) {
            debug!(
                run_id,
                wait_ms, "the stream of the account is still down: {loss}"
            );
            return;
        }
        match loss {
            Loss::Ended(_) => info!(
                run_id,
                wait_ms,
                "the exchange's stream of the account ended: {loss}; the run asks for its orders \
                 at each poll until the next one is up"
            ),
            _ => warn!(
                run_id,
                wait_ms,
                "the exchange's stream of the account is down: {loss}; the run asks for its \
                 orders at each poll until it is up"
            ),
        }
        self.log_feed(feed);
    }

    /// One connection, from its opening until it is lost, and whether it
    /// was a steady one.
    async fn connection(&mut self) -> (Loss, bool) {
        let account = self.venue.account;
        let mut stream = match self.polling(account.stream_user_data()).await {
            Ok(stream) => stream,
            Err(error) => return (error.into(), false),
        };
        let opened = Instant::now();
        let mut delivered = false;
        let loss = match self.tail(stream.as_mut(), &mut delivered).await {
            Ok(end) => Loss::Ended(end),
            Err(loss) => loss,
        };
        self.unread = true;
        (loss, delivered || opened.elapsed() >= STEADY)
    }

    /// Makes up for what `stream` missed, and then follows it until it
    /// ends. `delivered` says whether it brought anything.
    async fn tail(
        &mut self,
        stream: &mut dyn UserDataStream,
        delivered: &mut bool,
    ) -> Result<StreamEnd, Loss> {
        let made_up = self.catch_up().await?;
        self.connections += 1;
        let live = AccountFeed::Live {
            connection: self.connections,
            subscription: stream.subscription().to_string(),
            orders: made_up.orders,
            fills: made_up.fills,
            complete: !self.gap,
        };
        self.log(AccountEvent::Feed(live.clone()), None)?;
        self.feed = Some(live);
        self.failing = false;
        self.quiet = Some(Instant::now() + QUIET);
        self.account.live();
        info!(
            run_id = self.run_id,
            connection = self.connections,
            orders = made_up.orders,
            fills = made_up.fills,
            "the exchange's stream of the account is up, and what it missed made up for"
        );
        let ended = self.live(stream, delivered).await;
        // Counted from the stream's loss alone: a try that fails to open the
        // next one does not put the poll off.
        self.next_poll = Instant::now() + self.poll_interval;
        ended
    }

    /// Takes what `stream` brings until it ends.
    async fn live(
        &mut self,
        stream: &mut dyn UserDataStream,
        delivered: &mut bool,
    ) -> Result<StreamEnd, Loss> {
        loop {
            self.log_held()?;
            let owed = self.account.owed();
            let update = tokio::select! {
                biased;
                update = stream.next_update() => Some(update?),
                () = self.account.changed() => continue,
                () = at(self.quiet) => None,
                order_id = overdue(owed.first()) => return Err(Loss::Silent(order_id)),
            };
            let event = match update {
                Some(UserDataUpdate::Event(event)) => event,
                Some(UserDataUpdate::Ended(end)) => return Ok(end),
                None => {
                    self.settle();
                    continue;
                }
            };
            *delivered = true;
            self.quiet = self.quiet.map(|_| Instant::now() + QUIET);
            self.take(event).await?;
        }
    }

    /// Takes one event of the stream.
    async fn take(&mut self, event: UserDataEvent) -> Result<(), Loss> {
        match event {
            UserDataEvent::Order(update) if update.order.symbol == self.scope.symbol => {
                let Some(OrderUpdate { order, trade }) = self.account.hand_over(*update) else {
                    return Ok(());
                };
                // The request's answer carries why the exchange refused an
                // order, which its report does not.
                if order.status != OrderStatus::Rejected {
                    self.moved(&order, TransitionSource::Stream)?;
                }
                if let Some(trade) = trade {
                    self.log_fill(TransitionSource::Stream, trade)?;
                }
            }
            UserDataEvent::Order(_) => {}
            UserDataEvent::Balances { balances, time_ms } => {
                let mut held = self.balances.clone().unwrap_or_default();
                held.retain(|held| !balances.iter().any(|now| now.asset == held.asset));
                held.extend(balances);
                self.keep(held, TransitionSource::Stream, Some(time_ms))?;
            }
            UserDataEvent::Moved { asset, .. } => {
                if self.trades(&asset) {
                    self.unsettle();
                    let held = self.venue.account.account_balances().await?;
                    self.keep(held, TransitionSource::Query, None)?;
                }
            }
        }
        Ok(())
    }

    /// Runs `until` with the polls that stand in for the stream beside it.
    async fn polling<T>(&mut self, until: impl Future<Output = T>) -> T {
        tokio::select! {
            biased;
            done = until => done,
            never = self.poll_on() => match never {},
        }
    }

    /// Polls, once every interval, and also once the trades of an order
    /// that executed are listed, until dropped.
    async fn poll_on(&mut self) -> Infallible {
        loop {
            let owed = self.account.owed();
            let next = match owed.first() {
                Some((_, since)) if !self.failing => self.next_poll.min(*since + LISTED),
                _ => self.next_poll,
            };
            let due = tokio::select! {
                biased;
                () = self.account.changed() => false,
                () = sleep_until(next) => true,
            };
            let polled = if due {
                self.next_poll = Instant::now() + self.poll_interval;
                self.poll().await
            } else {
                self.log_held().map_err(Loss::from)
            };
            self.unread |= polled.is_err();
            match polled {
                Ok(()) => self.failing = false,
                Err(loss) if self.failing => debug!(
                    run_id = self.run_id,
                    "a poll of the account's orders failed again: {loss}"
                ),
                Err(loss) => {
                    self.failing = true;
                    warn!(
                        run_id = self.run_id,
                        "the run could not ask for its account's orders, and asks again at the \
                         next poll: {loss}"
                    );
                }
            }
        }
    }
}

/// Returns at `at`; never, where there is none.
async fn at(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// The order whose fills have been owed since `owed` says, once they are
/// overdue; never, where nothing is owed.
async fn overdue(owed: Option<&(VenueOrderId, Instant)>) -> VenueOrderId {
    match owed {
        Some((order_id, since)) => {
            sleep_until(*since + OVERDUE).await;
            order_id.clone()
        }
        None => std::future::pending().await,
    }
}
