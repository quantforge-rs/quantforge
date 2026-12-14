//! Binance's answer to one send, read: its JSON or the failure it reports,
//! classified by [`super::super::errors`]; the request weight its header
//! states; and the pause a 429 or the ban a 418 announces, whose end is
//! kept by the local clock. Reading is pure, so each rule here is tested
//! without a server.

use std::str::FromStr;

use reqwest::StatusCode;
use reqwest::header::{HeaderMap, RETRY_AFTER};
use serde_json::Value;

use super::super::errors;
use super::super::types::BinanceApiError;
use super::budget::{DEFAULT_BAN_MS, Scope};
use super::clock::Now;
use crate::{ExchangeError, TimestampMs, ms_to_rfc3339};

/// A failed send: its error, the status Binance answered with, if it did,
/// and the pause it asked for.
#[derive(Debug)]
pub(super) struct Failure {
    pub(super) error: ExchangeError,
    pub(super) status: Option<StatusCode>,
    pub(super) retry_after_ms: Option<u64>,
}

impl Failure {
    /// A failure without an answer. The error loses its URL, whose query
    /// holds the signature.
    pub(super) fn transport(err: reqwest::Error) -> Self {
        Self {
            error: ExchangeError::transport(err.without_url()),
            status: None,
            retry_after_ms: None,
        }
    }
}

/// An answer, read.
#[derive(Debug)]
pub(super) struct Answer {
    /// The request weight the IP used in the current minute, as the
    /// product's header states it.
    pub(super) used_weight: Option<u32>,
    /// The pause or ban the answer announces.
    pub(super) limit: Option<Limit>,
    pub(super) result: Result<Value, Failure>,
}

/// What an answer says no request may do for a while, until a local time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Limit {
    /// A 429's pause: nothing `scope` names goes before `until_ms`.
    Hold { until_ms: TimestampMs, scope: Scope },
    /// A 418's ban: nothing goes before `until_ms`.
    Ban { until_ms: TimestampMs },
}

/// Reads an answer of `status`, `headers` and `body` that arrived at `now`;
/// `weight_header` names the header that reports the used weight. A 418's
/// ban ends when its `Retry-After` says, or else when its message says, by
/// the exchange's clock, or else after Binance's shortest ban; its error
/// names that end by the exchange's clock.
pub(super) fn read(
    status: StatusCode,
    headers: &HeaderMap,
    body: String,
    weight_header: &str,
    now: Now,
) -> Answer {
    let used_weight = header_number::<u32>(headers, weight_header);
    let retry_after_ms = header_number::<u64>(headers, RETRY_AFTER.as_str())
        .map(|seconds| seconds.saturating_mul(1_000));

    if status.is_success() {
        let result = serde_json::from_str::<Value>(&body).map_err(|err| Failure {
            error: ExchangeError::InvalidResponse {
                message: format!("failed to decode JSON body: {err}; body={body}"),
            },
            status: Some(status),
            retry_after_ms: None,
        });
        return Answer {
            used_weight,
            limit: None,
            result,
        };
    }

    let (kind, code, mut message) = match serde_json::from_str::<BinanceApiError>(&body) {
        Ok(api_error) => (
            errors::classify(status, Some(api_error.code), &api_error.msg),
            Some(api_error.code),
            api_error.msg,
        ),
        Err(_) => (
            errors::classify(status, None, &body),
            Some(i64::from(status.as_u16())),
            format!("http {status}: {body}"),
        ),
    };
    let pause_ms = retry_after_ms.map(|ms| i64::try_from(ms).unwrap_or(i64::MAX));
    let limit = if status == StatusCode::TOO_MANY_REQUESTS {
        pause_ms.map(|pause_ms| Limit::Hold {
            until_ms: now.local_ms.saturating_add(pause_ms),
            scope: match code {
                Some(-1015) => Scope::Orders,
                _ => Scope::All,
            },
        })
    } else if status.as_u16() == 418 {
        let until_ms = match pause_ms {
            Some(pause_ms) => now.local_ms.saturating_add(pause_ms),
            None => banned_until(&message).map_or_else(
                || now.local_ms.saturating_add(DEFAULT_BAN_MS),
                |until_ms| now.on_local(until_ms),
            ),
        };
        message = format!(
            "binance has banned this ip until {}, and no request is sent to it before then: \
             {message}",
            ms_to_rfc3339(now.on_exchange(until_ms))
        );
        Some(Limit::Ban { until_ms })
    } else {
        None
    };
    Answer {
        used_weight,
        limit,
        result: Err(Failure {
            error: ExchangeError::api(kind, code, message),
            status: Some(status),
            retry_after_ms,
        }),
    }
}

