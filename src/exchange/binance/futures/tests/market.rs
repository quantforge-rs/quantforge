//! A line's candles held to the cases an independent model wrote
//! (`spikes/futures-contract/market_data_cases.py`): for each call, the
//! requests it must send, in order and without a key, with each query as it
//! is encoded; the answer Binance gives each; the connection it must open
//! on its line's route and the frames Binance pushes on it; and what the
//! call must come to, each decimal as its text. A case's REST host and its
//! stream host are each a server of this machine, and its line reads its
//! listing by the clock the cases were written for.

use std::collections::VecDeque;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::time::timeout;
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{
    Callback, ErrorResponse, Request, Response,
};
use url::Url;

use super::super::client::lines;
use super::super::endpoints::endpoints;
use super::super::klines::{MAX_PER_REQUEST, PAGES_SETTLE_MS};
use super::super::products::Line;
use super::super::stream::{AHEAD_MS, LIMITS};
use super::cases::environment;
use super::{LINES, line_of};
use crate::exchange::futures::tests::{Answer, StandIn, Taken};
use crate::exchange::futures::{ByLine, FuturesEndpoints};
use crate::exchange::{FuturesMarketData, Lane};
use crate::model::{Candle, Interval, KlineRequest, Symbol, TimestampMs};
use crate::ports::{Clock, ExchangeError, KlinePages, MarketDataConnector};

/// The fixture `market_data_cases.py` writes.
const CASES: &str =
    include_str!("../../../../../tests/fixtures/binance_futures_market_data_cases.json");

/// Long enough for anything on this machine to happen.
const BOUND: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
pub(super) struct Fixture {
    format: u32,
    now_ms: TimestampMs,
    pub(super) paths: std::collections::HashMap<String, Paths>,
    pub(super) klines: Klines,
    streams: Streams,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
pub(super) struct Paths {
    pub(super) klines: String,
    pub(super) time: String,
    pub(super) instruments: String,
}

#[derive(Deserialize)]
pub(super) struct Klines {
    pub(super) weights: Vec<(u16, u16, u32)>,
    pub(super) max_limit: u16,
    pub(super) window_days: std::collections::HashMap<String, Option<i64>>,
    pub(super) settle_ms: u32,
    pub(super) intervals: std::collections::BTreeMap<String, bool>,
}

#[derive(Deserialize)]
struct Streams {
    symbol_type: std::collections::HashMap<String, u8>,
    silence_seconds: u64,
    ahead_ms: i64,
    routes: std::collections::HashMap<String, String>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    environment: String,
    line: String,
    call: String,
    /// The requests a call sends, which a sync's runs hold instead.
    #[serde(default)]
    venue: VecDeque<Asked>,
    symbol: Option<String>,
    interval: Option<String>,
    request: Option<Window>,
    window: Option<Window>,
    connection: Option<Connection>,
    expected: Value,
}

/// One request a case's venue is to be sent, and what it answers.
#[derive(Clone, Deserialize)]
struct Asked {
    method: String,
    path: String,
    query: String,
    status: u16,
    answer: Value,
}

#[derive(Deserialize)]
struct Window {
    symbol: String,
    interval: String,
    start_ms: Option<TimestampMs>,
    end_ms: Option<TimestampMs>,
    limit: Option<u16>,
    page: Option<u16>,
}

#[derive(Clone, Deserialize)]
struct Connection {
    asked: String,
    frames: Vec<String>,
    then: String,
}

pub(super) fn fixture() -> Fixture {
    let fixture: Fixture = serde_json::from_str(CASES).expect("the cases");
    assert_eq!(fixture.format, 1, "a format this test reads");
    fixture
}

/// What a case's venue is still to be sent, and what it was sent that the
/// case does not have.
#[derive(Default)]
struct Script {
    left: Mutex<VecDeque<Asked>>,
    wrong: Mutex<Vec<String>>,
}

impl Script {
    fn answer(&self, taken: &Taken) -> Answer {
        let mut wrong = self.wrong.lock().expect("the mismatches");
        let Some(next) = self.left.lock().expect("the script").pop_front() else {
            wrong.push(format!("an unexpected {} {}", taken.method, taken.path));
            return (500, Vec::new(), json!({}));
        };
        let sent = (
            taken.method.as_str(),
            taken.path.as_str(),
            taken.query.as_str(),
        );
        let expected = (
            next.method.as_str(),
            next.path.as_str(),
            next.query.as_str(),
        );
        if sent != expected {
            wrong.push(format!("{sent:?} was sent where {expected:?} was due"));
        }
        if !taken.api_key.is_empty() {
            wrong.push(format!("{} was sent with a key", taken.path));
        }
        (next.status, Vec::new(), next.answer)
    }
}

/// A clock that reads the time the cases were written for.
struct Fixed(TimestampMs);

impl Clock for Fixed {
    fn now_ms(&self) -> TimestampMs {
        self.0
    }
}

/// The stand-in's answer to an upgrade: its acceptance, with the path and
/// query asked for kept.
struct Upgrade(Arc<Mutex<Option<String>>>);

impl Callback for Upgrade {
    fn on_request(self, request: &Request, response: Response) -> Result<Response, ErrorResponse> {
        *self.0.lock().expect("the record") = Some(request.uri().to_string());
        Ok(response)
    }
}

/// A stand-in for a line's stream host that takes one connection, plays
/// `connection` on it, and keeps the path and query it was asked for.
async fn streaming(connection: Option<Connection>) -> (Url, Arc<Mutex<Option<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
    let port = listener.local_addr().expect("an address").port();
    let asked = Arc::new(Mutex::new(None));
    let record = asked.clone();
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.expect("a connection");
        let Ok(mut socket) = accept_hdr_async(tcp, Upgrade(record)).await else {
            return;
        };
        let Some(connection) = connection else {
            return;
        };
        for frame in connection.frames {
            if socket.send(Message::text(frame)).await.is_err() {
                return;
            }
        }
        if connection.then == "closes" {
            let _ = socket.close(None).await;
            // Until the client has answered the close, or gone.
            while let Ok(Some(Ok(_))) = timeout(BOUND, socket.next()).await {}
        }
        // Dropped here: a connection that `drops` goes without a close.
    });
    let url = Url::parse(&format!("ws://127.0.0.1:{port}/")).expect("a url");
    (url, asked)
}

