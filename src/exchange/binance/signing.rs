//! Binance's signing sequences: one for its signed REST endpoints, Spot's and
//! the futures' alike, and another for Spot's WebSocket API. The functions
//! here are pure — the caller supplies the secret and the timestamp — so a
//! signature is reproducible and can be checked against fixed vectors.
//!
//! Since 2026-01-15, Binance signs a Spot request's payload as it is
//! percent-encoded and refuses a signature computed over the raw values
//! with -1022 (the Spot API changelog's entry of 2025-12-17). The sequence:
//!
//! 1. Each parameter is written `name=value`, in the order given, and the
//!    pairs are joined with `&`; `recvWindow` then `timestamp` come last.
//! 2. Each name and value is percent-encoded as RFC 3986 encodes a
//!    component: the unreserved `A-Z a-z 0-9 - . _ ~` stay as they are, and
//!    every other byte of the UTF-8 text becomes `%XX` in uppercase hex, a
//!    space `%20` rather than `+`, so a value reads back the same whichever
//!    way the exchange decodes `+`.
//! 3. The signature is the hex HMAC-SHA256 of that encoded string under the
//!    secret, appended last as `&signature=`.
//!
//! The encoded string is what goes on the wire, byte for byte: it is
//! encoded once, here, and nothing re-encodes it or re-orders it after it
//! is signed. The futures APIs state the same signature over the query
//! string and no encoding of it, so theirs is over what is sent as well.
//!
//! A WebSocket API call carries its parameters as JSON, and its signature is
//! of another string ([`call_signature`]): the parameters sorted by name,
//! each written `name=value` with its value's raw UTF-8 text, joined with
//! `&` and percent-encoded nowhere.
//!
//! `tests/fixtures/binance_signing_cases.json`, which
//! `spikes/binance-signing/signing_cases.py` writes, holds both to
//! Binance's own worked examples and to the cases they leave open.

use hmac::{Hmac, Mac};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use sha2::Sha256;

use crate::{ExchangeError, TimestampMs};

type HmacSha256 = Hmac<Sha256>;

/// Every byte but RFC 3986's unreserved characters, which stay as they are.
const COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// `params` percent-encoded and joined in the order given.
pub(super) fn encode_query(params: &[(&str, String)]) -> String {
    let mut query = String::new();
    for (name, value) in params {
        if !query.is_empty() {
            query.push('&');
        }
        query.extend(utf8_percent_encode(name, COMPONENT));
        query.push('=');
        query.extend(utf8_percent_encode(value, COMPONENT));
    }
    query
}

/// The hex-encoded HMAC-SHA256 of `query` under `secret`.
pub(super) fn sign(secret: &str, query: &str) -> Result<String, ExchangeError> {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).map_err(|err| {
        ExchangeError::InvalidRequest {
            message: format!("invalid HMAC secret: {err}"),
        }
    })?;
    mac.update(query.as_bytes());
    Ok(hex::encode(mac.finalize().into_bytes()))
}

/// The complete query string for a signed endpoint: `params`, then
/// `recvWindow` and `timestamp`, encoded, then the signature over exactly
/// that encoded string.
pub(super) fn signed_query(
    secret: &str,
    params: &[(&str, String)],
    recv_window_ms: u64,
    timestamp_ms: TimestampMs,
) -> Result<String, ExchangeError> {
    let mut params = params.to_vec();
    params.push(("recvWindow", recv_window_ms.to_string()));
    params.push(("timestamp", timestamp_ms.to_string()));

    let query = encode_query(&params);
    let signature = sign(secret, &query)?;

    Ok(format!("{query}&signature={signature}"))
}

/// What a WebSocket API call with `params`, its `apiKey` and `timestamp`
/// among them, signs: the parameters sorted by name, their raw text joined.
fn call_payload(params: &[(&str, String)]) -> String {
    let mut sorted: Vec<&(&str, String)> = params.iter().collect();
    sorted.sort_by_key(|(name, _)| *name);
    let pairs: Vec<String> = sorted
        .into_iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    pairs.join("&")
}

