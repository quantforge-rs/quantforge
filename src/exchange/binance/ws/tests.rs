//! Binance's candle stream read from a stand-in for its stream host on this
//! machine: the candles that closed and nothing else, a connection that
//! ends in the ordinary way where Binance ends it, and one that fails where
//! it breaks off or falls silent.

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{
    Callback, ErrorResponse, Request, Response,
};
use tokio_tungstenite::{WebSocketStream, accept_hdr_async};

use super::super::socket::SHOWN;
use super::*;
use crate::{ExchangeErrorKind, TimestampMs};

const OPEN_MS: TimestampMs = 1_767_225_600_000;
const MINUTE_MS: TimestampMs = 60_000;
const NAME: &str = "btcusdt@kline_1m";
/// Long enough for anything on this machine to happen.
const BOUND: Duration = Duration::from_secs(10);

fn btcusdt() -> Symbol {
    Symbol::new("BTCUSDT").expect("a symbol")
}

fn url(raw: &str) -> Url {
    Url::parse(raw).expect("a url")
}

/// A frame of the combined stream with the 1m candle that opens at
/// `open_ms`, closed or still forming.
fn kline(open_ms: TimestampMs, closed: bool) -> String {
    format!(
        r#"{{"stream":"btcusdt@kline_1m","data":{{"e":"kline","E":{event},"s":"BTCUSDT","k":{{"t":{open_ms},"T":{close_ms},"s":"BTCUSDT","i":"1m","f":100,"L":200,"o":"0.00100000","c":"0.00200000","h":"0.00250000","l":"0.00150000","v":"1000.10000000","n":100,"x":{closed},"q":"1.00000000","V":"500.00000000","Q":"0.50000000","B":"123456"}}}}}}"#,
        event = open_ms + 1_234,
        close_ms = open_ms + MINUTE_MS - 1,
    )
}

const SHUTDOWN: &str = r#"{"stream":"!serverShutdown","data":{"e":"serverShutdown","E":1770123456789,"T":1770124000000}}"#;

type Socket = WebSocketStream<TcpStream>;

/// The stand-in's answer to an upgrade: its acceptance, or `refusal`. It
/// records the path and query asked for either way.
struct Upgrade {
    asked: Arc<Mutex<Option<String>>>,
    refusal: Option<ErrorResponse>,
}

impl Callback for Upgrade {
    fn on_request(self, request: &Request, response: Response) -> Result<Response, ErrorResponse> {
        *self.asked.lock().expect("the record") = Some(request.uri().to_string());
        match self.refusal {
            Some(refusal) => Err(refusal),
            None => Ok(response),
        }
    }
}

/// A stand-in for Binance's stream host that takes one connection and
/// plays `script` on it, or refuses its upgrade with `refusal`. It answers
/// the REST endpoint whose URL it returns, and records the path and query
/// the connection asked for.
async fn stand_in<F, Fut>(
    refusal: Option<ErrorResponse>,
    script: F,
) -> (Url, Arc<Mutex<Option<String>>>, JoinHandle<()>)
where
    F: FnOnce(Socket) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
    let port = listener.local_addr().expect("an address").port();
    let asked = Arc::new(Mutex::new(None));
    let upgrade = Upgrade {
        asked: asked.clone(),
        refusal,
    };
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.expect("a connection");
        if let Ok(socket) = accept_hdr_async(tcp, upgrade).await {
            script(socket).await;
        }
    });
    (url(&format!("http://127.0.0.1:{port}/")), asked, server)
}

async fn send(socket: &mut Socket, text: String) {
    socket
        .send(Message::text(text))
        .await
        .expect("a frame sent");
}

/// The next frame the stand-in reads that is no pong, ping or text.
async fn closing_frame(socket: &mut Socket) -> Option<Message> {
    loop {
        match timeout(BOUND, socket.next()).await.expect("in time") {
            Some(Ok(Message::Text(_) | Message::Ping(_) | Message::Pong(_))) => {}
            Some(Ok(message)) => return Some(message),
            Some(Err(_)) | None => return None,
        }
    }
}

