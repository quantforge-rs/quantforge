//! A line's candles as its klines endpoint serves them, `GET /fapi/v1/klines`
//! and `GET /dapi/v1/klines`: the bars of a contract's trades, read into
//! [`Candle`]s, every decimal its text read exactly.
//!
//! - **A row** is an array of twelve: the open time, the open, high, low and
//!   close, the volume, the close time, the turnover, the number of trades,
//!   and three more that are not read. The volume is the line's own figure:
//!   base asset on USDⓈ-M and a count of contracts on COIN-M, whose turnover
//!   beside it is in base asset where USDⓈ-M's is in quote asset. Only the
//!   volume is kept, and nothing is converted.
//! - **A window** is inclusive on open time at both ends, and its rows come
//!   oldest first. One that opens before a contract's first bar skips to
//!   it. At most [`MAX_PER_REQUEST`] rows come, and a request for more is
//!   refused by Binance, so a limit is capped here.
//! - **COIN-M's page allows a window 200 days**, which its hosts did not
//!   hold a request to on the day [`super`] names. A longer one is asked for
//!   200 days at a time all the same, and where a part holds no bar the
//!   next is asked, so that a start before a contract's first bar still
//!   skips to it. The walk ends with the part that holds the line's clock:
//!   no bar opens after now.
//! - **A page is held to what Binance says of one:** every row a whole bar
//!   of the interval, ascending and unique, on one grid, and within the
//!   window asked for. One that is not is an answer that cannot be read,
//!   and nothing of it is handed on.
//! - **`1s` is not served** by either line's klines, though USDⓈ-M's page of
//!   definitions lists it.
//! - **A page is asked of Binance each time**, in whichever lane: never
//!   answered with what another read of the same window was told a moment
//!   before, as a monitor's read is. A sync asks for what the pages hold
//!   now.
//!
//! Since 2026-06-30 either host answers for a symbol of the other line, so
//! a line is asked only for a symbol its own listing holds
//! ([`super::market`]).

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;

use super::client::BinanceFuturesClient;
use super::wire::{self, Exact, unreadable};
use crate::ExchangeError;
use crate::model::{Candle, Category, Interval, KlineRequest, TimestampMs};

/// The most candles one request returns, on both lines.
pub(super) const MAX_PER_REQUEST: u16 = 1_500;

/// How long after a candle's close a line's pages may still change its row.
/// No page of Binance's says. On the day [`super`] names, Spot's pages held
/// a candle's last row as it closed, and each futures line's went on
/// serving other rows, with fewer trades than the stream's closed candle
/// and sometimes another close, now one row and now the other: for up to 7
/// seconds after the close on mainnet and up to 12 on the demo, over seven
/// closes of each line.
///
/// A minute is five times the longest of them, and the shortest interval a
/// line serves. A pass over the pages waits it; and the candles before one
/// the stream closes, which a sync reads from the pages on the stream's
/// word, closed at least that long before, since the stream closes a
/// candle an interval after the one before it. A longer wait would hold on
/// the first path alone. A candle the stream closed is stored at once: it
/// was the pages' last row every time.
pub(super) const PAGES_SETTLE_MS: u32 = 60_000;

/// The longest window COIN-M's page allows one request: 200 days.
const INVERSE_WINDOW_MS: TimestampMs = 200 * 86_400_000;

/// One row of a klines answer. The turnover and what follows the number of
/// trades are left as they are.
#[derive(Debug, Deserialize)]
struct Row(
    TimestampMs,
    Exact,
    Exact,
    Exact,
    Exact,
    Exact,
    TimestampMs,
    IgnoredAny,
    u64,
    IgnoredAny,
    IgnoredAny,
    IgnoredAny,
);

/// What a page was asked for, which its rows are held to.
#[derive(Clone, Copy, Debug)]
pub(super) struct Asked {
    pub(super) interval: Interval,
    pub(super) start_ms: Option<TimestampMs>,
    pub(super) end_ms: Option<TimestampMs>,
    pub(super) limit: Option<u16>,
}

