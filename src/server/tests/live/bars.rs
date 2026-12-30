//! The bars a session is sent: the same bytes in the same order for every
//! session of a market, a resume's replay taken up by the bars that close
//! after it with none twice and none missing, and a notice of every bar
//! that does not go.

use super::*;

/// The open time of the `1m` bar `minutes` after [`T`].
fn at(minutes: i64) -> TimestampMs {
    T + minutes * MINUTE
}

/// Checks that `bars` are one market's, each the bar after the one before
/// it, from the bar `first` minutes after [`T`] on.
fn assert_continuous(bars: &[BarClosed], first: i64) {
    let mut expected = at(first);
    for closed in bars {
        assert_eq!(closed.exchange, VENUE.as_str());
        assert_eq!(
            (
                closed.category.as_str(),
                closed.symbol.as_str(),
                closed.interval.as_str()
            ),
            ("spot", "BTCUSDT", "1m")
        );
        assert_eq!(closed.bar.open_time_ms, expected, "a bar out of its turn");
        assert_eq!(closed.bar.close_time_ms, expected + MINUTE - 1);
        expected += MINUTE;
    }
}

#[tokio::test]
async fn two_sessions_of_a_market_are_sent_the_same_bars_in_the_same_order() {
    let bed = Bed::new();
    let btc = market(Category::Spot);
    bed.store
        .upsert_candles(&btc, &(0..5).map(bar).collect::<Vec<_>>())
        .expect("stored bars");
    let (address, live) = stream(&bed, LiveLimits::default()).await;

    // One follows from the next bar on; the other takes up from bar 3.
    let mut tails = Client::open(address).await;
    tails.say(&subscribe(&btc, None)).await;
    let mut resumes = Client::open(address).await;
    resumes.say(&subscribe(&btc, Some(at(3)))).await;
    let mut replayed = Vec::new();
    for _ in 3..5 {
        let (text, closed) = resumes.bar().await;
        assert_eq!(closed.ingest_ms, None, "a stored bar's arrival is not kept");
        assert!(!text.contains("ingest_ms"), "{text}");
        replayed.push(closed);
    }
    tails.settled().await;
    resumes.settled().await;

    close(&bed, &live, &btc, 5..25);
    let (mut tailed, mut resumed) = (Vec::new(), Vec::new());
    for _ in 5..25 {
        tailed.push(tails.bar().await);
        resumed.push(resumes.bar().await);
    }
    // Nothing else was sent to either.
    tails.settled().await;
    resumes.settled().await;

    // The same bytes, bar for bar.
    let texts = |bars: &[(String, BarClosed)]| -> Vec<String> {
        bars.iter().map(|(text, _)| text.clone()).collect()
    };
    assert_eq!(texts(&tailed), texts(&resumed));
    // Each bar the one after the last, across the replay's end too.
    let tailed: Vec<BarClosed> = tailed.into_iter().map(|(_, closed)| closed).collect();
    assert_continuous(&tailed, 5);
    replayed.extend(resumed.into_iter().map(|(_, closed)| closed));
    assert_continuous(&replayed, 3);
    assert_eq!(replayed.len(), 22);

    // A bar as it closed carries when the server took it in, and every
    // digit the store holds.
    let last = tailed.last().expect("a bar");
    let stored = bar(24);
    assert_eq!(last.ingest_ms, Some(stored.close_time_ms + 250));
    assert_eq!(last.bar.close.to_string(), "124.50");
    assert_eq!(last.bar.volume.to_string(), "0.50000000");
    assert_eq!(last.bar.trades, Some(7));
}

