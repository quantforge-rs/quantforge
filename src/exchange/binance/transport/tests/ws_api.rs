//! The WebSocket API's calls under the limits the REST requests are under:
//! one weight, one pause and one ban for both, whichever Binance announced
//! them on.

use super::super::super::socket::Limits;
use super::super::super::user_data::tests::stand_in::{Script, StandIn, play, refuse};
use super::*;

const SUBSCRIBE: &str = "userDataStream.subscribe.signature";

/// A transport that signs, at the stand-in that plays `scripts`, by the
/// test's clocks.
async fn at(scripts: Vec<Script>) -> (Transport, StandIn, Arc<Paused>) {
    let stand_in = StandIn::start(scripts).await;
    let paused = Paused::at(LOCAL_MS);
    let mut transport = Transport::new(&SPOT, stand_in.url.clone());
    transport.set_credentials(ApiCredentials {
        api_key: API_KEY.to_string(),
        secret: SECRET.to_string(),
    });
    transport.set_pause(paused.clone());
    (transport, stand_in, paused)
}

async fn subscribe(transport: &Transport) -> Result<Value, ExchangeError> {
    let mut socket = transport
        .connect("user data stream", Limits::BINANCE)
        .await?;
    transport.call(&mut socket, SUBSCRIBE).await
}

/// A connection whose one call is answered with `status` and `answer`.
fn answering(status: u16, answer: Value) -> Script {
    play(move |mut session| async move {
        let call = session.call().await;
        session.answer(&call, status, answer).await;
        session.gone().await;
    })
}

/// Binance's refusal under `code`, whose limit ends `pause_ms` after its own
/// clock's time.
fn limited(code: i64, message: &str, pause_ms: i64) -> Value {
    let server_time = 1_659_142_907_531_i64;
    json!({ "error": {
        "code": code,
        "msg": message,
        "data": { "serverTime": server_time, "retryAfter": server_time + pause_ms }
    } })
}

#[tokio::test]
async fn a_call_answered_429_or_418_holds_back_every_request_until_the_end_it_names() {
    for (status, says) in [
        (429, "no requests until "),
        (418, "binance has banned this ip until "),
    ] {
        let refusal = limited(-1003, "Too much request weight used.", 90_000);
        let (transport, stand_in, paused) = at(vec![answering(status, refusal)]).await;
        let refused = subscribe(&transport).await.expect_err("limited");
        assert_eq!(refused.kind(), ExchangeErrorKind::RateLimited, "{status}");
        let asked = stand_in.paths();

        // Neither a read, nor an order, nor another connection goes out.
        for held in [
            transport.send(klines()).await,
            transport.send(order()).await,
            subscribe(&transport).await,
        ] {
            let held = held.expect_err("held back");
            assert_eq!(held.kind(), ExchangeErrorKind::RateLimited, "{status}");
            assert!(held.to_string().contains(says), "{status}: {held}");
        }
        assert_eq!(stand_in.paths(), asked, "{status}: something was sent");
        assert!(paused.slept().is_empty(), "{status}");
        stand_in.played().await;
    }
}

#[tokio::test]
async fn an_upgrade_refused_with_a_ban_bans_every_request_too() {
    let (transport, stand_in, _) = at(vec![refuse(418, &[("retry-after", "130")], "")]).await;
    let refused = subscribe(&transport).await.expect_err("banned");
    assert_eq!(refused.kind(), ExchangeErrorKind::RateLimited);
    let asked = stand_in.paths();
    let held = transport.send(order()).await.expect_err("held back");
    assert!(
        held.to_string()
            .contains("binance has banned this ip until "),
        "{held}"
    );
    assert_eq!(stand_in.paths(), asked);
}

