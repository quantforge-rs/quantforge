//! `serve run --ingest` with `--ingest-category`: a server takes a futures
//! line in from a venue played on this machine, stores a contract's candles
//! under the line's own key, and sends each to a session that follows the
//! contract by its category, once its store has it.
//!
//! The venue here answers with the listing and the candles of a sync case
//! an independent model wrote, whatever window it is asked for: a server
//! reads from the last bar its store holds to now, which no script can
//! name. It holds its candles back until the test lets them go, so that the
//! session follows the contract before its bars are stored.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Query, State};
use axum::routing::get;
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use quantforge::protocol::stream::{BarClosed, ServerFrame};
use quantforge::protocol::{MIN_SUPPORTED, PROTO_VERSION};
use quantforge::{
    Candle, CandleQuery, CandleStore, Category, ExchangeId, Interval, MarketId, SqliteStore,
    Symbol, Venue,
};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::stand_in::Step;
use crate::sync::{Case, cases};

/// An address nothing answers at, which is no production endpoint.
const NOWHERE: &str = "http://127.0.0.1:9/";

/// How long one step may take before the test fails instead of hanging.
const PATIENCE: Duration = Duration::from_secs(30);

const MINUTE_MS: i64 = 60_000;

/// What the venue answers with: a line's listing, and a contract's candles
/// as its pages have them, held back until `open` says they may go.
struct Played {
    listing: Value,
    rows: Vec<Value>,
    open: watch::Receiver<bool>,
}

/// The first linear case that reads a window over the pages in one run.
fn case() -> Case {
    let found = cases().into_iter().find(|case| {
        case.line == "linear" && case.runs.len() == 1 && case.runs[0].config.transport == "rest"
    });
    found.expect("a linear case over the pages")
}

/// Everything the case's venue answers under a path that ends in `route`.
fn answers(case: &Case, route: &str) -> Vec<Value> {
    let steps = case.runs[0].steps.iter();
    steps
        .filter_map(|step| match step {
            Step::Rest(asked) if asked.path.ends_with(route) => Some(asked.answer.clone()),
            _ => None,
        })
        .collect()
}

/// A row's open time.
fn opens_at(row: &Value) -> i64 {
    row[0].as_i64().expect("an open time")
}

async fn answer_listing(State(played): State<Arc<Played>>) -> Json<Value> {
    Json(played.listing.clone())
}

/// The candles that open in the window asked for, oldest first, as many as
/// the request takes, once they may go.
async fn answer_klines(
    State(played): State<Arc<Played>>,
    Query(asked): Query<HashMap<String, String>>,
) -> Json<Value> {
    let mut open = played.open.clone();
    let _ = open.wait_for(|open| *open).await;
    let number = |name: &str| -> i64 {
        let value = asked.get(name).and_then(|value| value.parse().ok());
        value.unwrap_or_else(|| panic!("a request without {name}"))
    };
    let window = number("startTime")..=number("endTime");
    let limit = usize::try_from(number("limit")).expect("a limit");
    let rows = played.rows.iter();
    let rows = rows.filter(|row| window.contains(&opens_at(row)));
    Json(Value::Array(rows.take(limit).cloned().collect()))
}

/// Plays the case's venue on a loopback port, and answers its URL and what
/// lets its candles go.
async fn play(case: &Case) -> (String, watch::Sender<bool>, Vec<Value>) {
    let listing = answers(case, "/exchangeInfo").swap_remove(0);
    let mut rows: Vec<Value> = answers(case, "/klines")
        .iter()
        .flat_map(|page| page.as_array().expect("a page").clone())
        .collect();
    rows.sort_by_key(opens_at);
    rows.dedup_by_key(|row| opens_at(row));
    let (let_go, open) = watch::channel(false);
    let played = Arc::new(Played {
        listing,
        rows: rows.clone(),
        open,
    });
    let router = Router::new()
        .route("/fapi/v1/exchangeInfo", get(answer_listing))
        .route("/fapi/v1/klines", get(answer_klines))
        .with_state(played);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a listener");
    let address = listener.local_addr().expect("its address");
    tokio::spawn(async move { axum::serve(listener, router).await });
    (format!("http://{address}/"), let_go, rows)
}

/// The binary with nothing of the shell's environment, on the store in
/// `directory`.
fn quantforge(directory: &TempDir) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_quantforge"));
    command.env_clear();
    #[cfg(windows)]
    for key in ["SystemRoot", "PATH", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
        .arg("--db")
        .arg(directory.path().join("market.sqlite"))
        .args(["--log-level", "error"]);
    command
}

