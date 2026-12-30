//! `data sync --transport ws` against a stand-in for Binance on a loopback
//! port, which serves its klines pages and its kline stream on the same
//! port, as a testnet or a proxy's base URL does, with candles of a second
//! that close as the clock passes them. Each one is pushed once closed,
//! after an update while it forms, and the pages show the one forming with
//! other numbers than it closes with, so that a candle stored before it
//! closed would not pass for the final one.
//!
//! The network is lost under a sync that follows the stream: the connection
//! breaks off, the pages answer `503` for a while, and the next upgrade is
//! refused; then the connection is cut, as Binance cuts one every day, and
//! ended after a `serverShutdown` event. The sync waits each out, fills
//! what closed meanwhile from the pages, and stores every candle of its
//! window once, the same rows to the digit that a sync over the pages
//! stores.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use http_body_util::Full;
use hyper::body::Bytes;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use quantforge::{
    Candle, CandleQuery, CandleStore, ExchangeId, Interval, MarketId, Symbol, ms_to_rfc3339,
    now_utc_ms,
};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{
    Callback, ErrorResponse, Request as Upgrade, Response as Accepted,
};
use tokio_tungstenite::{WebSocketStream, accept_hdr_async};

use crate::harness::{CliOutput, TestBed, cli_cmd};

const SECOND_MS: i64 = 1_000;
/// How long after its close the stand-in pushes a candle.
const PUSHED_AFTER_MS: i64 = 150;
/// How long the pages answer `503` once the first connection breaks off.
const PAGES_DOWN: Duration = Duration::from_millis(2_500);

/// What one connection does, in turn: the ones after the last scripted
/// push until the sync goes away.
#[derive(Clone, Copy, Debug)]
enum Connection {
    /// Its upgrade is refused with this status.
    Refused(u16),
    /// It pushes this many closed candles, then ends this way.
    Pushes(usize, End),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    /// The socket is dropped without a close: the network is gone.
    Breaks,
    /// A close frame, as Binance sends at the 24-hour mark.
    Closes,
    /// A `serverShutdown` event, after which the sync closes it.
    ShutsDown,
}

#[derive(Debug, Default)]
struct State {
    connections: VecDeque<Connection>,
    /// Until when the pages answer `503`.
    pages_down_until: Option<Instant>,
    /// The upgrades asked for: the path and query, and whether accepted.
    upgrades: Vec<(String, bool)>,
    /// The statuses the pages were answered with.
    pages: Vec<u16>,
    /// The open times of the closed candles pushed, in turn.
    pushed: Vec<i64>,
}

type Shared = Arc<Mutex<State>>;

/// The numbers of the candle that opens at `open_ms`, as Binance writes
/// them, or of the one forming then, which closes with others.
fn numbers(open_ms: i64, closed: bool) -> [String; 5] {
    let index = open_ms / SECOND_MS % 10_000;
    let price = |cents: i64| format!("{:.8}", Decimal::new(100_000 + index * 10 + cents, 3));
    let volume = if closed { 1_234 + index } else { 7 };
    [
        price(0),
        price(9),
        price(-4),
        price(if closed { 5 } else { 2 }),
        format!("{:.8}", Decimal::new(volume, 5)),
    ]
}

/// A klines page's row for the candle that opens at `open_ms`.
fn row(open_ms: i64, closed: bool) -> Value {
    let [open, high, low, close, volume] = numbers(open_ms, closed);
    json!([
        open_ms,
        open,
        high,
        low,
        close,
        volume,
        open_ms + SECOND_MS - 1,
        "1.00000000",
        if closed { 17 } else { 3 },
        "0.50000000",
        "0.25000000",
        "0"
    ])
}

/// The combined stream's frame of the candle that opens at `open_ms`.
fn frame(open_ms: i64, closed: bool) -> String {
    let [open, high, low, close, volume] = numbers(open_ms, closed);
    json!({
        "stream": "btcusdt@kline_1s",
        "data": {
            "e": "kline",
            "E": now_utc_ms(),
            "s": "BTCUSDT",
            "k": {
                "t": open_ms, "T": open_ms + SECOND_MS - 1, "s": "BTCUSDT", "i": "1s",
                "f": 1, "L": 2, "o": open, "c": close, "h": high, "l": low, "v": volume,
                "n": if closed { 17 } else { 3 }, "x": closed, "q": "1.00000000",
                "V": "0.50000000", "Q": "0.25000000", "B": "0"
            }
        }
    })
    .to_string()
}

