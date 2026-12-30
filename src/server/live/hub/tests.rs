//! A bar's frame written once and handed to every follower as the same
//! bytes, a market's bars each handed on once and in order, a full queue
//! that loses its bars without holding the publisher up, and the followers
//! and names that are let go.

use rust_decimal::Decimal;
use tokio::sync::mpsc::{self, Receiver};

use super::*;
use crate::model::{Category, ExchangeId, Interval, Symbol, Venue};
use crate::protocol::stream::Bar;

/// 2026-10-20T00:00:00Z.
const T: TimestampMs = 1_792_454_400_000;
const MINUTE: TimestampMs = 60_000;

impl Hub {
    /// How many sessions follow `market`.
    pub(in crate::server) fn followers(&self, market: &MarketId) -> usize {
        self.markets()
            .get(market)
            .map_or(0, |followed| followed.followers.len())
    }

    /// How many markets the hub keeps.
    fn kept(&self) -> usize {
        self.markets().len()
    }
}

fn market(symbol: &str) -> MarketId {
    MarketId::new(
        ExchangeId::from_parts(Venue::ALL[0], Category::Spot),
        Symbol::new(symbol).expect("a symbol"),
        Interval::M1,
    )
}

/// The `1m` bar that opens `minutes` after [`T`].
fn candle(minutes: i64) -> Candle {
    let price = Decimal::from_str_exact("67015.50000000").expect("a price");
    let open_time_ms = T + minutes * MINUTE;
    Candle {
        open_time_ms,
        close_time_ms: open_time_ms + MINUTE - 1,
        open: price,
        high: price,
        low: price,
        close: price,
        volume: Decimal::from_str_exact("12.04510000").expect("a volume"),
        trades: Some(1_234),
    }
}

/// A session that follows `market` with room for `room` frames: its queue,
/// what it lost, and its subscription's number.
fn follower(hub: &Hub, market: &MarketId, room: usize) -> (Receiver<Queued>, Arc<Lag>, u64) {
    let (sender, queue) = mpsc::channel(room);
    let lag = Arc::new(Lag::default());
    let subscription = hub.follow(market, sender, Arc::clone(&lag));
    (queue, lag, subscription)
}

