//! A server whose store goes away under it while one job runs and another
//! waits, each backend losing it as a deployment would: SQLite's file
//! becomes one that cannot be opened, and PostgreSQL, on the server the
//! tests may restart, crashes and stays down a while. The server answers
//! `503` meanwhile; the job that ended before is served as it was; the job
//! that was running ends once the store is back, its log kept; the queued
//! job then runs once; and once the server stops, nothing is left of its
//! workers, and on PostgreSQL of its connections.

use std::any::Any;
use std::net::SocketAddr;
use std::time::Duration;

use quantforge::server::{
    self, DEFAULT_MAX_SPAN_BARS, History, HistoryLimits, JobLimits, Jobs, LiveBars, LiveLimits,
    LogLimits, ServerStore, StoreLimits, WorkerPool,
};
use quantforge::{CandleStore, JobStore};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use crate::backends::{Backend, Sqlite, client, ended, market, submit, upload};
use crate::faults::Unopenable;
use crate::support::{Pool, bundle, candles, roomy, until};

/// How many connections the server's store may hold: its pool's size.
const POOL_SIZE: u32 = 8;

/// A store that can go away under its server, the way its backend does.
trait Losable: Backend {
    /// The server's own store on the database: its own pool, where it has
    /// one, so that what the test reads takes none of the server's.
    fn server_store(&self) -> Self::Store;

    /// Takes the store away until the guard drops.
    fn go_away(&self) -> Box<dyn Any>;

    /// How many sessions the server's store holds open on its database,
    /// where it holds any between calls.
    fn server_sessions(&self) -> Option<u32>;
}

impl Losable for Sqlite {
    fn server_store(&self) -> Self::Store {
        self.store()
    }

    fn go_away(&self) -> Box<dyn Any> {
        Box::new(Unopenable::at(&self.path))
    }

    /// A connection per call: none to count, and none to leak.
    fn server_sessions(&self) -> Option<u32> {
        None
    }
}

