//! A line's candle stream: one contract's `<symbol>@kline_<interval>` over a
//! combined-stream connection, read for the candles that close
//! ([`KlineStream`]), as Spot's is ([`super::super::ws`]).
//!
//! - **The route.** USDⓈ-M serves its kline streams on its `market` route
//!   alone, and a subscription on another opens and stays silent; COIN-M's
//!   documentation names no route. Both are the line's `market_stream`
//!   endpoint, to which `stream?streams=<name>` is joined.
//! - **The frame** is Spot's: `{"stream":…,"data":{"e":"kline",…,"k":{…}}}`,
//!   the candle as it forms with `"x": false` and once more as it closes
//!   with `"x": true`. Only those are handed on. A candle's `v` is the
//!   line's own volume, base asset on USDⓈ-M and contracts on COIN-M, as on
//!   the klines page.
//! - **Which line an event is of.** Since 2026-06-30 either stream host
//!   brings both lines' kline streams, and a kline event says only its
//!   symbol: the `st` that marks a trade, a quote or a mark price as USDⓈ-M's
//!   (`1`) or COIN-M's (`2`) is not on it. So a stream is opened only for a
//!   symbol the line's own listing holds
//!   ([`crate::exchange::FuturesMarketData`]), each event is held to the
//!   symbol and the interval asked for, and one that does carry an `st` is
//!   held to the line's.
//! - **A closed candle is held to what a page's row is:** a whole bar of
//!   the interval, which has closed by the line's clock, a minute allowed
//!   for one that runs behind Binance's. A sync stores a candle on the
//!   stream's word and fills the pages up to it, so one from an hour ahead
//!   would close candles that are still forming: it is an answer that
//!   cannot be read.
//! - **Other bars are other events:** a mark price's, an index's and a
//!   continuous contract's candles come under other stream names and event
//!   types, and none is read as a candle of trades.
//! - **A name that Binance has no stream for opens and stays silent**, as a
//!   wrong route does: nothing refuses it.
//!
//! A connection ends in the ordinary way, `Ok(None)`, where Binance closes
//! it and where it has been open its lifetime, 24 hours less the margin
//! Spot's keeps. Binance pings a futures connection every three minutes, so
//! one on which nothing has come for three of them fails.

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::Value;
use tracing::debug;
use url::Url;

use super::super::socket::{LIFETIME, Limits, Read, Socket, shown};
use super::super::ws::{self, Frame};
use super::client::BinanceFuturesClient;
use super::products::Line;
use crate::ports::{Clock, KlineStream};
use crate::{Candle, ExchangeError, Interval, Symbol, TimestampMs};
use std::sync::Arc;

/// How long a futures connection lasts, and how long it may stay quiet:
/// three of the pings Binance sends one every three minutes, under the ten
/// minutes after which it drops a connection that answers none.
pub(super) const LIMITS: Limits = Limits {
    lifetime: LIFETIME,
    silence: Duration::from_secs(9 * 60),
};

/// How far ahead of the line's clock a closed candle's close may lie: a
/// minute, for a clock that runs behind Binance's.
pub(super) const AHEAD_MS: TimestampMs = 60_000;

/// Where the combined stream that carries the stream `name` alone is served
/// on the route at `market_stream`.
pub(super) fn stream_url(market_stream: &Url, name: &str) -> Result<Url, ExchangeError> {
    let mut url = market_stream
        .join("stream")
        .map_err(|err| ExchangeError::InvalidRequest {
            message: format!("the stream's path could not be joined to {market_stream}: {err}"),
        })?;
    url.set_query(Some(&format!("streams={name}")));
    Ok(url)
}

