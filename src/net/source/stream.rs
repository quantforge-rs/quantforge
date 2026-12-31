//! A market followed over one session of a server's `/stream`
//! ([`KlineStream`]): subscribed from the bar after the newest the source
//! has handed on of the market, so that the server replays what it stored
//! since and then sends each bar as it closes.
//!
//! The stream hands on every bar the server holds from there, in the order
//! they opened, each once:
//!
//! - **A notice is filled.** Where the server says it does not send bars
//!   ([`GapNotice`]), because a resume does not reach back to them, because
//!   the session fell behind, or because it holds none there, the range is
//!   read from the history routes and handed on before the bars that
//!   follow, from the last bar handed on: a notice that starts later than
//!   the next bar leaves none out. The server sends a bar only once its
//!   store holds it, so the history has every bar a session was not sent.
//! - **A shortfall is filled.** A bar that opens more than an interval
//!   after the last one handed on, with no notice of what lies between, has
//!   the range between them read the same way first.
//! - **An overlap is passed over.** A bar the session sends that the
//!   history has already brought is not handed on again.
//! - **The order is held, and a bar's shape.** A bar the session sends
//!   that does not open after the one it sent before breaks the server's
//!   word; so does one whose last millisecond is not its open time plus the
//!   interval, less one, or that opens off the grid of the newest bar the
//!   source knows of; and a bar or a notice of another market is none of
//!   the session's. Each fails the stream as an answer that cannot be
//!   read, which no caller waits out.
//!
//! The session is listened to while the history is read, so that the
//! server's pings are answered and it is not taken for gone: what it says
//! meanwhile waits its turn, [`MOST_WAITING`] events at most.
//!
//! The stream ends in the ordinary way, `Ok(None)`, where the server closes
//! a session that fell behind: the next one takes the market up at once. A
//! server that stops, fails, or goes quiet fails the stream as a failure
//! that passes, for its caller to wait out before it opens another.

use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use tracing::{debug, info};

use super::history::{MOST_BARS, names};
use super::{Inner, candle, exchange_error, misshapen, named, refused, unreadable};
use crate::model::{Candle, MarketId, TimestampMs};
use crate::net::client::{BarEvent, BarSession, ClientError};
use crate::ports::{ExchangeError, ExchangeErrorKind, KlineStream};
use crate::protocol::stream::{BarClosed, CloseCode, GapNotice, Subscribe};

/// The most events of a session that wait while the history is read: past
/// them the session is not read until the history has answered, and a
/// server that sends on closes it as one that fell behind.
const MOST_WAITING: usize = 1_024;

/// An open session that follows one market.
pub(super) struct RemoteBars {
    inner: Arc<Inner>,
    session: BarSession,
    market: MarketId,
    /// Every bar of the market that opens by this time is behind the
    /// stream: handed on, or looked for in the server's history and not
    /// there. `None` until the first bar of a stream that resumes from
    /// nowhere.
    through_ms: Option<TimestampMs>,
    /// The open time of the last bar the session sent.
    sent_ms: Option<TimestampMs>,
    /// Bars read from the history, on their way to the caller.
    filled: VecDeque<Candle>,
    /// What is left of a range the history is read for: the open times it
    /// goes on from and ends at.
    filling: Option<(TimestampMs, TimestampMs)>,
    /// A bar the session sent that goes once the range before it is filled.
    held: Option<Candle>,
    /// What the session said while the history was read.
    waiting: VecDeque<BarEvent>,
    /// Whether the session's close is among what waits: nothing more is
    /// read of it.
    closed: bool,
}

impl fmt::Debug for RemoteBars {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteBars")
            .field("market", &self.market)
            .field("session", &self.session)
            .field("through_ms", &self.through_ms)
            .finish_non_exhaustive()
    }
}

/// Opens a session of `inner`'s server and subscribes it to `market`, from
/// the bar after the newest handed on of it.
pub(super) async fn open(inner: Arc<Inner>, market: MarketId) -> Result<RemoteBars, ExchangeError> {
    let mut session = inner.client.bars().await.map_err(exchange_error)?;
    let through_ms = inner.newest(&market);
    let [exchange, category, symbol, interval] = names(&market).map(str::to_string);
    let subscribe = Subscribe {
        exchange,
        category,
        symbol,
        interval,
        // The first bar wanted is the first that opens after the newest.
        resume_from_open_ms: through_ms.map(|newest_ms| newest_ms.saturating_add(1)),
    };
    session
        .subscribe(&subscribe)
        .await
        .map_err(exchange_error)?;
    debug!(
        market = %named(&market),
        session = %session.welcome().session_id,
        resume_from_open_ms = ?subscribe.resume_from_open_ms,
        "following a market on a server's stream"
    );
    Ok(RemoteBars {
        inner,
        session,
        market,
        through_ms,
        sent_ms: None,
        filled: VecDeque::new(),
        filling: None,
        held: None,
        waiting: VecDeque::new(),
        closed: false,
    })
}