async fn next(stream: &mut BinanceKlineStream) -> Result<Option<Candle>, ExchangeError> {
    timeout(BOUND, stream.next_closed()).await.expect("in time")
}

/// An error and the errors under it, on one line.
fn chain(err: &dyn std::error::Error) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

const FAST: Limits = Limits {
    lifetime: Duration::from_secs(3_600),
    silence: Duration::from_secs(10),
};

#[test]
fn each_rest_host_streams_from_its_own_stream_host() {
    for (rest, stream) in [
        ("https://api.binance.com/", "wss://stream.binance.com:9443/"),
        (
            "https://api4.binance.com/",
            "wss://stream.binance.com:9443/",
        ),
        (
            "https://API-GCP.Binance.com./",
            "wss://stream.binance.com:9443/",
        ),
        ("https://binance.com/", "wss://stream.binance.com:9443/"),
        ("https://api.binance.us/", "wss://stream.binance.us:9443/"),
        (
            "https://testnet.binance.vision/",
            "wss://stream.testnet.binance.vision/",
        ),
        (
            "https://data-api.binance.vision/",
            "wss://data-stream.binance.vision/",
        ),
        (
            "https://demo-api.binance.com/",
            "wss://demo-stream.binance.com:9443/",
        ),
        // Any other host is a stand-in that serves both, on its own port
        // and under its own path, without the credentials in its URL.
        ("http://127.0.0.1:8080/", "ws://127.0.0.1:8080/"),
        (
            "https://user:pass@proxy.example/binance/?q=1#f",
            "wss://proxy.example/binance/",
        ),
        ("https://evil-binance.com/", "wss://evil-binance.com/"),
        (
            "https://api.binance.com.evil.example/",
            "wss://api.binance.com.evil.example/",
        ),
    ] {
        let base = stream_base(&url(rest)).expect("a stream host");
        assert_eq!(base.as_str(), stream, "for {rest}");
    }
}

#[test]
fn a_base_url_that_is_neither_http_nor_https_serves_no_stream() {
    let refused = stream_base(&url("ftp://127.0.0.1/")).expect_err("no stream host");
    assert_eq!(
        refused.to_string(),
        "invalid request: a ftp base URL serves no stream of candles: give an http or https one"
    );
}

#[test]
fn the_stream_is_the_combined_stream_of_the_market_s_klines_named_in_lowercase() {
    let symbol = btcusdt();
    for (rest, stream) in [
        (
            "https://api.binance.com/",
            "wss://stream.binance.com:9443/stream?streams=btcusdt@kline_1m",
        ),
        (
            "http://127.0.0.1:9/prefix/",
            "ws://127.0.0.1:9/prefix/stream?streams=btcusdt@kline_1m",
        ),
    ] {
        let name = stream_name(&symbol, Interval::M1);
        let joined = stream_url(&url(rest), &name).expect("a stream url");
        assert_eq!(joined.as_str(), stream, "for {rest}");
    }
    assert_eq!(stream_name(&symbol, Interval::S1), "btcusdt@kline_1s");
    assert_eq!(stream_name(&symbol, Interval::W1), "btcusdt@kline_1w");
    let unlisted = Symbol::new("币安人生USDT").expect("a symbol");
    let joined = stream_url(
        &url("https://api.binance.com/"),
        &stream_name(&unlisted, Interval::H1),
    )
    .expect("a stream url");
    assert_eq!(
        joined.as_str(),
        "wss://stream.binance.com:9443/stream?streams=%E5%B8%81%E5%AE%89%E4%BA%BA%E7%94%9Fusdt@kline_1h"
    );
}

