//! A Python strategy's run, in dry-run or in live mode: the strategy in a
//! worker of the command's own, the interpreter `--python` names running
//! the worker of the `quantforge_py` installed beside it, and the engine
//! here, with the store and the exchange. The engine asks the worker for
//! one callback at a time and acts on what the strategy decides, exactly as
//! it acts on the decisions of a strategy in its own process; the strategy
//! keeps its own state in the worker for as long as the run lasts, and is
//! handed nothing but each callback's state and bar. The worker sees no
//! store, no URL and no credential of this process.
//!
//! The engine's bars are the exchange's, or, where the command names one,
//! those of another instance's server ([`Run::bars`]): the engine then
//! waits out a server that goes away between two polls, and decides on
//! every bar that closed meanwhile once the server is back.
//!
//! The run trades in the mode its command was given, behind the gates the
//! command passed before it came here (`run`). A dry run's engine is
//! handed no signed connectors, so that whatever it were asked it could
//! reach no order endpoint. A live run's is handed them, and sends every
//! order itself: the strategy answers a position or nothing in either mode,
//! sends no order, sizes none and is handed no credential. Where the
//! worker's sandbox does not hold, a live run says so before it trades:
//! nothing then keeps the strategy from what its user reaches.
//!
//! A strategy that fails, or whose worker stops, fails its run where it
//! stands: the engine sends nothing more, and a position the run holds
//! stays recorded, for `trade close` to sell or a resumed run to take up.
//!
//! The run is recorded under the bundle that drives it: its entry as the
//! strategy's name, and its entry, parameters and code hash as the
//! configuration a resumed run must match. What the strategy writes is
//! printed as `log:` lines: what a callback writes as it comes, and what a
//! thread of the strategy's own writes between two callbacks with the next
//! one, since the worker is read while a callback waits. Ctrl-C while a
//! callback has not answered stops the worker and fails the run; at any
//! other time it stops the run as it stops any. A line is printed where the
//! engine runs: an output that is full and that nobody reads holds the
//! command in that write, and Ctrl-C with it, until it is read on or
//! closed.
//!
//! The engine and the strategy's session are handed the same interrupts,
//! the ones the command counts from before the worker starts (`signals`):
//! the Ctrl-C that stopped the loop is counted before the engine asks the
//! strategy to finish, and so does not end that callback, while one that
//! comes after it does.

use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail};
use quantforge::net::source::RemoteMarketDataSource;
use quantforge::server::{self, Posture, SessionLines, StrategyWorker, WorkerMode, WorkerProgram};
use quantforge::{
    EngineError, Interrupts, LiveTradeConfig, LiveTradeEngine, LiveTradeSummary,
    MarketDataConnector, MarketId, RunStrategy, SignedConnectors,
};
use tracing::warn;

use crate::cli::common::describe_runtime;
use crate::cli::context::AppContext;
use crate::cli::strategy::{Draft, not_a_worker};
use crate::cli::worker_log::{plain, worded};

/// What a run is started with, beside the store and the exchange its
/// command holds.
#[derive(Debug)]
pub(super) struct Run<'a> {
    pub(super) market: &'a MarketId,
    /// The strategy, as the command's flags describe it.
    pub(super) draft: &'a Draft,
    /// The interpreter the strategy's worker is.
    pub(super) python: &'a Path,
    /// Another instance's server to read the market's bars from, paired
    /// with the exchange's own market data, where the command names one;
    /// `None` for the exchange's own bars.
    pub(super) bars: Option<&'a RemoteMarketDataSource>,
    /// The venue a live run trades at, which the command hands over once
    /// its gates are passed, and `None` for a dry run.
    pub(super) signed: Option<SignedConnectors<'a>>,
    /// What stops the run.
    pub(super) interrupts: &'a Interrupts,
}

/// Runs the strategy `run` describes through an engine of its own, on the
/// store and the market data `ctx` holds, or on the bars `run` names, in a
/// worker that is its interpreter, under the configuration `config` makes
/// of what the run records of its strategy, until its interrupts stop it.
/// The worker is gone, and its scratch directory with it, by the time this
/// returns, however it returns.
pub(super) async fn run(
    ctx: &AppContext,
    run: Run<'_>,
    config: impl FnOnce(RunStrategy) -> LiveTradeConfig,
) -> Result<LiveTradeSummary> {
    // Dry-run is structural: without `signed` the engine can reach no order
    // endpoint, whatever mode its configuration names. With it, the
    // connectors stay with the engine, in this process: the worker is
    // handed nothing of them.
    let live = run.signed.is_some();
    let market_data: &dyn MarketDataConnector = match run.bars {
        Some(server) => server,
        None => ctx.exchange.market_data.as_ref(),
    };
    let engine = LiveTradeEngine::new(market_data, &ctx.store, &ctx.store, run.signed)
        .with_interrupts(run.interrupts);
    // An exchange that cannot be read fails its run, as it always has. A
    // server may be started again under a run that reads its bars from it.
    let engine = match run.bars {
        Some(_) => engine.waiting_out_bars(),
        None => engine,
    };
    let (market, draft, python, interrupts) = (run.market, run.draft, run.python, run.interrupts);
    in_worker(&engine, market, draft, python, config, interrupts, live).await
}

