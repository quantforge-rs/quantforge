//! The account log on SQLite (schema 13): what a run was told of its fills
//! and balances, and what fed it, each row appended once by its key in one
//! statement that leaves the row there or finds it there already, and read
//! back a kind at a time, the newest first.

use rusqlite::params;

use super::super::SqliteStore;
use super::super::errors::{commit_failed, failed};
use crate::model::{AccountEventKind, AccountRecord};
use crate::ports::StorageError;
use crate::storage::account_events::AccountRow;

const APPEND: &str = r#"
    INSERT INTO account_events(
      run_id, event_key, kind, event_json, venue_time_ms, recorded_at_ms
    )
    VALUES (?1, ?2, ?3, ?4, ?5, ?6)
    ON CONFLICT(run_id, event_key) DO NOTHING
"#;

const LIST: &str = r#"
    SELECT run_id, event_key, kind, event_json, venue_time_ms, recorded_at_ms
    FROM account_events
    WHERE run_id = ?1 AND kind = ?2
    ORDER BY seq DESC
    LIMIT ?3
"#;

// Indentation inside this literal is load-bearing: SQLite records the exact
// statement text in `sqlite_master`, so reformatting it would change the
// schema of freshly created databases.
pub(in super::super) const SCHEMA_DDL: &str = r#"
                CREATE TABLE IF NOT EXISTS account_events (
                  seq INTEGER PRIMARY KEY AUTOINCREMENT,
                  run_id TEXT NOT NULL,
                  event_key TEXT NOT NULL,
                  kind TEXT NOT NULL,
                  event_json TEXT NOT NULL,
                  venue_time_ms INTEGER,
                  recorded_at_ms INTEGER NOT NULL,
                  UNIQUE (run_id, event_key)
                );

                CREATE INDEX IF NOT EXISTS idx_account_events_run
                  ON account_events(run_id, kind, seq DESC);
"#;

pub(super) fn append(store: &SqliteStore, record: &AccountRecord) -> Result<bool, StorageError> {
    let row = AccountRow::of(record)?;
    let connection = store.open()?;
    let inserted = connection
        .execute(
            APPEND,
            params![
                row.run_id,
                row.event_key,
                row.kind,
                row.event_json,
                row.venue_time_ms,
                row.recorded_at_ms,
            ],
        )
        .map_err(commit_failed)?;
    Ok(inserted > 0)
}

pub(super) fn list(
    store: &SqliteStore,
    run_id: &str,
    kind: AccountEventKind,
    limit: usize,
) -> Result<Vec<AccountRecord>, StorageError> {
    let connection = store.open()?;
    let mut statement = connection.prepare(LIST).map_err(failed)?;
    statement
        .query_map(params![run_id, kind.as_str(), limit as i64], |row| {
            Ok(AccountRow {
                run_id: row.get(0)?,
                event_key: row.get(1)?,
                kind: row.get(2)?,
                event_json: row.get(3)?,
                venue_time_ms: row.get(4)?,
                recorded_at_ms: row.get(5)?,
            })
        })
        .map_err(failed)?
        .map(|row| row.map_err(failed)?.record())
        .collect()
}
