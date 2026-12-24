//! The order journal on SQLite (schema 12): every order's lifecycle as
//! its rows, each appended once by its key, in one statement that leaves
//! the row there or finds it there already, and read back in the order the
//! rows were appended: an order at a time, by its whole identity, the last
//! row of every order of a market whose end no row holds, or every row of
//! a market's orders since a time.

use rusqlite::{Row, params};

use super::super::SqliteStore;
use super::super::errors::{commit_failed, failed};
use crate::model::{OrderIdentity, OrderScope, OrderTransition, TimestampMs};
use crate::ports::StorageError;
use crate::storage::transitions::{ScopeColumns, TransitionRow, columns, final_states};

const APPEND: &str = concat!(
    "INSERT INTO order_transitions(",
    columns!(),
    ") VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, \
     ?19, ?20, ?21, ?22) ON CONFLICT(transition_key) DO NOTHING"
);

const LIST: &str = concat!(
    "SELECT ",
    columns!(),
    " FROM order_transitions WHERE exchange = ?1 AND symbol = ?2 AND client_order_id = ?3 \
     AND environment IS ?4 AND account_kind IS ?5 AND account_id IS ?6 ORDER BY seq"
);

// An order's rows may come out of the order of its life, one writer behind
// another, so an order with an end anywhere among them has ended.
const UNSETTLED: &str = concat!(
    "SELECT ",
    columns!(),
    " FROM order_transitions AS held WHERE exchange = ?1 AND symbol = ?2 \
     AND environment IS ?3 AND account_kind IS ?4 AND account_id IS ?5 \
     AND status NOT IN (",
    final_states!(),
    ") AND NOT EXISTS (SELECT 1 FROM order_transitions AS other \
     WHERE other.exchange = held.exchange AND other.symbol = held.symbol \
     AND other.client_order_id = held.client_order_id \
     AND other.environment IS held.environment AND other.account_kind IS held.account_kind \
     AND other.account_id IS held.account_id \
     AND CASE WHEN held.venue_order_id IS NULL THEN other.seq > held.seq \
     ELSE other.venue_order_id = held.venue_order_id \
     AND (other.seq > held.seq OR other.status IN (",
    final_states!(),
    ")) END) ORDER BY seq"
);

const SINCE: &str = concat!(
    "SELECT ",
    columns!(),
    " FROM order_transitions WHERE exchange = ?1 AND symbol = ?2 \
     AND environment IS ?3 AND account_kind IS ?4 AND account_id IS ?5 \
     AND recorded_at_ms >= ?6 ORDER BY seq"
);

// Indentation inside this literal is load-bearing: SQLite records the exact
// statement text in `sqlite_master`, so reformatting it would change the
// schema of freshly created databases.
pub(in super::super) const SCHEMA_DDL: &str = r#"
                CREATE TABLE IF NOT EXISTS order_transitions (
                  seq INTEGER PRIMARY KEY AUTOINCREMENT,
                  transition_key TEXT NOT NULL UNIQUE,
                  exchange TEXT NOT NULL,
                  environment TEXT,
                  account_kind TEXT,
                  account_id TEXT,
                  run_id TEXT,
                  symbol TEXT NOT NULL,
                  side TEXT NOT NULL,
                  order_type TEXT NOT NULL,
                  client_order_id TEXT NOT NULL,
                  venue_order_id TEXT,
                  from_status TEXT,
                  status TEXT NOT NULL,
                  executed_qty TEXT NOT NULL,
                  cumulative_quote_qty TEXT,
                  average_price TEXT,
                  rejection_kind TEXT,
                  rejection_code INTEGER,
                  rejection_reason TEXT,
                  source TEXT NOT NULL,
                  venue_time_ms INTEGER,
                  recorded_at_ms INTEGER NOT NULL
                );

                CREATE INDEX IF NOT EXISTS idx_order_transitions_order
                  ON order_transitions(exchange, symbol, client_order_id, seq);
