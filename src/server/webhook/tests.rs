//! The webhook route in process, over an inbox a test scripts: here, the
//! inbox and what is refused before it is asked; what the inbox's answers
//! are answered with and a delivery that is not recorded in time in
//! `answers`; and what the route logs in `logs`. The route over a real
//! store, behind a real edge, is `tests/webhook/`. A literal venue name
//! lives in this file only: `tests/exchange_boundary.rs` reads the others
//! as code.

mod answers;
mod logs;

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};

use reqwest::header::{ALLOW, RETRY_AFTER};
use serde_json::{Value, json};

use super::*;
use crate::model::execution::{ExecutionScope, SignalRecord};
use crate::model::futures::{ExternalSignal, OwnerTag, ProfileIdentity, SignalRefusal};
use crate::model::{AccountRef, Category, Environment, Venue, VenueAccountId};

/// 2026-10-20T00:00:05Z, when the tests' alerts fired.
const FIRED_MS: i64 = 1_792_454_405_000;

const TOKEN: &str = "kept-to-the-first-profile-alone-abcdefgh";
const SUBJECT: &str = "CN=TradingView Webhooks,O=TradingView\\, Inc.,L=Westerville,ST=Ohio,C=US";

fn profile() -> ProfileId {
    ProfileId::new("main").expect("a profile id")
}

fn scope() -> ExecutionScope {
    let account = VenueAccountId::issued("12345").expect("an account id");
    let identity = ProfileIdentity::new(
        profile(),
        AccountRef::new(Venue::Binance, Environment::Demo, account).expect("an account"),
        Category::Linear,
        OwnerTag::new("k3x9p2").expect("an owner tag"),
    );
    ExecutionScope::of_profile(&identity.expect("an identity"))
}

/// An alert's body, as the `entry-long-with-stop` template renders it.
fn entry() -> Value {
    json!({
        "version": 1,
        "kind": "entry",
        "profile": "main",
        "source": "trend",
        "ticker": "SOLUSDT.P",
        "side": "long",
        "bar_time": "2026-10-20T00:00:00Z",
        "fire_time": "2026-10-20T00:00:05Z",
        "price": "234.23",
        "stop": "200.00",
    })
}

const ENTRY_ID: &str = "trend:entry:long:SOLUSDT.P:2026-10-20T00:00:00Z";

/// What a scripted inbox answers a delivery with.
type Answer = dyn Fn(&ExternalSignal, &str) -> Result<Delivered, InboxError> + Send + Sync;

/// An inbox that answers as its test says, and counts what it is asked.
struct Scripted {
    answer: Box<Answer>,
    asked: AtomicUsize,
    took: Duration,
}

