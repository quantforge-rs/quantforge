//! `quantforge serve run --ingest` — the markets a server takes in itself:
//! each one is followed from the exchange by the data sync engine, from the
//! bar after the last one the store holds, or from the next bar to open
//! where it holds none, and each bar is handed to the sessions of `/stream`
//! once the store has it, never before. A market's sync runs on a thread of
//! its own, so that the store's writes never hold a route up, goes on
//! through an exchange or a store that fails, and stops with the server.

use crate::cli::common::{CliCategory, parse_market, product_line};
use crate::cli::context::AppContext;
use crate::cli::data::{CliTransport, futures_market_data};
use anyhow::{Context, Result, bail};
use clap::Args;
use quantforge::server::LiveBars;
use quantforge::{
    AnyStore, CandleStore, Category, DataSyncConfig, DataSyncEngine, Interrupts,
    MarketDataConnector, MarketId, SyncTransport, exchange, ms_to_rfc3339,
};
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tracing::{error, info};

/// Help section for what the server takes in from the exchange.
const INGEST_HEADING: &str = "Ingestion";

/// The most candles one page of an ingested market asks for: as many as an
/// exchange serves at most, which the connector then holds it to.
const PAGE: u16 = 1000;

/// All that one store call of an ingested market may take, waits and
/// statements together: as long as a store gives a statement by itself.
const CALL_BUDGET: Duration = Duration::from_secs(30);

#[derive(Args, Debug)]
pub(crate) struct IngestArgs {
    /// Market to take in from the exchange and publish on /stream as each bar closes, as SYMBOL:INTERVAL; repeat it, or separate markets with commas
    #[arg(
        long,
        env = "QF_INGEST",
        help_heading = INGEST_HEADING,
        value_name = "SYMBOL:INTERVAL",
        value_delimiter = ','
    )]
    ingest: Vec<String>,

    /// Product line of the exchange that the --ingest markets trade on
    #[arg(
        long,
        env = "QF_INGEST_CATEGORY",
        help_heading = INGEST_HEADING,
        value_name = "CATEGORY",
        value_enum,
        default_value_t = CliCategory::Spot
    )]
    ingest_category: CliCategory,

    /// How the --ingest markets' new bars are learned of: rest reads the pages again every --ingest-poll-secs, ws takes each bar from the exchange's stream as it closes
    #[arg(
        long,
        env = "QF_INGEST_TRANSPORT",
        help_heading = INGEST_HEADING,
        value_name = "TRANSPORT",
        value_enum,
        default_value_t = CliTransport::Rest
    )]
    ingest_transport: CliTransport,

    /// Seconds between two reads of an --ingest market's pages
    #[arg(
        long,
        env = "QF_INGEST_POLL_SECS",
        help_heading = INGEST_HEADING,
        value_name = "SECS",
        default_value_t = 5,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    ingest_poll_secs: u64,
}

impl IngestArgs {
    /// Refuses, before anything is opened, a market that is not written as
    /// `SYMBOL:INTERVAL`, and one named twice.
    pub(crate) fn check(&self) -> Result<()> {
        self.names().map(|_| ())
    }

    /// Whether the server takes in the Spot line, which the base URL names.
    pub(crate) fn is_spot(&self) -> bool {
        self.ingest_category == CliCategory::Spot
    }

    /// Whether the server takes in any market.
    pub(crate) fn is_empty(&self) -> bool {
        self.ingest.is_empty()
    }

    /// The symbol and interval of each market `--ingest` names, in turn.
    fn names(&self) -> Result<Vec<(String, String)>> {
        let mut names: Vec<(String, String)> = Vec::new();
        for raw in &self.ingest {
            let (symbol, interval) = raw
                .split_once(':')
                .filter(|(symbol, interval)| !symbol.is_empty() && !interval.is_empty())
                .with_context(|| {
                    format!(
                        "--ingest takes a market as SYMBOL:INTERVAL, such as BTCUSDT:1m, and \
                         `{raw}` is not one"
                    )
                })?;
            // The line is known only once the exchange is: any one of them
            // says whether the two names can be read.
            let market = parse_market(exchange::DEFAULT_EXCHANGE, symbol.into(), interval.into())
                .with_context(|| format!("failed to parse --ingest {raw}"))?;
            let name = (market.symbol.to_string(), market.interval.to_string());
            if names.contains(&name) {
                bail!(
                    "--ingest names {} {} twice: a server takes a market in once",
                    name.0,
                    name.1
                );
            }
            names.push(name);
        }
        Ok(names)
    }

