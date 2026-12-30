//! How long a bar takes from its ingester to a server's sessions, measured
//! on SQLite and, when `QUANTFORGE_TEST_POSTGRES_URL` is set, on PostgreSQL.
//! The data sync engine takes 2,000 closed bars of a market one at a time
//! from an exchange's stream, as a server's ingester takes them, stores each
//! in a write of its own, and hands it to a server that 16 sessions follow
//! over connections of their own. Each bar is timed twice, to the moment it
//! was on every session's queue: from the moment the engine took it in, and
//! from the moment the store answered for it.
//!
//! A measurement, not a check of speed: it asserts that every bar was
//! handed on once, reached every session, and was counted by the server's
//! own histograms, and nothing about how long any took. It runs only when
//! asked, in release:
//!
//! ```text
//! cargo test --release --test storage latency -- --ignored --nocapture
//! ```
//!
//! It prints the times alone: nothing of where the store is.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use quantforge::server::{
    DEFAULT_MAX_SPAN_BARS, History, HistoryLimits, JobLimits, Jobs, LiveBars, LiveLimits,
    LogLimits, NoRuntime, ServedStore, ServerStore, StoreLimits, serve,
};
use quantforge::{
    Candle, CandleStore, CommittedBar, DataSyncConfig, DataSyncEngine, ExchangeCapabilities,
    ExchangeConnector, ExchangeError, ExchangeId, Interval, KlineRequest, KlineStream,
    MarketDataConnector, MarketId, PublishError, Publisher, Symbol, SymbolRules, SyncTransport,
    TimestampMs, now_utc_ms,
};
use rust_decimal::Decimal;
use tokio_tungstenite::tungstenite::Message;

use crate::conformance::Backend;
use crate::sqlite::Sqlite;

const BARS: i64 = 2_000;
const SESSIONS: usize = 16;
/// 2026-10-20T00:00:00Z.
const FROM: i64 = 1_792_454_400_000;
const MINUTE: i64 = 60_000;

fn market() -> MarketId {
    MarketId::new(
        ExchangeId::BinanceSpot,
        Symbol::new("BTCUSDT").expect("a symbol"),
        Interval::M1,
    )
}

/// The `1m` bar `index` minutes after [`FROM`], as an exchange reports one.
fn bar(index: i64) -> Candle {
    let cents = |value: i64| Decimal::new(value, 2);
    let base = 6_700_000 + (index * 37) % 50_000;
    Candle {
        open_time_ms: FROM + index * MINUTE,
        close_time_ms: FROM + index * MINUTE + MINUTE - 1,
        open: cents(base),
        high: cents(base + 125),
        low: cents(base - 125),
        close: cents(base + 40),
        volume: Decimal::new(1_000_000_000 + (index * 7_919) % 900_000_000, 8),
        trades: Some(1_234),
    }
}

/// An exchange whose pages are empty and whose stream pushes [`BARS`] bars,
/// each as soon as the one before it was taken.
struct Pushing;

impl ExchangeConnector for Pushing {
    fn exchange_id(&self) -> ExchangeId {
        market().exchange
    }

    fn capabilities(&self) -> ExchangeCapabilities {
        let mut capabilities = ExchangeCapabilities::default();
        capabilities.streams.klines = true;
        capabilities
    }

    fn is_production(&self) -> bool {
        false
    }
}

#[async_trait]
impl MarketDataConnector for Pushing {
    async fn fetch_klines(&self, _: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
        Ok(Vec::new())
    }

    async fn fetch_symbol_rules(&self, _: &Symbol) -> Result<SymbolRules, ExchangeError> {
        Err(ExchangeError::InvalidRequest {
            message: "a stream of bars has no rules".to_string(),
        })
    }

    async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
        Ok(now_utc_ms())
    }

    async fn stream_klines(
        &self,
        _: &Symbol,
        _: Interval,
    ) -> Result<Box<dyn KlineStream>, ExchangeError> {
        Ok(Box::new(Pushed(0)))
    }
}

/// The stream's bars, the next one's index.
struct Pushed(i64);

#[async_trait]
impl KlineStream for Pushed {
    async fn next_closed(&mut self) -> Result<Option<Candle>, ExchangeError> {
        let next = self.0;
        self.0 += 1;
        // The sessions' tasks get a turn between two bars.
        tokio::task::yield_now().await;
        Ok((next < BARS).then(|| bar(next)))
    }
}

/// The server's sessions as a publisher, and how long each bar had taken
/// once it was on their queues: from its arrival, and from its commit.
struct Timed<'a> {
    live: &'a LiveBars,
    took: Mutex<Vec<(Duration, Duration)>>,
}

impl Publisher for Timed<'_> {
    fn publish(&self, bar: &CommittedBar<'_>) -> Result<(), PublishError> {
        let handed_on = self.live.publish(bar);
        let now = Instant::now();
        let took = (
            now.saturating_duration_since(bar.arrival.ingested),
            now.saturating_duration_since(bar.arrival.committed),
        );
        self.took.lock().expect("the times").push(took);
        handed_on
    }
}

