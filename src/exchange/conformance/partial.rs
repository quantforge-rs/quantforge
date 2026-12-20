//! A limit buy that fills in part: placed at the best ask for more than the
//! ask offers, it takes what the ask offered and rests with the rest. It
//! reads back partly filled, is cancelled keeping what it filled, and what
//! it bought is sold back. Each report of it moves one lifecycle
//! ([`OrderLifecycle`]), whose rows carry the order's totals, and the
//! average price they come to, exactly. A buy whose answer is lost, or
//! whose request fails in a way no adapter classified, is looked up by its
//! client order id, never placed again, and settled where the lookup finds
//! it; where none does, the check fails naming that id. One that its
//! cancel leaves resting fails the check.
//!
//! The buy takes the whole best ask, so the target's market is one whose
//! best ask the account can afford. A book whose best ask is worth too
//! little to sell back or more than the account holds, or one that moves
//! before the buy arrives, is read again a few times before the check
//! calls it inconclusive. A replay reads every book as it was recorded, so
//! it tries as often as the recording did.

use std::time::Duration;

use rust_decimal::Decimal;

use super::Environment;
use super::limits::{funded, query, withdraw};
use super::orders::{both, sell_back};
use super::rules::Sizing;
use super::support::{Ctx, Fault, Verdict, client_order_id, ensure};
use crate::model::{
    CancelOrderRequest, ExchangeOrder, LimitOrderRequest, OrderLifecycle, OrderReport, OrderStatus,
    OrderSubject, OrderTransition, Side, SymbolRules, TimeInForce, TopOfBook, TransitionSource,
};
use crate::ports::{ExchangeErrorKind, Lookup, SignedConnectors, submit_once};

/// How many times the check reads the book and tries its buy before it
/// calls the book inconclusive.
const ATTEMPTS: usize = 6;

/// How long the check waits, live, before it reads the book again.
const BOOK_PAUSE: Duration = Duration::from_secs(2);

/// What the best ask offers must be worth this many times the minimum
/// notional, so that what the buy takes of it can be sold back; and the buy
/// asks for as much again beyond it, which rests.
const NOTIONAL_MULTIPLE: u32 = 4;

/// When the lifecycle's rows are recorded: never, since the check reads
/// them and stores none.
const CHECKED: crate::TimestampMs = 0;

