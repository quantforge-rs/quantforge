//! `quantforge monitor watch` — repeat the status report on an interval
//! until Ctrl-C, SIGTERM or `--max-loops`; one that comes during a report
//! stops the watch once that report is printed.

use super::status::{self, ReportedRunArgs};
use crate::cli::common::{MarketArgs, PollArgs};
use crate::cli::signals;
use anyhow::Result;
use clap::Args;
// The execution vocabulary is used through its module (src/lib.rs).
use quantforge::model::execution::ExecutionScope;
use quantforge::{AnyStore, MarketDataConnector, SignedConnectors};
use std::time::Duration;

#[derive(Args, Debug)]
pub(crate) struct MonitorWatchArgs {
    #[command(flatten)]
    market: MarketArgs,
    #[command(flatten)]
    run: ReportedRunArgs,
    #[arg(long, default_value_t = 10)]
    recent_trades: usize,
    #[command(flatten)]
    poll: PollArgs,
}

pub(crate) async fn handle_monitor_watch(
    store: &AnyStore,
    market_data: &dyn MarketDataConnector,
    signed: SignedConnectors<'_>,
    account: Option<&ExecutionScope>,
    args: MonitorWatchArgs,
) -> Result<()> {
    // Before the first request: from here on Ctrl-C and SIGTERM end the
    // watch after the report in hand, never in the middle of it.
    let interrupts = signals::listen()?;
    let mut loops = 0usize;
    loop {
        println!("---");
        status::render_status(
            store,
            market_data,
            signed,
            account,
            &args.market,
            &args.run,
            args.recent_trades,
        )
        .await?;

        loops += 1;
        if args.poll.max_loops.map(|max| loops >= max).unwrap_or(false) {
            break;
        }

        if interrupts
            .sleep(Duration::from_secs(args.poll.poll_secs))
            .await
        {
            break;
        }
    }

    Ok(())
}
