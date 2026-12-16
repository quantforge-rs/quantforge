//! Binance's candle stream: one market's kline stream over a combined-stream
//! connection, read for the candles that close ([`KlineStream`]).
//!
//! A connection goes to the stream host that serves the REST endpoint's
//! market data, at `/stream?streams=<symbol>@kline_<interval>`, the symbol
//! in lowercase as Binance names its streams. On it Binance pushes the
//! market's candle as it forms, every second or two, with `"x": false`, and
//! once more as it closes, with `"x": true`: only those are handed on, read
//! as the klines page is read, every decimal its text read exactly.
//!
//! A connection ends in the ordinary way, `Ok(None)`, where Binance closes
//! it, where it announces with its `serverShutdown` event that it soon
//! will, and where it has been open for [`LIFETIME`]: Binance ends every
//! connection at the 24-hour mark, so the stream ends it first. It fails
//! where nothing has come on it for [`SILENCE`]: Binance pings every 20
//! seconds and drops a connection whose pong takes a minute, and
//! tungstenite answers each ping as the next frame is read.

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout};
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use tracing::debug;
use url::Url;

use super::convert::parse_stream_candle;
use super::errors;
use super::types::{BinanceApiError, BinanceKlineEvent, BinanceStreamEvent, BinanceStreamFrame};
use crate::ports::KlineStream;
use crate::{Candle, ExchangeError, Interval, Symbol};

/// How long a connection is kept: half an hour short of the 24 hours after
/// which Binance ends one, so that the stream is opened again when its
/// reader asks for the next candle rather than wherever Binance cuts it.
pub(super) const LIFETIME: Duration = Duration::from_secs(23 * 3_600 + 30 * 60);

/// How long a connection may bring nothing before it is given up for lost:
/// three of Binance's pings.
pub(super) const SILENCE: Duration = Duration::from_secs(60);

/// How long opening a connection may take: TCP, TLS and the upgrade.
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a close frame is given to go out before the socket is dropped.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// How much of an unreadable frame, or of a refusal's body, an error shows.
const SHOWN: usize = 200;

/// Binance's REST hosts, each beside the host its market streams come from:
/// the Spot testnet's, the market-data endpoint's and the demo's by their
/// names, and the production systems' by their domains, written with a
/// leading dot, which also stand for every host under them.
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

/// Whether `host` is the REST host [`STREAM_HOSTS`] names as `rest`.
fn is_rest_host(rest: &str, host: &str) -> bool {
    match rest.strip_prefix('.') {
        Some(domain) => host == domain || host.ends_with(rest),
        None => host == rest,
    }
}

/// How long a connection lasts, and how long it may stay quiet: Binance's
/// [`Limits::BINANCE`], or a test's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Limits {
    pub(super) lifetime: Duration,
    pub(super) silence: Duration,
}

impl Limits {
    pub(super) const BINANCE: Self = Self {
        lifetime: LIFETIME,
        silence: SILENCE,
    };
}

/// Where Binance serves the market streams of the REST endpoint at
/// `base_url`: its own stream host for each of its REST hosts
/// ([`STREAM_HOSTS`]), and for any other host, such as a stand-in on this
/// machine, the same host, port and path, `ws` where the endpoint is `http`
/// and `wss` where it is `https`. A user name and a password stay behind.
pub(super) fn stream_base(base_url: &Url) -> Result<Url, ExchangeError> {
    let host = base_url
        .host_str()
        .unwrap_or_default()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if let Some((_, stream)) = STREAM_HOSTS
        .iter()
        .find(|(rest, _)| is_rest_host(rest, &host))
    {
        return Url::parse(stream).map_err(|err| ExchangeError::InvalidRequest {
            message: format!("binance's stream host {stream} is no URL: {err}"),
        });
    }
    let scheme = match base_url.scheme() {
        "http" => "ws",
        "https" => "wss",
        other => {
            return Err(ExchangeError::InvalidRequest {
                message: format!(
                    "a {other} base URL serves no stream of candles: give an http or https one"
                ),
            });
        }
    };
    let mut stream = base_url.clone();
    // Both schemes are special, so this cannot fail; nor can taking out the
    // user and password of a URL with a host.
    let _ = stream.set_scheme(scheme);
    let _ = stream.set_username("");
    let _ = stream.set_password(None);
    stream.set_query(None);
    stream.set_fragment(None);
    Ok(stream)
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
    let socket = match timeout(OPEN_TIMEOUT, tokio_tungstenite::connect_async(url.as_str())).await {
        Ok(Ok((socket, _))) => socket,
        Ok(Err(err)) => return Err(refused(&name, err)),
        Err(_) => {
            return Err(lost(format!(
                "binance's kline stream {name} did not open within {OPEN_TIMEOUT:?}"
            )));
        }
    };
    Ok(BinanceKlineStream {
        socket,
        name,
        symbol: symbol.clone(),
        interval,
        opened: Instant::now(),
        limits,
    })
}

