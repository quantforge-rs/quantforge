//! The account log on PostgreSQL (schema 13), with SQLite's rules: a row is
//! appended in one guarded statement that leaves it there or finds it there
//! already by its run and key, and rows are read back a kind at a time, the
//! newest first. A guarded append that wrote nothing is told apart as the
//! order journal tells it (`transitions`).

use tokio_postgres::types::Type;

use super::bridge::Effect;
use super::{PostgresStore, copying, limit};
use crate::model::{AccountEventKind, AccountRecord};
use crate::ports::StorageError;
use crate::storage::account_events::AccountRow;

const APPEND: &str = concat!(
    r#"
    INSERT INTO account_events(
      run_id, event_key, kind, event_json, venue_time_ms, recorded_at_ms
    )
    SELECT $1, $2, $3, $4, $5, $6
    WHERE "#,
    copying::not_copying!(),
    " ON CONFLICT (run_id, event_key) DO NOTHING"
);

const HELD: &str = "SELECT 1 FROM account_events WHERE run_id = $1 AND event_key = $2";

const LIST: &str = r#"
    SELECT run_id, event_key, kind, event_json, venue_time_ms, recorded_at_ms
    FROM account_events
    WHERE run_id = $1 AND kind = $2
    ORDER BY seq DESC
    LIMIT $3
"#;

pub(super) fn append(store: &PostgresStore, record: &AccountRecord) -> Result<bool, StorageError> {
    let row = AccountRow::of(record)?;
    store.bridge.execute(Effect::Write, move |client| {
        Box::pin(async move {
            let inserted = client
                .execute_typed(
                    APPEND,
                    &[
                        (&row.run_id, Type::TEXT),
                        (&row.event_key, Type::TEXT),
                        (&row.kind, Type::TEXT),
                        (&row.event_json, Type::TEXT),
                        (&row.venue_time_ms, Type::INT8),
                        (&row.recorded_at_ms, Type::INT8),
                    ],
                )
                .await?;
            if inserted > 0 {
                return Ok(Ok(true));
            }
            if let Some(refusal) = copying::refusal(&**client).await? {
                return Ok(Err(refusal));
            }
            let held = client
                .query_typed_opt(
                    HELD,
                    &[(&row.run_id, Type::TEXT), (&row.event_key, Type::TEXT)],
                )
                .await?
                .is_some();
            Ok(if held {
                Ok(false)
            } else {
                Err(copying::finished_since())
            })
        })
    })?
}

pub(super) fn list(
    store: &PostgresStore,
    run_id: &str,
    kind: AccountEventKind,
    count: usize,
) -> Result<Vec<AccountRecord>, StorageError> {
    let run_id = run_id.to_string();
    let count = limit(count);
    let rows: Vec<AccountRow> = store.bridge.execute(Effect::Read, move |client| {
        Box::pin(async move {
            client
                .query_typed(
                    LIST,
                    &[
                        (&run_id, Type::TEXT),
                        (&kind.as_str(), Type::TEXT),
                        (&count, Type::INT8),
                    ],
                )
                .await?
                .iter()
                .map(|row| {
                    Ok(AccountRow {
                        run_id: row.try_get(0)?,
                        event_key: row.try_get(1)?,
                        kind: row.try_get(2)?,
                        event_json: row.try_get(3)?,
                        venue_time_ms: row.try_get(4)?,
                        recorded_at_ms: row.try_get(5)?,
                    })
                })
                .collect()
        })
    })?;
    rows.into_iter().map(AccountRow::record).collect()
}
