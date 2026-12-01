//! A backtest of a Python strategy run on this machine: the bundle the
//! strategy flags make, the one `--remote` would upload, run over the
//! candles the selected store holds, in a worker of the command's own. The
//! worker is the Python interpreter `--python` names, running the worker of
//! the `quantforge_py` installed beside it, as `serve run --job-python`
//! starts one for each of its jobs: the same frames, the same runtime, the
//! same rules for what a bundle imports and the same sandbox, so a strategy
//! that runs here runs as a server's job, and makes the same trades.
//!
//! The command reads the candles and hands them to the worker with the
//! bundle's files; the worker is given nothing else, and sees no store, no
//! URL and no credential of this process. It has no limit on its CPU time,
//! its memory or how long it runs: Ctrl-C stops it. What the strategy
//! writes is printed as it runs, as a remote run's log is, every line of
//! it, and the report is read from the three result files a server would
//! keep of the run.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use quantforge::net::client::LogEvent;
use quantforge::protocol::ExactDecimal;
use quantforge::protocol::jobs::{
    self, BacktestSettings, DataSelection, JobProgress, JobSubmission, LOG_PAGE_LINES,
};
use quantforge::protocol::results::{Metrics, ResultKind, TradeRow, decode_trades};
use quantforge::server::{
    self, Cancel, JobInput, JobLog, JobWorker, LogLimits, PoolConfig, ResultFile, WorkerLimits,
    WorkerMode, WorkerOutcome, WorkerPool, WorkerProgram,
};
use quantforge::{
    Candle, CandleQuery, CandleStore, ENGINE_VERSION, EngineError, JobId, MarketId, TimestampMs,
    ms_to_rfc3339,
};
use rust_decimal::Decimal;

use super::log::{Shown, plain};
use super::report;
use super::strategy::Draft;
use crate::cli::common::describe_runtime;
use crate::cli::context::AppContext;

/// How often the run's log is read for what it holds new.
const POLL: Duration = Duration::from_millis(20);

/// How much of what the strategy writes is held between two reads of the
/// log: a hundred thousand lines and 16 MiB, far more than a worker's frames
/// carry in that time, so that a strategy's lines are printed, every one,
/// however fast it writes. A line is cut where a server's log cuts one.
const HELD: LogLimits = LogLimits {
    max_lines: 100_000,
    max_bytes: 16 << 20,
    max_line_bytes: server::DEFAULT_LOG_LINE_BYTES,
};

/// What a local run of a Python strategy needs, every flag parsed and the
/// strategy read and checked, before the store is asked anything.
#[derive(Debug)]
pub(super) struct LocalRun {
    pub(super) market: MarketId,
    pub(super) start: Option<TimestampMs>,
    pub(super) end: Option<TimestampMs>,
    pub(super) cash: Decimal,
    pub(super) fee_bps: Decimal,
    pub(super) draft: Draft,
    pub(super) python: PathBuf,
}

/// Runs the strategy over the store's candles in a worker of its own, and
/// prints its log as it runs and then its report.
pub(super) async fn run(ctx: &AppContext, run: LocalRun) -> Result<()> {
    let candles = ctx.store.load_candles(
        &run.market,
        CandleQuery {
            start_time_ms: run.start,
            end_time_ms: run.end,
            limit: None,
        },
    )?;
    // Refused as the engine refuses it, before any worker starts.
    let (Some(first), Some(last)) = (candles.first(), candles.last()) else {
        return Err(EngineError::NoCandles.into());
    };
    let (first, last) = (first.open_time_ms, last.open_time_ms);

    // From here on Ctrl-C stops the run, its worker with it, in place of
    // ending this process where it stands.
    let cancel = Cancel::new();
    let interrupt = tokio::spawn({
        let cancel = cancel.clone();
        async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                cancel.cancel();
            }
        }
    });
    let ended = run_in_worker(run, candles, (first, last), &cancel).await;
    interrupt.abort();
    ended
}

