//! `quantforge serve run` — answer HTTP requests on `--listen` until SIGINT
//! or SIGTERM (Ctrl-C on Windows). The server then stops accepting
//! connections, finishes the requests in progress and stops the jobs that
//! run, failing them so that their clients submit them again; a second
//! signal stops it without waiting. Its routes and job queue read and write
//! the store the settings selected, each call bounded by the storage route
//! budget, with as many calls at the store at once as its pool has
//! connections. A session of `/stream` replays the stored bars it asks for,
//! is then sent each bar of the markets `--ingest` names once the store has
//! it (`ingest`), and is told when the server stops. Jobs run
//! `--job-concurrency` at a time, each in a
//! worker process of its own, started ahead of it and held to
//! `--job-cpu-secs`, `--job-memory-mib` and `--job-wall-secs`. The workers
//! are the Python interpreter `--job-python` names, which runs each job's
//! bundle; without it they have no runtime, and each job fails as it starts.
//! With `--worker-profile container` each worker runs in a container of its
//! own (`workers`).
//! With `--server-token` the server answers only a caller that sends the
//! token, and without it whoever reaches it (`access`). What its callers
//! ask at once and in a minute is held to the limits of `limits`. With
//! `--metrics-listen` a listener of its own answers `GET /metrics`, what
//! the server counts, until the server has stopped (`metrics`).

use super::access::AccessArgs;
use super::ingest::IngestArgs;
use super::limits::LimitArgs;
use super::metrics::MetricsArgs;
use super::workers::{WorkerArgs, WorkerPlan};
use crate::cli::common::describe_runtime;
use crate::cli::context::AppContext;
use anyhow::{Context, Result, bail};
use clap::Args;
use quantforge::server::{
    self, Guard, History, JobWorker, Jobs, LiveBars, Metrics, PoolConfig, ServerStore, StoreLimits,
    WorkerLimits, WorkerPool,
};
use quantforge::{StorageSettings, StoreOwner};
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::pin::pin;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tracing::info;

/// Help section for the limits on each job.
const JOB_LIMITS_HEADING: &str = "Job limits";

#[derive(Args, Debug)]
pub(crate) struct ServeRunArgs {
    /// IP address and port to listen on; port 0 picks a free port
    #[arg(long, env = "QF_LISTEN", default_value = "127.0.0.1:9600")]
    listen: SocketAddr,

    /// Most bars one /v1/candles answer or backtest job may span; a longer range is refused
    #[arg(
        long,
        env = "QF_MAX_SPAN_BARS",
        default_value_t = server::DEFAULT_MAX_SPAN_BARS,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    max_span_bars: u64,

    /// Backtest jobs that run at once, the rest waiting their turn; omitted, half the CPU cores
    #[arg(
        long,
        env = "QF_JOB_CONCURRENCY",
        value_name = "COUNT",
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    job_concurrency: Option<u64>,

    /// CPU time one backtest job may use, in seconds; a job that uses more is stopped
    #[arg(
        long,
        env = "QF_JOB_CPU_SECS",
        help_heading = JOB_LIMITS_HEADING,
        value_name = "SECS",
        default_value_t = server::DEFAULT_JOB_CPU_SECS,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    job_cpu_secs: u64,

    /// Memory one backtest job may use, in MiB of address space; enforced on Linux
    #[arg(
        long,
        env = "QF_JOB_MEMORY_MIB",
        help_heading = JOB_LIMITS_HEADING,
        value_name = "MIB",
        default_value_t = server::DEFAULT_JOB_MEMORY_MIB,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    job_memory_mib: u64,

    /// Wall-clock time one backtest job may run, in seconds, before it is stopped
    #[arg(
        long,
        env = "QF_JOB_WALL_SECS",
        help_heading = JOB_LIMITS_HEADING,
        value_name = "SECS",
        default_value_t = server::DEFAULT_JOB_WALL_SECS,
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    job_wall_secs: u64,

    #[command(flatten)]
    workers: WorkerArgs,

    #[command(flatten)]
    limits: LimitArgs,

    #[command(flatten)]
    access: AccessArgs,