/// The signature of a WebSocket API call with `params`, every parameter it
/// carries but the signature itself, in any order.
pub(super) fn call_signature(
    secret: &str,
    params: &[(&str, String)],
) -> Result<String, ExchangeError> {
    sign(secret, &call_payload(params))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    /// The cases an independent model wrote: Binance's worked examples, and
    /// the encodings they leave open.
    const CASES: &str = include_str!("../../../tests/fixtures/binance_signing_cases.json");

    #[derive(Deserialize)]
    struct Cases {
        format: u32,
        cases: Vec<Case>,
        calls: Vec<Call>,
    }

    /// A WebSocket API call: its parameters, but for the signature, in the
    /// order the call carries them.
    #[derive(Deserialize)]
    struct Call {
        name: String,
        signer: String,
        params: Vec<(String, String)>,
        payload: String,
        signature: String,
    }

    #[derive(Deserialize)]
    struct Case {
        name: String,
        signer: String,
        params: Vec<(String, String)>,
        recv_window_ms: u64,
        timestamp_ms: TimestampMs,
        payload: String,
        signature: String,
    }

    fn fixture() -> Cases {
        let cases: Cases = serde_json::from_str(CASES).expect("signing cases");
        assert_eq!(cases.format, 1, "a signing case format this test reads");
        cases
    }

    fn cases() -> Vec<Case> {
        fixture().cases
    }

    #[test]
    fn every_call_case_is_reproduced_byte_for_byte() {
        let calls = fixture().calls;
        assert!(calls.len() >= 5, "found {} call cases", calls.len());
        for call in &calls {
            let params: Vec<(&str, String)> = call
                .params
                .iter()
                .map(|(name, value)| (name.as_str(), value.clone()))
                .collect();
            assert_eq!(call_payload(&params), call.payload, "{}", call.name);
            assert_eq!(
                call_signature(&call.signer, &params).expect("a signature"),
                call.signature,
                "{}",
                call.name
            );
        }
        // Binance's worked examples are among them, under the signatures its
        // documentation states.
        for (name, signature) in [
            (
                "binance_documented_call_ascii",
                "aa1b5712c094bc4e57c05a1a5c1fd8d88dcd628338ea863fec7b88e59fe2db24",
            ),
            (
                "binance_documented_call_unicode",
                "b33892ae8e687c939f4468c6268ddd4c40ac1af18ad19a064864c47bae0752cd",
            ),
        ] {
            let call = calls
                .iter()
                .find(|call| call.name == name)
                .unwrap_or_else(|| panic!("{name} is missing"));
            assert_eq!(call.signature, signature, "{name}");
        }
    }

    #[test]
    fn every_signing_case_is_reproduced_byte_for_byte() {
        let cases = cases();
        assert!(cases.len() >= 10, "found {} signing cases", cases.len());
        for case in cases {
            let params: Vec<(&str, String)> = case
                .params
                .iter()
                .map(|(name, value)| (name.as_str(), value.clone()))
                .collect();
            let query = signed_query(
                &case.signer,
                &params,
                case.recv_window_ms,
                case.timestamp_ms,
            )
            .expect("signed query");
            assert_eq!(
                query,
                format!("{}&signature={}", case.payload, case.signature),
                "{}",
                case.name
            );
            assert_eq!(
                sign(&case.signer, &case.payload).expect("signature"),
                case.signature,
                "{}",
                case.name
            );
        }
    }

    // The documented examples are among the cases, under their documented
    // signatures: the model cannot drift from Binance's own vectors.
    #[test]
    fn binances_worked_examples_are_among_the_cases() {
        let cases = cases();
        for (name, signature) in [
            (
                "binance_documented_ascii",
                "c8db56825ae71d6d79447849e617115f4a920fa2acdcab2b053c4b2838bd6b71",
            ),
            (
                "binance_documented_unicode",
                "e1353ec6b14d888f1164ae9af8228a3dbd508bc82eb867db8ab6046442f33ef3",
            ),
            (
                "binance_documented_linear",
                "3c661234138461fcc7a7d8746c6558c9842d4e10870d2ecbedf7777cad694af9",
            ),
        ] {
            let case = cases
                .iter()
                .find(|case| case.name == name)
                .unwrap_or_else(|| panic!("{name} is missing"));
            assert_eq!(case.signature, signature, "{name}");
        }
    }

    // RFC 4231 HMAC-SHA256 test case 2: pins the primitive itself, independent
    // of any Binance-shaped input.
    #[test]
    fn sign_matches_rfc_4231_case_2() {
        assert_eq!(
            sign("Jefe", "what do ya want for nothing?").expect("signature"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    // Every ASCII character, one at a time: the unreserved ones as they
    // are, every other one as its byte in uppercase hex, a space included.
    #[test]
    fn a_component_keeps_only_the_unreserved_characters() {
        for byte in 0u8..0x80 {
            let character = char::from(byte);
            let encoded = encode_query(&[("v", character.to_string())]);
            let value = encoded.strip_prefix("v=").expect("one pair");
            if character.is_ascii_alphanumeric() || "-._~".contains(character) {
                assert_eq!(value, character.to_string(), "{byte:#04x}");
            } else {
                assert_eq!(value, format!("%{byte:02X}"), "{byte:#04x}");
            }
        }
    }

    #[test]
    fn an_empty_query_encodes_to_nothing() {
        assert_eq!(encode_query(&[]), "");
    }
}
