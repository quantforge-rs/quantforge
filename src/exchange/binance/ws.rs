//! Binance's candle stream: one market's kline stream over a combined-stream
//! connection, read for the candles that close ([`KlineStream`]).
//!
//! A connection ([`Socket`]) goes to the stream host that serves the REST
//! endpoint's market data, at `/stream?streams=<symbol>@kline_<interval>`,
//! the symbol in lowercase as Binance names its streams. On it Binance
//! pushes the market's candle as it forms, every second or two, with
//! `"x": false`, and once more as it closes, with `"x": true`: only those
//! are handed on, read as the klines page is read, every decimal its text
//! read exactly.
//!
//! A connection ends in the ordinary way, `Ok(None)`, where Binance closes
//! it, where it announces with its `serverShutdown` event that it soon
//! will, and where it has been open its lifetime. It fails where nothing
//! has come on it for a minute.

use std::fmt;

use async_trait::async_trait;
use serde::Deserialize;
use tracing::debug;
use url::Url;

use super::convert::parse_stream_candle;
use super::socket::{Limits, Read, Socket, served_from, shown};
use super::types::{BinanceKlineEvent, BinanceStreamEvent, BinanceStreamFrame};
use crate::ports::KlineStream;
use crate::{Candle, ExchangeError, Interval, Symbol};

/// Binance's REST hosts, each beside the host its market streams come from:
/// the Spot testnet's, the market-data endpoint's and the demo's by their
/// names, and the production systems' by their domains.
const STREAM_HOSTS: [(&str, &str); 5] = [
    (
        "testnet.binance.vision",
        "wss://stream.testnet.binance.vision/",
    ),
    (
        "data-api.binance.vision",
        "wss://data-stream.binance.vision/",
    ),
    (
        "demo-api.binance.com",
        "wss://demo-stream.binance.com:9443/",
    ),
    (".binance.com", "wss://stream.binance.com:9443/"),
    (".binance.us", "wss://stream.binance.us:9443/"),
];

/// Where Binance serves the market streams of the REST endpoint at
/// `base_url`: its own stream host for each of its REST hosts
/// ([`STREAM_HOSTS`]), and for any other host that host itself.
pub(super) fn stream_base(base_url: &Url) -> Result<Url, ExchangeError> {
    served_from(base_url, &STREAM_HOSTS, "stream of candles")
}

/// The name of `symbol`'s `interval` kline stream, `btcusdt@kline_1m`.
pub(super) fn stream_name(symbol: &Symbol, interval: Interval) -> String {
    format!(
        "{}@kline_{}",
        symbol.as_str().to_ascii_lowercase(),
        interval.as_str()
    )
}

/// Where the combined stream that carries the stream `name` alone is
/// served for the REST endpoint at `base_url`. A name outside ASCII is
/// percent-encoded, as Binance reads it since 2025-12-02.
pub(super) fn stream_url(base_url: &Url, name: &str) -> Result<Url, ExchangeError> {
    let mut url =
        stream_base(base_url)?
            .join("stream")
            .map_err(|err| ExchangeError::InvalidRequest {
                message: format!("the stream's path could not be joined to {base_url}: {err}"),
            })?;
    url.set_query(Some(&format!("streams={name}")));
    Ok(url)
}

/// One connection to `symbol`'s `interval` kline stream, opened now for the
/// REST endpoint at `base_url`, which ends and fails within `limits`.
pub(super) async fn open(
    base_url: &Url,
    symbol: &Symbol,
    interval: Interval,
    limits: Limits,
) -> Result<BinanceKlineStream, ExchangeError> {
    let name = stream_name(symbol, interval);
    let url = stream_url(base_url, &name)?;
    debug!(url = %url, "opening binance's kline stream");
    let what = format!("kline stream {name}");
    let socket = Socket::open(&url, what.clone(), limits)
        .await
        .map_err(|unopened| unopened.into_error(&what))?;
    Ok(BinanceKlineStream {
        socket,
        name,
        symbol: symbol.clone(),
        interval,
    })
}

/// An open connection to one market's kline stream.
pub(super) struct BinanceKlineStream {
    socket: Socket,
    name: String,
    symbol: Symbol,
    interval: Interval,
}

impl fmt::Debug for BinanceKlineStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BinanceKlineStream")
            .field("stream", &self.name)
            .field("socket", &self.socket)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl KlineStream for BinanceKlineStream {
    async fn next_closed(&mut self) -> Result<Option<Candle>, ExchangeError> {
        loop {
            let text = match self.socket.next().await? {
                Read::Text(text) => text,
                Read::Lifetime | Read::Closed => return Ok(None),
            };
            match read_frame(text.as_str(), &self.name, &self.symbol, self.interval)? {
                Frame::Closed(candle) => return Ok(Some(candle)),
                Frame::Shutdown => {
                    debug!(
                        stream = %self.name,
                        "binance announced its kline stream's shutdown"
                    );
                    self.socket.close().await;
                    return Ok(None);
                }
                Frame::Forming | Frame::Other => {}
            }
        }
    }
}

/// What a frame of the stream says.
#[derive(Debug, PartialEq)]
pub(super) enum Frame {
    /// A candle that closed.
    Closed(Candle),
    /// The candle still forming.
    Forming,
    /// Binance is about to end the connection.
    Shutdown,
    /// Another stream's event, or an event that is not a candle's.
    Other,
}

/// Reads one frame of the combined stream that carries `name`, the stream
/// of `symbol`'s `interval` candles.
pub(super) fn read_frame(
    text: &str,
    name: &str,
    symbol: &Symbol,
    interval: Interval,
) -> Result<Frame, ExchangeError> {
    let unreadable = |err: serde_json::Error| ExchangeError::InvalidResponse {
        message: format!(
            "a frame of binance's kline stream {name} could not be read: {err}: {}",
            shown(text)
        ),
    };
    let frame: BinanceStreamFrame = serde_json::from_str(text).map_err(unreadable)?;
    let event = BinanceStreamEvent::deserialize(&frame.data).map_err(unreadable)?;
    if event.event_type == "serverShutdown" {
        return Ok(Frame::Shutdown);
    }
    if frame.stream != name || event.event_type != "kline" {
        return Ok(Frame::Other);
    }
    let kline = BinanceKlineEvent::deserialize(&frame.data).map_err(unreadable)?;
    if kline.symbol != symbol.as_str() || kline.kline.interval != interval.as_str() {
        return Err(ExchangeError::InvalidResponse {
            message: format!(
                "binance's kline stream {name} sent a candle of {} {}",
                kline.symbol, kline.kline.interval
            ),
        });
    }
    if !kline.kline.closed {
        return Ok(Frame::Forming);
    }
    parse_stream_candle(&kline.kline).map(Frame::Closed)
}

#[cfg(test)]
mod tests;
