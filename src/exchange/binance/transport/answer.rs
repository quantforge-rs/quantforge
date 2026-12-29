//! Binance's answer to one send, read: its JSON or the failure it reports,
//! classified by its product ([`super::Product::classify`]); the counts its
//! headers state; and the pause a 429 or the ban a 418 announces, whose end
//! is kept by the steady clock. A send that no answer came back to fails here
//! too: an order or a cancel that may have reached Binance has an unknown
//! outcome. Reading is pure, so each rule here is tested without a server.

use std::error::Error as StdError;
use std::str::FromStr;

use reqwest::StatusCode;
use reqwest::header::{HeaderMap, RETRY_AFTER};
use serde_json::Value;

use super::super::types::BinanceApiError;
use super::Effect;
use super::budget::{DEFAULT_BAN_MS, Scope};
use super::clock::Now;
use super::request::Classify;
use crate::{ExchangeError, ExchangeErrorKind, TimestampMs, ms_to_rfc3339};

/// A failed send: its error, the status Binance answered with, if it did,
/// the pause it asked for, and the moment its answer's headers arrived, by
/// the steady clock, where an answer came.
#[derive(Debug)]
pub(super) struct Failure {
    pub(super) error: ExchangeError,
    pub(super) status: Option<StatusCode>,
    pub(super) retry_after_ms: Option<u64>,
    pub(super) answered_ms: Option<i64>,
}

impl Failure {
    /// A send of a request that does `effect`, which no answer came back
    /// to. The error loses its URL, whose query holds the signature. A read
    /// fails as a transport failure, and so does an order, a cancel or a
    /// setting change whose connection was never made; any other may have
    /// reached Binance, so its outcome is unknown, and what it was to
    /// change is read back before it is sent again.
    pub(super) fn unanswered(err: reqwest::Error, effect: Effect) -> Self {
        let err = err.without_url();
        let error = if effect.repeats() || err.is_connect() {
            ExchangeError::transport(err)
        } else {
            let look = match effect {
                Effect::Setting => "read the setting back",
                Effect::Read
                | Effect::Order
                | Effect::Cancel
                | Effect::StreamKey
                | Effect::StreamKeyRenewal => "look the order up",
            };
            ExchangeError::api(
                ExchangeErrorKind::OutcomeUnknown,
                None,
                format!(
                    "binance may have taken the request, but no answer came back: {look} before \
                     sending it again: {}",
                    chain(&err)
                ),
            )
        };
        Self {
            error,
            status: None,
            retry_after_ms: None,
            answered_ms: None,
        }
    }

    /// What is left at steady time `steady_ms` of a wait of `after_ms`
    /// before the request goes again. A 429's pause runs from the moment its
    /// headers arrived, as the budget holds it, however long its body took;
    /// any other wait runs from now.
    pub(super) fn wait_left(&self, after_ms: u64, steady_ms: i64) -> u64 {
        let waited_ms = match (self.status, self.answered_ms) {
            (Some(StatusCode::TOO_MANY_REQUESTS), Some(answered_ms)) => {
                steady_ms.saturating_sub(answered_ms)
            }
            _ => 0,
        };
        after_ms.saturating_sub(u64::try_from(waited_ms).unwrap_or(0))
    }
}

/// Whether an answer of `status` announces a pause or a ban: its status and
/// headers say so, whether or not its body arrives.
pub(super) fn announces_limit(status: StatusCode) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS || status.as_u16() == 418
}

/// The end, by the steady clock, of the ban that a 418's `Retry-After`
/// dates: its headers alone tell it, before its body arrives.
pub(super) fn announced_ban(status: StatusCode, headers: &HeaderMap, now: Now) -> Option<i64> {
    if status.as_u16() != 418 {
        return None;
    }
    let pause_ms = i64::try_from(asked_pause_ms(headers)?).unwrap_or(i64::MAX);
    Some(now.steady_ms.saturating_add(pause_ms))
}

/// The pause an answer's `Retry-After` asks for, in milliseconds.
fn asked_pause_ms(headers: &HeaderMap) -> Option<u64> {
    header_number::<u64>(headers, RETRY_AFTER.as_str()).map(|seconds| seconds.saturating_mul(1_000))
}

/// What an answer of `status` and `headers` announces where its body never
/// comes: a 429 then limits every request, as nothing says that it is of new
/// orders alone.
pub(super) fn limit_without_body(
    status: StatusCode,
    headers: &HeaderMap,
    now: Now,
) -> Option<Limit> {
    let pause_ms = asked_pause_ms(headers).map(|ms| i64::try_from(ms).unwrap_or(i64::MAX));
    announced_limit(status, None, String::new(), pause_ms, now).0
}

/// What stands for the body of an answer whose body was lost to `err`.
pub(super) fn lost_body(err: reqwest::Error) -> String {
    format!("its body was lost: {}", chain(&err.without_url()))
}

/// An error and the errors under it, on one line.
pub(super) fn chain(err: &dyn StdError) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// A count an answer's `header` states: the request weight the IP used in
/// the current minute, or the new orders an account placed in a window.
pub(super) fn stated_count(headers: &HeaderMap, header: &str) -> Option<u32> {
    header_number::<u32>(headers, header)
}

/// An answer, read.
#[derive(Debug)]
pub(super) struct Answer {
    /// The pause or ban the answer announces.
    pub(super) limit: Option<Limit>,
    pub(super) result: Result<Value, Failure>,
}

