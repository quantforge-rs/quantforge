//! Limit orders and cancel-replace: a buy resting where it cannot fill,
//! read back and cancelled; each time in force; and a resting order
//! replaced through the exchange's cancel-replace, each half answered.

use rust_decimal::Decimal;

use super::Environment;
use super::rules::Sizing;
use super::support::{Anchor, Ctx, Fault, Verdict, client_order_id, ensure, free};
use crate::model::{
    CancelOrderRequest, CancelReplaceRequest, ExchangeOrder, LimitOrderRequest, OrderQueryRequest,
    OrderStatus, Side, SymbolRules, TimeInForce,
};
use crate::ports::{ExchangeErrorKind, ReplaceLeg, SignedConnectors};

/// A resting buy's price, as a share of the last close: below what the
/// market trades at while a check runs, and within the band an exchange
/// keeps a bid in around its average price.
const RESTING: Decimal = Decimal::from_parts(8, 0, 0, false, 1);

/// Where a cancel-replace moves the resting buy, as a share of the close.
const REPLACED: Decimal = Decimal::from_parts(75, 0, 0, false, 2);

/// A resting buy is worth this many times the minimum notional, so the
/// quantity's step and the price's tick, each rounded down, keep it above.
const NOTIONAL_MULTIPLE: u32 = 4;

pub(super) async fn limit_orders(ctx: &Ctx<'_>) -> Verdict {
    let signed = ctx.signed()?;
    let rules = ctx.rules().await?;
    let anchor = ctx.anchor().await?;
    let close = last_close(ctx).await?;
    let (price, quantity) = buy_at(&rules, close, RESTING)?;
    funded(ctx, &rules, price, quantity).await?;

    let id = client_order_id(&anchor, "rest");
    let placed = signed
        .trading
        .submit_limit_order(&buy(ctx, price, quantity, TimeInForce::Gtc, &id))
        .await
        .map_err(|err| ctx.unexpected("placing the resting buy", err))?;
    // From here on the buy is cancelled, whatever the checks in between
    // find.
    let mut steps = vec!["place"];
    let checked = resting(ctx, signed, &placed, &id, &mut steps).await;
    if checked.is_err() {
        withdraw(ctx, signed, &placed).await;
    }
    checked?;

    for (time_in_force, tag) in [(TimeInForce::Ioc, "ioc"), (TimeInForce::Fok, "fok")] {
        let id = client_order_id(&anchor, tag);
        let order = signed
            .trading
            .submit_limit_order(&buy(ctx, price, quantity, time_in_force, &id))
            .await
            .map_err(|err| ctx.unexpected(&format!("placing the {tag} buy"), err))?;
        expired(ctx, &order, time_in_force)?;
        steps.push(tag);
    }
    Ok(Some(format!("ran: {}", steps.join(", "))))
}

/// Everything the check asks of a resting buy, ending with its cancel.
async fn resting(
    ctx: &Ctx<'_>,
    signed: SignedConnectors<'_>,
    placed: &ExchangeOrder,
    id: &str,
    steps: &mut Vec<&'static str>,
) -> Result<(), Fault> {
    rests(ctx, placed, id, "placed")?;
    let order_id = placed
        .order_id
        .clone()
        .ok_or_else(|| Fault::failed("the resting buy reported no order id"))?;
    let symbol = &ctx.target.symbol;
    let by_order_id = query(ctx, signed, Some(&order_id), None, "the resting buy").await?;
    rests(ctx, &by_order_id, id, "looked up by order id")?;
    steps.push("query by order id");
    let by_client_id = query(ctx, signed, None, Some(id), "the resting buy").await?;
    rests(ctx, &by_client_id, id, "looked up by client order id")?;
    steps.push("query by client order id");

    let open = signed
        .trading
        .open_orders(Some(symbol))
        .await
        .map_err(|err| ctx.unexpected("listing the open orders", err))?;
    ensure!(
        open.iter()
            .any(|order| order.order_id.as_ref() == Some(&order_id)),
        "the resting buy {order_id} is not listed among the open orders"
    );
    steps.push("open orders");

    let cancelled = signed
        .trading
        .cancel_order(&CancelOrderRequest {
            symbol: symbol.clone(),
            order_id: None,
            client_order_id: Some(id.to_string()),
        })
        .await
        .map_err(|err| ctx.unexpected("cancelling the resting buy by client order id", err))?;
    ensure!(
        cancelled.status == OrderStatus::Canceled && cancelled.order_id.as_ref() == Some(&order_id),
        "cancelling the resting buy came back as order {:?} {}, not {order_id} CANCELED",
        cancelled.order_id,
        cancelled.status.as_str()
    );
    steps.push("cancel");
    let after = query(ctx, signed, Some(&order_id), None, "the cancelled buy").await?;
    ensure!(
        after.status == OrderStatus::Canceled,
        "the cancelled buy reads back {}, not CANCELED",
        after.status.as_str()
    );
    steps.push("read back cancelled");
    Ok(())
}

