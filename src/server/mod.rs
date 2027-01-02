//! The server other QuantForge instances connect to: the HTTP routes it
//! answers, the job queue behind them, the sessions that follow bars as
//! they close, and how it stops. `quantforge serve run` opens the store the
//! settings select, binds the address, handles the shutdown signals, and
//! hands the listener, the store's [`History`], its [`Jobs`], its
//! [`LiveBars`], the [`Metrics`] that count them and the policy that says
//! who may ask to [`serve`].
//!
//! | Route | Answer |
//! | --- | --- |
//! | `GET /healthz` | `200`, the plain text `ok`, while the server runs |
//! | `GET /version` | `200`, a [`ServerVersion`]: this release and the protocol versions it speaks |
//! | `GET /stream` | `101`, a WebSocket session that follows markets' bars as they close; asked without a WebSocket upgrade, `400` |
//! | `GET /v1/markets` | `200`, the markets the store holds candles of, and the open times each spans |
//! | `GET /v1/candles` | `200`, one market's bars in a range: the segments that hold them, and the tip after them |
//! | `GET /v1/segments/{hash}` | `200`, a segment's stored bytes, which any cache may keep for a year; or `304` |
//! | `GET /v1/runtime` | `200`, what the job workers run bundles on, or none |
//! | `PUT /v1/bundles/{code_hash}` | `201` or `200`, a bundle stored under its code hash |
//! | `POST /v1/backtests` | `201`, a backtest job, queued; or `429`, where the queue is full or the minute's submissions are taken |
//! | `GET /v1/backtests/{job_id}` | `200`, where a job stands |
//! | `GET /v1/backtests` | `200`, the jobs, the last submitted first |
//! | `POST /v1/backtests/{job_id}/cancel` | `200`, a job, cancelled |
//! | `GET /v1/backtests/{job_id}/logs` | `200`, the lines of a job's log after a cursor, and its progress; asked as a WebSocket, `101` and the log followed to its end |
//! | `GET /v1/backtests/{job_id}/result` | `200`, a succeeded job's metrics and where its result files are |
//! | `GET /v1/backtests/{job_id}/result/{file}` | `200`, one result file, `metrics.json`, `trades.arrow` or `equity.arrow`, which the client's cache may keep for a year; or `304` |
//! | `GET /v1/backtests/{job_id}/provenance` | `200`, what a job ran on, as the server recorded it before the job ran, and the identity of its inputs |
//! | `POST /v1/backtests/{job_id}/rerun` | `200`, a succeeded job run again from its provenance, and whether its result came out the same |
//!
//! [`protocol::segments`](crate::protocol::segments) specifies the three
//! history routes, [`protocol::jobs`](crate::protocol::jobs) the job routes
//! and [`protocol::results`](crate::protocol::results) the files a job's
//! result is: their parameters, their answers and their refusals;
//! [`protocol::stream`](crate::protocol::stream) specifies a session of
//! `/stream`. The first three paths name no protocol version: a client asks
//! the first two before it knows which version to send its requests under,
//! and a session agrees on its version in its first two frames (see
//! [`protocol`](crate::protocol)). `HEAD` works wherever `GET` does. Any
//! other path is answered `404 not_found`, a path under a version the server
//! does not speak `400 unsupported_version`, and a known path asked with
//! another method `405 method_not_allowed`, each as the protocol's error
//! envelope.
//!
//! Before any of that the server asks its [`AccessPolicy`] who is calling,
//! for every request but `GET /healthz` and the one that opens `/stream`,
//! whose session says who it is in its hello: a caller the policy does not
//! know is answered `401 unauthorized` whatever it asked for, a path no
//! route answers among them. Where a request names a market, a range of
//! `/v1/candles`, a job's submission, its rerun or its provenance, or a
//! session's `subscribe`, the policy is asked again, with the market and
//! the range, and a caller it knows and refuses is answered `403
//! forbidden` (`access`). The policy is the one [`serve`] is handed, and
//! no route names another: [`AllowAll`](crate::ports::AllowAll) of a
//! server that takes no token, [`StaticToken`](crate::ports::StaticToken)
//! of one that takes one, or a policy written outside the crate.
//!
//! What its callers ask is held to limits, each the server's own and
//! counted over every caller it answers: a range's and a job's span
//! ([`HistoryLimits`], [`JobLimits`]), the jobs that wait to run, the
//! submissions and the history requests it takes in a minute (`rate`), the
//! markets a session follows ([`LiveLimits`]), and each job's CPU time,
//! memory and wall-clock time ([`WorkerLimits`]). A request past one is
//! refused naming the limit and its value
//! ([`protocol`](crate::protocol#limits)): `429 limit_exceeded` where
//! usage has to drop, `429 rate_limited` with `Retry-After` where a clock
//! says when.
//!
//! What the server does is counted as it does it, into its [`Metrics`]:
//! every request by route, method and status, its jobs by the state they
//! are in and ended in, its workers, its sessions, and how long a bar took
//! on its way to them. None of the routes above shows those counts:
//! [`serve_metrics`] answers `GET /metrics` on a listener of its own,
//! which asks no token and is an operator's to place (`metrics`). And what
//! the server logs of a job or a session names it, as `job_id` or
//! `session_id`, on every line from its start to its end.
//!
//! The routes and the queue read and write the store through the storage
//! ports, as a [`ServedStore`] behind one [`ServerStore`], and never open
//! one, so the server uses the store the operator selected and nothing
//! else. A call waits for one of [`StoreLimits::concurrency`] turns at the
//! store, as many as its pool has connections, and runs on a blocking
//! thread, so a slow store never stalls the server's other requests; a
//! request that waits longer than [`StoreLimits::wait`] is answered `503`
//! with `Retry-After`. A job's worker never sees the store: the server reads
//! everything the job runs on, records it as the job's provenance before
//! the job runs, and writes how it ended, its result files with it, in the
//! one change that ends the job. `serve run` runs each job
//! in a worker process of its own, from a [`WorkerPool`], within the limits
//! of [`WorkerLimits`].
//!
//! - `access`: the policy asked, the token a request carries, and the
//!   refusal of a caller it does not let in.
//! - `store`: the store and the turns at it.
//! - `history`: the markets and candles routes.
//! - `selection`: a candles query or a job's data read into a market and a
//!   range, before the store is asked anything.
//! - `segment`: the segment route, its caching headers, and the check of
//!   the bytes it sends.
//! - `jobs`: the job routes, the queue, and what runs a job.
//! - `live`: the stream route, its sessions, and the bars handed to them.
//! - `results`: a job's result as its three files, and as the store keeps
//!   them.
//! - `workers`: the processes that run jobs, one per job, and their limits.
//! - `signal`: a TradingView alert's body read into the model's signal, and
//!   a refused signal's receipt ([`read_signal`], [`refusal_receipt`]).
//! - `webhook`: the route that answers alerts, `POST /hooks/{token}`, on a
//!   listener of its own behind the TLS edge that verifies the sender's
//!   certificate ([`serve_webhooks`]): none of the routes above, and no
//!   part of the protocol. `serve run` does not start it; the command that
//!   hosts the automation does.
//! - `rate`: how many requests of one kind pass in a minute, and the turn
//!   each takes.
//! - `metrics`: what the server counts, the requests among it, and the
//!   listener a scrape reads it on.
//! - `spans`: the spans that name a job, its worker and a session on every
//!   line logged in them, at every log level.
//! - `refusal`: every failed answer, the limit one names, and what a
//!   storage failure tells a client.

