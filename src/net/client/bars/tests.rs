//! A session against servers of its own: the hello it opens with, the
//! welcome it reads or the refusal in its place, a server's pings answered
//! between its bars, its close, and a connection that falls silent or
//! breaks off.

use std::time::Duration;

use axum::Router;
use axum::extract::ws::{CloseFrame, Message, WebSocket};
use axum::http::StatusCode;
use axum::routing::get;
use tokio::sync::mpsc;
use tokio::time::timeout;

use super::super::tests::{
    heard, json, refusal, say, serve, speaking, streaming, welcome, welcomed,
};
use super::super::{AuthToken, ClientError, RemoteClient};
use super::BarEvent;
use crate::protocol::stream::{CloseCode, GapReason, Subscribe};
use crate::protocol::{ErrorCode, VersionRange};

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

/// A server that welcomes every session, and the hellos it was sent.
fn welcoming() -> (Router, mpsc::UnboundedReceiver<String>) {
    let (said, hellos) = mpsc::unbounded_channel();
    let router = streaming(Router::new(), move |mut socket| {
        let said = said.clone();
        async move {
            let hello = heard(&mut socket).await.expect("a hello");
            said.send(hello).expect("the test listens");
            say(&mut socket, &welcome(15_000)).await;
            until_gone(&mut socket).await;
        }
    });
    (router, hellos)
}

#[tokio::test]
async fn a_session_opens_with_this_builds_hello_and_reads_the_welcome() {
    let (router, mut hellos) = welcoming();
    let (url, seen) = serve(router).await;
    let client = RemoteClient::connect(url, Some(AuthToken::new("test-token")))
        .await
        .expect("connected");

    let session = client.bars().await.expect("a session");
    assert_eq!(
        hellos.recv().await.expect("a hello"),
        r#"{"type":"hello","proto_version":1,"min_supported":1,"token":"test-token","capabilities":[]}"#
    );
    assert_eq!(session.welcome().session_id.as_str(), "s-1");
    assert_eq!(session.welcome().limits.ping_interval_ms, 15_000);
    assert_eq!(session.welcome().server_time_ms, 1_792_454_400_123);
    // The upgrade carries the token as every request does.
    let upgrade = seen
        .lock()
        .expect("the record")
        .iter()
        .find(|(path, _)| path == "/stream")
        .cloned()
        .expect("an upgrade");
    assert_eq!(upgrade.1.as_deref(), Some("Bearer test-token"));
    assert!(
        !format!("{session:?}").contains("test-token"),
        "{session:?}"
    );

    // A client that was given no token states an empty one.
    let (router, mut hellos) = welcoming();
    let client = connected(router, None).await;
    client.bars().await.expect("a session");
    assert_eq!(
        hellos.recv().await.expect("a hello"),
        r#"{"type":"hello","proto_version":1,"min_supported":1,"token":"","capabilities":[]}"#
    );
}

#[tokio::test]
async fn a_server_that_speaks_no_version_of_ours_is_incompatible_and_any_other_refusal_its_own_word()
 {
    let router = streaming(Router::new(), |mut socket| async move {
        heard(&mut socket).await.expect("a hello");
        say(
            &mut socket,
            r#"{"type":"error","code":"unsupported_version","message":"this server speaks protocol versions 3 to 4","supported":{"min_supported":3,"proto_version":4}}"#,
        )
        .await;
        let close = CloseFrame {
            code: 4001,
            reason: "unsupported version".into(),
        };
        let _ = socket.send(Message::Close(Some(close))).await;
    });
    let (url, _) = serve(router).await;
    let client = RemoteClient::connect(url.clone(), None)
        .await
        .expect("connected");
    let error = client.bars().await.expect_err("refused");
    assert_eq!(
        error.to_string(),
        format!(
            "the server at {url} runs QuantForge 0.2.0, which speaks protocol versions 3 to 4, \
             and this build speaks {} to {}; upgrade the older of the two",
            VersionRange::SUPPORTED.min_supported.0,
            VersionRange::SUPPORTED.proto_version.0
        )
    );

    let router = streaming(Router::new(), |mut socket| async move {
        heard(&mut socket).await.expect("a hello");
        say(
            &mut socket,
            r#"{"type":"error","code":"unauthorized","message":"the token is not one this server issued"}"#,
        )
        .await;
    });
    let client = connected(router, None).await;
    let error = client.bars().await.expect_err("refused");
    assert!(
        matches!(error, ClientError::RefusedSession { .. }),
        "{error:?}"
    );
    assert_eq!(error.code(), Some(ErrorCode::Unauthorized));
    assert_eq!(error.to_string(), "the token is not one this server issued");
}

#[tokio::test]
async fn a_welcome_at_a_version_never_offered_or_no_welcome_at_all_is_no_quantforge_server() {
    let router = streaming(Router::new(), |mut socket| async move {
        heard(&mut socket).await.expect("a hello");
        say(
            &mut socket,
            &welcome(15_000).replace(r#""negotiated_version":1"#, r#""negotiated_version":9"#),
        )
        .await;
        until_gone(&mut socket).await;
    });
    let (url, _) = serve(router).await;
    let client = RemoteClient::connect(url.clone(), None)
        .await
        .expect("connected");
    assert_eq!(
        client.bars().await.expect_err("refused").to_string(),
        format!(
            "the server at {url} welcomed a session at protocol version 9, which this build \
             did not offer; is it a QuantForge server?"
        )
    );

    let router = streaming(Router::new(), |mut socket| async move {
        heard(&mut socket).await.expect("a hello");
        let _ = socket.send(Message::Close(None)).await;
    });
    let client = connected(router, None).await;
    let error = client.bars().await.expect_err("refused");
    assert!(
        error
            .to_string()
            .contains("closed its stream before it welcomed the session"),
        "{error}"
    );

    let router = streaming(Router::new(), |mut socket| async move {
        heard(&mut socket).await.expect("a hello");
        say(&mut socket, "welcome").await;
        until_gone(&mut socket).await;
    });
    let client = connected(router, None).await;
    let error = client.bars().await.expect_err("refused");
    assert!(
        error
            .to_string()
            .contains("answered a hello with a frame the protocol does not read"),
        "{error}"
    );
}

#[tokio::test]
async fn a_path_that_opens_no_websocket_is_the_servers_refusal_or_no_quantforge_server() {
    let old = speaking(Router::new().route(
        "/stream",
        get(|| async { refusal(StatusCode::NOT_FOUND, "not_found", "no route /stream") }),
    ));
    let client = connected(old, None).await;
    let error = client.bars().await.expect_err("refused");
    assert!(
        matches!(error, ClientError::Refused { status: 404, .. }),
        "{error:?}"
    );
    assert_eq!(error.to_string(), "no route /stream");

    let other =
        speaking(Router::new().route("/stream", get(|| async { json(StatusCode::OK, "{}") })));
    let (url, _) = serve(other).await;
    let client = RemoteClient::connect(url.clone(), None)
        .await
        .expect("connected");
    assert_eq!(
        client.bars().await.expect_err("refused").to_string(),
        format!(
            "the server at {url} answered /stream with 200 OK and no WebSocket; is it a \
             QuantForge server?"
        )
    );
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
async fn a_pong_a_dropped_read_still_owed_goes_out_with_the_next() {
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
