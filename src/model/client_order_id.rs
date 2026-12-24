//! Spot client order IDs: one chosen for an order before its request, from
//! what the order is, so that the same order asked for again carries the
//! ID it had and is looked up by it before anything is sent again (ADR 0002
//! §9, on Spot). An ID is `<prefix>-<owner tag>-<sequence>`:
//!
//! - the prefix says what the order is ([`SpotOrderLeg`]);
//! - the owner tag is 8 lowercase base-36 digits of the SHA-256 of what
//!   owns the order: a run's ID, or a store's;
//! - the sequence, in lowercase base 36, tells the owner's orders apart: the
//!   open time of the bar a run decided on, or the number of the operation
//!   a store gave a replacement.
//!
//! A run's ID or a store's is too long to stand in an ID itself, as
//! `qf-{run_id}-{seq}` would have it: Binance takes 36 characters at most,
//! and the longest ID here is 35. Binance holds an ID unique only among
//! open orders, so the sequence, not the exchange, keeps two orders of one
//! owner apart.

use sha2::{Digest, Sha256};
use std::fmt;

use super::ModelError;

/// The most characters a client order ID holds.
const MAX_LEN: usize = 36;

const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";

/// How many base-36 digits of the owner's digest an ID carries.
const TAG_DIGITS: usize = 8;

/// What a Spot order is, as the first part of its client ID says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SpotOrderLeg {
    /// A run's entry: `qf-entry`.
    Entry,
    /// A run's exit: `qf-exit`.
    Exit,
    /// A dry run's simulated order, which no exchange sees: `qf-dry`.
    Dry,
    /// An operator's close of a run's position, or of a free balance:
    /// `manual-close`.
    Close,
    /// The order that replaces a resting one: `qf-repl`.
    Replacement,
    /// A limit order an operator places: `qf-place`.
    Placement,
}

impl SpotOrderLeg {
    pub const ALL: [Self; 6] = [
        Self::Entry,
        Self::Exit,
        Self::Dry,
        Self::Close,
        Self::Replacement,
        Self::Placement,
    ];

    /// The ID's first part.
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Entry => "qf-entry",
            Self::Exit => "qf-exit",
            Self::Dry => "qf-dry",
            Self::Close => "manual-close",
            Self::Replacement => "qf-repl",
            Self::Placement => "qf-place",
        }
    }
}

/// A Spot order's client ID, chosen before its request.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SpotClientOrderId(String);

impl SpotClientOrderId {
    /// The ID of `owner`'s `leg` numbered `sequence`: the same three give
    /// the same ID, every time.
    pub fn new(leg: SpotOrderLeg, owner: &str, sequence: u64) -> Self {
        Self(format!(
            "{}-{}-{}",
            leg.prefix(),
            owner_tag(owner),
            to_base36(sequence)
        ))
    }