/// What an answer says no request may do for a while, until a steady time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Limit {
    /// A 429's pause: nothing `scope` names goes before `until_ms`.
    Hold { until_ms: i64, scope: Scope },
    /// A 429 that arrived at `answered_ms` and names no pause for what
    /// `scope` limits. `named` is the limit that was met, such as 300 new
    /// orders, where its message says.
    Unstated {
        answered_ms: i64,
        scope: Scope,
        named: Option<u32>,
    },
    /// A 418's ban: nothing goes before `until_ms`.
    Ban { until_ms: i64 },
}

/// Reads an answer of `status`, `headers` and `body` that arrived at `now`,
/// whose counts [`stated_count`] reads from its headers alone, and whose
/// refusal `classify` gives a kind. A 418's ban ends when its `Retry-After`
/// says, or else when its message says, by the exchange's clock, or else
/// after Binance's shortest ban; its error names that end by the exchange's
/// clock. Until that clock is read, the exchange's time is the local
/// clock's guess, so a ban its message dates lasts at least Binance's
/// shortest.
pub(super) fn read(
    status: StatusCode,
    headers: &HeaderMap,
    body: String,
    now: Now,
    classify: Classify,
) -> Answer {
    let retry_after_ms = asked_pause_ms(headers);

    if status.is_success() {
        let result = serde_json::from_str::<Value>(&body).map_err(|err| Failure {
            error: ExchangeError::InvalidResponse {
                message: format!("failed to decode JSON body: {err}; body={body}"),
            },
            status: Some(status),
            retry_after_ms: None,
            answered_ms: Some(now.steady_ms),
        });
        return Answer {
            limit: None,
            result,
        };
    }

    let (kind, code, message) = match serde_json::from_str::<BinanceApiError>(&body) {
        Ok(api_error) => (
            classify(status, Some(api_error.code), &api_error.msg),
            Some(api_error.code),
            api_error.msg,
        ),
        Err(_) => (
            classify(status, None, &body),
            Some(i64::from(status.as_u16())),
            format!("http {status}: {body}"),
        ),
    };
    let pause_ms = retry_after_ms.map(|ms| i64::try_from(ms).unwrap_or(i64::MAX));
    let (limit, message) = announced_limit(status, code, message, pause_ms, now);
    Answer {
        limit,
        result: Err(Failure {
            error: ExchangeError::api(kind, code, message),
            status: Some(status),
            retry_after_ms,
            answered_ms: Some(now.steady_ms),
        }),
    }
}

/// The pause or the ban that a refusal of `status` and `code` announces, and
/// its message, which for a ban names the end. A 429 pauses for `pause_ms`,
/// or for a time it does not name; a 418 bans for `pause_ms`, or else until
/// the message says, or else for Binance's shortest ban, counted from `now`.
pub(super) fn announced_limit(
    status: StatusCode,
    code: Option<i64>,
    message: String,
    pause_ms: Option<i64>,
    now: Now,
) -> (Option<Limit>, String) {
    if status == StatusCode::TOO_MANY_REQUESTS {
        let scope = match code {
            Some(-1015) => Scope::Orders,
            _ => Scope::All,
        };
        let limit = match pause_ms {
            Some(pause_ms) => Limit::Hold {
                until_ms: now.steady_ms.saturating_add(pause_ms),
                scope,
            },
            None => Limit::Unstated {
                answered_ms: now.steady_ms,
                scope,
                named: number_after(&message, "current limit is "),
            },
        };
        return (Some(limit), message);
    }
    if status.as_u16() != 418 {
        return (None, message);
    }
    let shortest_ban_ms = now.steady_ms.saturating_add(DEFAULT_BAN_MS);
    let banned_until = number_after::<TimestampMs>(&message, "banned until ");
    let until_ms = match (pause_ms, banned_until) {
        (Some(pause_ms), _) => now.steady_ms.saturating_add(pause_ms),
        (None, Some(until_ms)) if now.synced => now.on_steady(until_ms),
        (None, Some(until_ms)) => now.on_steady(until_ms).max(shortest_ban_ms),
        (None, None) => shortest_ban_ms,
    };
    let message = format!(
        "binance has banned this ip until {}, and no request is sent to it before then: \
         {message}",
        ms_to_rfc3339(now.on_exchange(until_ms))
    );
    (Some(Limit::Ban { until_ms }), message)
}

/// The JSON of an error body that carries `data`, as the 400 and the 409
/// answering a cancel-replace's halves do; `None` for any other body.
pub(super) fn refusal_data(body: &str) -> Option<Value> {
    serde_json::from_str::<Value>(body)
        .ok()
        .filter(|value| value.get("data").is_some_and(Value::is_object))
}

/// The signature a REST request's `query` carries.
pub(super) fn signature_of(query: &str) -> Option<&str> {
    query
        .rsplit_once("signature=")
        .map(|(_, signature)| signature)
}

/// `text` without `signature` or `api_key`: for an answer, such as a
/// proxy's error page, that echoes the request it got.
pub(super) fn scrub(mut text: String, signature: Option<&str>, api_key: Option<&str>) -> String {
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

/// The number that stands right after `words` in a refusal's message: the end
/// of a ban by the exchange's clock, `IP banned until 1659146400000.`, or the
/// limit new orders met, `Too many new orders; current limit is 300 orders per
/// 10 SECOND.`
fn number_after<T: FromStr>(message: &str, words: &str) -> Option<T> {
    let (_, rest) = message.split_once(words)?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

#[cfg(test)]
mod tests;
