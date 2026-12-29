//! An account's stream against a line played on this machine: the listing
//! and the key asked for and the stream opened on the line's own route, the
//! key kept, a connection rotated, lost and opened again within its waits,
//! and what the health reading says of each. `events` has what comes of the
//! frames themselves.

mod events;
mod health;
pub(crate) mod stand_in;

use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::{Instant, sleep, timeout};

use self::stand_in::{BOUND, KEY, Step, Venue};
use super::super::super::socket::Limits;
use super::super::client::tests::{played, trading};
use super::super::products::{INVERSE, LINEAR, Line};
use super::{LinePrivateStream, StreamLimits};
use crate::exchange::futures::FuturesLine;
use crate::exchange::futures::tests::{API_KEY, credentials};
use crate::model::futures::{
    ConnectionChange, PrivateEventKind, StreamHealth, StreamLoss, StreamState,
};
use crate::ports::futures::PrivateEventConnector;
use crate::{ExchangeErrorKind, now_utc_ms};

/// Limits under which nothing happens by itself within a test: each test
/// shortens the one it is about.
const STILL: StreamLimits = StreamLimits {
    socket: Limits {
        lifetime: Duration::from_secs(3_600),
        silence: Duration::from_secs(30),
    },
    key_held: Duration::from_secs(3_600),
    keep_every: Duration::from_secs(3_600),
    keep_again: Duration::from_secs(3_600),
    reopen_after: &[Duration::ZERO],
    steady: Duration::ZERO,
    listing_kept: Duration::from_secs(3_600),
    listing_again: Duration::from_secs(3_600),
};

/// The account every test's route was opened for.
const ACCOUNT: &str = "SfsR";

/// A wait no test sits through.
const LONG: &[Duration] = &[Duration::from_secs(5)];

fn stream_of(venue: &Venue, line: &'static Line, limits: StreamLimits) -> LinePrivateStream {
    LinePrivateStream::within(trading(line, &venue.url, ACCOUNT), limits)
}

async fn next(stream: &LinePrivateStream) -> PrivateEventKind {
    let event = timeout(BOUND, stream.next_event()).await.expect("in time");
    event.expect("an event").kind
}

/// The next event, which must be this change of the connection.
async fn changed(stream: &LinePrivateStream, change: ConnectionChange) {
    assert_eq!(next(stream).await, PrivateEventKind::Connection(change));
}

/// An order of `symbol` as it was taken, numbered `id`.
fn order(symbol: &str, id: u64) -> Value {
    json!({
        "e": "ORDER_TRADE_UPDATE", "E": 1_800_000_020_120_i64 + i64::try_from(id).expect("an id"),
        "T": 1_800_000_020_118_i64, "i": ACCOUNT,
        "o": {
            "s": symbol, "c": format!("web_{id}"), "S": "BUY", "o": "MARKET", "q": "4",
            "ap": "0", "x": "NEW", "X": "NEW", "i": id, "l": "0", "z": "0", "L": "0",
            "T": 1_800_000_020_118_i64, "t": 0, "R": false, "ps": "BOTH", "rp": "0"
        }
    })
}

/// The number of the order `event` is of.
fn order_id(event: &PrivateEventKind) -> String {
    match event {
        PrivateEventKind::Order(order) => order.venue_order_id.to_string(),
        other => panic!("an order, not {other:?}"),
    }
}

#[tokio::test]
async fn a_stream_asks_for_the_listing_and_the_key_and_opens_on_its_lines_own_route() {
    for (line, symbol, asked) in [
        (
            &LINEAR,
            "SOLUSDT",
            [
                "GET /fapi/v1/exchangeInfo".to_string(),
                "POST /fapi/v1/listenKey".to_string(),
                format!("GET /private/ws/{KEY}"),
            ],
        ),
        (
            &INVERSE,
            "BTCUSD_PERP",
            [
                "GET /dapi/v1/exchangeInfo".to_string(),
                "POST /dapi/v1/listenKey".to_string(),
                format!("GET /ws/{KEY}"),
            ],
        ),
    ] {
        let venue = Venue::start(vec![vec![Step::Send(order(symbol, 7)), Step::Hold]]).await;
        let stream = stream_of(&venue, line, STILL);
        assert_eq!(stream.health().state, StreamState::Unopened);
        assert!(
            venue.asked().is_empty(),
            "nothing is asked before it is read"
        );

        let before_ms = now_utc_ms();
        changed(&stream, ConnectionChange::Connected).await;
        assert_eq!(order_id(&next(&stream).await), "7");
        assert_eq!(venue.paths(), asked);
        let [listing, key, upgrade] = venue.asked().try_into().expect("three requests");
        // The listing is public; the key goes with the API key and with no
        // signature, timestamp or other parameter; the stream with neither.
        assert!(listing.api_key.is_empty() && listing.query.is_empty());
        assert_eq!((key.api_key.as_str(), key.query.as_str()), (API_KEY, ""));
        assert!(upgrade.api_key.is_empty() && upgrade.query.is_empty());

        let health = stream.health();
        assert_eq!(health.state, StreamState::Connected);
        assert!(health.since_ms >= before_ms);
        assert!(health.last_event_ms.is_some() && health.last_frame_ms.is_some());
        let held_ms = health.subscription_until_ms.expect("the key's hour");
        assert!(held_ms >= before_ms + 3_600_000);
        assert_eq!((health.losses, health.last_loss), (0, None));
        drop(stream);
        venue.played().await;
    }
}

