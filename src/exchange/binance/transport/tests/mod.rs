//! The transport against a scripted server in this process, on a paused
//! clock: here, when it reads the clock and how it times and signs by it;
//! in `limits`, what it waits for and what it refuses; in `wire`, what it
//! sends again and what goes on the wire and into its errors; in
//! `futures`, what differs on the futures products; and in `reads`, what a
//! monitoring read is answered with.

mod futures;
mod limits;
mod reads;
mod wire;
mod ws_api;

use std::collections::{HashMap, VecDeque};
use std::future::poll_fn;
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

use async_trait::async_trait;

use axum::Router;
use axum::extract::Request as Incoming;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use super::*;
/// The shares each lane may see used, for the test of the page that states
/// them.
pub(in crate::exchange::binance) use super::{
    budget::ENTRY_SHARE_PERCENT,
    request::{MONITORING_SHARE_PERCENT, READ_SHARE_PERCENT},
};
use crate::exchange::binance::client::SPOT;
use crate::exchange::binance::signing;
use crate::{ExchangeErrorKind, TimestampMs};

/// The time the server's clock answers with unless a test scripts another:
/// 20 s into a minute, and ten minutes ahead of the paused local clock.
const SERVER_MS: TimestampMs = 1_800_000_020_000;
pub(super) const LOCAL_MS: TimestampMs = SERVER_MS - 600_000;
const API_KEY: &str = "key-sentinel";
const SECRET: &str = "secret-sentinel";

#[derive(Clone, Debug)]
struct Answer {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: String,
}

impl Answer {
    fn json(body: Value) -> Self {
        Self {
            status: 200,
            headers: Vec::new(),
            body: body.to_string(),
        }
    }

    fn error(status: u16, code: i64, msg: &str) -> Self {
        Self {
            status,
            ..Self::json(json!({ "code": code, "msg": msg }))
        }
    }

    fn with(mut self, name: &'static str, value: &str) -> Self {
        self.headers.push((name, value.to_string()));
        self
    }
}

/// The server's answers, queued by method and path, and the method, path
/// and query of every request it took.
#[derive(Debug, Default)]
struct Script {
    answers: HashMap<(&'static str, &'static str), VecDeque<Answer>>,
    seen: Vec<(String, String, String)>,
}

type Server = Arc<Mutex<Script>>;

fn script(answers: Vec<(&'static str, &'static str, Answer)>) -> Script {
    let mut script = Script::default();
    for (method, path, answer) in answers {
        script
            .answers
            .entry((method, path))
            .or_default()
            .push_back(answer);
    }
    script
}

/// Serves `script` on a free loopback port. Each product's clock answers
/// [`SERVER_MS`] once its queue is empty; any other request without an
/// answer gets a 500. A body's `{query}` and `{key}` are the request's own.
async fn serve(script: Script) -> (Url, Server) {
    let server: Server = Arc::new(Mutex::new(script));
    let handle = server.clone();
    let router = Router::new().fallback(move |request: Incoming| {
        let server = handle.clone();
        async move { answer(&server, &request) }
    });
    (listen(router).await, server)
}

/// Serves `router` on a free loopback port.
async fn listen(router: Router) -> Url {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a listener");
    let address = listener.local_addr().expect("its address");
    tokio::spawn(async move { axum::serve(listener, router).await });
    Url::parse(&format!("http://{address}/")).expect("a url")
}

fn answer(server: &Mutex<Script>, request: &Incoming) -> Response {
    let method = request.method().to_string();
    let path = request.uri().path().to_string();
    let query = request.uri().query().unwrap_or_default().to_string();
    let key = request
        .headers()
        .get("X-MBX-APIKEY")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let mut script = server.lock().expect("the script");
    script
        .seen
        .push((method.clone(), path.clone(), query.clone()));
    let queued = script
        .answers
        .iter_mut()
        .find(|((m, p), _)| *m == method && *p == path)
        .and_then(|(_, queue)| queue.pop_front());
    let answer = queued.unwrap_or_else(|| match path.as_str() {
        "/api/v3/time" | "/fapi/v1/time" | "/dapi/v1/time" => {
            Answer::json(json!({ "serverTime": SERVER_MS }))
        }
        _ => Answer::error(500, -1000, "unscripted"),
    });
    let body = answer
        .body
        .replace("{query}", &query)
        .replace("{key}", &key);
    respond(Answer { body, ..answer })
}

