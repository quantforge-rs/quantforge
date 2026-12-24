//! What the account holds, beside a run's position: at least that much of
//! the base asset, but for dust, and no sell since the run's entry that the
//! order journal does not know of. The account may hold more than the run
//! does, so that it still covers the position does not say that nobody sold
//! what the run holds.

use std::collections::HashSet;

use rust_decimal::Decimal;

use super::orders::{NAMED, order_flag};
use super::{Compared, Reconciler};
use crate::EngineError;
use crate::{
    AccountTrade, AssetBalance, Drift, DriftAction, DriftClass, DriftOrder, ExchangeErrorKind,
    ExchangeOrder, OrderQueryRequest, Side, SpotClientOrderId, TimestampMs, VenueOrderId,
    ms_to_rfc3339,
};

/// How many of the orders that sold since a run's entry, and that the order
/// journal does not hold, are looked up at most, the newest first, until
/// [`NAMED`] of them are to be named: each is a request, and `monitor watch`
/// makes them at each report.
const LOOKUPS: usize = 2 * NAMED;

/// Where an account does not hold what a run's position says.
pub(super) struct Held {
    pub(super) drifts: Vec<Drift>,
    /// Whether the account holds too little, which a read of it a moment
    /// later may correct.
    pub(super) unsure: bool,
}

/// An order that sold since a run's entry.
#[derive(Debug, PartialEq)]
pub(super) struct Sold {
    pub(super) order_id: VenueOrderId,
    pub(super) qty: Decimal,
    /// When it sold last.
    pub(super) time_ms: TimestampMs,
}

impl Reconciler<'_> {
    /// Where `balances`, what the account holds, and `trades`, its latest on
    /// the run's market, do not cover the position of `run`. `known` are the
    /// orders the journal holds.
    pub(super) async fn holdings(
        &self,
        run: Compared<'_>,
        known: &HashSet<&VenueOrderId>,
        balances: &[AssetBalance],
        trades: &[AccountTrade],
    ) -> Result<Held, EngineError> {
        let short = shortfall(run, balances);
        let unsure = short.is_some();
        let mut drifts: Vec<Drift> = short.into_iter().collect();
        let Some(entered_ms) = run.state.position.entry_time_ms else {
            return Ok(Held { drifts, unsure });
        };
        if trades.len() >= Self::TRADES && trades.iter().all(|trade| trade.time_ms > entered_ms) {
            drifts.push(cut_short(run, entered_ms));
        }
        let sold = sold_since(entered_ms, trades, known);
        let (mut asked, mut named) = (0, 0);
        for sold in sold.iter().take(LOOKUPS) {
            if named == NAMED {
                break;
            }
            asked += 1;
            if let Some(drift) = self.unknown_sell(run, sold).await? {
                named += 1;
                drifts.push(drift);
            }
        }
        if sold.len() > asked {
            drifts.push(unseen_sells(run, sold.len() - asked));
        }
        Ok(Held { drifts, unsure })
    }

    /// `sold`, where it may have sold what the run holds: an order that
    /// neither the journal holds nor QuantForge sent for anyone else, such as
    /// a run of another store. The account's trades carry no client ID, so
    /// the exchange is asked for the order.
    async fn unknown_sell(
        &self,
        run: Compared<'_>,
        sold: &Sold,
    ) -> Result<Option<Drift>, EngineError> {
        let query = OrderQueryRequest {
            symbol: run.scope.symbol.clone(),
            order_id: Some(sold.order_id.clone()),
            client_order_id: None,
        };
        let order = match self.venue.trading.query_order(&query).await {
            Ok(order) => Some(order),
            Err(error) if error.kind() == ExchangeErrorKind::UnknownOrder => None,
            Err(error) => return Err(error.into()),
        };
        if let Some(order) = &order {
            let anothers = order
                .client_order_id
                .as_deref()
                .is_some_and(|id| SpotClientOrderId::is_anothers(id, &run.state.run_id));
            if anothers || self.holds(run.scope, order)? {
                return Ok(None);
            }
        }
        Ok(Some(sell_drift(run, sold, order.as_ref())))
    }
}

/// The orders that sold in `trades` at `entered_ms` or later and are not
/// among `known`, the one that sold last first.
pub(super) fn sold_since(
    entered_ms: TimestampMs,
    trades: &[AccountTrade],
    known: &HashSet<&VenueOrderId>,
) -> Vec<Sold> {
    let mut sold: Vec<Sold> = Vec::new();
    for trade in trades {
        if trade.side != Side::Sell || trade.time_ms < entered_ms || known.contains(&trade.order_id)
        {
            continue;
        }
        match sold.iter_mut().find(|sold| sold.order_id == trade.order_id) {
            Some(sold) => {
                sold.qty = sold.qty.saturating_add(trade.qty);
                sold.time_ms = sold.time_ms.max(trade.time_ms);
            }
            None => sold.push(Sold {
                order_id: trade.order_id.clone(),
                qty: trade.qty,
                time_ms: trade.time_ms,
            }),
        }
    }
    sold.sort_by_key(|sold| std::cmp::Reverse(sold.time_ms));
    sold
}

