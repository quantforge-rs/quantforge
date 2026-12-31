//! `quantforge monitor watch` — repeat the status report on an interval
//! until Ctrl-C, SIGTERM or `--max-loops`; one that comes during a report
//! stops the watch once that report is printed.

use super::status::{self, ReportedRunArgs};
use crate::cli::common::{MarketArgs, PollArgs};
use crate::cli::context::AppContext;
use crate::cli::signals;
use anyhow::Result;
use clap::Args;
use quantforge::SignedConnectors;
use std::time::Duration;

#[derive(Args, Debug)]
pub(crate) struct MonitorWatchArgs {
    #[command(flatten)]
    market: MarketArgs,
    #[command(flatten)]
    run: ReportedRunArgs,
    /// Recent account trades to show
    #[arg(long, default_value_t = 10)]
    recent_trades: usize,
    #[command(flatten)]
    poll: PollArgs,
}

pub(crate) async fn handle_monitor_watch(
    ctx: &AppContext,
    signed: SignedConnectors<'_>,
    args: MonitorWatchArgs,
) -> Result<()> {
    // Before the first request: from here on Ctrl-C and SIGTERM end the
    // watch after the report in hand, never in the middle of it.
    let interrupts = signals::listen()?;
    let mut loops = 0usize;
    loop {
        println!("---");
        status::render_status(ctx, signed, &args.market, &args.run, args.recent_trades).await?;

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
