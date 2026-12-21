//! `quantforge monitor order-history` — an order's lifecycle. The order is
//! looked up at the exchange by `--order-id` or `--client-order-id`, what
//! the exchange reports of it is recorded in the store's order journal, and
//! every state the journal holds of it is printed, oldest first: when it
//! was recorded, the state it moved from and to, its totals, what reported
//! it, and a refusal's reason word for word. An order the exchange does not
//! know, such as one it refused, is shown by its client ID as the journal
//! holds it.

use crate::cli::common::{SymbolArgs, print_order, venue_id};
use crate::cli::context::AppContext;
use anyhow::{Result, bail};
use clap::Args;
use quantforge::{
    ExchangeErrorKind, OrderJournal, OrderQueryRequest, OrderStatus, OrderTransition,
    RunJournalStore, Symbol, TradingConnector, TransitionSource, VenueOrderId, ms_to_rfc3339,
};
use rust_decimal::Decimal;

#[derive(Args, Debug)]
pub(crate) struct MonitorOrderHistoryArgs {
    #[command(flatten)]
    symbol: SymbolArgs,
    #[command(flatten)]
    order: HistoryOrderArgs,
}

/// `--order-id`, `--client-order-id` or both: the order looked up.
#[derive(Args, Debug)]
#[group(required = true, multiple = true)]
struct HistoryOrderArgs {
    /// The order's ID, as the exchange gave it
    #[arg(long)]
    order_id: Option<String>,
    /// The order's client ID, by which an order the exchange does not know
    /// is shown as the store holds it
    #[arg(long)]
    client_order_id: Option<String>,
}

pub(crate) async fn handle_monitor_order_history(
    ctx: &AppContext,
    trading: &dyn TradingConnector,
    args: MonitorOrderHistoryArgs,
) -> Result<()> {
    let symbol = Symbol::new(args.symbol.symbol)?;
    let order_id = args.order.order_id.map(VenueOrderId::new).transpose()?;
    let client_order_id = args.order.client_order_id;
    if client_order_id
        .as_deref()
        .is_some_and(|id| id.trim().is_empty())
    {
        bail!("--client-order-id must not be blank");
    }

    let query = OrderQueryRequest {
        symbol: symbol.clone(),
        order_id,
        client_order_id: client_order_id.clone(),
    };
    let rows = match trading.query_order(&query).await {
        Ok(order) => {
            print_order(&order);
            let Some(client_order_id) = order.client_order_id.clone().or(client_order_id) else {
                bail!(
                    "the exchange reports no client order id for order {}, by which the order \
                     journal would hold it",
                    venue_id(order.order_id.as_ref())
                );
            };
            let subject = ctx.order_subject(
                None,
                &symbol,
                order.side,
                &order.order_type,
                &client_order_id,
            );
            OrderJournal::new(&ctx.store)
                .observe(subject, &order, TransitionSource::Query)
                .await?
        }
        Err(error) if error.kind() == ExchangeErrorKind::UnknownOrder => {
            let Some(client_order_id) = client_order_id else {
                bail!(
                    "the exchange knows no such order ({error}); pass its --client-order-id to \
                     show what the store holds of it"
                );
            };
            let rows = ctx
                .store
                .list_order_transitions(&ctx.order_identity(&symbol, &client_order_id))?;
            if rows.is_empty() {
                bail!(
                    "the exchange knows no order {client_order_id} on {symbol} ({error}), and the \
                     store holds none"
                );
            }
            println!("order: unknown to the exchange ({error})");
            rows
        }
        Err(error) => return Err(error.into()),
    };
    println!("transitions: {}", rows.len());
    for row in &rows {
        println!("transition: {}", transition_text(row));
    }
    Ok(())
}

/// A row of the order journal as a `transition:` line shows it, after its
/// key.
fn transition_text(row: &OrderTransition) -> String {
    let decimal =
        |value: Option<Decimal>| value.map_or_else(|| "n/a".to_string(), |value| value.to_string());
    let mut text = format!(
        "{} {} -> {} id={} executed_qty={} cumulative_quote_qty={} avg_price={} source={}",
        ms_to_rfc3339(row.recorded_at_ms),
        row.from.map_or("none", OrderStatus::as_str),
        row.to.as_str(),
        venue_id(row.venue_order_id.as_ref()),
        row.executed_qty,
        decimal(row.cumulative_quote_qty),
        decimal(row.average_price),
        row.source.as_str(),
    );
    if let Some(rejection) = &row.rejection {
        text.push_str(&format!(" rejection={:?}", rejection.to_string()));
    }
    text
}
