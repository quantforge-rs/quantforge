//! A futures line played on one port of this machine for one account: the
//! requests a step says it is to be sent, each with its answer, and the
//! account's stream, whose frames a test pushes and whose connection a
//! test closes. A request the step does not have next is kept as a fault,
//! and so is one that carries a key or a signature where it is to carry
//! none, or lacks one it is to carry.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::timeout;
use url::Url;

/// Long enough for anything on this machine to happen.
pub(crate) const BOUND: Duration = Duration::from_secs(20);

/// One request a step's venue is to be sent, and what it answers.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Asked {
    method: String,
    path: String,
    query: String,
    /// Signed with the account's key.
    signed: bool,
    /// Sent with the account's key and no signature.
    keyed: bool,
    status: u16,
    answer: Value,
}

enum Push {
    Frame(String),
    Close,
}

struct Shared {
    account: String,
    server_time_ms: i64,
    left: Mutex<VecDeque<Asked>>,
    wrong: Mutex<Vec<String>>,
    /// The path of every connection opened to the account's stream.
    opened: Mutex<Vec<String>>,
    /// The connection that is open, if one is.
    stream: Mutex<Option<mpsc::UnboundedSender<Push>>>,
}

pub(crate) struct AccountVenue {
    pub(crate) url: Url,
    shared: Arc<Shared>,
}

impl AccountVenue {
    /// Listens on a free port as the venue of `account`, whose clock reads
    /// `server_time_ms`.
    pub(crate) async fn start(account: &str, server_time_ms: i64) -> Self {
        let shared = Arc::new(Shared {
            account: account.to_string(),
            server_time_ms,
            left: Mutex::default(),
            wrong: Mutex::default(),
            opened: Mutex::default(),
            stream: Mutex::default(),
        });
        let router = Router::new()
            .route("/private/ws/{key}", any(connection))
            .route("/ws/{key}", any(connection))
            .fallback(rest)
            .with_state(shared.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a listener");
        let address = listener.local_addr().expect("an address");
        tokio::spawn(async move { axum::serve(listener, router).await });
        Self {
            url: Url::parse(&format!("http://{address}/")).expect("a url"),
            shared,
        }
    }

    /// What the venue is to be sent next, in this order, and nothing else.
    pub(crate) fn expect(&self, asked: VecDeque<Asked>) {
        *self.shared.left.lock().expect("the script") = asked;
    }

    /// What the venue was sent that it was not to be, and how many of the
    /// requests it was to be sent never came.
    pub(crate) fn faults(&self) -> (Vec<String>, usize) {
        let wrong = std::mem::take(&mut *self.shared.wrong.lock().expect("the mismatches"));
        (wrong, self.shared.left.lock().expect("the script").len())
    }

    /// The path of every connection opened to the account's stream.
    pub(crate) fn opened(&self) -> Vec<String> {
        self.shared.opened.lock().expect("the connections").clone()
    }

    /// Pushes `frame` on the connection that is open.
    pub(crate) fn push(&self, frame: &str) {
        let stream = self.shared.stream.lock().expect("the stream");
        let open = stream.as_ref().expect("an open connection");
        open.send(Push::Frame(frame.to_string()))
            .expect("a connection that takes a frame");
    }

    /// Closes the connection that is open, as Binance does.
    pub(crate) fn close(&self) {
        let open = self.shared.stream.lock().expect("the stream").take();
        let open = open.expect("an open connection");
        open.send(Push::Close)
            .expect("a connection that takes its close");
    }
}

async fn rest(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    let (status, body) = answer(&shared, &request);
    let status = StatusCode::from_u16(status).expect("a status");
    (status, body.to_string()).into_response()
}

fn answer(shared: &Shared, request: &Request) -> (u16, Value) {
    let (method, path) = (request.method().as_str(), request.uri().path());
    let query = request.uri().query().unwrap_or_default();
    if path.ends_with("/time") {
        return (200, json!({ "serverTime": shared.server_time_ms }));
    }
    // Asked once, as a route is opened: whose account the key opens.
    if path.ends_with("/balance") {
        return (
            200,
            json!([{ "accountAlias": shared.account, "asset": "USDT" }]),
        );
    }
    let mut wrong = shared.wrong.lock().expect("the mismatches");
    let Some(next) = shared.left.lock().expect("the script").pop_front() else {
        wrong.push(format!("an unexpected {method} {path}"));
        return (500, json!({}));
    };
    // A signed query ends with the receive window, the time and the
    // signature, which the step does not state.
    let params = match query.find("recvWindow=") {
        Some(0) => "",
        Some(at) => &query[..at - 1],
        None => query,
    };
    let due = (
        next.method.as_str(),
        next.path.as_str(),
        next.query.as_str(),
    );
    if (method, path, params) != due {
        wrong.push(format!(
            "{:?} was sent where {due:?} was due",
            (method, path, params)
        ));
    }
    let has_key = request.headers().contains_key("X-MBX-APIKEY");
    let has_signature = query.contains("signature=");
    if has_signature != next.signed || has_key != (next.signed || next.keyed) {
        wrong.push(format!(
            "{method} {path} came with a key: {has_key}, signed: {has_signature}"
        ));
    }
    (next.status, next.answer)
}

async fn connection(
    State(shared): State<Arc<Shared>>,
    upgrade: WebSocketUpgrade,
    request: Request,
) -> Response {
    let path = request.uri().path().to_string();
    shared.opened.lock().expect("the connections").push(path);
    let (push, pushed) = mpsc::unbounded_channel();
    *shared.stream.lock().expect("the stream") = Some(push);
    upgrade.on_upgrade(move |socket| play(socket, pushed))
}

/// Sends what a test pushes until it closes the connection, or until its
/// other end goes.
async fn play(mut socket: WebSocket, mut pushed: mpsc::UnboundedReceiver<Push>) {
    loop {
        tokio::select! {
            push = pushed.recv() => match push {
                Some(Push::Frame(frame)) => {
                    if socket.send(Message::Text(frame.into())).await.is_err() {
                        return;
                    }
                }
                Some(Push::Close) => {
                    let _ = socket.send(Message::Close(None)).await;
                    while let Ok(Some(Ok(_))) = timeout(BOUND, socket.recv()).await {}
                    return;
                }
                // The venue itself is gone: the test is over.
                None => return,
            },
            taken = socket.recv() => {
                if !matches!(taken, Some(Ok(_))) {
                    return;
                }
            }
        }
    }
}
