//! The source against a server that does not answer everyone. A client
//! without the server's token is refused as it connects, in the server's
//! words; one with it reads a window and follows the stream, whose hello
//! carries the token. A market the server's policy keeps from a caller is
//! refused the same on the pages and on the stream, as unauthorized, with
//! the policy's reason.

use std::sync::Arc;

use super::*;
use crate::ports::{Access, AccessDenied, AccessPolicy, StaticToken};
use crate::protocol::ErrorCode;

/// The token the tests' server takes.
const TOKEN: &str = "the-servers-own";

/// Keeps the tests' market from every caller.
struct Kept;

/// What a caller that asks for the market is told.
const KEPT: &str = "this caller's plan holds no bars of the market";

impl AccessPolicy for Kept {
    fn check(&self, _token: Option<&str>, access: &Access<'_>) -> Result<(), AccessDenied> {
        match access.market() {
            Some(kept) if *kept == market() => Err(AccessDenied::forbidden(KEPT)),
            _ => Ok(()),
        }
    }
}

#[tokio::test]
async fn a_client_without_the_servers_token_is_refused_as_it_connects_in_the_servers_words() {
    let server = Server::behind(Arc::new(StaticToken::new(TOKEN).expect("a token"))).await;
    for (token, said) in [
        (
            None,
            "this server takes a token, and the request carries none",
        ),
        (
            Some("not-the-servers"),
            "the token is unknown to this server or has expired",
        ),
    ] {
        let refused = server.client(token).await.expect_err("no client");
        assert_eq!(refused.code(), Some(ErrorCode::Unauthorized), "{token:?}");
        assert!(
            matches!(refused, ClientError::Refused { status: 401, .. }),
            "{refused:?}"
        );
        assert_eq!(refused.to_string(), said);
    }
}

#[tokio::test]
async fn a_client_with_the_servers_token_reads_a_window_and_follows_the_stream() {
    let server = Server::behind(Arc::new(StaticToken::new(TOKEN).expect("a token"))).await;
    server.hold(0..=5);
    let source = server.source_of(Some(TOKEN)).await;
    assert_eq!(
        minutes(&fetch(&source, 0, 3, None).await),
        (0..=3).collect::<Vec<_>>()
    );

    // The session's hello carries the token: its bars come.
    let market = market();
    let mut stream = source
        .stream_klines(&market.symbol, market.interval)
        .await
        .expect("a stream");
    for minute in [4, 5] {
        let next = within("bar", stream.next_closed()).await;
        let candle = next.expect("an open stream").expect("a bar");
        assert_eq!(minutes(&[candle]), [minute]);
    }
}

#[tokio::test]
async fn a_market_the_servers_policy_keeps_is_refused_on_the_pages_and_on_the_stream_alike() {
    let server = Server::behind(Arc::new(Kept)).await;
    server.hold(0..=5);
    let source = server.source().await;
    let market = market();

    let window = request(&market, Some(T), Some(T + 3 * MINUTE), None);
    let pages = source.fetch_klines(&window).await.expect_err("no page");
    assert_eq!(pages.kind(), ExchangeErrorKind::Unauthorized);
    assert!(pages.to_string().ends_with(KEPT), "{pages}");

    // The stream opens, and the subscribe is what the server refuses.
    let mut stream = source
        .stream_klines(&market.symbol, market.interval)
        .await
        .expect("a session");
    let refused = within("refusal", stream.next_closed())
        .await
        .expect_err("no bar");
    assert_eq!(refused.kind(), ExchangeErrorKind::Unauthorized);
    assert!(refused.to_string().ends_with(KEPT), "{refused}");
}
