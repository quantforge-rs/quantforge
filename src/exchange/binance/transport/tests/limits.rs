//! What the transport waits for and what it refuses: a 429's pause, a
//! 418's ban, and the minute's request weight.

use super::*;

#[tokio::test]
async fn an_order_answered_429_waits_out_retry_after_and_goes_again() {
    let (transport, server, paused) = start(vec![
        (
            "POST",
            "/api/v3/order",
            Answer::error(
                429,
                -1015,
                "Too many new orders; current limit is 50 orders per 10 SECOND.",
            )
            .with("retry-after", "7"),
        ),
        ("POST", "/api/v3/order", ok()),
    ])
    .await;
    transport.send(order()).await.expect("the order");
    assert_eq!(paused.slept(), [7_000]);
    assert_eq!(
        paths(&server),
        [
            "GET /api/v3/time",
            "POST /api/v3/order",
            "POST /api/v3/order"
        ]
    );
}

#[tokio::test]
async fn a_429_pause_past_a_minute_fails_and_holds_back_every_request_unsent() {
    let (transport, server, paused) = start(vec![(
        "GET",
        "/api/v3/klines",
        Answer::error(429, -1003, "Too much request weight used.").with("retry-after", "90"),
    )])
    .await;
    let error = transport.send(klines()).await.expect_err("held back");
    assert_eq!(error.kind(), ExchangeErrorKind::RateLimited);

    let error = transport.send(order()).await.expect_err("held back");
    assert_eq!(error.kind(), ExchangeErrorKind::RateLimited);
    assert!(
        error
            .to_string()
            .contains("no requests until 2027-01-15T07:51:50Z"),
        "{error}"
    );
    assert_eq!(paths(&server), ["GET /api/v3/klines"]);
    assert!(paused.slept().is_empty());
}

#[tokio::test]
async fn a_418_bans_every_request_until_the_end_it_names_and_nothing_goes_again() {
    let banned = "Way too much request weight used; IP banned until 1800000200000. \
                  Please use WebSocket Streams for live updates to avoid bans.";
    let (transport, server, paused) = start(vec![
        ("GET", "/api/v3/klines", Answer::error(418, -1003, banned)),
        ("GET", "/api/v3/klines", Answer::json(json!([]))),
    ])
    .await;
    let error = transport.send(klines()).await.expect_err("banned");
    assert_eq!(error.kind(), ExchangeErrorKind::RateLimited);
    let message = error.to_string();
    assert!(
        message.contains("binance has banned this ip until 2027-01-15T08:03:20Z"),
        "{message}"
    );
    assert!(message.contains(banned), "{message}");

    let error = transport.send(order()).await.expect_err("still banned");
    assert!(
        error.to_string().contains("until 2027-01-15T08:03:20Z"),
        "{error}"
    );
    assert_eq!(paths(&server), ["GET /api/v3/klines"]);

    paused.sleep(780_000).await;
    transport.send(klines()).await.expect("the ban is over");
    assert_eq!(paths(&server).len(), 2);
}

#[tokio::test]
async fn reads_wait_for_the_next_minute_at_90_percent_of_the_weight_and_orders_never_do() {
    let (transport, server, paused) = start(vec![
        (
            "GET",
            "/api/v3/account",
            ok().with("x-mbx-used-weight-1m", "5400"),
        ),
        ("POST", "/api/v3/order", ok()),
        ("GET", "/api/v3/klines", Answer::json(json!([]))),
    ])
    .await;
    transport
        .send(read("api/v3/account"))
        .await
        .expect("account");
    transport.send(order()).await.expect("the order");
    assert!(paused.slept().is_empty(), "an order waited for the weight");

    transport.send(klines()).await.expect("klines");
    assert_eq!(paused.slept(), [40_500]);
    assert_eq!(
        paths(&server),
        [
            "GET /api/v3/time",
            "GET /api/v3/account",
            "POST /api/v3/order",
            "GET /api/v3/klines"
        ]
    );
}

// The fixture `errors.rate_limit_backoff` caught this: a pause that a
// public read was answered with, before the clock was read, came back
// once the clock was read ten minutes behind, as a pause that far away.
#[tokio::test]
async fn a_pause_is_kept_by_the_local_clock_so_a_later_clock_reading_cannot_bring_it_back() {
    let (transport, server, paused) = start(vec![
        (
            "GET",
            "/api/v3/klines",
            Answer::error(429, -1003, "Too much request weight used.").with("retry-after", "1"),
        ),
        ("GET", "/api/v3/klines", Answer::json(json!([]))),
        (
            "GET",
            "/api/v3/time",
            Answer::json(json!({ "serverTime": LOCAL_MS - 600_000 })),
        ),
        ("GET", "/api/v3/account", ok()),
        ("GET", "/api/v3/klines", Answer::json(json!([]))),
    ])
    .await;
    transport.send(klines()).await.expect("klines once paused");
    transport
        .send(read("api/v3/account"))
        .await
        .expect("account");
    transport.send(klines()).await.expect("klines once more");
    assert_eq!(paused.slept(), [1_000]);
    assert_eq!(
        paths(&server),
        [
            "GET /api/v3/klines",
            "GET /api/v3/klines",
            "GET /api/v3/time",
            "GET /api/v3/account",
            "GET /api/v3/klines"
        ]
    );
}