pub(super) async fn cancel_replace(ctx: &Ctx<'_>) -> Verdict {
    let signed = ctx.signed()?;
    let rules = ctx.rules().await?;
    let anchor = ctx.anchor().await?;
    let close = last_close(ctx).await?;
    let (price, quantity) = buy_at(&rules, close, RESTING)?;
    let (new_price, new_quantity) = buy_at(&rules, close, REPLACED)?;
    funded(ctx, &rules, price, quantity).await?;

    let placed = signed
        .trading
        .submit_limit_order(&buy(
            ctx,
            price,
            quantity,
            TimeInForce::Gtc,
            &client_order_id(&anchor, "old"),
        ))
        .await
        .map_err(|err| ctx.unexpected("placing the buy to replace", err))?;
    let replaced = replace(ctx, signed, &placed, new_price, new_quantity, &anchor).await;
    if replaced.is_err() {
        // Whatever the check found, nothing it placed is left resting.
        withdraw(ctx, signed, &placed).await;
        let _ = cancel_by_client_id(ctx, signed, &client_order_id(&anchor, "new")).await;
    }
    replaced
}

/// Replaces `placed` and checks each half; then replaces it again, now
/// that it is cancelled, and checks that nothing was placed.
async fn replace(
    ctx: &Ctx<'_>,
    signed: SignedConnectors<'_>,
    placed: &ExchangeOrder,
    price: Decimal,
    quantity: Decimal,
    anchor: &Anchor,
) -> Verdict {
    rests(ctx, placed, &client_order_id(anchor, "old"), "placed")?;
    let order_id = placed
        .order_id
        .clone()
        .ok_or_else(|| Fault::failed("the buy to replace reported no order id"))?;
    let new_id = client_order_id(anchor, "new");
    let outcome = signed
        .trading
        .cancel_replace_order(&CancelReplaceRequest {
            cancel: CancelOrderRequest {
                symbol: ctx.target.symbol.clone(),
                order_id: Some(order_id.clone()),
                client_order_id: None,
            },
            replacement: buy(ctx, price, quantity, TimeInForce::Gtc, &new_id),
        })
        .await
        .map_err(|err| ctx.unexpected("cancel-replacing the resting buy", err))?;
    let cancelled = outcome.cancel.done().ok_or_else(|| {
        Fault::Failed(format!(
            "the cancel-replace's cancel came back {:?}, not done",
            outcome.cancel
        ))
    })?;
    ensure!(
        cancelled.status == OrderStatus::Canceled && cancelled.order_id.as_ref() == Some(&order_id),
        "the cancel-replace's cancel came back as order {:?} {}, not {order_id} CANCELED",
        cancelled.order_id,
        cancelled.status.as_str()
    );
    let new_order = outcome.new_order.done().ok_or_else(|| {
        Fault::Failed(format!(
            "the new order was not placed, though its cancel was done: {:?}",
            outcome.new_order
        ))
    })?;
    rests(ctx, new_order, &new_id, "placed by the cancel-replace")?;
    let old = query(ctx, signed, Some(&order_id), None, "the replaced buy").await?;
    ensure!(
        old.status == OrderStatus::Canceled,
        "the replaced buy reads back {}, not CANCELED",
        old.status.as_str()
    );
    let new = query(ctx, signed, None, Some(&new_id), "the new buy").await?;
    rests(ctx, &new, &new_id, "looked up by client order id")?;

    // The order is cancelled now: a second cancel-replace fails its cancel,
    // and never tries its new order.
    let never_id = client_order_id(anchor, "never");
    let again = signed
        .trading
        .cancel_replace_order(&CancelReplaceRequest {
            cancel: CancelOrderRequest {
                symbol: ctx.target.symbol.clone(),
                order_id: Some(order_id.clone()),
                client_order_id: None,
            },
            replacement: buy(ctx, price, quantity, TimeInForce::Gtc, &never_id),
        })
        .await
        .map_err(|err| ctx.unexpected("cancel-replacing the cancelled buy", err))?;
    ensure!(
        matches!(again.cancel, ReplaceLeg::Failed { .. })
            && matches!(again.new_order, ReplaceLeg::NotAttempted),
        "cancel-replacing the cancelled buy came back with its cancel {:?} and its new order \
         {:?}; the cancel must fail, and the new order never be tried",
        again.cancel,
        again.new_order
    );
    let never = signed
        .trading
        .query_order(&OrderQueryRequest {
            symbol: ctx.target.symbol.clone(),
            order_id: None,
            client_order_id: Some(never_id),
        })
        .await;
    ctx.expect_kind(
        "looking up the new order of the failed cancel-replace",
        never,
        ExchangeErrorKind::UnknownOrder,
    )?;

    let withdrawn = cancel_by_client_id(ctx, signed, &new_id).await?;
    ensure!(
        withdrawn.status == OrderStatus::Canceled,
        "cancelling the new buy came back {}, not CANCELED",
        withdrawn.status.as_str()
    );
    Ok(Some(
        "ran: place, cancel-replace, read both back, cancel-replace a cancelled order, cancel"
            .to_string(),
    ))
}