#[tokio::test]
async fn the_key_is_kept_while_the_connection_is_up_and_a_renewal_that_fails_is_tried_again() {
    let venue = Venue::start(vec![vec![Step::Hold]]).await;
    let limits = StreamLimits {
        keep_every: Duration::from_millis(60),
        keep_again: Duration::from_millis(20),
        ..STILL
    };
    let stream = stream_of(&venue, &LINEAR, limits);
    changed(&stream, ConnectionChange::Connected).await;
    let first_ms = stream.health().subscription_until_ms.expect("its hour");
    // The first renewal is refused, and is tried again a while later;
    // nothing of it is an event or a loss.
    venue.answer_key(401, json!({ "code": -2015, "msg": "Invalid API-key." }));
    let waiting = timeout(Duration::from_millis(600), stream.next_event()).await;
    assert!(waiting.is_err(), "no event comes of a renewal");
    let kept = venue.count("PUT /fapi/v1/listenKey");
    assert!(kept >= 3, "the key was kept {kept} times");
    let health = stream.health();
    assert_eq!((health.state, health.losses), (StreamState::Connected, 0));
    assert!(health.subscription_until_ms.expect("its hour") > first_ms);
    let renewal = venue
        .asked()
        .into_iter()
        .find(|asked| asked.method == "PUT");
    let renewal = renewal.expect("a renewal");
    assert_eq!(
        (renewal.api_key.as_str(), renewal.query.as_str()),
        (API_KEY, "")
    );
    // The key is the account's, and whoever else follows the account holds
    // the same one: it is never closed.
    assert_eq!(venue.count("DELETE /fapi/v1/listenKey"), 0);
    drop(stream);
    venue.played().await;
}

#[tokio::test]
async fn a_key_binance_no_longer_holds_loses_the_connection_and_the_next_asks_anew() {
    let expired = json!({ "e": "listenKeyExpired", "E": 1_736_996_475_556_i64, "listenKey": KEY });
    let venue = Venue::start(vec![
        // Binance says the key has ended.
        vec![Step::Send(expired), Step::Hold],
        // Binance refuses to keep a key it does not hold.
        vec![Step::Hold],
        // The key could not be kept before its hour ended.
        vec![Step::Hold],
    ])
    .await;
    let limits = StreamLimits {
        keep_every: Duration::from_millis(80),
        keep_again: Duration::from_millis(10),
        key_held: Duration::from_millis(200),
        ..STILL
    };
    let stream = stream_of(&venue, &LINEAR, limits);
    changed(&stream, ConnectionChange::Connected).await;
    changed(&stream, ConnectionChange::Lost).await;
    assert_eq!(stream.health().state, StreamState::Lost);
    assert_eq!(stream.health().subscription_until_ms, None);
    changed(&stream, ConnectionChange::Restored).await;

    venue.answer_key(
        400,
        json!({ "code": -1125, "msg": "This listenKey does not exist." }),
    );
    changed(&stream, ConnectionChange::Lost).await;
    changed(&stream, ConnectionChange::Restored).await;

    for _ in 0..200 {
        venue.answer_key(401, json!({ "code": -2015, "msg": "Invalid API-key." }));
    }
    changed(&stream, ConnectionChange::Lost).await;
    let health = stream.health();
    assert_eq!(health.last_loss, Some(StreamLoss::SubscriptionEnded));
    assert_eq!(health.losses, 3);
    assert!(venue.count("PUT /fapi/v1/listenKey") >= 3);
    drop(stream);
    assert_eq!(venue.count("POST /fapi/v1/listenKey"), 3);
    venue.played().await;
}

