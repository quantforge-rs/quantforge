//! `quantforge trade run` — the polling strategy bot, dry-run by default;
//! live mode sits behind the confirmation and credential gates. It runs a
//! Python strategy, which answers from a worker of the command's own
//! (`session`) in either mode. With `--data-source` its bars are another
//! instance's server's, read in the exchange's place: the market's rules
//! and a live run's orders stay with the exchange, and a server that goes
//! away under the run is waited for.

use std::path::PathBuf;

use crate::cli::common::{CliExecutionMode, MarketArgs, parse_market, parse_positive_decimal};
use crate::cli::context::{self, AppContext, display_url};
use crate::cli::data_source::{self, DataSourceArgs};
use crate::cli::signals;
use crate::cli::strategy::{Draft, STRATEGY_HEADING, check_python};
use anyhow::{Context, Result};
use clap::Args;
use quantforge::server::sandbox_exists;
use quantforge::{LiveTradeConfig, RunStrategy, exchange, ms_to_rfc3339};
use std::time::Duration;
use tracing::warn;

use super::session;

/// What the preview and the question of a live run add on a system where
/// the strategy's worker has no sandbox: any system but Linux, and a Linux
/// whose kernel has no Landlock or whose CPU this build has no seccomp
/// filter for. That much is known before any worker starts
/// (`sandbox_exists`), so it is said before the operator confirms; what a
/// kernel refuses only as a worker puts a guard on is known once the
/// worker has started, and warned of then (`session`).
const UNGUARDED: &str = "note: the strategy's worker is not sandboxed on this system: the \
     strategy reaches what its user reaches, which can include the exchange credentials; trade \
     live only with a strategy you trust with the account";

#[derive(Args, Debug)]
pub(crate) struct TradeRunArgs {
    #[command(flatten)]
    market: MarketArgs,
    /// Quote amount spent per entry; a positive decimal, no less than the
    /// market's minimum notional
    #[arg(long, default_value = "100")]
    quote_order_qty: String,
    /// Execution mode: dry-run runs the strategy and sends no order, live
    /// places real orders
    #[arg(long, value_enum, default_value_t = CliExecutionMode::DryRun)]
    mode: CliExecutionMode,
    /// Confirm a live run; without it the command asks on an interactive
    /// terminal, and anywhere else only previews the run
    // Declared here, not by `ConfirmArgs`: its text promises a preview, and a
    // live run on a terminal asks instead.
    #[arg(long, default_value_t = false)]
    yes: bool,
    // poll_secs/max_loops stay raw here: they are not adjacent in this
    // struct, and flattening PollArgs would reorder `trade run --help`.
    /// Seconds to wait between polls; at least 1
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u64).range(1..))]
    poll_secs: u64,
    /// Closed candles loaded to warm up the strategy before the first poll
    #[arg(long, default_value_t = 300)]
    bootstrap_bars: usize,
    /// Act on the warm-up signal in the first loop, which may place an order
    /// immediately
    #[arg(long, default_value_t = false)]
    bootstrap_enter: bool,
    /// Candles requested per call, capped at the exchange's page size
    #[arg(long, default_value_t = 1000)]
    limit: u16,
    /// Run to resume, under the market, strategy bundle, mode, environment
    /// and account it started with; omitted, a new run starts with a flat
    /// position
    #[arg(long)]
    run_id: Option<String>,
    /// Stop after this many loop iterations; omitted, no limit
    #[arg(long)]
    max_loops: Option<usize>,
    #[command(flatten)]
    source: DataSourceArgs,
    /// Python strategy to run, in either mode: a .py file, or a directory
    /// to bundle, whose own quantforge.toml is used as it is. It runs in the
    /// interpreter --python names
    #[arg(long, help_heading = STRATEGY_HEADING)]
    strategy: PathBuf,
    /// The strategy's file and class, as in strategy.py:MyStrategy, for a
    /// --strategy without a quantforge.toml
    #[arg(long, help_heading = STRATEGY_HEADING)]
    entry: Option<String>,
    /// The strategy's parameters as TOML key = value pairs, as in
    /// fast=20,slow=50, for a --strategy without a quantforge.toml
    #[arg(long, requires = "entry", help_heading = STRATEGY_HEADING)]
    params: Option<String>,
    /// Python interpreter that runs the --strategy, with quantforge-py of
    /// this release installed beside it, such as a virtualenv's bin/python
    // Read as an option: `check` refuses a run without one with what to
    // install, where clap would say only that the flag is missing.
    #[arg(long, env = "QF_PYTHON", value_name = "PATH", help_heading = STRATEGY_HEADING)]
    python: Option<PathBuf>,
}

impl TradeRunArgs {
    pub(super) fn is_live(&self) -> bool {
        matches!(self.mode, CliExecutionMode::Live)
    }

    /// Refuses, before anything is opened, a run that names no interpreter
    /// for its strategy, or one that is no file, and one whose
    /// `--data-source` is no server's URL: in live mode too, where it comes
    /// before the confirmation, as every flag's check does.
    pub(super) fn check(&self) -> Result<()> {
        check_python(self.python.as_deref(), "")?;
        self.source.url().map(drop)
    }
}