    /// An ID an operator chose: 1 to 36 characters, each a letter, a
    /// digit, or one of `.`, `:`, `/`, `_` and `-`, which is what the
    /// exchanges take. One that begins as the IDs of a run's, a close's or
    /// a replacement's orders do is refused: a lookup by such an ID would
    /// take the operator's order for its own. `qf-place-`, which an
    /// operator's own placement derives, is the operator's.
    pub fn parse(raw: &str) -> Result<Self, ModelError> {
        let allowed =
            |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '/' | '_' | '-');
        if raw.is_empty() || raw.len() > MAX_LEN || !raw.chars().all(allowed) {
            return Err(ModelError::InvalidIdentifier {
                what: "client order id",
                value: raw.to_string(),
                rule: "1 to 36 letters, digits, '.', ':', '/', '_' or '-'",
            });
        }
        let reserved = [
            SpotOrderLeg::Entry,
            SpotOrderLeg::Exit,
            SpotOrderLeg::Dry,
            SpotOrderLeg::Close,
            SpotOrderLeg::Replacement,
        ];
        let kept = |leg: &SpotOrderLeg| {
            raw.strip_prefix(leg.prefix())
                .is_some_and(|rest| rest.starts_with('-'))
        };
        if reserved.iter().any(kept) {
            return Err(ModelError::InvalidIdentifier {
                what: "client order id",
                value: raw.to_string(),
                rule: "qf-entry-, qf-exit-, qf-dry-, manual-close- and qf-repl- begin the IDs of \
                       the orders that runs, closes and replacements send; choose another",
            });
        }
        Ok(Self(raw.to_string()))
    }

    /// Whether `id`, an order's as an exchange reports it, is one QuantForge
    /// gave to an order of another owner than `owner`: another run's, or an
    /// operator's. An ID that names no owner, as those of 0.2.0 do not
    /// (`manual-close-<ms>`), is nobody's that is known.
    pub fn is_anothers(id: &str, owner: &str) -> bool {
        SpotOrderLeg::ALL.iter().any(|leg| {
            id.strip_prefix(leg.prefix())
                .and_then(|rest| rest.strip_prefix('-'))
                .and_then(|rest| rest.split_once('-'))
                .is_some_and(|(tag, _)| tag.len() == TAG_DIGITS && tag != owner_tag(owner))
        })
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Display for SpotClientOrderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The first 8 bytes of `owner`'s SHA-256, as 8 base-36 digits.
fn owner_tag(owner: &str) -> String {
    let digest = Sha256::digest(owner.as_bytes());
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    // 36^8 fits a u64, so the remainder is exact.
    let tag = u64::from_be_bytes(first) % 36u64.pow(TAG_DIGITS as u32);
    format!("{:0>width$}", to_base36(tag), width = TAG_DIGITS)
}

/// `value` in lowercase base 36, without leading zeros.
fn to_base36(mut value: u64) -> String {
    let mut digits = Vec::new();
    loop {
        digits.push(DIGITS[(value % 36) as usize]);
        value /= 36;
        if value == 0 {
            break;
        }
    }
    digits
        .iter()
        .rev()
        .map(|&digit| char::from(digit))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_owner_leg_and_sequence_give_the_same_id_and_any_other_another() {
        let run = "qf-0123456789abcdef0123456789abcdef";
        let entry = SpotClientOrderId::new(SpotOrderLeg::Entry, run, 1_792_454_400_000);
        assert_eq!(
            entry,
            SpotClientOrderId::new(SpotOrderLeg::Entry, run, 1_792_454_400_000)
        );
        assert!(entry.as_str().starts_with("qf-entry-"), "{entry}");
        let others = [
            SpotClientOrderId::new(SpotOrderLeg::Exit, run, 1_792_454_400_000),
            SpotClientOrderId::new(SpotOrderLeg::Entry, run, 1_792_454_460_000),
            SpotClientOrderId::new(SpotOrderLeg::Entry, "another run", 1_792_454_400_000),
        ];
        for other in others {
            assert_ne!(entry, other);
        }
    }

    #[test]
    fn an_id_is_the_prefix_an_eight_digit_owner_tag_and_the_sequence_in_base_36() {
        let id = SpotClientOrderId::new(SpotOrderLeg::Replacement, "a store", 36 * 36 + 35);
        let parts: Vec<&str> = id.as_str().rsplitn(3, '-').collect();
        let [sequence, tag, prefix] = parts.as_slice() else {
            panic!("three parts: {id}");
        };
        assert_eq!(*prefix, "qf-repl");
        assert_eq!(*sequence, "10z");
        assert_eq!(tag.len(), 8, "{id}");
        assert!(
            tag.bytes()
                .all(|byte| byte.is_ascii_digit() || byte.is_ascii_lowercase()),
            "{id}"
        );
        assert_eq!(to_base36(0), "0");
    }

    #[test]
    fn an_operators_id_is_taken_as_written_within_36_characters_the_exchanges_take() {
        for raw in ["a", "my-order_1.2:3/4", &"x".repeat(36)] {
            let id = SpotClientOrderId::parse(raw).expect("an id");
            assert_eq!(id.as_str(), raw);
        }
        for raw in ["", " padded", "with space", "naïve", &"x".repeat(37)] {
            let error = SpotClientOrderId::parse(raw).expect_err("refused");
            assert!(
                error.to_string().contains("1 to 36 letters, digits"),
                "{raw:?}: {error}"
            );
        }
    }

    #[test]
    fn an_operators_id_never_begins_as_the_ids_of_runs_closes_and_replacements_do() {
        for leg in SpotOrderLeg::ALL {
            let generated = SpotClientOrderId::new(leg, "any owner", 7);
            let chosen = SpotClientOrderId::parse(generated.as_str());
            if leg == SpotOrderLeg::Placement {
                assert_eq!(chosen.expect("the operator's").as_str(), generated.as_str());
            } else {
                let error = chosen.expect_err("refused");
                assert!(
                    error
                        .to_string()
                        .contains("begin the IDs of the orders that runs"),
                    "{generated}: {error}"
                );
            }
        }
        for raw in [
            "qf-entryway",
            "QF-REPL-abc",
            "my-qf-repl-1",
            "manual-closer",
        ] {
            SpotClientOrderId::parse(raw).expect("not reserved");
        }
    }

    #[test]
    fn an_order_of_another_owner_is_told_by_its_id_and_one_that_names_none_is_not() {
        let owner = "run-1";
        for leg in SpotOrderLeg::ALL {
            let own = SpotClientOrderId::new(leg, owner, 7);
            assert!(!SpotClientOrderId::is_anothers(own.as_str(), owner));
            let other = SpotClientOrderId::new(leg, "run-2", 7);
            assert!(SpotClientOrderId::is_anothers(other.as_str(), owner));
        }
        for raw in [
            "",
            "web_1a2b3c4d",
            "qf-exit",
            "qf-exits-0123abcd-7",
            "my-qf-exit-0123abcd-7",
            // As 0.2.0 named a run's order and an operator's close.
            "qf-1a2b3c-exit-1786066000000-9f",
            "manual-close-1786066000000",
        ] {
            assert!(!SpotClientOrderId::is_anothers(raw, owner), "{raw:?}");
        }
    }

    #[test]
    fn the_longest_id_fits_the_36_characters_an_exchange_takes() {
        for leg in SpotOrderLeg::ALL {
            let id = SpotClientOrderId::new(leg, "any owner", u64::MAX);
            assert!(
                id.as_str().len() <= MAX_LEN,
                "{id} is {} long",
                id.as_str().len()
            );
            assert!(id.as_str().starts_with(leg.prefix()), "{id}");
        }
        let longest = SpotClientOrderId::new(SpotOrderLeg::Close, "any owner", u64::MAX);
        assert_eq!(longest.as_str().len(), 35);
    }
}
