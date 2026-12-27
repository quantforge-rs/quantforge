use super::*;
use crate::exchange::binance::errors::classify;

const NOW: TimestampMs = 1_800_000_020_000;
const WEIGHT: &str = "x-mbx-used-weight-1m";

/// A moment at which the steady clock and the exchange's, read, agree.
fn at(ms: TimestampMs) -> Now {
    Now {
        steady_ms: ms,
        exchange_ms: ms,
        synced: true,
    }
}

fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in pairs {
        headers.insert(*name, value.parse().expect("a header value"));
    }
    headers
}

fn status(code: u16) -> StatusCode {
    StatusCode::from_u16(code).expect("a status")
}

fn error(answer: Answer) -> ExchangeError {
    answer.result.expect_err("a failure").error
}

#[test]
fn a_success_is_its_json_and_states_the_weight_used() {
    let weighed = headers(&[("X-MBX-USED-WEIGHT-1M", "42")]);
    assert_eq!(stated_count(&weighed, WEIGHT), Some(42));
    let answer = read(
        status(200),
        &weighed,
        r#"{"serverTime":1}"#.to_string(),
        at(NOW),
        classify,
    );
    assert_eq!(answer.limit, None);
    assert_eq!(
        answer.result.expect("json"),
        serde_json::json!({"serverTime": 1})
    );
}

#[test]
fn an_unreadable_weight_is_no_weight_and_unreadable_json_names_its_body() {
    let unweighed = headers(&[(WEIGHT, "lots")]);
    assert_eq!(stated_count(&unweighed, WEIGHT), None);
    let answer = read(
        status(200),
        &unweighed,
        "<html>".to_string(),
        at(NOW),
        classify,
    );
    let error = error(answer);
    assert_eq!(error.kind(), ExchangeErrorKind::InvalidResponse);
    assert!(error.to_string().contains("body=<html>"), "{error}");
}

#[test]
fn binances_error_body_is_classified_with_its_code_and_message() {
    let answer = read(
        status(400),
        &HeaderMap::new(),
        r#"{"code":-1121,"msg":"Invalid symbol."}"#.to_string(),
        at(NOW),
        classify,
    );
    assert_eq!(answer.limit, None);
    let failure = answer.result.expect_err("a failure");
    assert_eq!(failure.status, Some(status(400)));
    assert_eq!(
        failure.error.to_string(),
        "api error: code=Some(-1121) message=Invalid symbol."
    );
    assert_eq!(failure.error.kind(), ExchangeErrorKind::UnknownSymbol);
}

#[test]
fn another_body_keeps_the_status_as_its_code() {
    let error = error(read(
        status(503),
        &HeaderMap::new(),
        "<html>503</html>".to_string(),
        at(NOW),
        classify,
    ));
    assert_eq!(
        error.to_string(),
        "api error: code=Some(503) message=http 503 Service Unavailable: <html>503</html>"
    );
    assert_eq!(error.kind(), ExchangeErrorKind::OutcomeUnknown);
}

