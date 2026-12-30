//! A server of this crate on a loopback port, in this process, over a
//! SQLite store in a directory of its own, which a test writes as whoever
//! takes bars in does: stored alone, or stored and then published. A test
//! stops it and starts it again at its address, over the store it left.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::*;
use crate::net::client::server_url;
use crate::ports::{Arrival, CommittedBar, Publisher, SegmentStore};
use crate::server::{
    DEFAULT_MAX_SPAN_BARS, History, JobLimits, Jobs, LiveBars, LogLimits, NoRuntime, ServerStore,
    StoreLimits, serve,
};

/// A server of this crate on a loopback port, and its store, which a test
/// writes as whoever takes bars in does.
pub(super) struct Server {
    _dir: TempDir,
    pub(super) store: SqliteStore,
    limits: (LiveLimits, HistoryLimits),
    address: SocketAddr,
    pub(super) live: LiveBars,
    running: Option<(oneshot::Sender<()>, JoinHandle<()>)>,
}

impl Server {
    /// A server within the limits `serve run` has when nothing sets them.
    pub(super) async fn start() -> Self {
        Self::within(LiveLimits::default(), HistoryLimits::default()).await
    }

    pub(super) async fn within(live: LiveLimits, history: HistoryLimits) -> Self {
        let (dir, store) = store();
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
        let address = listener.local_addr().expect("its address");
        let limits = (live, history);
        let (live, running) = serving(&store, listener, limits);
        Self {
            _dir: dir,
            store,
            limits,
            address,
            live,
            running: Some(running),
        }
    }

    /// Stops the server: its sessions are told that it is going away, and
    /// nothing answers at its address. Its store stays.
    pub(super) async fn stop(&mut self) {
        let (stop, served) = self.running.take().expect("a running server");
        stop.send(()).expect("the server listens");
        self.live.stop().await;
        within("end of the server", served)
            .await
            .expect("the server's task");
    }

    /// Starts the server again at its address, over the store it left.
    pub(super) async fn start_again(&mut self) {
        assert!(self.running.is_none(), "the server is running");
        let listener = TcpListener::bind(self.address)
            .await
            .expect("the address again");
        let (live, running) = serving(&self.store, listener, self.limits);
        self.live = live;
        self.running = Some(running);
    }

    pub(super) fn url(&self) -> url::Url {
        server_url(&format!("http://{}", self.address)).expect("a URL")
    }

    /// A source of the tests' line at this server.
    pub(super) async fn source(&self) -> RemoteMarketDataSource {
        let client = RemoteClient::connect(self.url(), None)
            .await
            .expect("connected");
        RemoteMarketDataSource::new(client, EXCHANGE)
    }

    /// Stores the bars of `minutes`, and tells no session: as a sync beside
    /// the server stores them.
    pub(super) fn hold(&self, minutes: impl IntoIterator<Item = i64>) {
        self.store
            .upsert_candles(&market(), &bars(minutes))
            .expect("stored bars");
    }

    /// Stores the bar of each of `minutes` and then publishes it, as the
    /// server's own ingester does.
    pub(super) fn close(&self, minutes: impl IntoIterator<Item = i64>) {
        let market = market();
        for candle in bars(minutes) {
            self.store
                .upsert_candles(&market, std::slice::from_ref(&candle))
                .expect("a stored bar");
            let now = Instant::now();
            let arrival = Arrival {
                ingest_ms: candle.close_time_ms + 250,
                ingested: now,
                committed: now,
            };
            self.live
                .publish(&CommittedBar {
                    market: &market,
                    candle: &candle,
                    arrival,
                })
                .expect("a published bar");
        }
    }

    /// Packs the market's closed windows into segments.
    pub(super) fn pack(&self) -> usize {
        self.store
            .refresh_segments(&market())
            .expect("packed segments")
            .built
    }

    /// What the server's store holds of the market, oldest first.
    pub(super) fn held(&self) -> Vec<Candle> {
        held(&self.store, &market())
    }
}

/// Serves `store` on `listener` within `limits` until told to stop.
fn serving(
    store: &SqliteStore,
    listener: TcpListener,
    (live, history): (LiveLimits, HistoryLimits),
) -> (LiveBars, (oneshot::Sender<()>, JoinHandle<()>)) {
    let served = ServerStore::new(store.within(Duration::from_secs(2)), StoreLimits::default());
    let history = History::new(served.clone(), history);
    let jobs = Jobs::new(
        served.clone(),
        NoRuntime,
        JobLimits {
            concurrency: 1,
            max_span_bars: DEFAULT_MAX_SPAN_BARS,
            log: LogLimits::default(),
        },
    );
    let live = LiveBars::new(served, live);
    let (stop, stopped) = oneshot::channel::<()>();
    let serving = serve(listener, history, jobs, live.clone(), async move {
        let _ = stopped.await;
    });
    let served = tokio::spawn(async move { serving.await.expect("the server") });
    (live, (stop, served))
}