impl BinanceFuturesClient {
    /// One connection to `symbol`'s `interval` kline stream, opened now on
    /// this line's market route, which ends and fails within `limits`.
    pub(super) async fn kline_stream(
        &self,
        symbol: &Symbol,
        interval: Interval,
        limits: Limits,
    ) -> Result<LineKlineStream, ExchangeError> {
        if interval == Interval::S1 {
            return Err(ExchangeError::InvalidRequest {
                message: format!(
                    "binance's {} push no 1s candles: follow 1m or longer",
                    self.line.product.name
                ),
            });
        }
        let name = ws::stream_name(symbol, interval);
        let url = stream_url(&self.endpoints.market_stream, &name)?;
        debug!(url = %url, "opening binance's futures kline stream");
        let what = format!("{} kline stream {name}", self.line.product.name);
        let socket = Socket::open(&url, what.clone(), limits)
            .await
            .map_err(|unopened| unopened.into_error(&what))?;
        Ok(LineKlineStream {
            socket,
            name,
            symbol: symbol.clone(),
            interval,
            line: self.line,
            clock: self.clock(),
        })
    }
}

/// An open connection to one contract's kline stream.
pub(super) struct LineKlineStream {
    socket: Socket,
    name: String,
    symbol: Symbol,
    interval: Interval,
    line: &'static Line,
    clock: Arc<dyn Clock>,
}

impl fmt::Debug for LineKlineStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LineKlineStream")
            .field("line", &self.line.exchange)
            .field("stream", &self.name)
            .field("socket", &self.socket)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl KlineStream for LineKlineStream {
    async fn next_closed(&mut self) -> Result<Option<Candle>, ExchangeError> {
        loop {
            let text = match self.socket.next().await? {
                Read::Text(text) => text,
                Read::Lifetime | Read::Closed => return Ok(None),
            };
            let market = (&self.symbol, self.interval, self.line);
            let frame = read_frame(text.as_str(), &self.name, market, self.clock.now_ms())?;
            match frame {
                Frame::Closed(candle) => return Ok(Some(candle)),
                Frame::Shutdown => {
                    debug!(
                        stream = %self.name,
                        "binance announced its futures kline stream's shutdown"
                    );
                    self.socket.close().await;
                    return Ok(None);
                }
                Frame::Forming | Frame::Other => {}
            }
        }
    }
}

/// What an event says of the product line it is of, where it says it.
#[derive(Debug, Deserialize)]
struct Marked {
    data: Mark,
}

#[derive(Debug, Deserialize)]
struct Mark {
    st: Option<Value>,
}

/// Reads one frame of the combined stream that carries `name`, the stream
/// of a symbol's candles of an interval on a line, at `now_ms` by the
/// line's clock: as Spot's is read, and a candle that says it is of the
/// other line, or a closed one that is no whole bar or has yet to close, is
/// refused.
pub(super) fn read_frame(
    text: &str,
    name: &str,
    (symbol, interval, line): (&Symbol, Interval, &Line),
    now_ms: TimestampMs,
) -> Result<Frame, ExchangeError> {
    let frame = ws::read_frame(text, name, symbol, interval)?;
    if !matches!(frame, Frame::Closed(_) | Frame::Forming) {
        return Ok(frame);
    }
    if let Frame::Closed(candle) = &frame {
        let (open_ms, close_ms) = (candle.open_time_ms, candle.close_time_ms);
        if open_ms.checked_add(interval.step_ms() - 1) != Some(close_ms) {
            return Err(ExchangeError::InvalidResponse {
                message: format!(
                    "binance's kline stream {name} closed a candle that opens at {open_ms} and                      closes at {close_ms}, which is no whole {interval} bar"
                ),
            });
        }
        if close_ms > now_ms.saturating_add(AHEAD_MS) {
            return Err(ExchangeError::InvalidResponse {
                message: format!(
                    "binance's kline stream {name} closed a candle that closes at {close_ms},                      which has yet to come by this machine's clock"
                ),
            });
        }
    }
    let marked: Marked =
        serde_json::from_str(text).map_err(|err| ExchangeError::InvalidResponse {
            message: format!(
                "a frame of binance's kline stream {name} could not be read: {err}: {}",
                shown(text)
            ),
        })?;
    match marked.data.st {
        Some(st) if st != line.symbol_type => Err(ExchangeError::InvalidResponse {
            message: format!(
                "binance's kline stream {name} sent a candle it marks as of symbol type {st}, \
                 and its {} are type {}",
                line.product.name, line.symbol_type
            ),
        }),
        _ => Ok(frame),
    }
}

