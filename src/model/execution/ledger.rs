//! Ledger entries as the ledger keeps them.

use super::{ExecutionScope, disagrees, from_stored, to_stored};
use crate::model::ModelError;
use crate::model::futures::{LedgerEntry, LedgerKind, PositionCycleId};
use crate::model::identity::plain_text;
use serde::{Deserialize, Serialize};

/// The version of [`LedgerEntryRecord`]'s stored form.
pub const LEDGER_RECORD_FORMAT: u32 = 1;

const RECORD: &str = "ledger entry record";

/// One entry of a venue's income records or transaction log as the ledger
/// keeps it, with the position cycle it was counted to. An entry is
/// recorded once, under its venue's kind and ID for it, and never changed:
/// the same entry read twice, by two reads whose windows overlap or by a
/// process that started again, is one row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "LedgerEntryRecordParts")]
pub struct LedgerEntryRecord {
    format: u32,
    scope: ExecutionScope,
    entry: LedgerEntry,
    cycle: Option<PositionCycleId>,
}

impl LedgerEntryRecord {
    /// An entry of `scope`'s account on its product line. One counted to a
    /// position cycle names it; an entry of no position, a transfer among
    /// them, names none.
    pub fn new(
        scope: ExecutionScope,
        entry: LedgerEntry,
        cycle: Option<PositionCycleId>,
    ) -> Result<Self, ModelError> {
        Self::try_from(LedgerEntryRecordParts {
            format: LEDGER_RECORD_FORMAT,
            scope,
            entry,
            cycle,
        })
    }

    pub const fn format(&self) -> u32 {
        self.format
    }

    pub fn scope(&self) -> &ExecutionScope {
        &self.scope
    }

    pub fn entry(&self) -> &LedgerEntry {
        &self.entry
    }

    /// What the entry records, which its venue's ID is unique within.
    pub fn kind(&self) -> &LedgerKind {
        &self.entry.kind
    }

    /// The venue's ID for the entry.
    pub fn id(&self) -> &str {
        &self.entry.id
    }

    pub const fn cycle(&self) -> Option<PositionCycleId> {
        self.cycle
    }

    pub fn to_stored(&self) -> Result<String, ModelError> {
        to_stored(RECORD, self)
    }