/// Starts the worker, hands it the bundle and the candles, follows the run
/// to its end and prints its report. The worker is gone, and its scratch
/// directory with it, by the time this returns, however it returns.
async fn run_in_worker(
    run: LocalRun,
    candles: Vec<Candle>,
    (first, last): (TimestampMs, TimestampMs),
    cancel: &Cancel,
) -> Result<()> {
    let named = run.python.display().to_string();
    // Before the worker starts: a process of this user must not read the
    // store's URL or an exchange credential out of this one.
    server::protect_server().context("failed to close this process to the strategy's worker")?;
    let program = WorkerProgram::python(&run.python)
        .with_context(|| format!("failed to find the Python interpreter {named}"))?;
    let pool = tokio::task::spawn_blocking(move || {
        WorkerPool::start(PoolConfig {
            program,
            size: 1,
            limits: WorkerLimits::NONE,
            mode: WorkerMode::python(),
            scratch_parent: std::env::temp_dir(),
        })
    })
    .await
    .context("failed to start the strategy's worker")?
    .with_context(|| {
        format!(
            "the Python interpreter {named} did not start as a worker of this build: install \
             the quantforge-py of this release, {ENGINE_VERSION}, in its environment, or name \
             the interpreter of an environment that holds it with --python or QF_PYTHON"
        )
    })?;
    let runtime = pool.runtime().with_context(|| {
        format!("the Python interpreter {named} offers no runtime to run a bundle on")
    })?;
    println!("runtime: {}", describe_runtime(&runtime));
    println!("worker_isolation: {}", pool.posture());

    let bundle = run.draft.bundle(&runtime.python.to_string())?;
    // The report names the entry of the bundle that ran, read once.
    let label = bundle.manifest().entry().to_string();
    bundle
        .admit(&runtime)
        .with_context(|| format!("the runtime of {named} cannot run this bundle"))?;
    println!("range: {} to {}", ms_to_rfc3339(first), ms_to_rfc3339(last));
    println!(
        "bundle: {} ({} bytes)",
        bundle.code_hash(),
        bundle.canonical_tar().len()
    );

    let job_id =
        jobs::JobId::new(JobId::generate().as_str()).context("failed to name the run's job")?;
    let input = JobInput {
        job_id: job_id.clone(),
        submission: JobSubmission {
            bundle: bundle.code_hash(),
            data: DataSelection {
                exchange: run.market.exchange.venue().as_str().to_string(),
                category: Some(run.market.exchange.category().as_str().to_string()),
                symbol: run.market.symbol.as_str().to_string(),
                interval: run.market.interval.as_str().to_string(),
                start_open_ms: first,
                end_open_ms: last,
            },
            backtest: BacktestSettings {
                initial_cash: ExactDecimal::new(run.cash),
                fee_bps: ExactDecimal::new(run.fee_bps),
                close_out_at_end: true,
            },
        },
        bundle,
        candles,
    };

    let log = JobLog::new(HELD);
    let mut running = tokio::task::spawn_blocking({
        let (pool, cancel, log) = (pool.clone(), cancel.clone(), log.clone());
        move || pool.execute_last(input, &cancel, &log)
    });
    let mut printed = Printed::default();
    let mut tick = tokio::time::interval(POLL);
    let execution = loop {
        tokio::select! {
            ended = &mut running => break ended,
            _ = tick.tick() => printed.more(&log, &job_id),
        }
    };
    // What the run said last, before anything is said of how it ended.
    printed.more(&log, &job_id);
    tokio::task::spawn_blocking(move || pool.stop())
        .await
        .context("failed to stop the strategy's worker")?;

    match execution
        .context("the strategy's run stopped unexpectedly")?
        .outcome
    {
        WorkerOutcome::Succeeded(files) => {
            let (metrics, trades) = result(&files)?;
            report::print(&label, &metrics, &trades);
            Ok(())
        }
        WorkerOutcome::Failed(error) => bail!("the backtest failed: {}", plain(&error.message)),
        WorkerOutcome::Cancelled => bail!("the backtest was interrupted before it finished"),
    }
}

/// How much of the run's log has been printed: the number of the last line
/// printed, and the progress last read.
#[derive(Default)]
struct Printed {
    after: u64,
    progress: Option<JobProgress>,
    shown: Shown,
}

impl Printed {
    /// Prints what the log holds after the last line printed, as a remote
    /// run's log is printed.
    fn more(&mut self, log: &JobLog, job: &jobs::JobId) {
        let limit = usize::try_from(LOG_PAGE_LINES).unwrap_or(usize::MAX);
        loop {
            let page = log.page(job, self.after, limit);
            if page.dropped_lines > 0 {
                println!(
                    "log: [{} lines left out: the strategy wrote more at once than a log keeps]",
                    page.dropped_lines
                );
            }
            let read = page.lines.len();
            for line in page.lines {
                self.shown.event(LogEvent::Line(line));
            }
            self.after = page.next_after;
            if page.progress != self.progress {
                self.progress = page.progress;
                if let Some(progress) = page.progress {
                    self.shown.event(LogEvent::Progress(progress));
                }
            }
            if read == 0 {
                return;
            }
        }
    }
}

/// The summary and the trades of a run, read from its result files as a
/// client reads the ones a server keeps of a job.
fn result(files: &[ResultFile]) -> Result<(Metrics, Vec<TradeRow>)> {
    let file = |kind: ResultKind| {
        files
            .iter()
            .find(|file| file.reference.name == kind.name())
            .map(|file| file.bytes.as_slice())
            .with_context(|| format!("the run produced no {} file", kind.name()))
    };
    let metrics = Metrics::decode(file(ResultKind::Metrics)?)
        .context("the run's metrics file cannot be read")?;
    let trades =
        decode_trades(file(ResultKind::Trades)?).context("the run's trades file cannot be read")?;
    Ok((metrics, trades))
}
