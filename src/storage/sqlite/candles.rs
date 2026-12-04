//! Candle table: its schema, the `CandleStore` implementation, and the row
//! decoder its reads share.

use super::errors::{commit_failed, failed};
use super::{SqliteStore, parse_decimal_str, row_error, segments};
use crate::storage::common;
use crate::{
    Candle, CandleQuery, CandleStore, MarketCoverage, MarketId, StorageError, TimestampMs,
};
use rusqlite::{OptionalExtension, Row, ToSql, params, params_from_iter};
use std::collections::BTreeSet;

// Indentation inside this literal is load-bearing: SQLite records the exact
// statement text in `sqlite_master`, so reformatting it would change the
// schema of freshly created databases.
pub(super) const SCHEMA_DDL: &str = r#"
                CREATE TABLE IF NOT EXISTS candles (
                  exchange TEXT NOT NULL,
                  symbol TEXT NOT NULL,
                  interval TEXT NOT NULL,
                  open_time_ms INTEGER NOT NULL,
                  close_time_ms INTEGER NOT NULL,
                  open TEXT NOT NULL,
                  high TEXT NOT NULL,
                  low TEXT NOT NULL,
                  close TEXT NOT NULL,
                  volume TEXT NOT NULL,
                  trades INTEGER,
                  PRIMARY KEY (exchange, symbol, interval, open_time_ms)
                );

                CREATE INDEX IF NOT EXISTS idx_candles_market_time
                  ON candles(exchange, symbol, interval, open_time_ms);
"#;

/// The first candle of the first market in key order: one indexed step.
const FIRST_MARKET: &str = r#"
    SELECT exchange, symbol, interval, open_time_ms FROM candles
    ORDER BY exchange, symbol, interval, open_time_ms
    LIMIT 1
"#;

/// The first candle of the market after a key: one indexed step.
const NEXT_MARKET: &str = r#"
    SELECT exchange, symbol, interval, open_time_ms FROM candles
    WHERE (exchange, symbol, interval) > (?1, ?2, ?3)
    ORDER BY exchange, symbol, interval, open_time_ms
    LIMIT 1
"#;

const MAX_OPEN_TIME: &str = r#"
    SELECT MAX(open_time_ms) FROM candles
    WHERE exchange = ?1 AND symbol = ?2 AND interval = ?3
"#;

/// A market's newest candles up to a time: back along the key from that
/// time, newest first, as far as the limit.
const RECENT_UP_TO: &str = r#"
    SELECT open_time_ms, close_time_ms, open, high, low, close, volume, trades
    FROM candles
    WHERE exchange = ?1 AND symbol = ?2 AND interval = ?3 AND open_time_ms <= ?4
    ORDER BY open_time_ms DESC
    LIMIT ?5
"#;

/// A market's key, as stored, and the open time of its first candle.
type FirstCandle = (String, String, String, TimestampMs);

fn first_candle(row: &Row<'_>) -> rusqlite::Result<FirstCandle> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
}

impl CandleStore for SqliteStore {
    fn init(&self) -> Result<(), StorageError> {
        self.initialize_schema()
    }

