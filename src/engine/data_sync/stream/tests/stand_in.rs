//! The stand-in exchange the stream tests sync from: one market whose
//! candles close as the paused clock passes them, served a page at a time
//! and pushed on connections that follow a plan.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use rust_decimal::Decimal;
use tokio::time::{Instant, sleep_until};

use super::EXCHANGE;
use crate::ports::{MarketDataCapabilities, StreamCapabilities};
use crate::{
    Candle, ExchangeCapabilities, ExchangeConnector, ExchangeError, ExchangeErrorKind, ExchangeId,
    Interval, KlineRequest, KlineStream, MarketDataConnector, Symbol, SymbolRules, TimestampMs,
    now_utc_ms,
};

/// How long after its close the stand-in pushes a candle.
pub(super) const PUSHED_AFTER: Duration = Duration::from_millis(500);

/// What one connection does once it is asked for.
#[derive(Clone, Debug)]
pub(super) enum Plan {
    /// It is refused.
    Refused(ExchangeErrorKind),
    /// It brings the candles that close while it is open, but not those
    /// that open at `skipped`, until `until` after the stand-in started.
    Open {
        until: Option<Duration>,
        then: Then,
        skipped: Vec<i64>,
    },
    /// It takes this long to open, and then stays open.
    Slow(Duration),
}

/// How a connection that was open comes to its end.
#[derive(Clone, Copy, Debug)]
pub(super) enum Then {
    Ends,
    Fails(ExchangeErrorKind),
}

pub(super) fn open_until(until: Duration, then: Then) -> Plan {
    Plan::Open {
        until: Some(until),
        then,
        skipped: Vec::new(),
    }
}

/// A request to the stand-in, when it came after its start, and whether it
/// was answered.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Asked {
    Page(Duration, bool),
    Stream(Duration, bool),
}

/// An exchange of one market whose candles close as the paused clock
/// passes them, every one of them in the real clock's past, which the
/// pages' settling is held to.
#[derive(Debug)]
pub(super) struct Inner {
    step_ms: i64,
    started: Instant,
    /// The open time of the candle forming as the stand-in starts.
    origin_ms: i64,
    /// The open time of its first candle.
    first_ms: i64,
    pub(super) streams: bool,
    plans: Mutex<VecDeque<Plan>>,
    /// While the network is down, from and until these after the start.
    pub(super) outage: Option<(Duration, Duration)>,
    asked: Mutex<Vec<Asked>>,
}

#[derive(Clone)]
pub(super) struct StandIn(Arc<Inner>);

/// The candle that opens at `open_ms`, its numbers its own.
pub(super) fn bar(step_ms: i64, open_ms: i64) -> Candle {
    let index = open_ms / step_ms;
    let base = index % 100_000 + 100;
    Candle {
        open_time_ms: open_ms,
        close_time_ms: open_ms + step_ms - 1,
        open: Decimal::new(base, 2),
        high: Decimal::new(base + 7, 2),
        low: Decimal::new(base - 3, 2),
        close: Decimal::new(base + 1, 2),
        volume: Decimal::new(index % 1_000 * 1_000 + 12_345, 8),
        trades: Some(u64::try_from(index % 5_000).expect("a count")),
    }
}

pub(super) fn failure(kind: ExchangeErrorKind) -> ExchangeError {
    match kind {
        ExchangeErrorKind::Transport => {
            ExchangeError::transport(std::io::Error::other("the network is down"))
        }
        ExchangeErrorKind::InvalidResponse => ExchangeError::InvalidResponse {
            message: "a garbled frame".to_string(),
        },
        kind => ExchangeError::api(kind, None, "scripted"),
    }
}

impl StandIn {
    /// A stand-in with `history` candles before the one forming as it
    /// starts, which is aligned to its interval of `step_ms` and lies four
    /// days in the real clock's past, and whose connections follow the
    /// `plans` made for that candle's open time, then stay open.
    pub(super) fn new(step_ms: i64, history: i64, plans: impl FnOnce(i64) -> Vec<Plan>) -> Self {
        let origin_ms = (now_utc_ms() - 4 * 86_400_000).div_euclid(step_ms) * step_ms;
        Self(Arc::new(Inner {
            step_ms,
            started: Instant::now(),
            origin_ms,
            first_ms: origin_ms - history * step_ms,
            streams: true,
            plans: Mutex::new(plans(origin_ms).into()),
            outage: None,
            asked: Mutex::default(),
        }))
    }

    pub(super) fn changed(self, change: impl FnOnce(&mut Inner)) -> Self {
        let mut inner = Arc::try_unwrap(self.0).expect("a stand-in not shared yet");
        change(&mut inner);
        Self(Arc::new(inner))
    }

    pub(super) fn origin_ms(&self) -> i64 {
        self.0.origin_ms
    }

    pub(super) fn asked(&self) -> Vec<Asked> {
        self.0.asked.lock().expect("the requests").clone()
    }
}

impl Inner {
    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    fn down(&self) -> bool {
        let elapsed = self.elapsed();
        self.outage
            .is_some_and(|(from, until)| from <= elapsed && elapsed < until)
    }

