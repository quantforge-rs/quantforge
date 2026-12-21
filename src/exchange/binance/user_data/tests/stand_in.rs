//! A stand-in for Binance on one port of this machine: its clock, an hour
//! ahead of this machine's, and its WebSocket API, each of whose connections
//! the next script plays. It records every path asked of it and every call
//! made on a connection. What a script asserts fails its test through
//! [`StandIn::played`], which every test of a script waits for.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use url::Url;

use crate::{TimestampMs, now_utc_ms};

/// Long enough for anything on this machine to happen.
pub(crate) const BOUND: Duration = Duration::from_secs(10);

/// How far the stand-in's clock is ahead of this machine's, so that a call
/// timed by the wrong one is told apart.
pub(crate) const AHEAD_MS: i64 = 3_600_000;

type Playing = Pin<Box<dyn Future<Output = ()> + Send>>;

/// What the stand-in answers a connection with.
pub(crate) enum Script {
    /// Accepts it, and plays this on it.
    Play(Box<dyn FnOnce(Session) -> Playing + Send>),
    /// Refuses the upgrade with this.
    Refuse(Box<Response>),
}

/// A connection accepted and played by `play`.
pub(crate) fn play<F, Fut>(play: F) -> Script
where
    F: FnOnce(Session) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    Script::Play(Box::new(move |session| Box::pin(play(session))))
}

/// An upgrade refused with `status`, `headers` and `body`.
pub(crate) fn refuse(status: u16, headers: &[(&'static str, &str)], body: &str) -> Script {
    let status = StatusCode::from_u16(status).expect("a status");
    let mut response = (status, body.to_string()).into_response();
    for (name, value) in headers {
        response
            .headers_mut()
            .insert(*name, value.parse().expect("a header"));
    }
    Script::Refuse(Box::new(response))
}

#[derive(Default)]
struct Record {
    paths: Vec<String>,
    calls: Vec<Value>,
    scripts: VecDeque<Script>,
    /// The scripts of the connections accepted.
    playing: Vec<JoinHandle<()>>,
}

type Shared = Arc<Mutex<Record>>;

pub(crate) struct StandIn {
    pub(crate) url: Url,
    record: Shared,
}

impl StandIn {
    /// Listens on a free port, and plays `scripts` in turn, one a
    /// connection. A connection past the last of them is refused.
    pub(crate) async fn start(scripts: Vec<Script>) -> Self {
        let record = Arc::new(Mutex::new(Record {
            scripts: scripts.into(),
            ..Record::default()
        }));
        let router = Router::new()
            .route("/api/v3/time", get(time))
            .route("/ws-api/v3", any(connection))
            .fallback(async |State(record): State<Shared>, request: Request| {
                note(&record, &request);
                StatusCode::NOT_FOUND
            })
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

    /// Every path asked for so far.
    pub(crate) fn paths(&self) -> Vec<String> {
        self.record.lock().expect("the record").paths.clone()
    }

    /// Every call made so far, as it came.
    pub(crate) fn calls(&self) -> Vec<Value> {
        self.record.lock().expect("the record").calls.clone()
    }

    /// Returns once every script has been played to its end, and fails as
    /// the first of them that failed. One that holds its connection open
    /// ends once the test has let go of it.
    pub(crate) async fn played(&self) {
        let playing = {
            let mut record = self.record.lock().expect("the record");
            assert!(record.scripts.is_empty(), "a connection was never made");
            std::mem::take(&mut record.playing)
        };
        for script in playing {
            if let Err(failed) = timeout(BOUND, script).await.expect("in time") {
                std::panic::resume_unwind(failed.into_panic());
            }
        }
    }
}

/// Fails a test that did not wait for its scripts.
impl Drop for StandIn {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let record = self.record.lock().expect("the record");
            assert!(record.playing.is_empty(), "a script was not waited for");
        }
    }
}

/// The stand-in's time.
pub(crate) fn exchange_ms() -> TimestampMs {
    now_utc_ms() + AHEAD_MS
}

fn note(record: &Shared, request: &Request) {
    let path = request.uri().path().to_string();
    record.lock().expect("the record").paths.push(path);
}

async fn time(State(record): State<Shared>, request: Request) -> Response {
    note(&record, &request);
    axum::Json(json!({ "serverTime": exchange_ms() })).into_response()
}

async fn connection(
    State(record): State<Shared>,
    upgrade: WebSocketUpgrade,
    request: Request,
) -> Response {
    note(&record, &request);
    let script = record.lock().expect("the record").scripts.pop_front();
    match script {
        Some(Script::Play(play)) => {
            let (opened, socket) = oneshot::channel();
            let played = record.clone();
            let script = tokio::spawn(async move {
                let socket = socket.await.expect("a connection");
                play(Session { socket, record }).await;
            });
            played.lock().expect("the record").playing.push(script);
            upgrade.on_upgrade(async move |socket| {
                let _ = opened.send(socket);
            })
        }
        Some(Script::Refuse(response)) => *response,
        None => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

/// One connection, as the stand-in plays it.
pub(crate) struct Session {
    socket: WebSocket,
    record: Shared,
}

impl Session {
    /// The next call made on the connection.
    pub(crate) async fn call(&mut self) -> Value {
        loop {
            match timeout(BOUND, self.socket.recv()).await.expect("in time") {
                Some(Ok(Message::Text(text))) => {
                    let call: Value = serde_json::from_str(text.as_str()).expect("a call");
                    self.record
                        .lock()
                        .expect("the record")
                        .calls
                        .push(call.clone());
                    return call;
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                other => panic!("a call, not {other:?}"),
            }
        }
    }

    pub(crate) async fn send(&mut self, frame: &Value) {
        self.socket
            .send(Message::Text(frame.to_string().into()))
            .await
            .expect("a frame sent");
    }

    /// Answers `call` with `status` and `answer`'s fields.
    pub(crate) async fn answer(&mut self, call: &Value, status: u16, answer: Value) {
        let mut frame = json!({ "id": call["id"], "status": status, "rateLimits": [] });
        for (name, value) in answer.as_object().expect("fields") {
            frame[name] = value.clone();
        }
        self.send(&frame).await;
    }

    /// Takes the next call as a subscription, and accepts it as
    /// `subscription`.
    pub(crate) async fn subscribe(&mut self, subscription: i64) {
        let call = self.call().await;
        self.answer(
            &call,
            200,
            json!({ "result": { "subscriptionId": subscription } }),
        )
        .await;
    }

    /// Pushes `event` under `subscription`.
    pub(crate) async fn event(&mut self, subscription: i64, event: Value) {
        self.send(&json!({ "subscriptionId": subscription, "event": event }))
            .await;
    }

    /// Closes the connection with a close frame.
    pub(crate) async fn close(mut self) {
        let _ = self.socket.send(Message::Close(None)).await;
        self.gone().await;
    }

    /// Holds the connection open until its other end goes, and says whether
    /// it said goodbye with a close frame.
    pub(crate) async fn gone(&mut self) -> bool {
        loop {
            match timeout(BOUND, self.socket.recv()).await.expect("in time") {
                Some(Ok(Message::Close(_))) => return true,
                Some(Ok(_)) => {}
                Some(Err(_)) | None => return false,
            }
        }
    }
}