/// `answer` as the server sends it.
fn respond(answer: Answer) -> Response {
    let status = StatusCode::from_u16(answer.status).expect("a status");
    let mut response = (status, answer.body).into_response();
    for (name, value) in answer.headers {
        response
            .headers_mut()
            .insert(name, value.parse().expect("a header value"));
    }
    response
}

fn seen(server: &Server) -> Vec<(String, String, String)> {
    server.lock().expect("the script").seen.clone()
}

fn paths(server: &Server) -> Vec<String> {
    seen(server)
        .into_iter()
        .map(|(method, path, _)| format!("{method} {path}"))
        .collect()
}

/// The test's clocks: the local one, which a test may set, and the steady
/// one, which starts at 0. A sleep moves both at once, and is recorded.
#[derive(Debug)]
pub(super) struct Paused {
    now_ms: Mutex<TimestampMs>,
    steady_ms: Mutex<i64>,
    slept: Mutex<Vec<u64>>,
}

impl Paused {
    pub(super) fn at(now_ms: TimestampMs) -> Arc<Self> {
        Arc::new(Self {
            now_ms: Mutex::new(now_ms),
            steady_ms: Mutex::new(0),
            slept: Mutex::default(),
        })
    }

    fn slept(&self) -> Vec<u64> {
        self.slept.lock().expect("the pauses").clone()
    }

    /// Sets the local clock, as an operator or a time daemon would: the
    /// steady clock does not move.
    fn set_now(&self, now_ms: TimestampMs) {
        *self.now_ms.lock().expect("the clock") = now_ms;
    }
}

#[async_trait]
impl Pause for Paused {
    fn now_ms(&self) -> TimestampMs {
        *self.now_ms.lock().expect("the clock")
    }

    fn steady_ms(&self) -> i64 {
        *self.steady_ms.lock().expect("the steady clock")
    }

    async fn sleep(&self, ms: u64) {
        let elapsed = i64::try_from(ms).expect("a pause");
        *self.now_ms.lock().expect("the clock") += elapsed;
        *self.steady_ms.lock().expect("the steady clock") += elapsed;
        self.slept.lock().expect("the pauses").push(ms);
    }
}

/// A clock that stands still, by which no pause ends: what goes on was told
/// to.
#[derive(Debug)]
struct Still;

#[async_trait]
impl Pause for Still {
    fn now_ms(&self) -> TimestampMs {
        LOCAL_MS
    }

    fn steady_ms(&self) -> i64 {
        0
    }

    async fn sleep(&self, _ms: u64) {
        std::future::pending().await
    }
}

/// Runs `asked` as far as it gets, which is not to an answer.
pub(super) async fn under_way(mut asked: Pin<&mut impl Future>) {
    poll_fn(|cx| {
        assert!(asked.as_mut().poll(cx).is_pending(), "it is answered");
        Poll::Ready(())
    })
    .await;
}

async fn start(
    answers: Vec<(&'static str, &'static str, Answer)>,
) -> (Transport, Server, Arc<Paused>) {
    let (url, server) = serve(script(answers)).await;
    let paused = Paused::at(LOCAL_MS);
    let mut transport = Transport::new(&SPOT, url);
    transport.set_credentials(ApiCredentials {
        api_key: API_KEY.to_string(),
        secret: SECRET.to_string(),
    });
    transport.set_pause(paused.clone());
    (transport, server, paused)
}

fn read(path: &'static str) -> Request<'static> {
    Request::signed(Effect::Read, path, Vec::new())
}

fn order() -> Request<'static> {
    Request::signed(Effect::Order, "api/v3/order", vec![("side", "BUY".into())])
}

fn klines() -> Request<'static> {
    Request::public("api/v3/klines", Vec::new())
}

fn param(query: &str, name: &str) -> String {
    let prefix = format!("{name}=");
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix(&prefix))
        .expect("the parameter")
        .to_string()
}

fn ok() -> Answer {
    Answer::json(json!({}))
}

