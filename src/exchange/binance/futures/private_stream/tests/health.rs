//! How long the next connection waits after one that did not last, what
//! a stream says of its own health, how long a connection may stay silent
//! while its key is kept, and that no key is asked for before the account
//! is confirmed.

use super::*;

// A connection that did not last counts as one that failed: a venue that
// takes a connection and drops it is not asked again at once, each time.
#[tokio::test]
async fn a_connection_that_does_not_last_has_the_next_wait_and_one_that_held_has_not() {
    let venue = Venue::start(vec![Vec::new(), Vec::new(), vec![Step::Hold]]).await;
    const WAITS: &[Duration] = &[Duration::from_millis(150)];
    let limits = StreamLimits {
        reopen_after: WAITS,
        steady: Duration::from_secs(3_600),
        ..STILL
    };
    let stream = stream_of(&venue, &LINEAR, limits);
    changed(&stream, ConnectionChange::Connected).await;
    changed(&stream, ConnectionChange::Lost).await;
    let lost = Instant::now();
    changed(&stream, ConnectionChange::Restored).await;
    assert!(
        lost.elapsed() >= Duration::from_millis(150),
        "{:?}",
        lost.elapsed()
    );
    changed(&stream, ConnectionChange::Lost).await;
    let lost = Instant::now();
    changed(&stream, ConnectionChange::Restored).await;
    assert!(
        lost.elapsed() >= Duration::from_millis(150),
        "{:?}",
        lost.elapsed()
    );
    drop(stream);
    venue.played().await;

    let venue = Venue::start(vec![Vec::new(), vec![Step::Hold]]).await;
    let held = StreamLimits {
        steady: Duration::ZERO,
        ..limits
    };
    let stream = stream_of(&venue, &LINEAR, held);
    changed(&stream, ConnectionChange::Connected).await;
    changed(&stream, ConnectionChange::Lost).await;
    // No wait is set for the next: how long opening it takes is the
    // machine's to say.
    let not_before = stream.state.lock().await.not_before;
    assert!(not_before <= Instant::now(), "opened again at once");
    changed(&stream, ConnectionChange::Restored).await;
    drop(stream);
    venue.played().await;
}

#[tokio::test]
async fn the_stream_is_stale_until_it_is_up_once_it_is_lost_and_where_nothing_comes() {
    let venue = Venue::start(vec![
        vec![
            Step::Wait(Duration::from_millis(150)),
            Step::Ping,
            Step::Hold,
        ],
        vec![Step::Hold],
    ])
    .await;
    let limits = StreamLimits {
        socket: Limits {
            lifetime: Duration::from_millis(700),
            ..STILL.socket
        },
        ..STILL
    };
    let stream = stream_of(&venue, &LINEAR, limits);
    let quiet_ms = 150;
    let stale = |health: StreamHealth| health.is_stale(now_utc_ms(), quiet_ms);
    assert!(stale(stream.health()), "no connection yet");
    changed(&stream, ConnectionChange::Connected).await;
    assert!(!stale(stream.health()), "just opened");
    // Read on while nothing of the account comes: a ping says it lives.
    let reading = timeout(Duration::from_millis(200), stream.next_event()).await;
    assert!(reading.is_err(), "no event yet");
    assert!(!stale(stream.health()), "a ping came");
    sleep(Duration::from_millis(300)).await;
    assert!(stale(stream.health()), "nothing came for longer than that");
    changed(&stream, ConnectionChange::Lost).await;
    assert!(stale(stream.health()), "lost");
    changed(&stream, ConnectionChange::Restored).await;
    assert!(!stale(stream.health()));
    drop(stream);
    venue.played().await;
}

// The silence is the connection's own, counted from when something last
// came on it: a read given up so that the key is kept, as one is each time
// the key is due, does not start it anew.
#[tokio::test]
async fn a_connection_is_silent_from_when_something_last_came_though_its_key_is_kept_since() {
    let venue = Venue::start(vec![
        vec![Step::Send(order("SOLUSDT", 41)), Step::Hold],
        vec![Step::Hold],
    ])
    .await;
    let limits = StreamLimits {
        socket: Limits {
            silence: Duration::from_millis(1_000),
            ..STILL.socket
        },
        // Kept several times within one silence, each a read given up.
        keep_every: Duration::from_millis(100),
        ..STILL
    };
    let stream = stream_of(&venue, &LINEAR, limits);
    changed(&stream, ConnectionChange::Connected).await;
    assert_eq!(order_id(&next(&stream).await), "41");
    let heard = Instant::now();
    changed(&stream, ConnectionChange::Lost).await;
    // Long before the venue's own end gives up a connection it holds.
    assert!(heard.elapsed() < BOUND / 2, "{:?}", heard.elapsed());
    assert_eq!(stream.health().last_loss, Some(StreamLoss::Broken));
    let kept = venue.count("PUT /fapi/v1/listenKey");
    assert!(kept >= 1, "the key was kept {kept} times before the loss");
    changed(&stream, ConnectionChange::Restored).await;
    drop(stream);
    venue.played().await;
}

#[tokio::test]
async fn no_key_is_asked_for_before_the_account_is_confirmed_and_none_is_ever_shown() {
    let venue = Venue::start(vec![vec![Step::Hold]]).await;
    let unproved = played(&LINEAR, &venue.url).signing_with(credentials(API_KEY));
    let events = unproved.on(crate::exchange::Lane::Protective).events;
    let error = timeout(BOUND, events.next_event()).await.expect("in time");
    let error = error.expect_err("an unproved account");
    assert_eq!(error.kind(), ExchangeErrorKind::InvalidRequest, "{error}");
    assert!(
        error.to_string().contains(
            "no request for a stream's key goes to binance's usd-m futures before the account \
             behind the credentials is confirmed to be the profile's"
        ),
        "{error}"
    );
    assert_eq!(venue.paths(), ["GET /fapi/v1/exchangeInfo"]);

    let stream = stream_of(&venue, &LINEAR, STILL);
    changed(&stream, ConnectionChange::Connected).await;
    let shown = format!("{stream:?}");
    assert!(
        shown.starts_with("LinePrivateStream { line: BinanceLinear"),
        "{shown}"
    );
    assert!(!shown.contains(KEY) && !shown.contains(API_KEY), "{shown}");
    drop(stream);
    venue.played().await;
}