mod access;
mod history;
mod jobs;
mod live;
mod metrics;
mod rate;
mod refusal;
mod results;
mod segment;
mod selection;
mod signal;
mod spans;
mod store;
#[cfg(test)]
mod tests;
mod webhook;
mod workers;

use std::fmt::Debug;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, FromRef};
use axum::routing::{get, post, put};
use axum::serve::{Listener, ListenerExt};
use axum::{Json, Router, middleware};
use tokio::net::{TcpListener, TcpStream};
use tracing::debug;

use crate::ports::AccessPolicy;
use crate::protocol::bundle::BundleLimits;
use crate::protocol::{MIN_SUPPORTED, PROTO_VERSION, ProtoVersion, ServerVersion};

pub use history::{
    DEFAULT_MAX_HISTORY_REQUESTS_PER_MIN, DEFAULT_MAX_SPAN_BARS, DEFAULT_MAX_TIP_BARS, History,
    HistoryLimits,
};
pub use jobs::{
    Cancel, DEFAULT_LOG_BYTES, DEFAULT_LOG_LINE_BYTES, DEFAULT_LOG_LINES, DEFAULT_MAX_QUEUED_JOBS,
    DEFAULT_MAX_SUBMISSIONS_PER_MIN, JobInput, JobLimits, JobLog, JobWorker, Jobs, LogLimits,
    NoRuntime, WorkerLoad, WorkerOutcome,
};
pub use live::{DEFAULT_MAX_SUBSCRIPTIONS, LatencyHistogram, LiveBars, LiveLimits, PublishLatency};
pub use metrics::{METRICS_PATH, Metrics, serve_metrics};
pub use results::{BacktestOutput, ResultFile};
pub use signal::{external_signal, read_delivery, read_signal, refusal_receipt};
pub use spans::TARGET as SPANS_TARGET;
pub use store::{ServedStore, ServerStore, StoreLimits};
pub use webhook::{
    DEFAULT_DELIVERY_BUDGET, DEFAULT_MAX_DELIVERIES_PER_MIN, DeliveryCounts, EdgeRule, HOOKS_PATH,
    InvalidEdgeRule, MAX_DELIVERIES_PER_MIN, WebhookLimits, Webhooks, serve_webhooks,
};
pub use workers::{
    CONTAINER_SCRATCH, ContainerProfile, DEFAULT_JOB_CPU_SECS, DEFAULT_JOB_MEMORY_MIB,
    DEFAULT_JOB_WALL_SECS, DEFAULT_WORKER_ENGINE, Execution, Guard, JOB_PACKAGES, JobEnd,
    PYTHON_WORKER_MODULE, PoolConfig, Posture, Prepared, Reporter, RunningWorker, SessionLine,
    SessionLines, StrategySession, StrategyWorker, WORKER_COMMAND, WorkerError, WorkerJob,
    WorkerLimits, WorkerMode, WorkerPool, WorkerProfile, WorkerProgram, WorkerRuntime,
    WorkerSession, protect_server, run_backtest, run_session, run_worker, run_worker_with,
    sandbox_exists,
};