    /// What the server takes in: each market on the product line
    /// `--ingest-category` names, and the connector that reads that line.
    /// Refuses, before any request, a line the exchange does not have, a
    /// futures line whose store names no environment for it, and a stream
    /// the exchange does not push.
    pub(crate) fn plan(&self, ctx: &AppContext) -> Result<Plan> {
        let transport = SyncTransport::from(self.ingest_transport);
        let poll_interval = Duration::from_secs(self.ingest_poll_secs);
        let names = self.names()?;
        if names.is_empty() {
            return Ok(Plan {
                markets: Vec::new(),
                source: Arc::clone(&ctx.exchange.market_data),
                transport,
                poll_interval,
            });
        }
        let category = Category::from(self.ingest_category);
        let line = product_line(ctx.exchange_id(), category)?;
        let source: Arc<dyn MarketDataConnector> = match category {
            Category::Spot => Arc::clone(&ctx.exchange.market_data),
            Category::Linear | Category::Inverse => Arc::new(futures_market_data(ctx, line)?),
        };
        if transport == SyncTransport::Stream && !source.capabilities().streams.klines {
            bail!(
                "--ingest-transport ws needs an exchange that pushes its candles, and {} does \
                 not: use --ingest-transport rest",
                exchange::name(line)
            );
        }
        let markets = names
            .into_iter()
            .map(|(symbol, interval)| parse_market(line, symbol, interval))
            .collect::<Result<_>>()?;
        Ok(Plan {
            markets,
            source,
            transport,
            poll_interval,
        })
    }
}

/// The markets a server takes in, and how.
pub(crate) struct Plan {
    markets: Vec<MarketId>,
    source: Arc<dyn MarketDataConnector>,
    transport: SyncTransport,
    poll_interval: Duration,
}

impl Plan {
    /// Starts each market's sync on a thread of its own, from the bar after
    /// the last one `store` holds of it, and prints the market's `ingest:`
    /// line. Each bar it stores is handed to `live` once the store has it.
    pub(crate) fn start(self, store: &AnyStore, live: &LiveBars) -> Result<Ingestion> {
        let interrupts = Interrupts::new();
        let (running, ended) = mpsc::channel::<()>(1);
        let runtime = Handle::current();
        for market in self.markets {
            let newest = store.max_open_time_ms(&market).with_context(|| {
                format!(
                    "failed to read the newest stored bar of {} {} {}",
                    market.exchange, market.symbol, market.interval
                )
            })?;
            let cfg = DataSyncConfig {
                start_time_ms: newest.map(|ms| ms.saturating_add(market.interval.step_ms())),
                end_time_ms: None,
                batch_limit: PAGE,
                follow: true,
                poll_interval: self.poll_interval,
                max_loops: None,
                transport: self.transport,
                market,
            };
            println!(
                "ingest: {} {} {}",
                cfg.market.exchange, cfg.market.symbol, cfg.market.interval
            );
            info!(
                exchange = %cfg.market.exchange,
                symbol = %cfg.market.symbol,
                interval = %cfg.market.interval,
                from = %cfg.start_time_ms.map_or_else(
                    || "the next bar to open".to_string(),
                    ms_to_rfc3339
                ),
                "taking the market in"
            );
            let syncing = Syncing {
                cfg,
                source: Arc::clone(&self.source),
                store: store.within(CALL_BUDGET),
                live: live.clone(),
                interrupts: interrupts.clone(),
                _running: running.clone(),
            };
            let runtime = runtime.clone();
            // A thread of the process, not one of the runtime's: a store
            // call blocks it, and a server stopped without waiting must not
            // wait for it either.
            std::thread::Builder::new()
                .name(format!("ingest-{}", syncing.cfg.market.symbol))
                .spawn(move || runtime.block_on(syncing.run()))
                .context("failed to start a thread for an ingested market")?;
        }
        Ok(Ingestion { interrupts, ended })
    }
}

/// One market's sync, and what it runs on.
struct Syncing {
    cfg: DataSyncConfig,
    source: Arc<dyn MarketDataConnector>,
    store: AnyStore,
    live: LiveBars,
    interrupts: Interrupts,
    /// Dropped as the sync ends, which is how its server learns of it.
    _running: mpsc::Sender<()>,
}

impl Syncing {
    /// Follows the market until the server stops, through whatever fails.
    async fn run(self) {
        let market = &self.cfg.market;
        let synced = DataSyncEngine::new(self.source.as_ref(), &self.store)
            .with_segments(&self.store)
            .with_publisher(&self.live)
            .with_interrupts(&self.interrupts)
            .unattended()
            .run(&self.cfg)
            .await;
        match synced {
            Ok(summary) => info!(
                exchange = %market.exchange,
                symbol = %market.symbol,
                interval = %market.interval,
                written = summary.written,
                "stopped taking the market in"
            ),
            // The plan refused what the engine refuses, before it started.
            Err(refused) => error!(
                %refused,
                exchange = %market.exchange,
                symbol = %market.symbol,
                interval = %market.interval,
                "the market is not taken in"
            ),
        }
    }
}

/// The markets a running server takes in.
pub(crate) struct Ingestion {
    interrupts: Interrupts,
    /// Answers once every market's sync has ended.
    ended: mpsc::Receiver<()>,
}

impl Ingestion {
    /// Asks every market's sync to stop, and returns once each has: after
    /// the page or the bar it has in hand is stored and handed on, and
    /// before another is asked for.
    pub(crate) async fn stop(&mut self) {
        self.interrupts.interrupt();
        // Nothing is ever sent: the channel closes as the last sync ends.
        while self.ended.recv().await.is_some() {}
    }
}