/// A session that follows the market from the next bar on, and reads until
/// it has been sent [`BARS`] bars: how many it was sent.
async fn follow(address: std::net::SocketAddr, following: tokio::sync::mpsc::Sender<()>) -> i64 {
    let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://{address}/stream"))
        .await
        .expect("a stream");
    for said in [
        r#"{"type":"hello","proto_version":1,"min_supported":1,"token":"test-token","capabilities":[]}"#,
        r#"{"type":"subscribe","exchange":"binance","category":"spot","symbol":"BTCUSDT","interval":"1m"}"#,
        // Answered once the subscribe before it was.
        r#"{"type":"ping","nonce":1}"#,
    ] {
        socket
            .send(Message::Text(said.into()))
            .await
            .expect("a frame sent");
    }
    let mut bars = 0;
    while bars < BARS {
        let message = tokio::time::timeout(Duration::from_secs(120), socket.next()).await;
        let text = match message.expect("a frame in time") {
            Some(Ok(Message::Text(text))) => text,
            other => panic!("the session ended after {bars} bars: {other:?}"),
        };
        if text.as_str().contains(r#""type":"pong""#) {
            following.send(()).await.expect("the measurement");
        }
        bars += i64::from(text.as_str().contains(r#""type":"bar_closed""#));
    }
    bars
}

/// The time at `percent` of `times`, which are sorted.
fn at(times: &[Duration], percent: usize) -> Duration {
    times[(times.len() * percent / 100).min(times.len() - 1)]
}

fn report(what: &str, mut times: Vec<Duration>) -> String {
    times.sort();
    let millis = |time: Duration| time.as_secs_f64() * 1_000.0;
    format!(
        "{what}: p50 {:.3} ms, p99 {:.3} ms, max {:.3} ms",
        millis(at(&times, 50)),
        millis(at(&times, 99)),
        millis(times[times.len() - 1])
    )
}

async fn measure<B: Backend>()
where
    B::Store: ServedStore + 'static,
{
    let fixture = B::fresh();
    let store = &fixture.store;
    // A session follows a market the store holds a bar of.
    store
        .upsert_candles(&market(), &[bar(-1)])
        .expect("the bar before");

    let served = ServerStore::new((fixture.reopen)(), StoreLimits::default());
    let history = History::new(served.clone(), HistoryLimits::default());
    let limits = JobLimits {
        concurrency: 1,
        max_span_bars: DEFAULT_MAX_SPAN_BARS,
        log: LogLimits::default(),
    };
    let jobs = Jobs::new(served.clone(), NoRuntime, limits);
    let live = LiveBars::new(served, LiveLimits::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a listener");
    let address = listener.local_addr().expect("its address");
    let pending = std::future::pending();
    tokio::spawn(serve(listener, history, jobs, live.clone(), pending));

    let (following, mut followed) = tokio::sync::mpsc::channel(SESSIONS);
    let sessions: Vec<_> = (0..SESSIONS)
        .map(|_| tokio::spawn(follow(address, following.clone())))
        .collect();
    for _ in 0..SESSIONS {
        followed.recv().await.expect("a session that follows");
    }

    let timed = Timed {
        live: &live,
        took: Mutex::default(),
    };
    let cfg = DataSyncConfig {
        market: market(),
        start_time_ms: Some(FROM),
        end_time_ms: Some(FROM + (BARS - 1) * MINUTE),
        batch_limit: 1000,
        follow: true,
        poll_interval: Duration::from_secs(5),
        max_loops: None,
        transport: SyncTransport::Stream,
    };
    let began = Instant::now();
    let engine = DataSyncEngine::new(&Pushing, store).with_publisher(&timed);
    // On a thread the sessions do not run on, as a server's ingester is.
    let runtime = tokio::runtime::Handle::current();
    let summary = tokio::task::block_in_place(|| runtime.block_on(engine.run(&cfg)));
    let elapsed = began.elapsed();
    assert_eq!(summary.expect("a sync").written, BARS as usize);

    for session in sessions {
        assert_eq!(session.await.expect("a session"), BARS, "every bar, once");
    }
    let took = timed.took.into_inner().expect("the times");
    assert_eq!(took.len(), BARS as usize, "every bar handed on once");
    let counted = live.latency();
    assert_eq!(counted.ingest_to_publish.count(), BARS as u64);
    assert_eq!(counted.commit_to_publish.count(), BARS as u64);

    let bound = |bound: Option<Duration>| match bound {
        Some(bound) => format!("{:.2} ms", bound.as_secs_f64() * 1_000.0),
        None => "more than 10 s".to_string(),
    };
    eprintln!(
        "{}: {BARS} bars to {SESSIONS} sessions in {:.1} s",
        B::NAME,
        elapsed.as_secs_f64()
    );
    let ingest = took.iter().map(|(ingest, _)| *ingest).collect();
    let commit = took.iter().map(|(_, commit)| *commit).collect();
    eprintln!("  {}", report("ingest to publish", ingest));
    eprintln!("  {}", report("commit to publish", commit));
    eprintln!(
        "  the server's histograms: ingest to publish p50 no more than {}, p99 {}; commit to \
         publish p50 no more than {}, p99 {}",
        bound(counted.ingest_to_publish.percentile(50)),
        bound(counted.ingest_to_publish.percentile(99)),
        bound(counted.commit_to_publish.percentile(50)),
        bound(counted.commit_to_publish.percentile(99)),
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement, run in release with --ignored"]
async fn a_bars_way_from_its_ingester_to_a_servers_sessions_on_each_backend() {
    measure::<Sqlite>().await;
    #[cfg(feature = "postgres")]
    {
        if crate::postgres::server_url().is_some() {
            measure::<crate::postgres::Postgres>().await;
        } else {
            eprintln!("postgres skipped: {} is unset", crate::postgres::VARIABLE);
        }
    }
}
