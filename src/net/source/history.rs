//! A market's stored bars read from a server's history routes, as the
//! [protocol](crate::protocol::segments) says a range is read: the range
//! asked for, each segment it lists downloaded, held to the size listed,
//! decompressed, held to its hash and decoded, the bars of the range kept,
//! and the tip appended.
//!
//! A window is answered with the first bars that open in it, a page of
//! them: the bars of as many intervals from its start as the page holds
//! bars. Where the server holds none there, the window is read on, a wider
//! range at a time, between the first and the last bar the server lists of
//! the market, until bars come or the window ends. So a page can hold fewer
//! bars than it may while more follow, where the server lacks some, but an
//! empty one says that nothing is left, which is what paging through an
//! exchange's candles relies on.
//!
//! What a server answers is held to what it was asked: a segment or a bar
//! of another market, a bar outside the range, bars that do not rise by
//! open time, and one that is no bar of the interval are each refused,
//! never stored.

use std::collections::VecDeque;
use std::sync::{Arc, PoisonError};

use super::{Inner, candle, exchange_error, misshapen, named, unreadable};
use crate::model::{Candle, MarketId, SegmentHash, TimestampMs};
use crate::ports::{ExchangeError, ExchangeErrorKind};
use crate::protocol::segments::{CandleRange, CandleRangeQuery, SEGMENT_FORMAT, SegmentEntry};
use crate::protocol::{ContentHash, ErrorCode};
use crate::storage::segments;

/// The most bars one call hands back.
pub(super) const MOST_BARS: u16 = 10_000;

/// The latest open time the protocol carries: every integer of its is below
/// 2^53 in magnitude.
pub(super) const MOST_MS: TimestampMs = (1 << 53) - 1;

/// The widest range asked for while a window is read on past a stretch
/// without bars: a leap year of `1m` bars, the most a server serves in one
/// answer where nothing sets it. A server that serves less refuses a range
/// that wide, and the window is read on at half the width it refused.
const WIDEST_BARS: i64 = 527_040;

/// How many segments are kept decoded: a page of fewer bars than a segment
/// holds reads the same one again.
const KEPT_SEGMENTS: usize = 4;

/// The segments read last, decoded, by their names: a segment never
/// changes, so a copy is as good as the server's.
#[derive(Default)]
pub(super) struct Segments {
    kept: VecDeque<(ContentHash, Arc<Vec<Candle>>)>,
}

impl Segments {
    fn get(&self, hash: &ContentHash) -> Option<Arc<Vec<Candle>>> {
        self.kept
            .iter()
            .find(|(kept, _)| kept == hash)
            .map(|(_, candles)| Arc::clone(candles))
    }

    fn keep(&mut self, hash: ContentHash, candles: Arc<Vec<Candle>>) {
        if self.kept.len() >= KEPT_SEGMENTS {
            self.kept.pop_front();
        }
        self.kept.push_back((hash, candles));
    }
}

impl Inner {
    /// The first bars of `market` the server stores that open from
    /// `start_ms` to `end_ms`, oldest first and `limit` at most; none only
    /// where it stores none there.
    pub(super) async fn first_bars(
        &self,
        market: &MarketId,
        start_ms: TimestampMs,
        end_ms: TimestampMs,
        limit: usize,
    ) -> Result<Vec<Candle>, ExchangeError> {
        let (start_ms, end_ms) = (
            start_ms.clamp(-MOST_MS, MOST_MS),
            end_ms.clamp(-MOST_MS, MOST_MS),
        );
        if limit == 0 || start_ms > end_ms {
            return Ok(Vec::new());
        }
        let page = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut widest = WIDEST_BARS.max(page);
        let mut width = page;
        let mut from_ms = start_ms;
        // The first and the last bar the server lists of the market, asked
        // for once, and only where a window came back empty.
        let mut span = None;
        loop {
            let to_ms = last_of(from_ms, width, market).min(end_ms);
            let range = match self.range(market, from_ms, to_ms).await {
                Ok(range) => range,
                // A range wider than this server serves in one answer: the
                // window is read on at half the width, and never wider.
                Err(refusal)
                    if width > page && refusal.kind() == ExchangeErrorKind::InvalidRequest =>
                {
                    widest = (width / 2).max(page);
                    width = widest;
                    continue;
                }
                Err(failure) => return Err(failure),
            };
            let bars = self.bars_of(market, &range, limit).await?;
            if !bars.is_empty() || to_ms >= end_ms {
                return Ok(bars);
            }
            let listed = match span {
                Some(listed) => listed,
                None => *span.insert(self.span(market).await?),
            };
            let Some((first_ms, last_ms)) = listed else {
                return Ok(Vec::new());
            };
            if to_ms >= last_ms {
                return Ok(Vec::new());
            }
            from_ms = to_ms.saturating_add(1).max(first_ms);
            if from_ms > end_ms {
                return Ok(Vec::new());
            }
            width = width.saturating_mul(2).min(widest);
        }
    }

