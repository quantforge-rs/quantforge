//! One job followed through what a server logs: from its submission, by
//! the queue that runs it, to the worker process that ran it, every line
//! naming the job by the same `job_id`, and the worker's lines the process
//! by its `worker_pid`; a job whose worker crashed found the same way; the
//! pool's workers counted as a scrape reads them; and a session of the
//! stream followed by the `session_id` its client was welcomed under.
//!
//! The lines are the ones `serve run` prints: the same events, written by
//! the formatter the binary sets, into memory in the place of its standard
//! output.

use std::io;
use std::net::SocketAddr;
use std::sync::{Mutex, Once, PoisonError};

use futures_util::{SinkExt, StreamExt};
use quantforge::CandleStore;
use quantforge::server::{
    self, History, HistoryLimits, JobLimits, JobWorker, Jobs, LiveBars, LiveLimits, Metrics,
    NoRuntime, ServerStore, StoreLimits,
};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

use crate::backends::{Backend, Sqlite, ended, expecting, market, submit, upload};
use crate::support::{Pool, bundle, candles, roomy, until};

/// Everything logged since the process's subscriber was set.
static LOGGED: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// Where the subscriber writes: each line whole, after the ones before it.
struct Captured;

impl io::Write for Captured {
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        LOGGED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(line);
        Ok(line.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Keeps what is logged from now on, in the binary's own format. The
/// subscriber is the process's, set once: one set for a thread alone loses
/// the lines of the threads a job runs on.
fn capture() {
    static SET: Once = Once::new();
    SET.call_once(|| {
        let subscriber = tracing_subscriber::fmt()
            .with_writer(|| Captured)
            .with_ansi(false)
            .with_target(false)
            .compact()
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("the only subscriber");
        // A callsite that another thread reached between the subscriber's
        // making and its setting was answered no: ask again for every one.
        tracing::callsite::rebuild_interest_cache();
    });
}

/// The lines logged so far whose field `name` is `value`, in order.
fn lines_of(name: &str, value: &str) -> Vec<String> {
    let logged = LOGGED.lock().unwrap_or_else(PoisonError::into_inner);
    String::from_utf8_lossy(&logged)
        .lines()
        .filter(|line| field(line, name) == Some(value))
        .map(str::to_string)
        .collect()
}

/// What `line` gives its field `name`: the word after `name=`.
fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let named = format!(" {name}=");
    let value = &line[line.find(&named)? + named.len()..];
    value.split(' ').next()
}

/// The lines whose field `name` is `value`, once one of them says `last`:
/// a job's run logs its end just after the store has it. A wait that fails
/// names the field and never its value: a test's output is a log too.
fn lines_through(name: &str, value: &str, last: &str) -> Vec<String> {
    until(&format!("a line of that {name} that says {last:?}"), || {
        let lines = lines_of(name, value);
        lines
            .iter()
            .any(|line| line.contains(last))
            .then_some(lines)
    })
}

/// Which of `said` each line says, in the lines' order.
fn told<'a>(lines: &[String], said: &[&'a str]) -> Vec<&'a str> {
    lines
        .iter()
        .filter_map(|line| said.iter().copied().find(|words| line.contains(words)))
        .collect()
}

/// A server over `backend`, running two jobs at once on `worker`, started,
/// and served on a free loopback port, with its counts.
async fn counted<B: Backend, W: JobWorker + 'static>(
    backend: &B,
    worker: W,
) -> (SocketAddr, Metrics) {
    let store = ServerStore::new(backend.store(), StoreLimits::default());
    let limits = JobLimits {
        concurrency: 2,
        ..JobLimits::default()
    };
    let jobs = Jobs::new(store.clone(), worker, limits);
    jobs.start().await.expect("a started queue");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
    let address = listener.local_addr().expect("its address");
    let live = LiveBars::new(store.clone(), LiveLimits::default());
    let history = History::new(store, HistoryLimits::default());
    let metrics = Metrics::new(&jobs, &live);
    tokio::spawn(server::serve(
        listener,
        history,
        jobs,
        live,
        metrics.clone(),
        std::sync::Arc::new(quantforge::AllowAll),
        std::future::pending(),
    ));
    (address, metrics)
}

