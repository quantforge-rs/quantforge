//! Candles pushed by the exchange as each one closes, over a connection
//! that does not last: [`KlineStream`]. A caller that follows a market
//! with one fills from the exchange's pages ([`super::KlinePages`]) what
//! closed while no connection was open, as data sync does.

use async_trait::async_trait;

use super::ExchangeError;
use crate::model::Candle;

/// The candles of one market that close while one connection to its
/// exchange is open, as the exchange pushes them
/// ([`super::MarketDataConnector::stream_klines`]).
///
/// A candle comes once it has closed, never while it is still forming, and
/// as the exchange's pages then return it: its open time on the interval's
/// grid, `close_time_ms` its last millisecond, and every decimal the
/// exchange's own text, read exactly. Candles come oldest first, but not
/// necessarily one for every bar: one that closed while the connection was
/// opening, or that the exchange did not push, never comes, and a candle
/// may come again after one that came before it. A caller holds each to
/// what it has already, and fills a gap from the pages.
///
/// A connection ends. The exchange ends it, at the end of the life it gives
/// one or as it shuts down, and the connector ends it before the exchange
/// would, where it knows when that is. The stream then answers `Ok(None)`,
/// for its caller to open another at once. A connection that fails, or on
/// which nothing has come for longer than the exchange keeps one quiet,
/// answers an error: its caller waits before opening another.
#[async_trait]
pub trait KlineStream: Send {
    /// The next candle that closed, `Ok(None)` once the connection has
    /// ended in the ordinary way, or the error it failed with.
    async fn next_closed(&mut self) -> Result<Option<Candle>, ExchangeError>;
}
