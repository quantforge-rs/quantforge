//! A live run's order on its way: recorded before its request, sent once,
//! and settled by whichever says first that it can fill no more, which are
//! the request's answer, the stream's report of the order, and the lookups
//! made where the request ended with no answer ([`submit_once_reported`]).
//! None goes out while the run is due a comparison with its exchange
//! ([`send`]): this is the last place that can keep one back.
//!
//! A market order fills within the moment it reaches the exchange, so the
//! stream may report it filled before the request is answered, and does so
//! where the answer is lost. The run then acts on the report at once and
//! waits for no answer: the request, which the report proves was taken, is
//! let go, and nothing is sent again. A report that has come by the time the
//! last lookup finds nothing still settles the order. A refusal is the
//! answer's to give, which carries why the exchange refused.
//!
//! That an order can fill no more is one thing to know of it, and its fills
//! are another. The reports carry a fill each, and the answer all of them.
//! Where the reports that came do not add up to what the order executed, the
//! answer is waited for a little longer ([`ANSWER`]), and the order taken as
//! it has it, with its fills; where none comes, as the stream reported it.

use std::future::Future;
use std::time::Duration;

use rust_decimal::Decimal;
use tokio::task::yield_now;
use tokio::time::timeout;
use tracing::warn;

use super::account::{OrderWatch, RunAccount};
use super::orders::OrderJournal;
use crate::EngineError;
use crate::{
    AccountConnector, AccountTrade, ExchangeError, ExchangeOrder, Fill, Lookup, MarketOrderRequest,
    OrderLifecycle, OrderStatus, OrderSubject, OrderUpdate, SignedConnectors, TransitionSource,
    submit_once_reported,
};

/// How many of the account's latest trades on the market are read for an
/// order's fills: the most one request returns.
const RECENT_TRADES: usize = 1_000;

/// How often the account's trades are read for an order's fills, and the
/// pause between two reads: a trade may be listed a moment after its order
/// reads as filled.
const TRADE_READS: u32 = 3;
const TRADE_PAUSE: Duration = Duration::from_secs(2);

/// How long the answer of an order is waited for once the stream has
/// reported that it can fill no more, but not all of its fills.
const ANSWER: Duration = Duration::from_secs(2);

/// An order that was sent and can fill no more.
pub(super) struct Sent<'a> {
    pub(super) order: ExchangeOrder,
    /// What reported it.
    pub(super) source: TransitionSource,
    pub(super) lifecycle: OrderLifecycle,
    /// Dropped once the run has recorded what the order left.
    pub(super) watch: OrderWatch<'a>,
}

/// Records the order `subject` names, sends `request`, which places it,
/// once, and answers it once it can fill no more. It fails with nothing
/// sent where the store does not take the order's request, with the
/// exchange's refusal, recorded, where it refuses the order, and naming the
/// order where nothing says what became of it.
///
/// `None`, with nothing sent, where the run is to be compared with its
/// exchange first: what makes it due may have come as the order was sized,
/// or while the store took its request. The row then stands for an order
/// that was never sent, which `account` keeps, so that the comparison waits
/// for none.
pub(super) async fn send<'a>(
    venue: SignedConnectors<'_>,
    orders: &OrderJournal<'_>,
    account: &'a RunAccount,
    subject: OrderSubject,
    request: &MarketOrderRequest,
) -> Result<Option<Sent<'a>>, EngineError> {
    // The run goes first where both it and what follows its account could go
    // on: what the stream has brought by now is taken before the order is
    // sent.
    yield_now().await;
    if account.is_due() {
        return Ok(None);
    }
    let mut watch = account.watch(&subject.client_order_id);
    let mut lifecycle = orders.request(subject).await?;
    if account.is_due() {
        watch.kept_back();
        return Ok(None);
    }
    match settle(venue, orders, &mut lifecycle, &mut watch, request).await {
        Ok((order, source)) => {
            watch.settled(&order);
            Ok(Some(Sent {
                order,
                source,
                lifecycle,
                watch,
            }))
        }
        Err(error) => Err(orders.refused(&mut lifecycle, error).await),
    }
}

/// Sends `request`, and answers the order as it is reported once it can
/// fill no more, with what reported it. A report of it before that is
/// recorded in the order journal.
async fn settle(
    venue: SignedConnectors<'_>,
    orders: &OrderJournal<'_>,
    lifecycle: &mut OrderLifecycle,
    watch: &mut OrderWatch<'_>,
    request: &MarketOrderRequest,
) -> Result<(ExchangeOrder, TransitionSource), ExchangeError> {
    let id = lifecycle.subject().client_order_id.clone();
    let answer = submit_once_reported(
        venue.trading,
        &request.symbol,
        &id,
        Lookup::PROPAGATION.until_final(),
        venue.trading.submit_market_order(request),
    );
    tokio::pin!(answer);
    let mut trades = Vec::new();
    let unknown = loop {
        let report = tokio::select! {
            biased;
            answered = &mut answer => match answered {
                Err(error) if error.order_rejection().is_none() => break error,
                answered => return answered,
            },
            report = watch.report() => report,
        };
        if let Some(order) = settled(orders, lifecycle, &mut trades, report) {
            return Ok(with_answer(order, answer).await);
        }
    };
    // No answer will come, but the stream may have brought it by now.
    while let Some(report) = watch.next_report() {
        if let Some(order) = settled(orders, lifecycle, &mut trades, report) {
            return Ok((order, TransitionSource::Stream));
        }
    }
    Err(unknown)
}

