//! One market a session follows: a `subscribe` read into the market and
//! where to resume, the stored bars a resume replays, and how far the
//! session has been sent the market, so that each bar goes once, in order,
//! and every bar that does not go is named in a gap notice.

use crate::model::{Candle, ExchangeId, MarketId, TimestampMs};
use crate::ports::CandleQuery;
use crate::protocol::stream::{GapNotice, GapReason, ServerFrame, Subscribe};
use crate::server::refusal::Refusal;
use crate::server::selection::{named, names, within_integer_bound};
use crate::server::store::ServedStore;

/// Reads a `subscribe`: its market, every name in its one canonical form,
/// and the time it resumes from.
pub(super) fn read(asked: &Subscribe) -> Result<(MarketId, Option<TimestampMs>), Refusal> {
    let (venue, category, symbol, interval) = names(
        &asked.exchange,
        Some(&asked.category),
        &asked.symbol,
        &asked.interval,
    )?;
    // A frame names its category: the field is no option.
    let category = category.ok_or_else(|| Refusal::internal("the server cannot read a market"))?;
    if let Some(from) = asked.resume_from_open_ms {
        within_integer_bound("resume_from_open_ms", from)?;
    }
    let market = MarketId::new(ExchangeId::from_parts(venue, category), symbol, interval);
    Ok((market, asked.resume_from_open_ms))
}

/// What a subscription starts with: the stored bars it replays, the oldest
/// first, and the last of the stored bars before them that it asked for
/// and a resume does not reach back to.
#[derive(Debug, Default)]
pub(super) struct Replay {
    pub(super) candles: Vec<Candle>,
    pub(super) beyond_open_ms: Option<TimestampMs>,
}

/// Reads what a subscription of `market` starts with: nothing where it
/// resumes from nowhere, and otherwise the newest `max_resume_bars` stored
/// bars from `resume` on. A market the store holds no bars of is refused.
pub(super) fn replay(
    store: &dyn ServedStore,
    market: &MarketId,
    resume: Option<TimestampMs>,
    max_resume_bars: u32,
) -> Result<Replay, Refusal> {
    let reading = |failure| Refusal::storage("reading a subscription's bars", failure);
    let none_stored =
        || Refusal::not_found(format!("the server stores no bars of {}", named(market)));
    let limit = usize::try_from(max_resume_bars).unwrap_or(usize::MAX);
    let (Some(from), true) = (resume, limit > 0) else {
        let newest = store
            .max_open_time_ms(market)
            .map_err(reading)?
            .ok_or_else(none_stored)?;
        // A server that replays nothing reaches back to no stored bar.
        let beyond_open_ms = resume.filter(|from| *from <= newest).map(|_| newest);
        return Ok(Replay {
            candles: Vec::new(),
            beyond_open_ms,
        });
    };
    let mut candles = store.load_recent_candles(market, limit).map_err(reading)?;
    let Some(oldest) = candles.first().map(|candle| candle.open_time_ms) else {
        return Err(none_stored());
    };
    // As many as a resume replays, and the oldest of them after the resume
    // point: the store may hold more between the two, and is asked.
    let before = oldest.saturating_sub(market.interval.step_ms());
    let beyond_open_ms = if candles.len() == limit && before >= from {
        let between = CandleQuery {
            start_time_ms: Some(from),
            end_time_ms: Some(before),
            limit: Some(1),
        };
        let older = store.load_candles(market, between).map_err(reading)?;
        (!older.is_empty()).then_some(before)
    } else {
        None
    };
    candles.retain(|candle| candle.open_time_ms >= from);
    Ok(Replay {
        candles,
        beyond_open_ms,
    })
}

/// How far a session has been sent a market.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cursor {
    /// Nothing yet, and the next bar to close is the first.
    Live,
    /// Nothing yet, and the first bar is the first that opens at this time
    /// or after it.
    From(TimestampMs),
    /// Every bar before this open time, which is the next bar's.
    Next(TimestampMs),
}

/// What comes of a bar's turn on a subscription.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Turn {
    /// The session has the bar, or never asked for it.
    Skip,
    /// The bar is the next one.
    Send,
    /// The bar goes after a notice of the bars missing before it, from
    /// `first_open_ms` to `last_open_ms`.
    SendAfterGap {
        first_open_ms: TimestampMs,
        last_open_ms: TimestampMs,
    },
}

