//! `serve run --ingest` as a process, on each backend, taking in the market
//! of the stand-in for Binance of [`streams`](crate::streams), whose candles
//! of a second close as the clock passes them. A session is held to the
//! store as each bar reaches it: the store holds the bar by then, digit for
//! digit, and each bar opens a second after the one before.
//!
//! The store's writes are then held up under the server, which goes on
//! taking bars from the exchange that it cannot commit. Killed there,
//! between the exchange's answer and the store's commit, it has sent no bar
//! the store does not hold; the server started after it takes the market up
//! where the store stands, a session that resumes is sent every bar once,
//! and the history routes serve each of them. Held up for longer than a
//! write waits, and not killed, its writes fail and change nothing: the
//! session is sent nothing of meanwhile, and every bar, once, when the
//! store takes them again.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use predicates::prelude::*;
use quantforge::protocol::segments::CandleRange;
use quantforge::protocol::stream::{Bar, ServerFrame};
use quantforge::{
    AnyStore, Candle, CandleQuery, CandleStore, ExchangeId, Interval, MarketId, Symbol,
};

use crate::harness::{TestBed, cli_cmd, on_each_backend};
use crate::history::{candles_path, fetch, read_back, text};
use crate::live::{Session, subscribe};
use crate::serve::Served;
use crate::streams::StandIn;

const SECOND_MS: i64 = 1_000;

/// How long a step may take before the test fails instead of hanging.
const PATIENCE: Duration = Duration::from_secs(30);

pub(crate) fn market() -> MarketId {
    MarketId::new(
        ExchangeId::BinanceSpot,
        Symbol::new("BTCUSDT").expect("a symbol"),
        Interval::S1,
    )
}

/// `serve run` on the bed's store, taking the stand-in's market in over
/// `transport`.
pub(crate) fn serving(bed: &TestBed, stand_in: &StandIn, transport: &str) -> Served {
    let served = Served::start_with(bed, |cmd| {
        cmd.args(["--base-url", &stand_in.url])
            .args(["--ingest", "btcusdt:1s", "--ingest-transport", transport])
            .args(["--ingest-poll-secs", "1"]);
    });
    assert_eq!(served.ingest, ["binance_spot BTCUSDT 1s"]);
    served
}

/// The open time of the newest bar the store holds of the market.
pub(crate) fn newest(store: &AnyStore) -> Option<i64> {
    store.max_open_time_ms(&market()).expect("the newest bar")
}

/// Waits until `met` answers, a short while between two looks.
pub(crate) fn until<T>(what: &str, mut met: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(found) = met() {
            return found;
        }
        assert!(Instant::now() < deadline, "no {what} in time");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The bar of a frame, as the candle the store holds of it.
fn candle(bar: &Bar) -> Candle {
    Candle {
        open_time_ms: bar.open_time_ms,
        close_time_ms: bar.close_time_ms,
        open: bar.open.get(),
        high: bar.high.get(),
        low: bar.low.get(),
        close: bar.close.get(),
        volume: bar.volume.get(),
        trades: bar.trades,
    }
}

/// A session that follows the market, and what it was sent: each bar held
/// to the store the moment it came.
struct Follower<'a> {
    session: Session,
    store: &'a AnyStore,
    bars: Vec<Candle>,
    /// How many of the bars came as they closed, and not from the store.
    live: usize,
}

impl<'a> Follower<'a> {
    /// A session of the server at `address` that follows the market from
    /// the bar that opens at `resume` on.
    fn open(address: SocketAddr, store: &'a AnyStore, resume: i64) -> Self {
        let mut session = Session::open(address);
        session.say(&subscribe(&market(), resume));
        Self {
            session,
            store,
            bars: Vec::new(),
            live: 0,
        }
    }

    /// The open time of the last bar the session was sent.
    fn last(&self) -> i64 {
        self.bars.last().expect("a bar").open_time_ms
    }

