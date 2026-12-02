//! `quantforge backtest` — deterministic bar-by-bar simulation over stored
//! candles: the built-in strategy, or a Python strategy bundle, run here in
//! a worker that is the interpreter `--python` names, or, with `--remote`,
//! on a QuantForge server. Each prints the same report. `backtest jobs`
//! picks up a job a remote run left.
//!
//! - `local`: a Python strategy's run on this machine, in a worker of the
//!   command's own.
//! - `remote`: a run on a server, its log followed, its report printed.
//! - `strategy`: the strategy flags made into a bundle.
//! - `log`: a job's log as either run prints it.
//! - `report`: the report every kind of run prints.
//! - `jobs`: the jobs a server holds.

mod jobs;
mod local;
mod log;
mod remote;
mod report;
mod strategy;

use std::path::PathBuf;

use crate::cli::common::{
    parse_market, parse_non_negative_decimal, parse_positive_decimal, strategy_config,
};
use crate::cli::context::AppContext;
use anyhow::{Context, Result, bail};
use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::parser::ValueSource;
use clap::{ArgMatches, Args, Subcommand};
use quantforge::server::BacktestOutput;
use quantforge::{
    BacktestConfig, BacktestEngine, CandleQuery, CandleStore, ExchangeId, parse_rfc3339_to_ms,
};

use local::LocalRun;
use remote::{REMOTE_HEADING, RemoteRun, TokenArgs, remote_url};
use strategy::Draft;

pub(crate) use jobs::JobsCommand;

/// Help section for the flags that name a Python strategy and where it
/// runs on this machine.
const STRATEGY_HEADING: &str = "Python strategy";

// A run's own flags are refused before `jobs` by `refuse_run_flags`: clap's
// `args_conflicts_with_subcommands` would refuse a global flag there too.
#[derive(Args, Debug)]
#[command(subcommand_negates_reqs = true)]
pub(crate) struct BacktestArgs {
    #[command(subcommand)]
    command: Option<BacktestCommand>,
    // `MarketArgs`' two flags, but read as options: `backtest jobs` names
    // no market, and clap waives `--symbol` there.
    #[arg(long, required = true)]
    symbol: Option<String>,
    #[arg(long, default_value = "1m")]
    interval: String,
    #[arg(long)]
    start: Option<String>,
    #[arg(long)]
    end: Option<String>,
    #[arg(long, default_value_t = 20, conflicts_with = "strategy")]
    fast: usize,
    #[arg(long, default_value_t = 50, conflicts_with = "strategy")]
    slow: usize,
    #[arg(long, default_value = "10000")]
    cash: String,
    #[arg(long, default_value = "10")]
    fee_bps: String,
    /// Python strategy to run in place of the built-in one: a .py file, or
    /// a directory to bundle, whose own quantforge.toml is used as it is.
    /// It runs here, in the interpreter --python names, or on --remote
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
    /// Python interpreter that runs the --strategy here, with quantforge-py
    /// of this release installed beside it, such as a virtualenv's
    /// bin/python; a run on --remote takes none
    // No `requires` and no `conflicts_with`: an exported QF_PYTHON would
    // trip them for a run that never reads it. `refuse_stray_python` holds
    // the flag itself to its place.
    #[arg(long, env = "QF_PYTHON", value_name = "PATH", help_heading = STRATEGY_HEADING)]
    python: Option<PathBuf>,
    /// QuantForge server to run the backtest on, such as
    /// http://127.0.0.1:9600: it runs the --strategy bundle on the candles
    /// it stores, and the report prints here
    #[arg(long, requires = "strategy", help_heading = REMOTE_HEADING)]
    remote: Option<String>,
    #[command(flatten)]
    token: TokenArgs,
    /// Print the job's ID once the server has queued it, and leave; `backtest
    /// jobs status` reports it later
    #[arg(long, default_value_t = false, requires = "remote", help_heading = REMOTE_HEADING)]
    no_wait: bool,
}

