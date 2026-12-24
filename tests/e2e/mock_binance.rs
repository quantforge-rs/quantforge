//! Scriptable mock Binance Spot server for fully offline e2e tests.
//!
//! [`MockBinance`] is a hand-written HTTP/1.1 server (hyper, bound to an
//! ephemeral `127.0.0.1` port) implementing the Binance Spot surface the
//! CLI touches:
//!
//! - `GET  /api/v3/klines`, `GET /api/v3/exchangeInfo`, and `GET /api/v3/time`
//!   (public)
//! - `GET  /api/v3/account`, `GET /api/v3/openOrders`, `GET /api/v3/myTrades`
//! - `POST /api/v3/order`, `DELETE /api/v3/order`, `GET /api/v3/order`
//! - `GET  /ws-api/v3`, where a scenario gives the mock a WebSocket API
//!   ([`Scenario::ws_api`]): the upgrade, the request that subscribes the
//!   connection to the account, and the events pushed on it. Without one
//!   the upgrade is an unscripted request like any other, and a live run
//!   goes by its polls.
//!
//! Signed endpoints accept any `signature`/`timestamp`/`recvWindow`, so
//! tests run with fake credentials and zero network.
//!
//! # Scripting a scenario
//!
//! Responses are scripted per endpoint as FIFO queues via
//! [`Scenario::enqueue`] (or the typed conveniences that wrap it): each
//! request to an endpoint pops the next canned response. When a queue runs
//! dry, `klines` falls back to `[]` (the sync loop's termination signal),
//! and so does `openOrders`, which a live run asks for as it starts; `time`
//! answers the local clock, which the client reads before its first signed
//! request, and every other endpoint answers HTTP 500 with an "unscripted"
//! marker so a test that under-scripts fails loudly instead of hanging.
//!
//! Error scenarios are plain responses: [`CannedResponse::api_error`]
//! produces a Binance `{code, msg}` body with the HTTP status of your
//! choice (400/418/429/5xx), and [`CannedResponse::body`] serves arbitrary
//! payloads (malformed JSON, wrong shapes, ACK-instead-of-FULL orders).
//!
//! Every request the server sees is recorded and available through
//! [`MockBinance::requests`] for asserting methods, paths, query
//! parameters, and the `X-MBX-APIKEY` header.
//!
//! Fixture builders at the bottom mirror payloads recorded from the real
//! Binance Spot testnet (`testnet.binance.vision`, 2026-08-07) and from the
//! wire fixtures embedded in the parser tests in
//! `src/exchange/binance/convert.rs`: 12-element kline rows, the
//! `exchangeInfo` filter list (including its numeric-valued filters the
//! client must skip), FULL / ACK / query-shaped order responses, and
//! `account` balances.
//!
//! ```text
//! let mut scenario = Scenario::new();
//! scenario.exchange_info(exchange_info_btcusdt());
//! scenario.klines_page(vec![kline_row(open_ms, "100.00000000")]);
//! scenario.order_response(order_full_response(
//!     "BUY", 1_001, "0.01000000", "100.00000000", "10000.00000000", "0.00001000",
//! ));
//! let mock = MockBinance::start(scenario);
//! // point the CLI at mock.base_url() via --base-url
//! ```

use futures_util::{SinkExt, StreamExt};
use hmac::{Hmac, Mac};
use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::service::service_fn;
use hyper::upgrade::Upgraded;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use quantforge::now_utc_ms;
use serde_json::{Value, json};
use sha2::Sha256;
use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::Role;

/// The path Binance serves its WebSocket API on.
const WS_API: &str = "/ws-api/v3";

/// One canned HTTP response, served once in FIFO order.
#[derive(Clone, Debug)]
pub struct CannedResponse {
    pub status: u16,
    pub body: String,
}

impl CannedResponse {
    /// A 200 response with a JSON payload.
    pub fn json(value: Value) -> Self {
        Self {
            status: 200,
            body: value.to_string(),
        }
    }

    /// A Binance-style error: `{code, msg}` body with the given HTTP status
    /// (Binance uses 4xx/5xx plus the 418/429 rate-limit statuses).
    pub fn api_error(status: u16, code: i64, msg: &str) -> Self {
        Self {
            status,
            body: json!({ "code": code, "msg": msg }).to_string(),
        }
    }