    /// The bars of `market` the server stores that open in the newest
    /// `limit` intervals up to `end_ms`, or up to its newest bar where that
    /// opens earlier, oldest first: fewer than `limit`, or none, where it
    /// holds none of some of those intervals.
    pub(super) async fn newest_bars(
        &self,
        market: &MarketId,
        end_ms: TimestampMs,
        limit: usize,
    ) -> Result<Vec<Candle>, ExchangeError> {
        let Some((_, last_ms)) = self.span(market).await? else {
            return Ok(Vec::new());
        };
        let to_ms = end_ms.min(last_ms).clamp(-MOST_MS, MOST_MS);
        // Whole intervals, the last of which ends with `to_ms`: an end
        // between two open times reads the bar that opens before it.
        let back = i64::try_from(limit)
            .unwrap_or(i64::MAX)
            .saturating_mul(market.interval.step_ms())
            .saturating_sub(1);
        let from_ms = to_ms.saturating_sub(back).max(-MOST_MS);
        if limit == 0 || from_ms > to_ms {
            return Ok(Vec::new());
        }
        let range = self.range(market, from_ms, to_ms).await?;
        // `limit` intervals hold no more bars than that.
        self.bars_of(market, &range, limit).await
    }

    /// The open times of the first and the last bar the server lists of
    /// `market`, or `None` where it lists the market not at all.
    async fn span(
        &self,
        market: &MarketId,
    ) -> Result<Option<(TimestampMs, TimestampMs)>, ExchangeError> {
        let index = self.client.markets().await.map_err(exchange_error)?;
        Ok(index
            .markets
            .iter()
            .find(|entry| {
                names(market)
                    == [
                        &entry.exchange,
                        &entry.category,
                        &entry.symbol,
                        &entry.interval,
                    ]
            })
            .map(|entry| (entry.first_open_ms, entry.last_open_ms)))
    }

    /// What the server answers for the bars of `market` that open from
    /// `from_ms` to `to_ms`.
    async fn range(
        &self,
        market: &MarketId,
        from_ms: TimestampMs,
        to_ms: TimestampMs,
    ) -> Result<CandleRange, ExchangeError> {
        let [exchange, category, symbol, interval] = names(market).map(str::to_string);
        let query = CandleRangeQuery {
            exchange,
            category: Some(category),
            symbol,
            interval,
            start_open_ms: from_ms,
            end_open_ms: to_ms,
        };
        self.client.candles(&query).await.map_err(exchange_error)
    }

    /// The first `limit` bars of `range`, an answer for `market`: the bars
    /// of its segments that open in it, each segment downloaded only where
    /// the ones before it left room, and then its tip.
    async fn bars_of(
        &self,
        market: &MarketId,
        range: &CandleRange,
        limit: usize,
    ) -> Result<Vec<Candle>, ExchangeError> {
        let asked = range.start_open_ms..=range.end_open_ms;
        let mut bars: Vec<Candle> = Vec::new();
        for entry in &range.segments {
            if bars.len() >= limit {
                break;
            }
            let candles = self.segment(market, entry).await?;
            for candle in candles.iter() {
                if asked.contains(&candle.open_time_ms) {
                    self.rises(market, bars.last(), candle)?;
                    bars.push(candle.clone());
                }
            }
        }
        if bars.len() < limit {
            for bar in &range.tip {
                if !asked.contains(&bar.open_time_ms) {
                    return Err(unreadable(
                        &self.client,
                        format_args!(
                            "answered a query for the bars of {} that open from {} to {} with \
                             one that opens at {}",
                            named(market),
                            range.start_open_ms,
                            range.end_open_ms,
                            bar.open_time_ms
                        ),
                    ));
                }
                let candle = candle(bar);
                self.rises(market, bars.last(), &candle)?;
                bars.push(candle);
            }
        }
        bars.truncate(limit);
        Ok(bars)
    }

