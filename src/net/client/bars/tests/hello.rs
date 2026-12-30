//! How a session opens: this build's hello and the client's token, the
//! welcome read, and what comes of a server that refuses the session, that
//! welcomes it at a version never offered or not at all, and of a path that
//! opens no WebSocket.

use axum::Router;
use axum::extract::ws::{CloseFrame, Message};
use axum::http::StatusCode;
use axum::routing::get;
use tokio::sync::mpsc;

use super::super::super::tests::{heard, json, refusal, say, serve, speaking, streaming, welcome};
use super::super::super::{AuthToken, ClientError, RemoteClient};
use super::{connected, until_gone};
use crate::protocol::{ErrorCode, VersionRange};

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