    fn upsert_candles(&self, market: &MarketId, candles: &[Candle]) -> Result<usize, StorageError> {
        if candles.is_empty() {
            return Ok(0);
        }
        // Every candle belongs to a segment window, found before anything is
        // written.
        let window_starts = candles
            .iter()
            .map(|candle| common::window_start(market.interval, candle.open_time_ms))
            .collect::<Result<Vec<_>, _>>()?;

        let mut connection = self.open()?;
        let transaction = connection.transaction().map_err(failed)?;
        let mut written = 0usize;
        let mut changed = BTreeSet::new();

        {
            // The update runs only when a column differs, so an identical
            // re-sync changes no row and marks no window dirty.
            let mut stmt = transaction
                .prepare_cached(
                    r#"
                    INSERT INTO candles(
                      exchange, symbol, interval, open_time_ms, close_time_ms,
                      open, high, low, close, volume, trades
                    )
                    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                    ON CONFLICT(exchange, symbol, interval, open_time_ms) DO UPDATE SET
                      close_time_ms = excluded.close_time_ms,
                      open = excluded.open,
                      high = excluded.high,
                      low = excluded.low,
                      close = excluded.close,
                      volume = excluded.volume,
                      trades = excluded.trades
                    WHERE candles.close_time_ms IS NOT excluded.close_time_ms
                      OR candles.open IS NOT excluded.open
                      OR candles.high IS NOT excluded.high
                      OR candles.low IS NOT excluded.low
                      OR candles.close IS NOT excluded.close
                      OR candles.volume IS NOT excluded.volume
                      OR candles.trades IS NOT excluded.trades
                    "#,
                )
                .map_err(failed)?;

            for (candle, window_start) in candles.iter().zip(window_starts) {
                let rows = stmt
                    .execute(params![
                        market.exchange.as_str(),
                        market.symbol.as_str(),
                        market.interval.as_str(),
                        candle.open_time_ms,
                        candle.close_time_ms,
                        candle.open.to_string(),
                        candle.high.to_string(),
                        candle.low.to_string(),
                        candle.close.to_string(),
                        candle.volume.to_string(),
                        candle.trades.map(|value| value as i64),
                    ])
                    .map_err(failed)?;
                if rows > 0 {
                    changed.insert(window_start);
                }
                written += 1;
            }
        }

        segments::mark_dirty(&transaction, market, &changed)?;
        transaction.commit().map_err(commit_failed)?;
        Ok(written)
    }

    fn load_candles(
        &self,
        market: &MarketId,
        query: CandleQuery,
    ) -> Result<Vec<Candle>, StorageError> {
        let connection = self.open()?;

        let mut sql = String::from(
            r#"
            SELECT open_time_ms, close_time_ms, open, high, low, close, volume, trades
            FROM candles
            WHERE exchange = ?1 AND symbol = ?2 AND interval = ?3
            "#,
        );

        let exchange = market.exchange.as_str().to_string();
        let symbol = market.symbol.as_str().to_string();
        let interval = market.interval.as_str().to_string();
        let start_time_ms = query.start_time_ms;
        let end_time_ms = query.end_time_ms;

        let mut sql_params: Vec<&dyn ToSql> = vec![&exchange, &symbol, &interval];

        if let Some(ref start_value) = start_time_ms {
            sql.push_str(&format!(" AND open_time_ms >= ?{}", sql_params.len() + 1));
            sql_params.push(start_value);
        }
        if let Some(ref end_value) = end_time_ms {
            sql.push_str(&format!(" AND open_time_ms <= ?{}", sql_params.len() + 1));
            sql_params.push(end_value);
        }

        sql.push_str(" ORDER BY open_time_ms ASC");
        if let Some(limit) = query.limit {
            sql.push_str(&format!(" LIMIT {limit}"));
        }

        let mut stmt = connection.prepare(&sql).map_err(failed)?;
        let rows = stmt
            .query_map(params_from_iter(sql_params), candle_row)
            .map_err(failed)?;

        let mut candles = Vec::new();
        for row in rows {
            candles.push(row.map_err(row_error)?);
        }
        Ok(candles)
    }

    fn load_recent_candles(
        &self,
        market: &MarketId,
        limit: usize,
    ) -> Result<Vec<Candle>, StorageError> {
        let connection = self.open()?;
        let mut stmt = connection
            .prepare(
                r#"
                SELECT open_time_ms, close_time_ms, open, high, low, close, volume, trades
                FROM candles
                WHERE exchange = ?1 AND symbol = ?2 AND interval = ?3
                ORDER BY open_time_ms DESC
                LIMIT ?4
                "#,
            )
            .map_err(failed)?;

        let rows = stmt
            .query_map(
                params![
                    market.exchange.as_str(),
                    market.symbol.as_str(),
                    market.interval.as_str(),
                    limit as i64
                ],
                candle_row,
            )
            .map_err(failed)?;

        let mut candles = Vec::new();
        for row in rows {
            candles.push(row.map_err(row_error)?);
        }
        candles.reverse();
        Ok(candles)
    }