#[tokio::test]
async fn the_first_signed_request_reads_the_clock_and_each_is_timed_and_signed_by_it() {
    let (transport, server, _) = start(vec![
        ("GET", "/api/v3/account", ok()),
        ("GET", "/api/v3/account", ok()),
    ])
    .await;
    transport
        .send(read("api/v3/account"))
        .await
        .expect("account");
    transport
        .send(read("api/v3/account"))
        .await
        .expect("account");

    assert_eq!(
        paths(&server),
        [
            "GET /api/v3/time",
            "GET /api/v3/account",
            "GET /api/v3/account"
        ]
    );
    for (_, _, query) in &seen(&server)[1..] {
        assert_eq!(param(query, "timestamp"), SERVER_MS.to_string());
        assert_eq!(param(query, "recvWindow"), "5000");
        let (payload, signature) = query.rsplit_once("&signature=").expect("signed");
        assert_eq!(
            signing::sign(SECRET, payload).expect("a signature"),
            signature
        );
    }
}

#[tokio::test]
async fn a_public_read_never_reads_the_clock_and_carries_no_key() {
    let (transport, server, _) =
        start(vec![("GET", "/api/v3/klines", Answer::json(json!([])))]).await;
    transport.send(klines()).await.expect("klines");
    assert_eq!(
        seen(&server),
        [(
            "GET".to_string(),
            "/api/v3/klines".to_string(),
            String::new()
        )]
    );
}

#[tokio::test]
async fn a_signed_request_without_credentials_sends_nothing() {
    let (url, server) = serve(Script::default()).await;
    let transport = Transport::new(&SPOT, url);
    let error = transport.send(order()).await.expect_err("no credentials");
    assert_eq!(error.kind(), ExchangeErrorKind::MissingCredentials);
    assert!(seen(&server).is_empty());
}

#[tokio::test]
async fn a_refused_timestamp_reads_the_clock_again_and_sends_once_more_at_its_time() {
    let later = SERVER_MS + 5_000;
    let (transport, server, paused) = start(vec![
        (
            "GET",
            "/api/v3/time",
            Answer::json(json!({ "serverTime": SERVER_MS })),
        ),
        (
            "GET",
            "/api/v3/time",
            Answer::json(json!({ "serverTime": later })),
        ),
        (
            "POST",
            "/api/v3/order",
            Answer::error(
                400,
                -1021,
                "Timestamp for this request is outside of the recvWindow.",
            ),
        ),
        ("POST", "/api/v3/order", ok()),
    ])
    .await;
    transport.send(order()).await.expect("the order");

    assert_eq!(
        paths(&server),
        [
            "GET /api/v3/time",
            "POST /api/v3/order",
            "GET /api/v3/time",
            "POST /api/v3/order"
        ]
    );
    assert_eq!(param(&seen(&server)[3].2, "timestamp"), later.to_string());
    assert!(paused.slept().is_empty());
}

#[tokio::test]
async fn a_second_refused_timestamp_fails_as_clock_skew() {
    let skew = Answer::error(
        400,
        -1021,
        "Timestamp for this request was 1000ms ahead of the server's time.",
    );
    let (transport, server, _) = start(vec![
        ("POST", "/api/v3/order", skew.clone()),
        ("POST", "/api/v3/order", skew),
    ])
    .await;
    let error = transport.send(order()).await.expect_err("skewed twice");
    assert_eq!(error.kind(), ExchangeErrorKind::ClockSkew);
    assert_eq!(paths(&server).len(), 4);
}

// Binance documents every 5xx as an unknown execution status: an order
// answered with one may have been placed, whatever its code says.
#[tokio::test]
async fn an_order_answered_with_a_refused_timestamp_on_a_5xx_is_sent_once_as_an_unknown_outcome() {
    let (transport, server, _) = start(vec![(
        "POST",
        "/api/v3/order",
        Answer::error(
            503,
            -1021,
            "Timestamp for this request is outside of the recvWindow.",
        ),
    )])
    .await;
    let error = transport
        .send(order())
        .await
        .expect_err("an unknown outcome");
    assert_eq!(error.kind(), ExchangeErrorKind::OutcomeUnknown);
    assert_eq!(paths(&server), ["GET /api/v3/time", "POST /api/v3/order"]);
}
