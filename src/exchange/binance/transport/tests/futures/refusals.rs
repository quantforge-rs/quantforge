//! What follows a refusal on the futures products: a pause holds an order or
//! a cancel back at once, a limit that names no pause ends with its window,
//! and only what protects a position goes again, once Binance has said that
//! it did nothing.

use super::*;

const ORDERS_1M: &str = "x-mbx-order-count-1m";

#[tokio::test]
async fn an_order_or_a_cancel_is_refused_at_once_while_a_pause_lasts_on_either_line() {
    let lines = Lines::confirmed(vec![(
        "POST",
        "/fapi/v1/order",
        Answer::error(429, -1003, "Too many requests.").with("retry-after", "7"),
    )])
    .await;
    let error = lines
        .linear
        .send(entry("fapi/v1/order"))
        .await
        .expect_err("limited");
    assert!(error.to_string().contains("Too many requests"), "{error}");
    for transport in [&lines.linear, &lines.inverse] {
        for lane in LANES {
            for effect in [Effect::Order, Effect::Cancel] {
                let request = Request::signed(effect, "dapi/v1/order", Vec::new()).on(lane);
                let error = transport.send(request).await.expect_err("held back");
                assert_eq!(error.kind(), ExchangeErrorKind::RateLimited);
                assert!(
                    error
                        .to_string()
                        .contains("a futures order or cancel never waits"),
                    "{error}"
                );
            }
        }
    }
    assert!(lines.paused.slept().is_empty());
    assert_eq!(
        paths(&lines.server),
        ["GET /fapi/v1/time", "POST /fapi/v1/order"]
    );
}

// Neither futures page names a `Retry-After`, so a 429 may come without one.
#[tokio::test]
async fn a_read_answered_429_without_a_pause_goes_again_once_the_minute_ends() {
    let lines = Lines::confirmed(vec![
        (
            "GET",
            "/fapi/v3/balance",
            Answer::error(429, -1003, "Too many requests."),
        ),
        ("GET", "/fapi/v3/balance", ok()),
    ])
    .await;
    let protective = read("fapi/v3/balance").on(Lane::Protective);
    lines.linear.send(protective).await.expect("the second");
    assert_eq!(lines.paused.slept().iter().sum::<u64>(), 40_500);
    assert_eq!(paths(&lines.server).len(), 3);
}

#[tokio::test]
async fn a_1015_without_a_pause_holds_an_accounts_new_orders_until_the_window_they_filled_ends() {
    let lines = Lines::confirmed(vec![
        (
            "POST",
            "/fapi/v1/order",
            Answer::error(429, -1015, "Too many new orders.").with(ORDERS_1M, "1200"),
        ),
        ("DELETE", "/dapi/v1/order", ok()),
        ("POST", "/dapi/v1/order", ok()),
    ])
    .await;
    let Lines {
        linear,
        inverse,
        paused,
        ..
    } = &lines;
    linear
        .send(entry("fapi/v1/order"))
        .await
        .expect_err("limited");
    inverse
        .read_clock()
        .await
        .expect("the inverse line's clock");
    let close = || entry("dapi/v1/order").on(Lane::Protective);
    let error = inverse.send(close()).await.expect_err("held back");
    assert!(
        error.to_string().contains("until 2027-01-15T08:01:00.5Z"),
        "{error}"
    );
    let cancel = Request::signed(Effect::Cancel, "dapi/v1/order", Vec::new());
    inverse.send(cancel).await.expect("a cancel");
    paused.sleep(40_500).await;
    inverse
        .send(close())
        .await
        .expect("the next minute's close");
}

// Binance says of each of these that nothing was done. An entry was checked
// against a price and an age before it went, and fails all the same.
#[tokio::test]
async fn an_order_binance_says_it_did_not_take_goes_again_only_where_it_protects() {
    for (code, message) in [
        (0, "Service Unavailable."),
        (-1008, "Request throttled by system-level protection."),
    ] {
        let refused = || Answer::error(503, code, message);
        let lines = Lines::confirmed(vec![
            ("POST", "/fapi/v1/order", refused()),
            ("POST", "/dapi/v1/order", refused()),
            ("POST", "/dapi/v1/order", refused()),
            ("POST", "/dapi/v1/order", ok()),
        ])
        .await;
        let error = lines
            .linear
            .send(entry("fapi/v1/order"))
            .await
            .expect_err("an entry");
        assert_eq!(error.kind(), ExchangeErrorKind::Unavailable, "{message}");
        assert!(lines.paused.slept().is_empty());

        let close = entry("dapi/v1/order").on(Lane::Protective);
        lines.inverse.send(close).await.expect("the third send");
        assert_eq!(lines.paused.slept(), [500, 1_000], "{message}");
        let sent = paths(&lines.server);
        let count = |path: &str| sent.iter().filter(|sent| *sent == path).count();
        assert_eq!(count("POST /fapi/v1/order"), 1, "{message}");
        assert_eq!(count("POST /dapi/v1/order"), 3, "{message}");
    }
}

#[tokio::test]
async fn no_order_or_cancel_goes_again_once_its_outcome_is_unknown() {
    for (effect, method) in [(Effect::Order, "POST"), (Effect::Cancel, "DELETE")] {
        for lane in LANES {
            let unknown = Answer::error(
                503,
                -1000,
                "Unknown error, please check your request or try again later.",
            );
            let lines = Lines::confirmed(vec![
                (method, "/fapi/v1/order", unknown),
                (method, "/fapi/v1/order", ok()),
            ])
            .await;
            let request = Request::signed(effect, "fapi/v1/order", Vec::new()).on(lane);
            let error = lines.linear.send(request).await.expect_err("unknown");
            assert_eq!(error.kind(), ExchangeErrorKind::OutcomeUnknown);
            assert_eq!(paths(&lines.server).len(), 2, "{effect:?} {lane:?}");
            assert!(lines.paused.slept().is_empty());
        }
    }
}