/// Answers every route on `listener` until `shutdown` resolves, the history
/// routes from `history`, the job routes from `jobs` and the stream from
/// `live`, each to the callers `access` lets in, which with
/// [`AllowAll`](crate::ports::AllowAll) is whoever reaches the listener,
/// and counts every request it answers into `metrics`.
/// Then it stops accepting connections at once, closes the idle
/// ones, and returns once every request already in progress has been
/// answered, however long that takes. A caller that cannot wait drops this
/// future and ends the runtime, which cuts those requests off. The jobs
/// keep running until [`Jobs::stop`], and the stream's sessions stay open
/// until [`LiveBars::stop`].
pub async fn serve<F>(
    listener: TcpListener,
    history: History,
    jobs: Jobs,
    live: LiveBars,
    metrics: Metrics,
    access: Arc<dyn AccessPolicy>,
    shutdown: F,
) -> io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    serve_on(
        without_delay(listener),
        router(history, jobs, live, metrics, access),
        shutdown,
    )
    .await
}

/// `listener`, each connection it accepts sent as it is written: a bar goes
/// to its session when it closes, not once a packet is full or the frame
/// before it was acknowledged.
fn without_delay(listener: TcpListener) -> impl Listener<Io = TcpStream, Addr = SocketAddr> {
    listener.tap_io(|connection| {
        if let Err(failure) = connection.set_nodelay(true) {
            debug!(%failure, "a connection keeps its send delay");
        }
    })
}

/// [`serve`] over any listener and router, so that a test can see the
/// listener being let go and add a route that takes its time.
async fn serve_on<L, F>(listener: L, router: Router, shutdown: F) -> io::Result<()>
where
    L: Listener,
    L::Addr: Debug,
    F: Future<Output = ()> + Send + 'static,
{
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown)
        .await
}