impl Scripted {
    fn answering(
        answer: impl Fn(&ExternalSignal, &str) -> Result<Delivered, InboxError> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            answer: Box::new(answer),
            asked: AtomicUsize::new(0),
            took: Duration::ZERO,
        })
    }

    /// An inbox that records every delivery as `received`.
    fn recording() -> Arc<Self> {
        Self::answering(|signal, payload| Ok(recorded(signal, payload, Delivery::New)))
    }

    /// The same inbox, each of whose answers takes `took`, whatever the
    /// delivery's deadline.
    fn slow(took: Duration) -> Arc<Self> {
        Arc::new(Self {
            answer: Box::new(|signal, payload| Ok(recorded(signal, payload, Delivery::New))),
            asked: AtomicUsize::new(0),
            took,
        })
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

impl SignalInbox for Scripted {
    fn deliver(
        &self,
        routed: &ProfileId,
        signal: &ExternalSignal,
        payload: &str,
        _deadline: Instant,
    ) -> Result<Delivered, InboxError> {
        assert_eq!(routed, &profile(), "the profile the URL selected");
        self.asked.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(self.took);
        (self.answer)(signal, payload)
    }
}

fn recorded(signal: &ExternalSignal, payload: &str, delivery: Delivery) -> Delivered {
    let record = SignalRecord::received(scope(), signal.clone(), payload, FIRED_MS + 2_000);
    Delivered {
        delivery,
        record: record.expect("a signal record"),
    }
}

fn routes() -> WebhookRoutes {
    WebhookRoutes::new()
        .with(profile(), TOKEN)
        .expect("a route")
}

/// Serves `inbox`'s deliveries within `limits` on a free loopback port for
/// the rest of the test.
async fn start(inbox: Arc<Scripted>, limits: WebhookLimits) -> (SocketAddr, Webhooks) {
    let webhooks = Webhooks::new(inbox, routes(), EdgeRule::tradingview(), limits);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
    let address = listener.local_addr().expect("its address");
    tokio::spawn(serve_webhooks(
        listener,
        webhooks.clone(),
        std::future::pending(),
    ));
    (address, webhooks)
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        // Far past any budget a test gives a listener.
        .timeout(Duration::from_secs(30))
        .build()
        .expect("an HTTP client")
}

/// A delivery of `body` to `token`'s address, as the edge forwards one.
fn delivery(address: SocketAddr, token: &str, body: &Value) -> reqwest::RequestBuilder {
    client()
        .post(format!("http://{address}/hooks/{token}"))
        .header(EdgeRule::SUBJECT_HEADER, SUBJECT)
        .json(body)
}

/// The status and the body of an answer.
async fn answered(request: reqwest::RequestBuilder) -> (u16, Value) {
    let response = request.send().await.expect("an answer");
    let status = response.status().as_u16();
    (status, response.json().await.expect("a JSON body"))
}

fn refusal(body: &Value) -> (&str, &str) {
    let error = &body["error"];
    (
        error["code"].as_str().expect("a code"),
        error["message"].as_str().expect("a message"),
    )
}

#[tokio::test]
async fn a_verified_delivery_to_a_profiles_address_is_recorded_and_answered_with_its_receipt() {
    let inbox = Scripted::recording();
    let (address, webhooks) = start(Arc::clone(&inbox), WebhookLimits::default()).await;
    let response = delivery(address, TOKEN, &entry())
        .send()
        .await
        .expect("an answer");
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()[CACHE_CONTROL.as_str()], "no-store");
    let receipt: Value = response.json().await.expect("a receipt");
    assert_eq!(
        receipt,
        json!({"version": 1, "signal_id": ENTRY_ID, "state": "received"})
    );
    assert_eq!(inbox.asked(), 1);
    let counted = DeliveryCounts {
        recorded: 1,
        ..DeliveryCounts::default()
    };
    assert_eq!(webhooks.counts(), counted);
    // The edge's check carries no certificate.
    let health = client().get(format!("http://{address}/healthz"));
    let health = health.send().await.expect("an answer");
    assert_eq!(health.status(), 200);
    assert_eq!(health.text().await.expect("text"), "ok");
}

#[tokio::test]
async fn a_delivery_its_edge_did_not_verify_is_refused_before_its_address_is_read() {
    let inbox = Scripted::recording();
    let (address, webhooks) = start(Arc::clone(&inbox), WebhookLimits::default()).await;
    let url = |token: &str| format!("http://{address}/hooks/{token}");
    let other = "CN=TradingView Webhooks,O=Someone Else,C=US";
    let unverified = [
        // No edge in front of it.
        client().post(url(TOKEN)).json(&entry()),
        // A verified certificate of another sender.
        client()
            .post(url(TOKEN))
            .header(EdgeRule::SUBJECT_HEADER, other)
            .json(&entry()),
        // A header of the sender's own beside the edge's.
        client()
            .post(url(TOKEN))
            .header(EdgeRule::SUBJECT_HEADER, SUBJECT)
            .header(EdgeRule::SUBJECT_HEADER, SUBJECT)
            .json(&entry()),
        // What other edges name theirs.
        client()
            .post(url(TOKEN))
            .header("x-amzn-mtls-clientcert-subject", SUBJECT)
            .header("x-ssl-client-s-dn", SUBJECT)
            .header("x-ssl-client-verify", "SUCCESS")
            .json(&entry()),
        // A wrong address learns no more than a right one.
        client().post(url("no-profile-has-this-token-abcdefghijklmnop")),
    ];
    let refused = unverified.len() as u64;
    for request in unverified {
        let (status, body) = answered(request).await;
        assert_eq!(status, 403, "{body}");
        let (code, message) = refusal(&body);
        assert_eq!(code, "forbidden");
        assert_eq!(
            message,
            "this listener takes the deliveries its TLS edge verified, and this one carries no \
             verified certificate of its sender"
        );
    }
    assert_eq!(inbox.asked(), 0);
    let counted = DeliveryCounts {
        unverified: refused,
        ..DeliveryCounts::default()
    };
    assert_eq!(webhooks.counts(), counted);
}

