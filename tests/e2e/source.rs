//! A sync on another instance's bars, through `RemoteMarketDataSource`:
//! `serve run --ingest` as a process, on each backend, taking in the market
//! of the stand-in for Binance of [`streams`](crate::streams), whose candles
//! of a second close as the clock passes them, and a sync in this process
//! that follows the server's stream into a SQLite store of its own, as an
//! instance that takes nothing in from an exchange would.
//!
//! The server is killed while the sync follows it, stays away for three
//! bars and more, and is started again on its store. The sync waits, reads
//! what closed meanwhile from the server's history, and follows the new
//! server's stream: its store then holds every bar the server's does, digit
//! for digit, each second once and none left out.
//!
//! The sync is given one address for as long as it runs, as an operator
//! gives one: a door on a loopback port that leads to whichever server is
//! up, so that a server started again need not win back the port of the one
//! before it.

use std::io;
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use quantforge::net::client::{RemoteClient, server_url};
use quantforge::net::source::RemoteMarketDataSource;
use quantforge::{
    Candle, CandleQuery, CandleStore, DataSyncConfig, DataSyncEngine, DataSyncSummary, Interrupts,
    SqliteStore, SyncTransport, validate_candles,
};

use crate::harness::{TestBed, on_each_backend};
use crate::history::text;
use crate::ingest::{market, newest, serving, until};
use crate::streams::StandIn;

const SECOND_MS: i64 = 1_000;

/// A loopback address that stays while the server behind it comes and goes:
/// a connection made to it is passed to the server it leads to, and closed
/// where it leads nowhere or the server has gone. [`data_source`] gives a
/// bot one too.
///
/// [`data_source`]: crate::data_source
pub(crate) struct Door {
    pub(crate) address: SocketAddr,
    behind: Arc<Mutex<Option<SocketAddr>>>,
    shut: Arc<AtomicBool>,
    accepting: Option<JoinHandle<()>>,
}

impl Door {
    pub(crate) fn open() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        let address = listener.local_addr().expect("an address");
        let behind: Arc<Mutex<Option<SocketAddr>>> = Arc::default();
        let shut = Arc::new(AtomicBool::new(false));
        let (leads, closing) = (behind.clone(), shut.clone());
        let accepting = thread::spawn(move || {
            for inbound in listener.incoming() {
                if closing.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(inbound) = inbound else { continue };
                let server = *leads.lock().expect("where the door leads");
                // Dropped where it leads nowhere: the caller reads an end.
                if let Some(server) = server {
                    thread::spawn(move || pass(inbound, server));
                }
            }
        });
        Self {
            address,
            behind,
            shut,
            accepting: Some(accepting),
        }
    }

    /// Leads to `server` from now on, or nowhere.
    pub(crate) fn leads_to(&self, server: Option<SocketAddr>) {
        *self.behind.lock().expect("where the door leads") = server;
    }
}

impl Drop for Door {
    fn drop(&mut self) {
        self.shut.store(true, Ordering::SeqCst);
        // Wakes the thread that waits for a connection.
        let _ = TcpStream::connect(self.address);
        if let Some(accepting) = self.accepting.take() {
            let _ = accepting.join();
        }
    }
}

/// Passes what `inbound` sends to `server` and what `server` answers back,
/// until either side ends: then both do.
fn pass(inbound: TcpStream, server: SocketAddr) {
    let Ok(outbound) = TcpStream::connect(server) else {
        return;
    };
    let _ = inbound.set_nodelay(true);
    let _ = outbound.set_nodelay(true);
    let (Ok(mut from_client), Ok(mut to_client)) = (inbound.try_clone(), outbound.try_clone())
    else {
        return;
    };
    let (mut to_server, mut from_server) = (outbound, inbound);
    let answers = thread::spawn(move || {
        let _ = io::copy(&mut to_client, &mut from_server);
        let _ = to_client.shutdown(Shutdown::Both);
        let _ = from_server.shutdown(Shutdown::Both);
    });
    let _ = io::copy(&mut from_client, &mut to_server);
    let _ = from_client.shutdown(Shutdown::Both);
    let _ = to_server.shutdown(Shutdown::Both);
    let _ = answers.join();
}

/// A sync of the market that follows the stream of the server at an
/// address, on a thread of its own, into a SQLite store of its own.
struct Following {
    _dir: tempfile::TempDir,
    store: SqliteStore,
    interrupts: Interrupts,
    sync: Option<JoinHandle<DataSyncSummary>>,
}

