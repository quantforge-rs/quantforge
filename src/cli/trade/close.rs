//! `quantforge trade close` — manual position exit with the confirmation
//! flow, journal-deferral ordering, and dust write-off rules. Ctrl-C or
//! SIGTERM before the sell is sent stops it with nothing sent; one after it
//! waits until the sell is recorded.

use crate::cli::common::{
    ConfirmArgs, MarketArgs, StrategyArgs, parse_market, print_order, round_quantity_for_rules,
};
use crate::cli::context::AppContext;
use crate::cli::signals;
use anyhow::{Result, anyhow, bail};
use clap::Args;
use quantforge::{
    ClosedTrade, ExecutionMode, FillJournal, PositionState, RunJournalStore, Side, now_utc_ms,
};
use rust_decimal::Decimal;
use tracing::warn;

#[derive(Args, Debug)]
pub(crate) struct TradeCloseArgs {
    #[command(flatten)]
    market: MarketArgs,
    #[command(flatten)]
    strategy: StrategyArgs,
    #[arg(long)]
    run_id: Option<String>,
    #[command(flatten)]
    confirm: ConfirmArgs,
}

pub(crate) async fn handle_trade_close(ctx: &AppContext, args: TradeCloseArgs) -> Result<()> {
    let store = &ctx.store;
    // Credential gate before parsing, preserving the pre-split dispatch
    // ordering.
    let signed = ctx.require_signed("trade close requires exchange credentials")?;
    let market = parse_market(ctx.exchange_id(), args.market.symbol, args.market.interval)?;
    // The run is settled before the first request, so every refusal below
    // leaves the exchange untouched.
    let mut run_state = if let Some(run_id) = args.run_id {
        store
            .load_run_state(&run_id)?
            .ok_or_else(|| anyhow!("no run found for run_id={run_id}"))?
    } else {
        store
            .latest_run_for_market(&market, &args.strategy.strategy_name)?
            .ok_or_else(|| {
                anyhow!(
                    "no run found for market={} interval={} strategy={}; runs are selected \
                     by --interval and --strategy-name, so pass them explicitly if the bot \
                     used non-default values: a Python strategy's run is named by its entry, \
                     as in --strategy-name sma_cross.py:SmaCross",
                    market.symbol,
                    market.interval,
                    args.strategy.strategy_name
                )
            })?
    };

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

    let qty = round_quantity_for_rules(free_base_qty.min(run_state.position.qty), &rules);
    println!("run_id: {}", run_state.run_id);
    println!("sell_qty: {}", qty);
    if !args.confirm.yes {
        println!("No order sent. Re-run with --yes to execute the market sell.");
        return Ok(());
    }
    if qty <= Decimal::ZERO {
        bail!("no sellable quantity available for {}", rules.base_asset);
    }
    if run_state.position.is_open() && run_state.position.entry_price.is_none() {
        bail!(
            "run {} has no recorded entry price; closing it here would fabricate PnL. \
             Use `monitor close-position --symbol {} --yes` to sell without writing a trade record",
            run_state.run_id,
            market.symbol
        );
    }
    // The last moment the operator's stop can keep the sell from going out;
    // once it is sent, it is recorded before the command ends.
    if interrupts.asked() {
        bail!("interrupted before the sell was sent; no order sent");
    }

    let order = signed
        .trading
        .submit_market_order(&quantforge::MarketOrderRequest {
            symbol: market.symbol.clone(),
            side: Side::Sell,
            quantity: Some(qty),
            quote_order_qty: None,
            new_client_order_id: Some(format!("manual-close-{}", now_utc_ms())),
        })
        .await?;

    // Journal the order event, but defer any journaling failure until the
    // position mutation below is persisted: the executed sell must be
    // reflected in run state even when the journal write fails. Both are
    // written until the store takes them; the sell is never sent again.
    let fills = FillJournal::new(store).with_interrupts(&interrupts);
    let appended = store.append_order_event(&run_state.run_id, &order);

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
        let tradeable_remnant = round_quantity_for_rules(remaining_qty, &rules);
        let remnant_is_dust = remaining_qty > Decimal::ZERO
            && (tradeable_remnant <= Decimal::ZERO
                || rules
                    .effective_market_min_qty()
                    .map(|min_qty| tradeable_remnant < min_qty)
                    .unwrap_or(false));
        run_state.updated_at_ms = now_utc_ms();
        run_state.last_error = None;

        if remaining_qty > Decimal::ZERO && !remnant_is_dust {
            run_state.position.qty = remaining_qty;
            run_state.status = quantforge::RunStatus::Running;
            run_state.stopped_at_ms = None;
        } else {
            if remnant_is_dust {
                warn!(
                    written_off_qty = %remaining_qty,
                    "position remnant after close is below the tradeable minimum; \
                     writing it off so the run does not wedge on unsellable dust"
                );
            }
            run_state.position = PositionState::flat();
            run_state.status = quantforge::RunStatus::Stopped;
            run_state.stopped_at_ms = Some(run_state.updated_at_ms);
        }
        fills.save_state(&run_state, &order).await?;
        fills
            .append_order_event(&run_state.run_id, &order, appended)
            .await?;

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
                 updated but no closed-trade row was written because its PnL would be fabricated",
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
    } else {
        fills
            .append_order_event(&run_state.run_id, &order, appended)
            .await?;
    }

    print_order(&order);
    Ok(())
}