/// The klines page `query` asks for: the candles that open in its window,
/// the one forming among them, as Binance answers.
fn page(query: &str) -> Value {
    let param = |name: &str| {
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix(&format!("{name}=")))
            .and_then(|value| value.parse::<i64>().ok())
    };
    let forming_ms = now_utc_ms() / SECOND_MS * SECOND_MS;
    let start = param("startTime").expect("a start");
    let end = param("endTime").expect("an end").min(forming_ms);
    let limit = param("limit").expect("a limit");
    let first = (start + SECOND_MS - 1) / SECOND_MS * SECOND_MS;
    let rows: Vec<Value> = (0..limit)
        .map(|index| first + index * SECOND_MS)
        .take_while(|open_ms| *open_ms <= end)
        .map(|open_ms| row(open_ms, open_ms < forming_ms))
        .collect();
    Value::Array(rows)
}

async fn serve_pages(tcp: TcpStream, state: Shared) {
    let service = service_fn(move |request: Request<hyper::body::Incoming>| {
        let state = state.clone();
        async move {
            let (status, body) = if request.uri().path() != "/api/v3/klines" {
                (404, "{}".to_string())
            } else {
                let mut state = state.lock().expect("the state");
                let down = state
                    .pages_down_until
                    .is_some_and(|until| Instant::now() < until);
                if down {
                    state.pages.push(503);
                    (503, "<html>busy</html>".to_string())
                } else {
                    state.pages.push(200);
                    (200, page(request.uri().query().unwrap_or("")).to_string())
                }
            };
            Response::builder()
                .status(status)
                .body(Full::new(Bytes::from(body)))
        }
    });
    let _ = hyper::server::conn::http1::Builder::new()
        .serve_connection(TokioIo::new(tcp), service)
        .await;
}

/// The stand-in's answer to an upgrade, which it records.
struct Answer {
    state: Shared,
    refusal: Option<u16>,
}

impl Callback for Answer {
    fn on_request(self, request: &Upgrade, response: Accepted) -> Result<Accepted, ErrorResponse> {
        let asked = request.uri().to_string();
        let mut state = self.state.lock().expect("the state");
        state.upgrades.push((asked, self.refusal.is_none()));
        let Some(status) = self.refusal else {
            return Ok(response);
        };
        let mut refusal = ErrorResponse::new(Some("busy".to_string()));
        *refusal.status_mut() = hyper::StatusCode::from_u16(status).expect("a status");
        Err(refusal)
    }
}

/// Sleeps until the clock reads `at_ms`.
async fn until(at_ms: i64) {
    let wait = u64::try_from(at_ms - now_utc_ms()).unwrap_or(0);
    tokio::time::sleep(Duration::from_millis(wait)).await;
}

async fn serve_stream(tcp: TcpStream, state: Shared) {
    let connection = state
        .lock()
        .expect("the state")
        .connections
        .pop_front()
        .unwrap_or(Connection::Pushes(usize::MAX, End::Closes));
    let refusal = match connection {
        Connection::Refused(status) => Some(status),
        Connection::Pushes(..) => None,
    };
    let answer = Answer {
        state: state.clone(),
        refusal,
    };
    let Ok(mut socket) = accept_hdr_async(tcp, answer).await else {
        return;
    };
    let Connection::Pushes(pushes, end) = connection else {
        return;
    };
    // From the candle forming as it opened: its update, then its push.
    let mut open_ms = now_utc_ms() / SECOND_MS * SECOND_MS;
    for _ in 0..pushes {
        if !push(&mut socket, open_ms).await {
            return;
        }
        state.lock().expect("the state").pushed.push(open_ms);
        open_ms += SECOND_MS;
    }
    match end {
        End::Breaks => {
            let mut state = state.lock().expect("the state");
            state.pages_down_until = Some(Instant::now() + PAGES_DOWN);
            drop(socket);
        }
        End::Closes => {
            let _ = socket.close(None).await;
            let _ = tokio::time::timeout(Duration::from_secs(5), socket.next()).await;
        }
        End::ShutsDown => {
            let shutdown = json!({
                "stream": "!serverShutdown",
                "data": {"e": "serverShutdown", "E": now_utc_ms(), "T": now_utc_ms() + 60_000}
            });
            let _ = socket.send(Message::text(shutdown.to_string())).await;
            // The sync closes the connection it was told is ending.
            let _ = tokio::time::timeout(Duration::from_secs(5), async {
                while let Some(Ok(message)) = socket.next().await {
                    if matches!(message, Message::Close(_)) {
                        break;
                    }
                }
            })
            .await;
        }
    }
}

