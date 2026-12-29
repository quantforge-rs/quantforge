//! The key an account's stream of events is opened by. Each line has its
//! own, at its own path, and keeps it for 60 minutes unless it is renewed.
//!
//! - **Asked for with `POST …/listenKey`.** An account has one key on a
//!   line: where it has one already, Binance answers with that key and
//!   keeps it for another 60 minutes, and otherwise makes one. So asking
//!   again is safe, and two programs that follow one account hold the same
//!   key.
//! - **Kept with `PUT …/listenKey`,** for another 60 minutes. A key that
//!   Binance no longer holds is refused with −1125, "This listenKey does
//!   not exist.", and is then asked for anew.
//! - **Never closed.** `DELETE …/listenKey` ends the key, and with it the
//!   stream of whoever else follows the account by it: the key is the
//!   account's, and not this process's to end. It runs out by itself, an
//!   hour after it was last kept.
//!
//! Each of the two is what Binance calls a `USER_STREAM` request: it
//! carries the API key and no signature, and takes no parameter. It weighs
//! 1, and waits its turn and goes again as a read does.
//!
//! Whoever holds the key reads the account's events, so it is kept out of
//! everything that is printed: a log, an error, and this type's own
//! `Debug`.

use std::fmt;

use serde_json::Value;
use url::Url;

use super::super::transport::{Effect, Request};
use super::client::BinanceFuturesClient;
use super::wire::unreadable;
use crate::ExchangeError;

/// Binance's code for a key it does not hold.
const NO_SUCH_KEY: i64 = -1125;

/// The key of one account's stream on one line.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ListenKey(String);

impl fmt::Debug for ListenKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ListenKey(…)")
    }
}

impl ListenKey {
    /// The key `answer` states. Binance writes one in letters and digits,
    /// and anything else is no key: it is a part of the stream's path.
    fn stated(answer: Value, line: &str) -> Result<Self, ExchangeError> {
        // What the answer held may be a key, and stays out of the error.
        let none = || unreadable(format!("binance's {line} answered with no listen key"));
        // An object's member of that name, and nothing a list could pass
        // for one.
        let key = answer
            .get("listenKey")
            .and_then(Value::as_str)
            .ok_or_else(none)?;
        let plain = !key.is_empty()
            && key.len() <= 256
            && key.bytes().all(|byte| byte.is_ascii_alphanumeric());
        if !plain {
            return Err(none());
        }
        Ok(Self(key.to_string()))
    }

    /// Where the stream this key opens is served on the route at
    /// `private_stream`: `ws/<key>` under it.
    pub(super) fn served_at(&self, private_stream: &Url) -> Result<Url, ExchangeError> {
        private_stream
            .join(&format!("ws/{}", self.0))
            .map_err(|_| ExchangeError::InvalidRequest {
                message: "the account stream's path could not be joined to its route".to_string(),
            })
    }
}

/// Whether `error` is Binance's word that it holds no such key.
pub(super) fn is_gone(error: &ExchangeError) -> bool {
    matches!(error, ExchangeError::Api { code: Some(code), .. } if *code == NO_SUCH_KEY)
}

impl BinanceFuturesClient {
    /// The key of the account's stream on this line: the one the account
    /// has, kept for another hour, or a new one.
    pub(super) async fn listen_key(&self) -> Result<ListenKey, ExchangeError> {
        let path = self.line.paths.listen_key;
        let request = Request::keyed(Effect::StreamKey, path).on(self.lane);
        let answer = self.transport.send(request).await?;
        ListenKey::stated(answer, self.line.product.name)
    }

    /// Keeps the account's key on this line for another hour, and answers
    /// the key Binance then holds. [`is_gone`] tells the refusal of a key
    /// it no longer holds.
    pub(super) async fn keep_listen_key(&self) -> Result<ListenKey, ExchangeError> {
        let path = self.line.paths.listen_key;
        let request = Request::keyed(Effect::StreamKeyRenewal, path).on(self.lane);
        let answer = self.transport.send(request).await?;
        ListenKey::stated(answer, self.line.product.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExchangeErrorKind;
    use serde_json::json;

    const KEY: &str = "pqiamnbvcxzlkjhgfdsapoiuytrewqmnbvcxzlkjhgfdsapoiuytrewqzxcvbnma";

    #[test]
    fn a_key_is_letters_and_digits_and_nothing_else_is_one() {
        let key = ListenKey::stated(json!({ "listenKey": KEY }), "usd-m futures").expect("a key");
        assert_eq!(key, ListenKey(KEY.to_string()));
        for no_key in [
            json!({}),
            json!({ "listenKey": "" }),
            json!({ "listenKey": 7 }),
            json!({ "listenKey": "a/b" }),
            json!({ "listenKey": "a?b=c" }),
            json!({ "listenKey": "../ws" }),
            json!({ "listenKey": "a b" }),
            json!([KEY]),
        ] {
            let error = ListenKey::stated(no_key.clone(), "usd-m futures").expect_err("no key");
            assert_eq!(error.kind(), ExchangeErrorKind::InvalidResponse, "{no_key}");
            assert_eq!(
                error.to_string(),
                "invalid response: binance's usd-m futures answered with no listen key"
            );
        }
    }

    #[test]
    fn each_line_serves_a_keys_stream_under_its_own_route() {
        let key = ListenKey(KEY.to_string());
        for (route, served) in [
            (
                "wss://fstream.binance.com/private/",
                format!("wss://fstream.binance.com/private/ws/{KEY}"),
            ),
            (
                "wss://dstream.binance.com/",
                format!("wss://dstream.binance.com/ws/{KEY}"),
            ),
            (
                "ws://127.0.0.1:8080/private/",
                format!("ws://127.0.0.1:8080/private/ws/{KEY}"),
            ),
        ] {
            let route = Url::parse(route).expect("a route");
            assert_eq!(key.served_at(&route).expect("a url").as_str(), served);
        }
    }

    #[test]
    fn a_key_is_never_printed() {
        let key = ListenKey(KEY.to_string());
        assert_eq!(format!("{key:?}"), "ListenKey(…)");
    }

    #[test]
    fn only_binances_own_code_says_a_key_is_gone() {
        let gone = ExchangeError::api(
            ExchangeErrorKind::InvalidRequest,
            Some(-1125),
            "This listenKey does not exist.",
        );
        assert!(is_gone(&gone));
        let other = ExchangeError::api(ExchangeErrorKind::InvalidRequest, Some(-1100), "illegal");
        assert!(!is_gone(&other));
        assert!(!is_gone(&ExchangeError::MissingCredentials));
    }
}