#[test]
fn a_closed_candle_is_read_exactly_and_a_forming_one_is_passed_over() {
    let symbol = btcusdt();
    let read = read_frame(&kline(OPEN_MS, true), NAME, &symbol, Interval::M1).expect("a frame");
    let Frame::Closed(candle) = read else {
        panic!("a closed candle, not {read:?}");
    };
    assert_eq!(candle.open_time_ms, OPEN_MS);
    assert_eq!(candle.close_time_ms, OPEN_MS + MINUTE_MS - 1);
    // The text Binance sent, its scale kept.
    assert_eq!(candle.open.to_string(), "0.00100000");
    assert_eq!(candle.high.to_string(), "0.00250000");
    assert_eq!(candle.low.to_string(), "0.00150000");
    assert_eq!(candle.close.to_string(), "0.00200000");
    assert_eq!(candle.volume.to_string(), "1000.10000000");
    assert_eq!(candle.trades, Some(100));
    assert_eq!(
        read_frame(&kline(OPEN_MS, false), NAME, &symbol, Interval::M1).expect("a frame"),
        Frame::Forming
    );
}

#[test]
fn a_shutdown_and_another_stream_s_events_are_told_apart_from_candles() {
    let symbol = btcusdt();
    assert_eq!(
        read_frame(SHUTDOWN, NAME, &symbol, Interval::M1).expect("a frame"),
        Frame::Shutdown
    );
    let other_stream = kline(OPEN_MS, true).replace(
        r#""stream":"btcusdt@kline_1m""#,
        r#""stream":"ethusdt@kline_1m""#,
    );
    assert_eq!(
        read_frame(&other_stream, NAME, &symbol, Interval::M1).expect("a frame"),
        Frame::Other
    );
    let other_event = r#"{"stream":"btcusdt@kline_1m","data":{"e":"trade","E":1}}"#;
    assert_eq!(
        read_frame(other_event, NAME, &symbol, Interval::M1).expect("a frame"),
        Frame::Other
    );
}

