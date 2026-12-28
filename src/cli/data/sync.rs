//! `quantforge data sync` — pull klines from the exchange into the store,
//! bounded or following, resuming from the stored high-water mark, and pack
//! each closed window into a segment, until its end, or until Ctrl-C or
//! SIGTERM stops it between two pages. A sync that follows reads the pages
//! again every `--poll-secs`, or with `--transport ws` takes each candle
//! from the exchange's stream as it closes. `--category` names the
//! exchange's product line: Spot, or a futures line, whose contract is
//! looked up in the line's own listing and whose hosts are those of the
//! environment the store is bound to.

use super::line;
use crate::cli::common::{CliCategory, MarketArgs, PollArgs, parse_market, product_line};
use crate::cli::context::AppContext;
use crate::cli::signals;
use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};
use quantforge::{
    Category, DataSyncConfig, DataSyncEngine, MarketDataConnector, SyncTransport, exchange,
    ms_to_rfc3339, parse_rfc3339_to_ms,
};
use std::time::Duration;

#[derive(Args, Debug)]
pub(crate) struct DataSyncArgs {
    #[command(flatten)]
    market: MarketArgs,
    /// Product line of the exchange: spot, or its linear or inverse futures,
    /// read from the hosts of the environment the store is bound to.
    #[arg(long, value_enum, default_value_t = CliCategory::Spot)]
    category: CliCategory,
    /// RFC3339 start time. Omit to begin syncing from the current time.
    #[arg(long)]
    start: Option<String>,
    /// RFC3339 end time. Omit to keep syncing indefinitely.
    #[arg(long)]
    end: Option<String>,
    #[arg(long, default_value_t = 1000)]
    limit: u16,
    /// When --end is set, keep polling until that end boundary is reached.
    #[arg(long, default_value_t = false)]
    follow: bool,
    /// How a sync that follows learns of new candles: rest reads the pages
    /// again every --poll-secs, ws takes each from the exchange's stream as
    /// it closes.
    #[arg(long, env = "QF_TRANSPORT", value_enum, default_value_t = CliTransport::Rest)]
    transport: CliTransport,
    #[command(flatten)]
    poll: PollArgs,
}

/// `--transport`'s values.
#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
pub(crate) enum CliTransport {
    #[value(name = "rest")]
    Rest,
    #[value(name = "ws")]
    Ws,
}

impl From<CliTransport> for SyncTransport {
    fn from(value: CliTransport) -> Self {
        match value {
            CliTransport::Rest => SyncTransport::Rest,
            CliTransport::Ws => SyncTransport::Stream,
        }
    }
}

impl DataSyncArgs {
    /// Whether the sync reads the exchange's Spot line, which the base URL
    /// names.
    pub(crate) fn is_spot(&self) -> bool {
        self.category == CliCategory::Spot
    }
}

pub(crate) async fn handle_data_sync(ctx: &AppContext, args: DataSyncArgs) -> Result<()> {
    let store = &ctx.store;
    let category = Category::from(args.category);
    let line = product_line(ctx.exchange_id(), category)?;
    let market = parse_market(line, args.market.symbol, args.market.interval)?;
    let start_time_ms = args
        .start
        .as_deref()
        .map(parse_rfc3339_to_ms)
        .transpose()
        .context("failed to parse --start")?;
    let end_time_ms = args
        .end
        .as_deref()
        .map(parse_rfc3339_to_ms)
        .transpose()
        .context("failed to parse --end")?;
    let transport = SyncTransport::from(args.transport);
    let futures = match category {
        Category::Spot => None,
        Category::Linear | Category::Inverse => Some(line::futures_market_data(ctx, line)?),
    };
    let client: &dyn MarketDataConnector = match &futures {
        Some(futures) => futures,
        None => ctx.exchange.market_data.as_ref(),
    };
    if transport == SyncTransport::Stream && !client.capabilities().streams.klines {
        bail!(
            "--transport ws needs an exchange that pushes its candles, and {} does not: \
             use --transport rest",
            exchange::name(market.exchange)
        );
    }
    // Before the first request: from here on Ctrl-C and SIGTERM stop the
    // sync between two pages, with what it stored, never where it stands.
    let interrupts = signals::listen()?;
    if let Some(futures) = &futures {
        let instrument = futures.instrument(&market.symbol).await;
        line::describe(&instrument.context("failed to read the contract's listing")?);
    }
    let engine = DataSyncEngine::new(client, store)
        .with_segments(store)
        .with_interrupts(&interrupts);
    let summary = engine
        .run(&DataSyncConfig {
            market,
            start_time_ms,
            end_time_ms,
            batch_limit: args.limit,
            follow: args.follow,
            poll_interval: Duration::from_secs(args.poll.poll_secs),
            max_loops: args.poll.max_loops,
            transport,
        })
        .await?;

    println!("iterations: {}", summary.iterations);
    println!("written: {}", summary.written);
    println!(
        "first_synced_open_time: {}",
        summary
            .first_synced_open_time_ms
            .map(ms_to_rfc3339)
            .unwrap_or_else(|| "none".to_string())
    );
    println!(
        "last_open_time: {}",
        summary
            .last_open_time_ms
            .map(ms_to_rfc3339)
            .unwrap_or_else(|| "none".to_string())
    );
    println!("segments_built: {}", summary.segments_built);
    Ok(())
}
