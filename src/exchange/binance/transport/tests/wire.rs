//! What the transport sends again, what it never does, and what goes on
//! the wire and into its errors.

use super::*;
use crate::exchange::FuturesGateway;
use crate::exchange::binance::futures::tests::LINEAR;
use crate::exchange::futures::tests::{StandIn, credentials};
use crate::model::{Category, Environment, Venue};

#[tokio::test]
async fn a_read_with_an_unknown_outcome_goes_three_times_at_most() {
    let unknown = Answer::error(
        500,
        -1000,
        "An unknown error occurred while processing the request.",
    );
    let (transport, server, paused) = start(vec![
        ("GET", "/api/v3/klines", unknown.clone()),
        ("GET", "/api/v3/klines", unknown.clone()),
        ("GET", "/api/v3/klines", unknown),
    ])
    .await;
    let error = transport.send(klines()).await.expect_err("unknown thrice");
    assert_eq!(error.kind(), ExchangeErrorKind::OutcomeUnknown);
    assert_eq!(paths(&server).len(), 3);
    assert_eq!(paused.slept(), [500, 1_000]);
}

#[tokio::test]
async fn an_order_or_a_cancel_with_an_unknown_outcome_is_sent_once() {
    for (effect, method) in [(Effect::Order, "POST"), (Effect::Cancel, "DELETE")] {
        let (transport, server, paused) = start(vec![
            (
                method,
                "/api/v3/order",
                Answer::error(
                    503,
                    -1007,
                    "Timeout waiting for response from backend server.",
                ),
            ),
            (method, "/api/v3/order", ok()),
        ])
        .await;
        let error = transport
            .send(Request::signed(effect, "api/v3/order", Vec::new()))
            .await
            .expect_err("unknown outcome");
        assert_eq!(error.kind(), ExchangeErrorKind::OutcomeUnknown);
        assert_eq!(
            paths(&server),
            [
                "GET /api/v3/time".to_string(),
                format!("{method} /api/v3/order")
            ]
        );
        assert!(paused.slept().is_empty());
    }
}

#[tokio::test]
async fn an_order_binance_did_not_process_goes_again_after_a_backoff() {
    let (transport, server, paused) = start(vec![
        (
            "POST",
            "/api/v3/order",
            Answer::error(
                400,
                -1008,
                "Server is currently overloaded with other requests.",
            ),
        ),
        ("POST", "/api/v3/order", ok()),
    ])
    .await;
    transport.send(order()).await.expect("the order");
    assert_eq!(paused.slept(), [500]);
    assert_eq!(paths(&server).len(), 3);
}

#[tokio::test]
async fn the_query_on_the_wire_is_the_signed_payload_encoded_once() {
    let (transport, server, _) = start(vec![("POST", "/api/v3/order", ok())]).await;
    let params = vec![
        ("symbol", "这是测试币456".to_string()),
        ("newClientOrderId", "qf entry:1/2+3".to_string()),
    ];
    transport
        .send(Request::signed(
            Effect::Order,
            "api/v3/order",
            params.clone(),
        ))
        .await
        .expect("the order");

    let query = seen(&server)[1].2.clone();
    let expected = signing::signed_query(SECRET, &params, 5_000, SERVER_MS).expect("a query");
    assert_eq!(query, expected);
    assert!(query.starts_with(
        "symbol=%E8%BF%99%E6%98%AF%E6%B5%8B%E8%AF%95%E5%B8%81456&newClientOrderId=qf%20entry%3A1%2F2%2B3&"
    ));
    assert!(!query.contains("%25"), "encoded twice: {query}");
}

// Binance's clock answers a 503: the order is signed by the local clock,
// as before the transport read Binance's, and the next signed request
// reads the clock again and is signed by it.
#[tokio::test]
async fn a_request_whose_clock_read_failed_goes_by_the_local_clock_and_the_next_reads_it_again() {
    let (transport, server, paused) = start(vec![
        (
            "GET",
            "/api/v3/time",
            Answer::error(
                503,
                -1001,
                "Internal error; unable to process your request.",
            ),
        ),
        ("POST", "/api/v3/order", ok()),
        ("POST", "/api/v3/order", ok()),
    ])
    .await;
    transport.send(order()).await.expect("the first order");
    transport.send(order()).await.expect("the second order");
    assert_eq!(
        paths(&server),
        [
            "GET /api/v3/time",
            "POST /api/v3/order",
            "GET /api/v3/time",
            "POST /api/v3/order"
        ]
    );
    let seen = seen(&server);
    assert_eq!(param(&seen[1].2, "timestamp"), LOCAL_MS.to_string());
    assert_eq!(param(&seen[3].2, "timestamp"), SERVER_MS.to_string());
    assert!(paused.slept().is_empty());
}

