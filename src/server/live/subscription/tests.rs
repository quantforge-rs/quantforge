//! A subscription's turns: each bar once and in order, a notice of every
//! bar that does not go, and the grid a resume point is read on; a
//! `subscribe` read strictly; and what a resume replays of a store.

use rust_decimal::Decimal;
use tempfile::TempDir;

use super::*;
use crate::model::{Category, Interval, Symbol, Venue};
use crate::ports::CandleStore;
use crate::protocol::ErrorCode;
use crate::storage::SqliteStore;

/// 2026-10-20T00:00:00Z, a Tuesday.
const T: TimestampMs = 1_792_454_400_000;
const MINUTE: TimestampMs = 60_000;
const WEEK: TimestampMs = 7 * 24 * 60 * MINUTE;

fn market(interval: Interval) -> MarketId {
    MarketId::new(
        ExchangeId::from_parts(Venue::ALL[0], Category::Spot),
        Symbol::new("BTCUSDT").expect("a symbol"),
        interval,
    )
}

/// A `1m` subscription from `resume` on.
fn subscription(resume: Option<TimestampMs>) -> Subscription {
    Subscription::new(7, market(Interval::M1), resume)
}

/// The open time of the `1m` bar `minutes` after [`T`].
fn at(minutes: i64) -> TimestampMs {
    T + minutes * MINUTE
}

fn gap(first: i64, last: i64) -> Turn {
    Turn::SendAfterGap {
        first_open_ms: at(first),
        last_open_ms: at(last),
    }
}

/// What a notice says: its bounds and its reason.
fn said(frame: Option<ServerFrame>) -> Option<(TimestampMs, TimestampMs, GapReason)> {
    match frame? {
        ServerFrame::GapNotice(notice) => {
            assert_eq!(notice.exchange, Venue::ALL[0].as_str());
            assert_eq!(
                (
                    notice.category.as_str(),
                    notice.symbol.as_str(),
                    notice.interval.as_str()
                ),
                ("spot", "BTCUSDT", "1m")
            );
            Some((notice.first_open_ms, notice.last_open_ms, notice.reason))
        }
        other => panic!("no gap notice: {other:?}"),
    }
}

#[test]
fn a_live_subscription_starts_at_the_next_bar_and_sends_each_bar_once_in_order() {
    let mut live = subscription(None);
    assert_eq!(live.turn(at(3)), Turn::Send, "whichever closes first");
    assert_eq!(live.turn(at(4)), Turn::Send);
    assert_eq!(live.turn(at(4)), Turn::Skip, "the same bar again");
    assert_eq!(live.turn(at(2)), Turn::Skip, "a bar before it");
    assert_eq!(live.turn(at(5)), Turn::Send);
}

#[test]
fn a_bar_that_comes_after_a_hole_goes_after_a_notice_of_the_hole() {
    let mut live = subscription(None);
    assert_eq!(live.turn(at(0)), Turn::Send);
    assert_eq!(live.turn(at(4)), gap(1, 3));
    assert_eq!(live.turn(at(5)), Turn::Send, "the hole is told once");
    assert_eq!(live.turn(at(7)), gap(6, 6), "a hole of one bar");
}

#[test]
fn a_resumed_subscription_skips_what_opened_before_its_resume_point() {
    let mut resumed = subscription(Some(at(10)));
    assert_eq!(resumed.turn(at(8)), Turn::Skip);
    assert_eq!(resumed.turn(at(9)), Turn::Skip);
    assert_eq!(resumed.turn(at(10)), Turn::Send);
    assert_eq!(resumed.turn(at(11)), Turn::Send);

    // The first bar it is sent opens later than it asked from: the bars
    // between were asked for, and are named.
    let mut late = subscription(Some(at(10)));
    assert_eq!(late.turn(at(13)), gap(10, 12));
    assert_eq!(late.turn(at(14)), Turn::Send);
}

#[test]
fn a_resume_point_between_two_bars_starts_at_the_bar_after_it() {
    // Half a minute into bar 10: bar 11 is the first it asks for.
    let mut resumed = subscription(Some(at(10) + 30_000));
    assert_eq!(resumed.turn(at(10)), Turn::Skip);
    assert_eq!(resumed.turn(at(11)), Turn::Send, "no bar opens between");

    let mut late = subscription(Some(at(10) + 30_000));
    assert_eq!(late.turn(at(14)), gap(11, 13));
}

// A week's bars open on Mondays: 2026-10-19 is one, and no multiple of a
// week since 1970, which began on a Thursday.
#[test]
fn a_notices_bounds_lie_on_the_grid_of_the_markets_own_bars() {
    let monday = T - 24 * 60 * MINUTE;
    assert_ne!(monday % WEEK, 0);
    // From the Tuesday three weeks before: the Monday after it is the first.
    let mut weekly = Subscription::new(1, market(Interval::W1), Some(T - 3 * WEEK));
    assert_eq!(
        weekly.turn(monday),
        Turn::SendAfterGap {
            first_open_ms: monday - 2 * WEEK,
            last_open_ms: monday - WEEK,
        }
    );
    assert_eq!(weekly.turn(monday + WEEK), Turn::Send);
}

