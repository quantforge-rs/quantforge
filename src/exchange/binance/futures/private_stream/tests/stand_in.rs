//! A futures line played on one port of this machine: its listing, the key
//! of an account's stream, and that stream, each of whose connections the
//! next script plays. It keeps every request it took, an upgrade among
//! them. What a script could not do fails its test through
//! [`Venue::played`], which every test waits for.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use url::Url;

/// Long enough for anything on this machine to happen.
pub(crate) const BOUND: Duration = Duration::from_secs(10);

/// The key the venue gives an account: as long as one of Binance's, and in
/// letters alone, as a value of a test is.
pub(crate) const KEY: &str = "pqiamnbvcxzlkjhgfdsapoiuytrewqmnbvcxzlkjhgfdsapoiuytrewqzxcvbnma";

/// One thing a connection's script does.
#[derive(Clone, Debug)]
pub(crate) enum Step {
    /// Pushes this event.
    Send(Value),
    /// Pushes this text, which need be no event.
    Text(String),
    /// Sends a ping, as Binance does every three minutes.
    Ping,
    Wait(Duration),
    /// Closes the connection with a close frame, and waits for its end.
    Close,
    /// Holds the connection open until its other end goes.
    Hold,
}

/// One request the venue took.
#[derive(Clone, Debug)]
pub(crate) struct Asked {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) query: String,
    pub(crate) api_key: String,
}

#[derive(Default)]
struct Record {
    asked: Vec<Asked>,
    /// What the next requests for the key, or for keeping it, are answered
    /// with; the key itself once these run out.
    keys: VecDeque<(u16, Value)>,
    /// The symbols the listing holds from the next reading on.
    listed: Vec<&'static str>,
    /// How long the next readings of the listing wait before they answer.
    listing_waits: VecDeque<Duration>,
    connections: VecDeque<Vec<Step>>,
    playing: Vec<JoinHandle<()>>,
}

type Shared = Arc<Mutex<Record>>;

pub(crate) struct Venue {
    pub(crate) url: Url,
    record: Shared,
}

/// One perpetual as a line lists one: `symbol` against USD or USDT,
/// margined in the coin on COIN-M and in USDT on USDⓈ-M.
fn listed(symbol: &str) -> Value {
    let inverse = symbol.ends_with("_PERP");
    let base = symbol.trim_end_matches("USDT").trim_end_matches("USD_PERP");
    let mut row = json!({
        "symbol": symbol, "contractType": "PERPETUAL", "deliveryDate": 4_133_404_800_000_i64,
        "status": "TRADING", "contractStatus": "TRADING", "baseAsset": base,
        "quoteAsset": if inverse { "USD" } else { "USDT" },
        "marginAsset": if inverse { base } else { "USDT" },
        "filters": [
            { "filterType": "PRICE_FILTER", "tickSize": "0.1" },
            { "filterType": "LOT_SIZE", "stepSize": "1", "minQty": "1" },
            { "filterType": "MARKET_LOT_SIZE", "stepSize": "1", "minQty": "1", "maxQty": "60000" }
        ]
    });
    if inverse {
        row["contractSize"] = json!(100);
    }
    row
}