#[test]
fn a_frame_that_cannot_be_read_or_names_another_market_is_an_invalid_response() {
    let symbol = btcusdt();
    let wrong_symbol = kline(OPEN_MS, true).replace(r#""s":"BTCUSDT""#, r#""s":"ETHUSDT""#);
    let wrong_interval = kline(OPEN_MS, true).replace(r#""i":"1m""#, r#""i":"5m""#);
    let no_price = kline(OPEN_MS, true).replace(r#""c":"0.00200000""#, r#""c":"one""#);
    for (frame, message) in [
        (
            wrong_symbol.as_str(),
            "invalid response: binance's kline stream btcusdt@kline_1m sent a candle of ETHUSDT 1m",
        ),
        (
            wrong_interval.as_str(),
            "invalid response: binance's kline stream btcusdt@kline_1m sent a candle of BTCUSDT 5m",
        ),
        (
            "not json",
            "invalid response: a frame of binance's kline stream btcusdt@kline_1m could not be \
             read: expected ident at line 1 column 2: not json",
        ),
        (
            r#"{"result":null,"id":1}"#,
            "invalid response: a frame of binance's kline stream btcusdt@kline_1m could not be \
             read: missing field `stream` at line 1 column 22: {\"result\":null,\"id\":1}",
        ),
    ] {
        let refused = read_frame(frame, NAME, &symbol, Interval::M1).expect_err("unreadable");
        assert_eq!(refused.to_string(), message);
    }
    let refused = read_frame(&no_price, NAME, &symbol, Interval::M1).expect_err("unreadable");
    assert_eq!(refused.kind(), ExchangeErrorKind::InvalidResponse);
    assert!(refused.to_string().contains("k.c"), "{refused}");
}

#[test]
fn an_unreadable_frame_is_shown_cut_short() {
    let long = "x".repeat(SHOWN + 50);
    let refused = read_frame(&long, NAME, &btcusdt(), Interval::M1).expect_err("unreadable");
    let shown = format!("{}…", "x".repeat(SHOWN));
    assert!(refused.to_string().ends_with(&shown), "{refused}");
}

#[tokio::test]
async fn only_the_candles_that_close_come_out_of_the_stream_and_its_pings_are_answered() {
    let (base, asked, server) = stand_in(None, |mut socket| async move {
        send(&mut socket, kline(OPEN_MS, false)).await;
        socket
            .send(Message::Ping(b"keep".to_vec().into()))
            .await
            .expect("a ping sent");
        send(&mut socket, kline(OPEN_MS, true)).await;
        match timeout(BOUND, socket.next()).await.expect("in time") {
            Some(Ok(Message::Pong(payload))) => assert_eq!(&payload[..], b"keep"),
            other => panic!("a pong, not {other:?}"),
        }
        send(&mut socket, kline(OPEN_MS + MINUTE_MS, false)).await;
        let other_stream = kline(OPEN_MS + 2 * MINUTE_MS, true).replace(
            r#""stream":"btcusdt@kline_1m""#,
            r#""stream":"btcusdt@kline_5m""#,
        );
        send(&mut socket, other_stream).await;
        send(&mut socket, kline(OPEN_MS + MINUTE_MS, true)).await;
        socket.close(None).await.expect("a close sent");
    })
    .await;
    let mut stream = open(&base, &btcusdt(), Interval::M1, FAST)
        .await
        .expect("a stream");
    let first = next(&mut stream).await.expect("a candle").expect("open");
    let second = next(&mut stream).await.expect("a candle").expect("open");
    assert!(next(&mut stream).await.expect("an end").is_none());
    assert_eq!(
        [first.open_time_ms, second.open_time_ms],
        [OPEN_MS, OPEN_MS + MINUTE_MS]
    );
    assert_eq!(
        asked.lock().expect("the record").as_deref(),
        Some("/stream?streams=btcusdt@kline_1m")
    );
    timeout(BOUND, server)
        .await
        .expect("in time")
        .expect("the stand-in");
}

#[tokio::test]
async fn binance_s_close_and_its_shutdown_end_the_stream_in_the_ordinary_way() {
    let (base, _, server) = stand_in(None, |mut socket| async move {
        send(&mut socket, kline(OPEN_MS, true)).await;
        socket.close(None).await.expect("a close sent");
        // The reply to the close completes it.
        assert!(matches!(
            timeout(BOUND, socket.next()).await.expect("in time"),
            Some(Ok(Message::Close(_))) | None
        ));
    })
    .await;
    let mut stream = open(&base, &btcusdt(), Interval::M1, FAST)
        .await
        .expect("a stream");
    let candle = next(&mut stream).await.expect("a candle").expect("open");
    assert_eq!(candle.open_time_ms, OPEN_MS);
    assert!(next(&mut stream).await.expect("an end").is_none());
    timeout(BOUND, server)
        .await
        .expect("in time")
        .expect("the stand-in");

    let (base, _, server) = stand_in(None, |mut socket| async move {
        send(&mut socket, SHUTDOWN.to_string()).await;
        // The stream closes the connection it was told is ending.
        assert!(matches!(
            closing_frame(&mut socket).await,
            Some(Message::Close(_))
        ));
    })
    .await;
    let mut stream = open(&base, &btcusdt(), Interval::M1, FAST)
        .await
        .expect("a stream");
    assert!(next(&mut stream).await.expect("an end").is_none());
    timeout(BOUND, server)
        .await
        .expect("in time")
        .expect("the stand-in");
}

#[tokio::test]
async fn a_connection_is_closed_before_its_lifetime_is_out_and_ends_in_the_ordinary_way() {
    let (base, _, server) = stand_in(None, |mut socket| async move {
        // Updates of a forming candle, as Binance sends every two seconds,
        // until the stream closes the connection.
        loop {
            tokio::select! {
                frame = closing_frame(&mut socket) => {
                    assert!(matches!(frame, Some(Message::Close(_))), "{frame:?}");
                    return;
                }
                () = tokio::time::sleep(Duration::from_millis(20)) => {
                    send(&mut socket, kline(OPEN_MS, false)).await;
                }
            }
        }
    })
    .await;
    let limits = Limits {
        lifetime: Duration::from_millis(300),
        silence: Duration::from_secs(5),
    };
    let opened = Instant::now();
    let mut stream = open(&base, &btcusdt(), Interval::M1, limits)
        .await
        .expect("a stream");
    assert!(next(&mut stream).await.expect("an end").is_none());
    assert!(opened.elapsed() >= limits.lifetime);
    timeout(BOUND, server)
        .await
        .expect("in time")
        .expect("the stand-in");
}

#[tokio::test]
async fn a_connection_that_falls_silent_or_breaks_off_fails() {
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    let (base, _, _server) = stand_in(None, |socket| async move {
        // Nothing is sent, and the connection is held open.
        let _ = released.await;
        drop(socket);
    })
    .await;
    let limits = Limits {
        lifetime: Duration::from_secs(3_600),
        silence: Duration::from_millis(150),
    };
    let mut stream = open(&base, &btcusdt(), Interval::M1, limits)
        .await
        .expect("a stream");
    let failed = next(&mut stream).await.expect_err("silent");
    drop(release);
    assert_eq!(failed.kind(), ExchangeErrorKind::Transport);
    assert_eq!(
        chain(&failed),
        "transport error: nothing came on binance's kline stream btcusdt@kline_1m for 150ms"
    );

    let (base, _, server) = stand_in(None, |mut socket| async move {
        send(&mut socket, kline(OPEN_MS, true)).await;
        // The connection goes without a close.
    })
    .await;
    let mut stream = open(&base, &btcusdt(), Interval::M1, FAST)
        .await
        .expect("a stream");
    let candle = next(&mut stream).await.expect("a candle").expect("open");
    assert_eq!(candle.open_time_ms, OPEN_MS);
    let failed = next(&mut stream).await.expect_err("broken off");
    assert_eq!(failed.kind(), ExchangeErrorKind::Transport);
    assert!(
        chain(&failed)
            .starts_with("transport error: binance's kline stream btcusdt@kline_1m broke off: "),
        "{}",
        chain(&failed)
    );
    timeout(BOUND, server)
        .await
        .expect("in time")
        .expect("the stand-in");
}

fn refusal(status: u16, body: &str) -> ErrorResponse {
    Response::builder()
        .status(status)
        .body(Some(body.to_string()))
        .expect("a refusal")
}

#[tokio::test]
async fn a_refused_upgrade_is_classified_as_a_refused_request_is() {
    for (status, body, kind, code, message) in [
        (
            429,
            r#"{"code":-1003,"msg":"Too many requests."}"#,
            ExchangeErrorKind::RateLimited,
            Some(-1003),
            "binance refused to open its kline stream btcusdt@kline_1m with http 429 Too Many \
             Requests: Too many requests.",
        ),
        (
            403,
            "",
            ExchangeErrorKind::RateLimited,
            Some(403),
            "binance refused to open its kline stream btcusdt@kline_1m with http 403 Forbidden",
        ),
        (
            503,
            "<html>busy</html>",
            ExchangeErrorKind::OutcomeUnknown,
            Some(503),
            "binance refused to open its kline stream btcusdt@kline_1m with http 503 Service \
             Unavailable: <html>busy</html>",
        ),
        (
            404,
            "not here",
            ExchangeErrorKind::Other,
            Some(404),
            "binance refused to open its kline stream btcusdt@kline_1m with http 404 Not Found: \
             not here",
        ),
    ] {
        let (base, _, server) = stand_in(Some(refusal(status, body)), |_| async {}).await;
        let refused = open(&base, &btcusdt(), Interval::M1, FAST)
            .await
            .expect_err("refused");
        let ExchangeError::Api {
            kind: refused_kind,
            code: refused_code,
            message: refused_message,
        } = &refused
        else {
            panic!("an api error, not {refused:?}");
        };
        assert_eq!(*refused_kind, kind, "for {status}");
        assert_eq!(*refused_code, code, "for {status}");
        assert_eq!(refused_message, message, "for {status}");
        timeout(BOUND, server)
            .await
            .expect("in time")
            .expect("the stand-in");
    }
}

#[tokio::test]
async fn a_stream_host_that_cannot_be_reached_fails_as_transport() {
    let failed = open(&url("http://127.0.0.1:9/"), &btcusdt(), Interval::M1, FAST)
        .await
        .expect_err("unreachable");
    assert_eq!(failed.kind(), ExchangeErrorKind::Transport);
    assert!(
        chain(&failed).starts_with(
            "transport error: binance's kline stream btcusdt@kline_1m could not be opened: "
        ),
        "{}",
        chain(&failed)
    );
}
