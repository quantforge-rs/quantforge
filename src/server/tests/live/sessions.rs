//! What a session is told beside its bars while it lasts: a subscribe the
//! server cannot serve refused, by its own word or by its store's, a frame
//! it cannot read refused and one it does not know passed over, a ping
//! answered, and the session going on after each.

use std::time::Instant;

use super::*;

/// The open time of the `1m` bar `minutes` after [`T`].
fn at(minutes: i64) -> TimestampMs {
    T + minutes * MINUTE
}

#[tokio::test]
async fn a_subscribe_the_server_cannot_serve_is_refused_and_the_session_goes_on() {
    let bed = Bed::new();
    let btc = market(Category::Spot);
    let eth = market_of(VENUE, Category::Spot, "ETHUSDT", Interval::M1);
    let sol = market_of(VENUE, Category::Spot, "SOLUSDT", Interval::M1);
    for stored in [&btc, &eth, &sol] {
        bed.store
            .upsert_candles(stored, &[bar(0)])
            .expect("a stored bar");
    }
    let limits = LiveLimits {
        max_subscriptions: 2,
        ..LiveLimits::default()
    };
    let (address, live) = stream(&bed, limits).await;
    let mut client = Client::open(address).await;
    let venue = VENUE.as_str();

    // A market not in its canonical form, and one the server holds no bar
    // of: another venue's, another family's, another interval's.
    let lowercase = subscribe(&btc, None).replace("BTCUSDT", "btcusdt");
    let hourly = market_of(VENUE, Category::Spot, "BTCUSDT", Interval::H1);
    let elsewhere = market_of(OTHER_VENUE, Category::Spot, "BTCUSDT", Interval::M1);
    for (frame, code, said) in [
        (
            lowercase,
            ErrorCode::InvalidRequest,
            "symbol \"btcusdt\" is not in its canonical form; write \"BTCUSDT\"".to_string(),
        ),
        (
            subscribe(&btc, Some(1 << 53)),
            ErrorCode::InvalidRequest,
            "resume_from_open_ms 9007199254740992 is not below 2^53 in magnitude".to_string(),
        ),
        (
            subscribe(&hourly, None),
            ErrorCode::NotFound,
            format!("the server stores no bars of {venue} spot BTCUSDT 1h"),
        ),
        (
            subscribe(&market(Category::Inverse), Some(at(0))),
            ErrorCode::NotFound,
            format!("the server stores no bars of {venue} inverse BTCUSDT 1m"),
        ),
        (
            subscribe(&elsewhere, None),
            ErrorCode::NotFound,
            format!(
                "the server stores no bars of {} spot BTCUSDT 1m",
                OTHER_VENUE.as_str()
            ),
        ),
    ] {
        client.say(&frame).await;
        let body = client.refused().await;
        assert_eq!((body.code, body.message), (code, said), "{frame}");
        assert_eq!(body.supported, None);
    }

    // A market it follows already, and one more than a session may follow.
    client.say(&subscribe(&btc, None)).await;
    client.say(&subscribe(&btc, Some(at(0)))).await;
    let body = client.refused().await;
    assert_eq!(
        (body.code, body.message),
        (
            ErrorCode::Conflict,
            format!("the session follows {venue} spot BTCUSDT 1m already")
        )
    );
    client.say(&subscribe(&eth, None)).await;
    client.say(&subscribe(&sol, None)).await;
    let body = client.refused().await;
    assert_eq!(
        (body.code, body.message.as_str()),
        (
            ErrorCode::LimitExceeded,
            "the session follows 2 markets, as many as this server lets one follow; open another \
             session for more"
        )
    );
    // The limit by its name, and the value the session's welcome stated.
    assert_eq!(body.limit, Some(Limit::new(Limit::MAX_SUBSCRIPTIONS, 2)));
    let written = serde_json::to_value(ServerFrame::Error(body)).expect("the frame");
    assert_eq!(
        written["limit"],
        serde_json::json!({"name": "max_subscriptions", "value": 2})
    );
    client.settled().await;

    // None of it ended the session, or its two subscriptions.
    close(&bed, &live, &sol, [1]);
    close(&bed, &live, &eth, [1]);
    close(&bed, &live, &btc, [1]);
    assert_eq!(client.bar().await.1.symbol, "ETHUSDT");
    assert_eq!(client.bar().await.1.symbol, "BTCUSDT");
    client.settled().await;
}