/// `reported`, the order as the stream reported it once it could fill no
/// more, with what reported it; or the order as its request's `answer` has
/// it, where the reports did not carry all of its fills and the answer
/// comes within [`ANSWER`] and does. A request that fails by then, or says
/// otherwise, changes nothing: the report proves the order was taken.
async fn with_answer(
    reported: ExchangeOrder,
    answer: impl Future<Output = Result<(ExchangeOrder, TransitionSource), ExchangeError>>,
) -> (ExchangeOrder, TransitionSource) {
    if reported.fills.is_none()
        && let Ok(Ok((order, source))) = timeout(ANSWER, answer).await
        && order.status.is_terminal()
        && order.fills.is_some()
    {
        return (order, source);
    }
    (reported, TransitionSource::Stream)
}

/// The order as `report` has it, where it can fill no more, with its fills:
/// the `trades` of the reports before this one, and this one's, each once
/// however often it was reported. A report before that is recorded in the
/// order journal, but for a refusal's.
fn settled(
    orders: &OrderJournal<'_>,
    lifecycle: &mut OrderLifecycle,
    trades: &mut Vec<AccountTrade>,
    report: OrderUpdate,
) -> Option<ExchangeOrder> {
    let OrderUpdate { order, trade } = report;
    if let Some(trade) = trade
        && trades.iter().all(|held| held.trade_id != trade.trade_id)
    {
        trades.push(trade);
    }
    if order.status == OrderStatus::Rejected {
        return None;
    }
    if !order.status.is_terminal() {
        orders.note(lifecycle, &order, TransitionSource::Stream);
        return None;
    }
    let trades = std::mem::take(trades);
    let fills = order
        .executed_qty
        .and_then(|executed| fills_of(executed, trades));
    Some(ExchangeOrder { fills, ..order })
}

/// `order` with its fills read back from the account's trades, where it
/// executed and what reported it carried none, as an order found by its
/// client ID does: a fee in the base asset comes off the position only
/// through them. The last of them dates the order where its report did not.
/// The trades are read up to [`TRADE_READS`] times, until they add up to
/// what the order executed; where they never do, the order is left as it
/// was, and an entry records the gross quantity and stops the run.
pub(super) async fn with_fills(
    account: &dyn AccountConnector,
    order: ExchangeOrder,
) -> ExchangeOrder {
    let (Some(executed), Some(order_id), None) = (
        order.executed_qty,
        order.order_id.clone(),
        order.fills.as_ref(),
    ) else {
        return order;
    };
    if executed <= Decimal::ZERO {
        return order;
    }
    for read in 1..=TRADE_READS {
        if read > 1 {
            tokio::time::sleep(TRADE_PAUSE).await;
        }
        let mut trades = match account.recent_trades(&order.symbol, RECENT_TRADES).await {
            Ok(trades) => trades,
            Err(error) => {
                warn!(
                    order_id = order_id.as_str(),
                    read,
                    %error,
                    "the order's trades could not be read"
                );
                continue;
            }
        };
        trades.retain(|trade| trade.order_id == order_id);
        let traded = traded(&trades);
        let last_ms = trades.iter().map(|trade| trade.time_ms).max();
        if let Some(fills) = fills_of(executed, trades) {
            return ExchangeOrder {
                fills: Some(fills),
                transact_time_ms: order.transact_time_ms.or(last_ms),
                ..order
            };
        }
        warn!(
            order_id = order_id.as_str(),
            read,
            %executed,
            traded = ?traded,
            "the order's trades do not add up to what it executed"
        );
    }
    order
}

/// The fills `trades` are, one order's, where they add up to all of the
/// `executed` it did.
pub(super) fn fills_of(executed: Decimal, trades: Vec<AccountTrade>) -> Option<Vec<Fill>> {
    if traded(&trades) != Some(executed) {
        return None;
    }
    let fills = trades.into_iter().map(|trade| Fill {
        price: trade.price,
        qty: trade.qty,
        commission: trade.commission,
        commission_asset: trade.commission_asset,
        trade_id: Some(trade.trade_id),
    });
    Some(fills.collect())
}

/// How much `trades` filled in all; `None` where no `Decimal` holds it.
fn traded(trades: &[AccountTrade]) -> Option<Decimal> {
    trades
        .iter()
        .try_fold(Decimal::ZERO, |sum, trade| sum.checked_add(trade.qty))
}