#[async_trait]
impl KlineStream for RemoteBars {
    async fn next_closed(&mut self) -> Result<Option<Candle>, ExchangeError> {
        loop {
            if let Some(candle) = self.filled.pop_front() {
                return Ok(Some(self.hand_on(candle)));
            }
            if let Some((from_ms, to_ms)) = self.filling {
                self.fill(from_ms, to_ms).await?;
                continue;
            }
            if let Some(candle) = self.held.take() {
                return Ok(Some(self.hand_on(candle)));
            }
            let event = match self.waiting.pop_front() {
                Some(event) => event,
                None => self.session.next().await.map_err(exchange_error)?,
            };
            match event {
                BarEvent::Bar(closed) => {
                    if let Some(candle) = self.sent(&closed)? {
                        return Ok(Some(self.hand_on(candle)));
                    }
                }
                BarEvent::Gap(notice) => self.noticed(&notice)?,
                BarEvent::Refused(body) => return Err(refused(body.code, body.message)),
                BarEvent::Closed { code, reason } => return self.ended(code, &reason),
            }
        }
    }
}

impl RemoteBars {
    /// Refuses a frame that names another market than the one followed.
    fn of_market(&self, frame: &str, of: [&String; 4]) -> Result<(), ExchangeError> {
        if names(&self.market) == of {
            return Ok(());
        }
        Err(unreadable(
            &self.inner.client,
            format_args!(
                "sent a {frame} of {} {} {} {} on a session that follows {} alone",
                of[0],
                of[1],
                of[2],
                of[3],
                named(&self.market)
            ),
        ))
    }

    /// Takes a bar the session sent: the candle to hand on now, or `None`
    /// where it was handed on before, or waits for the range before it to
    /// be filled. One that does not open after the bar the session sent
    /// before it is refused, and so is one that is no bar of the interval.
    fn sent(&mut self, closed: &BarClosed) -> Result<Option<Candle>, ExchangeError> {
        let of = [
            &closed.exchange,
            &closed.category,
            &closed.symbol,
            &closed.interval,
        ];
        self.of_market("bar", of)?;
        let open_ms = closed.bar.open_time_ms;
        if let Some(sent_ms) = self.sent_ms
            && open_ms <= sent_ms
        {
            return Err(unreadable(
                &self.inner.client,
                format_args!(
                    "sent the bar of {} that opens at {open_ms} after the one that opens at \
                     {sent_ms}: a market's bars come in the order they opened, each once",
                    named(&self.market)
                ),
            ));
        }
        let candle = candle(&closed.bar);
        // Held to the grid of the newest bar the source knows of.
        let known_ms = self.sent_ms.or_else(|| self.inner.newest(&self.market));
        if let Some(why) = misshapen(&self.market, &candle, known_ms) {
            return Err(unreadable(&self.inner.client, format_args!("sent {why}")));
        }
        self.sent_ms = Some(open_ms);
        let Some(through_ms) = self.through_ms else {
            return Ok(Some(candle));
        };
        if open_ms <= through_ms {
            debug!(
                open_time_ms = open_ms,
                "the session's bar came from the server's history before: passed over"
            );
            return Ok(None);
        }
        if open_ms.saturating_sub(through_ms) > self.market.interval.step_ms() {
            info!(
                market = %named(&self.market),
                from_ms = through_ms.saturating_add(1),
                to_ms = open_ms.saturating_sub(1),
                "the session's bar does not follow the last one; the bars between them are \
                 read from the server's history"
            );
            self.filling = Some((through_ms.saturating_add(1), open_ms.saturating_sub(1)));
            self.held = Some(candle);
            return Ok(None);
        }
        Ok(Some(candle))
    }

