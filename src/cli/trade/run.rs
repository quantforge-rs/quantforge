//! `quantforge trade run` — the polling strategy bot, dry-run by default;
//! live mode sits behind the confirmation and credential gates. It runs the
//! built-in strategy, or, in dry-run only, a Python strategy that answers
//! from a worker of the command's own (`session`).

use std::path::PathBuf;

use crate::cli::common::{
    CliExecutionMode, ConfirmArgs, MarketArgs, parse_market, parse_positive_decimal,
    strategy_config,
};
use crate::cli::context::{self, AppContext, display_url};
use crate::cli::signals;
use crate::cli::strategy::{Draft, STRATEGY_HEADING, check_python, python_without_strategy};
use anyhow::{Context, Result, bail};
use clap::{ArgMatches, Args};
use quantforge::{
    LiveTradeConfig, LiveTradeEngine, RunStrategy, Strategy, exchange, ms_to_rfc3339,
};
use std::time::Duration;
use tracing::warn;

use super::session;

/// Why a Python strategy is refused live mode: it trades in dry-run until
/// the gates a live run passes are opened to one.
const LIVE_REFUSED: &str = "a Python strategy trades in dry-run only: --mode live with \
     --strategy is not built yet, and will take the credentials and the confirmation --mode \
     live asks of the built-in strategy; leave out --mode live to run the strategy in dry-run, \
     where no order can be sent";

/// The strategy a run drives, settled before the store or the exchange is
/// asked anything: the built-in one built, or a Python one read and
/// checked.
enum Chosen {
    BuiltIn(Box<dyn Strategy>),
    Python(Draft),
}

#[derive(Args, Debug)]
pub(crate) struct TradeRunArgs {
    #[command(flatten)]
    market: MarketArgs,
    #[arg(long, default_value_t = 20, conflicts_with = "strategy")]
    fast: usize,
    #[arg(long, default_value_t = 50, conflicts_with = "strategy")]
    slow: usize,
    #[arg(long, default_value = "100")]
    quote_order_qty: String,
    #[arg(long, value_enum, default_value_t = CliExecutionMode::DryRun)]
    mode: CliExecutionMode,
    #[command(flatten)]
    confirm: ConfirmArgs,
    // poll_secs/max_loops stay raw here: they are not adjacent in this
    // struct, and flattening PollArgs would reorder `trade run --help`.
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u64).range(1..))]
    poll_secs: u64,
    #[arg(long, default_value_t = 300)]
    bootstrap_bars: usize,
    #[arg(long, default_value_t = false)]
    bootstrap_enter: bool,
    #[arg(long, default_value_t = 1000)]
    limit: u16,
    #[arg(long)]
    run_id: Option<String>,
    #[arg(long)]
    max_loops: Option<usize>,
    /// Python strategy to run in place of the built-in one, in dry-run
    /// only: a .py file, or a directory to bundle, whose own quantforge.toml
    /// is used as it is. It runs in the interpreter --python names
    #[arg(long, help_heading = STRATEGY_HEADING)]
    strategy: Option<PathBuf>,
    /// The strategy's file and class, as in sma_cross.py:SmaCross, for a
    /// --strategy without a quantforge.toml
    #[arg(long, requires = "strategy", help_heading = STRATEGY_HEADING)]
    entry: Option<String>,
    /// The strategy's parameters as TOML key = value pairs, as in
    /// fast=20,slow=50, for a --strategy without a quantforge.toml
    #[arg(long, requires = "entry", help_heading = STRATEGY_HEADING)]
    params: Option<String>,
    /// Python interpreter that runs the --strategy, with quantforge-py of
    /// this release installed beside it, such as a virtualenv's bin/python
    // No `requires`: an exported QF_PYTHON would trip it for a run of the
    // built-in strategy, which never reads it. `refuse_stray_python` holds
    // the flag itself to its place.
    #[arg(long, env = "QF_PYTHON", value_name = "PATH", help_heading = STRATEGY_HEADING)]
    python: Option<PathBuf>,
}

