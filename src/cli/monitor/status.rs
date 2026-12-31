//! `quantforge monitor status` — one-shot report of balances, run state,
//! open orders, recent trades, and the replacements still open. The run is
//! the latest on the market of the strategy `--entry` names, or the one
//! `--run-id` does; with neither, the report shows the account alone, and
//! says so. Beside a live run stands what its account log holds: whether
//! the exchange's stream feeds it, whether the log may lack fills, and the
//! balances the run last knew; and where its journal and the exchange
//! differ ([`super::reconciliation`]).

use super::reconciliation::{self, standing};
use crate::cli::common::{MarketArgs, parse_market, venue_id};
use crate::cli::context::AppContext;
use anyhow::{Result, anyhow, bail};
use clap::Args;
// The execution vocabulary is used through its module (src/lib.rs).
use quantforge::model::execution::ExecutionScope;
use quantforge::{
    AccountEvent, AccountEventKind, AccountFeed, AccountRecord, AccountView, AnyStore, BotRunState,
    ExecutionStore, MarketId, RunJournalStore, SignedConnectors, ms_to_rfc3339, now_utc_ms,
};

/// How many of a run's latest feed rows are searched for a gap in its fills:
/// years of them, at the two or so that a day's reconnect leaves. One more
/// is read, which says whether older ones were left out.
const FEED_ROWS: usize = 10_000;

/// `--entry` or `--run-id`, and at most one of them: the run a report shows
/// beside the account.
#[derive(Args, Debug)]
#[group(multiple = false)]
pub(super) struct ReportedRunArgs {
    /// Strategy whose latest run on the market is reported: its entry, as
    /// `trade run` prints it after `strategy:`. With neither --entry nor
    /// --run-id the report shows the account alone
    #[arg(long)]
    entry: Option<String>,
    /// Run to report
    #[arg(long)]
    run_id: Option<String>,
}

#[derive(Args, Debug)]
pub(crate) struct MonitorStatusArgs {
    #[command(flatten)]
    market: MarketArgs,
    #[command(flatten)]
    run: ReportedRunArgs,
    /// Recent account trades to show
    #[arg(long, default_value_t = 10)]
    recent_trades: usize,
}

pub(crate) async fn handle_monitor_status(
    ctx: &AppContext,
    signed: SignedConnectors<'_>,
    args: MonitorStatusArgs,
) -> Result<()> {
    render_status(ctx, signed, &args.market, &args.run, args.recent_trades).await
}