/// A `serve run` that takes the contract in, killed when dropped.
struct Server {
    child: Child,
    /// Where its job workers keep their scratch directories.
    _temp: TempDir,
    ingest: Vec<String>,
    address: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Starts `serve run` on the store in `directory`, taking `symbol` of the
/// linear line in from `venue`, and reads its lines up to where it listens.
fn serve(directory: &TempDir, venue: &str, symbol: &str) -> Server {
    let temp = tempfile::tempdir().expect("a directory");
    let mut command = quantforge(directory);
    for variable in ["TMPDIR", "TMP", "TEMP"] {
        command.env(variable, temp.path());
    }
    command
        .args(["--base-url", venue, "serve", "run"])
        .args(["--listen", "127.0.0.1:0"])
        .args(["--ingest", &format!("{symbol}:1m")])
        .args(["--ingest-category", "linear"])
        // One pass: the venue has no candle that closes after its last.
        .args(["--ingest-poll-secs", "3600"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let mut child = command.spawn().expect("serve run starts");
    let stdout = child.stdout.take().expect("its stdout");
    let mut server = Server {
        child,
        _temp: temp,
        ingest: Vec::new(),
        address: String::new(),
    };
    for line in BufReader::new(stdout).lines() {
        let line = line.expect("a line");
        if let Some(market) = line.strip_prefix("ingest: ") {
            server.ingest.push(market.to_string());
        }
        if let Some(address) = line.strip_prefix("listening: http://") {
            server.address = address.to_string();
            return server;
        }
    }
    panic!("serve run ended before it said where it listens");
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// The next frame of a session, within [`PATIENCE`].
async fn frame(socket: &mut Socket) -> ServerFrame {
    let next = tokio::time::timeout(PATIENCE, socket.next()).await;
    match next.expect("a frame in time").expect("an open session") {
        Ok(Message::Text(text)) => serde_json::from_str(text.as_str())
            .unwrap_or_else(|why| panic!("{}: {why}", text.as_str())),
        other => panic!("no frame: {other:?}"),
    }
}

/// The next frame of a session, which is a bar.
async fn bar(socket: &mut Socket) -> BarClosed {
    match frame(socket).await {
        ServerFrame::BarClosed(closed) => closed,
        other => panic!("no bar: {other:?}"),
    }
}

/// A bar as the venue's page has it: its times, its five numbers as text,
/// and its trades.
fn page_row(closed: &BarClosed) -> Value {
    let bar = &closed.bar;
    json!([
        bar.open_time_ms,
        bar.open.to_string(),
        bar.high.to_string(),
        bar.low.to_string(),
        bar.close.to_string(),
        bar.volume.to_string(),
        bar.close_time_ms,
        bar.trades,
    ])
}

/// What a session is to be sent of a row of the venue's page.
fn sent_of(row: &Value) -> Value {
    json!([
        row[0], row[1], row[2], row[3], row[4], row[5], row[6], row[8]
    ])
}

#[tokio::test(flavor = "multi_thread")]
async fn serve_run_takes_a_futures_line_in_and_sends_its_bars_under_its_category() {
    let case = case();
    let (venue, let_go, rows) = play(&case).await;
    let market = MarketId::new(
        ExchangeId::from_parts(Venue::Binance, Category::Linear),
        Symbol::new(&case.symbol).expect("a symbol"),
        case.interval.parse::<Interval>().expect("an interval"),
    );

    // The store is bound to the demo, and holds the bar before the venue's
    // first: the server takes the contract up after it.
    let directory = tempfile::tempdir().expect("a directory");
    let bound = quantforge(&directory)
        .args(["--base-url", NOWHERE])
        .args(["store", "bind", "--environment", "demo", "--yes"])
        .status();
    assert!(bound.expect("store bind runs").success());
    let before_ms = opens_at(&rows[0]) - MINUTE_MS;
    let price = Decimal::new(9_033_805, 2);
    let before = Candle {
        open_time_ms: before_ms,
        close_time_ms: before_ms + MINUTE_MS - 1,
        open: price,
        high: price,
        low: price,
        close: price,
        volume: Decimal::ONE,
        trades: None,
    };
    let store = SqliteStore::new(directory.path().join("market.sqlite"));
    store
        .upsert_candles(&market, std::slice::from_ref(&before))
        .expect("the bar before");

    let served = {
        let (directory, venue, symbol) = (&directory, venue.clone(), case.symbol.clone());
        tokio::task::block_in_place(|| serve(directory, &venue, &symbol))
    };
    assert_eq!(
        served.ingest,
        [format!("binance_linear {} 1m", case.symbol)]
    );

    // A session follows the contract from the stored bar on, and is sent it.
    let (mut socket, _) =
        tokio_tungstenite::connect_async(format!("ws://{}/stream", served.address))
            .await
            .expect("a stream");
    let hello = json!({
        "type": "hello", "proto_version": PROTO_VERSION.0, "min_supported": MIN_SUPPORTED.0,
        "token": "test-token", "capabilities": [],
    });
    let subscribe = json!({
        "type": "subscribe", "exchange": "binance", "category": "linear",
        "symbol": case.symbol, "interval": case.interval, "resume_from_open_ms": before_ms,
    });
    for said in [hello, subscribe] {
        let sent = socket.send(Message::Text(said.to_string().into())).await;
        sent.expect("a frame sent");
    }
    assert!(matches!(frame(&mut socket).await, ServerFrame::Welcome(_)));
    let replayed = bar(&mut socket).await;
    assert_eq!(replayed.bar.open_time_ms, before_ms);
    assert_eq!(
        replayed.ingest_ms, None,
        "a stored bar's arrival is not kept"
    );

    // The venue's candles are let go: each is stored, and then sent, with
    // its category and when the server took it in, digit for digit.
    let_go.send(true).expect("the venue");
    for row in &rows {
        let closed = bar(&mut socket).await;
        assert_eq!(
            (closed.exchange.as_str(), closed.category.as_str()),
            ("binance", "linear")
        );
        assert_eq!(page_row(&closed), sent_of(row));
        assert!(closed.ingest_ms.is_some(), "a bar as it was taken in");
        let at = closed.bar.open_time_ms;
        let query = CandleQuery {
            start_time_ms: Some(at),
            end_time_ms: Some(at),
            limit: Some(1),
        };
        let held = store.load_candles(&market, query).expect("a read");
        assert_eq!(held.len(), 1, "the bar that opens at {at} is stored");
        assert_eq!(held[0].volume.to_string(), closed.bar.volume.to_string());
    }

    // Spot's market of the same name holds none of them.
    let mut spot = market.clone();
    spot.exchange = ExchangeId::from_parts(Venue::Binance, Category::Spot);
    assert_eq!(store.max_open_time_ms(&spot).expect("a read"), None);
    let newest = store.max_open_time_ms(&market).expect("a read");
    assert_eq!(newest, rows.last().map(opens_at));
}
