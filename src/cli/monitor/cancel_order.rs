//! `quantforge monitor cancel-order` — cancel one order manually, behind
//! the `--yes` confirmation gate. What the exchange answers of the order is
//! recorded in the store's order journal: the order's last state, which the
//! cancel moved it to. Where the store does not take that row within 30 s,
//! the command warns and still succeeds, as the cancel stands.

use crate::cli::answer::{AnswerWindow, journal_answer};
use crate::cli::common::{ConfirmArgs, SymbolArgs, print_order};
use crate::cli::context::AppContext;
use anyhow::Result;
use clap::Args;
use quantforge::{
    CancelOrderRequest, OrderJournal, Symbol, TradingConnector, TransitionSource, VenueOrderId,
};
use tracing::warn;

#[derive(Args, Debug)]
pub(crate) struct MonitorCancelOrderArgs {
    #[command(flatten)]
    symbol: SymbolArgs,
    /// The order's ID, as the exchange gave it; pass it or --client-order-id
    #[arg(long)]
    order_id: Option<String>,
    /// The order's client ID; pass it or --order-id
    #[arg(long)]
    client_order_id: Option<String>,
    #[command(flatten)]
    confirm: ConfirmArgs,
}

pub(crate) async fn handle_monitor_cancel_order(
    ctx: &AppContext,
    trading: &dyn TradingConnector,
    args: MonitorCancelOrderArgs,
) -> Result<()> {
    let symbol = Symbol::new(args.symbol.symbol)?;
    let order_id = args.order_id.map(VenueOrderId::new).transpose()?;
    if !args.confirm.yes {
        println!("No order canceled. Re-run with --yes to execute the cancel.");
        return Ok(());
    }
    let order = trading
        .cancel_order(&CancelOrderRequest {
            symbol: symbol.clone(),
            order_id,
            client_order_id: args.client_order_id.clone(),
        })
        .await?;
    print_order(&order);
    let Some(client_order_id) = order
        .client_order_id
        .as_deref()
        .or(args.client_order_id.as_deref())
    else {
        warn!(
            "the exchange's answer names no client order id for the order, so the order journal \
             does not hold the cancel"
        );
        return Ok(());
    };
    let subject = ctx.order_subject(
        None,
        &symbol,
        order.side,
        &order.order_type,
        client_order_id,
    );
    let window = AnswerWindow::open(&ctx.store);
    journal_answer(
        &window,
        OrderJournal::new(&window).observe(subject, &order, TransitionSource::Answer),
        &symbol,
        client_order_id,
    )
    .await;
    Ok(())
}
