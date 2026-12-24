//! The order journal on PostgreSQL (schema 12), with SQLite's rules: a row
//! is appended in one guarded statement that leaves it there or finds it
//! there already by its key, and rows are read back in the order they were
//! appended: an order's, by its whole identity, the last row of every order
//! of a market whose end no row holds, or every row of a market's orders
//! since a time. A guarded append that wrote nothing is told apart: a copy
//! unfinished refuses it, a row with its key answers that the journal held
//! it, and neither means the copy finished in between, so the append can be
//! made again.

use tokio_postgres::Row;
use tokio_postgres::types::Type;

use super::bridge::Effect;
use super::{PostgresStore, copying};
use crate::model::{OrderIdentity, OrderScope, OrderTransition, TimestampMs};
use crate::ports::StorageError;
use crate::storage::transitions::{ScopeColumns, TransitionRow, columns, final_states};

const APPEND: &str = concat!(
    "INSERT INTO order_transitions(",
    columns!(),
    ") SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, \
     $19, $20, $21, $22 WHERE ",
    copying::not_copying!(),
    " ON CONFLICT (transition_key) DO NOTHING"
);

const HELD: &str = "SELECT 1 FROM order_transitions WHERE transition_key = $1";

const LIST: &str = concat!(
    "SELECT ",
    columns!(),
    " FROM order_transitions WHERE exchange = $1 AND symbol = $2 AND client_order_id = $3 \
     AND environment IS NOT DISTINCT FROM $4 AND account_kind IS NOT DISTINCT FROM $5 \
     AND account_id IS NOT DISTINCT FROM $6 ORDER BY seq"
);

// An order's rows may come out of the order of its life, one writer behind
// another, so an order with an end anywhere among them has ended.
const UNSETTLED: &str = concat!(
    "SELECT ",
    columns!(),
    " FROM order_transitions AS held WHERE exchange = $1 AND symbol = $2 \
     AND environment IS NOT DISTINCT FROM $3 AND account_kind IS NOT DISTINCT FROM $4 \
     AND account_id IS NOT DISTINCT FROM $5 AND status NOT IN (",
    final_states!(),
    ") AND NOT EXISTS (SELECT 1 FROM order_transitions AS other \
     WHERE other.exchange = held.exchange AND other.symbol = held.symbol \
     AND other.client_order_id = held.client_order_id \
     AND other.environment IS NOT DISTINCT FROM held.environment \
     AND other.account_kind IS NOT DISTINCT FROM held.account_kind \
     AND other.account_id IS NOT DISTINCT FROM held.account_id \
     AND CASE WHEN held.venue_order_id IS NULL THEN other.seq > held.seq \
     ELSE other.venue_order_id = held.venue_order_id \
     AND (other.seq > held.seq OR other.status IN (",
    final_states!(),
    ")) END) ORDER BY seq"
);

const SINCE: &str = concat!(
    "SELECT ",
    columns!(),
    " FROM order_transitions WHERE exchange = $1 AND symbol = $2 \
     AND environment IS NOT DISTINCT FROM $3 AND account_kind IS NOT DISTINCT FROM $4 \
     AND account_id IS NOT DISTINCT FROM $5 AND recorded_at_ms >= $6 ORDER BY seq"
);