/// A market a session follows.
#[derive(Debug)]
pub(super) struct Subscription {
    pub(super) id: u64,
    pub(super) market: MarketId,
    step_ms: TimestampMs,
    cursor: Cursor,
}

impl Subscription {
    /// The subscription numbered `id` of `market`, from `resume` on, or
    /// from the next bar to close.
    pub(super) fn new(id: u64, market: MarketId, resume: Option<TimestampMs>) -> Self {
        Self {
            id,
            step_ms: market.interval.step_ms(),
            market,
            cursor: resume.map_or(Cursor::Live, Cursor::From),
        }
    }

    /// Takes the turn of the bar that opened at `open_time_ms`: whether it
    /// goes, and what is missing before it. A bar that goes moves the
    /// subscription past it.
    pub(super) fn turn(&mut self, open_time_ms: TimestampMs) -> Turn {
        let expected = match self.cursor {
            Cursor::Live => open_time_ms,
            Cursor::From(from) if open_time_ms < from => return Turn::Skip,
            Cursor::From(from) => self.first_at_or_after(from, open_time_ms),
            Cursor::Next(next) if open_time_ms < next => return Turn::Skip,
            Cursor::Next(next) => next,
        };
        self.cursor = Cursor::Next(open_time_ms.saturating_add(self.step_ms));
        if expected < open_time_ms {
            Turn::SendAfterGap {
                first_open_ms: expected,
                last_open_ms: open_time_ms.saturating_sub(self.step_ms),
            }
        } else {
            Turn::Send
        }
    }

    /// The notice of the stored bars a resume does not reach back to, the
    /// last of which opened at `last_open_ms`, or none where the session
    /// asked for none of them. Moves the subscription past them.
    pub(super) fn beyond_resume(&mut self, last_open_ms: TimestampMs) -> Option<ServerFrame> {
        let Cursor::From(from) = self.cursor else {
            return None;
        };
        if last_open_ms < from {
            return None;
        }
        let first_open_ms = self.first_at_or_after(from, last_open_ms);
        self.cursor = Cursor::Next(last_open_ms.saturating_add(self.step_ms));
        Some(self.gap(first_open_ms, last_open_ms, GapReason::BeyondResume))
    }

    /// The notice of the bars a session that fell behind did not get, of
    /// those that opened from `first_open_ms` to `last_open_ms`: none where
    /// it has them all, or asked for none of them.
    pub(super) fn slow_consumer(
        &self,
        first_open_ms: TimestampMs,
        last_open_ms: TimestampMs,
    ) -> Option<ServerFrame> {
        let first_open_ms = match self.cursor {
            Cursor::Live => first_open_ms,
            Cursor::From(from) if last_open_ms < from => return None,
            Cursor::From(from) => self.first_at_or_after(from, last_open_ms),
            Cursor::Next(next) if last_open_ms < next => return None,
            Cursor::Next(next) => next,
        };
        Some(self.gap(first_open_ms, last_open_ms, GapReason::SlowConsumer))
    }

    /// A notice that the market's bars from `first_open_ms` to
    /// `last_open_ms` are not sent, and why.
    pub(super) fn gap(
        &self,
        first_open_ms: TimestampMs,
        last_open_ms: TimestampMs,
        reason: GapReason,
    ) -> ServerFrame {
        ServerFrame::GapNotice(GapNotice {
            exchange: self.market.exchange.venue().as_str().to_string(),
            category: self.market.category().as_str().to_string(),
            symbol: self.market.symbol.as_str().to_string(),
            interval: self.market.interval.as_str().to_string(),
            first_open_ms,
            last_open_ms,
            reason,
        })
    }

    /// The open time of the first bar at or after `from`, on the grid of
    /// the bar that opened at `open_time_ms`, which is not before `from`.
    /// No interval's grid is known but by a bar on it: a week's bars open
    /// on Mondays, not on multiples of a week.
    fn first_at_or_after(&self, from: TimestampMs, open_time_ms: TimestampMs) -> TimestampMs {
        let steps = open_time_ms.saturating_sub(from) / self.step_ms;
        open_time_ms.saturating_sub(steps.saturating_mul(self.step_ms))
    }
}

#[cfg(test)]
mod tests;
