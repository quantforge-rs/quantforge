//! A Python strategy's dry run: the strategy in a worker of the command's
//! own, the interpreter `--python` names running the worker of the
//! `quantforge_py` installed beside it, and the engine here, with the store
//! and the exchange. The engine asks the worker for one callback at a time
//! and acts on what the strategy decides, exactly as it acts on the
//! built-in strategy's decisions; the strategy keeps its own state in the
//! worker for as long as the run lasts, and is handed nothing but each
//! callback's state and bar. The worker sees no store, no URL and no
//! credential of this process.
//!
//! A Python strategy trades in dry-run only, and twice over: the command
//! refuses live mode before it comes here (`run`), and the engine built
//! here for the strategy is handed no signed connectors, so that whatever
//! it were asked it could reach no order endpoint, and holds no credential
//! a strategy could be handed.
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
use quantforge::server::{self, SessionLines, StrategyWorker, WorkerMode, WorkerProgram};
use quantforge::{
    EngineError, Interrupts, LiveTradeConfig, LiveTradeEngine, LiveTradeSummary, MarketId,
    RunStrategy,
};

use crate::cli::common::describe_runtime;
use crate::cli::context::AppContext;
use crate::cli::strategy::{Draft, not_a_worker};
use crate::cli::worker_log::{plain, worded};

/// Runs the strategy `draft` describes through an engine of its own, on
/// the store and the market data `ctx` holds, in a worker that is the
/// interpreter `python`, under the configuration `config` makes of what
/// the run records of its strategy, until `interrupts` stop it. The worker
/// is gone, and its scratch directory with it, by the time this returns,
/// however it returns.
pub(super) async fn run(
    ctx: &AppContext,
    market: &MarketId,
    draft: &Draft,
    python: &Path,
    interrupts: &Interrupts,
    config: impl FnOnce(RunStrategy) -> LiveTradeConfig,
) -> Result<LiveTradeSummary> {
    // The engine a strategy outside this process meets is handed no signed
    // connectors: it cannot reach an order endpoint, whatever mode its
    // configuration names, and no credential is within its reach.
    let engine = LiveTradeEngine::new(
        ctx.exchange.market_data.as_ref(),
        &ctx.store,
        &ctx.store,
        None,
    )
    .with_interrupts(interrupts);
    in_worker(&engine, market, draft, python, config, interrupts).await
}

async fn in_worker(
    engine: &LiveTradeEngine<'_>,
    market: &MarketId,
    draft: &Draft,
    python: &Path,
    config: impl FnOnce(RunStrategy) -> LiveTradeConfig,
    interrupts: &Interrupts,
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
    // engine's own is: the run goes on, as a run of the built-in strategy
    // does when its output is gone.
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