/// An open connection to one market's kline stream.
pub(super) struct BinanceKlineStream {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    name: String,
    symbol: Symbol,
    interval: Interval,
    opened: Instant,
    limits: Limits,
}

impl BinanceKlineStream {
    /// Sends a close frame, or the reply to Binance's, if it can go within
    /// [`CLOSE_TIMEOUT`]: the connection ends either way.
    async fn close(&mut self) {
        if let Ok(Err(err)) = timeout(CLOSE_TIMEOUT, SinkExt::close(&mut self.socket)).await {
            debug!(stream = %self.name, %err, "binance's kline stream did not take its close");
        }
    }
}

impl fmt::Debug for BinanceKlineStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BinanceKlineStream")
            .field("stream", &self.name)
            .field("opened", &self.opened)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl KlineStream for BinanceKlineStream {
    async fn next_closed(&mut self) -> Result<Option<Candle>, ExchangeError> {
        loop {
            let left = self.limits.lifetime.saturating_sub(self.opened.elapsed());
            if left.is_zero() {
                debug!(
                    stream = %self.name,
                    "binance's kline stream has been open its lifetime: closing it"
                );
                self.close().await;
                return Ok(None);
            }
            let quiet = left.min(self.limits.silence);
            let message = match timeout(quiet, self.socket.next()).await {
                // Where the lifetime ends first, the next turn closes it.
                Err(_) if quiet == left => continue,
                Err(_) => {
                    return Err(lost(format!(
                        "nothing came on binance's kline stream {} for {:?}",
                        self.name, self.limits.silence
                    )));
                }
                Ok(None) => {
                    debug!(stream = %self.name, "binance's kline stream ended");
                    return Ok(None);
                }
                Ok(Some(Err(err))) => {
                    return Err(lost(format!(
                        "binance's kline stream {} broke off: {err}",
                        self.name
                    )));
                }
                Ok(Some(Ok(message))) => message,
            };
            match message {
                Message::Text(text) => {
                    match read_frame(text.as_str(), &self.name, &self.symbol, self.interval)? {
                        Frame::Closed(candle) => return Ok(Some(candle)),
                        Frame::Shutdown => {
                            debug!(
                                stream = %self.name,
                                "binance announced its kline stream's shutdown"
                            );
                            self.close().await;
                            return Ok(None);
                        }
                        Frame::Forming | Frame::Other => {}
                    }
                }
                Message::Close(frame) => {
                    debug!(stream = %self.name, ?frame, "binance closed its kline stream");
                    self.close().await;
                    return Ok(None);
                }
                // A ping is answered as the next frame is read.
                Message::Ping(_) | Message::Pong(_) | Message::Binary(_) | Message::Frame(_) => {}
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

/// The start of `text`, as an error shows it.
fn shown(text: &str) -> String {
    let mut shown: String = text.chars().take(SHOWN).collect();
    if shown.len() < text.len() {
        shown.push('…');
    }
    shown
}

/// Why a connection failed, as its error's source says.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct Lost(String);

fn lost(why: String) -> ExchangeError {
    ExchangeError::transport(Lost(why))
}

/// The error a connection to the stream `name` that could not be opened
/// fails with: an answer to the upgrade other than its acceptance is
/// Binance's refusal, classified as a refused REST request is, and
/// anything else a connection that was never made.
fn refused(name: &str, err: tungstenite::Error) -> ExchangeError {
    let tungstenite::Error::Http(response) = &err else {
        return lost(format!(
            "binance's kline stream {name} could not be opened: {err}"
        ));
    };
    let status = response.status();
    let body = response
        .body()
        .as_deref()
        .map(String::from_utf8_lossy)
        .unwrap_or_default();
    let (kind, code, said) = match serde_json::from_str::<BinanceApiError>(&body) {
        Ok(api_error) => (
            errors::classify(status, Some(api_error.code), &api_error.msg),
            Some(api_error.code),
            api_error.msg,
        ),
        Err(_) => (
            errors::classify(status, None, &body),
            Some(i64::from(status.as_u16())),
            shown(&body),
        ),
    };
    let said = if said.is_empty() {
        String::new()
    } else {
        format!(": {said}")
    };
    ExchangeError::api(
        kind,
        code,
        format!("binance refused to open its kline stream {name} with http {status}{said}"),
    )
}

#[cfg(test)]
mod tests;