/// The value of the sample `series` names in `text`.
fn sample(text: &str, series: &str) -> Option<u64> {
    text.lines()
        .filter_map(|line| line.rsplit_once(' '))
        .find(|(named, _)| *named == series)
        .and_then(|(_, value)| value.parse().ok())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_job_is_traced_from_its_submission_to_its_workers_end_by_its_job_id() {
    capture();
    let backend = Sqlite::new();
    let stored = candles(100);
    backend
        .store()
        .upsert_candles(&market(), &stored)
        .expect("the candles");
    let pool = Pool::start(2, roomy());
    let (address, metrics) = counted(&backend, pool.pool.clone()).await;
    let runs = upload(address, &expecting(&stored)).await;
    let crashes = upload(address, &bundle(r#"workload = "crash""#)).await;
    let ran = submit(address, &runs, 99).await;
    let crashed = submit(address, &crashes, 99).await;
    assert_eq!(ended(address, &ran).await["kind"], "succeeded");
    assert_eq!(ended(address, &crashed).await["kind"], "failed");

    // The job, from the route that queued it, through the queue that ran
    // it, to the worker: five lines, and each names it.
    let lines = lines_through("job_id", &ran, "a job ended");
    let said = [
        "a job was queued",
        "a job started",
        "a worker took the job",
        "the worker's run ended",
        "a job ended",
    ];
    assert_eq!(told(&lines, &said), said, "{lines:#?}");
    assert_eq!(lines.len(), said.len(), "{lines:#?}");
    let line = |words: &str| {
        let found = lines.iter().find(|line| line.contains(words));
        found.unwrap_or_else(|| panic!("no line says {words:?}: {lines:#?}"))
    };
    assert_eq!(
        field(line("a job was queued"), "market"),
        Some(market().to_string().as_str())
    );
    assert_eq!(field(line("a job ended"), "state"), Some("succeeded"));
    assert_eq!(
        field(line("the worker's run ended"), "outcome"),
        Some("succeeded")
    );
    // The queue's lines are the job's span, the worker's its worker's, which
    // names the process as well: one process, from the job's start to its end.
    for words in ["a job started", "a job ended"] {
        assert!(line(words).contains(" job: "), "{}", line(words));
        assert_eq!(field(line(words), "worker_pid"), None, "{words}");
    }
    let worker = field(line("a worker took the job"), "worker_pid").expect("a process");
    assert!(worker.parse::<u32>().is_ok_and(|pid| pid > 0), "{worker}");
    for words in ["a worker took the job", "the worker's run ended"] {
        assert!(line(words).contains(" worker: "), "{}", line(words));
        assert_eq!(field(line(words), "worker_pid"), Some(worker), "{words}");
    }

    // The other job is found the same way, with what became of its worker,
    // which was another process.
    let lines = lines_through("job_id", &crashed, "a job ended");
    let said = [
        "a job was queued",
        "a job started",
        "a worker took the job",
        "a worker stopped before its job finished",
        "the worker's run ended",
        "a job ended",
    ];
    assert_eq!(told(&lines, &said), said, "{lines:#?}");
    let stopped = lines
        .iter()
        .find(|line| line.contains("a worker stopped before its job finished"))
        .expect("the line of the crash");
    assert!(stopped.contains(" WARN "), "{stopped}");
    let other = field(stopped, "worker_pid").expect("a process");
    assert_ne!(other, worker, "every job has a worker of its own");
    assert!(lines.iter().all(|line| !line.contains(&ran)), "{lines:#?}");

    // What a scrape reads of the same server: both ends, and a pool that
    // has its two workers again once the ones that ran are replaced.
    let text = until("two idle workers", || {
        let text = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(metrics.render())
        });
        (sample(&text, r#"quantforge_workers{state="idle"}"#) == Some(2)).then_some(text)
    });
    for (series, value) in [
        (r#"quantforge_jobs_ended_total{state="succeeded"}"#, 1),
        (r#"quantforge_jobs_ended_total{state="failed"}"#, 1),
        (r#"quantforge_jobs_ended_total{state="cancelled"}"#, 0),
        (r#"quantforge_job_run_seconds_count{state="succeeded"}"#, 1),
        (r#"quantforge_job_run_seconds_count{state="failed"}"#, 1),
        ("quantforge_job_wait_seconds_count", 2),
        (r#"quantforge_workers{state="busy"}"#, 0),
        (r#"quantforge_workers{state="starting"}"#, 0),
        ("quantforge_worker_pool_size", 2),
        (r#"quantforge_jobs{state="queued"}"#, 0),
        (r#"quantforge_jobs{state="running"}"#, 0),
    ] {
        assert_eq!(sample(&text, series), Some(value), "{series}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_is_traced_from_its_welcome_to_its_end_by_its_session_id() {
    capture();
    let backend = Sqlite::new();
    backend
        .store()
        .upsert_candles(&market(), &candles(3))
        .expect("the candles");
    let (address, _metrics) = counted(&backend, NoRuntime).await;
    let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://{address}/stream"))
        .await
        .expect("a WebSocket");
    for frame in [
        r#"{"type":"hello","proto_version":1,"min_supported":1,"token":"","capabilities":[]}"#,
        r#"{"type":"subscribe","exchange":"binance","category":"spot","symbol":"BTCUSDT","interval":"1m"}"#,
        r#"{"type":"ping","nonce":7}"#,
    ] {
        let sent = socket.send(Message::Text(frame.into())).await;
        sent.expect("a frame sent");
    }
    // The welcome names the session, and the pong says that the subscribe
    // before it was taken.
    let mut session_id = None;
    loop {
        let message = tokio::time::timeout(std::time::Duration::from_secs(10), socket.next());
        let message = message
            .await
            .expect("a frame in time")
            .expect("an open session");
        let Message::Text(text) = message.expect("a message") else {
            continue;
        };
        let frame: Value = serde_json::from_str(&text).expect("a frame");
        match frame["type"].as_str() {
            Some("welcome") => session_id = frame["session_id"].as_str().map(str::to_string),
            Some("pong") => break,
            Some("error") => panic!("refused: {text}"),
            _ => {}
        }
    }
    let session_id = session_id.expect("a welcome before the pong");
    socket.close(None).await.expect("a close sent");

    let lines = lines_through("session_id", &session_id, "a session ended");
    let said = [
        "a session opened",
        "a session follows a market",
        "a session ended",
    ];
    assert_eq!(told(&lines, &said), said, "{lines:#?}");
    assert!(
        lines.iter().all(|line| line.contains(" session: ")),
        "{lines:#?}"
    );
    assert_eq!(
        field(&lines[1], "market"),
        Some(market().to_string().as_str())
    );
    assert_eq!(field(&lines[2], "reason"), Some("left"));
    assert_eq!(field(&lines[2], "markets"), Some("1"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_the_store_fails_at_for_a_job_is_logged_with_the_jobs_id() {
    capture();
    let backend = Sqlite::new();
    backend
        .store()
        .upsert_candles(&market(), &candles(100))
        .expect("the candles");
    let pool = Pool::start(1, roomy());
    let (address, _metrics) = counted(&backend, pool.pool.clone()).await;
    let sleeps = upload(address, &bundle(r#"workload = "sleep""#)).await;
    let job = submit(address, &sleeps, 99).await;
    let worker = pool.worker_of(&job);

    // The store goes away, and then the job's worker: the job has ended,
    // and the store cannot be told.
    let away = crate::faults::Unopenable::at(&backend.path);
    crate::support::kill(worker);
    let lines = lines_through("job_id", &job, "the store could not answer in time");
    let refused = lines
        .iter()
        .find(|line| line.contains("the store could not answer in time while"))
        .expect("the line of the store's failure");
    // Logged where the store is called, which knows nothing of jobs: the
    // span the call was made in names the job.
    assert!(refused.contains(" WARN job: "), "{refused}");
    assert_eq!(field(refused, "kind"), Some("unavailable"), "{refused}");
    let stopped = lines
        .iter()
        .find(|line| line.contains("a worker stopped before its job finished"))
        .expect("the line of the worker's end");
    assert_eq!(
        field(stopped, "worker_pid"),
        Some(worker.to_string().as_str())
    );

    // The store is back, and the job ends as it did.
    drop(away);
    assert_eq!(ended(address, &job).await["kind"], "failed");
    let lines = lines_through("job_id", &job, "a job ended");
    let last = lines.last().expect("a line");
    assert_eq!(field(last, "state"), Some("failed"), "{last}");
}