/// The case's line, its REST API at `rest` and its market streams at
/// `stream`, on the path the line's route is documented at.
fn market(case: &Case, rest: &StandIn, stream: &Url, now_ms: TimestampMs) -> FuturesMarketData {
    let environment = environment(&case.environment);
    let documented = endpoints(environment).expect("the endpoints");
    let at = |documented: &FuturesEndpoints| {
        let mut market_stream = stream.clone();
        market_stream.set_path(documented.market_stream.path());
        FuturesEndpoints {
            rest: rest.url.clone(),
            market_stream,
            ..documented.played_by(&rest.url)
        }
    };
    let played = lines(
        environment,
        ByLine {
            linear: at(&documented.linear),
            inverse: at(&documented.inverse),
        },
    );
    let ports = line_of(&played, &case.line)
        .timed_by(Arc::new(Fixed(now_ms)))
        .on(Lane::Monitoring);
    FuturesMarketData::new(ports.instruments, ports.candles)
}

/// A candle in the cases' form: each decimal its text.
fn stored(candle: &Candle) -> Value {
    json!({
        "open_time_ms": candle.open_time_ms,
        "close_time_ms": candle.close_time_ms,
        "open": candle.open.to_string(),
        "high": candle.high.to_string(),
        "low": candle.low.to_string(),
        "close": candle.close.to_string(),
        "volume": candle.volume.to_string(),
        "trades": candle.trades,
    })
}

fn symbol(text: &str) -> Symbol {
    Symbol::new(text).expect("a symbol")
}

fn interval(text: &str) -> Interval {
    Interval::from_str(text).expect("an interval")
}

/// What the case's call comes to, in the cases' form: `{"ok": …}`,
/// `{"reads": …}` or `{"error": kind}`.
async fn call(case: &Case, market: &FuturesMarketData) -> Value {
    let failed = |error: ExchangeError| json!({ "error": error.kind().as_str() });
    match case.call.as_str() {
        "instrument" => {
            let symbol = symbol(case.symbol.as_deref().expect("the case's symbol"));
            match market.instrument(&symbol).await {
                Ok(instrument) => {
                    let units = instrument.candle_units();
                    json!({ "ok": {
                        "instrument": instrument.id().to_string(),
                        "settle": instrument.id().settle,
                        "price_unit": units.price,
                        "volume_unit": units.volume.to_string(),
                        "candles_end_ms": instrument.candles_end_ms(),
                    } })
                }
                Err(error) => failed(error),
            }
        }
        "klines" => {
            let asked = case.request.as_ref().expect("the case's request");
            let request = KlineRequest {
                symbol: symbol(&asked.symbol),
                interval: interval(&asked.interval),
                start_time_ms: asked.start_ms,
                end_time_ms: asked.end_ms,
                limit: asked.limit,
            };
            match market.fetch_klines(&request).await {
                Ok(page) => json!({ "ok": page.iter().map(stored).collect::<Vec<_>>() }),
                Err(error) => failed(error),
            }
        }
        "walk" => {
            let asked = case.window.as_ref().expect("the case's window");
            let mut pages = KlinePages::new(
                market,
                symbol(&asked.symbol),
                interval(&asked.interval),
                asked.start_ms.expect("a start"),
                asked.end_ms.expect("an end"),
                asked.page.expect("a page"),
            );
            let mut walked = Vec::new();
            loop {
                match pages.next_page().await {
                    Ok(Some(page)) => walked.extend(page.iter().map(stored)),
                    Ok(None) => return json!({ "ok": walked }),
                    Err(error) => return failed(error),
                }
            }
        }
        "stream" => {
            let symbol = symbol(case.symbol.as_deref().expect("the case's symbol"));
            let interval = interval(case.interval.as_deref().expect("the case's interval"));
            let mut stream = match market.stream_klines(&symbol, interval).await {
                Ok(stream) => stream,
                Err(error) => return failed(error),
            };
            let mut reads = Vec::new();
            loop {
                let next = timeout(BOUND, stream.next_closed()).await.expect("in time");
                match next {
                    Ok(Some(candle)) => reads.push(json!({ "candle": stored(&candle) })),
                    Ok(None) => reads.push(json!({ "ended": true })),
                    Err(error) => reads.push(failed(error)),
                }
                if reads
                    .last()
                    .is_some_and(|read| read.get("candle").is_none())
                {
                    return json!({ "reads": reads });
                }
            }
        }
        other => panic!("no call {other} is replayed here"),
    }
}

