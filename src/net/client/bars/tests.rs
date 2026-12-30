//! A session against servers of its own: a server's pings answered between
//! its bars, its notices and its refusals, its close, what a dropped read
//! leaves for the next, and a connection that falls silent or breaks off.
//! How a session opens is in `hello`: the hello it sends, the welcome it
//! reads, or the refusal in its place.

mod hello;

use std::time::Duration;

use axum::Router;
use axum::extract::ws::{CloseFrame, Message, WebSocket};
use tokio::sync::mpsc;
use tokio::time::timeout;

use super::super::tests::{heard, say, serve, streaming, welcomed};
use super::super::{AuthToken, ClientError, RemoteClient};
use super::BarEvent;
use crate::protocol::ErrorCode;
use crate::protocol::stream::{CloseCode, GapReason, Subscribe};

const BAR: &str = r#"{"type":"bar_closed","exchange":"binance","category":"spot","symbol":"BTCUSDT","interval":"1m","bar":{"open_time_ms":60000,"close_time_ms":119999,"open":"1.10","high":"1.10","low":"1.10","close":"1.10","volume":"0.50000000","trades":7},"ingest_ms":120250}"#;
const GAP: &str = r#"{"type":"gap_notice","exchange":"binance","category":"spot","symbol":"BTCUSDT","interval":"1m","first_open_ms":120000,"last_open_ms":180000,"reason":"beyond_resume"}"#;
const REFUSED: &str = r#"{"type":"error","code":"not_found","message":"the server stores no bars of binance spot ETHUSDT 1m"}"#;

/// How long a test waits for what must come.
const PATIENCE: Duration = Duration::from_secs(10);

/// Holds a session open until its client has gone.
async fn until_gone(socket: &mut WebSocket) {
    while heard(socket).await.is_some() {}
}

async fn connected(router: Router, token: Option<&str>) -> RemoteClient {
    let (url, _) = serve(router).await;
    RemoteClient::connect(url, token.map(AuthToken::new))
        .await
        .expect("connected")
}

