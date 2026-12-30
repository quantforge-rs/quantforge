//! Sessions played by hand, frame by frame: a server that breaks the order
//! of a market's bars or sends another market's, a bar that does not follow
//! the last one with no notice of what lies between, a bar the history had
//! already brought, and a ping sent while the history is read.

use std::pin::Pin;
use std::sync::Arc;

use axum::extract::Query;
use axum::extract::ws::WebSocket;
use axum::routing::get;
use axum::{Json, Router};
use tokio::sync::Notify;

use super::*;
use crate::net::client::tests::{heard, say, streaming, welcomed};
use crate::protocol::segments::{CandleRangeQuery, MarketEntry, MarketIndex};

type Played = Pin<Box<dyn Future<Output = ()> + Send>>;

/// A session that is welcomed, takes its subscribe, is sent `frames` and is
/// then held open until its client has gone.
fn playing(frames: Vec<String>) -> impl Fn(WebSocket) -> Played + Clone + Send + Sync + 'static {
    move |mut socket| {
        let frames = frames.clone();
        Box::pin(async move {
            welcomed(&mut socket).await;
            heard(&mut socket).await.expect("a subscribe");
            for frame in &frames {
                say(&mut socket, frame).await;
            }
            while heard(&mut socket).await.is_some() {}
        })
    }
}

/// The history routes of a server that holds `held` of the tests' market,
/// none of it packed: a range is its tip alone. A range is answered only
/// once `released`, where a test holds it back.
fn history_of(held: Vec<Candle>, released: Option<Arc<Notify>>) -> Router {
    let market = market();
    let listed = MarketIndex {
        markets: vec![MarketEntry {
            exchange: market.exchange.venue().as_str().to_string(),
            category: market.category().as_str().to_string(),
            symbol: market.symbol.as_str().to_string(),
            interval: market.interval.as_str().to_string(),
            first_open_ms: held.first().map_or(0, |candle| candle.open_time_ms),
            last_open_ms: held.last().map_or(0, |candle| candle.open_time_ms),
        }],
    };
    Router::new()
        .route(
            "/v1/candles",
            get(move |Query(query): Query<CandleRangeQuery>| {
                let (held, released) = (held.clone(), released.clone());
                async move {
                    if let Some(released) = released {
                        released.notified().await;
                    }
                    let asked = query.start_open_ms..=query.end_open_ms;
                    let tip: Vec<Candle> = held
                        .into_iter()
                        .filter(|candle| asked.contains(&candle.open_time_ms))
                        .collect();
                    Json(answer(&query, Vec::new(), &tip))
                }
            }),
        )
        .route("/v1/markets", get(move || async move { Json(listed) }))
}

/// The market's stream of a source at a server played by `router`, and the
/// server's URL.
async fn followed(router: Router) -> (Box<dyn KlineStream>, url::Url) {
    let (source, url) = source_at(router).await;
    let market = market();
    let stream = source
        .stream_klines(&market.symbol, market.interval)
        .await
        .expect("a stream");
    (stream, url)
}

/// The minute of the next bar of `stream`.
async fn next(stream: &mut dyn KlineStream) -> Result<Option<i64>, ExchangeError> {
    let next = within("answer of the stream", stream.next_closed()).await?;
    Ok(next.map(|candle| (candle.open_time_ms - T) / MINUTE))
}

#[tokio::test]
async fn a_bar_that_does_not_open_after_the_one_the_session_sent_before_it_fails_the_stream() {
    let market = market();
    for second in [5, 4] {
        let frames = vec![bar_frame(&market, 5), bar_frame(&market, second)];
        let (mut stream, url) = followed(streaming(Router::new(), playing(frames))).await;
        assert_eq!(next(stream.as_mut()).await.expect("a bar"), Some(5));
        let broken = next(stream.as_mut()).await.expect_err("out of order");
        // No caller waits this out: it ends a sync that is not left to
        // itself.
        assert_eq!(broken.kind(), ExchangeErrorKind::InvalidResponse);
        assert_eq!(
            broken.to_string(),
            format!(
                "invalid response: the server at {url} sent the bar of {} that opens at {} \
                 after the one that opens at {}: a market's bars come in the order they opened, \
                 each once",
                named(&market),
                T + second * MINUTE,
                T + 5 * MINUTE
            )
        );
    }
}

