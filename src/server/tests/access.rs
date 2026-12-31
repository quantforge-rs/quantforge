//! Who a server answers. One handed a token refuses every request without
//! it, whatever the request asks, and answers a probe all the same; one
//! handed a policy that knows a token and refuses it answers `forbidden`
//! in the policy's words. The policies written for these tests are here:
//! `markets` hands a server one that keeps a symbol's bars from its
//! callers, and holds what a policy is asked to the port's words,
//! `segments` holds a range to the segments its answer names and a
//! segment's answer to who may keep it, and `live::access` has the
//! stream's sessions.

mod markets;
mod segments;

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use reqwest::Method;
use reqwest::header::{AUTHORIZATION, WWW_AUTHENTICATE};
use tokio_tungstenite::tungstenite;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use super::jobs::{Admitting, jobs_of, runtime};
use super::*;
use crate::ports::{Access, AccessDenied, AccessPolicy, StaticToken};
use crate::protocol::ContentHash;
use crate::server::selection::named;

/// The token the tests' server takes.
pub(super) const TOKEN: &str = "the-servers-own";

/// What a request without a token is told, and one with another's.
const NO_TOKEN: &str = "this server takes a token, and the request carries none";
const UNKNOWN: &str = "the token is unknown to this server or has expired";

/// The policy of a server started with [`TOKEN`].
pub(super) fn token_only() -> Arc<dyn AccessPolicy> {
    Arc::new(StaticToken::new(TOKEN).expect("a token"))
}

/// Keeps one symbol's bars from every caller while it is armed, on every
/// surface, and takes no token: the policy of an entitlement layer, in
/// small.
pub(super) struct Without {
    symbol: &'static str,
    armed: AtomicBool,
}

impl Without {
    pub(super) fn symbol(symbol: &'static str) -> Arc<Self> {
        Arc::new(Self {
            symbol,
            armed: AtomicBool::new(true),
        })
    }

    /// Whether it keeps the symbol from now on, or lets go of it.
    pub(super) fn keeps(&self, armed: bool) {
        self.armed.store(armed, Ordering::SeqCst);
    }

    /// What a caller that asks for the symbol is told.
    pub(super) fn reason(&self) -> String {
        format!("this caller's plan holds no bars of {}", self.symbol)
    }
}

impl AccessPolicy for Without {
    fn check(&self, _token: Option<&str>, access: &Access<'_>) -> Result<(), AccessDenied> {
        let kept = self.armed.load(Ordering::SeqCst)
            && access
                .market()
                .is_some_and(|market| market.symbol.as_str() == self.symbol);
        if kept {
            return Err(AccessDenied::forbidden(self.reason()));
        }
        Ok(())
    }
}

/// Lets everyone in, and keeps what it was asked, each with the token that
/// came.
#[derive(Default)]
pub(super) struct Recording {
    asked: Mutex<Vec<(Option<String>, String)>>,
}

impl Recording {
    /// What it was asked since it was last read.
    pub(super) fn taken(&self) -> Vec<(Option<String>, String)> {
        std::mem::take(&mut self.asked.lock().expect("what was asked"))
    }
}

impl AccessPolicy for Recording {
    fn check(&self, token: Option<&str>, access: &Access<'_>) -> Result<(), AccessDenied> {
        let what = match access {
            Access::Server => "server".to_string(),
            Access::Subscribe { market } => format!("subscribe {}", named(market)),
            Access::History {
                market,
                start_open_ms,
                end_open_ms,
            } => format!("history {} {start_open_ms} {end_open_ms}", named(market)),
            Access::Job {
                kind,
                market,
                start_open_ms,
                end_open_ms,
            } => format!("job {kind} {} {start_open_ms} {end_open_ms}", named(market)),
        };
        let asked = (token.map(str::to_string), what);
        self.asked.lock().expect("what was asked").push(asked);
        Ok(())
    }
}

/// Knows [`TOKEN`], and lets it do nothing.
pub(super) struct Lapsed;

/// What a caller with a lapsed token is told.
pub(super) const LAPSED: &str = "this token's plan has ended";

impl AccessPolicy for Lapsed {
    fn check(&self, token: Option<&str>, _access: &Access<'_>) -> Result<(), AccessDenied> {
        match token {
            None => Err(AccessDenied::MissingToken),
            Some(TOKEN) => Err(AccessDenied::forbidden(LAPSED)),
            Some(_) => Err(AccessDenied::UnknownToken),
        }
    }
}