/// Pushes the candle that opens at `open_ms`: an update while it forms,
/// with a ping, then the candle once closed. Reads what the sync sends
/// meanwhile, and says whether the sync is still there.
async fn push(socket: &mut WebSocketStream<TcpStream>, open_ms: i64) -> bool {
    for (at_ms, closed) in [
        (open_ms + SECOND_MS / 2, false),
        (open_ms + SECOND_MS + PUSHED_AFTER_MS, true),
    ] {
        let due = until(at_ms);
        tokio::pin!(due);
        loop {
            tokio::select! {
                incoming = socket.next() => match incoming {
                    Some(Ok(_)) => {}
                    _ => return false,
                },
                () = &mut due => break,
            }
        }
        if !closed
            && socket
                .send(Message::Ping(b"keep".to_vec().into()))
                .await
                .is_err()
        {
            return false;
        }
        if socket
            .send(Message::text(frame(open_ms, closed)))
            .await
            .is_err()
        {
            return false;
        }
    }
    true
}

/// A stand-in for Binance on a loopback port, serving its connections in
/// turn as `connections` says. It stops when dropped. `precedence` syncs
/// from it too, and `ingest` has a server take its market in.
pub(crate) struct StandIn {
    pub(crate) url: String,
    state: Shared,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl StandIn {
    fn start(connections: Vec<Connection>) -> Self {
        let state: Shared = Arc::new(Mutex::new(State {
            connections: connections.into(),
            ..State::default()
        }));
        let serving = state.clone();
        let (shutdown, mut stop) = tokio::sync::oneshot::channel::<()>();
        let (bound, address) = std::sync::mpsc::channel();
        let join = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime");
            runtime.block_on(async move {
                let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
                bound
                    .send(listener.local_addr().expect("an address"))
                    .expect("the address sent");
                loop {
                    let tcp = tokio::select! {
                        _ = &mut stop => break,
                        accepted = listener.accept() => match accepted {
                            Ok((tcp, _)) => tcp,
                            Err(_) => break,
                        },
                    };
                    tokio::spawn(route(tcp, serving.clone()));
                }
            });
        });
        let address = address.recv().expect("the stand-in's address");
        Self {
            url: format!("http://{address}/"),
            state,
            shutdown: Some(shutdown),
            join: Some(join),
        }
    }

    /// A stand-in whose every connection pushes each candle as it closes,
    /// until the sync goes away.
    pub(crate) fn pushing() -> Self {
        Self::start(Vec::new())
    }

    /// The upgrades asked of it: the path and query, and whether accepted.
    pub(crate) fn upgrades(&self) -> Vec<(String, bool)> {
        self.state.lock().expect("the state").upgrades.clone()
    }

    /// The statuses its pages were answered with, in turn.
    pub(crate) fn pages(&self) -> Vec<u16> {
        self.state.lock().expect("the state").pages.clone()
    }

    /// The open times of the closed candles it has pushed, in turn.
    pub(crate) fn pushed(&self) -> Vec<i64> {
        self.state.lock().expect("the state").pushed.clone()
    }
}