/// The job routes over `backend`, one job at a time on `pool`, served on a
/// free loopback port until `stop`.
struct Served {
    address: SocketAddr,
    jobs: Jobs,
    shutdown: oneshot::Sender<()>,
    serving: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Served {
    async fn start<B: Losable>(backend: &B, pool: &WorkerPool) -> Self {
        let store = ServerStore::new(backend.server_store(), StoreLimits::default());
        let jobs = Jobs::new(
            store.clone(),
            pool.clone(),
            JobLimits {
                concurrency: 1,
                max_span_bars: DEFAULT_MAX_SPAN_BARS,
                log: LogLimits::default(),
                ..JobLimits::default()
            },
        );
        jobs.start().await.expect("a started queue");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
        let address = listener.local_addr().expect("its address");
        let live = LiveBars::new(store.clone(), LiveLimits::default());
        let history = History::new(store, HistoryLimits::default());
        let (shutdown, stopped) = oneshot::channel();
        let metrics = server::Metrics::new(&jobs, &live);
        let serving = tokio::spawn(server::serve(
            listener,
            history,
            jobs.clone(),
            live,
            metrics,
            std::sync::Arc::new(quantforge::AllowAll),
            async {
                let _ = stopped.await;
            },
        ));
        Self {
            address,
            jobs,
            shutdown,
            serving,
        }
    }

    /// Stops the queue and then the routes, as `serve run` does.
    async fn stop(self) {
        self.jobs.stop().await;
        let _ = self.shutdown.send(());
        self.serving
            .await
            .expect("the server's task")
            .expect("the server");
    }
}

/// `path`'s status and JSON body.
async fn get(address: SocketAddr, path: &str) -> (u16, Value) {
    let response = client()
        .get(format!("http://{address}{path}"))
        .send()
        .await
        .expect("a response");
    let status = response.status().as_u16();
    (status, response.json().await.expect("a JSON body"))
}

/// Everything the server says of a job: its status, result and provenance.
async fn told(address: SocketAddr, job: &str) -> Vec<(u16, Value)> {
    let mut told = Vec::new();
    for path in ["", "/result", "/provenance"] {
        told.push(get(address, &format!("/v1/backtests/{job}{path}")).await);
    }
    told
}

async fn a_server_whose_store_goes_away_loses_and_repeats_no_job<B: Losable>(backend: &B) {
    backend
        .store()
        .upsert_candles(&market(), &candles(100))
        .expect("the candles");
    let pool = Pool::start(1, roomy());
    let served = Served::start(backend, &pool.pool).await;
    let address = served.address;
    let quick = upload(address, &bundle(r#"workload = "report""#)).await;
    // Ten lines, 300 ms apart: three seconds of work.
    let slow = upload(
        address,
        &bundle("workload = \"log\"\nlines = 10\npause_ms = 300"),
    )
    .await;

    let finished = submit(address, &quick, 99).await;
    assert_eq!(ended(address, &finished).await["kind"], "succeeded");
    let before = told(address, &finished).await;

    let running = submit(address, &slow, 99).await;
    let watched = pool.pool.clone();
    let wanted = running.clone();
    tokio::task::spawn_blocking(move || {
        until("the running job's worker", || {
            watched
                .running()
                .into_iter()
                .any(|worker| worker.job_id == wanted)
                .then_some(())
        })
    })
    .await
    .expect("the worker");
    let queued = submit(address, &quick, 99).await;

    let away = backend.go_away();
    let (status, body) = get(address, "/v1/markets").await;
    assert_eq!(status, 503, "{body}");
    assert_eq!(body["error"]["code"], "unavailable");
    // The running job's worker ends meanwhile, and its end waits for the
    // store: the store stays away until the worker is done, and a while
    // after, which no assertion depends on.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !pool.pool.running().is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the running job's worker never ended"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    drop(away);

    let state = ended(address, &running).await;
    assert_eq!(state["kind"], "succeeded", "{state}");
    let state = ended(address, &queued).await;
    assert_eq!(state["kind"], "succeeded", "{state}");
    assert_eq!(
        told(address, &finished).await,
        before,
        "the job that ended before, as it was"
    );
    let (_, list) = get(address, "/v1/backtests?limit=10").await;
    let listed = list["jobs"].as_array().expect("the jobs");
    assert_eq!(listed.len(), 3, "each job once: {list}");
    for job in [&finished, &running, &queued] {
        let (status, provenance) = get(address, &format!("/v1/backtests/{job}/provenance")).await;
        assert_eq!(status, 200, "{provenance}");
    }
    let (_, log) = get(address, &format!("/v1/backtests/{running}/logs")).await;
    assert_eq!(log["lines"].as_array().map(Vec::len), Some(10), "{log}");
    assert_eq!(log["complete"], true);
    let stored = backend
        .store()
        .job_log(&quantforge::JobId::new(&running).expect("an id"));
    assert!(stored.expect("a read").is_some(), "the log is in the store");

    if let Some(sessions) = backend.server_sessions() {
        assert!(sessions <= POOL_SIZE, "{sessions} sessions");
    }
    served.stop().await;
    if backend.server_sessions().is_some() {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while backend.server_sessions() != Some(0) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the stopped server still holds {:?} sessions",
                backend.server_sessions()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    // Stopped, the pool leaves no worker: each one's scratch directory goes
    // with it, and the root with the last.
    pool.pool.stop();
    let left: Vec<_> = std::fs::read_dir(pool.parent())
        .expect("the scratch parent")
        .map(|entry| entry.expect("an entry").file_name())
        .collect();
    assert!(left.is_empty(), "left behind: {left:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_whose_sqlite_file_goes_away_loses_and_repeats_no_job() {
    a_server_whose_store_goes_away_loses_and_repeats_no_job(&Sqlite::new()).await;
}

#[cfg(feature = "postgres")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_whose_postgresql_crashes_loses_and_repeats_no_job() {
    if let Some(backend) = postgres::OnRestartServer::new() {
        a_server_whose_store_goes_away_loses_and_repeats_no_job(&backend).await;
    }
}

/// The store on a database of its own on the server the tests may
/// restart, held for this test alone.
#[cfg(feature = "postgres")]
mod postgres {
    use std::sync::MutexGuard;

    use quantforge::storage::postgres::PostgresStore;

    use super::*;
    use crate::backends::server_helpers::{IsolatedDatabase, query, settings};
    use crate::faults::{RESTART_URL, RestartServer};

    pub(super) struct OnRestartServer {
        // Dropped in this order: the stores, the database, the lock.
        store: PostgresStore,
        database: IsolatedDatabase,
        server: RestartServer,
        _one: MutexGuard<'static, ()>,
    }

    /// The name the server's own store gives its sessions.
    const SERVER: &str = "quantforge-outage-server";

    impl OnRestartServer {
        pub(super) fn new() -> Option<Self> {
            let Some(server) = RestartServer::from_env() else {
                eprintln!("skipping: {RESTART_URL} is unset");
                return None;
            };
            let one = server.exclusive();
            let database = IsolatedDatabase::create(&server.url);
            let store = PostgresStore::connect(&settings(&database.url)).expect("a store");
            CandleStore::init(&store).expect("init");
            Some(Self {
                store,
                database,
                server,
                _one: one,
            })
        }
    }

    impl Backend for OnRestartServer {
        type Store = PostgresStore;
        const NAME: &'static str = "postgres";

        fn store(&self) -> PostgresStore {
            self.store.within(Duration::from_secs(5))
        }

        fn hold_open(&self) -> Box<dyn Any> {
            Box::new(self.store())
        }

        fn execute(&self, sql: &str) {
            query(&self.database.url, sql);
        }

        fn blob(&self, bytes: &[u8]) -> String {
            format!("'\\x{}'", hex::encode(bytes))
        }
    }

    impl Losable for OnRestartServer {
        /// A pool of `serve run`'s size, its sessions named apart.
        fn server_store(&self) -> PostgresStore {
            let mut settings = settings(&self.database.url);
            settings.pool_size = POOL_SIZE;
            settings.application_name = SERVER.to_string();
            let store = PostgresStore::connect(&settings).expect("the server's store");
            store.within(Duration::from_secs(5))
        }

        fn go_away(&self) -> Box<dyn Any> {
            Box::new(self.server.crashed())
        }

        fn server_sessions(&self) -> Option<u32> {
            let rows = query(
                &self.server.url,
                &format!(
                    "SELECT CAST(COUNT(*) AS TEXT) FROM pg_stat_activity \
                     WHERE datname = '{}' AND application_name = '{SERVER}'",
                    self.database.name
                ),
            );
            rows[0][0].as_deref().and_then(|count| count.parse().ok())
        }
    }
}
