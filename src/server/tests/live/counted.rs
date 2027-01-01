//! The sessions a server counts: the ones open and the markets they
//! follow, as they stand, each session that opened, and each that ended
//! under why it did, a refused hello and a slow consumer among them; and
//! the bars handed on, by how long each took.

use super::*;
use crate::server::tests::metrics::sample;

/// What the server over `live` counts, as a scrape reads it.
async fn counts(bed: &Bed, live: &LiveBars) -> String {
    Metrics::new(&idle(&bed.history()), live).render().await
}

fn ended(reason: &str) -> String {
    format!(r#"quantforge_stream_sessions_ended_total{{reason="{reason}"}}"#)
}

/// The counts once `series` reads `value`: a session is counted as ended
/// before its close has gone out, and as closed once it has.
async fn once(bed: &Bed, live: &LiveBars, series: &str, value: u64) -> String {
    within(series, async {
        loop {
            let text = counts(bed, live).await;
            if sample(&text, series) == Some(value) {
                return text;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
}

#[tokio::test]
async fn a_session_is_counted_while_it_is_open_with_the_markets_it_follows() {
    let bed = Bed::new();
    let btc = market(Category::Spot);
    let eth = market_of(VENUE, Category::Spot, "ETHUSDT", Interval::M1);
    // A session follows a market the server stores bars of.
    for stored in [&btc, &eth] {
        bed.store
            .upsert_candles(stored, &[bar(0)])
            .expect("a stored bar");
    }
    let (address, live) = stream(&bed, LiveLimits::default()).await;
    let text = counts(&bed, &live).await;
    assert_eq!(sample(&text, "quantforge_stream_sessions"), Some(0));
    assert_eq!(sample(&text, "quantforge_stream_subscriptions"), Some(0));

    let mut first = Client::open(address).await;
    let mut second = Client::open(address).await;
    first.say(&subscribe(&btc, None)).await;
    first.say(&subscribe(&eth, None)).await;
    second.say(&subscribe(&btc, None)).await;
    first.settled().await;
    second.settled().await;
    let text = counts(&bed, &live).await;
    assert_eq!(sample(&text, "quantforge_stream_sessions"), Some(2));
    // Each session's markets are counted, one that both follow twice.
    assert_eq!(sample(&text, "quantforge_stream_subscriptions"), Some(3));
    let opened = "quantforge_stream_sessions_opened_total";
    assert_eq!(sample(&text, opened), Some(2));

    // A bar handed on is counted by how long it took, once for the market.
    close(&bed, &live, &btc, [1]);
    first.bar().await;
    second.bar().await;
    let text = counts(&bed, &live).await;
    for took in ["ingest_to_publish", "commit_to_publish"] {
        let series = format!("quantforge_{took}_seconds_count");
        assert_eq!(sample(&text, &series), Some(1), "{took}");
    }

    first.socket.close(None).await.expect("a close sent");
    let text = once(&bed, &live, "quantforge_stream_sessions", 1).await;
    assert_eq!(sample(&text, &ended("left")), Some(1));
    assert_eq!(sample(&text, "quantforge_stream_subscriptions"), Some(1));
    assert_eq!(sample(&text, opened), Some(2));
    drop(second);
    let text = once(&bed, &live, &ended("gone"), 1).await;
    assert_eq!(sample(&text, "quantforge_stream_subscriptions"), Some(0));
}

#[tokio::test]
async fn a_session_that_ends_is_counted_under_why_it_ended() {
    let bed = Bed::new();
    let btc = market(Category::Spot);
    bed.store
        .upsert_candles(&btc, &[bar(0)])
        .expect("a stored bar");
    let limits = LiveLimits {
        queue_frames: 2,
        ..LiveLimits::default()
    };
    let (address, live) = stream(&bed, limits).await;

    // A first frame that is no hello: the session never opens.
    let mut refused = Client::connect(address).await;
    refused.say(r#"{"type":"ping","nonce":1}"#).await;
    refused.refused().await;
    assert_eq!(refused.closed().await.0, CloseCode::InvalidRequest);

    // More bars at once than a session's queue holds.
    let mut slow = Client::open(address).await;
    slow.say(&subscribe(&btc, None)).await;
    slow.settled().await;
    close(&bed, &live, &btc, 1..9);
    let closed = loop {
        match slow.next().await {
            Message::Close(Some(close)) => break close,
            Message::Text(_) => {}
            other => panic!("neither a frame nor a close: {other:?}"),
        }
    };
    assert_eq!(
        CloseCode::from_u16(closed.code.into()),
        CloseCode::SlowConsumer
    );
    drop(slow);

    // And a session the server's stop ends.
    let mut told = Client::open(address).await;
    let stopping = {
        let live = live.clone();
        tokio::spawn(async move { live.stop().await })
    };
    assert_eq!(told.closed().await.0, CloseCode::GoingAway);
    within("the stop", stopping).await.expect("the stop's task");

    let text = once(&bed, &live, "quantforge_stream_sessions", 0).await;
    for (reason, sessions) in [
        ("refused", 1),
        ("slow_consumer", 1),
        ("going_away", 1),
        ("left", 0),
        ("gone", 0),
        ("idle", 0),
        ("failed", 0),
    ] {
        assert_eq!(sample(&text, &ended(reason)), Some(sessions), "{reason}");
    }
    let opened = "quantforge_stream_sessions_opened_total";
    assert_eq!(sample(&text, opened), Some(3));
}
