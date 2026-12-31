//! Who a session is: the request that opens the stream needs no token, and
//! the hello that follows is refused without the server's, or with one the
//! policy knows and refuses, each with the close that says which; a hello
//! is refused for its versions before its token; a policy that keeps one
//! symbol refuses its `subscribe`, and the session goes on; and a policy is
//! asked at the hello and at each `subscribe`, with the hello's token.

use super::super::access::{LAPSED, Lapsed, Recording, TOKEN, Without, hour_of, token_only};
use super::*;
use crate::ports::AccessPolicy;
use crate::server::selection::named;

/// The stream of a server over `bed`, to the callers `access` lets in.
async fn stream_behind(bed: &Bed, access: Arc<dyn AccessPolicy>) -> (SocketAddr, LiveBars) {
    let history = bed.history();
    let live = LiveBars::new(bed.server_store(), LiveLimits::default());
    let address = start_behind(history.clone(), idle(&history), live.clone(), access).await;
    (address, live)
}

/// A hello of a client that speaks version 1 alone, with `token`.
fn hello(token: &str) -> String {
    format!(
        r#"{{"type":"hello","proto_version":1,"min_supported":1,"token":"{token}","capabilities":[]}}"#
    )
}

#[tokio::test]
async fn a_server_with_a_token_opens_its_stream_to_anyone_and_a_session_to_its_token_alone() {
    let bed = Bed::new();
    let (address, live) = stream_behind(&bed, token_only()).await;
    for (token, said) in [
        (
            "",
            "this server takes a token, and the session's hello carries none",
        ),
        (
            "not-the-servers",
            "the token is unknown to this server or has expired",
        ),
    ] {
        // The WebSocket opens for a request that carries no token.
        let mut client = Client::connect(address).await;
        client.say(&hello(token)).await;
        let refused = client.refused().await;
        assert_eq!(refused.code, ErrorCode::Unauthorized, "{token:?}");
        assert_eq!((refused.message.as_str(), refused.supported), (said, None));
        let (code, reason) = client.closed().await;
        assert_eq!(code, CloseCode::Unauthorized, "{token:?}");
        assert_eq!(reason, "the session was refused");
    }
    all_closed(&live).await;

    let mut client = Client::connect(address).await;
    client.say(&hello(TOKEN)).await;
    assert!(matches!(client.frame().await, ServerFrame::Welcome(_)));
    client.settled().await;
    assert_eq!(live.sessions(), 1);
}

#[tokio::test]
async fn a_hello_is_refused_for_its_versions_before_its_token() {
    let (address, _live) = stream_behind(&Bed::new(), token_only()).await;
    let mut client = Client::connect(address).await;
    let later = hello("not-the-servers")
        .replace(r#""proto_version":1"#, r#""proto_version":9"#)
        .replace(r#""min_supported":1"#, r#""min_supported":7"#);
    client.say(&later).await;
    let refused = client.refused().await;
    assert_eq!(refused.code, ErrorCode::UnsupportedVersion);
    assert_eq!(client.closed().await.0, CloseCode::UnsupportedVersion);
}

#[tokio::test]
async fn a_token_a_policy_knows_and_refuses_ends_the_session_as_forbidden() {
    let (address, live) = stream_behind(&Bed::new(), Arc::new(Lapsed)).await;
    let mut client = Client::connect(address).await;
    client.say(&hello(TOKEN)).await;
    let refused = client.refused().await;
    assert_eq!(
        (refused.code, refused.message.as_str()),
        (ErrorCode::Forbidden, LAPSED)
    );
    let (code, reason) = client.closed().await;
    assert_eq!(code, CloseCode::Forbidden);
    assert_eq!(reason, "the session was refused");
    all_closed(&live).await;
}

#[tokio::test]
async fn a_policy_that_keeps_one_symbol_refuses_its_subscribe_and_the_session_goes_on() {
    let bed = hour_of(&["BTCUSDT", "ETHUSDT"]);
    let btc = market(Category::Spot);
    let eth = market_of(VENUE, Category::Spot, "ETHUSDT", Interval::M1);
    let policy = Without::symbol("ETHUSDT");
    let (address, live) = stream_behind(&bed, policy.clone()).await;
    let mut client = Client::open(address).await;

    // Refused before the session follows the market, or is told anything
    // of the bars the server stores of it.
    client.say(&subscribe(&eth, Some(T))).await;
    let refused = client.refused().await;
    assert_eq!(refused.code, ErrorCode::Forbidden);
    assert_eq!(refused.message, policy.reason());
    client.settled().await;
    assert_eq!(live.followers(&eth), 0);

    // The session goes on: the other symbol's stored bars come.
    client.say(&subscribe(&btc, Some(T + 58 * MINUTE))).await;
    for minute in [58, 59] {
        let (_, closed) = client.bar().await;
        assert_eq!(
            (closed.symbol.as_str(), closed.bar.open_time_ms),
            ("BTCUSDT", T + minute * MINUTE)
        );
    }
    client.settled().await;

    // The policy let go, the same session follows the symbol.
    policy.keeps(false);
    client.say(&subscribe(&eth, Some(T + 59 * MINUTE))).await;
    let (_, closed) = client.bar().await;
    assert_eq!(closed.symbol, "ETHUSDT");
    assert_eq!(live.followers(&eth), 1);
}

#[tokio::test]
async fn a_policy_is_asked_at_a_hello_and_at_each_subscribe_with_the_hellos_token() {
    let bed = hour_of(&["BTCUSDT"]);
    let btc = market(Category::Spot);
    let policy = Arc::new(Recording::default());
    let (address, _live) = stream_behind(&bed, policy.clone()).await;

    // Nothing is asked of a connection that has yet to say who it is.
    let mut client = Client::connect(address).await;
    assert_eq!(policy.taken(), []);
    client.say(&hello(TOKEN)).await;
    assert!(matches!(client.frame().await, ServerFrame::Welcome(_)));
    let theirs = Some(TOKEN.to_string());
    assert_eq!(policy.taken(), [(theirs.clone(), "server".to_string())]);

    // Each subscribe, the one the session then refuses by itself too.
    let asked = (theirs, format!("subscribe {}", named(&btc)));
    client.say(&subscribe(&btc, None)).await;
    client.settled().await;
    assert_eq!(policy.taken(), std::slice::from_ref(&asked));
    client.say(&subscribe(&btc, None)).await;
    assert_eq!(client.refused().await.code, ErrorCode::Conflict);
    assert_eq!(policy.taken(), [asked]);

    // A hello with no token is one without.
    let mut other = Client::connect(address).await;
    other.say(&hello("")).await;
    assert!(matches!(other.frame().await, ServerFrame::Welcome(_)));
    assert_eq!(policy.taken(), [(None, "server".to_string())]);
}
