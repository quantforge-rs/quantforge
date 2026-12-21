//! `quantforge monitor replace-order` — change a resting limit order's
//! price or quantity, behind the `--yes` confirmation gate. The change is
//! one `spot_replace` operation of the store's execution ledger, numbered
//! and recorded before anything is sent, so the store must be bound to the
//! endpoint's environment. It ends `accepted`, `partially_applied`,
//! `rejected` or `outcome_unknown` (`docs/execution-store.md`); anything but
//! `accepted` fails the command. An unsettled replacement of the same order
//! is resumed by queries, never sent again, in place of the change asked
//! for, and fails the command whatever it ends as: the command succeeds only
//! where its own change took effect. Both orders are then recorded in the
//! store's order journal as the replacement reports them: the original's
//! last state, and the new order's first.

use crate::cli::common::{ConfirmArgs, SymbolArgs, order_text, parse_positive_decimal};
use crate::cli::context::AppContext;
use anyhow::{Result, anyhow, bail};
use clap::Args;
// The automation, and the execution vocabulary it records in, are used
// through their modules (src/lib.rs).
use quantforge::automation::{ExecutionLedger, Replaced, SpotReplacement};
use quantforge::model::execution::{ExecutionScope, OrderRef, SpotReplaceState};
use quantforge::{
    Asset, ExchangeOrder, InstrumentId, Lookup, OrderJournal, SignedConnectors, Symbol,
    SystemClock, TimeInForce, TransitionSource, VenueOrderId,
};
use tracing::warn;

#[derive(Args, Debug)]
pub(crate) struct MonitorReplaceOrderArgs {
    #[command(flatten)]
    symbol: SymbolArgs,
    #[command(flatten)]
    order: ReplacedOrderArgs,
    /// The new limit price in the quote asset, moved onto the market's tick
    /// toward the better price
    #[arg(long)]
    price: String,
    /// The order's new total quantity in the base asset, what it has filled
    /// included: only what is left of it is placed, and nothing where its
    /// fills already meet it
    #[arg(long)]
    quantity: String,
    /// How long the new order rests: gtc (until cancelled), ioc (what fills
    /// at once; the rest expires) or fok (whole at once, or not at all)
    #[arg(long, default_value = "gtc")]
    time_in_force: String,
    #[command(flatten)]
    confirm: ConfirmArgs,
}

/// `--order-id`, `--client-order-id` or both: the resting order replaced.
#[derive(Args, Debug)]
#[group(required = true, multiple = true)]
struct ReplacedOrderArgs {
    /// The resting order's ID, as the exchange gave it
    #[arg(long)]
    order_id: Option<String>,
    /// The resting order's client ID
    #[arg(long)]
    client_order_id: Option<String>,
}

pub(crate) async fn handle_monitor_replace_order(
    ctx: &AppContext,
    signed: SignedConnectors<'_>,
    args: MonitorReplaceOrderArgs,
) -> Result<()> {
    let symbol = Symbol::new(args.symbol.symbol)?;
    let order_id = args.order.order_id.map(VenueOrderId::new).transpose()?;
    let original = OrderRef::new(args.order.client_order_id, order_id)?;
    let price = parse_positive_decimal("--price", &args.price)?;
    let quantity = parse_positive_decimal("--quantity", &args.quantity)?;
    let time_in_force = args.time_in_force.parse::<TimeInForce>()?;
    // The change is recorded before anything is sent: a store that cannot
    // hold it is refused here, with nothing asked of the exchange.
    let environment = ctx.identity.environment.ok_or_else(|| {
        anyhow!(
            "monitor replace-order records the change in the store, and store {} is bound to \
             no environment yet; bind it with `quantforge store bind --environment <testnet, \
             demo or mainnet>` first",
            ctx.identity.store_id
        )
    })?;
    let account = ctx
        .venue_account()
        .ok_or_else(|| anyhow!("monitor replace-order requires exchange credentials"))?;
    if !signed
        .trading
        .capabilities()
        .orders
        .time_in_force(time_in_force)
    {
        bail!("this exchange takes no {time_in_force} limit order; nothing was sent");
    }

    println!("symbol: {symbol}");
    println!("replaces: {original}");
    println!("price: {price}");
    println!("quantity: {quantity}");
    println!("time_in_force: {time_in_force}");
    if !args.confirm.yes {
        println!("No order changed. Re-run with --yes to replace the order.");
        return Ok(());
    }

    let exchange = ctx.exchange_id();
    let rules = ctx.exchange.market_data.fetch_symbol_rules(&symbol).await?;
    let instrument = InstrumentId::new(exchange, symbol, Asset::new(rules.quote_asset.clone())?);
    let scope = ExecutionScope::of_account(exchange, environment, account);
    let owner = ctx.identity.store_id.to_string();
    let ask = SpotReplacement {
        scope: &scope,
        instrument: &instrument,
        original: &original,
        price,
        quantity,
        time_in_force,
        rules: &rules,
        owner: &owner,
    };
    let ledger = ExecutionLedger::new(&ctx.store, &SystemClock);
    let replaced = ledger
        .replace_spot(signed, &ask, Lookup::PROPAGATION)
        .await?;
    print_replaced(&replaced);
    journal_replaced(ctx, &replaced).await?;
    let state = replaced
        .operation
        .record
        .replacement()
        .map(|replacement| replacement.state());
    // Only the change asked for, accepted, ends well: an earlier one
    // resumed in its place had terms of its own. The note of any other is
    // the error's.
    match (state, replaced.note) {
        (Some(SpotReplaceState::Accepted), note) if !replaced.resumed => {
            if let Some(note) = note {
                println!("note: {note}");
            }
            Ok(())
        }
        (state, note) => {
            let state = state.map_or("unknown", SpotReplaceState::as_str);
            match note {
                Some(note) => bail!("the replacement is {state}: {note}"),
                None => bail!("the replacement is {state}"),
            }
        }
    }
}

/// Records both orders of `replaced` in the order journal as it reports
/// them: what the exchange answered, or what queries found where an earlier
/// replacement was resumed. The new order was sent by the replacement,
/// which recorded it first, so its first row has no state before it.
async fn journal_replaced(ctx: &AppContext, replaced: &Replaced) -> Result<()> {
    let source = if replaced.resumed {
        TransitionSource::Query
    } else {
        TransitionSource::Answer
    };
    let journal = OrderJournal::new(&ctx.store);
    let orders: [&Option<ExchangeOrder>; 2] = [&replaced.original, &replaced.replacement];
    for order in orders.into_iter().flatten() {
        let Some(client_order_id) = order.client_order_id.as_deref() else {
            warn!(
                order_id = order.order_id.as_ref().map(VenueOrderId::as_str),
                "the exchange's report names no client order id for the order, so the order \
                 journal does not hold it"
            );
            continue;
        };
        let subject = ctx.order_subject(
            None,
            &order.symbol,
            order.side,
            &order.order_type,
            client_order_id,
        );
        journal.observe(subject, order, source).await?;
    }
    Ok(())
}

/// A replacement as `monitor replace-order` reports it.
fn print_replaced(replaced: &Replaced) {
    let record = &replaced.operation.record;
    println!("operation_id: {}", record.id());
    if let Some(replacement) = record.replacement() {
        println!("replacement_state: {}", replacement.state().as_str());
        println!(
            "replaced_by: {}",
            replacement
                .replacement()
                .map_or_else(|| "none".to_string(), ToString::to_string)
        );
    }
    if let Some(order) = &replaced.original {
        println!("original_order: {}", order_text(order));
    }
    if let Some(order) = &replaced.replacement {
        println!("new_order: {}", order_text(order));
    }
}