/// A bed holding an hour of Spot `1m` bars from `T` of each of `symbols`.
pub(super) fn hour_of(symbols: &[&str]) -> Bed {
    let bed = Bed::new();
    let candles: Vec<Candle> = (0..60).map(|i| candle(T + i * MINUTE, "1", None)).collect();
    for symbol in symbols {
        bed.store
            .upsert_candles(
                &market_of(VENUE, Category::Spot, symbol, Interval::M1),
                &candles,
            )
            .expect("the candles");
    }
    bed
}

/// Serves `bed`, its job routes on `worker`, to the callers `access` lets
/// in.
pub(super) async fn behind<W: JobWorker + 'static>(
    bed: &Bed,
    worker: W,
    access: Arc<dyn AccessPolicy>,
) -> (SocketAddr, Jobs) {
    let jobs = jobs_of(bed, worker, DEFAULT_MAX_SPAN_BARS);
    let live = LiveBars::new(bed.server_store(), LiveLimits::default());
    let address = start_behind(bed.history(), jobs.clone(), live, access).await;
    (address, jobs)
}

/// `method path`, with `authorization` as its header where one is given.
pub(super) async fn ask(
    address: SocketAddr,
    method: &Method,
    path: &str,
    authorization: Option<&str>,
) -> reqwest::Response {
    let mut request = client().request(method.clone(), format!("http://{address}{path}"));
    if let Some(authorization) = authorization {
        request = request.header(AUTHORIZATION, authorization);
    }
    request.send().await.expect("a response")
}

/// A path of every route the server has under a version, with what it
/// answers no route for, each with a method: none of them well formed
/// beyond that.
fn every_route() -> Vec<(Method, String)> {
    let hash = ContentHash::sha256([7; 32]);
    let job = "0".repeat(32);
    let under = |rest: &str| format!("/v1/backtests/{job}{rest}");
    vec![
        (Method::GET, "/version".to_string()),
        (Method::GET, "/v1/markets".to_string()),
        (Method::GET, "/v1/candles".to_string()),
        (Method::GET, format!("/v1/segments/{hash}")),
        (Method::GET, "/v1/runtime".to_string()),
        (Method::PUT, format!("/v1/bundles/{hash}")),
        (Method::POST, "/v1/backtests".to_string()),
        (Method::GET, "/v1/backtests".to_string()),
        (Method::GET, under("")),
        (Method::POST, under("/cancel")),
        (Method::GET, under("/logs")),
        (Method::GET, under("/result")),
        (Method::GET, under("/result/metrics.json")),
        (Method::GET, under("/provenance")),
        (Method::POST, under("/rerun")),
        // What no route answers: no path, no version, no method.
        (Method::GET, "/nope".to_string()),
        (Method::GET, "/v9/candles".to_string()),
        (Method::POST, "/v1/markets".to_string()),
        (Method::DELETE, "/version".to_string()),
    ]
}

#[tokio::test]
async fn a_server_with_a_token_refuses_every_request_without_it_whatever_it_asks() {
    let bed = hour_of(&["BTCUSDT"]);
    let (address, _jobs) = behind(&bed, Admitting(runtime("3.12")), token_only()).await;
    let theirs = format!("Bearer {TOKEN}");
    for (method, path) in every_route() {
        let what = format!("{method} {path}");
        // No token, a proxy's user and password alone, and an empty one.
        for sent in [None, Some("Basic cmVhZGVyOnBhc3M="), Some("Bearer ")] {
            let response = ask(address, &method, &path, sent).await;
            assert_eq!(
                header(&response, WWW_AUTHENTICATE),
                Some("Bearer"),
                "{what}"
            );
            let (status, code, message) = refusal(response).await;
            assert_eq!((status, code.as_str()), (401, "unauthorized"), "{what}");
            assert_eq!(message, NO_TOKEN, "{what} with {sent:?}");
        }
        // Another token, and the server's own under another scheme.
        for sent in ["Bearer not-the-servers", &format!("Bearer {TOKEN}x")] {
            let response = ask(address, &method, &path, Some(sent)).await;
            assert_eq!(
                header(&response, WWW_AUTHENTICATE),
                Some("Bearer"),
                "{what}"
            );
            let (status, code, message) = refusal(response).await;
            assert_eq!((status, code.as_str()), (401, "unauthorized"), "{what}");
            assert_eq!(message, UNKNOWN, "{what}");
        }
        // Its own token: whatever the request is answered, it is let in.
        for sent in [theirs.clone(), format!("bearer   {TOKEN}")] {
            let response = ask(address, &method, &path, Some(&sent)).await;
            let status = response.status().as_u16();
            assert!(![401, 403].contains(&status), "{what}: {status}");
            assert_eq!(header(&response, WWW_AUTHENTICATE), None, "{what}");
        }
    }
}