pub(super) fn append(
    store: &PostgresStore,
    transition: &OrderTransition,
) -> Result<bool, StorageError> {
    let row = TransitionRow::of(transition);
    store.bridge.execute(Effect::Write, move |client| {
        Box::pin(async move {
            let inserted = client
                .execute_typed(
                    APPEND,
                    &[
                        (&row.transition_key, Type::TEXT),
                        (&row.exchange, Type::TEXT),
                        (&row.environment, Type::TEXT),
                        (&row.account_kind, Type::TEXT),
                        (&row.account_id, Type::TEXT),
                        (&row.run_id, Type::TEXT),
                        (&row.symbol, Type::TEXT),
                        (&row.side, Type::TEXT),
                        (&row.order_type, Type::TEXT),
                        (&row.client_order_id, Type::TEXT),
                        (&row.venue_order_id, Type::TEXT),
                        (&row.from_status, Type::TEXT),
                        (&row.status, Type::TEXT),
                        (&row.executed_qty, Type::TEXT),
                        (&row.cumulative_quote_qty, Type::TEXT),
                        (&row.average_price, Type::TEXT),
                        (&row.rejection_kind, Type::TEXT),
                        (&row.rejection_code, Type::INT8),
                        (&row.rejection_reason, Type::TEXT),
                        (&row.source, Type::TEXT),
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
                .query_typed_opt(HELD, &[(&row.transition_key, Type::TEXT)])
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
    order: &OrderIdentity,
) -> Result<Vec<OrderTransition>, StorageError> {
    let scope = ScopeColumns::of(&order.scope());
    let client_order_id = order.client_order_id.clone();
    let rows: Vec<TransitionRow> = store.bridge.execute(Effect::Read, move |client| {
        Box::pin(async move {
            client
                .query_typed(
                    LIST,
                    &[
                        (&scope.exchange, Type::TEXT),
                        (&scope.symbol, Type::TEXT),
                        (&client_order_id, Type::TEXT),
                        (&scope.environment, Type::TEXT),
                        (&scope.account_kind, Type::TEXT),
                        (&scope.account_id, Type::TEXT),
                    ],
                )
                .await?
                .iter()
                .map(held)
                .collect()
        })
    })?;
    rows.into_iter().map(TransitionRow::transition).collect()
}

pub(super) fn unsettled(
    store: &PostgresStore,
    scope: &OrderScope,
) -> Result<Vec<OrderTransition>, StorageError> {
    let scope = ScopeColumns::of(scope);
    let rows: Vec<TransitionRow> = store.bridge.execute(Effect::Read, move |client| {
        Box::pin(async move {
            client
                .query_typed(
                    UNSETTLED,
                    &[
                        (&scope.exchange, Type::TEXT),
                        (&scope.symbol, Type::TEXT),
                        (&scope.environment, Type::TEXT),
                        (&scope.account_kind, Type::TEXT),
                        (&scope.account_id, Type::TEXT),
                    ],
                )
                .await?
                .iter()
                .map(held)
                .collect()
        })
    })?;
    rows.into_iter().map(TransitionRow::transition).collect()
}

pub(super) fn since(
    store: &PostgresStore,
    scope: &OrderScope,
    since_ms: TimestampMs,
) -> Result<Vec<OrderTransition>, StorageError> {
    let scope = ScopeColumns::of(scope);
    let rows: Vec<TransitionRow> = store.bridge.execute(Effect::Read, move |client| {
        Box::pin(async move {
            client
                .query_typed(
                    SINCE,
                    &[
                        (&scope.exchange, Type::TEXT),
                        (&scope.symbol, Type::TEXT),
                        (&scope.environment, Type::TEXT),
                        (&scope.account_kind, Type::TEXT),
                        (&scope.account_id, Type::TEXT),
                        (&since_ms, Type::INT8),
                    ],
                )
                .await?
                .iter()
                .map(held)
                .collect()
        })
    })?;
    rows.into_iter().map(TransitionRow::transition).collect()
}

/// A row's columns, in the order of [`columns!`].
fn held(row: &Row) -> Result<TransitionRow, tokio_postgres::Error> {
    Ok(TransitionRow {
        transition_key: row.try_get(0)?,
        exchange: row.try_get(1)?,
        environment: row.try_get(2)?,
        account_kind: row.try_get(3)?,
        account_id: row.try_get(4)?,
        run_id: row.try_get(5)?,
        symbol: row.try_get(6)?,
        side: row.try_get(7)?,
        order_type: row.try_get(8)?,
        client_order_id: row.try_get(9)?,
        venue_order_id: row.try_get(10)?,
        from_status: row.try_get(11)?,
        status: row.try_get(12)?,
        executed_qty: row.try_get(13)?,
        cumulative_quote_qty: row.try_get(14)?,
        average_price: row.try_get(15)?,
        rejection_kind: row.try_get(16)?,
        rejection_code: row.try_get(17)?,
        rejection_reason: row.try_get(18)?,
        source: row.try_get(19)?,
        venue_time_ms: row.try_get(20)?,
        recorded_at_ms: row.try_get(21)?,
    })
}