"#;

pub(super) fn append(
    store: &SqliteStore,
    transition: &OrderTransition,
) -> Result<bool, StorageError> {
    let row = TransitionRow::of(transition);
    let connection = store.open()?;
    let inserted = connection
        .execute(
            APPEND,
            params![
                row.transition_key,
                row.exchange,
                row.environment,
                row.account_kind,
                row.account_id,
                row.run_id,
                row.symbol,
                row.side,
                row.order_type,
                row.client_order_id,
                row.venue_order_id,
                row.from_status,
                row.status,
                row.executed_qty,
                row.cumulative_quote_qty,
                row.average_price,
                row.rejection_kind,
                row.rejection_code,
                row.rejection_reason,
                row.source,
                row.venue_time_ms,
                row.recorded_at_ms,
            ],
        )
        .map_err(commit_failed)?;
    Ok(inserted > 0)
}

pub(super) fn list(
    store: &SqliteStore,
    order: &OrderIdentity,
) -> Result<Vec<OrderTransition>, StorageError> {
    let scope = ScopeColumns::of(&order.scope());
    let connection = store.open()?;
    let mut statement = connection.prepare(LIST).map_err(failed)?;
    let rows = statement
        .query_map(
            params![
                scope.exchange,
                scope.symbol,
                order.client_order_id,
                scope.environment,
                scope.account_kind,
                scope.account_id
            ],
            held,
        )
        .map_err(failed)?;
    transitions(rows)
}

pub(super) fn unsettled(
    store: &SqliteStore,
    scope: &OrderScope,
) -> Result<Vec<OrderTransition>, StorageError> {
    let scope = ScopeColumns::of(scope);
    let connection = store.open()?;
    let mut statement = connection.prepare(UNSETTLED).map_err(failed)?;
    let rows = statement
        .query_map(
            params![
                scope.exchange,
                scope.symbol,
                scope.environment,
                scope.account_kind,
                scope.account_id
            ],
            held,
        )
        .map_err(failed)?;
    transitions(rows)
}

pub(super) fn since(
    store: &SqliteStore,
    scope: &OrderScope,
    since_ms: TimestampMs,
) -> Result<Vec<OrderTransition>, StorageError> {
    let scope = ScopeColumns::of(scope);
    let connection = store.open()?;
    let mut statement = connection.prepare(SINCE).map_err(failed)?;
    let rows = statement
        .query_map(
            params![
                scope.exchange,
                scope.symbol,
                scope.environment,
                scope.account_kind,
                scope.account_id,
                since_ms
            ],
            held,
        )
        .map_err(failed)?;
    transitions(rows)
}

/// A row's columns, in the order of [`columns!`].
fn held(row: &Row<'_>) -> rusqlite::Result<TransitionRow> {
    Ok(TransitionRow {
        transition_key: row.get(0)?,
        exchange: row.get(1)?,
        environment: row.get(2)?,
        account_kind: row.get(3)?,
        account_id: row.get(4)?,
        run_id: row.get(5)?,
        symbol: row.get(6)?,
        side: row.get(7)?,
        order_type: row.get(8)?,
        client_order_id: row.get(9)?,
        venue_order_id: row.get(10)?,
        from_status: row.get(11)?,
        status: row.get(12)?,
        executed_qty: row.get(13)?,
        cumulative_quote_qty: row.get(14)?,
        average_price: row.get(15)?,
        rejection_kind: row.get(16)?,
        rejection_code: row.get(17)?,
        rejection_reason: row.get(18)?,
        source: row.get(19)?,
        venue_time_ms: row.get(20)?,
        recorded_at_ms: row.get(21)?,
    })
}

fn transitions(
    rows: impl Iterator<Item = rusqlite::Result<TransitionRow>>,
) -> Result<Vec<OrderTransition>, StorageError> {
    rows.map(|row| row.map_err(failed)?.transition()).collect()
}