    pub fn from_stored(text: &str) -> Result<Self, ModelError> {
        from_stored(RECORD, LEDGER_RECORD_FORMAT, text)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LedgerEntryRecordParts {
    format: u32,
    scope: ExecutionScope,
    entry: LedgerEntry,
    cycle: Option<PositionCycleId>,
}

impl TryFrom<LedgerEntryRecordParts> for LedgerEntryRecord {
    type Error = ModelError;

    fn try_from(parts: LedgerEntryRecordParts) -> Result<Self, Self::Error> {
        if parts.format != LEDGER_RECORD_FORMAT {
            return Err(ModelError::UnsupportedFormat {
                record: RECORD,
                found: parts.format,
                expected: LEDGER_RECORD_FORMAT,
            });
        }
        let entry = &parts.entry;
        if entry.exchange != parts.scope.exchange() {
            return Err(disagrees(
                RECORD,
                format!(
                    "its entry is of {}, and its scope is {}'s",
                    entry.exchange,
                    parts.scope.exchange()
                ),
            ));
        }
        if let Some(instrument) = &entry.instrument {
            parts.scope.holding(RECORD, instrument)?;
        }
        // A store finds the entry by both: neither may hold what a key
        // cannot, and a kind's word is the venue's own where it is no kind
        // of ours.
        if !plain_text(&entry.id, 128) {
            return Err(ModelError::InvalidIdentifier {
                what: "ledger entry id",
                value: entry.id.clone(),
                rule: "1 to 128 characters without spaces",
            });
        }
        if !plain_text(entry.kind.as_str(), 64) {
            return Err(ModelError::InvalidIdentifier {
                what: "ledger entry kind",
                value: entry.kind.as_str().to_string(),
                rule: "1 to 64 characters without spaces",
            });
        }
        if parts.cycle.is_some() && entry.instrument.is_none() {
            return Err(disagrees(
                RECORD,
                "it names a position cycle and no instrument, and a cycle is one instrument's",
            ));
        }
        Ok(Self {
            format: parts.format,
            scope: parts.scope,
            entry: parts.entry,
            cycle: parts.cycle,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::futures::{OwnerTag, ProfileId, ProfileIdentity};
    use crate::model::{
        AccountRef, Asset, Category, Environment, ExchangeId, InstrumentId, Money, Symbol, Venue,
        VenueAccountId, VenueTradeId,
    };
    use rust_decimal::Decimal;
    use std::str::FromStr;

    fn scope() -> ExecutionScope {
        let account = VenueAccountId::issued("9001234").expect("an account id");
        let identity = ProfileIdentity::new(
            ProfileId::new("main").expect("a profile id"),
            AccountRef::new(Venue::Binance, Environment::Demo, account).expect("an account"),
            Category::Linear,
            OwnerTag::new("k3x9p2").expect("an owner tag"),
        )
        .expect("an identity");
        ExecutionScope::of_profile(&identity)
    }

    fn instrument(exchange: ExchangeId) -> InstrumentId {
        InstrumentId::new(
            exchange,
            Symbol::new("SOLUSDT").expect("a symbol"),
            Asset::new("USDT").expect("an asset"),
        )
    }

    fn funding() -> LedgerEntry {
        LedgerEntry {
            exchange: ExchangeId::BinanceLinear,
            id: "9001".to_string(),
            kind: LedgerKind::Funding,
            instrument: Some(instrument(ExchangeId::BinanceLinear)),
            amount: Money::new(
                Decimal::from_str("-0.01250000").expect("a decimal"),
                Asset::new("USDT").expect("an asset"),
            ),
            trade_id: None,
            order_id: None,
            time_ms: 1_792_454_400_000,
        }
    }

    fn cycle() -> Option<PositionCycleId> {
        Some(PositionCycleId::new(7).expect("a cycle id"))
    }

    fn refused(entry: LedgerEntry, cycle: Option<PositionCycleId>) -> String {
        LedgerEntryRecord::new(scope(), entry, cycle)
            .expect_err("a refusal")
            .to_string()
    }

    #[test]
    fn a_stored_entry_keeps_its_spelling_and_its_amount_to_the_digit() {
        let record = LedgerEntryRecord::new(scope(), funding(), cycle()).expect("a record");
        assert_eq!(record.format(), LEDGER_RECORD_FORMAT);
        assert_eq!((record.kind(), record.id()), (&LedgerKind::Funding, "9001"));
        assert_eq!(record.cycle(), cycle());
        let stored = record.to_stored().expect("stored");
        assert_eq!(
            stored,
            concat!(
                r#"{"format":1,"scope":{"venue":"Binance","category":"Linear","#,
                r#""environment":"Demo","account":{"Venue":"9001234"},"profile":"main"},"#,
                r#""entry":{"exchange":"BinanceLinear","id":"9001","kind":"Funding","#,
                r#""instrument":{"exchange":"BinanceLinear","symbol":"SOLUSDT","settle":"USDT"},"#,
                r#""amount":{"amount":"-0.01250000","asset":"USDT"},"trade_id":null,"#,
                r#""order_id":null,"time_ms":1792454400000},"cycle":7}"#
            )
        );
        assert_eq!(
            LedgerEntryRecord::from_stored(&stored).expect("read"),
            record
        );
        // A kind of the venue's own keeps the venue's name for it.
        let other = LedgerEntry {
            kind: LedgerKind::Other("INSURANCE_CLEAR".to_string()),
            trade_id: Some(VenueTradeId::new("28457").expect("a trade id")),
            ..funding()
        };
        let record = LedgerEntryRecord::new(scope(), other, None).expect("a record");
        let stored = record.to_stored().expect("stored");
        assert!(
            stored.contains(r#""kind":{"Other":"INSURANCE_CLEAR"}"#),
            "{stored}"
        );
        assert_eq!(
            LedgerEntryRecord::from_stored(&stored).expect("read"),
            record
        );
    }

    #[test]
    fn an_entry_of_another_format_or_with_a_member_it_does_not_know_is_refused() {
        let record = LedgerEntryRecord::new(scope(), funding(), cycle()).expect("a record");
        let stored = record.to_stored().expect("stored");
        let newer = stored.replacen(r#""format":1"#, r#""format":2"#, 1);
        assert!(matches!(
            LedgerEntryRecord::from_stored(&newer),
            Err(ModelError::UnsupportedFormat {
                record: RECORD,
                found: 2,
                expected: LEDGER_RECORD_FORMAT,
            })
        ));
        let extended = stored.replacen(r#""cycle":7"#, r#""cycle":7,"note":"x""#, 1);
        assert!(LedgerEntryRecord::from_stored(&extended).is_err());
    }

    #[test]
    fn an_entry_is_of_its_scopes_product_line_and_its_instrument_too() {
        let elsewhere = LedgerEntry {
            exchange: ExchangeId::BinanceInverse,
            instrument: None,
            ..funding()
        };
        let said = refused(elsewhere, None);
        assert!(
            said.contains("its entry is of binance_inverse, and its scope is binance_linear's"),
            "{said}"
        );
        let foreign = LedgerEntry {
            instrument: Some(instrument(ExchangeId::BybitLinear)),
            ..funding()
        };
        let said = refused(foreign, None);
        assert!(said.contains("does not trade on binance_linear"), "{said}");
    }

    #[test]
    fn an_entrys_id_and_kind_are_plain_text_a_key_can_hold() {
        for id in ["", "90 01", "90\n01", &"9".repeat(129)] {
            let entry = LedgerEntry {
                id: id.to_string(),
                ..funding()
            };
            let said = refused(entry, cycle());
            assert!(said.contains("ledger entry id"), "{id:?}: {said}");
        }
        for name in ["", "INSURANCE CLEAR", &"K".repeat(65)] {
            let entry = LedgerEntry {
                kind: LedgerKind::Other(name.to_string()),
                ..funding()
            };
            let said = refused(entry, cycle());
            assert!(said.contains("ledger entry kind"), "{name:?}: {said}");
        }
        let longest = LedgerEntry {
            id: "9".repeat(128),
            kind: LedgerKind::Other("K".repeat(64)),
            ..funding()
        };
        assert!(LedgerEntryRecord::new(scope(), longest, cycle()).is_ok());
    }

    #[test]
    fn a_cycle_is_named_only_on_an_entry_that_names_its_instrument() {
        let transfer = LedgerEntry {
            kind: LedgerKind::Transfer,
            instrument: None,
            ..funding()
        };
        let said = refused(transfer.clone(), cycle());
        assert!(
            said.contains("it names a position cycle and no instrument"),
            "{said}"
        );
        let record = LedgerEntryRecord::new(scope(), transfer, None).expect("a record");
        assert_eq!(record.cycle(), None);
        // An entry of an instrument may wait for its cycle to be found.
        assert!(LedgerEntryRecord::new(scope(), funding(), None).is_ok());
    }
}