#[derive(Subcommand, Debug)]
enum BacktestCommand {
    /// The jobs a QuantForge server holds: their state, their log and their report.
    Jobs {
        #[command(subcommand)]
        command: JobsCommand,
    },
}

impl BacktestArgs {
    /// `--symbol`, which clap requires of a run.
    fn symbol(&self) -> String {
        self.symbol.clone().unwrap_or_default()
    }

    /// Whether the command runs on a server and opens no local store.
    pub(crate) fn is_remote(&self) -> bool {
        self.remote.is_some() || self.command.is_some()
    }

    /// Refuses, before anything is opened, a Python strategy's run on this
    /// machine that names no interpreter, or one that is no file.
    pub(crate) fn check(&self) -> Result<()> {
        if self.strategy.is_none() || self.is_remote() {
            return Ok(());
        }
        match &self.python {
            None => bail!(
                "a Python strategy runs here in a Python interpreter with quantforge-py of this \
                 release installed beside it, such as a virtualenv's bin/python: name it with \
                 --python or QF_PYTHON, or run the strategy on a server with --remote"
            ),
            Some(python) if !python.is_file() => bail!(
                "the Python interpreter for the strategy, {}, is not a file: set --python or \
                 QF_PYTHON to the interpreter of an environment that holds quantforge-py of this \
                 release, such as a virtualenv's bin/python",
                python.display()
            ),
            Some(_) => Ok(()),
        }
    }
}

/// The refusal of a run's own flags given before `backtest jobs`, which
/// takes none of them, worded as clap words a conflict. A global flag,
/// which every command takes, may stand there. `root` is the command that
/// made `matches`.
pub(crate) fn refuse_run_flags(
    root: &mut clap::Command,
    matches: &ArgMatches,
) -> Option<clap::Error> {
    let ("backtest", backtest) = matches.subcommand()? else {
        return None;
    };
    let (jobs, _) = backtest.subcommand()?;
    root.build();
    let command = root.find_subcommand_mut("backtest")?;
    let mut given: Vec<String> = command
        .get_arguments()
        .filter(|arg| !arg.is_global_set())
        .filter(|arg| {
            backtest.value_source(arg.get_id().as_str()) == Some(ValueSource::CommandLine)
        })
        .map(ToString::to_string)
        .collect();
    let prior = match given.len() {
        0 => return None,
        1 => ContextValue::String(given.remove(0)),
        _ => ContextValue::Strings(given),
    };
    let usage = command.render_usage();
    let mut error = clap::Error::new(ErrorKind::ArgumentConflict).with_cmd(command);
    error.insert(
        ContextKind::InvalidSubcommand,
        ContextValue::String(jobs.to_string()),
    );
    error.insert(ContextKind::PriorArg, prior);
    error.insert(ContextKind::Usage, ContextValue::StyledStr(usage));
    Some(error)
}

/// The refusal of `--python` given where no run reads it, worded as clap
/// words one: beside `--remote`, whose server runs the strategy in a Python
/// of its own, and without `--strategy`, where the built-in strategy would
/// run in its place unasked. Only the flag is held to this: `QF_PYTHON`,
/// exported for the runs that read it, is left unread by the others. `root`
/// is the command that made `matches`.
pub(crate) fn refuse_stray_python(
    root: &mut clap::Command,
    matches: &ArgMatches,
) -> Option<clap::Error> {
    let ("backtest", backtest) = matches.subcommand()? else {
        return None;
    };
    // Before `jobs` it is a run's flag like any other: `refuse_run_flags`.
    if backtest.subcommand().is_some()
        || backtest.value_source("python") != Some(ValueSource::CommandLine)
    {
        return None;
    }
    let (remote, strategy) = (
        backtest.contains_id("remote"),
        backtest.contains_id("strategy"),
    );
    if strategy && !remote {
        return None;
    }
    root.build();
    let command = root.find_subcommand_mut("backtest")?;
    let usage = command.render_usage();
    let shown = |id: &str| {
        command
            .get_arguments()
            .find(|arg| arg.get_id() == id)
            .map(ToString::to_string)
    };
    let mut error = if remote {
        let mut error = clap::Error::new(ErrorKind::ArgumentConflict);
        error.insert(
            ContextKind::InvalidArg,
            ContextValue::String(shown("python")?),
        );
        error.insert(
            ContextKind::PriorArg,
            ContextValue::String(shown("remote")?),
        );
        error
    } else {
        let mut error = clap::Error::new(ErrorKind::MissingRequiredArgument);
        error.insert(
            ContextKind::InvalidArg,
            ContextValue::Strings(vec![shown("strategy")?]),
        );
        error
    }
    .with_cmd(command);
    error.insert(ContextKind::Usage, ContextValue::StyledStr(usage));
    Some(error)
}