#[cfg(test)]
mod tests {
    use super::super::products::{INVERSE, LINEAR};
    use super::*;
    use crate::ExchangeErrorKind;

    const OPEN_MS: i64 = 1_798_474_620_000;
    /// A moment after the candle of these tests closed.
    const NOW_MS: i64 = OPEN_MS + 60_200;

    fn symbol(text: &str) -> Symbol {
        Symbol::new(text).expect("a symbol")
    }

    /// A frame as Binance's hosts sent one on 2026-12-28, spaces and all:
    /// `extra` is put into the event, before its candle.
    fn frame(name: &str, event: &str, symbol: &str, extra: &str, closed: bool) -> String {
        format!(
            r#"{{"stream":"{name}","data":{{"e":"{event}","E":1798474680698,"s":"{symbol}",{extra}"k":{{"t":{OPEN_MS}, "T":{close_ms}, "s":"{symbol}", "i":"1m", "f":1176581777, "L":1176581803, "o":"48396.1", "c":"48391.3", "h":"48406.8", "l":"48391.3", "v":"303", "n":27, "x":{closed}, "q":"0.62609861", "V":"257", "Q":"0.53106709", "B":"0"}}}}}}"#,
            close_ms = OPEN_MS + 59_999,
        )
    }

    #[test]
    fn each_line_streams_from_its_own_route() {
        let linear = Url::parse("wss://fstream.binance.com/market/").expect("a url");
        let inverse = Url::parse("wss://dstream.binance.com/").expect("a url");
        let played = Url::parse("ws://127.0.0.1:8080/market/").expect("a url");
        for (route, name, served) in [
            (
                &linear,
                "btcusdt@kline_1m",
                "wss://fstream.binance.com/market/stream?streams=btcusdt@kline_1m",
            ),
            (
                &inverse,
                "btcusd_perp@kline_4h",
                "wss://dstream.binance.com/stream?streams=btcusd_perp@kline_4h",
            ),
            (
                &played,
                "btcusdt@kline_1m",
                "ws://127.0.0.1:8080/market/stream?streams=btcusdt@kline_1m",
            ),
            // A symbol outside ASCII goes percent-encoded.
            (
                &linear,
                "币安人生usdt@kline_1m",
                "wss://fstream.binance.com/market/stream?streams=%E5%B8%81%E5%AE%89%E4%BA%BA%E7%94%9Fusdt@kline_1m",
            ),
        ] {
            assert_eq!(stream_url(route, name).expect("a url").as_str(), served);
        }
    }

    #[test]
    fn a_closed_candle_keeps_the_lines_own_volume_and_a_forming_one_is_not_a_candle() {
        let name = "btcusd_perp@kline_1m";
        let perpetual = symbol("BTCUSD_PERP");
        let market = (&perpetual, Interval::M1, &INVERSE);
        let read = |text: &str| read_frame(text, name, market, NOW_MS);
        let closed = read(&frame(name, "kline", "BTCUSD_PERP", "", true)).expect("a frame");
        let Frame::Closed(candle) = closed else {
            panic!("no closed candle: {closed:?}");
        };
        assert_eq!(
            (candle.open_time_ms, candle.close_time_ms),
            (OPEN_MS, OPEN_MS + 59_999)
        );
        // Contracts, `v`: never the base-asset turnover `q` beside it.
        assert_eq!(candle.volume.to_string(), "303");
        assert_eq!(candle.close.to_string(), "48391.3");
        assert_eq!(candle.trades, Some(27));
        let forming = read(&frame(name, "kline", "BTCUSD_PERP", "", false)).expect("a frame");
        assert_eq!(forming, Frame::Forming);
    }