#[tokio::test]
async fn a_bar_or_a_notice_of_another_market_fails_the_stream() {
    let (market, other) = (market(), unstored());
    for (frame, what) in [
        (bar_frame(&other, 5), "bar"),
        (gap_frame(&other, 5, 6, GapReason::NoData), "gap notice"),
    ] {
        let frames = vec![bar_frame(&market, 4), frame];
        let (mut stream, url) = followed(streaming(Router::new(), playing(frames))).await;
        assert_eq!(next(stream.as_mut()).await.expect("a bar"), Some(4));
        let foreign = next(stream.as_mut()).await.expect_err("another market");
        assert_eq!(foreign.kind(), ExchangeErrorKind::InvalidResponse);
        assert_eq!(
            foreign.to_string(),
            format!(
                "invalid response: the server at {url} sent a {what} of {} on a session that \
                 follows {} alone",
                named(&other),
                named(&market)
            )
        );
    }
}

#[tokio::test]
async fn a_bar_that_does_not_follow_the_last_one_has_the_bars_between_them_read_from_the_history() {
    let market = market();
    // No notice says that the bars of minutes 6 to 8 were not sent.
    let frames = vec![
        bar_frame(&market, 5),
        bar_frame(&market, 9),
        bar_frame(&market, 10),
    ];
    let router = streaming(history_of(bars(0..=10), None), playing(frames));
    let (mut stream, _) = followed(router).await;
    for minute in 5..=10 {
        assert_eq!(next(stream.as_mut()).await.expect("a bar"), Some(minute));
    }
}

#[tokio::test]
async fn a_bar_the_history_brought_before_the_session_sent_it_is_handed_on_once() {
    let market = market();
    // The notice names the bar of minute 8, and the session sends it too.
    let frames = vec![
        gap_frame(&market, 6, 8, GapReason::BeyondResume),
        bar_frame(&market, 8),
        bar_frame(&market, 9),
    ];
    let router = streaming(history_of(bars(0..=9), None), playing(frames));
    let (mut stream, _) = followed(router).await;
    for minute in 6..=9 {
        assert_eq!(next(stream.as_mut()).await.expect("a bar"), Some(minute));
    }
}

#[tokio::test]
async fn a_notice_of_bars_the_history_holds_none_of_is_passed_and_the_bars_after_it_follow() {
    let market = market();
    // The history holds nothing of minutes 2 to 4, and the bar after them
    // follows the notice; the bars of a second notice follow that.
    let frames = vec![
        bar_frame(&market, 1),
        gap_frame(&market, 2, 4, GapReason::NoData),
        bar_frame(&market, 5),
        gap_frame(&market, 6, 7, GapReason::SlowConsumer),
    ];
    let held: Vec<Candle> = [0, 1, 5, 6, 7].into_iter().map(bar).collect();
    let router = streaming(history_of(held, None), playing(frames));
    let (mut stream, _) = followed(router).await;
    for minute in [1, 5, 6, 7] {
        assert_eq!(next(stream.as_mut()).await.expect("a bar"), Some(minute));
    }
}

#[tokio::test]
async fn a_notice_that_starts_after_the_next_bar_leaves_none_of_the_bars_before_it_out() {
    let market = market();
    // The session sends neither the bars of minutes 2 and 3 nor a word of
    // them: its notice starts at minute 4.
    let frames = vec![
        bar_frame(&market, 1),
        gap_frame(&market, 4, 5, GapReason::NoData),
        bar_frame(&market, 6),
    ];
    let router = streaming(history_of(bars(0..=6), None), playing(frames));
    let (mut stream, _) = followed(router).await;
    for minute in 1..=6 {
        assert_eq!(next(stream.as_mut()).await.expect("a bar"), Some(minute));
    }
}

/// The frame of the bar of `minute`, opened `late_ms` after its minute and
/// closed `long_ms` after its last millisecond.
fn bent_frame(market: &MarketId, minute: i64, late_ms: i64, long_ms: i64) -> String {
    let mut frame: serde_json::Value =
        serde_json::from_str(&bar_frame(market, minute)).expect("a frame");
    let bent = bar(minute);
    frame["bar"]["open_time_ms"] = (bent.open_time_ms + late_ms).into();
    frame["bar"]["close_time_ms"] = (bent.close_time_ms + late_ms + long_ms).into();
    frame.to_string()
}

