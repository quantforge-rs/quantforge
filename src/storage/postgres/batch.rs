//! The candles of one upsert as its one statement takes them: PostgreSQL
//! refuses a key twice in one statement, so a [`Batch`] holds one row per
//! open time, and the windows a write row by row would mark.

use std::collections::{BTreeMap, BTreeSet};

use crate::storage::common;
use crate::{Candle, MarketId, StorageError, TimestampMs};

/// A candle's columns as they are stored: what decides whether a write
/// changes a row.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Columns {
    close_time_ms: TimestampMs,
    open: String,
    high: String,
    low: String,
    close: String,
    volume: String,
    trades: Option<i64>,
}

impl Columns {
    fn of(candle: &Candle) -> Self {
        Self {
            close_time_ms: candle.close_time_ms,
            open: candle.open.to_string(),
            high: candle.high.to_string(),
            low: candle.low.to_string(),
            close: candle.close.to_string(),
            volume: candle.volume.to_string(),
            // Stored as SQLite stores it: a `u64` in a signed column.
            trades: candle.trades.map(|value| value as i64),
        }
    }
}

/// A batch as one statement takes it: one row per open time, the last of
/// its duplicates, in open-time order, so rows lock in key order; each
/// row's window; and the windows a duplicate that differs from another
/// marks, whatever the stored row holds.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Batch {
    pub(super) open_time_ms: Vec<TimestampMs>,
    pub(super) window_start_ms: Vec<TimestampMs>,
    pub(super) close_time_ms: Vec<TimestampMs>,
    pub(super) open: Vec<String>,
    pub(super) high: Vec<String>,
    pub(super) low: Vec<String>,
    pub(super) close: Vec<String>,
    pub(super) volume: Vec<String>,
    pub(super) trades: Vec<Option<i64>>,
    pub(super) forced: BTreeSet<TimestampMs>,
}

impl Batch {
    /// The batch for `candles`, or the refusal of a candle whose window
    /// cannot be written, before anything is.
    pub(super) fn of(market: &MarketId, candles: &[Candle]) -> Result<Self, StorageError> {
        let mut rows: BTreeMap<TimestampMs, (TimestampMs, Columns)> = BTreeMap::new();
        let mut forced = BTreeSet::new();
        for candle in candles {
            let window = common::window_start(market.interval, candle.open_time_ms)?;
            let columns = Columns::of(candle);
            // Written row by row, a duplicate that differs from the one
            // before it changes the row, whatever was stored.
            if let Some((_, earlier)) = rows.insert(candle.open_time_ms, (window, columns.clone()))
            {
                if earlier != columns {
                    forced.insert(window);
                }
            }
        }
        let mut batch = Self {
            forced,
            ..Self::default()
        };
        for (open_time_ms, (window, columns)) in rows {
            batch.open_time_ms.push(open_time_ms);
            batch.window_start_ms.push(window);
            batch.close_time_ms.push(columns.close_time_ms);
            batch.open.push(columns.open);
            batch.high.push(columns.high);
            batch.low.push(columns.low);
            batch.close.push(columns.close);
            batch.volume.push(columns.volume);
            batch.trades.push(columns.trades);
        }
        Ok(batch)
    }

    /// The window of a row of the batch.
    pub(super) fn window_of(&self, open_time_ms: TimestampMs) -> Option<TimestampMs> {
        self.open_time_ms
            .binary_search(&open_time_ms)
            .ok()
            .map(|index| self.window_start_ms[index])
    }
}
