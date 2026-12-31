//! A QuantForge server's bars behind the port the engines read market data
//! through. [`RemoteMarketDataSource`] is a [`MarketDataConnector`] over a
//! [`RemoteClient`]: an engine handed one in an exchange connector's place
//! reads another instance's bars and stores them as it stores an
//! exchange's, in its own store, which stays its journal and its cache.
//! Nothing of an engine changes for it.
//!
//! - [`MarketDataConnector::fetch_klines`] reads the history routes
//!   (`history`): the range's segments, each held to the size and the hash
//!   the server listed before it is decoded, and the tip after them. It
//!   answers the first bars that open in the window, past any stretch the
//!   server holds none of, as an exchange's pages do, so an empty answer
//!   alone says that nothing is left.
//! - [`MarketDataConnector::stream_klines`] opens a session of `/stream`
//!   and follows the market on it (`stream`), from the bar after the newest
//!   one the source has handed its caller of the market, by either method.
//!   The bars a session says it does not send, and those it leaves out
//!   without a word, are read from the history routes and handed on in
//!   their place, so the stream is a market's bars in the order they
//!   opened, each once, with none left out that the server holds. A server
//!   that breaks that order, or sends what is no bar of the market's
//!   interval, fails the stream.
//!
//! So a sync that follows a market by its stream
//! ([`SyncTransport::Stream`](crate::SyncTransport::Stream)) catches up over
//! the history routes and then tails the session, and takes the market up
//! the same way after a server that went away: the connection it lost fails
//! as one that passes, which the sync waits out, each wait longer than the
//! last and cut at random, before it reads the pages and opens the next. A
//! live run polls the pages, as it polls an exchange's, and one that waits
//! its bars out
//! ([`LiveTradeEngine::waiting_out_bars`](crate::LiveTradeEngine::waiting_out_bars))
//! goes on through a poll the server did not answer: its next poll reads
//! what closed meanwhile.
//!
//! A QuantForge server serves bars and nothing else of an exchange: no
//! trading rules, no clock of the exchange's and no order book. A source by
//! itself refuses those methods, and [`ExchangeCapabilities`] says so
//! beforehand, which is all a sync needs. A live run reads its market's
//! rules before anything else, so its source is paired with the exchange's
//! own market data ([`RemoteMarketDataSource::beside`]): the bars are then
//! the server's, and the rest is the exchange's, asked of it directly.
//!
//! No order ever goes to a QuantForge server, and its protocol does not say
//! which of an exchange's systems its bars came from. So a source by itself
//! is never a production endpoint ([`ExchangeConnector::is_production`]),
//! and a paired one is one where the exchange it is paired with is.

mod history;
mod stream;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;

use self::history::{MOST_BARS, MOST_MS, Segments};
use super::client::{ClientError, RemoteClient};
use crate::model::{
    Candle, ExchangeId, Interval, KlineRequest, MarketId, Symbol, SymbolRules, TimestampMs,
    TopOfBook,
};
use crate::ports::{
    ExchangeCapabilities, ExchangeConnector, ExchangeError, ExchangeErrorKind, KlineStream,
    MarketDataCapabilities, MarketDataConnector, StreamCapabilities,
};
use crate::protocol::ErrorCode;
use crate::protocol::stream::Bar;

/// One product line's markets as a QuantForge server stores them and sends
/// them, for an engine to read in an exchange connector's place. Cloned, it
/// is the same source: its clones share what it keeps.
#[derive(Clone)]
pub struct RemoteMarketDataSource {
    inner: Arc<Inner>,
    /// The exchange's own market data, asked for what a server does not
    /// serve, where the source is paired with it.
    venue: Option<Arc<dyn MarketDataConnector>>,
}

/// What a source and the streams it opened share.
struct Inner {
    client: RemoteClient,
    exchange: ExchangeId,
    /// The open time of the newest bar handed on of each market, from the
    /// pages or from a stream: a stream resumes after it.
    newest: Mutex<HashMap<MarketId, TimestampMs>>,
    /// The segments read last, decoded.
    segments: Mutex<Segments>,
}

impl RemoteMarketDataSource {
    /// The markets of `exchange`, a venue's product line, as the server
    /// `client` is connected to stores them.
    pub fn new(client: RemoteClient, exchange: ExchangeId) -> Self {
        Self {
            inner: Arc::new(Inner {
                client,
                exchange,
                newest: Mutex::default(),
                segments: Mutex::default(),
            }),
            venue: None,
        }
    }

    /// The same source, with what a server does not serve read from
    /// `venue`, the exchange's own market data: a symbol's trading rules,
    /// the exchange's clock, and its best bid and ask. The bars stay the
    /// server's. A connector of another product line than the source's is
    /// refused: one line's rules are never read for another's markets.
    pub fn beside(mut self, venue: Arc<dyn MarketDataConnector>) -> Result<Self, ExchangeError> {
        if venue.exchange_id() != self.inner.exchange {
            return Err(ExchangeError::InvalidRequest {
                message: format!(
                    "a server's {} markets cannot be read beside {}: a source and the exchange \
                     it is paired with are of one product line",
                    self.inner.exchange,
                    venue.exchange_id()
                ),
            });
        }
        self.venue = Some(venue);
        Ok(self)
    }