/// What one try came to.
enum Placed {
    /// The buy filled in part and passed every step named.
    Partly(Vec<&'static str>),
    /// The book could not be used, or moved before the buy arrived: why.
    /// The check reads it again.
    Missed(String),
}

pub(super) async fn partial_fill(ctx: &Ctx<'_>) -> Verdict {
    let signed = ctx.signed()?;
    let rules = ctx.rules().await?;
    let worth = Sizing::from_rules(&rules)?
        .min_notional
        .checked_mul(Decimal::from(NOTIONAL_MULTIPLE))
        .ok_or_else(|| Fault::failed("the minimum notional overflows when multiplied"))?;
    let mut missed = Vec::new();
    for tried in 1..=ATTEMPTS {
        if tried > 1 && ctx.target.environment == Environment::Live {
            tokio::time::sleep(BOOK_PAUSE).await;
        }
        match attempt(ctx, signed, &rules, worth).await? {
            Placed::Partly(steps) => {
                return Ok(Some(format!(
                    "ran on try {tried} of {ATTEMPTS}: {}",
                    steps.join(", ")
                )));
            }
            Placed::Missed(why) => missed.push(why),
        }
    }
    Err(Fault::Inconclusive(format!(
        "no buy filled in part in {ATTEMPTS} tries: {}",
        missed.join("; ")
    )))
}

/// Reads the book, places the buy, checks it, and settles it, whatever the
/// checks find: once nothing of it rests, what it bought is sold back, and
/// a buy that still rests fails the check.
async fn attempt(
    ctx: &Ctx<'_>,
    signed: SignedConnectors<'_>,
    rules: &SymbolRules,
    worth: Decimal,
) -> Result<Placed, Fault> {
    let anchor = ctx.anchor().await?;
    let book = ctx
        .market_data
        .top_of_book(&ctx.target.symbol)
        .await
        .map_err(|err| ctx.unexpected("reading the best bid and ask", err))?;
    let (price, quantity) = match sized(ctx, rules, &book, worth) {
        Ok(order) => order,
        Err(Fault::Inconclusive(why)) => return Ok(Placed::Missed(why)),
        Err(fault) => return Err(fault),
    };
    match funded(ctx, rules, price, quantity).await {
        Ok(()) => {}
        Err(Fault::Inconclusive(why)) => return Ok(Placed::Missed(why)),
        Err(fault) => return Err(fault),
    }

    let id = client_order_id(&anchor, "part");
    let subject = OrderSubject {
        exchange: ctx.market_data.exchange_id(),
        environment: None,
        account: None,
        run_id: None,
        symbol: ctx.target.symbol.clone(),
        side: Side::Buy,
        order_type: "LIMIT".to_string(),
        client_order_id: id.clone(),
    };
    let (mut lifecycle, _) = OrderLifecycle::requested(subject, CHECKED);
    let request = LimitOrderRequest {
        symbol: ctx.target.symbol.clone(),
        side: Side::Buy,
        quantity,
        price,
        time_in_force: TimeInForce::Gtc,
        new_client_order_id: Some(id.clone()),
    };
    // A buy whose answer is lost may rest all the same: it is looked up by
    // its client order id, never placed again, and settled as any other.
    // So is one whose request failed in a way no adapter classified, once.
    let placed = match submit_once(
        signed.trading,
        &ctx.target.symbol,
        &id,
        Lookup::PROPAGATION,
        signed.trading.submit_limit_order(&request),
    )
    .await
    {
        Ok(placed) => placed,
        Err(err) if err.kind() == ExchangeErrorKind::Other => {
            match query(ctx, signed, None, Some(&id), "the buy whose request failed").await {
                Ok(found) => found,
                Err(_) => {
                    return Err(unsettled(
                        ctx.unexpected("placing the buy at the best ask", err),
                        &id,
                    ));
                }
            }
        }
        Err(err) => return Err(ctx.unexpected("placing the buy at the best ask", err)),
    };

    let mut last = placed;
    let checked = partly(ctx, signed, &mut lifecycle, &mut last, &id, price, quantity).await;
    let settled = settle(ctx, signed, rules, &anchor, &last).await;
    match (checked, settled) {
        (Ok(mut placed), Ok(())) => {
            if let Placed::Partly(steps) = &mut placed {
                steps.push("sell back");
            }
            Ok(placed)
        }
        (Err(fault), Ok(())) | (Ok(_), Err(fault)) => Err(fault),
        (Err(first), Err(then)) => Err(both(first, then)),
    }
}

/// `fault`, saying that nothing of the buy `id` was settled, since no lookup
/// found it, though it may rest all the same.
fn unsettled(fault: Fault, id: &str) -> Fault {
    let note = format!(
        "; no buy was found by its client order id {id}, so nothing of it was settled: look it \
         up by that id, and cancel it and sell what it bought, at the exchange"
    );
    match fault {
        Fault::Failed(reason) => Fault::Failed(reason + &note),
        Fault::Inconclusive(reason) => Fault::Inconclusive(reason + &note),
    }
}

/// The buy's price, the best ask's, and its quantity: what the ask offers
/// and as much again as `worth` buys, fitted to the rules.
fn sized(
    ctx: &Ctx<'_>,
    rules: &SymbolRules,
    book: &TopOfBook,
    worth: Decimal,
) -> Result<(Decimal, Decimal), Fault> {
    ensure!(
        book.symbol == ctx.target.symbol,
        "the best bid and ask of {} came back for {}",
        ctx.target.symbol,
        book.symbol
    );
    ensure!(
        book.bid_price >= Decimal::ZERO
            && book.bid_qty >= Decimal::ZERO
            && book.ask_price >= Decimal::ZERO
            && book.ask_qty >= Decimal::ZERO,
        "the book came back with a negative price or quantity: {book:?}"
    );
    ensure!(
        book.bid_price.is_zero() || book.ask_price.is_zero() || book.bid_price <= book.ask_price,
        "the best bid {} is above the best ask {}",
        book.bid_price,
        book.ask_price
    );
    let (price, offered) = (book.ask_price, book.ask_qty);
    let offered_worth = price
        .checked_mul(offered)
        .ok_or_else(|| Fault::failed("the best ask's worth overflows"))?;
    if offered_worth < worth {
        return Err(Fault::Inconclusive(format!(
            "the best ask offers {offered} at {price}, worth {offered_worth}; the check takes one \
             worth {worth} or more, so that what fills can be sold back"
        )));
    }
    let more = rules.quantity_bought(worth, price).ok_or_else(|| {
        Fault::failed(format!("no quantity of {worth} at {price} fits a decimal"))
    })?;
    let wanted = offered
        .checked_add(more)
        .ok_or_else(|| Fault::failed("the buy's quantity overflows"))?;
    let (price, quantity) = rules
        .limit_order(Side::Buy, price, wanted)
        .map_err(|breach| {
            Fault::Inconclusive(format!(
                "a buy of the best ask's {offered} and {more} more is not one order: {}",
                breach.worded("buy")
            ))
        })?;
    ensure!(
        quantity > offered && price == book.ask_price,
        "the rules fit a buy of {wanted} at {} to {quantity} at {price}, which the best ask's \
         {offered} fills whole",
        book.ask_price
    );
    Ok((price, quantity))
}

/// Everything the check asks of the buy, `last` its latest report: placed
/// partly filled, read back so, cancelled keeping its fills, and read back
/// cancelled, each report moving `lifecycle` as the journal would.
async fn partly(
    ctx: &Ctx<'_>,
    signed: SignedConnectors<'_>,
    lifecycle: &mut OrderLifecycle,
    last: &mut ExchangeOrder,
    id: &str,
    price: Decimal,
    quantity: Decimal,
) -> Result<Placed, Fault> {
    let mut steps = vec!["place at the best ask"];
    same_buy(ctx, last, id, "placed")?;
    if last.status != OrderStatus::PartiallyFilled {
        // A book that moved between its read and the buy says nothing
        // about the connector.
        return Ok(Placed::Missed(format!(
            "the buy came back {} with {:?} executed, not partly filled",
            last.status.as_str(),
            last.executed_qty
        )));
    }
    let filled = executed(last, "placed")?;
    ensure!(
        filled < quantity,
        "the buy came back partly filled with {filled} executed, all of its {quantity}"
    );
    let placed = moved(lifecycle, last, TransitionSource::Answer, "placed")?;
    averaged(&placed, price, "placed")?;
    steps.push("partly filled");

    let found = query(ctx, signed, None, Some(id), "the partly filled buy").await?;
    same_buy(ctx, &found, id, "looked up by client order id")?;
    let more = executed(&found, "looked up")?;
    ensure!(
        more >= filled,
        "the buy looked up reports {more} executed, less than the {filled} it had filled"
    );
    if found.status != OrderStatus::PartiallyFilled {
        // The rest may have filled since; nothing is then left to cancel.
        let why = format!(
            "the buy looked up came back {} with {more} executed, not partly filled",
            found.status.as_str()
        );
        *last = found;
        return Ok(Placed::Missed(why));
    }
    if let Some(row) = lifecycle
        .apply(&OrderReport::of(&found), TransitionSource::Query, CHECKED)
        .map_err(|error| Fault::Failed(error.to_string()))?
    {
        averaged(&row, price, "looked up")?;
    }
    *last = found;
    steps.push("read back partly filled");

    let cancel = signed
        .trading
        .cancel_order(&CancelOrderRequest {
            symbol: ctx.target.symbol.clone(),
            order_id: None,
            client_order_id: Some(id.to_string()),
        })
        .await;
    let cancelled = match cancel {
        Ok(cancelled) => cancelled,
        Err(err) if err.kind() == ExchangeErrorKind::UnknownOrder => {
            // The rest may have filled between the lookup and the cancel,
            // and a filled order is no longer open to cancel.
            let found = query(
                ctx,
                signed,
                last.order_id.as_ref(),
                None,
                "the buy the cancel missed",
            )
            .await?;
            if found.status != OrderStatus::Filled {
                return Err(ctx.unexpected("cancelling the partly filled buy", err));
            }
            *last = found;
            return Ok(Placed::Missed(format!(
                "the buy filled before its cancel arrived, which failed as {}: {err}",
                err.kind()
            )));
        }
        Err(err) => return Err(ctx.unexpected("cancelling the partly filled buy", err)),
    };
    same_buy(ctx, &cancelled, id, "cancelled")?;
    ensure!(
        cancelled.status == OrderStatus::Canceled && cancelled.order_id == last.order_id,
        "cancelling the partly filled buy came back as order {:?} {}, not {:?} CANCELED",
        cancelled.order_id,
        cancelled.status.as_str(),
        last.order_id
    );
    let kept = executed(&cancelled, "cancelled")?;
    ensure!(
        kept >= more,
        "the cancelled buy reports {kept} executed, less than the {more} it had filled"
    );
    let ended = moved(lifecycle, &cancelled, TransitionSource::Answer, "cancelled")?;
    averaged(&ended, price, "cancelled")?;
    *last = cancelled;
    steps.push("cancel keeps its fills");

    let after = query(
        ctx,
        signed,
        last.order_id.as_ref(),
        None,
        "the cancelled buy",
    )
    .await?;
    ensure!(
        after.status == OrderStatus::Canceled
            && after.executed_qty == last.executed_qty
            && after.cumulative_quote_qty == last.cumulative_quote_qty,
        "the cancelled buy reads back {} with {:?} executed for {:?}, not CANCELED with {:?} for \
         {:?}",
        after.status.as_str(),
        after.executed_qty,
        after.cumulative_quote_qty,
        last.executed_qty,
        last.cumulative_quote_qty
    );
    let again = lifecycle
        .apply(&OrderReport::of(&after), TransitionSource::Query, CHECKED)
        .map_err(|error| Fault::Failed(error.to_string()))?;
    ensure!(
        again.is_none(),
        "the cancelled buy read back moves its lifecycle again: {again:?}"
    );
    *last = after;
    steps.push("read back cancelled");
    Ok(Placed::Partly(steps))
}

/// Passes when `order` is the buy `id` names, on the target's symbol.
fn same_buy(ctx: &Ctx<'_>, order: &ExchangeOrder, id: &str, how: &str) -> Result<(), Fault> {
    ensure!(
        order.symbol == ctx.target.symbol
            && order.side == Side::Buy
            && order.order_type.eq_ignore_ascii_case("LIMIT"),
        "the buy {how} came back as a {} {} on {}",
        order.order_type,
        order.side.as_str(),
        order.symbol
    );
    ensure!(
        order.client_order_id.as_deref() == Some(id),
        "the buy {how} came back with client order id {:?}, not {id}",
        order.client_order_id
    );
    Ok(())
}

/// What `order` reports executed, which a partly filled order has.
fn executed(order: &ExchangeOrder, how: &str) -> Result<Decimal, Fault> {
    let executed = order
        .executed_qty
        .ok_or_else(|| Fault::Failed(format!("the buy {how} reported no executed quantity")))?;
    ensure!(
        executed > Decimal::ZERO,
        "the buy {how} came back {} with nothing executed",
        order.status.as_str()
    );
    Ok(executed)
}

/// The row `order` moves `lifecycle` by, which it must.
fn moved(
    lifecycle: &mut OrderLifecycle,
    order: &ExchangeOrder,
    source: TransitionSource,
    how: &str,
) -> Result<OrderTransition, Fault> {
    lifecycle
        .apply(&OrderReport::of(order), source, CHECKED)
        .map_err(|error| Fault::Failed(error.to_string()))?
        .ok_or_else(|| {
            Fault::Failed(format!(
                "the buy {how} came back {}, which moves its lifecycle nowhere",
                order.status.as_str()
            ))
        })
}

/// Passes when `row` carries the buy's totals and an average price no
/// higher than its limit `price`, as a buy fills at its limit or better.
fn averaged(row: &OrderTransition, price: Decimal, how: &str) -> Result<(), Fault> {
    let quote = row
        .cumulative_quote_qty
        .ok_or_else(|| Fault::Failed(format!("the buy {how} reported no quote amount")))?;
    let average = row.average_price.ok_or_else(|| {
        Fault::Failed(format!(
            "the buy {how}, {} for {quote}, has no average price",
            row.executed_qty
        ))
    })?;
    ensure!(
        average > Decimal::ZERO && average <= price,
        "the buy {how} paid {quote} for {}, at {average} on average, above its limit {price}",
        row.executed_qty
    );
    Ok(())
}

/// Leaves nothing of the buy resting, and sells back what it bought, by
/// `last`, its latest report. A buy its cancel leaves resting fails the
/// check, with nothing of it sold back, since it may fill more after.
async fn settle(
    ctx: &Ctx<'_>,
    signed: SignedConnectors<'_>,
    rules: &SymbolRules,
    anchor: &super::support::Anchor,
    last: &ExchangeOrder,
) -> Result<(), Fault> {
    if last.status.is_terminal() {
        return sell_back(ctx, signed, rules, anchor, last).await;
    }
    withdraw(ctx, signed, last).await;
    let ended = query(
        ctx,
        signed,
        last.order_id.as_ref(),
        None,
        "the withdrawn buy",
    )
    .await?;
    ensure!(
        ended.status.is_terminal(),
        "the buy {} still rests {} with {:?} executed after its cancel, so nothing of it is sold \
         back: cancel it, and sell what it bought, at the exchange",
        ended
            .client_order_id
            .as_deref()
            .unwrap_or("without a client order id"),
        ended.status.as_str(),
        ended.executed_qty
    );
    sell_back(ctx, signed, rules, anchor, &ended).await
}
