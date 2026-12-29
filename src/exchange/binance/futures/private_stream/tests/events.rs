//! What comes of the frames an account's stream brings: every event in the
//! order Binance sent it, a duplicate among them; what cannot be read, and
//! an event of another account; a call given up while it waits, or while
//! it reads a frame; a key that is due while frames keep coming; and a
//! symbol the listing lacks.

use std::time::Duration;

use serde_json::json;
use tokio::time::{Instant, sleep, timeout};

use super::stand_in::{BOUND, KEY, Step, Venue};
use super::{ACCOUNT, STILL, changed, next, order, order_id, stream_of};
use crate::ExchangeErrorKind;
use crate::exchange::binance::futures::private_stream::StreamLimits;
use crate::exchange::binance::futures::products::{INVERSE, LINEAR};
use crate::model::futures::{ConnectionChange, PrivateEventKind, StreamLoss, StreamState};
use crate::ports::futures::PrivateEventConnector;

// Nothing is told apart here: a duplicate, or an older word after a newer,
// is its reader's to tell, by Binance's IDs and its times.
#[tokio::test]
async fn events_come_as_binance_sent_them_each_with_its_time_and_a_duplicate_among_them() {
    let venue = Venue::start(vec![vec![
        Step::Send(order("SOLUSDT", 2)),
        Step::Send(order("SOLUSDT", 1)),
        Step::Send(order("SOLUSDT", 2)),
        Step::Hold,
    ]])
    .await;
    let stream = stream_of(&venue, &LINEAR, STILL);
    let before_ms = crate::now_utc_ms();
    changed(&stream, ConnectionChange::Connected).await;
    let mut seen = Vec::new();
    for _ in 0..3 {
        let event = timeout(BOUND, stream.next_event()).await.expect("in time");
        let event = event.expect("an event");
        assert_eq!(event.meta.sequence, None, "binance numbers no event");
        // Received by this machine's clock, and dated by Binance's own.
        assert!(event.meta.received_at_ms >= before_ms);
        let venue_ms = event.meta.venue_time_ms.expect("its own time");
        seen.push((order_id(&event.kind), venue_ms - 1_800_000_020_120));
    }
    let came = [("2", 2), ("1", 1), ("2", 2)].map(|(id, ms)| (id.to_string(), ms));
    assert_eq!(seen, came);
    drop(stream);
    venue.played().await;
}

#[tokio::test]
async fn what_cannot_be_read_fails_the_call_loses_the_connection_and_the_next_waits() {
    let mut hedge = order("SOLUSDT", 5);
    hedge["o"]["ps"] = json!("LONG");
    let venue = Venue::start(vec![
        vec![Step::Text("not an event".to_string()), Step::Hold],
        vec![
            Step::Send(hedge),
            Step::Send(order("SOLUSDT", 6)),
            Step::Hold,
        ],
        vec![Step::Send(order("SOLUSDT", 7)), Step::Hold],
    ])
    .await;
    const WAITS: &[Duration] = &[Duration::from_millis(120)];
    let limits = StreamLimits {
        reopen_after: WAITS,
        steady: Duration::from_secs(3_600),
        ..STILL
    };
    let stream = stream_of(&venue, &LINEAR, limits);
    changed(&stream, ConnectionChange::Connected).await;
    let unread = timeout(BOUND, stream.next_event()).await.expect("in time");
    let error = unread.expect_err("no event");
    assert_eq!(error.kind(), ExchangeErrorKind::InvalidResponse);
    assert!(
        error.to_string().contains("so what it said is not known"),
        "{error}"
    );
    assert_eq!(stream.health().last_loss, Some(StreamLoss::Unreadable));
    let lost = Instant::now();
    changed(&stream, ConnectionChange::Lost).await;
    changed(&stream, ConnectionChange::Restored).await;
    assert!(
        lost.elapsed() >= Duration::from_millis(100),
        "{:?}",
        lost.elapsed()
    );

    // An event of a hedge-mode account: what came after it on the same
    // connection is not handed on, since the account is read back anyway.
    let unread = timeout(BOUND, stream.next_event()).await.expect("in time");
    assert!(
        unread
            .expect_err("hedge mode")
            .to_string()
            .contains("hedge mode")
    );
    changed(&stream, ConnectionChange::Lost).await;
    changed(&stream, ConnectionChange::Restored).await;
    assert_eq!(order_id(&next(&stream).await), "7");
    assert_eq!(stream.health().losses, 2);
    drop(stream);
    venue.played().await;
}