    #[command(flatten)]
    metrics: MetricsArgs,

    #[command(flatten)]
    ingest: IngestArgs,
}

impl ServeRunArgs {
    /// Whether the server takes in a market of the exchange's Spot line.
    pub(crate) fn ingests_spot(&self) -> bool {
        !self.ingest.is_empty() && self.ingest.is_spot()
    }

    /// Refuses, before anything is opened, a token that is empty or that
    /// no client can send, metrics on the server's own address, an
    /// interpreter that is no file, a profile of the workers that could
    /// start none, and a market to take in that cannot be read or is named
    /// twice.
    pub(crate) fn check(&self) -> Result<()> {
        self.access.access()?;
        self.metrics.check(self.listen)?;
        self.ingest.check()?;
        self.workers.plan().map(drop)
    }
}

pub(crate) async fn handle_serve_run(ctx: &AppContext, args: ServeRunArgs) -> Result<()> {
    // Before anything starts: whom the server answers, what it takes in,
    // and from where.
    let access = args.access.access()?;
    args.metrics.check(args.listen)?;
    let ingest = args.ingest.plan(ctx)?;
    let WorkerPlan {
        program,
        mode,
        profile,
    } = args.workers.plan()?;
    let job_concurrency = match args.job_concurrency {
        Some(count) => usize::try_from(count).unwrap_or(usize::MAX),
        None => std::thread::available_parallelism().map_or(1, NonZeroUsize::get) / 2,
    }
    .max(1);
    // The pool holds as many connections as there are turns at the store;
    // SQLite opens one per call, and takes the server's default.
    let concurrency = match &ctx.storage {
        StorageSettings::Postgres(settings) => settings.pool_size,
        _ => StoreOwner::Server.default_pool_size(),
    };
    let budget = ctx.storage.limits().route_budget;
    let store = ServerStore::new(
        ctx.store.within(budget),
        StoreLimits {
            concurrency: usize::try_from(concurrency).unwrap_or(usize::MAX),
            wait: budget,
        },
    );
    let history = History::new(store.clone(), args.limits.history(args.max_span_bars));
    let live = LiveBars::new(store.clone(), args.limits.live());
    let limits = WorkerLimits {
        cpu_secs: Some(args.job_cpu_secs),
        memory_mib: Some(args.job_memory_mib),
        wall_secs: Some(args.job_wall_secs),
    };
    // Before any worker starts: a worker of the same user must not read the
    // store's URL or credentials out of this process.
    server::protect_server().context("failed to close the server to its job workers")?;
    let started_as = profile.to_string();
    let pool = tokio::task::spawn_blocking(move || {
        WorkerPool::start(PoolConfig {
            program,
            profile,
            size: job_concurrency,
            limits,
            mode,
            scratch_parent: std::env::temp_dir(),
        })
    })
    .await
    .context("failed to start the job workers")?
    .context("failed to start the job workers")?;
    let posture = pool.posture().clone();
    // What the workers run bundles on, or `none`.
    let runtime = pool
        .runtime()
        .map_or_else(|| "none".to_string(), |runtime| describe_runtime(&runtime));
    for (guard, held) in [
        ("cpu", &posture.cpu),
        ("memory", &posture.memory),
        ("network", &posture.network),
        ("files", &posture.files),
    ] {
        if let Guard::Unenforced { why } = held {
            info!(guard, why, "job workers run without this guard");
        }
    }
    let jobs = Jobs::new(
        store,
        pool.clone(),
        args.limits.jobs(job_concurrency, args.max_span_bars),
    );
    // Installed before the address is printed: a signal sent as soon as it
    // appears must reach this handler, not the default action, which ends
    // the process on the spot.
    let mut signals = Signals::register().context("failed to watch for shutdown signals")?;
    let listener = TcpListener::bind(args.listen)
        .await
        .with_context(|| format!("failed to listen on {}", args.listen))?;
    let address = listener
        .local_addr()
        .context("failed to read the address the server listens on")?;
    let scraped = args.metrics.bind().await?;
    let metrics = Metrics::new(&jobs, &live);
    jobs.start()
        .await
        .context("failed to start the job queue")?;
    println!("storage: {}", ctx.storage);
    println!("job_concurrency: {}", jobs.concurrency());
    println!("job_limits: {limits}");
    println!("worker_profile: {started_as}");
    println!("worker_isolation: {posture}");
    println!("job_runtime: {runtime}");
    println!("access: {access}");
    access.warn_if_exposed(address);
    // Answered from here on: the jobs failed as the queue started are
    // counted already.
    let scraped = scraped.map(|bound| bound.start(metrics.clone()));
    // The markets go on being taken in until the server stops: each bar is
    // stored, and then handed to the sessions that follow its market.
    let mut ingestion = ingest.start(&ctx.store, &live)?;
    println!("listening: http://{address}");

    let (begin_shutdown, shutdown_begun) = oneshot::channel::<()>();
    let mut serving = pin!(server::serve(
        listener,
        history,
        jobs.clone(),
        live.clone(),
        metrics,
        access.policy(),
        async move {
            // A dropped sender begins the shutdown as well.
            let _ = shutdown_begun.await;
        }
    ));
    let signal = tokio::select! {
        served = &mut serving => {
            served.context("the server failed")?;
            bail!("the server stopped before any shutdown signal");
        }
        signal = signals.recv() => signal,
    };
    println!("shutdown: {signal}");
    info!(
        "finishing the requests in progress and stopping the jobs that run; a second signal \
         stops without waiting for them"
    );
    // The receiver lives in the server until its shutdown begins.
    let _ = begin_shutdown.send(());
    tokio::select! {
        (served, stopped, (), ()) = async {
            tokio::join!(&mut serving, jobs.stop(), live.stop(), ingestion.stop())
        } => {
            served.context("the server failed while shutting down")?;
            if stopped > 0 {
                info!(stopped, "stopped the jobs that ran; each failed, to be submitted again");
            }
        }
        again = signals.recv() => return Err(unwaited(again)),
    }
    // Every job has ended: the idle workers go, and the scratch directories.
    tokio::task::spawn_blocking(move || pool.stop())
        .await
        .context("failed to stop the job workers")?;
    // Last: the counts were there to read while the server stopped. A
    // scrape in progress is finished as any request is, and a second
    // signal waits for it no more than for one.
    if let Some(scraped) = scraped {
        tokio::select! {
            stopped = scraped.stop() => stopped?,
            again = signals.recv() => return Err(unwaited(again)),
        }
    }
    println!("stopped: requests in progress finished");
    Ok(())
}