/// The candles of `answer`, a page that was asked for as `asked` says.
pub(super) fn page(answer: Value, asked: Asked) -> Result<Vec<Candle>, ExchangeError> {
    let rows: Vec<Row> = wire::decode(answer, "klines")?;
    if let Some(limit) = asked.limit.filter(|limit| rows.len() > usize::from(*limit)) {
        return Err(unreadable(format!(
            "binance answered a request for {limit} candles with {}",
            rows.len()
        )));
    }
    let step_ms = asked.interval.step_ms();
    let mut candles: Vec<Candle> = Vec::with_capacity(rows.len());
    for Row(open_ms, open, high, low, close, volume, close_ms, _, trades, ..) in rows {
        if open_ms.checked_add(step_ms - 1) != Some(close_ms) {
            return Err(unreadable(format!(
                "binance's candle that opens at {open_ms} closes at {close_ms}, which is no \
                 whole {} bar",
                asked.interval
            )));
        }
        if let Some(previous) = candles.last().map(|candle| candle.open_time_ms)
            && (open_ms <= previous
                || open_ms
                    .checked_sub(previous)
                    .is_none_or(|apart_ms| apart_ms % step_ms != 0))
        {
            return Err(unreadable(format!(
                "binance's candle that opens at {open_ms} follows the one at {previous}: a page \
                 is ascending and unique on the {} grid",
                asked.interval
            )));
        }
        let outside = asked.start_ms.is_some_and(|start_ms| open_ms < start_ms)
            || asked.end_ms.is_some_and(|end_ms| open_ms > end_ms);
        if outside {
            return Err(unreadable(format!(
                "binance's candle that opens at {open_ms} lies outside the window asked for"
            )));
        }
        candles.push(Candle {
            open_time_ms: open_ms,
            close_time_ms: close_ms,
            open: open.0,
            high: high.0,
            low: low.0,
            close: close.0,
            volume: volume.0,
            trades: Some(trades),
        });
    }
    Ok(candles)
}

impl BinanceFuturesClient {
    /// The candles `request` asks for, of a symbol this line lists: one
    /// page, at most [`MAX_PER_REQUEST`] of them.
    pub(super) async fn klines(
        &self,
        request: &KlineRequest,
    ) -> Result<Vec<Candle>, ExchangeError> {
        if request.interval == Interval::S1 {
            return Err(ExchangeError::InvalidRequest {
                message: format!(
                    "binance's {} serve no 1s candles: ask for 1m or longer",
                    self.line.product.name
                ),
            });
        }
        let limit = request.limit.map(|limit| limit.min(MAX_PER_REQUEST));
        let (start_ms, end_ms) = (request.start_time_ms, request.end_time_ms);
        let (Category::Inverse, Some(start_ms), Some(end_ms)) = (self.category(), start_ms, end_ms)
        else {
            return self.klines_page(request, start_ms, end_ms, limit).await;
        };
        // No bar opens before 1970 or after now, so the walk starts and
        // ends there, however wide a window is asked for.
        let now_ms = self.now_ms();
        let mut from_ms = start_ms.max(0);
        loop {
            let until_ms = end_ms.min(from_ms.saturating_add(INVERSE_WINDOW_MS - 1));
            let page = self
                .klines_page(request, Some(from_ms), Some(until_ms), limit)
                .await?;
            if !page.is_empty() || until_ms >= end_ms || until_ms >= now_ms {
                return Ok(page);
            }
            from_ms = until_ms + 1;
        }
    }

