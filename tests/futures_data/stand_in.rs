//! A venue's futures played on this machine for a sync: one server that
//! answers a line's REST requests and takes its stream connections, each
//! in the order a case's script has them. A request or a connection that is
//! not the script's next is kept as a mismatch, and the test fails on it.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::extract::ws::{
    Message, WebSocket, WebSocketUpgrade, rejection::WebSocketUpgradeRejection,
};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::Value;
use url::Url;

/// One request a script's venue is to be sent, and what it answers.
#[derive(Clone, Debug, Deserialize)]
pub struct Asked {
    pub method: String,
    pub path: String,
    pub query: String,
    pub status: u16,
    pub answer: Value,
}

/// One connection a script's venue is to be asked for, the frames it
/// pushes on it, and whether it then `closes` it or `drops` it.
#[derive(Clone, Debug, Deserialize)]
pub struct Connection {
    pub asked: String,
    pub frames: Vec<String>,
    pub then: String,
}

/// One step of a script: a request, or a connection.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Step {
    Rest(Asked),
    Stream(Connection),
}

#[derive(Default)]
struct Script {
    left: Mutex<VecDeque<Step>>,
    wrong: Mutex<Vec<String>>,
}

impl Script {
    fn next(&self, came: &str) -> Option<Step> {
        let next = self.left.lock().expect("the script").pop_front();
        if next.is_none() {
            self.mismatch(format!("an unexpected {came}"));
        }
        next
    }

    fn mismatch(&self, what: String) {
        self.wrong.lock().expect("the mismatches").push(what);
    }
}

/// The venue, at `url`.
#[derive(Clone)]
pub struct StandIn {
    pub url: Url,
    script: Arc<Script>,
}

impl StandIn {
    pub async fn start() -> Self {
        let script = Arc::new(Script::default());
        let router = Router::new().fallback(take).with_state(script.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a listener");
        let address = listener.local_addr().expect("its address");
        tokio::spawn(async move { axum::serve(listener, router).await });
        Self {
            url: Url::parse(&format!("http://{address}/")).expect("a url"),
            script,
        }
    }

    /// Gives the venue the steps it is to be asked next.
    pub fn expect(&self, steps: Vec<Step>) {
        self.script.left.lock().expect("the script").extend(steps);
    }

    /// Fails where a step was not asked for, or something else was.
    pub fn assert_played(&self, name: &str) {
        let wrong = self.script.wrong.lock().expect("the mismatches").clone();
        assert!(wrong.is_empty(), "{name}: {wrong:?}");
        let left: Vec<Step> = self
            .script
            .left
            .lock()
            .expect("the script")
            .iter()
            .cloned()
            .collect();
        assert!(left.is_empty(), "{name}: steps never asked for: {left:?}");
    }
}

async fn take(
    State(script): State<Arc<Script>>,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let came = uri
        .path_and_query()
        .map(|at| at.to_string())
        .unwrap_or_default();
    if headers.contains_key("X-MBX-APIKEY") {
        script.mismatch(format!("{came} came with a key"));
    }
    match (upgrade, script.next(&format!("{method} {came}"))) {
        (Ok(upgrade), Some(Step::Stream(connection))) => {
            if connection.asked != came {
                script.mismatch(format!(
                    "{came} was opened where {} was due",
                    connection.asked
                ));
            }
            upgrade.on_upgrade(move |socket| play(socket, connection))
        }
        (Err(_), Some(Step::Rest(asked))) => {
            let sent = (method.as_str(), uri.path(), uri.query().unwrap_or_default());
            let due = (
                asked.method.as_str(),
                asked.path.as_str(),
                asked.query.as_str(),
            );
            if sent != due {
                script.mismatch(format!("{sent:?} was sent where {due:?} was due"));
            }
            let status = StatusCode::from_u16(asked.status).expect("a status");
            (status, asked.answer.to_string()).into_response()
        }
        (_, Some(step)) => {
            script.mismatch(format!("{method} {came} came where {step:?} was due"));
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        (_, None) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Pushes a connection's frames, then closes it, or lets it go without a
/// close.
async fn play(mut socket: WebSocket, connection: Connection) {
    for frame in connection.frames {
        if socket.send(Message::Text(frame.into())).await.is_err() {
            return;
        }
    }
    if connection.then == "closes" {
        let _ = socket.send(Message::Close(None)).await;
        // Until the client has answered the close, or gone.
        let patience = Duration::from_secs(10);
        while let Ok(Some(Ok(_))) = tokio::time::timeout(patience, socket.recv()).await {}
    }
}
