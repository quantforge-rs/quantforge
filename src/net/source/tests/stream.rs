//! A market followed on a server's stream: resumed after the newest bar the
//! source handed on, the bars a session is not sent read from the server's
//! history in their place, and each way a stream ends.

use super::*;

/// The next `count` bars of `stream`, each within the tests' patience.
async fn take(stream: &mut dyn KlineStream, count: usize) -> Vec<Candle> {
    let mut taken = Vec::new();
    for _ in 0..count {
        let next = within("bar", stream.next_closed()).await;
        taken.push(next.expect("an open stream").expect("a bar"));
    }
    taken
}

/// The market's stream of `source`.
async fn follow(source: &RemoteMarketDataSource) -> Box<dyn KlineStream> {
    let market = market();
    source
        .stream_klines(&market.symbol, market.interval)
        .await
        .expect("a stream")
}

#[tokio::test]
async fn a_stream_resumes_after_the_newest_bar_the_pages_handed_on_and_then_tails() {
    let server = Server::start().await;
    server.hold(0..=10);
    let source = server.source().await;
    assert_eq!(
        minutes(&fetch(&source, 0, 6, None).await),
        (0..=6).collect::<Vec<_>>()
    );

    let mut stream = follow(&source).await;
    // What the server stored since, replayed, and then what closes.
    let replayed = take(stream.as_mut(), 4).await;
    assert_eq!(minutes(&replayed), [7, 8, 9, 10]);
    server.close(11..=12);
    let tailed = take(stream.as_mut(), 2).await;
    assert_eq!(minutes(&tailed), [11, 12]);
    let all: Vec<Candle> = replayed.into_iter().chain(tailed).collect();
    assert_eq!(texts(&all), texts(&server.held()[7..]));

    // The next stream goes on after the last bar this one handed on.
    drop(stream);
    server.hold(13..=14);
    let mut stream = follow(&source).await;
    assert_eq!(minutes(&take(stream.as_mut(), 2).await), [13, 14]);
}

#[tokio::test]
async fn a_stream_of_a_source_that_handed_on_nothing_follows_the_bars_that_close_from_then_on() {
    let server = Server::start().await;
    server.hold(0..=5);
    let source = server.source().await;
    let mut stream = follow(&source).await;

    // No word says that the server took the subscribe: a bar is closed
    // until one comes, and none of the stored ones ever does.
    let mut minute = 6;
    let first = loop {
        server.close([minute]);
        let waited = Duration::from_millis(200);
        match tokio::time::timeout(waited, stream.next_closed()).await {
            Ok(next) => break next.expect("an open stream").expect("a bar"),
            Err(_) => minute += 1,
        }
        assert!(minute < 60, "no bar came on the stream");
    };
    assert_eq!(minutes(&[first]), [minute]);
    server.close(minute + 1..=minute + 3);
    assert_eq!(
        minutes(&take(stream.as_mut(), 3).await),
        [minute + 1, minute + 2, minute + 3]
    );
}

#[tokio::test]
async fn bars_older_than_a_resume_replays_are_read_from_the_servers_history() {
    let replays_three = LiveLimits {
        max_resume_bars: 3,
        ..LiveLimits::default()
    };
    let server = Server::within(replays_three, HistoryLimits::default()).await;
    server.hold(0..=20);
    let source = server.source().await;
    fetch(&source, 0, 1, None).await;

    // The server names the bars of minutes 2 to 17 in a notice, and replays
    // the three after them.
    let mut stream = follow(&source).await;
    let taken = take(stream.as_mut(), 19).await;
    assert_eq!(minutes(&taken), (2..=20).collect::<Vec<_>>());
    assert_eq!(texts(&taken), texts(&server.held()[2..]));
    server.close([21]);
    assert_eq!(minutes(&take(stream.as_mut(), 1).await), [21]);
}

#[tokio::test]
async fn a_server_that_replays_nothing_has_every_stored_bar_read_from_its_history() {
    let replays_none = LiveLimits {
        max_resume_bars: 0,
        ..LiveLimits::default()
    };
    let server = Server::within(replays_none, HistoryLimits::default()).await;
    server.hold(0..=8);
    let source = server.source().await;
    fetch(&source, 0, 1, None).await;

    let mut stream = follow(&source).await;
    assert_eq!(
        minutes(&take(stream.as_mut(), 7).await),
        (2..=8).collect::<Vec<_>>()
    );
    server.close([9]);
    assert_eq!(minutes(&take(stream.as_mut(), 1).await), [9]);
}