/// The close of the newest candle: what the resting prices hang from.
async fn last_close(ctx: &Ctx<'_>) -> Result<Decimal, Fault> {
    let latest = ctx.klines(None, None, Some(1)).await?;
    latest
        .last()
        .map(|candle| candle.close)
        .ok_or_else(|| Fault::failed("the exchange returned no candle to price a resting buy"))
}

/// A buy at `share` of `close`, worth the check's multiple of the minimum
/// notional, fitted to the rules.
fn buy_at(
    rules: &SymbolRules,
    close: Decimal,
    share: Decimal,
) -> Result<(Decimal, Decimal), Fault> {
    let sizing = Sizing::from_rules(rules)?;
    let price = close
        .checked_mul(share)
        .ok_or_else(|| Fault::failed("the resting price overflows"))?;
    let worth = sizing
        .min_notional
        .checked_mul(Decimal::from(NOTIONAL_MULTIPLE))
        .ok_or_else(|| Fault::failed("the minimum notional overflows when multiplied"))?;
    let quantity = rules.quantity_bought(worth, price).ok_or_else(|| {
        Fault::failed(format!("no quantity of {worth} at {price} fits a decimal"))
    })?;
    rules
        .limit_order(Side::Buy, price, quantity)
        .map_err(|breach| Fault::failed(breach.worded("resting buy")))
}

/// Inconclusive where the account cannot fund the resting buy.
pub(super) async fn funded(
    ctx: &Ctx<'_>,
    rules: &SymbolRules,
    price: Decimal,
    quantity: Decimal,
) -> Result<(), Fault> {
    let worth = price
        .checked_mul(quantity)
        .ok_or_else(|| Fault::failed("the resting buy's worth overflows"))?;
    let held = free(&ctx.balances().await?, &rules.quote_asset);
    if held < worth {
        return Err(Fault::Inconclusive(format!(
            "the account holds {held} {}; the check rests a buy worth {worth}",
            rules.quote_asset
        )));
    }
    Ok(())
}

fn buy(
    ctx: &Ctx<'_>,
    price: Decimal,
    quantity: Decimal,
    time_in_force: TimeInForce,
    id: &str,
) -> LimitOrderRequest {
    LimitOrderRequest {
        symbol: ctx.target.symbol.clone(),
        side: Side::Buy,
        quantity,
        price,
        time_in_force,
        new_client_order_id: Some(id.to_string()),
    }
}

