//! `quantforge trade close` — manual position exit with the confirmation
//! flow, journal-deferral ordering, and dust write-off rules. The run is
//! the latest of the strategy `--entry` names on the market, or the one
//! `--run-id` does, and one of the two is always given. The sell is in the
//! order journal before it is sent, and is not sent where the store cannot
//! take it; once the sell and what it closed are recorded, a journal row
//! of its answer the store does not take is a warning. A run that goes on
//! beside the command may take the sell first: what that recorded stands.
//! Ctrl-C or SIGTERM before the sell is sent stops it with nothing sent; one
//! after it waits until the sell is recorded.

use crate::cli::answer::warn_unjournaled;
use crate::cli::common::{ConfirmArgs, MarketArgs, parse_market, print_order, sell_quantity};
use crate::cli::context::AppContext;
use crate::cli::signals;
use anyhow::{Result, anyhow, bail};
use clap::Args;
use quantforge::{
    AnyStore, BotRunState, ClosedTrade, ExecutionMode, FillJournal, Lookup, MarketId, OrderJournal,
    PositionState, RunJournalStore, RunStatus, Side, SpotClientOrderId, SpotOrderLeg, now_utc_ms,
    submit_once_reported,
};
use rust_decimal::Decimal;
use tracing::warn;

#[derive(Args, Debug)]
pub(crate) struct TradeCloseArgs {
    #[command(flatten)]
    market: MarketArgs,
    #[command(flatten)]
    run: ClosedRunArgs,
    #[command(flatten)]
    confirm: ConfirmArgs,
}

/// `--entry` or `--run-id`, and exactly one of them: the run whose position
/// is sold is named, never assumed.
#[derive(Args, Debug)]
#[group(required = true, multiple = false)]
struct ClosedRunArgs {
    /// Strategy whose latest run on the market is closed: its entry, as
    /// `trade run` prints it after `strategy:`
    #[arg(long)]
    entry: Option<String>,
    /// Run to close
    #[arg(long)]
    run_id: Option<String>,
}

