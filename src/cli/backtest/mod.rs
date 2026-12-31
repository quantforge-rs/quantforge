//! `quantforge backtest` — deterministic bar-by-bar simulation of a Python
//! strategy over stored candles: run here, in a worker that is the
//! interpreter `--python` names, or, with `--remote`, on a QuantForge
//! server. Both print the same report. `backtest jobs` picks up a job a
//! remote run left.
//!
//! - `local`: a run on this machine, in a worker of the command's own.
//! - `remote`: a run on a server, its log followed, its report printed.
//! - `report`: the report every kind of run prints.
//! - `jobs`: the jobs a server holds.
//!
//! The strategy flags are made into a bundle, and a job's log is printed,
//! by the modules `trade run` shares: `cli::strategy` and
//! `cli::worker_log`.

mod jobs;
mod local;
mod remote;
mod report;

use std::path::{Path, PathBuf};

use crate::cli::common::{parse_market, parse_non_negative_decimal, parse_positive_decimal};
use crate::cli::context::AppContext;
use anyhow::{Context, Result};
use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::parser::ValueSource;
use clap::{ArgMatches, Args, Subcommand};
use quantforge::{ExchangeId, parse_rfc3339_to_ms};

use crate::cli::strategy::{Draft, STRATEGY_HEADING, check_python};
use local::LocalRun;
use remote::{REMOTE_HEADING, RemoteRun, TokenArgs, remote_url};

pub(crate) use jobs::JobsCommand;

// A run's own flags are refused before `jobs` by `refuse_run_flags`: clap's
// `args_conflicts_with_subcommands` would refuse a global flag there too.
#[derive(Args, Debug)]
#[command(subcommand_negates_reqs = true)]
pub(crate) struct BacktestArgs {
    #[command(subcommand)]
    command: Option<BacktestCommand>,
    // `MarketArgs`' two flags, but read as options: `backtest jobs` names
    // no market, and clap waives `--symbol` there, and `--strategy` too.
    /// Trading pair, such as BTCUSDT; letter case does not matter
    #[arg(long, required = true)]
    symbol: Option<String>,
    /// Candle interval: 1s, 1m, 3m, 5m, 15m, 30m, 1h, 2h, 4h, 6h, 8h, 12h, 1d,
    /// 3d or 1w
    #[arg(long, default_value = "1m")]
    interval: String,
    /// RFC3339 start of the window over stored candles; omitted, from the
    /// first one
    #[arg(long)]
    start: Option<String>,
    /// RFC3339 end of the window over stored candles; omitted, through the
    /// last one
    #[arg(long)]
    end: Option<String>,
    /// Starting quote cash; a positive decimal
    #[arg(long, default_value = "10000")]
    cash: String,
    /// Fee per fill in basis points; a decimal of zero or more
    #[arg(long, default_value = "10")]
    fee_bps: String,
    /// Python strategy to run: a .py file, or a directory to bundle, whose
    /// own quantforge.toml is used as it is. It runs here, in the
    /// interpreter --python names, or on --remote
    #[arg(long, required = true, help_heading = STRATEGY_HEADING)]
    strategy: Option<PathBuf>,
    /// The strategy's file and class, as in strategy.py:MyStrategy, for a
    /// --strategy without a quantforge.toml
    #[arg(long, help_heading = STRATEGY_HEADING)]
    entry: Option<String>,
    /// The strategy's parameters as TOML key = value pairs, as in
    /// fast=20,slow=50, for a --strategy without a quantforge.toml
    #[arg(long, requires = "entry", help_heading = STRATEGY_HEADING)]
    params: Option<String>,
    /// Python interpreter that runs the --strategy here, with quantforge-py
    /// of this release installed beside it, such as a virtualenv's
    /// bin/python; a run on --remote takes none
    // No `conflicts_with`: an exported QF_PYTHON would trip it for a run on
    // a server, which never reads it. `refuse_stray_python` holds the flag
    // itself to its place.
    #[arg(long, env = "QF_PYTHON", value_name = "PATH", help_heading = STRATEGY_HEADING)]
    python: Option<PathBuf>,
    /// QuantForge server to run the backtest on, such as
    /// http://127.0.0.1:9600: it runs the --strategy bundle on the candles
    /// it stores, and the report prints here
    #[arg(long, help_heading = REMOTE_HEADING)]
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

    /// `--strategy`, which clap requires of a run as well.
    fn draft(&self) -> Result<Draft> {
        let path = self.strategy.as_deref().unwrap_or(Path::new(""));
        Draft::read(path, self.entry.as_deref(), self.params.as_deref())
    }

    /// Refuses, before anything is opened, a run on this machine that names
    /// no interpreter, or one that is no file.
    pub(crate) fn check(&self) -> Result<()> {
        if self.is_remote() {
            return Ok(());
        }
        check_python(
            self.python.as_deref(),
            ", or run the strategy on a server with --remote",
        )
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

/// The refusal of `--python` given beside `--remote`, whose server runs the
/// strategy in a Python of its own, worded as clap words a conflict. Only
/// the flag is held to this: `QF_PYTHON`, exported for the runs that read
/// it, is left unread by a run on a server. `root` is the command that made
/// `matches`.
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
        || !backtest.contains_id("remote")
    {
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
    let mut error = clap::Error::new(ErrorKind::ArgumentConflict);
    error.insert(
        ContextKind::InvalidArg,
        ContextValue::String(shown("python")?),
    );
    error.insert(
        ContextKind::PriorArg,
        ContextValue::String(shown("remote")?),
    );
    let mut error = error.with_cmd(command);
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
    let draft = args.draft()?;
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
/// and the strategy read and checked, before the store is asked anything.
pub(crate) async fn handle_backtest(ctx: &AppContext, args: BacktestArgs) -> Result<()> {
    let market = parse_market(ctx.exchange_id(), args.symbol(), args.interval.clone())?;
    let cash = parse_positive_decimal("--cash", &args.cash)?;
    let fee_bps = parse_non_negative_decimal("--fee-bps", &args.fee_bps)?;
    let start = parse_time("--start", args.start.as_deref())?;
    let end = parse_time("--end", args.end.as_deref())?;
    let draft = args.draft()?;
    // `check` refused a run without one before the store was opened.
    let python = args
        .python
        .context("a Python strategy's run on this machine names no --python")?;
    local::run(
        ctx,
        LocalRun {
            market,
            start,
            end,
            cash,
            fee_bps,
            draft,
            python,
        },
    )
    .await
}