#[test]
fn the_bars_a_resume_does_not_reach_back_to_are_named_and_passed() {
    let mut resumed = subscription(Some(at(2)));
    assert_eq!(
        said(resumed.beyond_resume(at(9))),
        Some((at(2), at(9), GapReason::BeyondResume))
    );
    // The replay goes on from the bar after them, with nothing between.
    assert_eq!(resumed.turn(at(9)), Turn::Skip);
    assert_eq!(resumed.turn(at(10)), Turn::Send);

    // Asked from between two bars: the first named is the bar after.
    let mut between = subscription(Some(at(2) + 1));
    assert_eq!(
        said(between.beyond_resume(at(9))),
        Some((at(3), at(9), GapReason::BeyondResume))
    );

    // Nothing asked for lies there, or nothing was asked to resume.
    let mut later = subscription(Some(at(10)));
    assert_eq!(said(later.beyond_resume(at(9))), None);
    assert_eq!(later.turn(at(10)), Turn::Send);
    assert_eq!(said(subscription(None).beyond_resume(at(9))), None);
}

#[test]
fn a_session_that_fell_behind_is_told_of_every_bar_after_the_last_it_was_sent() {
    // Sent up to bar 4, then bars 5 to 9 found no room.
    let mut sent = subscription(None);
    assert_eq!(sent.turn(at(4)), Turn::Send);
    assert_eq!(
        said(sent.slow_consumer(at(5), at(9))),
        Some((at(5), at(9), GapReason::SlowConsumer))
    );
    // What waited in the queue reaches back before the last bar sent, as a
    // replay's bars do: the notice starts after it.
    assert_eq!(
        said(sent.slow_consumer(at(2), at(9))),
        Some((at(5), at(9), GapReason::SlowConsumer))
    );
    // Bars that did not come in between are missing as well.
    assert_eq!(
        said(sent.slow_consumer(at(7), at(9))),
        Some((at(5), at(9), GapReason::SlowConsumer))
    );
    assert_eq!(said(sent.slow_consumer(at(2), at(4))), None, "it has them");

    // Never sent a bar: from the first it lost, or the first it asked for.
    assert_eq!(
        said(subscription(None).slow_consumer(at(5), at(9))),
        Some((at(5), at(9), GapReason::SlowConsumer))
    );
    let resumed = subscription(Some(at(7) + 1));
    assert_eq!(
        said(resumed.slow_consumer(at(5), at(9))),
        Some((at(8), at(9), GapReason::SlowConsumer))
    );
    assert_eq!(said(resumed.slow_consumer(at(5), at(7))), None);
}

fn asked(exchange: &str, category: &str, symbol: &str, interval: &str) -> Subscribe {
    Subscribe {
        exchange: exchange.to_string(),
        category: category.to_string(),
        symbol: symbol.to_string(),
        interval: interval.to_string(),
        resume_from_open_ms: None,
    }
}

#[test]
fn a_subscribe_is_read_into_its_market_only_in_canonical_form() {
    let venue = Venue::ALL[0].as_str();
    let (read_market, resume) = read(&Subscribe {
        resume_from_open_ms: Some(T),
        ..asked(venue, "linear", "ETHUSDT", "5m")
    })
    .expect("a market");
    assert_eq!(read_market.exchange.venue(), Venue::ALL[0]);
    assert_eq!(read_market.category(), Category::Linear);
    assert_eq!(
        (read_market.symbol.as_str(), read_market.interval),
        ("ETHUSDT", Interval::M5)
    );
    assert_eq!(resume, Some(T));

    let shouting = venue.to_uppercase();
    for (frame, said) in [
        (
            asked(&shouting, "spot", "BTCUSDT", "1m"),
            "is not one QuantForge names",
        ),
        (
            asked(venue, "Spot", "BTCUSDT", "1m"),
            "category \"Spot\" is not spot, linear or inverse",
        ),
        (
            asked(venue, "", "BTCUSDT", "1m"),
            "category \"\" is not spot, linear or inverse",
        ),
        (
            asked(venue, "spot", "btcusdt", "1m"),
            "symbol \"btcusdt\" is not in its canonical form; write \"BTCUSDT\"",
        ),
        (asked(venue, "spot", "", "1m"), "symbol is empty"),
        (
            asked(venue, "spot", "BTCUSDT", "1M"),
            "interval \"1M\" is not one of QuantForge's intervals",
        ),
        (
            asked(venue, "spot", "BTCUSDT", " 1m"),
            "interval \" 1m\" is not one of QuantForge's intervals",
        ),
        (
            Subscribe {
                resume_from_open_ms: Some(1 << 53),
                ..asked(venue, "spot", "BTCUSDT", "1m")
            },
            "resume_from_open_ms 9007199254740992 is not below 2^53 in magnitude",
        ),
        (
            Subscribe {
                resume_from_open_ms: Some(-(1 << 53)),
                ..asked(venue, "spot", "BTCUSDT", "1m")
            },
            "resume_from_open_ms -9007199254740992 is not below 2^53 in magnitude",
        ),
    ] {
        let refusal = read(&frame).expect_err("a refusal");
        assert_eq!(refusal.code, ErrorCode::InvalidRequest, "{frame:?}");
        assert!(refusal.message.contains(said), "{}", refusal.message);
    }
}

