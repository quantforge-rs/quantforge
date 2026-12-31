//! `quantforge data sync` — pull klines from the exchange into the store,
//! bounded or following, resuming from the stored high-water mark, and pack
//! each closed window into a segment, until its end, or until Ctrl-C or
//! SIGTERM stops it between two pages. A sync that follows reads the pages
//! again every `--poll-secs`, or with `--transport ws` takes each candle
//! from the exchange's stream as it closes. `--category` names the
//! exchange's product line: Spot, or a futures line, whose contract is
//! looked up in the line's own listing and whose hosts are those of the
//! environment the store is bound to.
//!
//! With `--data-source` the candles are another instance's server's, of
//! whichever line, and no exchange is asked anything: the pages are the
//! server's history, and `--transport ws` follows its stream.

use super::line;
use crate::cli::common::{CliCategory, MarketArgs, PollArgs, parse_market, product_line};
use crate::cli::context::AppContext;
use crate::cli::data_source::{self, DataSourceArgs};
use crate::cli::signals;
use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};
use quantforge::net::source::RemoteMarketDataSource;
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
    /// Candles requested per call, capped at the exchange's page size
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
    #[command(flatten)]
    source: DataSourceArgs,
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
    /// Whether the sync asks the exchange's Spot line, which the base URL
    /// names: one that reads a server's bars asks no exchange anything.
    pub(crate) fn asks_spot(&self) -> bool {
        self.category == CliCategory::Spot && !self.source.is_named()
    }

    /// Refuses, before anything is opened, a sync whose `--data-source` is
    /// no server's URL, or whose token may not go to it.
    pub(crate) fn check(&self) -> Result<()> {
        self.source.url().map(drop)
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
    // `check` refused one that is no server's URL before the store was
    // opened.
    let bars_from = args.source.url()?;
    // A server's bars are read from the server, whichever line they are of:
    // the exchange's futures hosts are not asked for them.
    let futures = match (category, &bars_from) {
        (Category::Linear | Category::Inverse, None) => Some(line::futures_market_data(ctx, line)?),
        _ => None,
    };
    let exchange: &dyn MarketDataConnector = match &futures {
        Some(futures) => futures,
        None => ctx.exchange.market_data.as_ref(),
    };
    // A server sends its bars to whoever follows it.
    if bars_from.is_none()
        && transport == SyncTransport::Stream
        && !exchange.capabilities().streams.klines
    {
        bail!(
            "--transport ws needs an exchange that pushes its candles, and {} does not: \
             use --transport rest",
            exchange::name(market.exchange)
        );
    }
    if let Some(server) = &bars_from {
        data_source::warn_unchecked(ctx, server);
    }
    // Before the first request: from here on Ctrl-C and SIGTERM stop the
    // sync between two pages, with what it stored, never where it stands.
    let interrupts = signals::listen()?;
    if let Some(futures) = &futures {
        let instrument = futures.instrument(&market.symbol).await;
        line::describe(&instrument.context("failed to read the contract's listing")?);
    }
    let server = match bars_from {
        Some(server) => {
            let client = data_source::connect(server, args.source.token(), &market).await?;
            Some(RemoteMarketDataSource::new(client, line))
        }
        None => None,
    };
    let client: &dyn MarketDataConnector = match &server {
        Some(server) => server,
        None => exchange,
    };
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