// Bars close while sessions subscribe: each session's store read and the
// bars handed to it overlap, wherever it comes in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_that_resumes_while_bars_close_is_sent_each_bar_once() {
    const BARS: i64 = 48;
    let bed = Arc::new(Bed::new());
    let btc = market(Category::Spot);
    bed.store
        .upsert_candles(&btc, &(0..10).map(bar).collect::<Vec<_>>())
        .expect("stored bars");
    let (address, live) = stream(&bed, LiveLimits::default()).await;

    let closing = {
        let (bed, live, btc) = (bed.clone(), live.clone(), btc.clone());
        tokio::spawn(async move {
            for minute in 10..BARS {
                close(&bed, &live, &btc, [minute]);
                tokio::task::yield_now().await;
            }
        })
    };
    let mut sessions = Vec::new();
    for late in 0..6 {
        let btc = btc.clone();
        sessions.push(tokio::spawn(async move {
            // Each comes in a little later than the one before.
            tokio::time::sleep(Duration::from_millis(late * 7)).await;
            let mut client = Client::open(address).await;
            client.say(&subscribe(&btc, Some(at(0)))).await;
            let mut texts = Vec::new();
            let mut bars = Vec::new();
            while bars.len() < BARS as usize {
                let (text, closed) = client.bar().await;
                texts.push(text);
                bars.push(closed);
            }
            (texts, bars)
        }));
    }
    // Each bar is a write of its own to the store's file, which takes its
    // time on a busy machine: the wait is bounded, and by more than most.
    tokio::time::timeout(Duration::from_secs(60), closing)
        .await
        .expect("every bar closed within a minute")
        .expect("the bars' task");
    let mut all = Vec::new();
    for session in sessions {
        let (texts, bars) = within("every bar of a session", session)
            .await
            .expect("a session's task");
        // Every bar from the first, none twice, none missing, none noticed
        // as a gap: a notice is no bar, and would have failed the read.
        assert_continuous(&bars, 0);
        all.push((texts, bars));
    }
    // Wherever a session's replay ended, the bars after it are the ones
    // every session was sent: only whether a bar was replayed can differ.
    let (first_texts, first_bars) = &all[0];
    for (texts, bars) in &all[1..] {
        for index in 0..BARS as usize {
            let both_live =
                first_bars[index].ingest_ms.is_some() && bars[index].ingest_ms.is_some();
            if both_live {
                assert_eq!(first_texts[index], texts[index]);
            }
            assert_eq!(first_bars[index].bar, bars[index].bar);
        }
    }
}

// The overlap made certain: the store's read is held back until a bar has
// been stored and handed on, so that the bar reaches the session both ways.
#[tokio::test]
async fn a_bar_that_closes_while_a_resume_reads_the_store_is_sent_once() {
    let bed = Bed::new();
    let btc = market(Category::Spot);
    bed.store
        .upsert_candles(&btc, &(0..3).map(bar).collect::<Vec<_>>())
        .expect("stored bars");
    let (began, begun) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let held = Faulty::stalling(bed.store.within(Duration::from_secs(2)), began, released);
    let history = History::new(served(held), HistoryLimits::default());
    let live = LiveBars::new(history.store().clone(), LiveLimits::default());
    let address = start_live(history.clone(), idle(&history), live.clone()).await;

    let mut client = Client::open(address).await;
    client.say(&subscribe(&btc, Some(at(0)))).await;
    // The read has begun, and waits: the session follows its market
    // already, before the store has told it anything.
    tokio::task::spawn_blocking(move || {
        begun
            .recv_timeout(Duration::from_secs(10))
            .expect("the store's read began")
    })
    .await
    .expect("the wait");
    assert_eq!(live.followers(&btc), 1);

    // Bar 3 closes now: it waits in the session's queue, and the read,
    // once let go, finds it in the store as well. Bar 4 closes after the
    // read, and reaches the session by its queue alone.
    close(&bed, &live, &btc, [3]);
    release.send(()).expect("the read waits to be let go");
    let mut bars = Vec::new();
    for _ in 0..4 {
        let (_, closed) = client.bar().await;
        assert_eq!(closed.ingest_ms, None, "the first four are replayed");
        bars.push(closed);
    }
    close(&bed, &live, &btc, [4]);
    let (_, last) = client.bar().await;
    assert!(last.ingest_ms.is_some(), "the fifth closed as it was sent");
    bars.push(last);
    // Each once and in order, and nothing after them: bar 3 is not sent
    // again from the queue.
    assert_continuous(&bars, 0);
    client.settled().await;
}