impl Following {
    /// Starts the sync at the server at `address`, from the bar that opens
    /// at `first_ms` on.
    fn start(address: SocketAddr, first_ms: i64) -> Self {
        let dir = tempfile::tempdir().expect("a directory");
        let path = dir.path().join("client.sqlite");
        let store = SqliteStore::new(&path);
        CandleStore::init(&store).expect("the sync's store");
        let interrupts = Interrupts::new();
        let asked = interrupts.clone();
        let sync = thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime");
            runtime.block_on(async move {
                let url = server_url(&format!("http://{address}")).expect("a URL");
                let client = RemoteClient::connect(url, None)
                    .await
                    .expect("a server to connect to");
                let source = RemoteMarketDataSource::new(client, market().exchange);
                let store = SqliteStore::new(path);
                let cfg = DataSyncConfig {
                    market: market(),
                    start_time_ms: Some(first_ms),
                    end_time_ms: None,
                    batch_limit: 1_000,
                    follow: true,
                    poll_interval: Duration::from_secs(3_600),
                    max_loops: None,
                    transport: SyncTransport::Stream,
                };
                DataSyncEngine::new(&source, &store)
                    .with_interrupts(&asked)
                    .run(&cfg)
                    .await
                    .expect("a sync that goes on through its server's outage")
            })
        });
        Self {
            _dir: dir,
            store,
            interrupts,
            sync: Some(sync),
        }
    }

    /// The open time of the newest bar the sync has stored.
    fn newest(&self) -> Option<i64> {
        self.store
            .max_open_time_ms(&market())
            .expect("the newest bar")
    }

    /// Waits until the sync has stored the bar that opens at `open_ms`.
    fn has(&self, what: &str, open_ms: i64) {
        until(what, || {
            assert!(
                self.sync.as_ref().is_some_and(|sync| !sync.is_finished()),
                "the sync ended"
            );
            self.newest().filter(|newest| *newest >= open_ms)
        });
    }

    /// Stops the sync, and returns what it says it did and what it stored.
    fn stop(mut self) -> (DataSyncSummary, Vec<Candle>) {
        self.interrupts.interrupt();
        let summary = self
            .sync
            .take()
            .expect("a running sync")
            .join()
            .expect("the sync's thread");
        let stored = self
            .store
            .load_candles(&market(), CandleQuery::default())
            .expect("the sync's bars");
        (summary, stored)
    }
}

fn a_sync_on_a_killed_servers_bars_holds_every_bar_once_when_the_server_is_back(bed: &TestBed) {
    let stand_in = StandIn::pushing();
    let server_store = bed.store();
    let door = Door::open();
    let mut served = serving(bed, &stand_in, "ws");
    door.leads_to(Some(served.address));
    let first = until("stored bar", || newest(&server_store));

    let following = Following::start(door.address, first);
    following.has("bars as they close", first + 3 * SECOND_MS);

    // Killed mid-stream, and away while three bars and more close.
    served.kill();
    door.leads_to(None);
    let left_at = newest(&server_store).expect("the bars the server stored");
    thread::sleep(Duration::from_millis(3_500));
    assert!(
        following.newest() <= Some(left_at),
        "no bar comes from a server that is gone"
    );

    // Started again on its store, it takes the market up after the newest
    // bar it holds; the sync finds it at the address it was given.
    let served = serving(bed, &stand_in, "ws");
    door.leads_to(Some(served.address));
    let caught_up = until("bars of the outage in the server's store", || {
        newest(&server_store).filter(|newest| *newest >= left_at + 3 * SECOND_MS)
    });
    following.has("bars closed after the outage", caught_up + 3 * SECOND_MS);

    let (summary, stored) = following.stop();
    let last = stored.last().expect("a bar").open_time_ms;
    assert!(last >= left_at + 6 * SECOND_MS, "{last} after {left_at}");

    // Every second from the first to the last, once: no bar of the outage
    // is left out, and none came twice.
    let opens: Vec<i64> = stored.iter().map(|candle| candle.open_time_ms).collect();
    let seconds: Vec<i64> = (0..)
        .map(|index| first + index * SECOND_MS)
        .take_while(|open_ms| *open_ms <= last)
        .collect();
    assert_eq!(opens, seconds);
    let report = validate_candles(&market(), &stored);
    assert!(report.is_ok(), "{:?}", report.issues);
    assert_eq!(summary.written, stored.len(), "each bar is written once");

    // And each is the bar the server's store holds, digit for digit.
    let range = CandleQuery {
        start_time_ms: Some(first),
        end_time_ms: Some(last),
        limit: None,
    };
    let served_bars = server_store
        .load_candles(&market(), range)
        .expect("the server's bars");
    assert_eq!(
        stored.iter().map(text).collect::<Vec<_>>(),
        served_bars.iter().map(text).collect::<Vec<_>>()
    );
    drop(served);
}

on_each_backend!(a_sync_on_a_killed_servers_bars_holds_every_bar_once_when_the_server_is_back);
