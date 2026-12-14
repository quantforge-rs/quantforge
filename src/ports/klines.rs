//! Paging through a window of candles longer than one request returns.
//! [`KlinePages`] walks it oldest first, each page from one bar after the
//! last candle of the page before, so that every candle in the window comes
//! once and none between two pages is skipped; an empty page means nothing
//! is left. Data sync, the live engine and the conformance suite walk a
//! window through it.

use std::fmt;

use tracing::warn;

use super::{ExchangeError, MarketDataConnector};
use crate::model::{Candle, Interval, KlineRequest, Symbol, TimestampMs};

/// The pages of one market's candles that open in a window, both of its
/// bounds inclusive on open time.
pub struct KlinePages<'a> {
    source: &'a dyn MarketDataConnector,
    symbol: Symbol,
    interval: Interval,
    /// Where the next page starts: `None` once the window is walked.
    next_ms: Option<TimestampMs>,
    end_ms: TimestampMs,
    limit: u16,
}

impl<'a> KlinePages<'a> {
    /// The pages of `symbol`'s `interval` candles that open in
    /// `start_ms..=end_ms`, at most `limit` candles a page, or as many as
    /// `source` serves in one request where that is fewer.
    pub fn new(
        source: &'a dyn MarketDataConnector,
        symbol: Symbol,
        interval: Interval,
        start_ms: TimestampMs,
        end_ms: TimestampMs,
        limit: u16,
    ) -> Self {
        let limit = match source.capabilities().market_data.max_klines_per_request {
            0 => limit,
            max => limit.min(max),
        };
        Self {
            source,
            symbol,
            interval,
            next_ms: Some(start_ms).filter(|start_ms| *start_ms <= end_ms),
            end_ms,
            limit,
        }
    }

    /// The next page, oldest first, or `None` once the window is walked. A
    /// page whose last candle does not open after the page's start, which
    /// breaks the exchange's contract, is the walk's last, with a warning:
    /// walking on would ask for the same page again.
    pub async fn next_page(&mut self) -> Result<Option<Vec<Candle>>, ExchangeError> {
        let Some(start_ms) = self.next_ms else {
            return Ok(None);
        };
        let page = self
            .source
            .fetch_klines(&KlineRequest {
                symbol: self.symbol.clone(),
                interval: self.interval,
                start_time_ms: Some(start_ms),
                end_time_ms: Some(self.end_ms),
                limit: Some(self.limit),
            })
            .await?;
        let Some(last_ms) = page.last().map(|candle| candle.open_time_ms) else {
            self.next_ms = None;
            return Ok(None);
        };
        let next_ms = last_ms.saturating_add(self.interval.step_ms());
        if next_ms <= start_ms {
            warn!(
                symbol = %self.symbol,
                interval = %self.interval,
                start_ms,
                last_ms,
                "a klines page did not advance past its start: paging stops there"
            );
        }
        self.next_ms =
            Some(next_ms).filter(|next_ms| start_ms < *next_ms && *next_ms <= self.end_ms);
        Ok(Some(page))
    }
}

