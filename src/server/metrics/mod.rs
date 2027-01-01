//! What a server counts while it runs, and the listener it is read on:
//! `GET /metrics`, in Prometheus' text format. `serve run
//! --metrics-listen` gives the route an address of its own, which answers
//! nothing else and asks no token, so that whoever scrapes a server holds
//! none of its clients' rights, and no client reaches its numbers: bind it
//! where only the scraper reaches it.
//!
//! | Metric | Type | What it counts |
//! | --- | --- | --- |
//! | `quantforge_build_info` | gauge | `1`, with the server's `version` as its label |
//! | `quantforge_start_time_seconds` | gauge | when the server started, as Unix time |
//! | `quantforge_store_up` | gauge | `1` where the store answered this scrape's count of the queue, `0` where it did not |
//! | `quantforge_jobs` | gauge | jobs as they stand now, by `state`: `queued`, as the store counts them and left out where it did not answer, and `running` |
//! | `quantforge_jobs_queued_limit` | gauge | the most jobs that wait to run at once |
//! | `quantforge_job_slots` | gauge | how many jobs run at once |
//! | `quantforge_jobs_ended_total` | counter | jobs that ended since the server started, by `state`: `succeeded`, `failed`, `cancelled` |
//! | `quantforge_job_wait_seconds` | histogram | from a job's submission to its start |
//! | `quantforge_job_run_seconds` | histogram | from a job's start to its end, by the `state` it ended in |
//! | `quantforge_log_streams` | gauge | WebSocket streams of a job's log open now |
//! | `quantforge_workers` | gauge | the pool's workers by `state`: `idle`, `starting`, `busy` |
//! | `quantforge_worker_pool_size` | gauge | how many workers the pool keeps |
//! | `quantforge_stream_sessions` | gauge | sessions of `/stream` open now |
//! | `quantforge_stream_subscriptions` | gauge | markets followed now, each session's counted |
//! | `quantforge_stream_sessions_opened_total` | counter | sessions opened since the server started |
//! | `quantforge_stream_sessions_ended_total` | counter | sessions ended since then, by `reason` |
//! | `quantforge_ingest_to_publish_seconds` | histogram | from a bar's arrival to its hand-over to the sessions that follow its market |
//! | `quantforge_commit_to_publish_seconds` | histogram | from the store's answer for a bar to that hand-over |
//! | `quantforge_http_requests_total` | counter | requests answered, by `route`, `method` and `status` |
//! | `quantforge_http_response_bytes_total` | counter | bytes of the bodies those answers held, by the same labels |
//! | `quantforge_http_request_seconds` | histogram | how long a request took, by `route` |
//!
//! The history plane's requests are the three routes of
//! `/v1/markets`, `/v1/candles` and `/v1/segments/{hash}`; a segment a
//! client's cache already held is a `304` of the last, and the bytes served
//! are the bytes of their `200`s. A label's value is the server's own
//! choice, never a caller's text: a route is the path as the server
//! declares it, so no market, job or token is ever part of one
//! (`requests`). `docs/server-operations.md` says what each number means
//! for whoever runs a server, and which panels they make.
//!
//! A count starts from nothing as the server starts, and a gauge says how
//! things stand as it is read. The one number the store is asked for is the
//! queue's length: a store that cannot answer leaves it out and shows as
//! `quantforge_store_up 0`, and the rest is answered all the same, from
//! memory. The scrapes ask it one after another, so together they take one
//! of the store's turns, however many reach the listener at once.
//!
//! - `histogram`: times counted in buckets, without a lock.
//! - `requests`: the requests counted by route, method and status.
//! - `text`: the format a scrape is answered in.

mod histogram;
mod requests;
mod text;

use std::fmt;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::header::CONTENT_TYPE;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tokio::net::TcpListener;
use tokio::sync::Mutex;

pub(in crate::server) use histogram::{Histogram, Times};
pub(in crate::server) use requests::count;

use self::requests::Requests;
use self::text::{Exposition, Kind};
use super::history::fresh;
use super::jobs::{FINAL, Jobs};
use super::live::{Ending, LatencyHistogram, LiveBars};
use super::refusal;
use crate::model::{JobPhase, TimestampMs, now_utc_ms};

/// The path a scrape asks.
pub const METRICS_PATH: &str = "/metrics";

/// What a server counts, read from its jobs and its live plane as they
/// stand, with the requests its routes answered. Cloned, it is the same
/// counts: [`serve`](super::serve) is handed one and counts its requests
/// into it, and [`serve_metrics`] answers a scrape from it.
#[derive(Clone)]
pub struct Metrics {
    inner: Arc<Inner>,
}

