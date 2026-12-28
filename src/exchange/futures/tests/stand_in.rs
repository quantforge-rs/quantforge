//! A venue's futures played on this machine: for the gateway's tests and an
//! adapter's, and for the policy tests (`tests/policy/routes.rs`), which
//! compile this file too, so it names nothing of the crate.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde_json::{Value, json};
use url::Url;

/// The time its clock always reads: 2027-01-15T08:00:20Z.
const SERVER_MS: i64 = 1_800_000_020_000;

/// One request a [`StandIn`] took.
#[derive(Clone, Debug)]
pub(crate) struct Taken {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) query: String,
    pub(crate) api_key: String,
}

/// What a [`StandIn`] answers: a status, headers and a body.
pub(crate) type Answer = (u16, Vec<(&'static str, &'static str)>, Value);

/// A venue's futures played on this machine: it answers each request as it
/// is told, and keeps what it took.
pub(crate) struct StandIn {
    pub(crate) url: Url,
    taken: Arc<Mutex<Vec<Taken>>>,
}

impl StandIn {
    pub(crate) async fn answering(
        answer: impl Fn(&Taken) -> Answer + Clone + Send + Sync + 'static,
    ) -> Self {
        let taken: Arc<Mutex<Vec<Taken>>> = Arc::default();
        let log = taken.clone();
        let router = Router::new().fallback(move |request: Request| {
            let (log, answer) = (log.clone(), answer.clone());
            async move {
                let request = Taken {
                    method: request.method().to_string(),
                    path: request.uri().path().to_string(),
                    query: request.uri().query().unwrap_or_default().to_string(),
                    api_key: request
                        .headers()
                        .get("X-MBX-APIKEY")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or_default()
                        .to_string(),
                };
                let (status, headers, body) = answer(&request);
                log.lock().expect("the log").push(request);
                let status = StatusCode::from_u16(status).expect("a status");
                let mut response = (status, body.to_string()).into_response();
                for (name, value) in headers {
                    response
                        .headers_mut()
                        .insert(name, value.parse().expect("a header value"));
                }
                response
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a listener");
        let address = listener.local_addr().expect("its address");
        tokio::spawn(async move { axum::serve(listener, router).await });
        Self {
            url: Url::parse(&format!("http://{address}/")).expect("a url"),
            taken,
        }
    }

    /// One whose balances name the account that each API key opens, as
    /// `accounts` pairs them.
    pub(crate) async fn of(accounts: &'static [(&'static str, &'static str)]) -> Self {
        Self::answering(move |request| {
            if request.path.ends_with("/time") {
                return (200, Vec::new(), json!({ "serverTime": SERVER_MS }));
            }
            match accounts.iter().find(|(key, _)| *key == request.api_key) {
                Some((_, alias)) => {
                    let balances = json!([{ "accountAlias": alias, "asset": "USDT" }]);
                    (200, Vec::new(), balances)
                }
                None => {
                    let refusal = json!({ "code": -2015, "msg": "Invalid API-key." });
                    (401, Vec::new(), refusal)
                }
            }
        })
        .await
    }

    pub(crate) fn taken(&self) -> Vec<Taken> {
        self.taken.lock().expect("the log").clone()
    }

    /// The method and path of each request it took.
    pub(crate) fn paths(&self) -> Vec<String> {
        self.taken()
            .into_iter()
            .map(|request| format!("{} {}", request.method, request.path))
            .collect()
    }
}
