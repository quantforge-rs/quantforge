//! A session's first frames: a hello welcomed at the newest version both
//! sides speak, one of versions the server does not speak refused with the
//! ones it does, a first frame that is no hello refused, each closed with
//! the code that says why; the route asked as anything but a WebSocket; and
//! a connection that sends as it is written.

use super::*;
use crate::model::now_utc_ms;
use crate::protocol::VersionRange;
use crate::protocol::stream::{SessionId, SessionLimits, Welcome};

#[tokio::test]
async fn a_session_opens_with_a_hello_and_is_welcomed_at_the_version_both_speak() {
    let bed = Bed::new();
    let limits = LiveLimits {
        max_subscriptions: 3,
        max_resume_bars: 50,
        ..LiveLimits::default()
    };
    let (address, live) = stream(&bed, limits).await;
    let mut ids = Vec::new();
    for hello in [
        HELLO,
        // A newer client that still speaks version 1, with a capability and
        // a field of a later revision, which this server passes over.
        r#"{"type":"hello","proto_version":5,"min_supported":1,"token":"test-token","capabilities":["gap_fill"],"client":"later"}"#,
    ] {
        let mut client = Client::connect(address).await;
        let before = now_utc_ms();
        client.say(hello).await;
        let ServerFrame::Welcome(welcome) = client.frame().await else {
            panic!("no welcome to {hello}");
        };
        let Welcome {
            negotiated_version,
            session_id,
            server_time_ms,
            limits,
        } = welcome;
        assert_eq!(negotiated_version, PROTO_VERSION);
        assert!((before..=now_utc_ms()).contains(&server_time_ms));
        assert_eq!(
            limits,
            SessionLimits {
                max_subscriptions: 3,
                max_resume_bars: 50,
                ping_interval_ms: 15_000,
                idle_timeout_ms: 45_000,
            }
        );
        // The session is open: a ping is answered.
        client.settled().await;
        ids.push(session_id);
    }
    assert_ne!(ids[0], ids[1], "each session has a name of its own");
    assert!(SessionId::new(ids[0].as_str()).is_ok());
    // Both clients have gone, and nothing of their sessions is kept.
    all_closed(&live).await;
}

