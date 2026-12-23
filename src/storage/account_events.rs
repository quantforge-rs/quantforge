//! The account log's rows as both backends' columns spell them
//! (`account_events`, schema 13): an event as its JSON, which is what a
//! read answers, with the kind it is listed by, the key that keeps it once
//! in its run, and its two times beside it.

use crate::model::{AccountEvent, AccountRecord, TimestampMs};
use crate::ports::StorageError;

/// A row as its columns hold it.
#[derive(Debug)]
pub(crate) struct AccountRow {
    pub(crate) run_id: String,
    pub(crate) event_key: String,
    pub(crate) kind: String,
    pub(crate) event_json: String,
    pub(crate) venue_time_ms: Option<TimestampMs>,
    pub(crate) recorded_at_ms: TimestampMs,
}

impl AccountRow {
    pub(crate) fn of(record: &AccountRecord) -> Result<Self, StorageError> {
        Ok(Self {
            run_id: record.run_id.clone(),
            event_key: record.key.clone(),
            kind: record.event.kind().as_str().to_string(),
            event_json: serde_json::to_string(&record.event).map_err(StorageError::other)?,
            venue_time_ms: record.venue_time_ms,
            recorded_at_ms: record.recorded_at_ms,
        })
    }

    /// The row the columns hold. One whose JSON does not read back as it is
    /// written, such as a decimal longer than a `Decimal` holds, or whose
    /// event is not of its kind, was written behind the store's back: it is
    /// refused, never rounded or guessed at.
    pub(crate) fn record(self) -> Result<AccountRecord, StorageError> {
        let refused = |reason: String| {
            StorageError::InvalidArgument(format!(
                "account log row {:?} of run {} {reason}",
                self.event_key, self.run_id
            ))
        };
        let event: AccountEvent = serde_json::from_str(&self.event_json)
            .map_err(|error| refused(format!("does not hold an event: {error}")))?;
        if event.kind().as_str() != self.kind {
            return Err(refused(format!(
                "is stored as {:?}, but its event is of kind {:?}",
                self.kind,
                event.kind().as_str()
            )));
        }
        let read = serde_json::to_string(&event).map_err(StorageError::other)?;
        if read != self.event_json {
            return Err(refused(format!(
                "holds {}, which reads back as {read}",
                self.event_json
            )));
        }
        Ok(AccountRecord {
            run_id: self.run_id,
            key: self.event_key,
            event,
            venue_time_ms: self.venue_time_ms,
            recorded_at_ms: self.recorded_at_ms,
        })
    }
}
