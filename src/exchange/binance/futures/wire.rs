//! Reading what Binance's futures answer. Amounts come as strings and are
//! read exactly, digit for digit and scale included; the few that come as
//! JSON numbers are whole ones, and are read as integers. No amount is ever
//! a float: a number with a fraction where a whole one belongs fails as an
//! answer that cannot be read.

use rust_decimal::Decimal;
use serde::Deserialize;
use serde::de::{DeserializeOwned, Deserializer, Error as _};
use serde_json::Value;

use crate::ExchangeError;
use crate::model::{Asset, Money, Price, Symbol};

/// An answer that cannot be read.
pub(super) fn unreadable(message: impl Into<String>) -> ExchangeError {
    ExchangeError::InvalidResponse {
        message: message.into(),
    }
}

/// `answer` as `T`; `what` names it where it cannot be read.
pub(super) fn decode<T: DeserializeOwned>(answer: Value, what: &str) -> Result<T, ExchangeError> {
    serde_json::from_value(answer)
        .map_err(|err| unreadable(format!("failed to decode binance's {what}: {err}")))
}

/// The rows of an answer that is one object on one line and an array of
/// them on the other.
pub(super) fn rows(answer: Value) -> Vec<Value> {
    match answer {
        Value::Array(rows) => rows,
        one => vec![one],
    }
}

/// A decimal as Binance writes one: digits, a sign where it is negative and
/// a fraction where it has one. Its scale is kept. An exponent, a separator
/// or more digits than a decimal holds is refused, never rounded.
pub(super) fn decimal(text: &str) -> Result<Decimal, String> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let plain = !digits.is_empty()
        && digits
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
        && digits.bytes().filter(|byte| *byte == b'.').count() <= 1
        && !digits.starts_with('.')
        && !digits.ends_with('.');
    plain
        .then(|| Decimal::from_str_exact(text).ok())
        .flatten()
        .ok_or_else(|| format!("{text:?} is no decimal"))
}

/// A decimal field, which Binance writes as a string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Exact(pub(super) Decimal);

impl<'de> Deserialize<'de> for Exact {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        decimal(&text).map(Self).map_err(D::Error::custom)
    }
}

impl Exact {
    /// The amount without its sign, scale kept.
    pub(super) fn magnitude(self) -> Decimal {
        self.0.abs()
    }

    /// This many of `asset`.
    pub(super) fn of(self, asset: &Asset) -> Money {
        Money::new(self.0, asset.clone())
    }

    /// A price, where Binance gave one: it writes 0 for none.
    pub(super) fn price(self) -> Option<Price> {
        Price::new(self.0).ok()
    }
}

/// The symbol Binance names, as the model holds one.
pub(super) fn symbol(text: &str) -> Result<Symbol, ExchangeError> {
    Symbol::new(text).map_err(|err| unreadable(format!("binance named the symbol {text:?}: {err}")))
}

/// The asset Binance names.
pub(super) fn asset(text: &str) -> Result<Asset, ExchangeError> {
    Ok(Asset::new(text)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_decimal_is_read_digit_for_digit_and_anything_else_is_refused() {
        for text in [
            "0",
            "0.10",
            "-0.00000156",
            "122607.35137903",
            "4529764",
            "0.0001000",
        ] {
            assert_eq!(decimal(text).expect("a decimal").to_string(), text);
        }
        // A zero keeps its scale, and loses a sign it cannot have.
        assert_eq!(decimal("-0.00").expect("zero").abs().to_string(), "0.00");
        for text in [
            "",
            "-",
            ".5",
            "5.",
            "1e5",
            "1E-7",
            "+1",
            "1_000",
            "1,000",
            " 1",
            "NaN",
            "0x10",
            "1.2.3",
            "79228162514264337593543950336",
            // One digit more than a decimal holds: refused, never rounded.
            "0.12345678901234567890123456789",
        ] {
            assert!(decimal(text).is_err(), "{text:?} was read");
        }
    }

    #[test]
    fn an_amount_field_is_a_string_and_never_a_json_number() {
        let exact: Exact = decode(json!("48733.10000000"), "price").expect("a decimal");
        assert_eq!(exact.0.to_string(), "48733.10000000");
        for number in [json!(48733.1), json!(48733), json!(null), json!("1e3")] {
            let error = decode::<Exact>(number.clone(), "price").expect_err("no string");
            assert_eq!(
                error.kind(),
                crate::ExchangeErrorKind::InvalidResponse,
                "{number}"
            );
        }
    }

    #[test]
    fn a_zero_is_no_price_and_a_magnitude_keeps_the_scale() {
        assert_eq!(Exact(decimal("0").expect("zero")).price(), None);
        assert_eq!(Exact(decimal("0.00").expect("zero")).price(), None);
        let price = Exact(decimal("0.10").expect("a tick"))
            .price()
            .expect("a price");
        assert_eq!(price.to_string(), "0.10");
        let short = Exact(decimal("-12.31427700").expect("a notional"));
        assert_eq!(short.magnitude().to_string(), "12.31427700");
    }

    #[test]
    fn one_object_and_an_array_of_them_are_both_rows() {
        assert_eq!(rows(json!({ "symbol": "BTCUSDT" })).len(), 1);
        assert_eq!(rows(json!([{ "symbol": "A" }, { "symbol": "B" }])).len(), 2);
        assert!(rows(json!([])).is_empty());
    }
}