pub(crate) async fn handle_trade_run(ctx: &AppContext, args: TradeRunArgs) -> Result<()> {
    let market_data = ctx.exchange.market_data.as_ref();
    let base_url = &ctx.base_url;
    let market = parse_market(ctx.exchange_id(), args.market.symbol, args.market.interval)?;
    let quote_order_qty = parse_positive_decimal("--quote-order-qty", &args.quote_order_qty)?;
    // `check` refused one that is no server's URL before the store was
    // opened.
    let bars_from = args.source.url()?;
    let draft = Draft::read(
        &args.strategy,
        args.entry.as_deref(),
        args.params.as_deref(),
    )?;
    let live = matches!(args.mode, CliExecutionMode::Live);

    // The gates of a live run: the confirmation, then the credentials.
    // Nothing of the strategy runs before both are passed, its worker's
    // start included.
    if live {
        if !args.yes {
            // The name the run would be recorded under.
            let strategy_name = draft.entry();
            let url_note = if market_data.is_production() {
                " (PRODUCTION)"
            } else {
                ""
            };
            let unguarded = !sandbox_exists();
            let interactive = context::is_interactive();
            if !interactive {
                println!("refusing to start live trading without --yes");
                println!(
                    "would run strategy {} on {} {} {}",
                    strategy_name, market.exchange, market.symbol, market.interval
                );
                println!("with REAL orders via {}{}", display_url(base_url), url_note);
                if let Some(server) = &bars_from {
                    println!("on {}", data_source::described(server));
                }
                if args.bootstrap_enter {
                    println!("note: --bootstrap-enter may place an order on the first loop");
                }
                if unguarded {
                    println!("{UNGUARDED}");
                }
                println!("re-run with --yes to confirm, or use --mode dry-run");
                return Ok(());
            }
            println!("about to start live trading:");
            println!(
                "strategy {} on {} {} {}",
                strategy_name, market.exchange, market.symbol, market.interval
            );
            println!("REAL orders via {}{}", display_url(base_url), url_note);
            if let Some(server) = &bars_from {
                println!("{}", data_source::described(server));
            }
            if args.bootstrap_enter {
                println!("note: --bootstrap-enter may place an order on the first loop");
            }
            if unguarded {
                println!("{UNGUARDED}");
            }
            if !context::prompt_confirmation("type 'yes' to confirm, anything else aborts: ")? {
                println!("aborted; no orders sent");
                return Ok(());
            }
        }
        if market_data.is_production() {
            warn!(
                exchange = exchange::name(market.exchange),
                base_url = %display_url(base_url),
                "live trading against a PRODUCTION endpoint; real funds at risk"
            );
        }
        if ctx.identity.environment.is_none() {
            warn!(
                "the store is not bound to an environment, so this run records none; bind \
                 it with `quantforge store bind --environment <mainnet|testnet|demo> --yes`"
            );
        }
    }

    if let Some(server) = &bars_from {
        data_source::warn_unchecked(ctx, server);
    }

    // After the confirmation, which Ctrl-C answers as it answers any
    // prompt, and before the run's first request: from here on Ctrl-C and
    // SIGTERM stop the run at its next check, never where it stands.
    let interrupts = signals::listen()?;
    // Dry-run is structural: only a live run's engine is handed the signed
    // connectors. A live run without credentials ends here, before a run is
    // recorded or a worker started.
    let signed = if live {
        Some(ctx.require_signed("trade run --mode live requires exchange credentials")?)
    } else {
        None
    };
    let config = |strategy: RunStrategy| LiveTradeConfig {
        market: market.clone(),
        strategy,
        execution_mode: args.mode.into(),
        identity: ctx.run_identity(args.mode.into()),
        quote_order_qty,
        poll_interval: Duration::from_secs(args.poll_secs),
        bootstrap_bars: args.bootstrap_bars,
        bootstrap_enter: args.bootstrap_enter,
        batch_limit: args.limit,
        run_id: args.run_id.clone(),
        max_loops: args.max_loops,
    };

    // `check` refused a run without one before the store was opened.
    let python = args
        .python
        .as_deref()
        .context("a Python strategy's run names no --python")?;
    // The server is asked nothing before this: every flag is parsed, and a
    // live run's gates are passed. It is handed the market's name and
    // nothing of the run: the rules and the orders stay with the exchange,
    // which the source is paired with.
    let bars = match bars_from {
        Some(server) => {
            let client = data_source::connect(server, args.source.token(), &market).await?;
            let venue = &ctx.exchange.market_data;
            Some(data_source::beside(client, market.exchange, venue)?)
        }
        None => None,
    };
    let run = session::Run {
        market: &market,
        draft: &draft,
        python,
        bars: bars.as_ref(),
        signed,
        interrupts: &interrupts,
    };
    let summary = session::run(ctx, run, config).await?;

    println!("run_id: {}", summary.run_id);
    println!("processed_bars: {}", summary.processed_bars);
    println!("submitted_orders: {}", summary.submitted_orders);
    println!("closed_trades: {}", summary.closed_trades);
    println!(
        "last_processed_open_time: {}",
        summary
            .last_processed_open_time_ms
            .map(ms_to_rfc3339)
            .unwrap_or_else(|| "none".to_string())
    );
    Ok(())
}