pub(crate) async fn handle_trade_close(ctx: &AppContext, args: TradeCloseArgs) -> Result<()> {
    let store = &ctx.store;
    // Credential gate before parsing, preserving the pre-split dispatch
    // ordering.
    let signed = ctx.require_signed("trade close requires exchange credentials")?;
    let market = parse_market(ctx.exchange_id(), args.market.symbol, args.market.interval)?;
    // The run is settled before the first request, so every refusal below
    // leaves the exchange untouched.
    let run_state = closed_run(store, &market, &args.run)?;

    // A run picked by --run-id may belong to another market, and selling
    // this command's symbol would then rewrite that run's position. The
    // interval is not compared: it does not change what is sold.
    if run_state.market.exchange != market.exchange || run_state.market.symbol != market.symbol {
        bail!(
            "run {} was recorded for market {} {}, but this invocation targets {} {}; \
             refusing to close it",
            run_state.run_id,
            run_state.market.exchange,
            run_state.market.symbol,
            market.exchange,
            market.symbol
        );
    }

    if run_state.execution_mode == ExecutionMode::DryRun {
        bail!(
            "run {} was recorded in dry-run mode; its position is synthetic and there is \
             nothing to close on the exchange",
            run_state.run_id
        );
    }
    // The run is sold only under the identity that recorded it: a legacy run,
    // or one recorded in another environment or under another API key, is
    // never closed with whatever credentials are in hand.
    let recorded = store
        .run_identity(&run_state.run_id)?
        .ok_or_else(|| anyhow!("run {} has no identity record", run_state.run_id))?;
    recorded
        .matches(&ctx.run_identity(ExecutionMode::Live))
        .map_err(|err| anyhow!("run {}: {err}; refusing to close it", run_state.run_id))?;

    // Before the first request: from here on Ctrl-C and SIGTERM never end
    // the command where it stands, between a sell sent and its record.
    let interrupts = signals::listen()?;
    let rules = ctx
        .exchange
        .market_data
        .fetch_symbol_rules(&market.symbol)
        .await?;
    let balances = signed.account.account_balances().await?;
    let free_base_qty = balances
        .iter()
        .find(|balance| balance.asset.eq_ignore_ascii_case(&rules.base_asset))
        .map(|balance| balance.free)
        .unwrap_or(Decimal::ZERO);

    let held = free_base_qty.min(run_state.position.qty);
    let qty = rules.round_market_quantity(held);
    println!("run_id: {}", run_state.run_id);
    println!("sell_qty: {}", qty);
    if !args.confirm.yes {
        println!("No order sent. Re-run with --yes to execute the market sell.");
        return Ok(());
    }
    if qty <= Decimal::ZERO {
        bail!("no sellable quantity available for {}", rules.base_asset);
    }
    let qty = sell_quantity(held, &rules)?;
    if run_state.position.is_open() && run_state.position.entry_price.is_none() {
        bail!(
            "run {} has no recorded entry price; closing it here would fabricate PnL. \
             Use `monitor close-position --symbol {} --yes` to sell without writing a trade record",
            run_state.run_id,
            market.symbol
        );
    }
    // The operator's stop keeps the sell from going out until it is sent,
    // checked here and again once its row is written; once it is sent, it
    // is recorded before the command ends.
    if interrupts.asked() {
        bail!("interrupted before the sell was sent; no order sent");
    }

    // Each close is its own order, a later one for what an earlier left
    // among them; a lost answer is looked up by the ID, never sent again.
    let id = SpotClientOrderId::new(
        SpotOrderLeg::Close,
        &run_state.run_id,
        now_utc_ms().unsigned_abs(),
    );
    let request = quantforge::MarketOrderRequest {
        symbol: market.symbol.clone(),
        side: Side::Sell,
        quantity: Some(qty),
        quote_order_qty: None,
        new_client_order_id: Some(id.to_string()),
    };
    // The sell is journaled before it is sent, and is not sent where the
    // store cannot take that row.
    let orders = OrderJournal::new(store).with_interrupts(&interrupts);
    let subject = ctx.order_subject(
        Some(&run_state.run_id),
        &market.symbol,
        Side::Sell,
        "MARKET",
        id.as_str(),
    );
    let mut lifecycle = orders.request(subject).await?;
    // A stop that came while the store took the row keeps the sell from
    // going out as well: the row then stands for an order never sent.
    if interrupts.asked() {
        bail!("interrupted before the sell was sent; no order sent");
    }
    let (order, source) = match submit_once_reported(
        signed.trading,
        &market.symbol,
        id.as_str(),
        Lookup::PROPAGATION.until_final(),
        signed.trading.submit_market_order(&request),
    )
    .await
    {
        Ok(answered) => answered,
        Err(error) => return Err(orders.refused(&mut lifecycle, error).await.into()),
    };

    // Journal the order event, but defer any journaling failure until the
    // position mutation below is persisted: the executed sell must be
    // reflected in run state even when the journal write fails. Both are
    // written until the store takes them; the sell is never sent again. A
    // run that goes on beside this command records a sell it finds
    // unrecorded, so what it left is looked for before it is written.
    let fills = FillJournal::new(store).with_interrupts(&interrupts);
    let appended = fills.try_order_event(&run_state.run_id, &order);

    let executed_qty = order.executed_qty.ok_or_else(|| {
        anyhow!(
            "exchange did not report an executed quantity for order {:?}; run state left \
             unchanged — reconcile manually with `monitor status`",
            order.order_id
        )
    })?;

    if run_state.position.is_open() && executed_qty > Decimal::ZERO {
        // The sell has executed, so position state is updated and persisted
        // before anything below can fail; a missing fill price then aborts
        // with a clear error instead of recording fabricated PnL.
        let position_before = run_state.position.clone();
        let closed_qty = executed_qty.min(position_before.qty);
        let remaining_qty = (position_before.qty - closed_qty).max(Decimal::ZERO);
        let remnant_is_dust = rules.is_dust(remaining_qty);
        let left = match remaining_qty > Decimal::ZERO && !remnant_is_dust {
            true => PositionState {
                qty: remaining_qty,
                ..position_before.clone()
            },
            false => PositionState::flat(),
        };
        let sell = lifecycle.subject().identity();
        let taken = fills
            .take_off(&run_state.run_id, &sell, &order, |run| {
                sold_of(run, &run_state, &left)
            })
            .await?;
        if !taken {
            warn!(
                run_id = %run_state.run_id,
                "the run has recorded another position since this command read it, and that \
                 stands: the run has taken this sell itself, or takes it as it is next compared \
                 with its exchange, and records what it closed"
            );
        } else if remnant_is_dust {
            warn!(
                written_off_qty = %remaining_qty,
                "position remnant after close is below the tradeable minimum; \
                 writing it off so the run does not wedge on unsellable dust"
            );
        }
        fills
            .append_order_event(&run_state.run_id, &order, appended)
            .await?;
        // The closed trade is written before the order journal's row, which
        // never stands in its way, not even while the store keeps it
        // waiting; once the trade is written, a row the store does not take
        // is a warning: the sell and what it closed stand. It is written by
        // whoever took the sell off the position, who knows what it closed.
        let closed = async {
            if !taken {
                return Ok(());
            }
            let entry_price = position_before.entry_price.ok_or_else(|| {
                anyhow!(
                    "run {} lost its recorded entry price; position state was updated but no \
                     closed-trade row was written",
                    run_state.run_id
                )
            })?;
            let exit_price = order.average_price().ok_or_else(|| {
                anyhow!(
                    "exchange did not report a fill price for order {:?}; position state was \
                     updated but no closed-trade row was written because its PnL would be \
                     fabricated",
                    order.order_id
                )
            })?;

            let trade = ClosedTrade {
                symbol: market.symbol.clone(),
                entry_time_ms: position_before
                    .entry_time_ms
                    .or(order.transact_time_ms)
                    .unwrap_or_else(now_utc_ms),
                exit_time_ms: order.transact_time_ms.unwrap_or_else(now_utc_ms),
                entry_price,
                exit_price,
                qty: closed_qty,
                gross_quote_pnl: (exit_price - entry_price) * closed_qty,
                entry_order_id: position_before.entry_order_id.clone(),
                exit_order_id: order.order_id.clone(),
            };
            fills
                .append_closed_trade(&run_state.run_id, &order, &trade)
                .await?;
            Ok::<(), anyhow::Error>(())
        }
        .await;
        let reported = orders.report(&mut lifecycle, &order, source).await;
        match (closed, reported) {
            (Ok(()), Ok(_)) => {}
            (Err(closed), Ok(_)) => return Err(closed),
            (Ok(()), Err(reported)) => warn_unjournaled(&reported, &market.symbol, id.as_str()),
            (Err(closed), Err(reported)) => bail!("{closed:#}; and {reported}"),
        }
    } else {
        fills
            .append_order_event(&run_state.run_id, &order, appended)
            .await?;
        if let Err(unjournaled) = orders.report(&mut lifecycle, &order, source).await {
            warn_unjournaled(&unjournaled, &market.symbol, id.as_str());
        }
    }

    print_order(&order);
    Ok(())
}