#[tokio::test]
async fn an_event_of_another_account_fails_the_call_and_loses_the_connection() {
    let mut other = order("BTCUSD_PERP", 9);
    other["i"] = json!("FzFz");
    let script = vec![
        Step::Send(order("BTCUSD_PERP", 8)),
        Step::Send(other),
        Step::Hold,
    ];
    let venue = Venue::start(vec![script]).await;
    let stream = stream_of(&venue, &INVERSE, STILL);
    changed(&stream, ConnectionChange::Connected).await;
    assert_eq!(
        order_id(&next(&stream).await),
        "8",
        "its own account's: {ACCOUNT}"
    );
    let refused = timeout(BOUND, stream.next_event()).await.expect("in time");
    let error = refused.expect_err("another account's");
    assert_eq!(error.kind(), ExchangeErrorKind::Unauthorized);
    assert!(
        error
            .to_string()
            .contains("reports the account FzFz, and this route was opened for account SfsR"),
        "{error}"
    );
    changed(&stream, ConnectionChange::Lost).await;
    assert_eq!(stream.health().state, StreamState::Lost);
    drop(stream);
    venue.played().await;
}

#[tokio::test]
async fn a_call_given_up_while_it_waits_loses_no_event() {
    let venue = Venue::start(vec![vec![
        Step::Wait(Duration::from_millis(250)),
        Step::Send(order("SOLUSDT", 11)),
        Step::Send(order("SOLUSDT", 12)),
        Step::Hold,
    ]])
    .await;
    let limits = StreamLimits {
        // Kept every few milliseconds, so that a call is given up while it
        // keeps the key as well as while it reads.
        keep_every: Duration::from_millis(7),
        ..STILL
    };
    let stream = stream_of(&venue, &LINEAR, limits);
    changed(&stream, ConnectionChange::Connected).await;
    let mut seen = Vec::new();
    let started = Instant::now();
    while seen.len() < 2 {
        assert!(started.elapsed() < BOUND, "the events never came: {seen:?}");
        // Each call is dropped after a few milliseconds, wherever it is.
        if let Ok(event) = timeout(Duration::from_millis(3), stream.next_event()).await {
            seen.push(order_id(&event.expect("an event").kind));
        }
    }
    assert_eq!(seen, ["11", "12"]);
    assert!(
        venue.count("PUT /fapi/v1/listenKey") > 0,
        "the key was kept meanwhile"
    );
    assert_eq!(stream.health().losses, 0);
    drop(stream);
    venue.played().await;
}

#[tokio::test]
async fn a_symbol_the_listing_lacks_has_it_read_again_no_sooner_than_it_may_be() {
    let venue = Venue::start(vec![vec![
        Step::Send(order("NEWUSDT", 21)),
        Step::Send(order("SOLUSDT", 22)),
        Step::Wait(Duration::from_millis(200)),
        Step::Send(order("NEWUSDT", 23)),
        Step::Send(order("SOLUSDT", 24)),
        Step::Hold,
    ]])
    .await;
    let limits = StreamLimits {
        listing_again: Duration::from_millis(150),
        ..STILL
    };
    let stream = stream_of(&venue, &LINEAR, limits);
    changed(&stream, ConnectionChange::Connected).await;
    // The listing was read a moment ago, and is not read again for the
    // first of them: what is said of the symbol is passed over.
    assert_eq!(order_id(&next(&stream).await), "22");
    assert_eq!(venue.count("GET /fapi/v1/exchangeInfo"), 1);
    // By the second the venue lists it, and the listing is old enough.
    venue.list("NEWUSDT");
    let listed = next(&stream).await;
    assert_eq!(order_id(&listed), "23");
    let PrivateEventKind::Order(order) = listed else {
        panic!("an order");
    };
    assert_eq!(order.instrument.settle.to_string(), "USDT");
    assert_eq!(order_id(&next(&stream).await), "24");
    assert_eq!(venue.count("GET /fapi/v1/exchangeInfo"), 2);
    assert!(!format!("{:?}", venue.paths()).contains("DELETE"));
    assert!(venue.paths().contains(&format!("GET /private/ws/{KEY}")));
    drop(stream);
    venue.played().await;
}