    /// An arbitrary body with the given status — for malformed JSON,
    /// wrong-shape payloads, or plain-text rate-limit responses.
    pub fn body(status: u16, body: &str) -> Self {
        Self {
            status,
            body: body.to_string(),
        }
    }
}

/// A request the mock served, recorded for assertions.
#[derive(Clone, Debug)]
pub struct RecordedRequest {
    pub method: String,
    pub path: String,
    pub query: String,
    pub api_key: Option<String>,
}

impl RecordedRequest {
    /// True when the query string contains `name=value` as a whole
    /// parameter (bounded by `&` or the string end).
    pub fn has_param(&self, name: &str, value: &str) -> bool {
        self.query
            .split('&')
            .any(|pair| pair == format!("{name}={value}"))
    }

    /// The value the query string carries for `name`, as it was sent.
    pub fn param(&self, name: &str) -> Option<&str> {
        self.query
            .split('&')
            .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))
    }

    /// True when the query string carries the parameter at all.
    pub fn has_param_named(&self, name: &str) -> bool {
        self.query
            .split('&')
            .any(|pair| pair.split('=').next() == Some(name))
    }

    /// True when the trailing `signature` is the hex HMAC-SHA256 of the
    /// rest of the query under `secret` — an independent check of which
    /// secret signed the request, since the mock itself accepts any.
    pub fn signed_with(&self, secret: &str) -> bool {
        let Some((payload, signature)) = self.query.rsplit_once("&signature=") else {
            return false;
        };
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac key");
        mac.update(payload.as_bytes());
        hex::encode(mac.finalize().into_bytes()) == signature
    }
}

/// What befalls the connection subscribed last as an order's request is
/// served.
pub enum Push {
    /// An event is pushed on it.
    Event(Value),
    /// It is dropped without a close: the network is gone.
    Cut,
}

/// What an order's request does to the stream, by the request and the
/// answer it gets.
type OnOrder = Box<dyn FnMut(&RecordedRequest, &Value) -> Vec<Push> + Send>;

/// The mock's WebSocket API.
struct WsApi {
    /// The refusals the next connections' subscriptions get, as status, code
    /// and message; once none is left, each is subscribed.
    refusals: VecDeque<(u16, i64, String)>,
    on_order: OnOrder,
    /// The connection subscribed last, until it is cut.
    subscribed: Option<mpsc::UnboundedSender<Value>>,
    /// The requests its connections carried.
    requests: Vec<Value>,
}

impl std::fmt::Debug for WsApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WsApi").finish_non_exhaustive()
    }
}

#[derive(Debug, Default)]
struct ScenarioState {
    queues: HashMap<(String, String), VecDeque<CannedResponse>>,
    requests: Vec<RecordedRequest>,
    hooks: Hooks,
    ws_api: Option<WsApi>,
}

/// What runs as a request of a route is served, before its answer goes,
/// by (method, path).
#[derive(Default)]
struct Hooks(HashMap<(String, String), Box<dyn FnMut() + Send>>);

impl std::fmt::Debug for Hooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.0.keys()).finish()
    }
}

/// Per-test script: FIFO response queues keyed by (method, path).
#[derive(Debug, Default)]
pub struct Scenario {
    state: ScenarioState,
}

impl Scenario {
    pub fn new() -> Self {
        Self::default()
    }

    /// Core scripting primitive: queue `response` for the next request of
    /// `method` on `path` (e.g. `("GET", "/api/v3/klines")`).
    pub fn enqueue(&mut self, method: &str, path: &str, response: CannedResponse) {
        self.state
            .queues
            .entry((method.to_string(), path.to_string()))
            .or_default()
            .push_back(response);
    }

    /// Runs `hook` each time a request of `method` on `path` is served,
    /// before its answer goes: for what befalls the client's world at that
    /// moment, such as its store.
    pub fn on_request(&mut self, method: &str, path: &str, hook: impl FnMut() + Send + 'static) {
        self.state
            .hooks
            .0
            .insert((method.to_string(), path.to_string()), Box::new(hook));
    }

    /// Gives the mock a WebSocket API, whose connections are each subscribed
    /// to the account as they ask, and on which `on_order` says what is
    /// pushed as an order's request is served, before its answer goes.
    pub fn ws_api(
        &mut self,
        on_order: impl FnMut(&RecordedRequest, &Value) -> Vec<Push> + Send + 'static,
    ) {
        self.state.ws_api = Some(WsApi {
            refusals: VecDeque::new(),
            on_order: Box::new(on_order),
            subscribed: None,
            requests: Vec::new(),
        });
    }