#[tokio::test]
async fn every_call_asks_what_the_cases_say_and_comes_to_what_they_say() {
    let fixture = fixture();
    let cases: Vec<&Case> = fixture.cases.iter().filter(|c| c.call != "sync").collect();
    assert!(cases.len() >= 60, "found {}", cases.len());
    for case in cases {
        let name = &case.name;
        let script = Arc::new(Script {
            left: Mutex::new(case.venue.clone()),
            wrong: Mutex::default(),
        });
        let rest = {
            let script = script.clone();
            StandIn::answering(move |taken| script.answer(taken)).await
        };
        let (stream, asked) = streaming(case.connection.clone()).await;
        let market = market(case, &rest, &stream, fixture.now_ms);
        let outcome = call(case, &market).await;

        let wrong = script.wrong.lock().expect("the mismatches").clone();
        assert!(wrong.is_empty(), "{name}: {wrong:?}");
        let left = script.left.lock().expect("the script").len();
        assert_eq!(left, 0, "{name}: requests of the case that were never sent");
        assert_eq!(outcome, case.expected, "{name}");
        let asked = asked.lock().expect("the record").clone();
        let due = case.connection.as_ref().map(|c| c.asked.clone());
        assert_eq!(asked, due, "{name}: the connection it opened");
    }
}

#[test]
fn the_adapter_is_what_the_cases_say_of_binances_candles() {
    let fixture = fixture();
    assert_eq!(MAX_PER_REQUEST, fixture.klines.max_limit);
    assert_eq!(PAGES_SETTLE_MS, fixture.klines.settle_ms);
    assert_eq!(LIMITS.silence.as_secs(), fixture.streams.silence_seconds);
    assert_eq!(AHEAD_MS, fixture.streams.ahead_ms);
    for (name, line) in LINES {
        let line: &Line = line;
        let paths = &fixture.paths[name];
        assert_eq!(line.paths.klines, paths.klines, "{name}");
        assert_eq!(line.paths.instruments, paths.instruments, "{name}");
        assert_eq!(line.product.time_path, paths.time, "{name}");
        assert_eq!(
            line.symbol_type, fixture.streams.symbol_type[name],
            "{name}"
        );
        for system in ["mainnet", "demo"] {
            let documented = endpoints(environment(system)).expect("the endpoints");
            let route = &line_of(&documented, name).market_stream;
            let written = &fixture.streams.routes[&format!("{system} {name}")];
            assert_eq!(route.as_str(), written, "{system} {name}");
        }
    }
    // COIN-M's page alone states a longest window.
    assert_eq!(fixture.klines.window_days["linear"], None);
    assert_eq!(fixture.klines.window_days["inverse"], Some(200));
    // The lines serve every interval QuantForge has but the second's.
    let served: Vec<&str> = Interval::ALL
        .iter()
        .map(|interval| interval.as_str())
        .collect();
    let written: std::collections::BTreeSet<&str> = fixture
        .klines
        .intervals
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(written, served.iter().copied().collect());
    let refused: Vec<&str> = fixture
        .klines
        .intervals
        .iter()
        .filter(|(_, served)| !**served)
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(refused, ["1s"]);
    assert_eq!(
        fixture.klines.weights,
        [(1, 99, 1), (100, 499, 2), (500, 1000, 5), (1001, 1500, 10)]
    );
}