#[tokio::test]
async fn a_hello_of_versions_the_server_does_not_speak_is_refused_with_the_ones_it_does() {
    let bed = Bed::new();
    let range = |min_supported, proto_version| VersionRange {
        min_supported: ProtoVersion(min_supported),
        proto_version: ProtoVersion(proto_version),
    };
    for (speaking, hello, said) in [
        // A client too new for this build.
        (
            VersionRange::SUPPORTED,
            r#"{"type":"hello","proto_version":9,"min_supported":7,"token":{"scheme":"later"}}"#,
            format!(
                "this server speaks protocol versions {} to {}, and the hello offers 7 to 9",
                MIN_SUPPORTED.0, PROTO_VERSION.0
            ),
        ),
        // A server that has dropped version 1, and a client that speaks no
        // other.
        (
            range(2, 3),
            HELLO,
            "this server speaks protocol versions 2 to 3, and the hello offers 1 to 1".to_string(),
        ),
        // A server of versions 2 and 3, and a client of a later one.
        (
            range(2, 3),
            r#"{"type":"hello","proto_version":4,"min_supported":4,"token":"test-token","capabilities":[]}"#,
            "this server speaks protocol versions 2 to 3, and the hello offers 4 to 4".to_string(),
        ),
    ] {
        let history = bed.history();
        let live = LiveBars::of_versions(bed.server_store(), LiveLimits::default(), speaking);
        let address = start_live(history.clone(), idle(&history), live).await;
        let mut client = Client::connect(address).await;
        client.say(hello).await;
        assert_eq!(
            client.refused().await,
            ErrorBody {
                code: ErrorCode::UnsupportedVersion,
                message: said,
                supported: Some(speaking),
                limit: None,
            },
            "{hello}"
        );
        let (code, reason) = client.closed().await;
        assert_eq!(code, CloseCode::UnsupportedVersion, "{hello}");
        assert_eq!(code.as_u16(), Some(4001));
        assert_eq!(reason, "the session was refused");
    }

    // A server of versions 2 and 3 welcomes a client of 1 to 2 at 2.
    let history = bed.history();
    let live = LiveBars::of_versions(bed.server_store(), LiveLimits::default(), range(2, 3));
    let address = start_live(history.clone(), idle(&history), live).await;
    let mut client = Client::connect(address).await;
    client
        .say(r#"{"type":"hello","proto_version":2,"min_supported":1,"token":"test-token","capabilities":[]}"#)
        .await;
    assert!(matches!(
        client.frame().await,
        ServerFrame::Welcome(Welcome {
            negotiated_version: ProtoVersion(2),
            ..
        })
    ));
}

#[tokio::test]
async fn a_first_frame_that_is_no_hello_is_refused_and_the_session_never_opens() {
    let bed = Bed::new();
    let (address, live) = stream(&bed, LiveLimits::default()).await;
    let subscribe = subscribe(&market(Category::Spot), None);
    for (first, said) in [
        // Another frame first, whatever versions it claims: the ones this
        // server speaks, or ones it does not, which only a hello is refused
        // for.
        (
            subscribe.as_str(),
            "the first frame is not a hello: its type is another",
        ),
        (
            r#"{"type":"ping","nonce":1}"#,
            "the first frame is not a hello: its type is another",
        ),
        (
            r#"{"type":"ping","nonce":1,"proto_version":1,"min_supported":1}"#,
            "the first frame is not a hello: its type is another",
        ),
        (
            r#"{"type":"ping","proto_version":2,"min_supported":2}"#,
            "the first frame is not a hello: its type is another",
        ),
        (
            r#"{"type":"welcome","proto_version":9,"min_supported":7}"#,
            "the first frame is not a hello: its type is another",
        ),
        // A frame that names itself nothing, a hello that lacks a field,
        // and what is no frame at all.
        (
            r#"{"proto_version":9,"min_supported":7}"#,
            "the first frame is not a hello: missing field `type`",
        ),
        (
            r#"{"type":7,"proto_version":1,"min_supported":1}"#,
            "the first frame is not a hello: invalid type: integer `7`, expected a string",
        ),
        (
            r#"{"type":"hello"}"#,
            "the first frame is not a hello: missing field `proto_version`",
        ),
        (
            r#"{"type":"hello","proto_version":1,"min_supported":1,"capabilities":[]}"#,
            "the first frame is not a hello: missing field `token`",
        ),
        (
            r#"{"type":"hello","proto_version":"v1","min_supported":1,"token":"test-token","capabilities":[]}"#,
            "the first frame is not a hello: invalid type: string \"v1\", expected u32",
        ),
        ("hello", "the first frame is not a hello: expected value"),
        ("[]", "the first frame is not a hello: "),
        // Versions that are no range.
        (
            r#"{"type":"hello","proto_version":2,"min_supported":3,"token":"test-token","capabilities":[]}"#,
            "invalid protocol version range 3 to 2",
        ),
        (
            r#"{"type":"hello","proto_version":1,"min_supported":0,"token":"test-token","capabilities":[]}"#,
            "invalid protocol version range 0 to 1",
        ),
    ] {
        let mut client = Client::connect(address).await;
        client.say(first).await;
        let body = client.refused().await;
        assert_eq!(body.code, ErrorCode::InvalidRequest, "{first}");
        assert!(body.message.starts_with(said), "{first}: {}", body.message);
        assert_eq!(body.supported, None);
        let (code, reason) = client.closed().await;
        assert_eq!(code, CloseCode::InvalidRequest, "{first}");
        assert_eq!(code.as_u16(), Some(4000));
        assert_eq!(reason, "the session was refused");
    }

    // A message that is no text.
    let mut client = Client::connect(address).await;
    client
        .socket
        .send(Message::Binary(HELLO.as_bytes().to_vec().into()))
        .await
        .expect("a message sent");
    let body = client.refused().await;
    assert_eq!(
        (body.code, body.message.as_str()),
        (
            ErrorCode::InvalidRequest,
            "a frame is a text message holding a JSON object"
        )
    );
    assert_eq!(client.closed().await.0, CloseCode::InvalidRequest);
    all_closed(&live).await;
}

#[tokio::test]
async fn the_stream_route_takes_a_websocket_upgrade_and_nothing_else() {
    let address = start(Bed::new().history()).await;
    let asked = client()
        .get(format!("http://{address}/stream"))
        .send()
        .await
        .expect("a response");
    let (status, code, message) = refusal(asked).await;
    assert_eq!((status, code.as_str()), (400, "invalid_request"));
    assert!(
        message.starts_with("/stream is a WebSocket, and the request is no upgrade to one: "),
        "{message}"
    );

    let posted = client()
        .post(format!("http://{address}/stream"))
        .send()
        .await
        .expect("a response");
    assert_eq!(header(&posted, ALLOW), Some("GET,HEAD"));
    let (status, code, _) = refusal(posted).await;
    assert_eq!((status, code.as_str()), (405, "method_not_allowed"));

    // The stream's URL names no version: its hello does.
    let versioned = client()
        .get(format!("http://{address}/v1/stream"))
        .send()
        .await
        .expect("a response");
    let (status, code, message) = refusal(versioned).await;
    assert_eq!((status, code.as_str()), (404, "not_found"));
    assert_eq!(message, "this server answers no GET /v1/stream");
}

// Nagle's algorithm would hold a bar back until the frame before it was
// acknowledged: a connection's default.
#[tokio::test]
async fn every_connection_the_server_accepts_sends_as_it_is_written() {
    let plain = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
    let address = plain.local_addr().expect("its address");
    let _client = TcpStream::connect(address).await.expect("a connection");
    let (accepted, _) = within("connection", plain.accept())
        .await
        .expect("a connection");
    assert!(!accepted.nodelay().expect("the option"));

    let mut listener = without_delay(plain);
    let _client = TcpStream::connect(address).await.expect("a connection");
    let (accepted, _) = within("connection", Listener::accept(&mut listener)).await;
    assert!(accepted.nodelay().expect("the option"));
}