#[test]
fn a_bar_is_written_once_and_every_follower_is_handed_the_same_bytes() {
    let hub = Hub::default();
    let btc = market("BTCUSDT");
    let (mut first, _, first_id) = follower(&hub, &btc, 4);
    let (mut second, _, second_id) = follower(&hub, &btc, 4);
    assert_ne!(first_id, second_id);

    assert!(hub.publish(&btc, &candle(0), T + MINUTE + 250));
    let one = first.try_recv().expect("the first follower's bar");
    let other = second.try_recv().expect("the second follower's bar");
    assert_eq!(
        (one.subscription, other.subscription),
        (first_id, second_id)
    );
    assert_eq!((one.open_time_ms, other.open_time_ms), (T, T));
    assert_eq!(
        one.frame.as_str().as_ptr(),
        other.frame.as_str().as_ptr(),
        "each follower is handed a frame of its own"
    );

    // The frame is the protocol's, with the time the server took the bar in.
    let expected = ServerFrame::BarClosed(BarClosed {
        exchange: Venue::ALL[0].as_str().to_string(),
        category: "spot".to_string(),
        symbol: "BTCUSDT".to_string(),
        interval: "1m".to_string(),
        bar: Bar {
            open_time_ms: T,
            close_time_ms: T + MINUTE - 1,
            open: candle(0).open.into(),
            high: candle(0).high.into(),
            low: candle(0).low.into(),
            close: candle(0).close.into(),
            volume: candle(0).volume.into(),
            trades: Some(1_234),
        },
        ingest_ms: Some(T + MINUTE + 250),
    });
    assert_eq!(
        one.frame.as_str(),
        serde_json::to_string(&expected).expect("a frame")
    );
    assert!(one.frame.as_str().contains(r#""close":"67015.50000000""#));

    // The next bar's frame is the market's own again, and nothing of the
    // one before it.
    assert!(hub.publish(&btc, &candle(1), T + 2 * MINUTE + 9));
    let next = first.try_recv().expect("the next bar");
    assert_eq!(next.open_time_ms, T + MINUTE);
    assert!(next.frame.as_str().contains(&format!(
        r#""open_time_ms":{},"close_time_ms":{}"#,
        T + MINUTE,
        T + 2 * MINUTE - 1
    )));
    assert!(
        next.frame
            .as_str()
            .ends_with(&format!(r#""ingest_ms":{}}}"#, T + 2 * MINUTE + 9))
    );
}

#[test]
fn a_bar_goes_to_the_followers_of_its_own_market_alone() {
    let hub = Hub::default();
    let (btc, eth) = (market("BTCUSDT"), market("ETHUSDT"));
    let (mut follows_btc, ..) = follower(&hub, &btc, 4);
    let (mut follows_eth, ..) = follower(&hub, &eth, 4);

    assert!(hub.publish(&eth, &candle(0), T));
    assert!(follows_btc.try_recv().is_err());
    let queued = follows_eth.try_recv().expect("the bar");
    assert!(queued.frame.as_str().contains(r#""symbol":"ETHUSDT""#));
    // A market no one follows takes a bar all the same.
    assert!(hub.publish(&market("SOLUSDT"), &candle(0), T));
}

#[test]
fn a_bar_that_does_not_open_after_its_markets_last_is_handed_to_no_one() {
    let hub = Hub::default();
    let btc = market("BTCUSDT");
    // Published before anyone follows: the order holds from the first bar.
    assert!(hub.publish(&btc, &candle(5), T));
    let (mut queue, ..) = follower(&hub, &btc, 8);

    assert!(!hub.publish(&btc, &candle(5), T), "the same bar again");
    assert!(!hub.publish(&btc, &candle(4), T), "a bar before it");
    assert!(queue.try_recv().is_err());

    assert!(hub.publish(&btc, &candle(6), T));
    assert!(!hub.publish(&btc, &candle(6), T));
    assert!(hub.publish(&btc, &candle(9), T), "a later bar, after a gap");
    let opened: Vec<TimestampMs> = std::iter::from_fn(|| queue.try_recv().ok())
        .map(|queued| queued.open_time_ms)
        .collect();
    assert_eq!(opened, [T + 6 * MINUTE, T + 9 * MINUTE]);
    // Another market's bars are counted by themselves.
    assert!(hub.publish(&market("ETHUSDT"), &candle(4), T));
}

#[test]
fn a_full_queue_loses_its_bars_from_then_on_and_never_holds_the_publisher_up() {
    let hub = Hub::default();
    let (btc, eth) = (market("BTCUSDT"), market("ETHUSDT"));
    let (sender, mut queue) = mpsc::channel(2);
    let lag = Arc::new(Lag::default());
    let follows_btc = hub.follow(&btc, sender.clone(), Arc::clone(&lag));
    let follows_eth = hub.follow(&eth, sender, Arc::clone(&lag));
    let (mut keeps_up, quick, _) = follower(&hub, &btc, 16);

    for minutes in 0..5 {
        assert!(hub.publish(&btc, &candle(minutes), T));
    }
    assert!(lag.is_behind());
    assert!(!quick.is_behind());
    // The two that fit wait; the session is handed nothing after them, even
    // once it has room again.
    assert_eq!(queue.try_recv().expect("the first").open_time_ms, T);
    assert_eq!(
        queue.try_recv().expect("the second").open_time_ms,
        T + MINUTE
    );
    assert!(hub.publish(&btc, &candle(5), T));
    assert!(hub.publish(&eth, &candle(7), T));
    assert!(queue.try_recv().is_err());

    let lost = lag.take();
    assert_eq!(
        lost.get(&follows_btc),
        Some(&(T + 2 * MINUTE, T + 5 * MINUTE))
    );
    assert_eq!(
        lost.get(&follows_eth),
        Some(&(T + 7 * MINUTE, T + 7 * MINUTE))
    );
    assert_eq!(lost.len(), 2);
    assert!(lag.take().is_empty(), "what was lost is told once");

    // A session that keeps up is handed every bar.
    let opened: Vec<TimestampMs> = std::iter::from_fn(|| keeps_up.try_recv().ok())
        .map(|queued| queued.open_time_ms)
        .collect();
    assert_eq!(opened, (0..6).map(|n| T + n * MINUTE).collect::<Vec<_>>());
}

#[tokio::test]
async fn a_session_is_told_that_it_fell_behind_even_before_it_waits() {
    let hub = Hub::default();
    let btc = market("BTCUSDT");
    let (_queue, lag, _) = follower(&hub, &btc, 1);
    assert!(hub.publish(&btc, &candle(0), T));
    assert!(!lag.is_behind());
    assert!(hub.publish(&btc, &candle(1), T));
    // Told before anyone waited, and found by whoever waits next.
    tokio::time::timeout(std::time::Duration::from_secs(10), lag.behind())
        .await
        .expect("a session that fell behind is told");
}

#[test]
fn a_session_that_has_ended_or_left_is_followed_no_more() {
    let hub = Hub::default();
    let (btc, eth) = (market("BTCUSDT"), market("ETHUSDT"));
    let (ended, ..) = follower(&hub, &btc, 4);
    let (sender, mut stays) = mpsc::channel(4);
    let lag = Arc::new(Lag::default());
    hub.follow(&btc, sender.clone(), Arc::clone(&lag));
    hub.follow(&eth, sender, Arc::clone(&lag));
    assert_eq!((hub.followers(&btc), hub.followers(&eth)), (2, 1));

    // A queue no one reads any more is found at the next bar.
    drop(ended);
    assert!(hub.publish(&btc, &candle(0), T));
    assert_eq!(hub.followers(&btc), 1);
    assert_eq!(stays.try_recv().expect("the bar").open_time_ms, T);

    // A session that leaves is let go of in every market at once.
    hub.leave(&lag);
    assert_eq!((hub.followers(&btc), hub.followers(&eth)), (0, 0));
    assert!(hub.publish(&btc, &candle(1), T));
    assert!(stays.try_recv().is_err());
    // The market that was published is kept, for the order of its bars; the
    // one that never was is not.
    assert_eq!(hub.kept(), 1);
    assert!(!hub.publish(&btc, &candle(1), T));
}

#[test]
fn a_name_no_one_follows_and_nothing_was_published_under_is_not_kept() {
    let hub = Hub::default();
    let (btc, eth) = (market("BTCUSDT"), market("ETHUSDT"));
    let (_queue, _, refused) = follower(&hub, &btc, 4);
    let (_other, _, held) = follower(&hub, &btc, 4);
    assert_eq!(hub.kept(), 1);

    hub.unfollow(&btc, refused);
    assert_eq!((hub.kept(), hub.followers(&btc)), (1, 1));
    hub.unfollow(&btc, held);
    assert_eq!(hub.kept(), 0);
    // A number that is no subscription's, and a market no one named.
    hub.unfollow(&btc, held);
    hub.unfollow(&eth, held);
    assert_eq!(hub.kept(), 0);

    // A market that was published stays, whoever leaves it.
    let (_queue, _, id) = follower(&hub, &eth, 4);
    assert!(hub.publish(&eth, &candle(0), T));
    hub.unfollow(&eth, id);
    assert_eq!((hub.kept(), hub.followers(&eth)), (1, 0));
}
