//! What an exchange pushes as it happens, each over a connection that does
//! not last: a market's candles as each one closes ([`KlineStream`]), and an
//! account's orders and balances as each one moves ([`UserDataStream`]). A
//! caller that follows either asks the exchange for what happened while no
//! connection was open: data sync fills candles from the pages
//! ([`super::KlinePages`]), and a live run looks up its orders, its trades
//! and its balances.

use std::fmt;

use async_trait::async_trait;

use super::ExchangeError;
use crate::model::{Candle, UserDataEvent};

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

/// The orders and balances of one account that move while one connection to
/// its exchange is open and subscribed to them, as the exchange pushes them
/// ([`super::AccountConnector::stream_user_data`]).
///
/// Events come in the order the exchange sent them, each the account's own:
/// a report of any of its orders, on every market and whoever sent it, and
/// the balances a change touched. Nothing before the subscription ever
/// comes, and nothing says what was missed: a caller subscribes first and
/// then asks the exchange for how things stand, so that whatever moves
/// meanwhile comes on the stream.
///
/// A connection ends, by the exchange or by the connector before the
/// exchange would, and a subscription may end on a connection still open.
/// The stream then answers [`UserDataUpdate::Ended`], for its caller to
/// subscribe again. One that fails, a connection that broke off or fell
/// silent, an event that could not be read, or credentials the exchange
/// stopped taking, answers an error. Either way the stream is over: nothing
/// is asked of it again.
#[async_trait]
pub trait UserDataStream: Send {
    /// What the exchange calls this subscription, in its own terms.
    fn subscription(&self) -> &str;

    /// The next update, or the error the stream failed with. Dropped before
    /// it answers, it loses none.
    async fn next_update(&mut self) -> Result<UserDataUpdate, ExchangeError>;
}

/// What came next on a [`UserDataStream`].
#[derive(Clone, Debug, PartialEq)]
pub enum UserDataUpdate {
    /// Something of the account moved.
    Event(UserDataEvent),
    /// The stream ended in the ordinary way.
    Ended(StreamEnd),
}

/// Why a stream ended in the ordinary way. Its [`fmt::Display`] text is the
/// clause a log or a journal says it by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StreamEnd {
    /// The connector closed the connection, which had been open as long as
    /// the exchange keeps one.
    Lifetime,
    /// The exchange closed the connection.
    Closed,
    /// The exchange said that it is about to end the connection.
    Shutdown,
    /// The exchange ended the subscription.
    Terminated,
}

impl fmt::Display for StreamEnd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Lifetime => "the connection had been open as long as the exchange keeps one",
            Self::Closed => "the exchange closed the connection",
            Self::Shutdown => "the exchange announced that it ends the connection",
            Self::Terminated => "the exchange ended the subscription",
        })
    }
}