// A pause or a ban in the answer to the clock's read is no failure to read
// it: the order that waited for it is refused, unsent and unwaited.
#[tokio::test]
async fn a_pause_or_a_ban_met_reading_the_clock_refuses_the_order_unsent() {
    for limit in [
        Answer::error(429, -1003, "Too many requests.").with("retry-after", "30"),
        Answer::error(418, -1003, "IP banned.").with("retry-after", "120"),
    ] {
        let (transport, server, paused) = start(vec![("GET", "/api/v3/time", limit)]).await;
        let error = transport.send(order()).await.expect_err("limited");
        assert_eq!(error.kind(), ExchangeErrorKind::RateLimited);
        assert_eq!(paths(&server), ["GET /api/v3/time"]);
        assert!(paused.slept().is_empty());
    }
}

// Binance refuses an order's timestamp, which proves it unprocessed, and
// its clock then answers a 500: the order fails with that refusal, never
// with the clock's failure, which would leave its outcome in doubt, and it
// is not sent again.
#[tokio::test]
async fn a_refused_timestamp_is_the_error_where_the_clock_cannot_be_read_again() {
    let (transport, server, _) = start(vec![
        (
            "POST",
            "/api/v3/order",
            Answer::error(
                400,
                -1021,
                "Timestamp for this request was 1000ms ahead of the server's time.",
            ),
        ),
        (
            "GET",
            "/api/v3/time",
            Answer::json(json!({ "serverTime": SERVER_MS })),
        ),
        (
            "GET",
            "/api/v3/time",
            Answer::error(500, -1000, "An unknown error occurred."),
        ),
    ])
    .await;
    let error = transport.send(order()).await.expect_err("refused");
    assert_eq!(error.kind(), ExchangeErrorKind::ClockSkew);
    assert!(error.to_string().contains("1000ms ahead"), "{error}");
    assert_eq!(
        paths(&server),
        ["GET /api/v3/time", "POST /api/v3/order", "GET /api/v3/time"]
    );
}

// The base URL answers a signed request with a redirect to another host:
// it is not followed, so the API key's header goes to the base URL's host
// alone, and the request fails with the redirect's status.
#[tokio::test]
async fn a_redirect_is_never_followed_so_the_api_key_stays_with_the_base_url() {
    let (elsewhere, other) = serve(Script::default()).await;
    let redirect = Answer {
        status: 307,
        ..ok()
    }
    .with("location", &format!("{elsewhere}api/v3/account"));
    let (transport, server, _) = start(vec![("GET", "/api/v3/account", redirect)]).await;
    let error = transport
        .send(read("api/v3/account"))
        .await
        .expect_err("not followed");
    assert!(error.to_string().contains("307"), "{error}");
    assert_eq!(paths(&server), ["GET /api/v3/time", "GET /api/v3/account"]);
    assert!(seen(&other).is_empty());
}

/// Set for the child: the URL of the futures stand-in it asks.
const BEHIND_A_PROXY: &str = "QF_TEST_BEHIND_A_PROXY";

/// Not a test: the child the test below starts, which returns at once
/// everywhere else. It asks a futures stand-in whose account a key opens,
/// then a futures line over `https`, as its own hosts are asked, and Spot
/// over `http`.
#[tokio::test]
async fn reader_behind_a_proxy() {
    let Ok(stand_in) = std::env::var(BEHIND_A_PROXY) else {
        return;
    };
    let url = Url::parse(&stand_in).expect("a url");
    let gateway = FuturesGateway::at_stand_in(Venue::Binance, Environment::Demo, &url);
    let line = gateway
        .expect("a gateway")
        .connect(Category::Linear, credentials(API_KEY));
    let account = line.expect("a line").account_ref().await;
    account.expect("an account");
    for (product, url) in [
        (&LINEAR.product, "https://127.0.0.1:9/"),
        (&SPOT, "http://127.0.0.1:9/"),
    ] {
        let transport = Transport::new(product, Url::parse(url).expect("a url"));
        let read = Request::public("asked", Vec::new()).once();
        transport.send(read).await.expect_err("the proxy's refusal");
    }
}