#[tokio::test]
async fn a_bar_that_is_none_of_its_markets_interval_fails_the_stream() {
    let market = market();
    let named = named(&market);
    let (late, on_time) = (T + 6 * MINUTE + 1, T + 5 * MINUTE);
    for (frame, why) in [
        // A bar that lasts a millisecond longer than its interval.
        (
            bent_frame(&market, 6, 0, 1),
            format!(
                "sent the bar of {named} that opens at {} with {} as its last millisecond, \
                 which is not its open time plus its interval, less one",
                T + 6 * MINUTE,
                T + 7 * MINUTE
            ),
        ),
        // A whole bar, a millisecond off the grid of the one before it.
        (
            bent_frame(&market, 6, 1, 0),
            format!(
                "sent the bar of {named} that opens at {late}, off the grid of the one that \
                 opens at {on_time}"
            ),
        ),
    ] {
        let frames = vec![bar_frame(&market, 5), frame];
        let (mut stream, url) = followed(streaming(Router::new(), playing(frames))).await;
        assert_eq!(next(stream.as_mut()).await.expect("a bar"), Some(5));
        let bent = next(stream.as_mut())
            .await
            .expect_err("no bar of the interval");
        assert_eq!(bent.kind(), ExchangeErrorKind::InvalidResponse);
        assert_eq!(
            bent.to_string(),
            format!("invalid response: the server at {url} {why}")
        );
    }

    // The first bar of a stream is held to the grid of the newest bar the
    // pages handed on.
    let frames = vec![bent_frame(&market, 6, 1, 0)];
    let router = streaming(history_of(bars(0..=5), None), playing(frames));
    let (source, _) = source_at(router).await;
    assert_eq!(
        minutes(&fetch(&source, 0, 5, None).await),
        (0..=5).collect::<Vec<_>>()
    );
    let mut stream = source
        .stream_klines(&market.symbol, market.interval)
        .await
        .expect("a stream");
    let bent = next(stream.as_mut()).await.expect_err("off the grid");
    assert!(
        bent.to_string()
            .ends_with(&format!("off the grid of the one that opens at {on_time}")),
        "{bent}"
    );
}

#[tokio::test]
async fn the_servers_ping_is_answered_while_the_history_is_read() {
    let market = market();
    let released = Arc::new(Notify::new());
    let release = released.clone();
    let session = move |mut socket: WebSocket| {
        let (market, release) = (market.clone(), release.clone());
        async move {
            welcomed(&mut socket).await;
            heard(&mut socket).await.expect("a subscribe");
            say(&mut socket, &gap_frame(&market, 1, 3, GapReason::NoData)).await;
            say(&mut socket, r#"{"type":"ping","nonce":9}"#).await;
            // The range is answered only once the pong has come.
            let pong = heard(&mut socket).await.expect("a pong");
            assert_eq!(pong, r#"{"type":"pong","nonce":9}"#);
            release.notify_one();
            say(&mut socket, &bar_frame(&market, 4)).await;
            while heard(&mut socket).await.is_some() {}
        }
    };
    let router = streaming(history_of(bars(0..=4), Some(released)), session);
    let (mut stream, _) = followed(router).await;
    for minute in 1..=4 {
        assert_eq!(next(stream.as_mut()).await.expect("a bar"), Some(minute));
    }
}

#[tokio::test]
async fn a_close_the_server_gives_a_reason_for_is_a_failure_that_passes_or_one_that_does_not() {
    use axum::extract::ws::{CloseFrame, Message};

    for (code, kind, says) in [
        (
            1011,
            ExchangeErrorKind::OutcomeUnknown,
            "failed, and closed its stream: the store",
        ),
        (4003, ExchangeErrorKind::Transport, "transport error"),
        (
            4999,
            ExchangeErrorKind::Unavailable,
            "for a reason this build does not know",
        ),
        (
            4000,
            ExchangeErrorKind::InvalidResponse,
            "as one it never opened",
        ),
    ] {
        let session = move |mut socket: WebSocket| async move {
            welcomed(&mut socket).await;
            heard(&mut socket).await.expect("a subscribe");
            let close = CloseFrame {
                code,
                reason: "the store".into(),
            };
            let _ = socket.send(Message::Close(Some(close))).await;
            while heard(&mut socket).await.is_some() {}
        };
        let (mut stream, _) = followed(streaming(Router::new(), session)).await;
        let ended = next(stream.as_mut()).await.expect_err("closed");
        assert_eq!(ended.kind(), kind, "{code}: {ended}");
        assert!(ended.to_string().contains(says), "{code}: {ended}");
    }
}