    #[test]
    fn an_event_marked_as_the_other_lines_is_refused_and_one_marked_as_its_own_is_read() {
        let name = "btcusdt@kline_1m";
        let btcusdt = symbol("BTCUSDT");
        let read = |extra: &str, line: &Line| {
            let text = frame(name, "kline", "BTCUSDT", extra, true);
            read_frame(&text, name, (&btcusdt, Interval::M1, line), NOW_MS)
        };
        for (extra, line) in [
            ("", &LINEAR),
            (r#""st":1,"#, &LINEAR),
            (r#""st":2,"#, &INVERSE),
        ] {
            assert!(matches!(read(extra, line), Ok(Frame::Closed(_))), "{extra}");
        }
        for (extra, line) in [
            (r#""st":2,"#, &LINEAR),
            (r#""st":1,"#, &INVERSE),
            (r#""st":"1","#, &LINEAR),
        ] {
            let error = read(extra, line).expect_err("another line's");
            assert_eq!(error.kind(), ExchangeErrorKind::InvalidResponse);
            assert!(
                error.to_string().contains("marks as of symbol type"),
                "{error}"
            );
        }
    }

    #[test]
    fn a_mark_price_or_an_index_bar_and_another_contracts_candle_are_never_a_candle_of_trades() {
        let name = "btcusdt@kline_1m";
        let btcusdt = symbol("BTCUSDT");
        let market = (&btcusdt, Interval::M1, &LINEAR);
        let read = |text: &str| read_frame(text, name, market, NOW_MS);
        for event in ["markPrice_kline", "indexPrice_kline", "continuous_kline"] {
            let other = read(&frame(name, event, "BTCUSDT", "", true)).expect("a frame");
            assert_eq!(other, Frame::Other, "{event}");
        }
        // Another stream's event on a merged connection is passed over.
        let merged = frame("btcusd_perp@kline_1m", "kline", "BTCUSD_PERP", "", true);
        assert_eq!(read(&merged).expect("a frame"), Frame::Other);
        // The stream asked for, bringing another contract's candle, fails.
        let wrong = read(&frame(name, "kline", "BTCUSD_PERP", "", true)).expect_err("another");
        assert_eq!(wrong.kind(), ExchangeErrorKind::InvalidResponse);
    }

    // A sync stores a candle on the stream's word, and fills the pages up to
    // it: one that is no whole bar, or closes after now, is no such word.
    #[test]
    fn a_closed_candle_that_is_no_whole_bar_or_has_yet_to_close_is_refused() {
        let name = "btcusdt@kline_1m";
        let btcusdt = symbol("BTCUSDT");
        let market = (&btcusdt, Interval::M1, &LINEAR);
        let closed = frame(name, "kline", "BTCUSDT", "", true);
        let closes_ms = OPEN_MS + 59_999;
        // A clock a minute behind Binance's still takes it; one further
        // behind, for which the candle is an hour ahead, does not.
        for (now_ms, taken) in [
            (closes_ms, true),
            (closes_ms - AHEAD_MS, true),
            (closes_ms - AHEAD_MS - 1, false),
            (closes_ms - 3_600_000, false),
        ] {
            let read = read_frame(&closed, name, market, now_ms);
            assert_eq!(matches!(read, Ok(Frame::Closed(_))), taken, "{now_ms}");
            if let Err(error) = read {
                assert_eq!(error.kind(), ExchangeErrorKind::InvalidResponse);
                assert!(error.to_string().contains("has yet to come"), "{error}");
            }
        }
        // A forming candle closes later by its nature, and is no candle yet.
        let forming = frame(name, "kline", "BTCUSDT", "", false);
        let read = read_frame(&forming, name, market, OPEN_MS);
        assert_eq!(read.expect("a frame"), Frame::Forming);

        let short = closed.replace(&closes_ms.to_string(), &(closes_ms - 1).to_string());
        let far = closed.replace(&closes_ms.to_string(), &i64::MAX.to_string());
        for text in [short, far] {
            let error = read_frame(&text, name, market, NOW_MS).expect_err("no whole bar");
            assert_eq!(error.kind(), ExchangeErrorKind::InvalidResponse);
            assert!(error.to_string().contains("is no whole 1m bar"), "{error}");
        }
    }
}