#[test]
fn a_429_holds_back_every_request_or_for_the_order_count_new_orders_alone() {
    for (code, scope) in [(-1003, Scope::All), (-1015, Scope::Orders)] {
        let answer = read(
            status(429),
            &headers(&[("Retry-After", "7")]),
            format!(r#"{{"code":{code},"msg":"Too many."}}"#),
            at(NOW),
            classify,
        );
        assert_eq!(
            answer.limit,
            Some(Limit::Hold {
                until_ms: NOW + 7_000,
                scope
            })
        );
        let failure = answer.result.expect_err("a failure");
        assert_eq!(failure.retry_after_ms, Some(7_000));
        assert_eq!(failure.error.kind(), ExchangeErrorKind::RateLimited);
    }
    let answer = read(
        status(429),
        &HeaderMap::new(),
        String::new(),
        at(NOW),
        classify,
    );
    assert_eq!(
        answer.limit,
        Some(Limit::Unstated {
            answered_ms: NOW,
            scope: Scope::All,
            named: None
        })
    );
}

// Binance documents both messages, and does not say how the second one
// writes the time.
#[test]
fn a_429_that_names_no_pause_names_the_limit_it_met_where_its_message_does() {
    for (message, named) in [
        ("Too many new orders.", None),
        (
            "Too many new orders; current limit is 300 orders per 10 SECOND.",
            Some(300),
        ),
        (
            "Too many new orders; current limit is 1200 orders per MINUTE.",
            Some(1_200),
        ),
        ("Too many new orders; current limit is unknown.", None),
    ] {
        let answer = read(
            status(429),
            &HeaderMap::new(),
            format!(r#"{{"code":-1015,"msg":"{message}"}}"#),
            at(NOW),
            classify,
        );
        assert_eq!(
            answer.limit,
            Some(Limit::Unstated {
                answered_ms: NOW,
                scope: Scope::Orders,
                named
            }),
            "{message}"
        );
    }
}

// The body would say whether a 429 is of new orders alone, and until when a
// 418 bans.
#[test]
fn headers_alone_announce_a_pause_of_every_request_and_a_ban_as_long_as_they_say_or_the_shortest() {
    let (dated, undated) = (headers(&[("Retry-After", "7")]), HeaderMap::new());
    for (code, headers, limit) in [
        (
            429,
            &dated,
            Some(Limit::Hold {
                until_ms: NOW + 7_000,
                scope: Scope::All,
            }),
        ),
        (
            429,
            &undated,
            Some(Limit::Unstated {
                answered_ms: NOW,
                scope: Scope::All,
                named: None,
            }),
        ),
        (
            418,
            &dated,
            Some(Limit::Ban {
                until_ms: NOW + 7_000,
            }),
        ),
        (
            418,
            &undated,
            Some(Limit::Ban {
                until_ms: NOW + 120_000,
            }),
        ),
        (200, &dated, None),
        (503, &dated, None),
    ] {
        let announced = limit_without_body(status(code), headers, at(NOW));
        assert_eq!(announced, limit, "{code} {headers:?}");
    }
}

// A 429 asks for 7 seconds, and its body takes 5 of them to arrive: the
// request it answered waits the 2 left, as the budget holds every other.
// Any other wait, a backoff or one after no answer, runs from now.
#[test]
fn a_429s_pause_is_left_from_its_headers_and_any_other_wait_from_now() {
    let paused = read(
        status(429),
        &headers(&[("Retry-After", "7")]),
        r#"{"code":-1003,"msg":"Too many requests."}"#.to_string(),
        at(NOW),
        classify,
    )
    .result
    .expect_err("a pause");
    assert_eq!(paused.wait_left(7_000, NOW), 7_000);
    assert_eq!(paused.wait_left(7_000, NOW + 5_000), 2_000);
    assert_eq!(paused.wait_left(7_000, NOW + 9_000), 0);
    let refused = read(
        status(400),
        &HeaderMap::new(),
        r#"{"code":-1008,"msg":"Server is currently overloaded."}"#.to_string(),
        at(NOW),
        classify,
    )
    .result
    .expect_err("a refusal");
    assert_eq!(refused.wait_left(500, NOW + 5_000), 500);
    let unanswered = Failure {
        error: ExchangeError::transport(std::io::Error::other("reset")),
        status: None,
        retry_after_ms: None,
        answered_ms: None,
    };
    assert_eq!(unanswered.wait_left(500, NOW + 5_000), 500);
}

#[test]
fn a_418_bans_until_its_retry_after_else_its_message_else_two_minutes() {
    let message = "Way too much request weight used; IP banned until 1800000200000. \
                   Please use WebSocket Streams for live updates to avoid bans.";
    let body = format!(r#"{{"code":-1003,"msg":"{message}"}}"#);
    for (headers, until_ms) in [
        (headers(&[("Retry-After", "60")]), NOW + 60_000),
        (HeaderMap::new(), 1_800_000_200_000),
    ] {
        let answer = read(status(418), &headers, body.clone(), at(NOW), classify);
        assert_eq!(answer.limit, Some(Limit::Ban { until_ms }));
        let error = error(answer);
        assert_eq!(error.kind(), ExchangeErrorKind::RateLimited);
        let text = error.to_string();
        assert!(text.contains(&ms_to_rfc3339(until_ms)), "{text}");
        assert!(text.ends_with(message), "{text}");
    }
    let answer = read(
        status(418),
        &HeaderMap::new(),
        String::new(),
        at(NOW),
        classify,
    );
    assert_eq!(
        answer.limit,
        Some(Limit::Ban {
            until_ms: NOW + 120_000
        })
    );
    assert!(
        error(answer)
            .to_string()
            .contains("binance has banned this ip until 2027-01-15T08:02:20Z"),
    );
}

// The steady clock reads ten minutes less than the exchange's: a pause
// and a ban end at a steady time, and the error names the exchange's.
#[test]
fn a_pause_or_a_ban_ends_by_the_steady_clock_and_is_named_by_the_exchanges() {
    let now = Now {
        steady_ms: NOW - 600_000,
        exchange_ms: NOW,
        synced: true,
    };
    let answer = read(
        status(429),
        &headers(&[("Retry-After", "7")]),
        r#"{"code":-1003,"msg":"Too many."}"#.to_string(),
        now,
        classify,
    );
    assert_eq!(
        answer.limit,
        Some(Limit::Hold {
            until_ms: NOW - 600_000 + 7_000,
            scope: Scope::All
        })
    );
    let body = r#"{"code":-1003,"msg":"IP banned until 1800000200000."}"#;
    for (headers, until_ms) in [
        (headers(&[("Retry-After", "60")]), NOW + 60_000),
        (HeaderMap::new(), 1_800_000_200_000),
    ] {
        let answer = read(status(418), &headers, body.to_string(), now, classify);
        assert_eq!(
            answer.limit,
            Some(Limit::Ban {
                until_ms: until_ms - 600_000
            })
        );
        let text = error(answer).to_string();
        assert!(
            text.contains(&format!("until {},", ms_to_rfc3339(until_ms))),
            "{text}"
        );
    }
}

// Before the exchange's clock is read, the local clock stands in for it,
// and may run ahead: a ban its message dates lasts at least two minutes,
// and longer where the date is later.
#[test]
fn before_the_clock_is_read_a_ban_its_message_dates_lasts_at_least_the_shortest_ban() {
    let unsynced = Now {
        synced: false,
        ..at(NOW)
    };
    for (until_ms, ends_ms) in [
        (NOW + 30_000, NOW + 120_000),
        (NOW + 300_000, NOW + 300_000),
    ] {
        let body = format!(r#"{{"code":-1003,"msg":"IP banned until {until_ms}."}}"#);
        let answer = read(status(418), &HeaderMap::new(), body, unsynced, classify);
        assert_eq!(answer.limit, Some(Limit::Ban { until_ms: ends_ms }));
    }
}

#[test]
fn scrub_takes_out_the_signature_and_the_api_key_and_nothing_else() {
    let query = "symbol=BTCUSDT&timestamp=1&signature=abcdef";
    let text = "GET /api/v3/order?symbol=BTCUSDT&timestamp=1&signature=abcdef key=apikeyvalue";
    assert_eq!(
        scrub(text.to_string(), signature_of(query), Some("apikeyvalue")),
        "GET /api/v3/order?symbol=BTCUSDT&timestamp=1&signature=[signature] key=[api key]"
    );
    assert_eq!(signature_of("symbol=BTCUSDT"), None);
    assert_eq!(scrub(text.to_string(), None, None), text);
    assert_eq!(
        scrub(text.to_string(), signature_of("signature="), Some("")),
        text
    );
}