    /// Gives the mock a WebSocket API that refuses the next `times` requests
    /// to subscribe with `status`, `code` and `msg`, as Binance refuses one.
    pub fn ws_api_refusing(&mut self, times: usize, status: u16, code: i64, msg: &str) {
        self.ws_api(|_, _| Vec::new());
        let api = self.state.ws_api.as_mut().expect("the api given now");
        api.refusals = (0..times)
            .map(|_| (status, code, msg.to_string()))
            .collect();
    }

    /// Queue an `exchangeInfo` payload.
    pub fn exchange_info(&mut self, symbols_envelope: Value) {
        self.enqueue(
            "GET",
            "/api/v3/exchangeInfo",
            CannedResponse::json(symbols_envelope),
        );
    }

    /// Queue one klines page (a JSON array of 12-element rows). A drained
    /// queue serves `[]`, which ends the client's sync loop.
    pub fn klines_page(&mut self, rows: Vec<Value>) {
        self.enqueue("GET", "/api/v3/klines", CannedResponse::json(json!(rows)));
    }

    /// Queue an `account` payload.
    pub fn account(&mut self, balances_envelope: Value) {
        self.enqueue(
            "GET",
            "/api/v3/account",
            CannedResponse::json(balances_envelope),
        );
    }

    /// Queue an `openOrders` payload.
    pub fn open_orders(&mut self, orders: Value) {
        self.enqueue("GET", "/api/v3/openOrders", CannedResponse::json(orders));
    }

    /// Queue a `myTrades` payload.
    pub fn my_trades(&mut self, trades: Value) {
        self.enqueue("GET", "/api/v3/myTrades", CannedResponse::json(trades));
    }

    /// Queue a response for the next `POST /api/v3/order`.
    pub fn order_response(&mut self, order: Value) {
        self.enqueue("POST", "/api/v3/order", CannedResponse::json(order));
    }

    /// Queue a response for the next `DELETE /api/v3/order`.
    pub fn order_cancel_response(&mut self, order: Value) {
        self.enqueue("DELETE", "/api/v3/order", CannedResponse::json(order));
    }

    /// Queue a response for the next `GET /api/v3/order`.
    pub fn order_query_response(&mut self, order: Value) {
        self.enqueue("GET", "/api/v3/order", CannedResponse::json(order));
    }

    /// Queue a `time` payload reporting `server_time_ms`.
    pub fn server_time(&mut self, server_time_ms: i64) {
        self.enqueue(
            "GET",
            "/api/v3/time",
            CannedResponse::json(json!({ "serverTime": server_time_ms })),
        );
    }
}

fn respond(state: &Mutex<ScenarioState>, request: &Request<Incoming>) -> (u16, String) {
    let method = request.method().to_string();
    let path = request.uri().path().to_string();
    let query = request.uri().query().unwrap_or_default().to_string();
    let api_key = request
        .headers()
        .get("X-MBX-APIKEY")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.to_string());

    let mut state = state.lock().expect("lock");
    let recorded = RecordedRequest {
        method: method.clone(),
        path: path.clone(),
        query,
        api_key,
    };
    state.requests.push(recorded.clone());
    if let Some(hook) = state.hooks.0.get_mut(&(method.clone(), path.clone())) {
        hook();
    }

    if let Some(canned) = state
        .queues
        .get_mut(&(method.clone(), path.clone()))
        .and_then(|queue| queue.pop_front())
    {
        if method == "POST"
            && path == "/api/v3/order"
            && let Some(api) = &mut state.ws_api
        {
            let answer = serde_json::from_str(&canned.body).unwrap_or_default();
            for push in (api.on_order)(&recorded, &answer) {
                match (push, &api.subscribed) {
                    (Push::Event(event), Some(connection)) => {
                        let _ = connection.send(event);
                    }
                    (Push::Event(_), None) => {}
                    (Push::Cut, _) => api.subscribed = None,
                }
            }
        }
        return (canned.status, canned.body);
    }

    // Defaults for drained queues: klines terminates the sync loop with an
    // empty page; no order is open, as a live run asks when it starts; the
    // clock reads the local one, so that signed requests go without a script
    // and without a drift warning; everything else fails loudly so an
    // under-scripted test surfaces immediately instead of hanging or passing
    // by accident.
    if method == "GET" && matches!(path.as_str(), "/api/v3/klines" | "/api/v3/openOrders") {
        (200, "[]".to_string())
    } else if method == "GET" && path == "/api/v3/time" {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_millis();
        (200, json!({ "serverTime": now_ms }).to_string())
    } else {
        (
            500,
            json!({
                "code": -1000,
                "msg": format!("unscripted mock endpoint: {method} {path}")
            })
            .to_string(),
        )
    }
}