// The weight is the IP's, so what the WebSocket API counted holds back a
// REST read, and an order keeps its share.
#[tokio::test]
async fn the_weight_an_answer_states_counts_for_every_read_after_it() {
    let spent = json!({
        "result": { "subscriptionId": 0 },
        "rateLimits": [
            { "rateLimitType": "ORDERS", "interval": "SECOND", "intervalNum": 10,
              "limit": 50, "count": 1 },
            { "rateLimitType": "REQUEST_WEIGHT", "interval": "MINUTE", "intervalNum": 1,
              "limit": 6000, "count": 5400 }
        ]
    });
    let (transport, stand_in, paused) = at(vec![answering(200, spent)]).await;
    let subscribed = subscribe(&transport).await.expect("a subscription");
    assert_eq!(subscribed["subscriptionId"], 0);
    // Both go to a path the stand-in does not serve: what counts is when.
    transport.send(order()).await.expect_err("no such path");
    assert!(paused.slept().is_empty(), "an order waited");
    transport.send(klines()).await.expect_err("no such path");
    assert_eq!(paused.slept().len(), 1, "{:?}", paused.slept());
    assert_eq!(
        stand_in.paths(),
        [
            "/api/v3/time",
            "/ws-api/v3",
            "/api/v3/order",
            "/api/v3/klines"
        ]
    );
    stand_in.played().await;
}

// A call waits for its turn under a limit before it goes, which may take
// longer than a connection is allowed to stay silent: what it asks for is
// given that silence whole from when it went, not from when the connection
// was opened.
#[tokio::test]
async fn a_call_that_goes_long_after_its_connection_opened_has_its_answer_waited_for() {
    let late = play(|mut session| async move {
        let call = session.call().await;
        // Not at once: the answer has to be waited for.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let accepted = json!({ "result": { "subscriptionId": 7 } });
        session.answer(&call, 200, accepted).await;
        session.gone().await;
    });
    let (transport, stand_in, _) = at(vec![late]).await;
    let limits = Limits {
        silence: Duration::from_millis(1_000),
        ..Limits::BINANCE
    };
    let mut socket = transport
        .connect("user data stream", limits)
        .await
        .expect("a connection");
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    let subscribed = transport.call(&mut socket, SUBSCRIBE).await;
    assert_eq!(subscribed.expect("an answer")["subscriptionId"], 7);
    drop(socket);
    stand_in.played().await;
}

#[tokio::test]
async fn each_rest_host_calls_its_own_websocket_api() {
    for (rest, api) in [
        (
            "https://api.binance.com/",
            "wss://ws-api.binance.com/ws-api/v3",
        ),
        (
            "https://API-GCP.Binance.com./",
            "wss://ws-api.binance.com/ws-api/v3",
        ),
        (
            "https://api.binance.us/",
            "wss://ws-api.binance.us/ws-api/v3",
        ),
        (
            "https://testnet.binance.vision/",
            "wss://ws-api.testnet.binance.vision/ws-api/v3",
        ),
        (
            "https://demo-api.binance.com/",
            "wss://demo-ws-api.binance.com/ws-api/v3",
        ),
        // Any other host is a stand-in that serves both, on its own port and
        // under its own path, without the credentials in its URL.
        ("http://127.0.0.1:8080/", "ws://127.0.0.1:8080/ws-api/v3"),
        (
            "https://user:pass@proxy.example/binance",
            "wss://proxy.example/binance/ws-api/v3",
        ),
        (
            "https://api.binance.com.evil.example/",
            "wss://api.binance.com.evil.example/ws-api/v3",
        ),
    ] {
        let transport = Transport::new(&SPOT, Url::parse(rest).expect("a url"));
        let url = transport.ws_api_url("user data stream").expect("a url");
        assert_eq!(url.as_str(), api, "for {rest}");
    }
    let refused = Transport::new(&SPOT, Url::parse("ftp://127.0.0.1/").expect("a url"))
        .ws_api_url("user data stream")
        .expect_err("no websocket api");
    assert_eq!(
        refused.to_string(),
        "invalid request: a ftp base URL serves no user data stream: give an http or https one"
    );
}