#[tokio::test]
async fn a_session_says_its_subscribe_answers_each_ping_and_reads_bars_notices_and_refusals_in_turn()
 {
    let (said, mut frames) = mpsc::unbounded_channel();
    let router = streaming(Router::new(), move |mut socket| {
        let said = said.clone();
        async move {
            welcomed(&mut socket).await;
            let subscribe = heard(&mut socket).await.expect("a subscribe");
            said.send(subscribe).expect("the test listens");
            say(&mut socket, r#"{"type":"ping","nonce":7}"#).await;
            say(&mut socket, BAR).await;
            // A frame of a later revision, and a pong no one asked for.
            say(&mut socket, r#"{"type":"subscribed","symbol":"BTCUSDT"}"#).await;
            say(&mut socket, r#"{"type":"pong","nonce":1}"#).await;
            say(&mut socket, GAP).await;
            say(&mut socket, REFUSED).await;
            let pong = heard(&mut socket).await.expect("a pong");
            said.send(pong).expect("the test listens");
            let close = CloseFrame {
                code: 4002,
                reason: "the session fell behind".into(),
            };
            let _ = socket.send(Message::Close(Some(close))).await;
            until_gone(&mut socket).await;
        }
    });
    let client = connected(router, None).await;
    let mut session = client.bars().await.expect("a session");
    session
        .subscribe(&Subscribe {
            exchange: "binance".to_string(),
            category: "spot".to_string(),
            symbol: "BTCUSDT".to_string(),
            interval: "1m".to_string(),
            resume_from_open_ms: Some(60_000),
        })
        .await
        .expect("a subscribe sent");
    assert_eq!(
        frames.recv().await.expect("a subscribe"),
        r#"{"type":"subscribe","exchange":"binance","category":"spot","symbol":"BTCUSDT","interval":"1m","resume_from_open_ms":60000}"#
    );

    let BarEvent::Bar(closed) = session.next().await.expect("an event") else {
        panic!("no bar");
    };
    assert_eq!(closed.bar.open_time_ms, 60_000);
    assert_eq!(closed.bar.close.to_string(), "1.10");
    assert_eq!(closed.ingest_ms, Some(120_250));
    let BarEvent::Gap(gap) = session.next().await.expect("an event") else {
        panic!("no gap notice");
    };
    assert_eq!(
        (gap.first_open_ms, gap.last_open_ms, gap.reason),
        (120_000, 180_000, GapReason::BeyondResume)
    );
    let BarEvent::Refused(body) = session.next().await.expect("an event") else {
        panic!("no refusal");
    };
    assert_eq!(body.code, ErrorCode::NotFound);
    assert_eq!(
        session.next().await.expect("an event"),
        BarEvent::Closed {
            code: CloseCode::SlowConsumer,
            reason: "the session fell behind".to_string(),
        }
    );
    assert_eq!(
        frames.recv().await.expect("a pong"),
        r#"{"type":"pong","nonce":7}"#
    );
    // A session that has ended says nothing more.
    let error = session.next().await.expect_err("ended");
    assert!(error.to_string().contains("has ended"), "{error}");
}

#[tokio::test]
async fn what_a_dropped_read_had_taken_or_still_owed_comes_with_the_next() {
    let (said, mut frames) = mpsc::unbounded_channel();
    let router = streaming(Router::new(), move |mut socket| {
        let said = said.clone();
        async move {
            welcomed(&mut socket).await;
            let pong = heard(&mut socket).await.expect("a pong");
            said.send(pong).expect("the test listens");
            say(&mut socket, BAR).await;
            until_gone(&mut socket).await;
        }
    });
    let client = connected(router, None).await;
    let mut session = client.bars().await.expect("a session");
    // As a read leaves it that was dropped between a ping and its pong.
    session.owed = Some(41);
    assert!(matches!(
        session.next().await.expect("an event"),
        BarEvent::Bar(_)
    ));
    assert_eq!(
        frames.recv().await.expect("a pong"),
        r#"{"type":"pong","nonce":41}"#
    );

    // As a read leaves it that was dropped while its answer to the server's
    // close went out: the close is handed on once, and then nothing.
    let closed = BarEvent::Closed {
        code: CloseCode::SlowConsumer,
        reason: "the session fell behind".to_string(),
    };
    (session.ended, session.closing) = (true, Some(closed.clone()));
    assert_eq!(session.next().await.expect("the close"), closed);
    assert!(session.next().await.is_err());
}

#[tokio::test]
async fn a_server_that_says_nothing_for_longer_than_it_may_is_given_up() {
    let router = streaming(Router::new(), |mut socket| async move {
        welcomed(&mut socket).await;
        until_gone(&mut socket).await;
    });
    let (url, _) = serve(router).await;
    let client = RemoteClient::connect(url.clone(), None)
        .await
        .expect("connected");
    let mut session = client.bars().await.expect("a session");
    // A ping every 15 seconds, and ten seconds for one that is late.
    assert_eq!(session.silence, Duration::from_secs(25));

    // Nothing is on its way between the two ends, so the clock moves only
    // as far as whoever waits on it.
    tokio::time::pause();
    let heard = tokio::time::Instant::now();
    session.heard_at = heard;
    // A read given up and begun again does not start the silence anew.
    assert!(
        timeout(Duration::from_secs(20), session.next())
            .await
            .is_err()
    );
    let error = session.next().await.expect_err("silent");
    // To the millisecond a timer has: 25 seconds after it last heard, and
    // not 25 after the second read began.
    let waited = heard.elapsed();
    assert!(
        (Duration::from_secs(25)..Duration::from_secs(26)).contains(&waited),
        "{waited:?}"
    );
    assert_eq!(
        error.to_string(),
        format!("could not reach the server at {url}: nothing came on its stream for 25s")
    );
    assert!(session.next().await.is_err());
}

#[tokio::test]
async fn a_connection_that_ends_without_a_close_or_sends_no_frame_fails_the_session() {
    let router = streaming(Router::new(), |mut socket| async move {
        welcomed(&mut socket).await;
    });
    let client = connected(router, None).await;
    let mut session = client.bars().await.expect("a session");
    let error = timeout(PATIENCE, session.next())
        .await
        .expect("an end")
        .expect_err("broken off");
    assert!(matches!(error, ClientError::Unreachable { .. }), "{error}");

    let router = streaming(Router::new(), |mut socket| async move {
        welcomed(&mut socket).await;
        say(&mut socket, "[]").await;
        until_gone(&mut socket).await;
    });
    let client = connected(router, None).await;
    let mut session = client.bars().await.expect("a session");
    let error = timeout(PATIENCE, session.next())
        .await
        .expect("an end")
        .expect_err("unreadable");
    assert!(
        error
            .to_string()
            .contains("sent a frame the protocol does not read on its stream"),
        "{error}"
    );
}