/// Accepts the upgrade `request` asks for, where the scenario has a
/// WebSocket API, and serves the connection beside the others.
fn upgraded(
    state: &Arc<Mutex<ScenarioState>>,
    request: &mut Request<Incoming>,
) -> Option<Response<Full<Bytes>>> {
    if request.uri().path() != WS_API || state.lock().expect("lock").ws_api.is_none() {
        return None;
    }
    let key = request.headers().get("Sec-WebSocket-Key").expect("a key");
    let accepted = derive_accept_key(key.as_bytes());
    let upgrade = hyper::upgrade::on(request);
    let state = Arc::clone(state);
    tokio::spawn(async move {
        if let Ok(upgraded) = upgrade.await {
            let io = TokioIo::new(upgraded);
            serve_account(
                WebSocketStream::from_raw_socket(io, Role::Server, None).await,
                &state,
            )
            .await;
        }
    });
    let response = Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Accept", accepted);
    Some(response.body(Full::default()).expect("response"))
}

/// Answers the request that subscribes `socket` to the account, and pushes
/// on it what is sent it until either end goes.
async fn serve_account(
    mut socket: WebSocketStream<TokioIo<Upgraded>>,
    state: &Mutex<ScenarioState>,
) {
    let Some(Ok(Message::Text(asked))) = socket.next().await else {
        return;
    };
    let asked: Value = serde_json::from_str(&asked).expect("a request");
    let (pushes, mut pushed) = mpsc::unbounded_channel();
    // Held where nothing is pushed, so that the connection stays as it is.
    let mut unused = None;
    let mut answer = json!({ "id": asked["id"], "status": 200, "rateLimits": [] });
    {
        let mut state = state.lock().expect("lock");
        let api = state.ws_api.as_mut().expect("a WebSocket API");
        api.requests.push(asked);
        if let Some((status, code, msg)) = api.refusals.pop_front() {
            answer["status"] = json!(status);
            answer["error"] = json!({ "code": code, "msg": msg });
            unused = Some(pushes);
        } else {
            answer["result"] = json!({ "subscriptionId": 0 });
            api.subscribed = Some(pushes);
        }
    }
    let _ = socket.send(Message::text(answer.to_string())).await;
    loop {
        tokio::select! {
            event = pushed.recv() => {
                let Some(event) = event else { break };
                let frame = json!({ "subscriptionId": 0, "event": event });
                if socket.send(Message::text(frame.to_string())).await.is_err() {
                    break;
                }
            }
            read = socket.next() => {
                if !matches!(read, Some(Ok(_))) {
                    break;
                }
            }
        }
    }
    drop(unused);
}