impl Drop for StandIn {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// Serves a connection the stream's upgrade or the pages, by the path its
/// first request asks for.
async fn route(tcp: TcpStream, state: Shared) {
    let mut head = [0_u8; 11];
    let started = Instant::now();
    loop {
        match tcp.peek(&mut head).await {
            Ok(read) if read == head.len() => break,
            Ok(0) | Err(_) => return,
            Ok(_) if started.elapsed() > Duration::from_secs(5) => return,
            Ok(_) => tokio::time::sleep(Duration::from_millis(5)).await,
        }
    }
    if &head == b"GET /stream" {
        serve_stream(tcp, state).await;
    } else {
        serve_pages(tcp, state).await;
    }
}

fn market() -> MarketId {
    MarketId::new(
        ExchangeId::BinanceSpot,
        Symbol::new("BTCUSDT").expect("a symbol"),
        Interval::S1,
    )
}

/// What `data sync` of the seconds `start_ms..=end_ms` from `stand_in`
/// into `bed`, with `extra` arguments, prints.
fn sync(
    bed: &TestBed,
    stand_in: &StandIn,
    (start_ms, end_ms): (i64, i64),
    extra: &[&str],
) -> CliOutput {
    let output = cli_cmd(bed, "error")
        .args(["data", "sync", "--symbol", "BTCUSDT", "--interval", "1s"])
        .args([
            "--start",
            &ms_to_rfc3339(start_ms),
            "--end",
            &ms_to_rfc3339(end_ms),
        ])
        .args(["--base-url", &stand_in.url])
        .args(extra)
        .timeout(Duration::from_secs(120))
        .assert()
        .success();
    CliOutput::parse(&output.get_output().stdout)
}

fn stored(bed: &TestBed) -> Vec<Candle> {
    bed.store()
        .load_candles(&market(), CandleQuery::default())
        .expect("the candles")
}

/// The decimals of `candles` as their text, to the digit.
fn texts(candles: &[Candle]) -> Vec<String> {
    candles
        .iter()
        .map(|candle| {
            format!(
                "{} {} {} {} {} {} {} {:?}",
                candle.open_time_ms,
                candle.close_time_ms,
                candle.open,
                candle.high,
                candle.low,
                candle.close,
                candle.volume,
                candle.trades
            )
        })
        .collect()
}

#[test]
fn a_stream_sync_waits_out_a_lost_network_a_daily_cut_and_a_shutdown_and_stores_each_candle_once() {
    let stand_in = StandIn::start(vec![
        Connection::Pushes(3, End::Breaks),
        Connection::Refused(503),
        Connection::Pushes(3, End::Closes),
        Connection::Pushes(2, End::ShutsDown),
    ]);
    let now_ms = now_utc_ms() / SECOND_MS * SECOND_MS;
    let window = (now_ms - 20 * SECOND_MS, now_ms + 24 * SECOND_MS);
    let bed = TestBed::new();
    let followed = sync(&bed, &stand_in, window, &["--follow", "--transport", "ws"]);
    let seconds = usize::try_from((window.1 - window.0) / SECOND_MS + 1).expect("a count");
    assert_eq!(followed.get("written"), Some(seconds.to_string().as_str()));
    assert_eq!(
        followed.get("last_open_time"),
        Some(ms_to_rfc3339(window.1).as_str())
    );

    let candles = stored(&bed);
    assert_eq!(candles.len(), seconds);
    for (candle, open_ms) in candles.iter().zip((window.0..).step_by(1_000)) {
        assert_eq!(candle.open_time_ms, open_ms);
        let [.., close, volume] = numbers(open_ms, true);
        assert_eq!(candle.close.to_string(), close, "{open_ms}");
        assert_eq!(candle.volume.to_string(), volume, "{open_ms}");
    }

    // The connections in turn: the one that broke off, the refusal, the cut
    // and the shutdown, and the one the window closed on.
    let upgrades = stand_in.upgrades();
    let asked: Vec<bool> = upgrades.iter().map(|(_, accepted)| *accepted).collect();
    assert_eq!(asked, [true, false, true, true, true], "{upgrades:?}");
    for (path, _) in &upgrades {
        assert_eq!(path, "/stream?streams=btcusdt@kline_1s");
    }
    assert!(stand_in.pages().contains(&503), "{:?}", stand_in.pages());

    // A sync of the same window over the pages stores the same rows, once
    // its last candle has settled for them, a second after its close.
    let settled_ms = window.1 + 2 * SECOND_MS + 100;
    let wait = u64::try_from(settled_ms - now_utc_ms()).unwrap_or(0);
    std::thread::sleep(Duration::from_millis(wait));
    let paged = TestBed::new();
    let read = sync(&paged, &stand_in, window, &[]);
    assert_eq!(read.get("written"), Some(seconds.to_string().as_str()));
    assert_eq!(texts(&stored(&paged)), texts(&candles));
}

#[test]
fn a_stream_sync_that_ends_with_its_first_pass_reads_the_pages_alone() {
    let stand_in = StandIn::pushing();
    let now_ms = now_utc_ms() / SECOND_MS * SECOND_MS;
    let window = (now_ms - 20 * SECOND_MS, now_ms - 5 * SECOND_MS);
    let bed = TestBed::new();
    let synced = sync(&bed, &stand_in, window, &["--transport", "ws"]);
    assert_eq!(synced.get("iterations"), Some("1"));
    assert_eq!(synced.get("written"), Some("16"));
    assert!(stand_in.upgrades().is_empty());
}