    /// The connection to the server.
    pub fn client(&self) -> &RemoteClient {
        &self.inner.client
    }

    /// Why the source alone does not answer for `what`.
    fn unserved(&self, what: fmt::Arguments<'_>) -> ExchangeError {
        ExchangeError::InvalidRequest {
            message: format!(
                "a QuantForge server serves bars alone, so {what} not read: pair the source \
                 with {}'s own market data",
                self.inner.exchange
            ),
        }
    }
}

impl fmt::Debug for RemoteMarketDataSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteMarketDataSource")
            .field("exchange", &self.inner.exchange)
            .field("client", &self.inner.client)
            .field("paired", &self.venue.is_some())
            .finish_non_exhaustive()
    }
}

impl Inner {
    fn market(&self, symbol: &Symbol, interval: Interval) -> MarketId {
        MarketId::new(self.exchange, symbol.clone(), interval)
    }

    /// The open time of the newest bar handed on of `market`.
    fn newest(&self, market: &MarketId) -> Option<TimestampMs> {
        let newest = self.newest.lock().unwrap_or_else(PoisonError::into_inner);
        newest.get(market).copied()
    }

    /// Keeps that the bar of `market` that opens at `open_time_ms` was
    /// handed on, where none that opens later was.
    fn handed_on(&self, market: &MarketId, open_time_ms: TimestampMs) {
        let mut newest = self.newest.lock().unwrap_or_else(PoisonError::into_inner);
        match newest.get_mut(market) {
            Some(newest) => *newest = (*newest).max(open_time_ms),
            None => {
                newest.insert(market.clone(), open_time_ms);
            }
        }
    }
}

impl ExchangeConnector for RemoteMarketDataSource {
    fn exchange_id(&self) -> ExchangeId {
        self.inner.exchange
    }

    /// Candles, 10,000 a request, and their stream; and, of the rules, the
    /// clock and the best bid and ask, what the exchange the source is
    /// paired with serves.
    fn capabilities(&self) -> ExchangeCapabilities {
        let venue = self
            .venue
            .as_ref()
            .map(|venue| venue.capabilities().market_data)
            .unwrap_or_default();
        ExchangeCapabilities {
            market_data: MarketDataCapabilities {
                max_klines_per_request: MOST_BARS,
                symbol_rules: venue.symbol_rules,
                server_time: venue.server_time,
                top_of_book: venue.top_of_book,
                // A server sends and serves a bar only once it is final.
                klines_settle_ms: 0,
            },
            streams: StreamCapabilities {
                klines: true,
                ..StreamCapabilities::default()
            },
            ..ExchangeCapabilities::default()
        }
    }

    /// Whether the exchange the source is paired with is its production
    /// system. A source by itself never is: no order goes to a QuantForge
    /// server.
    fn is_production(&self) -> bool {
        self.venue
            .as_ref()
            .is_some_and(|venue| venue.is_production())
    }
}

#[async_trait]
impl MarketDataConnector for RemoteMarketDataSource {
    /// The first bars the server stores that open in the request's window,
    /// oldest first: `limit` at most, 10,000 at most, and as many where the
    /// request names no limit. An empty answer says that the server stores
    /// none in the window. A request without a start is answered with the
    /// bars that open in the newest `limit` intervals up to its end, or up
    /// to the server's newest bar where that opens earlier: none of them is
    /// read for further back, so it holds fewer bars, or none, where the
    /// server holds none of some of those intervals.
    async fn fetch_klines(&self, request: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
        let inner = &self.inner;
        let market = inner.market(&request.symbol, request.interval);
        let limit = usize::from(
            request
                .limit
                .map_or(MOST_BARS, |limit| limit.min(MOST_BARS)),
        );
        let end_ms = request.end_time_ms.unwrap_or(MOST_MS);
        let bars = match request.start_time_ms {
            Some(start_ms) => inner.first_bars(&market, start_ms, end_ms, limit).await?,
            None => inner.newest_bars(&market, end_ms, limit).await?,
        };
        if let Some(last) = bars.last() {
            inner.handed_on(&market, last.open_time_ms);
        }
        Ok(bars)
    }

    async fn fetch_symbol_rules(&self, symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
        match &self.venue {
            Some(venue) => venue.fetch_symbol_rules(symbol).await,
            None => Err(self.unserved(format_args!("{symbol}'s trading rules were"))),
        }
    }

    async fn refresh_symbol_rules(&self, symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
        match &self.venue {
            Some(venue) => venue.refresh_symbol_rules(symbol).await,
            None => Err(self.unserved(format_args!("{symbol}'s trading rules were"))),
        }
    }