impl fmt::Debug for KlinePages<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KlinePages")
            .field("symbol", &self.symbol)
            .field("interval", &self.interval)
            .field("next_ms", &self.next_ms)
            .field("end_ms", &self.end_ms)
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use rust_decimal::Decimal;

    use super::*;
    use crate::ports::{ExchangeCapabilities, ExchangeConnector, MarketDataCapabilities};
    use crate::{ExchangeId, SymbolRules};

    /// 2026-01-01T00:00:00Z.
    pub(crate) const HISTORY_START_MS: TimestampMs = 1_767_225_600_000;
    const MINUTE_MS: TimestampMs = 60_000;

    /// An exchange that has every 1m candle from [`HISTORY_START_MS`] on,
    /// `bars` of them, serves a window as Binance does, at most `max` a
    /// request, and records each request's start and limit.
    #[derive(Debug)]
    pub(crate) struct History {
        pub(crate) bars: i64,
        pub(crate) max: u16,
        pub(crate) asked: Mutex<Vec<(TimestampMs, u16)>>,
    }

    impl History {
        pub(crate) fn new(bars: i64, max: u16) -> Self {
            Self {
                bars,
                max,
                asked: Mutex::default(),
            }
        }

        pub(crate) fn asked(&self) -> Vec<(TimestampMs, u16)> {
            self.asked.lock().expect("the requests").clone()
        }
    }

    pub(crate) fn candle(open_time_ms: TimestampMs) -> Candle {
        Candle {
            open_time_ms,
            close_time_ms: open_time_ms + MINUTE_MS - 1,
            open: Decimal::ONE,
            high: Decimal::ONE,
            low: Decimal::ONE,
            close: Decimal::ONE,
            volume: Decimal::ONE,
            trades: Some(1),
        }
    }

    impl ExchangeConnector for History {
        fn exchange_id(&self) -> ExchangeId {
            ExchangeId::BinanceSpot
        }

        fn capabilities(&self) -> ExchangeCapabilities {
            ExchangeCapabilities {
                market_data: MarketDataCapabilities {
                    max_klines_per_request: self.max,
                    ..MarketDataCapabilities::default()
                },
                ..ExchangeCapabilities::default()
            }
        }

        fn is_production(&self) -> bool {
            false
        }
    }

    #[async_trait]
    impl MarketDataConnector for History {
        async fn fetch_klines(&self, request: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
            let start = request.start_time_ms.expect("a start");
            let end = request.end_time_ms.expect("an end");
            let limit = request.limit.expect("a limit");
            self.asked
                .lock()
                .expect("the requests")
                .push((start, limit));
            let first = (start - HISTORY_START_MS + MINUTE_MS - 1)
                .div_euclid(MINUTE_MS)
                .max(0);
            Ok((first..self.bars)
                .map(|bar| HISTORY_START_MS + bar * MINUTE_MS)
                .take_while(|open| *open <= end)
                .take(usize::from(limit.min(self.max)))
                .map(candle)
                .collect())
        }

        async fn fetch_symbol_rules(&self, _: &Symbol) -> Result<SymbolRules, ExchangeError> {
            Err(ExchangeError::InvalidRequest {
                message: "a history has no rules".to_string(),
            })
        }

        async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
            Ok(HISTORY_START_MS + self.bars * MINUTE_MS)
        }
    }

    fn symbol() -> Symbol {
        Symbol::new("BTCUSDT").expect("symbol")
    }

    async fn walk(pages: &mut KlinePages<'_>) -> Vec<Vec<Candle>> {
        let mut walked = Vec::new();
        while let Some(page) = pages.next_page().await.expect("a page") {
            walked.push(page);
        }
        walked
    }

    // Three days of minutes, 4320 candles: four full pages and a fifth of
    // 320, each from the bar after the last, and then nothing more is asked.
    #[tokio::test]
    async fn a_multi_day_window_of_minutes_comes_once_each_in_pages_of_the_limit() {
        let history = History::new(4_320, 1_000);
        let end = HISTORY_START_MS + 4_319 * MINUTE_MS;
        let mut pages = KlinePages::new(
            &history,
            symbol(),
            Interval::M1,
            HISTORY_START_MS,
            end,
            1_000,
        );
        let walked = walk(&mut pages).await;

        let sizes: Vec<usize> = walked.iter().map(Vec::len).collect();
        assert_eq!(sizes, [1_000, 1_000, 1_000, 1_000, 320]);
        let opens: Vec<TimestampMs> = walked.iter().flatten().map(|c| c.open_time_ms).collect();
        let expected: Vec<TimestampMs> = (0..4_320)
            .map(|bar| HISTORY_START_MS + bar * MINUTE_MS)
            .collect();
        assert_eq!(opens, expected);
        let starts: Vec<TimestampMs> = history.asked().iter().map(|(start, _)| *start).collect();
        assert_eq!(
            starts,
            (0..5)
                .map(|page| HISTORY_START_MS + page * 1_000 * MINUTE_MS)
                .collect::<Vec<_>>()
        );
        assert!(pages.next_page().await.expect("done").is_none());
        assert_eq!(history.asked().len(), 5);
    }

    // The window ends with the history: the walk asks once more past it and
    // stops on the empty page.
    #[tokio::test]
    async fn an_empty_page_ends_the_walk() {
        let history = History::new(10, 1_000);
        let mut pages = KlinePages::new(
            &history,
            symbol(),
            Interval::M1,
            HISTORY_START_MS,
            HISTORY_START_MS + 100 * MINUTE_MS,
            4,
        );
        let sizes: Vec<usize> = walk(&mut pages).await.iter().map(Vec::len).collect();
        assert_eq!(sizes, [4, 4, 2]);
        assert_eq!(history.asked().len(), 4);
    }

    #[tokio::test]
    async fn a_limit_past_the_exchanges_maximum_asks_for_the_maximum() {
        let history = History::new(30, 10);
        let mut pages = KlinePages::new(
            &history,
            symbol(),
            Interval::M1,
            HISTORY_START_MS,
            HISTORY_START_MS + 29 * MINUTE_MS,
            u16::MAX,
        );
        assert_eq!(walk(&mut pages).await.len(), 3);
        assert!(history.asked().iter().all(|(_, limit)| *limit == 10));
    }

    #[tokio::test]
    async fn a_window_that_ends_before_it_starts_asks_for_nothing() {
        let history = History::new(10, 1_000);
        let mut pages = KlinePages::new(
            &history,
            symbol(),
            Interval::M1,
            HISTORY_START_MS + MINUTE_MS,
            HISTORY_START_MS,
            1_000,
        );
        assert!(pages.next_page().await.expect("nothing").is_none());
        assert!(history.asked().is_empty());
    }

    /// Answers every request with the same old candle.
    #[derive(Debug)]
    struct Stuck;

    impl ExchangeConnector for Stuck {
        fn exchange_id(&self) -> ExchangeId {
            ExchangeId::BinanceSpot
        }

        fn capabilities(&self) -> ExchangeCapabilities {
            ExchangeCapabilities::default()
        }

        fn is_production(&self) -> bool {
            false
        }
    }

    #[async_trait]
    impl MarketDataConnector for Stuck {
        async fn fetch_klines(&self, _: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
            Ok(vec![candle(HISTORY_START_MS)])
        }

        async fn fetch_symbol_rules(&self, _: &Symbol) -> Result<SymbolRules, ExchangeError> {
            Err(ExchangeError::InvalidRequest {
                message: "stuck".to_string(),
            })
        }

        async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
            Ok(HISTORY_START_MS)
        }
    }

    // Asking again would bring the same page back, so the walk ends on it.
    #[tokio::test]
    async fn a_page_that_does_not_advance_is_the_walks_last() {
        let start = HISTORY_START_MS + 10 * MINUTE_MS;
        let mut pages = KlinePages::new(
            &Stuck,
            symbol(),
            Interval::M1,
            start,
            start + 100 * MINUTE_MS,
            5,
        );
        let page = pages.next_page().await.expect("a page").expect("stuck");
        assert_eq!(page, [candle(HISTORY_START_MS)]);
        assert!(pages.next_page().await.expect("ended").is_none());
    }
}
