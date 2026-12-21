//! A live run's order on its way: recorded before its request, sent once,
//! and settled by whichever says first that it can fill no more, which are
//! the request's answer, the stream's report of the order, and the lookups
//! made where the request ended with no answer ([`submit_once_reported`]).
//!
//! A market order fills within the moment it reaches the exchange, so the
//! stream may report it filled before the request is answered, and does so
//! where the answer is lost. The run then acts on the report at once and
//! waits for no answer: the request, which the report proves was taken, is
//! let go, and nothing is sent again. A refusal is the answer's to give,
//! which carries why the exchange refused.

use std::time::Duration;

use rust_decimal::Decimal;
use tracing::warn;

use super::account::{OrderWatch, RunAccount};
use super::orders::OrderJournal;
use crate::EngineError;
use crate::{
    AccountConnector, AccountTrade, ExchangeError, ExchangeOrder, Fill, Lookup, MarketOrderRequest,
    OrderLifecycle, OrderStatus, OrderSubject, SignedConnectors, TransitionSource,
    submit_once_reported,
};

/// How many of the account's latest trades on the market are read for an
/// entry's fills: the most one request returns.
const RECENT_TRADES: usize = 1_000;

/// How often the account's trades are read for an entry's fills, and the
/// pause between two reads: a trade may be listed a moment after its order
/// reads as filled.
const TRADE_READS: u32 = 3;
const TRADE_PAUSE: Duration = Duration::from_secs(2);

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
pub(super) async fn send<'a>(
    venue: SignedConnectors<'_>,
    orders: &OrderJournal<'_>,
    account: &'a RunAccount,
    subject: OrderSubject,
    request: &MarketOrderRequest,
) -> Result<Sent<'a>, EngineError> {
    let mut watch = account.watch(&subject.client_order_id);
    let mut lifecycle = orders.request(subject).await?;
    match settle(venue, orders, &mut lifecycle, &mut watch, request).await {
        Ok((order, source)) => {
            watch.settled(&order);
            Ok(Sent {
                order,
                source,
                lifecycle,
                watch,
            })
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
    loop {
        let report = tokio::select! {
            biased;
            answered = &mut answer => return answered,
            report = watch.report() => report,
        };
        trades.extend(report.trade);
        let order = report.order;
        if order.status == OrderStatus::Rejected {
            continue;
        }
        if order.status.is_terminal() {
            let fills = order
                .executed_qty
                .and_then(|executed| fills_of(executed, trades));
            return Ok((ExchangeOrder { fills, ..order }, TransitionSource::Stream));
        }
        orders.note(lifecycle, &order, TransitionSource::Stream);
    }
}

/// `order` with its fills read back from the account's trades, where it
/// executed and what reported it carried none, as an order found by its
/// client ID does: a fee in the base asset comes off the position only
/// through them. The trades are read up to [`TRADE_READS`] times, until
/// they add up to what the order executed; where they never do, the order
/// is left as it was, and the entry records the gross quantity and stops
/// the run.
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
                    "the entry's trades could not be read"
                );
                continue;
            }
        };
        trades.retain(|trade| trade.order_id == order_id);
        let traded = traded(&trades);
        if let Some(fills) = fills_of(executed, trades) {
            return ExchangeOrder {
                fills: Some(fills),
                ..order
            };
        }
        warn!(
            order_id = order_id.as_str(),
            read,
            %executed,
            traded = ?traded,
            "the entry's trades do not add up to what it executed"
        );
    }
    order
}

/// The fills `trades` are, one order's, where they add up to all of the
/// `executed` it did.
fn fills_of(executed: Decimal, trades: Vec<AccountTrade>) -> Option<Vec<Fill>> {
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
