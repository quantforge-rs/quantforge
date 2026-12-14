//! What the transport sends again, what it never does, and what goes on
//! the wire and into its errors.

use super::*;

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
    transport.shared = timed.shared.clone();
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

// The order and the cancel reach a server that never answers: either may
// have been taken, and the error says so without the URL or the signature.
#[tokio::test]
async fn an_order_or_a_cancel_that_no_answer_came_back_to_has_an_unknown_outcome() {
    let silent = listen(Router::new().fallback(|| async {
        tokio::time::sleep(Duration::from_secs(30)).await;
    }))
    .await;
    let (transport, server) = synced_to(silent).await;

    for effect in [Effect::Order, Effect::Cancel] {
        let error = transport
            .send(Request::signed(effect, "api/v3/order", Vec::new()))
            .await
            .expect_err("no answer");
        assert_eq!(
            error.kind(),
            ExchangeErrorKind::OutcomeUnknown,
            "{effect:?}"
        );
        assert!(
            error
                .to_string()
                .contains("look the order up before sending it again"),
            "{error}"
        );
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