/// What the routes read: the store, the history routes' limits, the jobs,
/// the live plane, and the policy that says who may ask.
#[derive(Clone)]
struct ServerState {
    store: ServerStore,
    history: History,
    jobs: Jobs,
    live: LiveBars,
    gate: access::Gate,
}

impl FromRef<ServerState> for access::Gate {
    fn from_ref(state: &ServerState) -> Self {
        state.gate.clone()
    }
}

impl FromRef<ServerState> for ServerStore {
    fn from_ref(state: &ServerState) -> Self {
        state.store.clone()
    }
}

impl FromRef<ServerState> for History {
    fn from_ref(state: &ServerState) -> Self {
        state.history.clone()
    }
}

impl FromRef<ServerState> for Jobs {
    fn from_ref(state: &ServerState) -> Self {
        state.jobs.clone()
    }
}

impl FromRef<ServerState> for LiveBars {
    fn from_ref(state: &ServerState) -> Self {
        state.live.clone()
    }
}

/// Every route, the history and job ones under each protocol version the
/// server speaks, each behind `access` but the two that take no token, and
/// every request counted into `metrics` once it is answered.
fn router(
    history: History,
    jobs: Jobs,
    live: LiveBars,
    metrics: Metrics,
    access: Arc<dyn AccessPolicy>,
) -> Router {
    // An upload larger than any bundle within the limits is refused unread.
    let upload_bytes =
        usize::try_from(BundleLimits::default().max_archive_bytes()).unwrap_or(usize::MAX);
    let state = ServerState {
        store: history.store().clone(),
        history,
        jobs,
        live,
        gate: access::Gate::new(access),
    };
    // What a caller is asked no token for: a probe says nothing of the
    // server but that it runs, and a session says who it is in its hello.
    let open = Router::new()
        .route("/healthz", get(healthz))
        .route("/stream", get(live::stream))
        .method_not_allowed_fallback(refusal::wrong_method);
    let mut router = Router::new().route("/version", get(version));
    for number in MIN_SUPPORTED.0..=PROTO_VERSION.0 {
        let version = ProtoVersion(number).path_segment();
        router = router
            .route(&format!("/{version}/markets"), get(history::markets))
            .route(&format!("/{version}/candles"), get(history::candles))
            .route(
                &format!("/{version}/segments/{{hash}}"),
                get(segment::segment),
            )
            .route(&format!("/{version}/runtime"), get(jobs::runtime))
            .route(
                &format!("/{version}/bundles/{{code_hash}}"),
                put(jobs::upload).layer(DefaultBodyLimit::max(upload_bytes)),
            )
            .route(
                &format!("/{version}/backtests"),
                get(jobs::list).post(jobs::submit),
            )
            .route(&format!("/{version}/backtests/{{job_id}}"), get(jobs::job))
            .route(
                &format!("/{version}/backtests/{{job_id}}/cancel"),
                post(jobs::cancel),
            )
            .route(
                &format!("/{version}/backtests/{{job_id}}/logs"),
                get(jobs::logs),
            )
            .route(
                &format!("/{version}/backtests/{{job_id}}/result"),
                get(jobs::result),
            )
            .route(
                &format!("/{version}/backtests/{{job_id}}/result/{{file}}"),
                get(jobs::result_file),
            )
            .route(
                &format!("/{version}/backtests/{{job_id}}/provenance"),
                get(jobs::provenance),
            )
            .route(
                &format!("/{version}/backtests/{{job_id}}/rerun"),
                post(jobs::rerun),
            );
    }
    // Everything else, a path no route answers among it, once the policy
    // lets the caller in.
    let admitted = middleware::from_fn_with_state(state.clone(), access::admit);
    let behind = router
        .fallback(refusal::no_route)
        .method_not_allowed_fallback(refusal::wrong_method)
        .layer(admitted);
    // Around all of it: a refusal is counted as the answer it is.
    let counted = middleware::from_fn_with_state(metrics, metrics::count);
    open.merge(behind).layer(counted).with_state(state)
}

async fn healthz() -> &'static str {
    "ok"
}

async fn version() -> Json<ServerVersion> {
    Json(ServerVersion {
        version: env!("CARGO_PKG_VERSION").to_string(),
        proto_version: PROTO_VERSION,
        min_supported: MIN_SUPPORTED,
    })
}