#[tokio::test]
async fn a_store_that_cannot_answer_refuses_the_subscribe_and_keeps_no_subscription() {
    let bed = Bed::new();
    let btc = market(Category::Spot);
    bed.store
        .upsert_candles(&btc, &[bar(0)])
        .expect("a stored bar");
    let busy = Faulty::failing(bed.store.within(Duration::from_secs(2)), || {
        StorageError::Unavailable("busy".to_string())
    });
    let history = History::new(served(busy), HistoryLimits::default());
    let live = LiveBars::new(history.store().clone(), LiveLimits::default());
    let address = start_live(history.clone(), idle(&history), live).await;
    let mut client = Client::open(address).await;
    // Asked twice: the second is told the same, not that the market is
    // followed already.
    for resume in [None, Some(at(0))] {
        client.say(&subscribe(&btc, resume)).await;
        let body = client.refused().await;
        assert_eq!(
            (body.code, body.message.as_str()),
            (
                ErrorCode::Unavailable,
                "the server's store could not answer in time; retry later"
            )
        );
    }
    client.settled().await;
}

// The store's read is held back for longer than a session may be silent.
// The wait is the server's own: it pings the client meanwhile, and reads
// what the client answered before it takes it for gone.
#[tokio::test]
async fn a_client_is_pinged_while_the_store_is_read_and_is_not_taken_for_gone_meanwhile() {
    const IDLE: Duration = Duration::from_millis(1_000);
    let bed = Bed::new();
    let btc = market(Category::Spot);
    bed.store
        .upsert_candles(&btc, &(0..3).map(bar).collect::<Vec<_>>())
        .expect("stored bars");
    let (began, begun) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let held = Faulty::stalling(bed.store.within(Duration::from_secs(2)), began, released);
    let history = History::new(served(held), HistoryLimits::default());
    let limits = LiveLimits {
        ping_interval_ms: 50,
        idle_timeout_ms: 1_000,
        ..LiveLimits::default()
    };
    let live = LiveBars::new(history.store().clone(), limits);
    let address = start_live(history.clone(), idle(&history), live).await;

    let mut client = Client::open(address).await;
    let asked = Instant::now();
    client.say(&subscribe(&btc, Some(at(0)))).await;
    tokio::task::spawn_blocking(move || {
        begun
            .recv_timeout(Duration::from_secs(10))
            .expect("the store's read began")
    })
    .await
    .expect("the wait");

    // Nothing but pings while the read is held, each answered, until the
    // client's last frame the server has read is older than a session may
    // be silent.
    let mut nonce = None;
    while asked.elapsed() < IDLE * 13 / 10 {
        let ServerFrame::Ping(ping) = client.frame().await else {
            panic!("the store's read is held, and something other than a ping came");
        };
        assert!(nonce.is_none_or(|last| ping.nonce == last + 1));
        nonce = Some(ping.nonce);
        client
            .say(&format!(r#"{{"type":"pong","nonce":{}}}"#, ping.nonce))
            .await;
    }

    // Let go, the read answers: the session is open, and the replay comes.
    release.send(()).expect("the read waits to be let go");
    let mut replayed = Vec::new();
    while replayed.len() < 3 {
        match client.frame().await {
            ServerFrame::BarClosed(closed) => replayed.push(closed.bar.open_time_ms),
            ServerFrame::Ping(_) => {}
            other => panic!("neither a bar nor a ping: {other:?}"),
        }
    }
    assert_eq!(replayed, [at(0), at(1), at(2)]);
}

#[tokio::test]
async fn a_frame_the_server_cannot_read_is_refused_and_one_it_does_not_know_passed_over() {
    let bed = Bed::new();
    let (address, _live) = stream(&bed, LiveLimits::default()).await;
    let mut client = Client::open(address).await;

    for (message, said) in [
        ("what", "the message is not a frame: expected value"),
        (
            r#"{"nonce":1}"#,
            "the message is not a frame: missing field `type`",
        ),
        (
            r#"{"type":"subscribe","exchange":"x"}"#,
            "the message is not a frame: missing field `category`",
        ),
        (
            HELLO,
            "the session is open: a hello is a session's first frame alone",
        ),
    ] {
        client.say(message).await;
        let body = client.refused().await;
        assert_eq!(body.code, ErrorCode::InvalidRequest, "{message}");
        assert!(
            body.message.starts_with(said),
            "{message}: {}",
            body.message
        );
    }
    client
        .socket
        .send(Message::Binary(vec![1, 2, 3].into()))
        .await
        .expect("a message sent");
    assert_eq!(
        client.refused().await.message,
        "a frame is a text message holding a JSON object"
    );

    // A frame of a later revision, and a pong no ping asked for: nothing
    // is said of either, and the next ping is answered with its own nonce.
    client
        .say(r#"{"type":"unsubscribe","symbol":"BTCUSDT"}"#)
        .await;
    client.say(r#"{"type":"pong","nonce":99}"#).await;
    client.say(r#"{"type":"ping","nonce":4294967295}"#).await;
    assert_eq!(client.text().await, r#"{"type":"pong","nonce":4294967295}"#);
}