/// Fetches and prints the whole status report. Shared by `monitor status`
/// and every iteration of `monitor watch`.
pub(super) async fn render_status(
    ctx: &AppContext,
    signed: SignedConnectors<'_>,
    market_args: &MarketArgs,
    run_args: &ReportedRunArgs,
    recent_trades: usize,
) -> Result<()> {
    let (store, market_data) = (&ctx.store, ctx.exchange.market_data.as_ref());
    let market = parse_market(
        market_data.exchange_id(),
        market_args.symbol.clone(),
        market_args.interval.clone(),
    )?;
    // Read before the first request, so that a run the report cannot show
    // is refused with nothing asked of the exchange.
    let run = reported_run(store, &market, run_args)?;
    let identity = match &run {
        Some(run) => store.run_identity(&run.run_id)?,
        None => None,
    };
    let rules = market_data.fetch_symbol_rules(&market.symbol).await?;
    let balances = signed.account.account_balances().await?;
    let open_orders = signed.trading.open_orders(Some(&market.symbol)).await?;
    let read = reconciliation::trades_to_read(run.as_ref(), recent_trades);
    let trades = signed.account.recent_trades(&market.symbol, read).await?;
    let compared = match &run {
        Some(run) => {
            let seen = AccountView {
                open_orders: &open_orders,
                balances: &balances,
                trades: &trades,
            };
            Some(standing(ctx, signed, run, identity.as_ref(), &rules, seen).await)
        }
        None => None,
    };
    // The latest that were asked for: the newest are listed last.
    let trades = &trades[trades.len().saturating_sub(recent_trades)..];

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
        println!(
            "run_identity: {}",
            identity.as_ref().map_or_else(
                || "unknown".to_string(),
                |identity| identity.source.to_string()
            )
        );
        // Two keys may be one account's, so this says no more than it knows.
        let account = identity.and_then(|identity| identity.account);
        if account.is_some() && account != ctx.venue_account() {
            println!(
                "hint: the run was recorded under another API key than this command's; its \
                 position, its feed and its balances may be another account's than the balances, \
                 orders and trades below"
            );
        }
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
        let newest = |kind, rows| store.list_account_events(&run.run_id, kind, rows);
        let feeds = newest(AccountEventKind::Feed, FEED_ROWS + 1)?;
        print_feed(&feeds);
        println!("fill_gap: {}", fill_gap(&feeds, FEED_ROWS));
        print_known_balances(&newest(AccountEventKind::Balances, 1)?);
        if let Some(compared) = compared {
            compared.print();
        }
        reconciliation::print_last(&newest(AccountEventKind::Reconciliation, 1)?);
    } else if run_args.entry.is_some() {
        println!("latest_run_id: none");
        println!(
            "hint: runs are found by --interval and --entry; pass the interval the bot traded \
             on and the entry its `strategy:` line named"
        );
    } else {
        println!(
            "hint: no run was named, so none is shown; name a strategy's latest run with \
             --entry, or any run with --run-id"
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

    // The account's replacements on the market that are still pending or
    // of unknown outcome: `monitor replace-order` for the same order
    // resumes one. Another account's are not shown beside this one's
    // balances and orders, and a store bound to no environment holds none.
    let account =
        ctx.identity
            .environment
            .zip(ctx.venue_account())
            .map(|(environment, account)| {
                ExecutionScope::of_account(ctx.exchange_id(), environment, account)
            });
    let open: Vec<_> = store
        .unsettled_replacements()?
        .into_iter()
        .filter(|operation| {
            let instrument = operation.record.instrument();
            Some(operation.record.scope()) == account.as_ref()
                && instrument.exchange == market.exchange
                && instrument.symbol == market.symbol
        })
        .collect();
    println!("open_replacements: {}", open.len());
    for operation in &open {
        let record = &operation.record;
        if let Some(replacement) = record.replacement() {
            println!(
                "  operation_id={} state={} replaces={} replaced_by={}",
                record.id(),
                replacement.state().as_str(),
                replacement.original(),
                replacement
                    .replacement()
                    .map_or_else(|| "none".to_string(), ToString::to_string)
            );
        }
    }

    Ok(())
}

/// What feeds the run of its orders and balances, as the newest of `rows`,
/// its account log's, says, and since when: `stream`, `polling` with why, or
/// `ended` with the run; `none` where the run has no such row, as a dry run
/// has none.
fn print_feed(rows: &[AccountRecord]) {
    let feed = rows.iter().find_map(|row| match &row.event {
        AccountEvent::Feed(feed) => Some((feed, ms_to_rfc3339(row.recorded_at_ms))),
        _ => None,
    });
    match feed {
        Some((AccountFeed::Live { connection, .. }, since)) => {
            println!("account_feed: stream since={since} connection={connection}");
        }
        // Quoted, as the exchange's own words may be among it.
        Some((AccountFeed::Polling { reason, .. }, since)) => {
            println!("account_feed: polling since={since} reason={reason:?}");
        }
        Some((AccountFeed::Ended, since)) => println!("account_feed: ended since={since}"),
        None => println!("account_feed: none"),
    }
}

/// Since when the account log may lack fills: since the first of `rows`,
/// the newest first, that says so. No later read brings those back, so it
/// holds however well the stream did since; `none` where no row says so.
/// With more rows than the `searched` a report goes by, older ones were not
/// read, and one of them may have said so first: the time is then `or
/// earlier`, and where no row read says so the answer is `unknown`.
fn fill_gap(rows: &[AccountRecord], searched: usize) -> String {
    let gap = rows.iter().rfind(|row| {
        matches!(
            row.event,
            AccountEvent::Feed(AccountFeed::Live {
                complete: false,
                ..
            })
        )
    });
    let since = gap.map(|row| format!("since={}", ms_to_rfc3339(row.recorded_at_ms)));
    match (since, rows.len() > searched) {
        (Some(since), false) => since,
        (Some(since), true) => format!("{since} or earlier"),
        (None, false) => "none".to_string(),
        (None, true) => "unknown".to_string(),
    }
}

/// The balances the run last knew, as the newest row of its account log
/// has them, and since when: beside the exchange's own, which this command
/// asks for.
fn print_known_balances(newest: &[AccountRecord]) {
    let known = newest.iter().find_map(|row| match &row.event {
        AccountEvent::Balances { source, balances } => Some((row, source, balances)),
        _ => None,
    });
    let Some((row, source, balances)) = known else {
        println!("run_balances: none");
        return;
    };
    let since = ms_to_rfc3339(row.recorded_at_ms);
    println!("run_balances: since={since} source={source}");
    for balance in balances {
        println!(
            "  {} free={} locked={}",
            balance.asset, balance.free, balance.locked
        );
    }
}

/// The run a report shows: the one `--run-id` names, or the latest run on
/// the market of the strategy `--entry` names, if there is one; with
/// neither, none. A run named by its ID is refused where the store holds
/// none by that ID, and where it was recorded for another market than the
/// report's: the report shows it beside this market's balances, orders and
/// trades. The interval and the strategy are not compared: they change none
/// of those.
fn reported_run(
    store: &AnyStore,
    market: &MarketId,
    args: &ReportedRunArgs,
) -> Result<Option<BotRunState>> {
    let Some(run_id) = &args.run_id else {
        return match &args.entry {
            Some(entry) => Ok(store.latest_run_for_market(market, entry)?),
            None => Ok(None),
        };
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

#[cfg(test)]
mod tests {
    use super::*;
    use quantforge::TimestampMs;

    fn live(recorded_at_ms: TimestampMs, complete: bool) -> AccountRecord {
        let feed = AccountFeed::Live {
            connection: 1,
            subscription: "0".to_string(),
            orders: 0,
            fills: 0,
            complete,
        };
        AccountRecord::new("run", AccountEvent::Feed(feed), None, recorded_at_ms)
    }

    #[test]
    fn a_fill_gap_is_dated_no_further_back_than_the_feed_rows_read_reach() {
        // The newest first, as a store lists them.
        let rows = [
            live(180_000, true),
            live(120_000, false),
            live(60_000, false),
            live(0, true),
        ];
        assert_eq!(fill_gap(&rows, 4), "since=1970-01-01T00:01:00Z");
        assert_eq!(fill_gap(&rows[..1], 4), "none");
        // One row more than a report goes by: older ones were left out.
        assert_eq!(fill_gap(&rows, 3), "since=1970-01-01T00:01:00Z or earlier");
        assert_eq!(fill_gap(&rows[..1], 0), "unknown");
    }
}