    /// Takes one frame in: a bar is held to the store there and then.
    fn take(&mut self, frame: ServerFrame) {
        match frame {
            ServerFrame::BarClosed(closed) => {
                let sent = candle(&closed.bar);
                let at = sent.open_time_ms;
                let query = CandleQuery {
                    start_time_ms: Some(at),
                    end_time_ms: Some(at),
                    limit: Some(1),
                };
                let held = self.store.load_candles(&market(), query);
                let held = held.expect("a read of the store");
                let held = held.first().unwrap_or_else(|| {
                    panic!("the session was sent the bar that opens at {at}, which the store does not hold")
                });
                assert_eq!(text(&sent), text(held), "the bar as the store holds it");
                if let Some(before) = self.bars.last() {
                    assert_eq!(
                        at,
                        before.open_time_ms + SECOND_MS,
                        "each bar once, in turn"
                    );
                }
                self.live += usize::from(closed.ingest_ms.is_some());
                self.bars.push(sent);
            }
            ServerFrame::Ping(ping) => {
                let pong = format!(r#"{{"type":"pong","nonce":{}}}"#, ping.nonce);
                self.session.say(&pong);
            }
            other => panic!("neither a bar nor a ping: {other:?}"),
        }
    }

    /// Reads on until `met` says the session has been sent enough.
    fn read_until(&mut self, what: &str, met: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !met(self) {
            assert!(Instant::now() < deadline, "no {what} in time");
            let frame = self.session.frame();
            self.take(frame);
        }
    }

    /// Reads whatever comes for as long as `quiet`, and returns once
    /// nothing has come for that long, or the connection has ended.
    fn drain(&mut self, quiet: Duration) {
        while let Some(frame) = self.session.frame_within(quiet) {
            self.take(frame);
        }
    }
}

/// The store's writes held up until this is dropped: nothing is committed
/// meanwhile, and whoever writes waits for as long as a write waits.
struct HeldWrites {
    sqlite: Option<rusqlite::Connection>,
    #[cfg(feature = "postgres")]
    postgres: Option<(
        tokio::sync::oneshot::Sender<()>,
        std::thread::JoinHandle<()>,
    )>,
}

impl HeldWrites {
    fn of(bed: &TestBed) -> Self {
        #[cfg(feature = "postgres")]
        if let Some(url) = bed.postgres_url() {
            return Self {
                sqlite: None,
                postgres: Some(table_lock(url.to_string())),
            };
        }
        let holder = rusqlite::Connection::open(bed.db_path()).expect("the store's file");
        holder
            .busy_timeout(PATIENCE)
            .expect("a wait for the writer before");
        holder
            .execute_batch("BEGIN IMMEDIATE")
            .expect("the store's write lock");
        Self {
            sqlite: Some(holder),
            #[cfg(feature = "postgres")]
            postgres: None,
        }
    }
}

impl Drop for HeldWrites {
    fn drop(&mut self) {
        if let Some(holder) = self.sqlite.take() {
            let _ = holder.execute_batch("ROLLBACK");
        }
        #[cfg(feature = "postgres")]
        if let Some((release, holding)) = self.postgres.take() {
            let _ = release.send(());
            let _ = holding.join();
        }
    }
}

/// Takes a lock on the candles of the database at `url` that lets them be
/// read and not written, on a connection of its own, and holds it until it
/// is told to let go.
#[cfg(feature = "postgres")]
fn table_lock(
    url: String,
) -> (
    tokio::sync::oneshot::Sender<()>,
    std::thread::JoinHandle<()>,
) {
    use crate::server::{block_on, client};

    let (release, released) = tokio::sync::oneshot::channel::<()>();
    let (taken, locked) = std::sync::mpsc::channel::<()>();
    let holding = std::thread::spawn(move || {
        block_on(async move {
            let holder = client(&url).await;
            holder
                .batch_execute("BEGIN; LOCK TABLE candles IN EXCLUSIVE MODE")
                .await
                .expect("the table's lock");
            taken.send(()).expect("the test waits for the lock");
            let _ = released.await;
            let _ = holder.batch_execute("ROLLBACK").await;
        });
    });
    locked.recv_timeout(PATIENCE).expect("the table's lock");
    (release, holding)
}

/// What the history routes of the server at `address` serve of the market
/// from `first_ms` through `last_ms`, each bar as text.
fn served_history(address: SocketAddr, first_ms: i64, last_ms: i64) -> Vec<String> {
    let path = candles_path(&market(), true, first_ms, last_ms);
    let fetched = fetch(address, &path, &[]);
    assert_eq!(fetched.status, 200, "{}", fetched.text());
    let range: CandleRange = fetched.json();
    read_back(address, &range)
}

fn a_server_killed_before_its_stores_commit_has_sent_no_bar_the_store_does_not_hold(bed: &TestBed) {
    let stand_in = StandIn::pushing();
    let store = bed.store();
    let mut served = serving(bed, &stand_in, "ws");
    let first = until("stored bar", || newest(&store));
    let mut follower = Follower::open(served.address, &store, first);
    follower.read_until("bars as they close", |sent| sent.live >= 2);

    // From here on the store commits nothing, and the exchange goes on
    // closing bars: the server takes them in, and cannot store them.
    let held = HeldWrites::of(bed);
    let committed = newest(&store).expect("the bars stored so far");
    until("bars the server cannot store", || {
        let after = stand_in.pushed().into_iter().filter(|at| *at > committed);
        (after.count() >= 2).then_some(())
    });
    #[cfg(feature = "postgres")]
    if let Some(url) = bed.postgres_url() {
        // Its write waits for the lock: it has the bar, and not the commit.
        crate::server::wait_for_a_lock(url);
    }
    follower.drain(Duration::from_millis(500));
    served.kill();
    // Whatever was on its way to the session when the server died.
    follower.drain(Duration::from_millis(500));
    drop(held);

    // The session was sent no bar past the last one committed, and the
    // server's write of the next left nothing behind.
    assert!(follower.last() <= committed, "a bar the store never held");
    assert_eq!(newest(&store), Some(committed));

    // A server started on the same store takes the market up after the
    // newest bar it holds: a session that resumes after the last bar it was
    // sent gets every bar since, the ones that closed meanwhile among them.
    let served = serving(bed, &stand_in, "ws");
    let mut resumed = Follower::open(served.address, &store, follower.last() + SECOND_MS);
    resumed.read_until("bars as they close again", |sent| {
        sent.live >= 2 && sent.last() > committed + 2 * SECOND_MS
    });
    let first_resumed = resumed.bars[0].open_time_ms;
    assert_eq!(first_resumed, follower.last() + SECOND_MS, "no bar lost");

    // Every bar either session was sent is one the history routes serve.
    let sent: Vec<String> = follower
        .bars
        .iter()
        .chain(&resumed.bars)
        .map(text)
        .collect();
    assert_eq!(served_history(served.address, first, resumed.last()), sent);
}

fn a_store_that_takes_no_write_is_sent_nothing_of_meanwhile_and_then_every_bar_once(bed: &TestBed) {
    let stand_in = StandIn::pushing();
    let store = bed.store();
    let served = serving(bed, &stand_in, "rest");
    let first = until("stored bar", || newest(&store));
    let mut follower = Follower::open(served.address, &store, first);
    follower.read_until("bars as they close", |sent| sent.live >= 2);

    // Held up for longer than a write waits for a lock, five seconds: the
    // server's writes fail meanwhile, each one whole, and it tries again.
    let held = HeldWrites::of(bed);
    let committed = newest(&store).expect("the bars stored so far");
    let let_go = Instant::now() + Duration::from_secs(7);
    while Instant::now() < let_go {
        follower.drain(Duration::from_millis(250));
    }
    assert!(follower.last() <= committed, "a bar the store never held");
    assert_eq!(newest(&store), Some(committed));
    drop(held);

    // The store takes writes again: the bars that closed meanwhile are
    // stored, and the session is sent each of them once, in turn.
    follower.read_until("the bars that closed meanwhile", |sent| {
        sent.last() >= committed + 8 * SECOND_MS
    });
    let sent: Vec<String> = follower.bars.iter().map(text).collect();
    assert_eq!(served_history(served.address, first, follower.last()), sent);
}

// A server that takes Spot in asks an exchange for it, so it is held to its
// store's environment as a sync is. One that takes nothing in asks no
// exchange anything, and starts on any store.
#[test]
fn serve_run_takes_spot_in_only_from_an_endpoint_of_its_stores_environment() {
    let bed = TestBed::new();
    cli_cmd(&bed, "error")
        .args(["--base-url", "http://127.0.0.1:9/"])
        .args(["store", "bind", "--environment", "testnet", "--yes"])
        .assert()
        .success();

    // No base URL is named: the exchange's own, which is production.
    cli_cmd(&bed, "error")
        .args(["serve", "run", "--listen", "127.0.0.1:0"])
        .args(["--ingest", "BTCUSDT:1m"])
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains(
            "is bound to testnet, but https://api.binance.com/ is a production endpoint; \
             refusing before any request",
        ));

    let served = Served::start(&bed);
    assert_eq!(served.ingest, Vec::<String>::new());
}

on_each_backend!(
    a_server_killed_before_its_stores_commit_has_sent_no_bar_the_store_does_not_hold,
    a_store_that_takes_no_write_is_sent_nothing_of_meanwhile_and_then_every_bar_once,
);