#[tokio::test]
async fn a_connection_is_rotated_before_binance_would_end_it_and_the_next_opened_at_once() {
    let venue = Venue::start(vec![
        vec![Step::Send(order("SOLUSDT", 1)), Step::Hold],
        vec![Step::Send(order("SOLUSDT", 2)), Step::Hold],
    ])
    .await;
    let limits = StreamLimits {
        socket: Limits {
            lifetime: Duration::from_millis(250),
            ..STILL.socket
        },
        // A wait would show, were a rotation taken for a connection that
        // did not last.
        reopen_after: LONG,
        steady: Duration::from_secs(3_600),
        ..STILL
    };
    let stream = stream_of(&venue, &LINEAR, limits);
    changed(&stream, ConnectionChange::Connected).await;
    assert_eq!(order_id(&next(&stream).await), "1");
    changed(&stream, ConnectionChange::Lost).await;
    assert_eq!(stream.health().last_loss, Some(StreamLoss::Rotation));
    let not_before = stream.state.lock().await.not_before;
    assert!(not_before <= Instant::now(), "opened at once");
    changed(&stream, ConnectionChange::Restored).await;
    assert_eq!(order_id(&next(&stream).await), "2");
    assert_eq!(
        venue.count("POST /fapi/v1/listenKey"),
        2,
        "the key is asked again"
    );
    drop(stream);
    venue.played().await;
}

#[tokio::test]
async fn a_connection_that_closes_breaks_off_or_falls_silent_is_lost_and_opened_again() {
    let venue = Venue::start(vec![
        vec![Step::Close],
        // A script that ends breaks its connection off.
        vec![Step::Send(order("SOLUSDT", 3))],
        // Pings alone keep a connection, and then nothing comes.
        vec![
            Step::Wait(Duration::from_millis(120)),
            Step::Ping,
            Step::Wait(Duration::from_millis(120)),
            Step::Ping,
            Step::Hold,
        ],
        vec![Step::Hold],
    ])
    .await;
    let limits = StreamLimits {
        socket: Limits {
            silence: Duration::from_millis(200),
            ..STILL.socket
        },
        ..STILL
    };
    let stream = stream_of(&venue, &LINEAR, limits);
    changed(&stream, ConnectionChange::Connected).await;
    changed(&stream, ConnectionChange::Lost).await;
    assert_eq!(stream.health().last_loss, Some(StreamLoss::Closed));
    changed(&stream, ConnectionChange::Restored).await;
    assert_eq!(order_id(&next(&stream).await), "3");
    changed(&stream, ConnectionChange::Lost).await;
    assert_eq!(stream.health().last_loss, Some(StreamLoss::Broken));

    changed(&stream, ConnectionChange::Restored).await;
    let up = Instant::now();
    let opened_ms = stream.health().since_ms;
    changed(&stream, ConnectionChange::Lost).await;
    // Two pings, 120 ms apart, kept it past its 200 ms of silence.
    assert!(
        up.elapsed() >= Duration::from_millis(400),
        "{:?}",
        up.elapsed()
    );
    let health = stream.health();
    assert_eq!(health.last_loss, Some(StreamLoss::Broken));
    assert!(health.last_frame_ms.expect("a ping") > opened_ms);
    changed(&stream, ConnectionChange::Restored).await;
    drop(stream);
    venue.played().await;
}

#[tokio::test]
async fn a_connection_that_cannot_be_opened_is_one_failed_attempt_a_call_and_each_waits_longer() {
    // No script: the stream host refuses every connection.
    let venue = Venue::start(Vec::new()).await;
    const WAITS: &[Duration] = &[Duration::from_millis(100), Duration::from_millis(250)];
    let limits = StreamLimits {
        reopen_after: WAITS,
        ..STILL
    };
    let stream = stream_of(&venue, &LINEAR, limits);
    let attempt = async || {
        let started = Instant::now();
        let failed = timeout(BOUND, stream.next_event()).await.expect("in time");
        let error = failed.expect_err("no connection");
        assert!(
            error
                .to_string()
                .contains("refused to open its usd-m futures account stream")
        );
        assert!(!error.to_string().contains(KEY), "{error}");
        started.elapsed()
    };
    // Nothing holds the first attempt back: no wait is set before one has
    // failed. How long an attempt itself takes is the machine's to say.
    let not_before = stream.state.lock().await.not_before;
    assert!(not_before <= Instant::now(), "the first goes at once");
    attempt().await;
    assert!(attempt().await >= Duration::from_millis(100));
    // From the last wait on, every attempt waits that long.
    assert!(attempt().await >= Duration::from_millis(250));
    assert!(attempt().await >= Duration::from_millis(250));
    assert_eq!(
        venue.count("POST /fapi/v1/listenKey"),
        4,
        "one attempt a call"
    );
    assert_eq!(stream.health().state, StreamState::Unopened);

    venue.connect(vec![Step::Hold]);
    changed(&stream, ConnectionChange::Connected).await;
    drop(stream);
    venue.played().await;
}