// A proxy reads what goes over http, so one that the environment names is
// never asked for a futures stand-in, which is on this machine. It is asked
// for a tunnel to a line's own host, in which it reads nothing, and for
// Spot's requests, as docs/configuration.md says.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_proxy_of_the_environment_is_never_asked_for_a_futures_stand_in() {
    let stand_in = StandIn::of(&[(API_KEY, "SgsR")]).await;
    let (url, proxy) = serve(Script::default()).await;
    let mut child = std::process::Command::new(std::env::current_exe().expect("the test binary"));
    child
        .args([
            "exchange::binance::transport::tests::wire::reader_behind_a_proxy",
            "--exact",
        ])
        .env(BEHIND_A_PROXY, stand_in.url.as_str());
    for variable in ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy"] {
        child.env(variable, url.as_str());
    }
    for variable in ["NO_PROXY", "no_proxy", "REQUEST_METHOD"] {
        child.env_remove(variable);
    }
    // The servers answer on the runtime's threads while this one waits.
    let output = child.output().expect("the test binary runs");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && text.contains("1 passed"),
        "{text}"
    );
    assert_eq!(
        stand_in.paths(),
        ["GET /fapi/v1/time", "GET /fapi/v3/balance"]
    );
    assert_eq!(paths(&proxy), ["CONNECT ", "GET /asked"]);
}

/// A transport that sends to `url`, giving up on an answer after 200 ms,
/// and whose clock was read from a scripted server, so that a signed
/// request goes straight to `url`.
async fn synced_to(url: Url) -> (Transport, Server) {
    let (clock, server) = serve(script(Vec::new())).await;
    let paused = Paused::at(LOCAL_MS);
    let mut timed = Transport::new(&SPOT, clock);
    timed.set_pause(paused.clone());
    timed.read_clock().await.expect("the clock");
    let mut transport = Transport::new(&SPOT, url);
    transport.quota.clock = timed.quota.clock.clone();
    transport.set_pause(paused);
    transport.set_credentials(ApiCredentials {
        api_key: API_KEY.into(),
        secret: SECRET.into(),
    });
    transport.set_http(
        reqwest::Client::builder()
            .timeout(Duration::from_millis(200))
            .build()
            .expect("a client"),
    );
    (transport, server)
}

// The order, the cancel and the setting change reach a server that never
// answers: each may have been taken, and the error says so, and what to read
// before it is sent again, without the URL or the signature.
#[tokio::test]
async fn an_order_or_a_cancel_that_no_answer_came_back_to_has_an_unknown_outcome() {
    let silent = listen(Router::new().fallback(|| async {
        tokio::time::sleep(Duration::from_secs(30)).await;
    }))
    .await;
    let (transport, server) = synced_to(silent).await;

    for (effect, look) in [
        (Effect::Order, "look the order up"),
        (Effect::Cancel, "look the order up"),
        (Effect::Setting, "read the setting back"),
    ] {
        let error = transport
            .send(Request::signed(effect, "api/v3/order", Vec::new()))
            .await
            .expect_err("no answer");
        assert_eq!(
            error.kind(),
            ExchangeErrorKind::OutcomeUnknown,
            "{effect:?}"
        );
        let said = format!("{look} before sending it again");
        assert!(error.to_string().contains(&said), "{error}");
        let mut source: Option<&(dyn std::error::Error + 'static)> = Some(&error);
        while let Some(err) = source {
            let text = format!("{err} {err:?}");
            for leak in ["signature", "timestamp=", "127.0.0.1"] {
                assert!(!text.contains(leak), "an error carries {leak}");
            }
            source = err.source();
        }
    }
    assert_eq!(paths(&server), ["GET /api/v3/time"]);
}

// Nothing listens where the order goes: it never left, so it is a transport
// failure, and its error carries no query either.
#[tokio::test]
async fn an_order_whose_connection_was_never_made_fails_as_a_transport_failure() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a listener");
    let closed = Url::parse(&format!(
        "http://{}/",
        listener.local_addr().expect("its address")
    ))
    .expect("a url");
    drop(listener);
    let (mut transport, _) = synced_to(closed).await;
    transport.set_http(
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .build()
            .expect("a client"),
    );

    let error = transport.send(order()).await.expect_err("refused");
    assert_eq!(error.kind(), ExchangeErrorKind::Transport);
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(&error);
    while let Some(err) = source {
        let text = format!("{err} {err:?}");
        for leak in ["signature", "timestamp="] {
            assert!(!text.contains(leak), "an error carries {leak}");
        }
        source = err.source();
    }
}

#[tokio::test]
async fn an_answer_that_echoes_the_request_has_its_signature_and_key_taken_out() {
    let echo = Answer {
        status: 404,
        headers: Vec::new(),
        body: "<html>no route for /api/v3/account?{query} with key {key}</html>".to_string(),
    };
    let (transport, server, _) = start(vec![("GET", "/api/v3/account", echo)]).await;
    let error = transport
        .send(read("api/v3/account"))
        .await
        .expect_err("not found");
    let query = seen(&server)[1].2.clone();
    let signature = param(&query, "signature");
    let message = error.to_string();
    assert!(!message.contains(&signature), "the signature leaked");
    assert!(!message.contains(API_KEY), "the key leaked");
    assert!(
        message.contains("signature=[signature] with key [api key]"),
        "{message}"
    );
}