    /// One request for `request`'s market, in the window given.
    async fn klines_page(
        &self,
        request: &KlineRequest,
        start_ms: Option<TimestampMs>,
        end_ms: Option<TimestampMs>,
        limit: Option<u16>,
    ) -> Result<Vec<Candle>, ExchangeError> {
        let mut params = vec![
            ("symbol", request.symbol.as_str().to_string()),
            ("interval", request.interval.as_str().to_string()),
        ];
        let bounds = [("startTime", start_ms), ("endTime", end_ms)];
        for (name, bound) in bounds {
            if let Some(bound) = bound {
                params.push((name, bound.to_string()));
            }
        }
        if let Some(limit) = limit {
            params.push(("limit", limit.to_string()));
        }
        let answer = self.public_alone(self.line.paths.klines, params).await?;
        let asked = Asked {
            interval: request.interval,
            start_ms,
            end_ms,
            limit,
        };
        page(answer, asked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExchangeErrorKind;
    use serde_json::json;

    const OPEN_MS: TimestampMs = 1_764_547_200_000;
    const MINUTE_MS: TimestampMs = 60_000;

    fn row(open_ms: TimestampMs, volume: &str) -> Value {
        json!([
            open_ms,
            "90338.0",
            "90401.9",
            "90288.0",
            "90390.6",
            volume,
            open_ms + MINUTE_MS - 1,
            "127.46482876",
            1249,
            "14643",
            "16.21147870",
            "0"
        ])
    }

    fn asked(start_ms: Option<TimestampMs>, end_ms: Option<TimestampMs>) -> Asked {
        Asked {
            interval: Interval::M1,
            start_ms,
            end_ms,
            limit: Some(3),
        }
    }

    #[test]
    fn a_row_is_read_digit_for_digit_and_its_volume_is_the_lines_own_figure() {
        let rows = json!([row(OPEN_MS, "115101"), row(OPEN_MS + MINUTE_MS, "0.010")]);
        let candles = page(rows, asked(Some(OPEN_MS), None)).expect("a page");
        assert_eq!(candles.len(), 2);
        let first = &candles[0];
        assert_eq!(
            (first.open_time_ms, first.close_time_ms),
            (OPEN_MS, OPEN_MS + MINUTE_MS - 1)
        );
        assert_eq!(
            [first.open, first.high, first.low, first.close].map(|price| price.to_string()),
            ["90338.0", "90401.9", "90288.0", "90390.6"]
        );
        // Contracts on one line and base asset on the other: neither is the
        // turnover beside it, and a scale is kept.
        assert_eq!(first.volume.to_string(), "115101");
        assert_eq!(candles[1].volume.to_string(), "0.010");
        assert_eq!(first.trades, Some(1249));
    }

    #[test]
    fn a_page_that_is_not_what_binance_says_of_one_cannot_be_read() {
        let next = OPEN_MS + MINUTE_MS;
        let mut short = row(OPEN_MS, "1");
        short[6] = json!(OPEN_MS + MINUTE_MS - 2);
        let mut float = row(OPEN_MS, "1");
        float[1] = json!(90338.0);
        let mut eleven = row(OPEN_MS, "1");
        eleven.as_array_mut().expect("a row").pop();
        for (rows, said) in [
            (json!([short]), "which is no whole 1m bar"),
            (
                json!([row(next, "1"), row(OPEN_MS, "1")]),
                "a page is ascending and unique",
            ),
            (
                json!([row(OPEN_MS, "1"), row(OPEN_MS, "1")]),
                "a page is ascending and unique",
            ),
            (
                json!([row(OPEN_MS, "1"), row(next + 1, "1")]),
                "ascending and unique on the 1m grid",
            ),
            (
                json!([row(OPEN_MS - MINUTE_MS, "1")]),
                "lies outside the window asked for",
            ),
            (
                json!([row(next + MINUTE_MS, "1")]),
                "lies outside the window asked for",
            ),
            (
                json!([
                    row(OPEN_MS, "1"),
                    row(next, "1"),
                    row(next, "1"),
                    row(next, "1")
                ]),
                "answered a request for 3 candles with 4",
            ),
            (json!([float]), "failed to decode binance's klines"),
            (json!([eleven]), "failed to decode binance's klines"),
            (json!({ "rows": [] }), "failed to decode binance's klines"),
        ] {
            let error = page(rows, asked(Some(OPEN_MS), Some(next))).expect_err("no page");
            assert_eq!(error.kind(), ExchangeErrorKind::InvalidResponse, "{error}");
            assert!(error.to_string().contains(said), "{error}");
        }
    }

    // A sync that follows the stream reads the candle before the stream's
    // from the pages an interval after its close, whatever wait is stated:
    // so the wait is no longer than the shortest interval a line serves.
    #[test]
    fn the_pages_settle_within_the_shortest_interval_a_line_serves() {
        let shortest = Interval::ALL
            .into_iter()
            .filter(|interval| *interval != Interval::S1)
            .map(Interval::step_ms)
            .min()
            .expect("an interval");
        assert_eq!(shortest, 60_000);
        assert!(TimestampMs::from(PAGES_SETTLE_MS) <= shortest);
    }

    #[test]
    fn a_gap_between_two_bars_and_an_empty_page_are_both_a_page() {
        let later = OPEN_MS + 7 * MINUTE_MS;
        let gapped = json!([row(OPEN_MS, "1"), row(later, "1")]);
        let candles = page(gapped, asked(Some(OPEN_MS), Some(later))).expect("a page");
        assert_eq!(candles.len(), 2);
        assert!(
            page(json!([]), asked(Some(OPEN_MS), Some(later)))
                .expect("a page")
                .is_empty()
        );
    }
}