#[tokio::test]
async fn a_server_with_a_token_answers_what_its_token_asks_as_one_without_does() {
    let bed = hour_of(&["BTCUSDT"]);
    let (address, _jobs) = behind(&bed, Admitting(runtime("3.12")), token_only()).await;
    let theirs = format!("Bearer {TOKEN}");
    let (open, _open_jobs) = behind(&bed, Admitting(runtime("3.12")), Arc::new(AllowAll)).await;
    let range = format!(
        "/v1/candles?exchange={}&symbol=BTCUSDT&interval=1m&start_open_ms={T}&end_open_ms={}",
        VENUE.as_str(),
        T + 59 * MINUTE
    );
    for (method, path) in [
        (Method::GET, "/version"),
        (Method::GET, "/v1/markets"),
        (Method::GET, range.as_str()),
        (Method::GET, "/v1/runtime"),
        (Method::GET, "/v1/backtests"),
        (Method::GET, "/nope"),
        (Method::GET, "/v9/candles"),
        (Method::POST, "/v1/markets"),
    ] {
        let let_in = ask(address, &method, path, Some(&theirs)).await;
        let anyone = ask(open, &method, path, None).await;
        assert_eq!(let_in.status(), anyone.status(), "{method} {path}");
        assert_eq!(
            let_in.text().await.expect("a body"),
            anyone.text().await.expect("a body"),
            "{method} {path}"
        );
    }
}

#[tokio::test]
async fn a_probe_is_answered_without_a_token_and_says_nothing_but_that_the_server_runs() {
    let (address, _jobs) = behind(&Bed::new(), NoRuntime, token_only()).await;
    for sent in [None, Some("Bearer not-the-servers")] {
        for method in [Method::GET, Method::HEAD] {
            let response = ask(address, &method, "/healthz", sent).await;
            assert_eq!(response.status(), 200, "{method} with {sent:?}");
            assert_eq!(header(&response, WWW_AUTHENTICATE), None);
        }
    }
    let answered = ask(address, &Method::GET, "/healthz", None).await;
    assert_eq!(answered.text().await.expect("a body"), "ok");
    // Another method is refused as on any server, and not for its token.
    let response = ask(address, &Method::POST, "/healthz", None).await;
    let (status, code, _) = refusal(response).await;
    assert_eq!((status, code.as_str()), (405, "method_not_allowed"));
}

#[tokio::test]
async fn a_jobs_log_stream_is_not_opened_without_the_token() {
    let bed = Bed::new();
    let (address, _jobs) = behind(&bed, NoRuntime, token_only()).await;
    let url = format!("ws://{address}/v1/backtests/{}/logs", "0".repeat(32));
    let open = |authorization: Option<String>| {
        let mut request = url.as_str().into_client_request().expect("a request");
        if let Some(authorization) = authorization {
            let value = authorization.parse().expect("a header's value");
            request.headers_mut().insert(AUTHORIZATION, value);
        }
        tokio_tungstenite::connect_async(request)
    };
    for sent in [None, Some("Bearer not-the-servers".to_string())] {
        match open(sent.clone()).await {
            Err(tungstenite::Error::Http(response)) => {
                assert_eq!(response.status(), 401, "{sent:?}");
            }
            other => panic!("opened, or failed otherwise, with {sent:?}: {other:?}"),
        }
    }
    // With it, the request is read: the server holds no such job.
    match open(Some(format!("Bearer {TOKEN}"))).await {
        Err(tungstenite::Error::Http(response)) => assert_eq!(response.status(), 404),
        other => panic!("a stream of a job no one submitted: {other:?}"),
    }
}

#[tokio::test]
async fn a_token_a_policy_knows_and_refuses_is_forbidden_in_the_policys_words() {
    let (address, _jobs) = behind(&Bed::new(), NoRuntime, Arc::new(Lapsed)).await;
    for path in ["/version", "/v1/markets", "/nope"] {
        let known = ask(
            address,
            &Method::GET,
            path,
            Some(&format!("Bearer {TOKEN}")),
        )
        .await;
        assert_eq!(header(&known, WWW_AUTHENTICATE), None, "{path}");
        let (status, code, message) = refusal(known).await;
        assert_eq!((status, code.as_str()), (403, "forbidden"), "{path}");
        assert_eq!(message, LAPSED, "{path}");

        let unknown = ask(address, &Method::GET, path, Some("Bearer another")).await;
        let (status, code, message) = refusal(unknown).await;
        assert_eq!((status, code.as_str()), (401, "unauthorized"), "{path}");
        assert_eq!(message, UNKNOWN, "{path}");
    }
}