// A replay goes a bar at a time: the client is heard between two of them.
#[tokio::test]
async fn a_ping_sent_while_a_replay_goes_out_is_answered_before_the_replay_ends() {
    const BARS: i64 = 400;
    let bed = Bed::new();
    let btc = market(Category::Spot);
    bed.store
        .upsert_candles(&btc, &(0..BARS).map(bar).collect::<Vec<_>>())
        .expect("stored bars");
    let (address, _live) = stream(&bed, LiveLimits::default()).await;
    let mut client = Client::open(address).await;
    // Both are sent before anything of the replay is read.
    client.say(&subscribe(&btc, Some(at(0)))).await;
    client.say(r#"{"type":"ping","nonce":9}"#).await;

    let (mut bars, mut answered_after) = (Vec::new(), None);
    while bars.len() < BARS as usize || answered_after.is_none() {
        match client.frame().await {
            ServerFrame::BarClosed(closed) => bars.push(closed),
            ServerFrame::Pong(pong) => {
                assert_eq!(pong.nonce, 9);
                answered_after = Some(bars.len());
            }
            other => panic!("neither a bar nor the pong: {other:?}"),
        }
    }
    assert_continuous(&bars, 0);
    let answered_after = answered_after.expect("the pong");
    assert!(
        answered_after < BARS as usize,
        "the ping went unanswered until every bar of the replay was sent"
    );
}

#[tokio::test]
async fn a_resume_reaches_back_as_far_as_the_server_replays_and_names_the_bars_before() {
    let bed = Bed::new();
    let btc = market(Category::Spot);
    bed.store
        .upsert_candles(&btc, &(0..10).map(bar).collect::<Vec<_>>())
        .expect("stored bars");
    let limits = LiveLimits {
        max_resume_bars: 4,
        ..LiveLimits::default()
    };
    let (address, live) = stream(&bed, limits).await;
    let mut client = Client::open(address).await;
    // From half a minute into bar 1: bar 2 is the first it asks for.
    client.say(&subscribe(&btc, Some(at(1) + 30_000))).await;
    assert_eq!(
        client.gap().await,
        GapNotice {
            exchange: VENUE.as_str().to_string(),
            category: "spot".to_string(),
            symbol: "BTCUSDT".to_string(),
            interval: "1m".to_string(),
            first_open_ms: at(2),
            last_open_ms: at(5),
            reason: GapReason::BeyondResume,
        }
    );
    let mut bars = Vec::new();
    for _ in 6..10 {
        bars.push(client.bar().await.1);
    }
    client.settled().await;
    // The bars that close from then on follow the replay.
    close(&bed, &live, &btc, 10..12);
    for _ in 10..12 {
        bars.push(client.bar().await.1);
    }
    assert_continuous(&bars, 6);
}

#[tokio::test]
async fn a_bar_the_server_does_not_hold_is_named_before_the_bar_after_it() {
    let bed = Bed::new();
    let btc = market(Category::Spot);
    let held: Vec<Candle> = [2, 3, 6, 7].into_iter().map(bar).collect();
    bed.store.upsert_candles(&btc, &held).expect("stored bars");
    let (address, live) = stream(&bed, LiveLimits::default()).await;
    let mut client = Client::open(address).await;
    client.say(&subscribe(&btc, Some(at(0)))).await;

    let no_data = |first: i64, last: i64| GapNotice {
        exchange: VENUE.as_str().to_string(),
        category: "spot".to_string(),
        symbol: "BTCUSDT".to_string(),
        interval: "1m".to_string(),
        first_open_ms: at(first),
        last_open_ms: at(last),
        reason: GapReason::NoData,
    };
    // Before the first bar stored, and between two of them.
    assert_eq!(client.gap().await, no_data(0, 1));
    assert_eq!(client.bar().await.1.bar.open_time_ms, at(2));
    assert_eq!(client.bar().await.1.bar.open_time_ms, at(3));
    assert_eq!(client.gap().await, no_data(4, 5));
    assert_eq!(client.bar().await.1.bar.open_time_ms, at(6));
    assert_eq!(client.bar().await.1.bar.open_time_ms, at(7));
    client.settled().await;

    // And between the last bar stored and the next that closes.
    close(&bed, &live, &btc, [10]);
    assert_eq!(client.gap().await, no_data(8, 9));
    assert_eq!(client.bar().await.1.bar.open_time_ms, at(10));
    close(&bed, &live, &btc, [11]);
    assert_eq!(client.bar().await.1.bar.open_time_ms, at(11));
    client.settled().await;
}

#[tokio::test]
async fn a_session_is_sent_the_bars_of_the_markets_it_follows_and_no_other() {
    let bed = Bed::new();
    let btc = market(Category::Spot);
    let eth = market_of(VENUE, Category::Spot, "ETHUSDT", Interval::M1);
    let perpetual = market(Category::Linear);
    for followed in [&btc, &eth, &perpetual] {
        bed.store
            .upsert_candles(followed, &[bar(0)])
            .expect("a stored bar");
    }
    let (address, live) = stream(&bed, LiveLimits::default()).await;
    let mut client = Client::open(address).await;
    // From after the newest stored bar: nothing to replay.
    client.say(&subscribe(&btc, Some(at(1)))).await;
    client.say(&subscribe(&perpetual, None)).await;
    client.settled().await;

    close(&bed, &live, &eth, [1]);
    close(&bed, &live, &perpetual, [1]);
    close(&bed, &live, &btc, [1]);
    let (_, first) = client.bar().await;
    let (_, second) = client.bar().await;
    assert_eq!(
        (first.category.as_str(), first.symbol.as_str()),
        ("linear", "BTCUSDT")
    );
    assert_eq!(
        (second.category.as_str(), second.symbol.as_str()),
        ("spot", "BTCUSDT")
    );
    client.settled().await;
}