/// A store in a directory of its own that holds the `1m` bars `minutes`
/// after [`T`].
fn stored(minutes: impl IntoIterator<Item = i64>) -> (TempDir, SqliteStore) {
    let dir = tempfile::tempdir().expect("a directory");
    let store = SqliteStore::new(dir.path().join("market.sqlite"));
    CandleStore::init(&store).expect("init");
    let price = Decimal::from_str_exact("1.50").expect("a price");
    let candles: Vec<Candle> = minutes
        .into_iter()
        .map(|minute| Candle {
            open_time_ms: at(minute),
            close_time_ms: at(minute) + MINUTE - 1,
            open: price,
            high: price,
            low: price,
            close: price,
            volume: price,
            trades: None,
        })
        .collect();
    store
        .upsert_candles(&market(Interval::M1), &candles)
        .expect("candles");
    (dir, store)
}

/// The minutes after [`T`] at which a replay's bars open, and the minute of
/// the last bar beyond it.
fn replayed(store: &SqliteStore, resume: Option<TimestampMs>, max: u32) -> (Vec<i64>, Option<i64>) {
    let replay = replay(store, &market(Interval::M1), resume, max).expect("a replay");
    let minute = |open_time_ms: TimestampMs| (open_time_ms - T) / MINUTE;
    (
        replay
            .candles
            .iter()
            .map(|candle| minute(candle.open_time_ms))
            .collect(),
        replay.beyond_open_ms.map(minute),
    )
}

#[test]
fn a_replay_is_the_stored_bars_from_the_resume_point_on() {
    let (_dir, store) = stored(0..10);
    assert_eq!(replayed(&store, Some(at(6)), 100), (vec![6, 7, 8, 9], None));
    assert_eq!(replayed(&store, Some(at(9)), 100), (vec![9], None));
    assert_eq!(
        replayed(&store, Some(at(6) + 1), 100),
        (vec![7, 8, 9], None)
    );
    // From before the first stored bar: every bar, and none beyond them.
    assert_eq!(
        replayed(&store, Some(at(-5)), 100),
        ((0..10).collect(), None)
    );
    // From after the last: nothing yet.
    assert_eq!(replayed(&store, Some(at(10)), 100), (vec![], None));
    // No resume point: nothing, however much is stored.
    assert_eq!(replayed(&store, None, 100), (vec![], None));
}

#[test]
fn a_replay_is_the_newest_bars_and_says_where_the_older_ones_end() {
    let (_dir, store) = stored(0..10);
    assert_eq!(
        replayed(&store, Some(at(2)), 4),
        (vec![6, 7, 8, 9], Some(5))
    );
    // As many as a replay holds, and none older was asked for.
    assert_eq!(replayed(&store, Some(at(6)), 4), (vec![6, 7, 8, 9], None));
    assert_eq!(
        replayed(&store, Some(at(5) + 1), 4),
        (vec![6, 7, 8, 9], None)
    );
    assert_eq!(replayed(&store, Some(at(0)), 10), ((0..10).collect(), None));
    // A server that replays nothing reaches back to no stored bar.
    assert_eq!(replayed(&store, Some(at(2)), 0), (vec![], Some(9)));
    assert_eq!(replayed(&store, Some(at(10)), 0), (vec![], None));
    assert_eq!(replayed(&store, None, 0), (vec![], None));
}

// Older bars are beyond a resume only where the store holds some: a market
// that began with the replayed bars has none to fetch.
#[test]
fn a_replay_names_older_bars_only_where_the_store_holds_some() {
    let (_dir, store) = stored(6..10);
    assert_eq!(replayed(&store, Some(at(2)), 4), (vec![6, 7, 8, 9], None));
    let (_dir, holed) = stored([0, 1, 6, 7, 8, 9]);
    assert_eq!(replayed(&holed, Some(at(3)), 4), (vec![6, 7, 8, 9], None));
    assert_eq!(
        replayed(&holed, Some(at(1)), 4),
        (vec![6, 7, 8, 9], Some(5))
    );
}

#[test]
fn a_market_the_store_holds_no_bars_of_is_not_found() {
    let (_dir, store) = stored(0..3);
    let other = market(Interval::H1);
    for (resume, max) in [(None, 100), (Some(T), 100), (Some(T), 0), (None, 0)] {
        let refusal = replay(&store, &other, resume, max).expect_err("a refusal");
        assert_eq!(refusal.code, ErrorCode::NotFound);
        assert_eq!(
            refusal.message,
            format!(
                "the server stores no bars of {} spot BTCUSDT 1h",
                Venue::ALL[0].as_str()
            )
        );
    }
}