    async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
        match &self.venue {
            Some(venue) => venue.server_time().await,
            None => Err(self.unserved(format_args!("the exchange's clock was"))),
        }
    }

    async fn top_of_book(&self, symbol: &Symbol) -> Result<TopOfBook, ExchangeError> {
        match &self.venue {
            Some(venue) => venue.top_of_book(symbol).await,
            None => Err(self.unserved(format_args!("{symbol}'s best bid and ask were"))),
        }
    }

    /// A session of the server's `/stream` that follows `symbol`'s
    /// `interval` bars from the one after the newest this source has handed
    /// on of the market, or from the next to close where it has handed on
    /// none.
    async fn stream_klines(
        &self,
        symbol: &Symbol,
        interval: Interval,
    ) -> Result<Box<dyn KlineStream>, ExchangeError> {
        let market = self.inner.market(symbol, interval);
        let bars = stream::open(Arc::clone(&self.inner), market).await?;
        Ok(Box::new(bars))
    }
}

/// A market as people read it, and as the protocol names it: venue,
/// category, symbol and interval.
fn named(market: &MarketId) -> String {
    format!(
        "{} {} {} {}",
        market.exchange.venue().as_str(),
        market.category().as_str(),
        market.symbol.as_str(),
        market.interval.as_str()
    )
}

/// A client's failure as the engines read it: a server that could not be
/// reached passes, a refusal is its code's kind, and an answer no
/// QuantForge server gives is one that cannot be read.
fn exchange_error(error: ClientError) -> ExchangeError {
    match error {
        ClientError::Unreachable { .. } => ExchangeError::transport(error),
        ClientError::Refused { body, .. } | ClientError::RefusedSession { body } => {
            refused(body.code, body.message)
        }
        ClientError::InvalidUrl { .. }
        | ClientError::InvalidToken
        | ClientError::CleartextToken { .. } => ExchangeError::InvalidRequest {
            message: error.to_string(),
        },
        other => ExchangeError::InvalidResponse {
            message: other.to_string(),
        },
    }
}

/// A server's refusal, in the kinds every exchange's failures share, its
/// message word for word. A token the server does not know, or one that may
/// not read the market, is unauthorized, a market the server stores no bars
/// of is an unknown symbol, and a server that failed has an outcome no one
/// knows, which a read asks again.
fn refused(code: ErrorCode, message: String) -> ExchangeError {
    let kind = match code {
        ErrorCode::Unauthorized | ErrorCode::Forbidden => ExchangeErrorKind::Unauthorized,
        ErrorCode::NotFound => ExchangeErrorKind::UnknownSymbol,
        ErrorCode::RateLimited => ExchangeErrorKind::RateLimited,
        ErrorCode::Unavailable => ExchangeErrorKind::Unavailable,
        ErrorCode::Internal => ExchangeErrorKind::OutcomeUnknown,
        ErrorCode::InvalidRequest
        | ErrorCode::MethodNotAllowed
        | ErrorCode::Conflict
        | ErrorCode::UnsupportedVersion
        | ErrorCode::LimitExceeded => ExchangeErrorKind::InvalidRequest,
        ErrorCode::Unrecognized => ExchangeErrorKind::Other,
    };
    ExchangeError::api(kind, None, message)
}

/// A frame's or a tip's bar as the candle a store holds of it, every
/// decimal with the scale it was sent with.
fn candle(bar: &Bar) -> Candle {
    Candle {
        open_time_ms: bar.open_time_ms,
        close_time_ms: bar.close_time_ms,
        open: bar.open.get(),
        high: bar.high.get(),
        low: bar.low.get(),
        close: bar.close.get(),
        volume: bar.volume.get(),
        trades: bar.trades,
    }
}

/// Why `candle` is no bar of `market`'s interval, where it is none: its
/// last millisecond is not its open time plus the interval, less one, or
/// it opens off the grid of `known_ms`, the open time of another bar of the
/// market. An interval's grid is known only by a bar on it: a week's bars
/// open on Mondays, not on multiples of a week.
fn misshapen(market: &MarketId, candle: &Candle, known_ms: Option<TimestampMs>) -> Option<String> {
    let step_ms = market.interval.step_ms();
    let open_ms = candle.open_time_ms;
    if open_ms.checked_add(step_ms - 1) != Some(candle.close_time_ms) {
        return Some(format!(
            "the bar of {} that opens at {open_ms} with {} as its last millisecond, which is not \
             its open time plus its interval, less one",
            named(market),
            candle.close_time_ms
        ));
    }
    let known_ms = known_ms?;
    let on_its_grid = open_ms
        .checked_sub(known_ms)
        .is_some_and(|apart_ms| apart_ms.rem_euclid(step_ms) == 0);
    (!on_its_grid).then(|| {
        format!(
            "the bar of {} that opens at {open_ms}, off the grid of the one that opens at \
             {known_ms}",
            named(market)
        )
    })
}

/// An answer of the server at `client` that no QuantForge server gives.
fn unreadable(client: &RemoteClient, what: impl fmt::Display) -> ExchangeError {
    ExchangeError::InvalidResponse {
        message: format!("the server at {} {what}", client.url()),
    }
}
