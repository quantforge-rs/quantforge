//! `quantforge monitor close-position` — market-sell the free base-asset
//! balance, behind the `--yes` confirmation gate. The sell is in the
//! store's order journal before it is sent, and is not sent where the store
//! cannot take it; where the store does not take the row of its answer
//! within 30 s, the command warns and still succeeds, as the sell stands.

use crate::cli::answer::{AnswerWindow, journal_answer};
use crate::cli::common::{ConfirmArgs, SymbolArgs, print_order, sell_quantity};
use crate::cli::context::AppContext;
use anyhow::{Result, bail};
use clap::Args;
use quantforge::{
    Lookup, OrderJournal, Side, SignedConnectors, SpotClientOrderId, SpotOrderLeg, Symbol,
    now_utc_ms, submit_once_reported,
};
use rust_decimal::Decimal;

#[derive(Args, Debug)]
pub(crate) struct MonitorClosePositionArgs {
    #[command(flatten)]
    symbol: SymbolArgs,
    #[command(flatten)]
    confirm: ConfirmArgs,
}

pub(crate) async fn handle_monitor_close_position(
    ctx: &AppContext,
    signed: SignedConnectors<'_>,
    args: MonitorClosePositionArgs,
) -> Result<()> {
    let symbol = Symbol::new(args.symbol.symbol)?;
    let rules = ctx.exchange.market_data.fetch_symbol_rules(&symbol).await?;
    let balances = signed.account.account_balances().await?;
    let free_base_qty = balances
        .iter()
        .find(|balance| balance.asset.eq_ignore_ascii_case(&rules.base_asset))
        .map(|balance| balance.free)
        .unwrap_or(Decimal::ZERO);
    let qty = rules.round_market_quantity(free_base_qty);

    println!("base_asset: {}", rules.base_asset);
    println!("sell_qty: {}", qty);
    if !args.confirm.yes {
        println!("No order sent. Re-run with --yes to execute the market sell.");
        return Ok(());
    }
    if qty <= Decimal::ZERO {
        bail!("no sellable quantity available for {}", rules.base_asset);
    }
    let qty = sell_quantity(free_base_qty, &rules)?;

    // A lost answer is looked up by the ID, never sent again.
    let id = SpotClientOrderId::new(
        SpotOrderLeg::Close,
        ctx.identity.store_id.as_str(),
        now_utc_ms().unsigned_abs(),
    );
    let request = quantforge::MarketOrderRequest {
        symbol: symbol.clone(),
        side: Side::Sell,
        quantity: Some(qty),
        quote_order_qty: None,
        new_client_order_id: Some(id.to_string()),
    };
    let orders = OrderJournal::new(&ctx.store);
    let subject = ctx.order_subject(None, &symbol, Side::Sell, "MARKET", id.as_str());
    let mut lifecycle = orders.request(subject).await?;
    let (order, source) = match submit_once_reported(
        signed.trading,
        &symbol,
        id.as_str(),
        Lookup::PROPAGATION.until_final(),
        signed.trading.submit_market_order(&request),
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