impl TradeRunArgs {
    pub(super) fn is_live(&self) -> bool {
        matches!(self.mode, CliExecutionMode::Live)
    }

    /// Refuses, before anything is opened, a Python strategy in live mode,
    /// and one that names no interpreter, or one that is no file.
    pub(super) fn check(&self) -> Result<()> {
        if self.strategy.is_none() {
            return Ok(());
        }
        if self.is_live() {
            bail!(LIVE_REFUSED);
        }
        check_python(self.python.as_deref(), "")
    }
}

/// The refusal of `--python` given to a `trade run` of the built-in
/// strategy, which runs in no interpreter. `root` is the command that made
/// `matches`.
pub(crate) fn refuse_stray_python(
    root: &mut clap::Command,
    matches: &ArgMatches,
) -> Option<clap::Error> {
    let ("trade", trade) = matches.subcommand()? else {
        return None;
    };
    let ("run", run) = trade.subcommand()? else {
        return None;
    };
    python_without_strategy(root, &["trade", "run"], run)
}

pub(crate) async fn handle_trade_run(ctx: &AppContext, args: TradeRunArgs) -> Result<()> {
    let store = &ctx.store;
    let market_data = ctx.exchange.market_data.as_ref();
    let base_url = &ctx.base_url;
    let market = parse_market(ctx.exchange_id(), args.market.symbol, args.market.interval)?;
    let quote_order_qty = parse_positive_decimal("--quote-order-qty", &args.quote_order_qty)?;
    let builtin = strategy_config(args.fast, args.slow);
    let mut chosen = match &args.strategy {
        Some(path) => Chosen::Python(Draft::read(
            path,
            args.entry.as_deref(),
            args.params.as_deref(),
        )?),
        None => Chosen::BuiltIn(builtin.build()?),
    };
    // Everything a live run passes below is the built-in strategy's: a
    // Python strategy is refused before it, here as before the store was
    // opened (`check`), and the engine it is then given has no venue.
    if matches!(chosen, Chosen::Python(_)) && matches!(args.mode, CliExecutionMode::Live) {
        bail!(LIVE_REFUSED);
    }

    if matches!(args.mode, CliExecutionMode::Live) {
        if !args.confirm.yes {
            let strategy_name = builtin.strategy_name();
            let url_note = if market_data.is_production() {
                " (PRODUCTION)"
            } else {
                ""
            };
            let interactive = context::is_interactive();
            if !interactive {
                println!("refusing to start live trading without --yes");
                println!(
                    "would run strategy {} on {} {} {}",
                    strategy_name, market.exchange, market.symbol, market.interval
                );
                println!("with REAL orders via {}{}", display_url(base_url), url_note);
                if args.bootstrap_enter {
                    println!("note: --bootstrap-enter may place an order on the first loop");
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
            if args.bootstrap_enter {
                println!("note: --bootstrap-enter may place an order on the first loop");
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

    // After the confirmation, which Ctrl-C answers as it answers any
    // prompt, and before the run's first request: from here on Ctrl-C and
    // SIGTERM stop the run at its next check, never where it stands.
    let interrupts = signals::listen()?;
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

    let summary = match &mut chosen {
        Chosen::BuiltIn(strategy) => {
            // Dry-run is structural: only a live run's engine is handed the
            // signed connectors.
            let engine = LiveTradeEngine::new(
                market_data,
                store,
                store,
                if matches!(args.mode, CliExecutionMode::Live) {
                    Some(ctx.require_signed("trade run --mode live requires exchange credentials")?)
                } else {
                    None
                },
            )
            .with_interrupts(&interrupts);
            engine
                .run_with_strategy(&config(builtin.run_strategy()?), strategy.as_mut())
                .await?
        }
        Chosen::Python(draft) => {
            // `check` refused a run without one before the store was opened.
            let python = args
                .python
                .as_deref()
                .context("a Python strategy's run names no --python")?;
            session::run(ctx, &market, draft, python, &interrupts, config).await?
        }
    };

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