/// `text` without the signature `query` carries or `api_key`: for an
/// answer, such as a proxy's error page, that echoes the request it got.
pub(super) fn scrub(mut text: String, query: &str, api_key: Option<&str>) -> String {
    let signature = query
        .rsplit_once("signature=")
        .map(|(_, signature)| signature);
    for (secret, mark) in [(signature, "[signature]"), (api_key, "[api key]")] {
        if let Some(secret) = secret.filter(|secret| !secret.is_empty())
            && text.contains(secret)
        {
            text = text.replace(secret, mark);
        }
    }
    text
}

fn header_number<T: FromStr>(headers: &HeaderMap, name: &str) -> Option<T> {
    headers.get(name)?.to_str().ok()?.trim().parse().ok()
}

/// The end of a ban as a 418's message states it, by the exchange's clock:
/// `IP banned until 1659146400000.`
fn banned_until(message: &str) -> Option<TimestampMs> {
    let (_, rest) = message.split_once("banned until ")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExchangeErrorKind;

    const NOW: TimestampMs = 1_800_000_020_000;
    const WEIGHT: &str = "x-mbx-used-weight-1m";

    /// A moment at which the two clocks agree.
    fn at(ms: TimestampMs) -> Now {
        Now {
            local_ms: ms,
            exchange_ms: ms,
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
        let answer = read(
            status(200),
            &headers(&[("X-MBX-USED-WEIGHT-1M", "42")]),
            r#"{"serverTime":1}"#.to_string(),
            WEIGHT,
            at(NOW),
        );
        assert_eq!(answer.used_weight, Some(42));
        assert_eq!(answer.limit, None);
        assert_eq!(
            answer.result.expect("json"),
            serde_json::json!({"serverTime": 1})
        );
    }

    #[test]
    fn an_unreadable_weight_is_no_weight_and_unreadable_json_names_its_body() {
        let answer = read(
            status(200),
            &headers(&[(WEIGHT, "lots")]),
            "<html>".to_string(),
            WEIGHT,
            at(NOW),
        );
        assert_eq!(answer.used_weight, None);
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
            WEIGHT,
            at(NOW),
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
            WEIGHT,
            at(NOW),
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
                WEIGHT,
                at(NOW),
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
            WEIGHT,
            at(NOW),
        );
        assert_eq!(answer.limit, None);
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
            let answer = read(status(418), &headers, body.clone(), WEIGHT, at(NOW));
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
            WEIGHT,
            at(NOW),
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

    // The local clock runs ten minutes behind the exchange's: a pause and a
    // ban end at a local time, and the error names the exchange's.
    #[test]
    fn a_pause_or_a_ban_ends_by_the_local_clock_and_is_named_by_the_exchanges() {
        let now = Now {
            local_ms: NOW - 600_000,
            exchange_ms: NOW,
        };
        let answer = read(
            status(429),
            &headers(&[("Retry-After", "7")]),
            r#"{"code":-1003,"msg":"Too many."}"#.to_string(),
            WEIGHT,
            now,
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
            let answer = read(status(418), &headers, body.to_string(), WEIGHT, now);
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

    #[test]
    fn scrub_takes_out_the_signature_and_the_api_key_and_nothing_else() {
        let query = "symbol=BTCUSDT&timestamp=1&signature=abcdef";
        let text = "GET /api/v3/order?symbol=BTCUSDT&timestamp=1&signature=abcdef key=apikeyvalue";
        assert_eq!(
            scrub(text.to_string(), query, Some("apikeyvalue")),
            "GET /api/v3/order?symbol=BTCUSDT&timestamp=1&signature=[signature] key=[api key]"
        );
        assert_eq!(scrub(text.to_string(), "symbol=BTCUSDT", None), text);
        assert_eq!(scrub(text.to_string(), "signature=", Some("")), text);
    }
}