    /// Takes a notice of bars the session is not sent: they are read from
    /// the server's history, with whatever opens between the last bar
    /// behind the stream and the first the notice names.
    fn noticed(&mut self, notice: &GapNotice) -> Result<(), ExchangeError> {
        let of = [
            &notice.exchange,
            &notice.category,
            &notice.symbol,
            &notice.interval,
        ];
        self.of_market("gap notice", of)?;
        // From the stream's own place, where it has one: a notice that
        // starts later leaves the bars before it unnamed, and they are
        // read all the same.
        let from_ms = self
            .through_ms
            .map_or(notice.first_open_ms, |ms| ms.saturating_add(1));
        info!(
            market = %named(&self.market),
            first_open_ms = notice.first_open_ms,
            last_open_ms = notice.last_open_ms,
            reason = ?notice.reason,
            "the server does not send bars on its stream; they are read from its history"
        );
        if from_ms <= notice.last_open_ms {
            self.filling = Some((from_ms, notice.last_open_ms));
        }
        Ok(())
    }

    /// Reads the next page of the range being filled, the bars that open
    /// from `from_ms` to `to_ms`, and listens to the session meanwhile.
    async fn fill(
        &mut self,
        from_ms: TimestampMs,
        to_ms: TimestampMs,
    ) -> Result<(), ExchangeError> {
        let page = {
            let (inner, market) = (Arc::clone(&self.inner), self.market.clone());
            let limit = usize::from(MOST_BARS);
            let read = async move { inner.first_bars(&market, from_ms, to_ms, limit).await };
            tokio::pin!(read);
            loop {
                let listening = !self.closed && self.waiting.len() < MOST_WAITING;
                tokio::select! {
                    biased;
                    page = &mut read => break page?,
                    event = self.session.next(), if listening => {
                        let event = event.map_err(exchange_error)?;
                        self.closed = matches!(event, BarEvent::Closed { .. });
                        self.waiting.push_back(event);
                    }
                }
            }
        };
        let last_ms = page.last().map(|candle| candle.open_time_ms);
        self.filled.extend(page);
        match last_ms {
            // An answer short of the range's end may have left bars behind
            // it: an empty one says that none are left.
            Some(last_ms) if last_ms < to_ms => {
                self.filling = Some((last_ms.saturating_add(1), to_ms));
            }
            _ => {
                self.filling = None;
                self.through_ms = Some(self.through_ms.map_or(to_ms, |ms| ms.max(to_ms)));
            }
        }
        Ok(())
    }

    /// Hands `candle` on: the stream and the source are then past it.
    fn hand_on(&mut self, candle: Candle) -> Candle {
        let open_ms = candle.open_time_ms;
        self.through_ms = Some(self.through_ms.map_or(open_ms, |ms| ms.max(open_ms)));
        self.inner.handed_on(&self.market, open_ms);
        candle
    }

    /// What the server's close of the session comes to for the stream's
    /// caller.
    fn ended(&self, code: CloseCode, reason: &str) -> Result<Option<Candle>, ExchangeError> {
        let url = self.inner.client.url();
        let said = if reason.is_empty() {
            String::new()
        } else {
            format!(": {reason}")
        };
        match code {
            CloseCode::SlowConsumer => {
                info!(
                    market = %named(&self.market),
                    "the server closed a session that fell behind its bars; the next one takes \
                     the market up"
                );
                Ok(None)
            }
            CloseCode::GoingAway => Err(ExchangeError::api(
                ExchangeErrorKind::Unavailable,
                None,
                format!("the server at {url} is stopping, and closed its stream{said}"),
            )),
            CloseCode::Internal => Err(ExchangeError::api(
                ExchangeErrorKind::OutcomeUnknown,
                None,
                format!("the server at {url} failed, and closed its stream{said}"),
            )),
            CloseCode::IdleTimeout => Err(ExchangeError::transport(ClientError::Unreachable {
                url: url.to_string(),
                cause: format!(
                    "it heard nothing on its stream for as long as a session may be silent, \
                     and closed it{said}"
                ),
            })),
            CloseCode::InvalidRequest
            | CloseCode::UnsupportedVersion
            | CloseCode::Unauthorized
            | CloseCode::Forbidden => Err(unreadable(
                &self.inner.client,
                format_args!("closed a session it had welcomed as one it never opened{said}"),
            )),
            CloseCode::Unrecognized => Err(ExchangeError::api(
                ExchangeErrorKind::Unavailable,
                None,
                format!(
                    "the server at {url} closed its stream for a reason this build does not \
                     know{said}"
                ),
            )),
        }
    }
}
