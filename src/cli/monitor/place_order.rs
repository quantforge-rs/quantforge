//! `quantforge monitor place-order` — place one limit order, good till
//! cancelled, immediate or cancel, or fill or kill, behind the `--yes`
//! confirmation gate. Its price and quantity are fitted to the market's
//! rules, and the account's free balance is checked, before it is sent. A
//! request that ends with no answer is looked up by the order's client ID
//! and never sent again; an order already placed under the ID
//! `--client-order-id` names is shown, before any rule that may have
//! changed since is applied, nothing is sent, and the command fails, since
//! the terms it was given were not sent: it succeeds only where its own
//! order was placed. The order is in the store's order journal before it
//! is sent, and is not sent where the store cannot take it; what the
//! exchange answers, or what a lookup finds, moves it there, and where the
//! store does not take that row within 30 s, the command warns and still
//! succeeds, as the order stands.

use crate::cli::answer::{AnswerWindow, journal_answer};
use crate::cli::common::{ConfirmArgs, SymbolArgs, parse_positive_decimal, print_order};
use crate::cli::context::AppContext;
use anyhow::{Context, Result, anyhow, bail};
use clap::Args;
use quantforge::{
    ExchangeErrorKind, ExchangeOrder, LimitOrderRequest, Lookup, OrderJournal, OrderQueryRequest,
    Shortfall, Side, SignedConnectors, SpotClientOrderId, SpotOrderLeg, Symbol, TimeInForce,
    TransitionSource, now_utc_ms, submit_once_reported,
};

#[derive(Args, Debug)]
pub(crate) struct MonitorPlaceOrderArgs {
    #[command(flatten)]
    symbol: SymbolArgs,
    /// buy or sell
    #[arg(long)]
    side: String,
    /// Quantity in the base asset, floored onto the market's step
    #[arg(long)]
    quantity: String,
    /// Limit price in the quote asset, moved onto the market's tick toward
    /// the better price
    #[arg(long)]
    price: String,
    /// How long the order rests: gtc (until cancelled), ioc (what fills at
    /// once; the rest expires) or fok (whole at once, or not at all)
    #[arg(long, default_value = "gtc")]
    time_in_force: String,
    /// The order's client ID; omitted, one is derived from the store and
    /// the time. An order already placed under it is shown, nothing is
    /// sent, and the command fails
    #[arg(long)]
    client_order_id: Option<String>,
    #[command(flatten)]
    confirm: ConfirmArgs,
}

pub(crate) async fn handle_monitor_place_order(
    ctx: &AppContext,
    signed: SignedConnectors<'_>,
    args: MonitorPlaceOrderArgs,
) -> Result<()> {
    let symbol = Symbol::new(args.symbol.symbol)?;
    let side = args.side.parse::<Side>()?;
    let quantity = parse_positive_decimal("--quantity", &args.quantity)?;
    let price = parse_positive_decimal("--price", &args.price)?;
    let time_in_force = args.time_in_force.parse::<TimeInForce>()?;
    let chosen = args
        .client_order_id
        .as_deref()
        .map(SpotClientOrderId::parse)
        .transpose()?;
    let orders = OrderJournal::new(&ctx.store);
    // The same command again finds the order the first one placed, before
    // a rule or a capability that has changed since could refuse it. It
    // fails all the same: what it was asked to send was not sent, and the
    // order found may carry other terms.
    if args.confirm.yes
        && let Some(id) = &chosen
        && let Some(order) = placed_as(signed, &symbol, id).await?
    {
        println!("An order is already placed as {id}, so nothing was sent.");
        print_order(&order);
        let subject = ctx.order_subject(None, &symbol, order.side, &order.order_type, id.as_str());
        orders
            .observe(subject, &order, TransitionSource::Query)
            .await?;
        bail!(
            "nothing was sent, since {id} names the order shown above: to place a new one, give \
             another --client-order-id"
        );
    }
    if !signed
        .trading
        .capabilities()
        .orders
        .time_in_force(time_in_force)
    {
        bail!("this exchange takes no {time_in_force} limit order; nothing was sent");
    }

    let rules = ctx.exchange.market_data.fetch_symbol_rules(&symbol).await?;
    let (price, quantity) = rules.limit_order(side, price, quantity).map_err(|breach| {
        anyhow!(
            "the order breaks the market's rules, so none was sent: {}",
            breach.worded("limit order")
        )
    })?;
    let id = chosen.clone().unwrap_or_else(|| {
        SpotClientOrderId::new(
            SpotOrderLeg::Placement,
            ctx.identity.store_id.as_str(),
            now_utc_ms().unsigned_abs(),
        )
    });
    println!("symbol: {symbol}");
    println!("side: {side}");
    println!("type: LIMIT");
    println!("time_in_force: {time_in_force}");
    println!("price: {price}");
    println!("quantity: {quantity}");
    println!("client_order_id: {id}");
    if !args.confirm.yes {
        println!("No order sent. Re-run with --yes to place the limit order.");
        return Ok(());
    }

    let (asset, required) = rules
        .limit_order_cost(side, price, quantity)
        .ok_or_else(|| anyhow!("the order's worth overflows; nothing was sent"))?;
    let balances = signed.account.account_balances().await?;
    if let Some(short) = Shortfall::of(&balances, asset, required, false) {
        bail!("{short}; nothing was sent");
    }

    let request = LimitOrderRequest {
        symbol: symbol.clone(),
        side,
        quantity,
        price,
        time_in_force,
        new_client_order_id: Some(id.to_string()),
    };
    let subject = ctx.order_subject(None, &symbol, side, "LIMIT", id.as_str());
    let mut lifecycle = orders.request(subject).await?;
    let (order, source) = match submit_once_reported(
        signed.trading,
        &symbol,
        id.as_str(),
        Lookup::PROPAGATION,
        signed.trading.submit_limit_order(&request),
    )
    .await
    {
        Ok(answered) => answered,
        Err(error) => return Err(orders.refused(&mut lifecycle, error).await.into()),
    };
    print_order(&order);
    let window = AnswerWindow::open(&ctx.store);
    journal_answer(
        &window,
        OrderJournal::new(&window).report(&mut lifecycle, &order, source),
        &symbol,
        id.as_str(),
    )
    .await;
    Ok(())
}

/// The order placed as `id` on `symbol`, where there is one.
async fn placed_as(
    signed: SignedConnectors<'_>,
    symbol: &Symbol,
    id: &SpotClientOrderId,
) -> Result<Option<ExchangeOrder>> {
    let query = OrderQueryRequest {
        symbol: symbol.clone(),
        order_id: None,
        client_order_id: Some(id.to_string()),
    };
    match signed.trading.query_order(&query).await {
        Ok(order) => Ok(Some(order)),
        Err(error) if error.kind() == ExchangeErrorKind::UnknownOrder => Ok(None),
        Err(error) => Err(error).with_context(|| {
            format!("failed to look for an order placed as {id}; nothing was sent")
        }),
    }
}
