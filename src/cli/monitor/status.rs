//! `quantforge monitor status` — one-shot report of balances, run state,
//! open orders, and recent trades. The run is the latest of its strategy on
//! the market, or the one `--run-id` names.

use crate::cli::common::{MarketArgs, StrategyArgs, parse_market, venue_id};
use anyhow::{Result, anyhow, bail};
use clap::Args;
use quantforge::{
    AnyStore, BotRunState, MarketDataConnector, MarketId, RunJournalStore, SignedConnectors,
    ms_to_rfc3339, now_utc_ms,
};

/// `--strategy-name` and `--run-id`: the run a report shows.
#[derive(Args, Debug)]
pub(super) struct ReportedRunArgs {
    #[command(flatten)]
    strategy: StrategyArgs,
    /// Run to report; omitted, the latest run for the market and
    /// --strategy-name
    #[arg(long)]
    run_id: Option<String>,
}

#[derive(Args, Debug)]
pub(crate) struct MonitorStatusArgs {
    #[command(flatten)]
    market: MarketArgs,
    #[command(flatten)]
    run: ReportedRunArgs,
    #[arg(long, default_value_t = 10)]
    recent_trades: usize,
}

pub(crate) async fn handle_monitor_status(
    store: &AnyStore,
    market_data: &dyn MarketDataConnector,
    signed: SignedConnectors<'_>,
    args: MonitorStatusArgs,
) -> Result<()> {
    render_status(
        store,
        market_data,
        signed,
        &args.market,
        &args.run,
        args.recent_trades,
    )
    .await
}

/// Fetches and prints the whole status report. Shared by `monitor status`
/// and every iteration of `monitor watch`.
pub(super) async fn render_status(
    store: &AnyStore,
    market_data: &dyn MarketDataConnector,
    signed: SignedConnectors<'_>,
    market_args: &MarketArgs,
    run_args: &ReportedRunArgs,
    recent_trades: usize,
) -> Result<()> {
    let market = parse_market(
        market_data.exchange_id(),
        market_args.symbol.clone(),
        market_args.interval.clone(),
    )?;
    // Read before the first request, so that a run the report cannot show
    // is refused with nothing asked of the exchange.
    let run = reported_run(store, &market, run_args)?;
    let rules = market_data.fetch_symbol_rules(&market.symbol).await?;
    let balances = signed.account.account_balances().await?;
    let open_orders = signed.trading.open_orders(Some(&market.symbol)).await?;
    let trades = signed
        .account
        .recent_trades(&market.symbol, recent_trades)
        .await?;

    println!("symbol: {}", market.symbol);
    println!("base_asset: {}", rules.base_asset);
    println!("quote_asset: {}", rules.quote_asset);
    println!("time_utc_ms: {}", now_utc_ms());

    if let Some(run) = run {
        // The key says how the run was chosen: by its ID, or as the latest.
        let key = if run_args.run_id.is_some() {
            "run_id"
        } else {
            "latest_run_id"
        };
        println!("{key}: {}", run.run_id);
        let identity = store.run_identity(&run.run_id)?;
        println!(
            "run_identity: {}",
            identity.map_or_else(
                || "unknown".to_string(),
                |identity| identity.source.to_string()
            )
        );
        println!("run_status: {}", run.status.as_str());
        println!(
            "last_processed_open_time: {}",
            run.last_processed_open_time_ms
                .map(ms_to_rfc3339)
                .unwrap_or_else(|| "none".to_string())
        );
        println!("position_qty: {}", run.position.qty);
        println!(
            "entry_price: {}",
            run.position
                .entry_price
                .map(|value| value.to_string())
                .unwrap_or_else(|| "none".to_string())
        );
    } else {
        println!("latest_run_id: none");
        println!(
            "hint: runs are selected by --interval and --strategy-name; pass them \
             explicitly if the bot used non-default values: a Python strategy's run is \
             named by its entry, as in --strategy-name sma_cross.py:SmaCross"
        );
    }

    println!("balances:");
    for balance in balances.iter().filter(|balance| {
        balance.asset.eq_ignore_ascii_case(&rules.base_asset)
            || balance.asset.eq_ignore_ascii_case(&rules.quote_asset)
    }) {
        println!(
            "  {} free={} locked={}",
            balance.asset, balance.free, balance.locked
        );
    }

    println!("open_orders: {}", open_orders.len());
    for order in open_orders.iter().take(10) {
        println!(
            "  id={} side={} status={} qty={} avg_price={}",
            venue_id(order.order_id.as_ref()),
            order.side,
            order.status.as_str(),
            order
                .executed_qty
                .map(|value| value.to_string())
                .unwrap_or_else(|| "n/a".to_string()),
            order
                .average_price()
                .map(|value| value.to_string())
                .unwrap_or_else(|| "n/a".to_string())
        );
    }

    println!("recent_trades: {}", trades.len());
    for trade in trades.iter().take(10) {
        println!(
            "  id={} order_id={} side={} qty={} price={} commission={} {} time={}",
            trade.trade_id,
            trade.order_id,
            trade.side,
            trade.qty,
            trade.price,
            trade.commission,
            trade.commission_asset.as_deref().unwrap_or("?"),
            ms_to_rfc3339(trade.time_ms),
        );
    }

    Ok(())
}

/// The run a report shows: the one `--run-id` names, or else the latest
/// run of `--strategy-name` on the market, if there is one. A run of the
/// first kind is refused where the store holds none by that ID, and where
/// it was recorded for another market than the report's: the report shows
/// it beside this market's balances, orders and trades. The interval and
/// the strategy are not compared: they change none of those.
fn reported_run(
    store: &AnyStore,
    market: &MarketId,
    args: &ReportedRunArgs,
) -> Result<Option<BotRunState>> {
    let Some(run_id) = &args.run_id else {
        return Ok(store.latest_run_for_market(market, &args.strategy.strategy_name)?);
    };
    let run = store
        .load_run_state(run_id)?
        .ok_or_else(|| anyhow!("no run found for run_id={run_id}"))?;
    if run.market.exchange != market.exchange || run.market.symbol != market.symbol {
        bail!(
            "run {} was recorded for market {} {}, but this invocation targets {} {}; \
             refusing to report it beside another market's balances and trades",
            run.run_id,
            run.market.exchange,
            run.market.symbol,
            market.exchange,
            market.symbol
        );
    }
    Ok(Some(run))
}
