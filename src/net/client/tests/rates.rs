//! A server that answers `429`: a read waits out a rate, which names the
//! seconds to wait, as it waits out a busy store; a limit no clock lifts
//! is raised at once; and a submission is never sent twice.

use super::*;

/// A route that answers `429` as `code`, with `Retry-After: 0` where a
/// clock lifts the limit, `limited` times, then `answer`.
fn limited_then(
    limited: usize,
    code: &'static str,
    answer: &'static str,
) -> impl Fn() -> std::future::Ready<Response> + Clone {
    let left = Arc::new(Mutex::new(limited));
    move || {
        let mut left = left.lock().expect("the count");
        std::future::ready(if *left > 0 {
            *left -= 1;
            let mut response = refusal(StatusCode::TOO_MANY_REQUESTS, code, "one too many");
            if code == "rate_limited" {
                response
                    .headers_mut()
                    .insert(RETRY_AFTER, HeaderValue::from_static("0"));
            }
            response
        } else {
            json(StatusCode::OK, answer)
        })
    }
}

#[tokio::test]
async fn a_read_waits_out_a_rate_and_a_limit_no_clock_lifts_is_raised_at_once() {
    let rest = Router::new()
        .route("/v1/runtime", get(limited_then(2, "rate_limited", "{}")))
        .route("/v1/markets", get(limited_then(1, "limit_exceeded", "{}")))
        .route("/v1/backtests", post(limited_then(1, "rate_limited", "{}")));
    let (url, seen) = serve(speaking(rest)).await;
    let client = RemoteClient::connect(url, None).await.expect("connected");
    assert_eq!(client.runtime().await.expect("a runtime"), None);
    let error = client.markets().await.expect_err("past a limit");
    assert_eq!(
        error.code(),
        Some(crate::protocol::ErrorCode::LimitExceeded)
    );
    // A submission is never sent twice, whatever it is refused with.
    let submission = serde_json::from_str(SUBMISSION).expect("a submission");
    let error = client.submit(&submission).await.expect_err("one too many");
    assert_eq!(error.code(), Some(crate::protocol::ErrorCode::RateLimited));
    let paths: Vec<String> = seen
        .lock()
        .expect("the record")
        .iter()
        .map(|(path, _)| path.clone())
        .collect();
    assert_eq!(
        paths,
        [
            "/version",
            "/v1/runtime",
            "/v1/runtime",
            "/v1/runtime",
            "/v1/markets",
            "/v1/backtests"
        ]
    );
}

#[tokio::test]
async fn a_rate_that_never_lets_a_read_through_is_given_up_after_five_tries() {
    let rest = Router::new().route("/v1/runtime", get(limited_then(9, "rate_limited", "{}")));
    let (url, seen) = serve(speaking(rest)).await;
    let client = RemoteClient::connect(url, None).await.expect("connected");
    let error = client.runtime().await.expect_err("one too many");
    assert_eq!(error.code(), Some(crate::protocol::ErrorCode::RateLimited));
    assert_eq!(error.to_string(), "one too many");
    assert_eq!(seen.lock().expect("the record").len(), 1 + 5);
}