// An event is dated by when its frame came, which is what a reading of the
// account is held against: a call given up between the frame and the event
// moves neither.
#[tokio::test]
async fn a_frame_a_call_was_given_up_on_is_an_event_as_of_when_the_frame_came() {
    let script = vec![Step::Send(order("NEWUSDT", 31)), Step::Hold];
    let venue = Venue::start(vec![script]).await;
    let limits = StreamLimits {
        listing_again: Duration::ZERO,
        ..STILL
    };
    let stream = stream_of(&venue, &LINEAR, limits);
    changed(&stream, ConnectionChange::Connected).await;
    // The listing lacks the frame's symbol and is read again, which takes
    // longer than the call that took the frame is given.
    venue.slow_listing(BOUND);
    let mut reading = stream.next_event();
    let started = Instant::now();
    while venue.count("GET /fapi/v1/exchangeInfo") < 2 {
        assert!(started.elapsed() < BOUND, "the listing is not read again");
        let early = timeout(Duration::from_millis(5), &mut reading).await;
        assert!(early.is_err(), "no event before the listing answers");
    }
    drop(reading);
    let given_up_ms = crate::now_utc_ms();
    sleep(Duration::from_millis(80)).await;
    venue.list("NEWUSDT");

    let event = timeout(BOUND, stream.next_event()).await.expect("in time");
    let event = event.expect("an event");
    assert_eq!(order_id(&event.kind), "31");
    let received_ms = event.meta.received_at_ms;
    assert!(
        received_ms <= given_up_ms,
        "received {} ms after the call that took the frame was given up",
        received_ms - given_up_ms
    );
    assert_eq!(stream.health().last_event_ms, Some(received_ms));
    assert_eq!(venue.count("GET /fapi/v1/exchangeInfo"), 3);
    drop(stream);
    venue.played().await;
}

// Frames that are there whenever the connection is asked would otherwise
// hold a renewal up for as long as they keep coming, and a key that is not
// kept for an hour ends.
#[tokio::test]
async fn a_key_that_is_due_is_kept_before_the_frames_that_keep_coming_have_all_been_read() {
    const FRAMES: u64 = 64;
    let mut script: Vec<Step> = (1..=FRAMES)
        .map(|id| Step::Send(order("SOLUSDT", id)))
        .collect();
    script.push(Step::Hold);
    let venue = Venue::start(vec![script]).await;
    let limits = StreamLimits {
        keep_every: Duration::from_millis(40),
        ..STILL
    };
    let stream = stream_of(&venue, &LINEAR, limits);
    changed(&stream, ConnectionChange::Connected).await;
    // Nothing is read until the key is due and every frame has come.
    sleep(Duration::from_millis(300)).await;
    let mut kept_by = None;
    for id in 1..=FRAMES {
        assert_eq!(order_id(&next(&stream).await), id.to_string());
        if kept_by.is_none() && venue.count("PUT /fapi/v1/listenKey") > 0 {
            kept_by = Some(id);
        }
    }
    assert!(kept_by.is_some(), "the key waited for every frame");
    assert_eq!(stream.health().losses, 0);
    drop(stream);
    venue.played().await;
}