    /// Refuses `next`, a bar of an answer, where it does not open after
    /// `last`, the bar before it, or is no bar of the market's interval,
    /// on the grid of the bar before it or, for an answer's first bar, of
    /// the newest bar handed on.
    fn rises(
        &self,
        market: &MarketId,
        last: Option<&Candle>,
        next: &Candle,
    ) -> Result<(), ExchangeError> {
        let last_ms = last.map(|last| last.open_time_ms);
        if let Some(last_ms) = last_ms
            && next.open_time_ms <= last_ms
        {
            return Err(unreadable(
                &self.client,
                format_args!(
                    "listed the bar of {} that opens at {} after the one that opens at \
                     {last_ms}: a range's bars come in the order they opened, each once",
                    named(market),
                    next.open_time_ms
                ),
            ));
        }
        // An answer's first bar is held to the grid of the newest bar handed
        // on of the market: a stream is held to that bar's grid in turn.
        let known_ms = last_ms.or_else(|| self.newest(market));
        match misshapen(market, next, known_ms) {
            Some(why) => Err(unreadable(&self.client, format_args!("listed {why}"))),
            None => Ok(()),
        }
    }

    /// The candles of the segment `entry` names, a segment of `market`:
    /// from the ones kept, or downloaded, checked and decoded.
    async fn segment(
        &self,
        market: &MarketId,
        entry: &SegmentEntry,
    ) -> Result<Arc<Vec<Candle>>, ExchangeError> {
        let of = [
            &entry.exchange,
            &entry.category,
            &entry.symbol,
            &entry.interval,
        ];
        if names(market) != of {
            return Err(unreadable(
                &self.client,
                format_args!(
                    "listed segment {} of {} {} {} {} among the bars of {}",
                    entry.hash,
                    entry.exchange,
                    entry.category,
                    entry.symbol,
                    entry.interval,
                    named(market)
                ),
            ));
        }
        if entry.format != SEGMENT_FORMAT {
            return Err(unreadable(
                &self.client,
                format_args!(
                    "listed segment {} in format {}, and this build reads format \
                     {SEGMENT_FORMAT}",
                    entry.hash, entry.format
                ),
            ));
        }
        let kept = {
            let segments = self.segments.lock().unwrap_or_else(PoisonError::into_inner);
            segments.get(&entry.hash)
        };
        if let Some(candles) = kept {
            return Ok(candles);
        }
        let bytes = match self.client.segment(entry).await {
            Ok(bytes) => bytes,
            // A window packed again since the range was answered: the range
            // asked again lists the segment that took this one's place.
            Err(gone) if gone.code() == Some(ErrorCode::NotFound) => {
                return Err(ExchangeError::api(
                    ExchangeErrorKind::Unavailable,
                    None,
                    gone.to_string(),
                ));
            }
            Err(failure) => return Err(exchange_error(failure)),
        };
        let name = SegmentHash::from_digest(*entry.hash.digest());
        let candles = segments::open(&bytes, &name).map_err(|damage| {
            unreadable(
                &self.client,
                format_args!("sent segment {} damaged: {damage}", entry.hash),
            )
        })?;
        let listed = entry.range;
        let holds = (
            candles.first().map(|candle| candle.open_time_ms),
            candles.last().map(|candle| candle.open_time_ms),
            u32::try_from(candles.len()).ok(),
        );
        let lists = (
            Some(listed.first_open_ms),
            Some(listed.last_open_ms),
            Some(listed.bar_count),
        );
        if holds != lists {
            return Err(unreadable(
                &self.client,
                format_args!(
                    "listed segment {} as {} bars that open from {} to {}, which is not what \
                     it holds",
                    entry.hash, listed.bar_count, listed.first_open_ms, listed.last_open_ms
                ),
            ));
        }
        let candles = Arc::new(candles);
        let mut segments = self.segments.lock().unwrap_or_else(PoisonError::into_inner);
        segments.keep(entry.hash, Arc::clone(&candles));
        Ok(candles)
    }
}

/// A market's four names as the protocol spells them: the venue, the
/// category, the symbol and the interval.
pub(super) fn names(market: &MarketId) -> [&str; 4] {
    [
        market.exchange.venue().as_str(),
        market.category().as_str(),
        market.symbol.as_str(),
        market.interval.as_str(),
    ]
}

/// The open time of the last of `width` bars of `market`'s interval from
/// `from_ms` on.
fn last_of(from_ms: TimestampMs, width: i64, market: &MarketId) -> TimestampMs {
    let span = width
        .saturating_sub(1)
        .saturating_mul(market.interval.step_ms());
    from_ms.saturating_add(span).min(MOST_MS)
}