/// Passes when `order` is the resting buy `id` names, unfilled. A live
/// book that filled it says nothing about the connector.
fn rests(ctx: &Ctx<'_>, order: &ExchangeOrder, id: &str, how: &str) -> Result<(), Fault> {
    ensure!(
        order.symbol == ctx.target.symbol && order.side == Side::Buy,
        "the resting buy {how} came back as a {} on {}",
        order.side.as_str(),
        order.symbol
    );
    ensure!(
        order.order_type.eq_ignore_ascii_case("LIMIT"),
        "the resting buy {how} came back as a {} order",
        order.order_type
    );
    ensure!(
        order.client_order_id.as_deref() == Some(id),
        "the resting buy {how} came back with client order id {:?}, not {id}",
        order.client_order_id
    );
    let unfilled = order.executed_qty == Some(Decimal::ZERO);
    if order.status == OrderStatus::New && unfilled {
        return Ok(());
    }
    let reason = format!(
        "the resting buy {how} came back {} with {:?} executed, not resting",
        order.status.as_str(),
        order.executed_qty
    );
    let filled = matches!(
        order.status,
        OrderStatus::Filled | OrderStatus::PartiallyFilled
    );
    Err(if ctx.target.environment == Environment::Live && filled {
        Fault::Inconclusive(reason)
    } else {
        Fault::Failed(reason)
    })
}

/// Passes when `order`, an immediate buy below the market, expired with
/// nothing filled.
fn expired(ctx: &Ctx<'_>, order: &ExchangeOrder, time_in_force: TimeInForce) -> Result<(), Fault> {
    if order.status == OrderStatus::Expired && order.executed_qty == Some(Decimal::ZERO) {
        return Ok(());
    }
    let reason = format!(
        "the {time_in_force} buy below the market came back {} with {:?} executed, not expired \
         unfilled",
        order.status.as_str(),
        order.executed_qty
    );
    let filled = order.executed_qty.is_some_and(|qty| qty > Decimal::ZERO);
    Err(if ctx.target.environment == Environment::Live && filled {
        Fault::Inconclusive(reason)
    } else {
        Fault::Failed(reason)
    })
}

pub(super) async fn query(
    ctx: &Ctx<'_>,
    signed: SignedConnectors<'_>,
    order_id: Option<&crate::model::VenueOrderId>,
    client_order_id: Option<&str>,
    what: &str,
) -> Result<ExchangeOrder, Fault> {
    signed
        .trading
        .query_order(&OrderQueryRequest {
            symbol: ctx.target.symbol.clone(),
            order_id: order_id.cloned(),
            client_order_id: client_order_id.map(str::to_string),
        })
        .await
        .map_err(|err| ctx.unexpected(&format!("looking up {what}"), err))
}

async fn cancel_by_client_id(
    ctx: &Ctx<'_>,
    signed: SignedConnectors<'_>,
    id: &str,
) -> Result<ExchangeOrder, Fault> {
    signed
        .trading
        .cancel_order(&CancelOrderRequest {
            symbol: ctx.target.symbol.clone(),
            order_id: None,
            client_order_id: Some(id.to_string()),
        })
        .await
        .map_err(|err| ctx.unexpected(&format!("cancelling {id}"), err))
}

/// Cancels `placed` where it may still rest, and leaves it be where the
/// exchange says it does not: a check that failed cleans up after itself,
/// and its fault is what it reports.
pub(super) async fn withdraw(ctx: &Ctx<'_>, signed: SignedConnectors<'_>, placed: &ExchangeOrder) {
    let Some(order_id) = placed.order_id.clone() else {
        return;
    };
    let cancel = signed
        .trading
        .cancel_order(&CancelOrderRequest {
            symbol: ctx.target.symbol.clone(),
            order_id: Some(order_id),
            client_order_id: None,
        })
        .await;
    if let Err(err) = cancel
        && err.kind() != ExchangeErrorKind::UnknownOrder
    {
        tracing::warn!(error = %err, "a conformance check could not cancel the buy it rested");
    }
}