struct Inner {
    /// When the counts began: as the server started.
    started_ms: TimestampMs,
    requests: Requests,
    jobs: Jobs,
    live: LiveBars,
    /// Held while a scrape asks the store for the queue's length, so that
    /// the scrapes together take one turn at the store, however many ask.
    asking: Mutex<()>,
}

impl Metrics {
    /// The counts of a server that runs `jobs` and hands bars on through
    /// `live`, beginning now.
    pub fn new(jobs: &Jobs, live: &LiveBars) -> Self {
        Self {
            inner: Arc::new(Inner {
                started_ms: now_utc_ms(),
                requests: Requests::default(),
                jobs: jobs.clone(),
                live: live.clone(),
                asking: Mutex::new(()),
            }),
        }
    }

    /// The requests counted so far, which a request's middleware adds to.
    fn requests(&self) -> &Requests {
        &self.inner.requests
    }

    /// Everything counted, as a scrape is answered it: Prometheus' text
    /// format, version 0.0.4. It asks the store for the queue's length, and
    /// waits for that as a request does, one scrape after another; nothing
    /// else here waits.
    pub async fn render(&self) -> String {
        let queued = {
            let _asking = self.inner.asking.lock().await;
            self.inner.jobs.queued().await.ok()
        };
        let mut text = Exposition::default();
        self.server(&mut text, queued.is_some());
        self.jobs(&mut text, queued);
        self.workers(&mut text);
        self.stream(&mut text);
        self.http(&mut text);
        text.finish()
    }

    fn server(&self, text: &mut Exposition, store_up: bool) {
        let name = "quantforge_build_info";
        text.family(name, Kind::Gauge, "The server's build: always 1.");
        text.sample(name, &[("version", env!("CARGO_PKG_VERSION"))], 1);
        let name = "quantforge_start_time_seconds";
        text.family(name, Kind::Gauge, "When the server started, as Unix time.");
        let started_ms = u64::try_from(self.inner.started_ms).unwrap_or(0);
        text.seconds(name, &[], Duration::from_millis(started_ms));
        let name = "quantforge_store_up";
        let help = "Whether the store answered this scrape's count of the queue.";
        text.family(name, Kind::Gauge, help);
        text.sample(name, &[], u64::from(store_up));
    }

    fn jobs(&self, text: &mut Exposition, queued: Option<u64>) {
        let jobs = &self.inner.jobs;
        let (limits, counts) = (jobs.limits(), jobs.counts());
        let name = "quantforge_jobs";
        let help = "Jobs as they stand now, by state; queued is the store's count.";
        text.family(name, Kind::Gauge, help);
        if let Some(queued) = queued {
            text.sample(name, &[("state", JobPhase::Queued.as_str())], queued);
        }
        let running = [("state", JobPhase::Running.as_str())];
        text.sample(name, &running, count_of(jobs.running_now()));
        let name = "quantforge_jobs_queued_limit";
        let help = "The most jobs that wait to run at once.";
        text.family(name, Kind::Gauge, help);
        text.sample(name, &[], limits.max_queued);
        let name = "quantforge_job_slots";
        text.family(name, Kind::Gauge, "How many jobs run at once.");
        text.sample(name, &[], count_of(limits.concurrency));
        let name = "quantforge_jobs_ended_total";
        let help = "Jobs that ended since the server started, by state.";
        text.family(name, Kind::Counter, help);
        for phase in FINAL {
            let ended = counts.ended_as(phase);
            text.sample(name, &[("state", phase.as_str())], ended);
        }
        let name = "quantforge_job_wait_seconds";
        let help = "From a job's submission to its start.";
        text.family(name, Kind::Histogram, help);
        let waits = counts.waits();
        text.histogram(name, &[], waits.buckets(), (waits.sum(), waits.count()));
        let name = "quantforge_job_run_seconds";
        let help = "From a job's start to its end, by the state it ended in.";
        text.family(name, Kind::Histogram, help);
        for phase in FINAL {
            if let Some(ran) = counts.ran_as(phase) {
                let state = [("state", phase.as_str())];
                text.histogram(name, &state, ran.buckets(), (ran.sum(), ran.count()));
            }
        }
        let name = "quantforge_log_streams";
        let help = "WebSocket streams of a job's log open now.";
        text.family(name, Kind::Gauge, help);
        text.sample(name, &[], count_of(jobs.log_streams()));
    }

    /// The pool's workers, where what runs the jobs keeps a pool.
    fn workers(&self, text: &mut Exposition) {
        let Some(load) = self.inner.jobs.workers() else {
            return;
        };
        let name = "quantforge_workers";
        let help = "The pool's workers by state: idle, starting or busy with a job.";
        text.family(name, Kind::Gauge, help);
        for (state, workers) in [
            ("idle", load.idle),
            ("starting", load.starting),
            ("busy", load.busy),
        ] {
            text.sample(name, &[("state", state)], count_of(workers));
        }
        let name = "quantforge_worker_pool_size";
        text.family(name, Kind::Gauge, "How many workers the pool keeps.");
        text.sample(name, &[], count_of(load.size));
    }

