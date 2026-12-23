//! The account log's steps: rows whose events the oracle wrote as the JSON
//! `docs/storage-schema.md` gives them, appended and read back a kind at a
//! time, each event compared as that text, so that every amount keeps its
//! scale and every member its name.

use quantforge::{AccountEvent, AccountEventKind, AccountRecord, RunJournalStore};
use serde::Deserialize;

use super::cases::Cases;
use super::{Step, expect_refused};

/// A row of the account log, its event as the JSON its column holds.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountRowText {
    pub run_id: String,
    pub key: String,
    pub kind: String,
    pub event: String,
    pub venue_time_ms: Option<i64>,
    pub recorded_at_ms: i64,
}

impl AccountRowText {
    /// The row the text spells. A fill's key is the one the crate derives.
    fn record(&self) -> AccountRecord {
        let event: AccountEvent = serde_json::from_str(&self.event).expect("an event");
        let record = AccountRecord {
            run_id: self.run_id.clone(),
            key: self.key.clone(),
            event,
            venue_time_ms: self.venue_time_ms,
            recorded_at_ms: self.recorded_at_ms,
        };
        if matches!(record.event, AccountEvent::Fill { .. }) {
            let derived = AccountRecord::new(
                &self.run_id,
                record.event.clone(),
                self.venue_time_ms,
                self.recorded_at_ms,
            );
            assert_eq!(derived, record);
        }
        record
    }

    /// A row as text, its event as it is stored: what a store read back is
    /// compared as.
    fn of(record: &AccountRecord) -> Self {
        Self {
            run_id: record.run_id.clone(),
            key: record.key.clone(),
            kind: record.event.kind().to_string(),
            event: serde_json::to_string(&record.event).expect("json"),
            venue_time_ms: record.venue_time_ms,
            recorded_at_ms: record.recorded_at_ms,
        }
    }
}

impl Cases {
    pub fn account_record(&self, name: &str) -> AccountRecord {
        let text = self
            .account_log
            .get(name)
            .unwrap_or_else(|| panic!("no account log row named {name}"));
        let record = text.record();
        assert_eq!(&AccountRowText::of(&record), text, "{name} spelled back");
        record
    }
}

/// Runs an account log step; `false` for a step of another port.
pub fn step<S: RunJournalStore + ?Sized>(cases: &Cases, store: &S, step: &Step) -> bool {
    match step {
        Step::AppendAccountEvent { event, expect } => {
            let appended = store
                .append_account_event(&cases.account_record(event))
                .expect("append account event");
            assert_eq!(appended, *expect, "{event} appended");
        }
        Step::ListAccountEvents {
            run_id,
            kind,
            limit,
            expect,
            refused,
        } => {
            let kind: AccountEventKind = kind.parse().expect("a kind");
            let outcome = store.list_account_events(run_id, kind, *limit);
            let what = format!("the last {limit} {kind} rows of {run_id}");
            match (expect, refused) {
                (Some(expect), None) => {
                    let found: Vec<AccountRowText> = outcome
                        .expect("list account events")
                        .iter()
                        .map(AccountRowText::of)
                        .collect();
                    let expected: Vec<AccountRowText> = expect
                        .iter()
                        .map(|name| cases.account_log[name].clone())
                        .collect();
                    assert_eq!(found, expected, "{what}");
                }
                (None, Some(refused)) => {
                    expect_refused(outcome.map(|rows| rows.len()), refused, &what);
                }
                _ => panic!("a listing of account events expects rows or a refusal"),
            }
        }
        _ => return false,
    }
    true
}