/// The end of a server that a second signal, `again`, stopped while it
/// finished what it had in progress.
fn unwaited(again: &str) -> anyhow::Error {
    anyhow::anyhow!(
        "{again} received while finishing requests in progress; stopped without waiting for \
         them"
    )
}

/// The signals that stop the server: SIGINT, which Ctrl-C sends, and
/// SIGTERM, which service managers send.
#[cfg(unix)]
struct Signals {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl Signals {
    /// Installs the handlers now, not at the first wait.
    fn register() -> std::io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    /// The name of the next signal. A stream that has ended never answers.
    async fn recv(&mut self) -> &'static str {
        tokio::select! {
            Some(()) = self.interrupt.recv() => "SIGINT",
            Some(()) = self.terminate.recv() => "SIGTERM",
            else => std::future::pending().await,
        }
    }
}

/// The signal that stops the server on Windows, which has no SIGTERM:
/// Ctrl-C.
#[cfg(windows)]
struct Signals {
    ctrl_c: tokio::signal::windows::CtrlC,
}

#[cfg(windows)]
impl Signals {
    /// Installs the handler now, not at the first wait.
    fn register() -> std::io::Result<Self> {
        Ok(Self {
            ctrl_c: tokio::signal::windows::ctrl_c()?,
        })
    }

    /// The name of the next signal. A stream that has ended never answers.
    async fn recv(&mut self) -> &'static str {
        match self.ctrl_c.recv().await {
            Some(()) => "Ctrl-C",
            None => std::future::pending().await,
        }
    }
}