#[tokio::test]
async fn a_stretch_the_server_holds_no_bars_of_is_passed_and_the_bars_after_it_follow() {
    let server = Server::start().await;
    server.hold(0..=3);
    server.hold(8..=10);
    let source = server.source().await;
    fetch(&source, 0, 3, None).await;

    let mut stream = follow(&source).await;
    assert_eq!(minutes(&take(stream.as_mut(), 3).await), [8, 9, 10]);
    server.close([11]);
    assert_eq!(minutes(&take(stream.as_mut(), 1).await), [11]);
}

#[tokio::test]
async fn a_bar_the_server_stored_and_never_sent_is_read_from_its_history_before_the_next() {
    let server = Server::start().await;
    server.hold(0..=1);
    let source = server.source().await;
    fetch(&source, 0, 1, None).await;
    let mut stream = follow(&source).await;
    // Followed for certain once a bar it was sent has come.
    server.close([2]);
    assert_eq!(minutes(&take(stream.as_mut(), 1).await), [2]);

    // Stored by another writer, and handed to no session.
    server.hold(3..=5);
    server.close([6]);
    let taken = take(stream.as_mut(), 4).await;
    assert_eq!(minutes(&taken), [3, 4, 5, 6]);
    assert_eq!(texts(&taken), texts(&server.held()[3..]));
}

#[tokio::test]
async fn a_session_that_fell_behind_has_its_bars_read_from_the_history_and_ends_for_the_next_to_go_on()
 {
    let keeps_two = LiveLimits {
        queue_frames: 2,
        ..LiveLimits::default()
    };
    let server = Server::within(keeps_two, HistoryLimits::default()).await;
    server.hold(0..=1);
    let source = server.source().await;
    fetch(&source, 0, 1, None).await;
    let mut stream = follow(&source).await;
    server.close([2]);
    assert_eq!(minutes(&take(stream.as_mut(), 1).await), [2]);

    // More bars than the server keeps for a session, closed while the
    // stream is not read.
    server.close(3..=40);
    let taken = take(stream.as_mut(), 38).await;
    assert_eq!(minutes(&taken), (3..=40).collect::<Vec<_>>());
    assert_eq!(texts(&taken), texts(&server.held()[3..]));
    let end = within("end of the stream", stream.next_closed()).await;
    assert_eq!(end.expect("an ordinary end"), None);

    let mut stream = follow(&source).await;
    server.close([41]);
    assert_eq!(minutes(&take(stream.as_mut(), 1).await), [41]);
}

#[tokio::test]
async fn a_market_the_server_stores_no_bars_of_fails_its_stream_as_an_unknown_symbol() {
    let server = Server::start().await;
    server.hold(0..=1);
    let source = server.source().await;
    let unstored = unstored();
    let mut stream = source
        .stream_klines(&unstored.symbol, unstored.interval)
        .await
        .expect("a session");
    let refused = within("refusal", stream.next_closed())
        .await
        .expect_err("refused");
    assert_eq!(refused.kind(), ExchangeErrorKind::UnknownSymbol);
    assert!(
        refused.to_string().contains(&format!(
            "the server stores no bars of {}",
            named(&unstored)
        )),
        "{refused}"
    );
}

#[tokio::test]
async fn a_server_that_stops_fails_the_stream_as_a_failure_that_passes_and_one_that_is_gone_cannot_be_reached()
 {
    let mut server = Server::start().await;
    server.hold(0..=1);
    let source = server.source().await;
    fetch(&source, 0, 1, None).await;
    let mut stream = follow(&source).await;
    server.close([2]);
    assert_eq!(minutes(&take(stream.as_mut(), 1).await), [2]);

    // The server waits for its sessions to close, which the stream does as
    // it reads the server's close.
    let ((), stopped) = tokio::join!(
        server.stop(),
        within("end of the stream", stream.next_closed())
    );
    let stopped = stopped.expect_err("stopped");
    assert_eq!(stopped.kind(), ExchangeErrorKind::Unavailable);
    assert!(
        stopped
            .to_string()
            .contains(&format!("the server at {} is stopping", server.url())),
        "{stopped}"
    );

    // Nothing answers at its address: neither a stream nor a page.
    let market = market();
    let unopened = source
        .stream_klines(&market.symbol, market.interval)
        .await
        .map(drop)
        .expect_err("no server");
    assert_eq!(unopened.kind(), ExchangeErrorKind::Transport);
    let window = request(&market, Some(T), Some(T + 10 * MINUTE), None);
    let unread = source.fetch_klines(&window).await.expect_err("no server");
    assert_eq!(unread.kind(), ExchangeErrorKind::Transport);
}