/// The account holds less of the base asset than the position of `run`, by
/// more than dust. A close sells what the account has free, and what it
/// lacks stays in the run's record, over which the run halts again.
fn shortfall(run: Compared<'_>, balances: &[AssetBalance]) -> Option<Drift> {
    let (symbol, run_id) = (&run.scope.symbol, &run.state.run_id);
    let base = &run.rules.base_asset;
    let position = run.state.position.qty;
    let (free, locked) = balances
        .iter()
        .find(|balance| balance.asset.eq_ignore_ascii_case(base))
        .map_or((Decimal::ZERO, Decimal::ZERO), |balance| {
            (balance.free, balance.locked)
        });
    let missing = position.saturating_sub(free).saturating_sub(locked);
    if missing <= Decimal::ZERO || run.rules.is_dust(missing) {
        return None;
    }
    Some(Drift {
        class: DriftClass::PositionMismatch,
        action: DriftAction::Halt,
        order: None,
        detail: format!(
            "the run's position is {position} {base}, but the account holds {free} {base} free \
             and {locked} locked"
        ),
        remedy: Some(format!(
            "see what moved it with `monitor trades --symbol {symbol}`; then put it back, or sell \
             what the account still has of it with `trade close --symbol {symbol} --run-id \
             {run_id} --yes` and start a new run, under another --run-id, since this one halts \
             again over the rest"
        )),
    })
}

fn sell_drift(run: Compared<'_>, sold: &Sold, order: Option<&ExchangeOrder>) -> Drift {
    let symbol = &run.scope.symbol;
    let named = match order {
        Some(order) => DriftOrder::reported(order),
        None => DriftOrder {
            client_order_id: None,
            venue_order_id: Some(sold.order_id.clone()),
            side: Side::Sell,
            status: None,
            executed_qty: Some(sold.qty),
        },
    };
    let flag = order.map_or(format!("--order-id {}", sold.order_id), order_flag);
    Drift {
        class: DriftClass::OrderUnknown,
        action: DriftAction::Halt,
        detail: format!(
            "{named} sold {} {} at {}, since the run's entry, and the order journal does not \
             hold it: what it sold may be the run's",
            sold.qty,
            run.rules.base_asset,
            ms_to_rfc3339(sold.time_ms)
        ),
        order: Some(named),
        remedy: Some(format!(
            "where it was not, have the journal hold it with `monitor order-history --symbol \
             {symbol} {flag}`, and start the run again; where it was, start a new run, under \
             another --run-id, with nothing held"
        )),
    }
}

/// More orders sold since the entry than are looked up.
fn unseen_sells(run: Compared<'_>, count: usize) -> Drift {
    Drift {
        class: DriftClass::OrderUnknown,
        action: DriftAction::Note,
        order: None,
        detail: format!(
            "{count} more orders sold {} since the run's entry that the order journal does not \
             hold, and were not looked up",
            run.rules.base_asset
        ),
        remedy: None,
    }
}

/// The trades read do not reach back to the entry.
fn cut_short(run: Compared<'_>, entered_ms: TimestampMs) -> Drift {
    Drift {
        class: DriftClass::OrderUnknown,
        action: DriftAction::Note,
        order: None,
        detail: format!(
            "the account's latest {} trades on {} do not reach back to the run's entry at {}, so \
             a sell between them that the order journal does not hold is not known",
            Reconciler::TRADES,
            run.scope.symbol,
            ms_to_rfc3339(entered_ms)
        ),
        remedy: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VenueTradeId;
    use crate::engine::live::reconcile::tests::{decimal, order_id, symbol};

    // Each trade is a fill, and what it is of may have several.
    #[test]
    fn what_sold_since_an_entry_is_each_order_once_the_newest_first() {
        let trade = |id: &str, side, qty: &str, time_ms| AccountTrade {
            symbol: symbol(),
            trade_id: VenueTradeId::new("1").expect("a trade ID"),
            order_id: order_id(id),
            side,
            price: Decimal::from(10_000),
            qty: decimal(qty),
            quote_qty: Decimal::from(100),
            commission: Decimal::ZERO,
            commission_asset: None,
            time_ms,
        };
        let trades = [
            trade("before", Side::Sell, "9", 999),
            trade("1", Side::Sell, "0.1", 1_000),
            trade("bought", Side::Buy, "9", 1_500),
            trade("2", Side::Sell, "0.2", 2_000),
            trade("known", Side::Sell, "9", 2_500),
            trade("1", Side::Sell, "0.3", 3_000),
        ];
        let known = order_id("known");
        let sold = |id: &str, qty: &str, time_ms| Sold {
            order_id: order_id(id),
            qty: decimal(qty),
            time_ms,
        };
        assert_eq!(
            sold_since(1_000, &trades, &[&known].into()),
            [sold("1", "0.4", 3_000), sold("2", "0.2", 2_000)]
        );
    }
}