    fn load_recent_candles_up_to(
        &self,
        market: &MarketId,
        end_time_ms: TimestampMs,
        limit: usize,
    ) -> Result<Vec<Candle>, StorageError> {
        // A limit past SQLite's largest integer leaves out no candle.
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let connection = self.open()?;
        let mut stmt = connection.prepare(RECENT_UP_TO).map_err(failed)?;
        let rows = stmt
            .query_map(
                params![
                    market.exchange.as_str(),
                    market.symbol.as_str(),
                    market.interval.as_str(),
                    end_time_ms,
                    limit
                ],
                candle_row,
            )
            .map_err(failed)?;

        let mut candles = Vec::new();
        for row in rows {
            candles.push(row.map_err(row_error)?);
        }
        // Read newest first, returned oldest first.
        candles.reverse();
        Ok(candles)
    }

    fn max_open_time_ms(&self, market: &MarketId) -> Result<Option<TimestampMs>, StorageError> {
        let connection = self.open()?;
        let value = connection
            .query_row(
                MAX_OPEN_TIME,
                params![
                    market.exchange.as_str(),
                    market.symbol.as_str(),
                    market.interval.as_str()
                ],
                |row| row.get::<_, Option<i64>>(0),
            )
            .map_err(failed)?;
        Ok(value)
    }

    fn market_coverage(&self) -> Result<Vec<MarketCoverage>, StorageError> {
        let mut connection = self.open()?;
        // One snapshot; two indexed steps per market, never a read of every
        // row.
        let transaction = connection.transaction().map_err(failed)?;
        let mut first = transaction.prepare_cached(FIRST_MARKET).map_err(failed)?;
        let mut next = transaction.prepare_cached(NEXT_MARKET).map_err(failed)?;
        let mut newest = transaction.prepare_cached(MAX_OPEN_TIME).map_err(failed)?;
        let mut covered = Vec::new();
        let mut found = first
            .query_row([], first_candle)
            .optional()
            .map_err(failed)?;
        while let Some((exchange, symbol, interval, first_open_ms)) = found {
            let key = params![exchange, symbol, interval];
            let last_open_ms: TimestampMs =
                newest.query_row(key, |row| row.get(0)).map_err(failed)?;
            if let Some(market) = common::stored_market(&exchange, &symbol, &interval) {
                covered.push(MarketCoverage {
                    market,
                    first_open_ms,
                    last_open_ms,
                });
            }
            found = next
                .query_row(key, first_candle)
                .optional()
                .map_err(failed)?;
        }
        Ok(covered)
    }
}

/// The candle of a row of the columns every read selects, in their order.
fn candle_row(row: &Row<'_>) -> rusqlite::Result<Candle> {
    parse_candle_row(
        row.get(0)?,
        row.get(1)?,
        row.get::<_, String>(2)?,
        row.get::<_, String>(3)?,
        row.get::<_, String>(4)?,
        row.get::<_, String>(5)?,
        row.get::<_, String>(6)?,
        row.get::<_, Option<i64>>(7)?,
    )
}

#[allow(clippy::too_many_arguments)]
fn parse_candle_row(
    open_time_ms: i64,
    close_time_ms: i64,
    open: String,
    high: String,
    low: String,
    close: String,
    volume: String,
    trades: Option<i64>,
) -> Result<Candle, rusqlite::Error> {
    Ok(Candle {
        open_time_ms,
        close_time_ms,
        open: parse_decimal_str(&open)?,
        high: parse_decimal_str(&high)?,
        low: parse_decimal_str(&low)?,
        close: parse_decimal_str(&close)?,
        volume: parse_decimal_str(&volume)?,
        trades: trades.map(|value| value as u64),
    })
}