impl Venue {
    /// Listens on a free port, lists `SOLUSDT` and `BTCUSD_PERP`, and plays
    /// `connections` in turn, one for each connection opened. A connection
    /// past the last of them is refused.
    pub(crate) async fn start(connections: Vec<Vec<Step>>) -> Self {
        let record = Arc::new(Mutex::new(Record {
            connections: connections.into(),
            listed: vec!["SOLUSDT", "BTCUSD_PERP"],
            ..Record::default()
        }));
        let router = Router::new()
            .route("/private/ws/{key}", any(connection))
            .route("/ws/{key}", any(connection))
            .fallback(rest)
            .with_state(record.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a listener");
        let address = listener.local_addr().expect("an address");
        tokio::spawn(async move { axum::serve(listener, router).await });
        Self {
            url: Url::parse(&format!("http://{address}/")).expect("a url"),
            record,
        }
    }

    /// Answers the next request for the key, or for keeping it, with
    /// `status` and `body`, after those already told.
    pub(crate) fn answer_key(&self, status: u16, body: Value) {
        let mut record = self.record.lock().expect("the record");
        record.keys.push_back((status, body));
    }

    /// Lists `symbol` as well, from the next reading of the listing on.
    pub(crate) fn list(&self, symbol: &'static str) {
        self.record.lock().expect("the record").listed.push(symbol);
    }

    /// Has the next reading of the listing answer only after `wait`, after
    /// those already told.
    pub(crate) fn slow_listing(&self, wait: Duration) {
        let mut record = self.record.lock().expect("the record");
        record.listing_waits.push_back(wait);
    }

    /// Plays `script` on the next connection, after those already told.
    pub(crate) fn connect(&self, script: Vec<Step>) {
        let mut record = self.record.lock().expect("the record");
        record.connections.push_back(script);
    }

    pub(crate) fn asked(&self) -> Vec<Asked> {
        self.record.lock().expect("the record").asked.clone()
    }

    /// The method and path of each request it took.
    pub(crate) fn paths(&self) -> Vec<String> {
        let asked = self.asked().into_iter();
        asked
            .map(|asked| format!("{} {}", asked.method, asked.path))
            .collect()
    }

    /// How many requests it took for `what`, a method and a path.
    pub(crate) fn count(&self, what: &str) -> usize {
        self.paths().iter().filter(|path| *path == what).count()
    }

    /// Returns once every script has been played to its end, and fails as
    /// the first of them that failed.
    pub(crate) async fn played(&self) {
        let playing = {
            let mut record = self.record.lock().expect("the record");
            assert!(record.connections.is_empty(), "a connection was never made");
            std::mem::take(&mut record.playing)
        };
        for script in playing {
            if let Err(failed) = timeout(BOUND, script).await.expect("in time") {
                std::panic::resume_unwind(failed.into_panic());
            }
        }
    }
}

fn note(record: &Shared, request: &Request) {
    let header = request.headers().get("X-MBX-APIKEY");
    let asked = Asked {
        method: request.method().to_string(),
        path: request.uri().path().to_string(),
        query: request.uri().query().unwrap_or_default().to_string(),
        api_key: header
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string(),
    };
    record.lock().expect("the record").asked.push(asked);
}

async fn rest(State(record): State<Shared>, request: Request) -> Response {
    note(&record, &request);
    let path = request.uri().path().to_string();
    drop(request);
    let (status, body) = if path.ends_with("/exchangeInfo") {
        let wait = record.lock().expect("the record").listing_waits.pop_front();
        if let Some(wait) = wait {
            sleep(wait).await;
        }
        let symbols = record.lock().expect("the record").listed.clone();
        let inverse = path.starts_with("/dapi");
        let rows: Vec<Value> = symbols
            .into_iter()
            .filter(|symbol| symbol.ends_with("_PERP") == inverse)
            .map(listed)
            .collect();
        (200, json!({ "symbols": rows }))
    } else if path.ends_with("/listenKey") {
        let told = record.lock().expect("the record").keys.pop_front();
        told.unwrap_or_else(|| (200, json!({ "listenKey": KEY })))
    } else {
        (404, json!({ "code": -5000, "msg": "no such path" }))
    };
    let status = StatusCode::from_u16(status).expect("a status");
    (status, body.to_string()).into_response()
}

async fn connection(
    State(record): State<Shared>,
    upgrade: WebSocketUpgrade,
    request: Request,
) -> Response {
    note(&record, &request);
    let script = record.lock().expect("the record").connections.pop_front();
    let Some(script) = script else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let (opened, socket) = oneshot::channel();
    let playing = tokio::spawn(async move {
        let socket = socket.await.expect("a connection");
        play(socket, script).await;
    });
    record.lock().expect("the record").playing.push(playing);
    upgrade.on_upgrade(async move |socket| {
        let _ = opened.send(socket);
    })
}

/// Until the other end has gone.
async fn gone(socket: &mut WebSocket) {
    while let Ok(Some(Ok(_))) = timeout(BOUND, socket.recv()).await {}
}

async fn play(mut socket: WebSocket, script: Vec<Step>) {
    for step in script {
        let sent = match step {
            Step::Send(event) => socket.send(Message::Text(event.to_string().into())).await,
            Step::Text(text) => socket.send(Message::Text(text.into())).await,
            Step::Ping => socket.send(Message::Ping(Vec::new().into())).await,
            Step::Wait(time) => {
                sleep(time).await;
                Ok(())
            }
            Step::Close => {
                let _ = socket.send(Message::Close(None)).await;
                return gone(&mut socket).await;
            }
            Step::Hold => return gone(&mut socket).await,
        };
        if sent.is_err() {
            // The other end went first, as a test that gives a stream up
            // has it.
            return;
        }
    }
    // Dropped here: a script that ends breaks its connection off.
}