/// The running mock server. Shuts down when dropped.
#[derive(Debug)]
pub struct MockBinance {
    addr: SocketAddr,
    state: Arc<Mutex<ScenarioState>>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl MockBinance {
    /// Bind an ephemeral localhost port and serve `scenario` from a
    /// background thread with its own single-threaded runtime, so tests
    /// stay plain `#[test]` fns driving the CLI as a subprocess.
    pub fn start(scenario: Scenario) -> Self {
        let state = Arc::new(Mutex::new(scenario.state));
        let server_state = Arc::clone(&state);
        let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let (addr_tx, addr_rx) = std::sync::mpsc::channel::<SocketAddr>();

        let join = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("bind");
                addr_tx
                    .send(listener.local_addr().expect("local addr"))
                    .expect("send addr");

                loop {
                    tokio::select! {
                        _ = &mut shutdown_rx => break,
                        accepted = listener.accept() => {
                            let Ok((stream, _)) = accepted else { break };
                            let connection_state = Arc::clone(&server_state);
                            tokio::spawn(async move {
                                let service = service_fn(move |mut request| {
                                    let response = upgraded(&connection_state, &mut request);
                                    let response = response.unwrap_or_else(|| {
                                        let (status, body) = respond(&connection_state, &request);
                                        Response::builder()
                                            .status(
                                                StatusCode::from_u16(status)
                                                    .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                                            )
                                            .header("Content-Type", "application/json")
                                            .body(Full::new(Bytes::from(body)))
                                            .expect("response")
                                    });
                                    async move { Ok::<_, Infallible>(response) }
                                });
                                let _ = hyper::server::conn::http1::Builder::new()
                                    .serve_connection(TokioIo::new(stream), service)
                                    .with_upgrades()
                                    .await;
                            });
                        }
                    }
                }
            });
        });

        let addr = addr_rx.recv().expect("mock addr");
        Self {
            addr,
            state,
            shutdown: Some(shutdown_tx),
            join: Some(join),
        }
    }

    /// Base URL for `--base-url` (trailing slash included).
    pub fn base_url(&self) -> String {
        format!("http://{}/", self.addr)
    }

    /// Snapshot of every request served so far, in arrival order.
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.state.lock().expect("lock").requests.clone()
    }

    /// Snapshot of every request the WebSocket API's connections carried so
    /// far, in arrival order.
    pub fn ws_requests(&self) -> Vec<Value> {
        let state = self.state.lock().expect("lock");
        let api = state.ws_api.as_ref();
        api.map(|api| api.requests.clone()).unwrap_or_default()
    }
}