    /// The open time of the candle forming now.
    fn forming_ms(&self) -> i64 {
        let elapsed_ms = i64::try_from(self.elapsed().as_millis()).expect("a time");
        self.origin_ms + elapsed_ms.div_euclid(self.step_ms) * self.step_ms
    }

    /// When the candle that opens at `open_ms` is pushed.
    fn pushed_at(&self, open_ms: i64) -> Instant {
        let close_ms = open_ms + self.step_ms - self.origin_ms;
        self.started
            + Duration::from_millis(u64::try_from(close_ms).expect("a time"))
            + PUSHED_AFTER
    }

    fn record(&self, asked: Asked) {
        self.asked.lock().expect("the requests").push(asked);
    }
}

impl ExchangeConnector for StandIn {
    fn exchange_id(&self) -> ExchangeId {
        EXCHANGE
    }

    fn capabilities(&self) -> ExchangeCapabilities {
        ExchangeCapabilities {
            market_data: MarketDataCapabilities {
                max_klines_per_request: 1000,
                ..MarketDataCapabilities::default()
            },
            streams: StreamCapabilities {
                klines: self.0.streams,
                user_data: false,
            },
            ..ExchangeCapabilities::default()
        }
    }

    fn is_production(&self) -> bool {
        false
    }
}

#[async_trait]
impl MarketDataConnector for StandIn {
    async fn fetch_klines(&self, request: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
        let inner = &self.0;
        let down = inner.down();
        inner.record(Asked::Page(inner.elapsed(), !down));
        if down {
            return Err(failure(ExchangeErrorKind::Transport));
        }
        let step_ms = inner.step_ms;
        let from = request.start_time_ms.expect("a start").max(inner.first_ms);
        let first = (from - inner.first_ms + step_ms - 1).div_euclid(step_ms);
        // The candles that have closed, and none still forming.
        let last_ms = request
            .end_time_ms
            .expect("an end")
            .min(inner.forming_ms() - step_ms);
        let limit = usize::from(request.limit.expect("a limit"));
        Ok((first..)
            .map(|index| inner.first_ms + index * step_ms)
            .take_while(|open_ms| *open_ms <= last_ms)
            .take(limit)
            .map(|open_ms| bar(step_ms, open_ms))
            .collect())
    }

    async fn fetch_symbol_rules(&self, _: &Symbol) -> Result<SymbolRules, ExchangeError> {
        unreachable!("data sync never fetches symbol rules")
    }

    async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
        unreachable!("data sync never reads the server time")
    }

    async fn stream_klines(
        &self,
        _: &Symbol,
        _: Interval,
    ) -> Result<Box<dyn KlineStream>, ExchangeError> {
        let inner = &self.0;
        let plan = inner.plans.lock().expect("the plans").pop_front();
        let down = inner.down();
        let opened = !down && !matches!(plan, Some(Plan::Refused(_)));
        inner.record(Asked::Stream(inner.elapsed(), opened));
        if down {
            return Err(failure(ExchangeErrorKind::Transport));
        }
        let (until, then, skipped) = match plan {
            Some(Plan::Refused(kind)) => return Err(failure(kind)),
            Some(Plan::Open {
                until,
                then,
                skipped,
            }) => (until, then, skipped),
            Some(Plan::Slow(wait)) => {
                tokio::time::sleep(wait).await;
                (None, Then::Ends, Vec::new())
            }
            None => (None, Then::Ends, Vec::new()),
        };
        // The first candle pushed from now on.
        let now = Instant::now();
        let mut next_ms = inner.forming_ms() - inner.step_ms;
        while inner.pushed_at(next_ms) <= now {
            next_ms += inner.step_ms;
        }
        Ok(Box::new(Connection {
            inner: inner.clone(),
            next_ms,
            until: until.map(|until| inner.started + until),
            then,
            skipped,
        }))
    }
}

/// One of the stand-in's connections.
struct Connection {
    inner: Arc<Inner>,
    next_ms: i64,
    until: Option<Instant>,
    then: Then,
    skipped: Vec<i64>,
}

#[async_trait]
impl KlineStream for Connection {
    async fn next_closed(&mut self) -> Result<Option<Candle>, ExchangeError> {
        loop {
            let pushed_at = self.inner.pushed_at(self.next_ms);
            let outage = self
                .inner
                .outage
                .map(|(from, _)| self.inner.started + from)
                .filter(|from| *from >= Instant::now());
            match (self.until, outage) {
                (_, Some(from)) if from <= pushed_at && self.until.is_none_or(|end| from < end) => {
                    sleep_until(from).await;
                    return Err(failure(ExchangeErrorKind::Transport));
                }
                (Some(end), _) if end <= pushed_at => {
                    sleep_until(end).await;
                    return match self.then {
                        Then::Ends => Ok(None),
                        Then::Fails(kind) => Err(failure(kind)),
                    };
                }
                _ => {}
            }
            sleep_until(pushed_at).await;
            let open_ms = self.next_ms;
            self.next_ms += self.inner.step_ms;
            if !self.skipped.contains(&open_ms) {
                return Ok(Some(bar(self.inner.step_ms, open_ms)));
            }
        }
    }
}