/// Says, as a live run starts, that its worker's sandbox does not hold,
/// where it does not: the guard of the network, which keeps a strategy from
/// every socket and every other process, or the guard of the files outside
/// its scratch directory. A dry run prints the same posture and has nothing
/// to lose by it. The guards of a worker's CPU time and its memory are no
/// part of this: a trade run has no such limit.
fn warn_unless_sandboxed(posture: &Posture) {
    if posture.network.is_enforced() && posture.files.is_enforced() {
        return;
    }
    warn!(
        network = %posture.network,
        files = %posture.files,
        "the strategy's worker is not sandboxed on this system: its network guard or its \
         file guard does not hold, so the strategy reaches what its user reaches, which can \
         include the exchange credentials this run trades with; trade live only with a \
         strategy you trust with the account"
    );
}

async fn in_worker(
    engine: &LiveTradeEngine<'_>,
    market: &MarketId,
    draft: &Draft,
    python: &Path,
    config: impl FnOnce(RunStrategy) -> LiveTradeConfig,
    interrupts: &Interrupts,
    live: bool,
) -> Result<LiveTradeSummary> {
    let named = python.display().to_string();
    // Before the worker starts: a process of this user must not read the
    // store's URL or an exchange credential out of this one.
    server::protect_server().context("failed to close this process to the strategy's worker")?;
    let program = WorkerProgram::python(python)
        .with_context(|| format!("failed to find the Python interpreter {named}"))?;
    let worker = tokio::task::spawn_blocking(move || {
        StrategyWorker::start(&program, &WorkerMode::python(), &std::env::temp_dir())
    })
    .await
    .context("failed to start the strategy's worker")?
    .with_context(|| not_a_worker(&named))?;
    let runtime = worker.runtime().cloned().with_context(|| {
        format!("the Python interpreter {named} offers no runtime to run a bundle on")
    })?;
    println!("runtime: {}", describe_runtime(&runtime));
    println!("worker_isolation: {}", worker.posture());
    if live {
        warn_unless_sandboxed(worker.posture());
    }

    let bundle = draft.bundle(&runtime.python.to_string())?;
    bundle
        .admit(&runtime)
        .with_context(|| format!("the runtime of {named} cannot run this bundle"))?;
    let manifest = bundle.manifest();
    let entry = manifest.entry().to_string();
    let recorded = RunStrategy::python_bundle(
        &entry,
        &bundle.code_hash().to_string(),
        manifest.params().as_map().clone(),
    );
    println!(
        "bundle: {} ({} bytes)",
        bundle.code_hash(),
        bundle.canonical_tar().len()
    );
    println!("strategy: {entry}");
    if interrupts.asked() {
        bail!("the run was interrupted before its strategy was started, and nothing is recorded");
    }

    // A line that cannot be written is left out, as a log line of the
    // engine's own is: a run whose output is gone goes on.
    let lines: SessionLines = Box::new(|line| {
        let cut = (line.dropped_bytes > 0).then_some(line.dropped_bytes);
        let _ = writeln!(
            std::io::stdout().lock(),
            "{}",
            worded(line.level, line.message, cut)
        );
    });
    let mut session = tokio::task::spawn_blocking({
        let (market, interrupts) = (market.clone(), interrupts.clone());
        move || worker.open(&bundle, &market, lines, &interrupts)
    })
    .await
    .context("failed to start the strategy")?
    .map_err(|error| anyhow::anyhow!("{}", plain(&error.to_string())))?;

    let ran = engine
        .run_with_strategy(&config(recorded), &mut session)
        .await;
    // The worker goes, and its scratch directory with it, before anything
    // is said of how the run ended.
    drop(session);
    match ran {
        // What a strategy fails with is its bundle's to word.
        Err(EngineError::Strategy(error)) => bail!("{}", plain(&error.to_string())),
        ran => Ok(ran?),
    }
}