impl Drop for MockBinance {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

// ── Fixture builders (shapes recorded from testnet.binance.vision and the
// ── wire fixtures in src/exchange/binance/convert.rs parser tests) ────

/// One 12-element kline row as served by `GET /api/v3/klines`, mirroring a
/// row recorded from the Spot testnet. Open/high/low are derived from
/// `close` so signal scripting only needs the close; `close_time` is
/// `open + 59_999` (1m grid).
pub fn kline_row(open_time_ms: i64, close: &str) -> Value {
    json!([
        open_time_ms,
        close,
        close,
        close,
        close,
        "0.05411000",
        open_time_ms + 59_999,
        "3481.98051460",
        46,
        "0.02657000",
        "1709.81295580",
        "0"
    ])
}

/// `exchangeInfo` envelope for BTCUSDT with the full filter list recorded
/// from the Spot testnet: string-valued filters the client reads
/// (`PRICE_FILTER`, `LOT_SIZE`, `NOTIONAL`), the numeric-valued filters it
/// must skip (`ICEBERG_PARTS`, `TRAILING_DELTA`, ...), and a
/// `MARKET_LOT_SIZE` with testnet's real zero step and minimum, which read
/// as absent, so that a market order falls back on `LOT_SIZE`'s.
pub fn exchange_info_btcusdt() -> Value {
    json!({
        "timezone": "UTC",
        "serverTime": 1_786_066_000_000_i64,
        "rateLimits": [],
        "exchangeFilters": [],
        "symbols": [{
            "symbol": "BTCUSDT",
            "status": "TRADING",
            "baseAsset": "BTC",
            "quoteAsset": "USDT",
            "orderTypes": ["LIMIT", "MARKET"],
            "quoteOrderQtyMarketAllowed": true,
            "isSpotTradingAllowed": true,
            "filters": [
                {
                    "filterType": "PRICE_FILTER",
                    "minPrice": "0.01000000",
                    "maxPrice": "1000000.00000000",
                    "tickSize": "0.01000000"
                },
                {
                    "filterType": "LOT_SIZE",
                    "minQty": "0.00001000",
                    "maxQty": "9000.00000000",
                    "stepSize": "0.00001000"
                },
                { "filterType": "ICEBERG_PARTS", "limit": 100 },
                {
                    "filterType": "MARKET_LOT_SIZE",
                    "minQty": "0.00000000",
                    "maxQty": "141.67845966",
                    "stepSize": "0.00000000"
                },
                {
                    "filterType": "TRAILING_DELTA",
                    "minTrailingAboveDelta": 10,
                    "maxTrailingAboveDelta": 2000,
                    "minTrailingBelowDelta": 10,
                    "maxTrailingBelowDelta": 2000
                },
                {
                    "filterType": "PERCENT_PRICE_BY_SIDE",
                    "bidMultiplierUp": "2",
                    "bidMultiplierDown": "0.5",
                    "askMultiplierUp": "2",
                    "askMultiplierDown": "0.5",
                    "avgPriceMins": 5
                },
                {
                    "filterType": "NOTIONAL",
                    "minNotional": "5.00000000",
                    "applyMinToMarket": true,
                    "maxNotional": "9000000.00000000",
                    "applyMaxToMarket": false,
                    "avgPriceMins": 5
                },
                { "filterType": "MAX_NUM_ORDERS", "maxNumOrders": 200 },
                { "filterType": "MAX_NUM_ALGO_ORDERS", "maxNumAlgoOrders": 5 }
            ]
        }]
    })
}

/// A FULL market-order response (the shape `newOrderRespType=FULL`
/// returns): executed quantities, cumulative quote, and one fill with a
/// base-asset commission — mirroring the canonical fixture in
/// `src/exchange/binance/convert.rs`. `fill_price` =
/// `cummulative_quote` / `executed_qty` is the caller's responsibility to
/// keep coherent.
pub fn order_full_response(
    side: &str,
    order_id: i64,
    executed_qty: &str,
    cummulative_quote: &str,
    fill_price: &str,
    commission: &str,
) -> Value {
    json!({
        "symbol": "BTCUSDT",
        "orderId": order_id,
        "orderListId": -1,
        "clientOrderId": format!("mock-{order_id}"),
        "transactTime": 1_786_066_000_000_i64,
        "price": "0.00000000",
        "origQty": executed_qty,
        "executedQty": executed_qty,
        "cummulativeQuoteQty": cummulative_quote,
        "status": "FILLED",
        "timeInForce": "GTC",
        "type": "MARKET",
        "side": side,
        "workingTime": 1_786_066_000_000_i64,
        "fills": [{
            "price": fill_price,
            "qty": executed_qty,
            "commission": commission,
            "commissionAsset": if side == "BUY" { "BTC" } else { "USDT" },
            "tradeId": order_id * 100
        }]
    })
}

/// An ACK-shaped order response: identifiers only, no status, no
/// quantities, no fills (mirrors the ACK fixture in
/// `src/exchange/binance/convert.rs`).
/// The live engine must refuse to update position state from this.
pub fn order_ack_response(side: &str, order_id: i64) -> Value {
    json!({
        "symbol": "BTCUSDT",
        "orderId": order_id,
        "orderListId": -1,
        "clientOrderId": format!("mock-{order_id}"),
        "transactTime": 1_786_066_000_000_i64,
        "type": "MARKET",
        "side": side
    })
}

/// A query/cancel-shaped order response: status and quantities but no
/// `fills` array (mirrors the query fixture in
/// `src/exchange/binance/convert.rs`) — the
/// "missing fill data" case.
pub fn order_query_response(side: &str, order_id: i64, executed_qty: &str) -> Value {
    json!({
        "symbol": "BTCUSDT",
        "orderId": order_id,
        "clientOrderId": format!("mock-{order_id}"),
        "price": "0.00000000",
        "origQty": executed_qty,
        "executedQty": executed_qty,
        "cummulativeQuoteQty": "100.00000000",
        "status": "FILLED",
        "type": "MARKET",
        "side": side,
        "time": 1_786_066_000_000_i64
    })
}

/// What Binance answers a cancel of a resting limit order with: the
/// order's last state, `CANCELED`, with what it executed for, under its own
/// client ID in `origClientOrderId`, beside the cancel's own in
/// `clientOrderId`.
pub fn order_cancel_answer(
    order_id: i64,
    client_order_id: &str,
    executed_qty: &str,
    cummulative_quote: &str,
) -> Value {
    json!({
        "symbol": "BTCUSDT",
        "origClientOrderId": client_order_id,
        "orderId": order_id,
        "orderListId": -1,
        "clientOrderId": format!("cancel-of-{order_id}"),
        "transactTime": 1_786_066_000_500_i64,
        "price": "50000.00000000",
        "origQty": "0.00200000",
        "executedQty": executed_qty,
        "cummulativeQuoteQty": cummulative_quote,
        "status": "CANCELED",
        "timeInForce": "GTC",
        "type": "LIMIT",
        "side": "BUY",
        "selfTradePreventionMode": "EXPIRE_MAKER"
    })
}

/// An `account` envelope with one non-zero balance.
pub fn account_response(asset: &str, free: &str) -> Value {
    json!({
        "makerCommission": 0,
        "takerCommission": 0,
        "canTrade": true,
        "balances": [
            { "asset": asset, "free": free, "locked": "0.00000000" },
            { "asset": "USDT", "free": "10000.00000000", "locked": "0.00000000" }
        ]
    })
}

/// One `myTrades` row (all fields required by the client's decoder).
pub fn my_trade_row(trade_id: i64, order_id: i64, is_buyer: bool) -> Value {
    json!({
        "symbol": "BTCUSDT",
        "id": trade_id,
        "orderId": order_id,
        "orderListId": -1,
        "price": "10000.00000000",
        "qty": "0.01000000",
        "quoteQty": "100.00000000",
        "commission": "0.00001000",
        "commissionAsset": "BTC",
        "time": 1_786_066_000_000_i64,
        "isBuyer": is_buyer,
        "isMaker": false,
        "isBestMatch": true
    })
}

/// What Binance pushes of the market order `request` sent, which `answer`
/// says filled as it arrived: an `executionReport` of the order taken, and
/// one of each of the answer's fills.
pub fn execution_reports(request: &RecordedRequest, answer: &Value) -> Vec<Value> {
    let amount = |value: &Value| -> rust_decimal::Decimal {
        let text = value.as_str().expect("an amount's text");
        text.parse().expect("an amount")
    };
    let fills = answer["fills"].as_array().expect("the answer's fills");
    let report = |kind: &str, status: &str, fill: Option<&Value>, qty: String, quote: String| {
        let field = |name: &str| fill.map_or(json!("0.00000000"), |fill| fill[name].clone());
        let last_quote = fill.map_or(rust_decimal::Decimal::ZERO, |fill| {
            amount(&fill["price"]) * amount(&fill["qty"])
        });
        json!({
            "e": "executionReport",
            "E": now_utc_ms(),
            "s": answer["symbol"],
            "c": request.param("newClientOrderId").expect("a client order id"),
            "S": answer["side"],
            "o": answer["type"],
            "f": "GTC",
            "q": answer["origQty"],
            "p": "0.00000000",
            "P": "0.00000000",
            "F": "0.00000000",
            "g": -1,
            "C": "",
            "x": kind,
            "X": status,
            "r": "NONE",
            "i": answer["orderId"],
            "l": field("qty"),
            "z": qty,
            "L": field("price"),
            "n": field("commission"),
            "N": fill.map_or(Value::Null, |fill| fill["commissionAsset"].clone()),
            "T": now_utc_ms(),
            "t": fill.map_or(json!(-1), |fill| fill["tradeId"].clone()),
            "v": 3,
            "I": 8_641_984,
            "w": fill.is_none(),
            "m": false,
            "M": false,
            "O": now_utc_ms(),
            "Z": quote,
            "Y": last_quote.to_string(),
            "Q": request.param("quoteOrderQty").unwrap_or("0.00000000"),
            "W": now_utc_ms(),
            "V": "EXPIRE_MAKER"
        })
    };
    let zero = || "0.00000000".to_string();
    let mut reports = vec![report("NEW", "NEW", None, zero(), zero())];
    let (mut qty, mut quote) = (amount(&json!("0")), amount(&json!("0")));
    for (index, fill) in fills.iter().enumerate() {
        qty += amount(&fill["qty"]);
        quote += amount(&fill["price"]) * amount(&fill["qty"]);
        let status = if index + 1 == fills.len() {
            "FILLED"
        } else {
            "PARTIALLY_FILLED"
        };
        let (qty, quote) = (qty.to_string(), quote.to_string());
        reports.push(report("TRADE", status, Some(fill), qty, quote));
    }
    reports
}

/// An `outboundAccountPosition` event: what the account holds free of each
/// asset a change may have touched.
pub fn account_position(free: &[(&str, &str)]) -> Value {
    let balances: Vec<Value> = free
        .iter()
        .map(|(asset, free)| json!({ "a": asset, "f": free, "l": "0.00000000" }))
        .collect();
    json!({
        "e": "outboundAccountPosition",
        "E": now_utc_ms(),
        "u": now_utc_ms(),
        "B": balances
    })
}