/// `backtest --remote` and `backtest jobs`, which reach a server and read
/// no local store: every flag is parsed and the strategy read before any
/// request.
pub(crate) async fn handle_remote(exchange: ExchangeId, args: &BacktestArgs) -> Result<()> {
    if let Some(BacktestCommand::Jobs { command }) = &args.command {
        return jobs::dispatch(command).await;
    }
    let url = remote_url(args.remote.as_deref().unwrap_or_default())?;
    let token = args.token.token();
    let market = parse_market(exchange, args.symbol(), args.interval.clone())?;
    let start = parse_time("--start", args.start.as_deref())?;
    let end = parse_time("--end", args.end.as_deref())?;
    let cash = parse_positive_decimal("--cash", &args.cash)?;
    let fee_bps = parse_non_negative_decimal("--fee-bps", &args.fee_bps)?;
    let path = args.strategy.clone().unwrap_or_default();
    let draft = Draft::read(&path, args.entry.as_deref(), args.params.as_deref())?;
    remote::run(RemoteRun {
        url,
        token,
        market,
        start,
        end,
        cash,
        fee_bps,
        draft,
        no_wait: args.no_wait,
    })
    .await
}

fn parse_time(flag: &str, raw: Option<&str>) -> Result<Option<i64>> {
    raw.map(parse_rfc3339_to_ms)
        .transpose()
        .with_context(|| format!("failed to parse {flag}"))
}

/// A run over the candles the selected store holds: every flag is parsed,
/// and a Python strategy read and checked, before the store is asked
/// anything.
pub(crate) async fn handle_backtest(ctx: &AppContext, args: BacktestArgs) -> Result<()> {
    let store = &ctx.store;
    let market = parse_market(ctx.exchange_id(), args.symbol(), args.interval.clone())?;
    let initial_cash = parse_positive_decimal("--cash", &args.cash)?;
    let fee_bps = parse_non_negative_decimal("--fee-bps", &args.fee_bps)?;
    let start_time_ms = parse_time("--start", args.start.as_deref())?;
    let end_time_ms = parse_time("--end", args.end.as_deref())?;
    if let Some(path) = &args.strategy {
        let draft = Draft::read(path, args.entry.as_deref(), args.params.as_deref())?;
        // `check` refused a run without one before the store was opened.
        let python = args
            .python
            .clone()
            .context("a Python strategy's run on this machine names no --python")?;
        return local::run(
            ctx,
            LocalRun {
                market,
                start: start_time_ms,
                end: end_time_ms,
                cash: initial_cash,
                fee_bps,
                draft,
                python,
            },
        )
        .await;
    }
    let candles = store.load_candles(
        &market,
        CandleQuery {
            start_time_ms,
            end_time_ms,
            limit: None,
        },
    )?;

    let mut strategy = strategy_config(args.fast, args.slow)
        .build()
        .context("failed to build strategy")?;
    let engine = BacktestEngine::new(BacktestConfig {
        initial_cash,
        fee_bps,
        close_out_at_end: true,
    });

    let result = engine.run(&market, &candles, strategy.as_mut())?;
    let output = BacktestOutput::of(&result);
    report::print(strategy.name(), &output.metrics, &output.trades);
    Ok(())
}