#[tokio::test]
async fn an_address_of_no_profile_is_refused_and_never_said_back() {
    let inbox = Scripted::recording();
    let (address, webhooks) = start(Arc::clone(&inbox), WebhookLimits::default()).await;
    let nearly = &TOKEN[..TOKEN.len() - 1];
    let wrong = [
        nearly,
        "main",
        "no-profile-has-this-token-abcdefghijklmnop",
        "%6Bept",
    ];
    // A failure names which of them it was, and never the address itself.
    for (at, address_of_none) in wrong.into_iter().enumerate() {
        let (status, body) = answered(delivery(address, address_of_none, &entry())).await;
        assert_eq!(status, 404, "address {at}");
        assert_eq!(
            refusal(&body),
            ("not_found", "no webhook answers at this address")
        );
        let said_back = body.to_string().contains(address_of_none);
        assert!(!said_back, "address {at} is said back");
    }
    assert_eq!(webhooks.counts().unknown_route, 4);
    // Paths that are no delivery's, and a method a delivery's does not take.
    for path in [
        "/",
        "/hooks",
        "/hooks/",
        &format!("/hook/{TOKEN}"),
        "/v1/markets",
    ] {
        let request = client()
            .post(format!("http://{address}{path}"))
            .header(EdgeRule::SUBJECT_HEADER, SUBJECT);
        let (status, body) = answered(request).await;
        assert_eq!(status, 404, "{path}");
        assert!(!body.to_string().contains(TOKEN), "{body}");
    }
    let wrong = client()
        .get(format!("http://{address}/hooks/{TOKEN}"))
        .header(EdgeRule::SUBJECT_HEADER, SUBJECT);
    let response = wrong.send().await.expect("an answer");
    assert_eq!(response.status(), 405);
    assert_eq!(response.headers()[ALLOW.as_str()], "POST");
    let body: Value = response.json().await.expect("a JSON body");
    assert_eq!(refusal(&body).0, "method_not_allowed");
    assert!(!body.to_string().contains(TOKEN), "{body}");
    assert_eq!(inbox.asked(), 0);
}

#[tokio::test]
async fn a_body_that_is_not_a_signal_is_refused_with_everything_wrong_with_it() {
    let inbox = Scripted::recording();
    let (address, webhooks) = start(Arc::clone(&inbox), WebhookLimits::default()).await;
    // A credential, a quantity and a price as a number: none is a signal's.
    let mut body = entry();
    body["api_key"] = json!("never-a-signals-member");
    body["quantity"] = json!("5");
    body["price"] = json!(234.23);
    let (status, answer) = answered(delivery(address, TOKEN, &body)).await;
    assert_eq!(status, 400);
    let (code, message) = refusal(&answer);
    assert_eq!(code, "invalid_request");
    assert!(
        message.starts_with("the body is not a version 1 signal: "),
        "{message}"
    );
    for member in ["price", "api_key", "quantity"] {
        assert!(message.contains(member), "{message}");
    }
    // Text that is not JSON, as a message without a template is sent.
    let text = client()
        .post(format!("http://{address}/hooks/{TOKEN}"))
        .header(EdgeRule::SUBJECT_HEADER, SUBJECT)
        .body("BTCUSDT crossed 100000");
    assert_eq!(answered(text).await.0, 400);
    // A byte more than a signal's size is not read as one, whatever it is.
    let mut large = entry();
    large["source"] = json!("a".repeat(MAX_SIGNAL_BYTES));
    let (status, answer) = answered(delivery(address, TOKEN, &large)).await;
    assert_eq!(status, 400);
    assert_eq!(
        refusal(&answer).1,
        "the body is not a signal: it is over 4096 bytes, or did not arrive whole"
    );
    assert_eq!(inbox.asked(), 0);
    assert_eq!(webhooks.counts().invalid, 3);
}

#[tokio::test]
async fn one_delivery_more_than_an_address_takes_in_a_minute_is_refused_with_the_limit() {
    let inbox = Scripted::recording();
    let limits = WebhookLimits {
        max_deliveries_per_min: 2,
        ..WebhookLimits::default()
    };
    let (address, webhooks) = start(Arc::clone(&inbox), limits).await;
    for _ in 0..2 {
        assert_eq!(answered(delivery(address, TOKEN, &entry())).await.0, 200);
    }
    let response = delivery(address, TOKEN, &entry())
        .send()
        .await
        .expect("an answer");
    assert_eq!(response.status(), 429);
    assert_eq!(response.headers()[RETRY_AFTER.as_str()], "30");
    let body: Value = response.json().await.expect("a JSON body");
    assert_eq!(
        body["error"],
        json!({
            "code": "rate_limited",
            "message": "this request is one more than the 2 deliveries this address takes in a \
                        minute; ask again in 30 s",
            "limit": {"name": "max_deliveries_per_min", "value": 2},
        })
    );
    assert_eq!(inbox.asked(), 2);
    // A refused delivery of an unknown address takes no profile's turn.
    let stranger = delivery(
        address,
        "no-profile-has-this-token-abcdefghijklmnop",
        &entry(),
    );
    assert_eq!(answered(stranger).await.0, 404);
    assert_eq!(webhooks.counts().rate_limited, 1);
}