/// Makes of `run`, as the store has it now, what the sell leaves, `left`
/// being its position then; `read` is the run as the command read it before
/// it sold. It answers `false` where the run has recorded another position
/// since: it goes on beside the command, and has taken the sell, or takes it
/// once it is compared with its exchange. How the run ended is the
/// command's to say only where the run has not said so since.
fn sold_of(run: &mut BotRunState, read: &BotRunState, left: &PositionState) -> bool {
    if run.position != read.position {
        return false;
    }
    let ends = |run: &BotRunState| (run.status, run.stopped_at_ms, run.last_error.clone());
    let as_read = ends(run) == ends(read);
    run.position = left.clone();
    run.updated_at_ms = now_utc_ms();
    if as_read {
        run.last_error = None;
        (run.status, run.stopped_at_ms) = match left.is_open() {
            true => (RunStatus::Running, None),
            false => (RunStatus::Stopped, Some(run.updated_at_ms)),
        };
    }
    true
}

/// The run the command closes: the one `--run-id` names, or the latest run
/// on the market of the strategy `--entry` names.
fn closed_run(store: &AnyStore, market: &MarketId, args: &ClosedRunArgs) -> Result<BotRunState> {
    match (&args.run_id, &args.entry) {
        (Some(run_id), _) => store
            .load_run_state(run_id)?
            .ok_or_else(|| anyhow!("no run found for run_id={run_id}")),
        (None, Some(entry)) => store.latest_run_for_market(market, entry)?.ok_or_else(|| {
            anyhow!(
                "no run found for market={} interval={} entry={entry}; runs are found by \
                 --interval and --entry, so pass the interval the bot traded on and the entry \
                 its `strategy:` line named, or name the run with --run-id",
                market.symbol,
                market.interval
            )
        }),
        // clap refuses such a command before it gets here.
        (None, None) => bail!("no run was named; pass --entry or --run-id"),
    }
}