    fn stream(&self, text: &mut Exposition) {
        let live = &self.inner.live;
        let name = "quantforge_stream_sessions";
        text.family(name, Kind::Gauge, "Sessions of /stream open now.");
        text.sample(name, &[], count_of(live.sessions()));
        let name = "quantforge_stream_subscriptions";
        let help = "Markets followed now, each session's counted.";
        text.family(name, Kind::Gauge, help);
        text.sample(name, &[], count_of(live.subscriptions()));
        let name = "quantforge_stream_sessions_opened_total";
        let help = "Sessions of /stream opened since the server started.";
        text.family(name, Kind::Counter, help);
        text.sample(name, &[], live.counts().opened());
        let name = "quantforge_stream_sessions_ended_total";
        let help = "Sessions of /stream ended since the server started, by reason.";
        text.family(name, Kind::Counter, help);
        for ending in Ending::ALL {
            let ended = live.counts().ended(ending);
            text.sample(name, &[("reason", ending.as_str())], ended);
        }
        let latency = live.latency();
        let name = "quantforge_ingest_to_publish_seconds";
        let help = "From a bar's arrival to its hand-over to the sessions that follow its market.";
        publish_latency(text, name, help, &latency.ingest_to_publish);
        let name = "quantforge_commit_to_publish_seconds";
        let help = "From the store's answer for a bar to its hand-over to those sessions.";
        publish_latency(text, name, help, &latency.commit_to_publish);
    }

    fn http(&self, text: &mut Exposition) {
        let routes = self.inner.requests.read();
        let name = "quantforge_http_requests_total";
        let help = "Requests answered, by route, method and status.";
        text.family(name, Kind::Counter, help);
        for (route, method, status, answered) in answers(&routes) {
            let labels = [("route", route), ("method", method), ("status", &*status)];
            text.sample(name, &labels, answered.requests);
        }
        let name = "quantforge_http_response_bytes_total";
        let help = "Bytes of the bodies of the answers, by route, method and status.";
        text.family(name, Kind::Counter, help);
        for (route, method, status, answered) in answers(&routes) {
            let labels = [("route", route), ("method", method), ("status", &*status)];
            text.sample(name, &labels, answered.bytes);
        }
        let name = "quantforge_http_request_seconds";
        let help = "How long a request took, by route.";
        text.family(name, Kind::Histogram, help);
        for count in &routes {
            let route = [("route", count.route.as_str())];
            let took = &count.took;
            text.histogram(name, &route, took.buckets(), (took.sum(), took.count()));
        }
    }
}

/// Every count of `routes`, with its route, its method and its status.
fn answers(
    routes: &[requests::RouteCount],
) -> impl Iterator<Item = (&str, &'static str, String, requests::Answered)> {
    routes.iter().flat_map(|count| {
        count.answered.iter().map(|&(method, status, answered)| {
            (count.route.as_str(), method, status.to_string(), answered)
        })
    })
}

/// One of the live plane's two histograms.
fn publish_latency(text: &mut Exposition, name: &str, help: &str, times: &LatencyHistogram) {
    text.family(name, Kind::Histogram, help);
    text.histogram(name, &[], times.buckets(), (times.sum(), times.count()));
}

/// A count of things held in memory, as a sample's value.
fn count_of(things: usize) -> u64 {
    u64::try_from(things).unwrap_or(u64::MAX)
}

impl fmt::Debug for Metrics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Metrics")
            .field("started_ms", &self.inner.started_ms)
            .finish_non_exhaustive()
    }
}

/// Answers `GET /metrics` on `listener` from `metrics` until `shutdown`
/// resolves, to whoever reaches it, and nothing else: any other path is
/// answered `404`, and another method `405`, as the server's own listener
/// answers them. A scrape is not counted among the server's requests.
pub async fn serve_metrics<F>(
    listener: TcpListener,
    metrics: Metrics,
    shutdown: F,
) -> io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    axum::serve(listener, scraped(metrics))
        .with_graceful_shutdown(shutdown)
        .await
}

/// The one route of the metrics listener.
fn scraped(metrics: Metrics) -> Router {
    Router::new()
        .route(METRICS_PATH, get(scrape))
        .fallback(refusal::no_route)
        .method_not_allowed_fallback(refusal::wrong_method)
        .with_state(metrics)
}

/// `GET /metrics`.
async fn scrape(State(metrics): State<Metrics>) -> Response {
    let text = metrics.render().await;
    fresh(([(CONTENT_TYPE, text::CONTENT_TYPE)], text).into_response())
}
