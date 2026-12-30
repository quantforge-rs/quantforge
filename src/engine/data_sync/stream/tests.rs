//! A sync that follows a stand-in exchange by its stream, on a paused clock
//! that the stand-in's candles close by: each candle stored once, whatever
//! the stream skips, repeats, or loses to an outage or a daily cut.

mod stand_in;

use std::time::Duration;

use self::stand_in::{Asked, PUSHED_AFTER, Plan, StandIn, Then, bar, open_until};
use super::*;
use crate::engine::Interrupts;
use crate::engine::backoff::{FIRST_WAIT, LONGEST_WAIT};
use crate::ports::publisher::tests::Recorded;
use crate::{
    CandleQuery, CandleStore, DataSyncSummary, ExchangeErrorKind, ExchangeId, Interval, MarketId,
    SqliteStore, Symbol, SyncTransport, validate_candles,
};

/// The exchange the stand-in plays.
const EXCHANGE: ExchangeId = ExchangeId::BinanceSpot;

fn market(interval: Interval) -> MarketId {
    MarketId::new(
        EXCHANGE,
        Symbol::new("BTCUSDT").expect("a symbol"),
        interval,
    )
}

fn store() -> (tempfile::TempDir, SqliteStore) {
    let tempdir = tempfile::tempdir().expect("a tempdir");
    let store = SqliteStore::new(tempdir.path().join("market.sqlite"));
    CandleStore::init(&store).expect("a store");
    (tempdir, store)
}

/// A sync by the stream of `interval` candles from `start_ms` through the
/// one that opens at `end_ms`.
fn following(interval: Interval, start_ms: i64, end_ms: Option<i64>) -> DataSyncConfig {
    DataSyncConfig {
        market: market(interval),
        start_time_ms: Some(start_ms),
        end_time_ms: end_ms,
        batch_limit: 1000,
        follow: true,
        poll_interval: Duration::from_secs(5),
        max_loops: None,
        transport: SyncTransport::Stream,
    }
}

/// What a sync of `cfg` from `stand_in` into a new store returns and
/// stores, and the requests it made.
async fn sync(
    stand_in: &StandIn,
    cfg: &DataSyncConfig,
    interrupts: &Interrupts,
) -> (Result<DataSyncSummary, EngineError>, Vec<Candle>) {
    let (_tempdir, store) = store();
    let result = DataSyncEngine::new(stand_in, &store)
        .with_interrupts(interrupts)
        .run(cfg)
        .await;
    let stored = store
        .load_candles(&cfg.market, CandleQuery::default())
        .expect("the candles");
    (result, stored)
}

/// Every candle from `first_ms` through `last_ms` is stored once, exactly
/// as the stand-in made it, and the store validates clean.
fn assert_continuous(cfg: &DataSyncConfig, stored: &[Candle], first_ms: i64, last_ms: i64) {
    let step_ms = cfg.market.interval.step_ms();
    let expected: Vec<Candle> = (0..)
        .map(|index| first_ms + index * step_ms)
        .take_while(|open_ms| *open_ms <= last_ms)
        .map(|open_ms| bar(step_ms, open_ms))
        .collect();
    assert_eq!(stored.len(), expected.len());
    for (stored, expected) in stored.iter().zip(&expected) {
        assert_eq!(stored, expected);
        assert_eq!(stored.volume.to_string(), expected.volume.to_string());
    }
    let report = validate_candles(&cfg.market, stored);
    assert!(report.is_ok(), "{:?}", report.issues);
}

const MINUTE_MS: i64 = 60_000;

fn pages(stand_in: &StandIn) -> Vec<Asked> {
    stand_in
        .asked()
        .into_iter()
        .filter(|asked| matches!(asked, Asked::Page(..)))
        .collect()
}

fn streams(stand_in: &StandIn) -> Vec<Asked> {
    stand_in
        .asked()
        .into_iter()
        .filter(|asked| matches!(asked, Asked::Stream(..)))
        .collect()
}

// The candle the stream pushes as the connection opens was stored by the
// first pass: it is passed over, and every other one is taken as it closes.
#[tokio::test(start_paused = true)]
async fn a_stream_sync_takes_each_candle_once_as_it_closes_until_its_window_closes() {
    let stand_in = StandIn::new(MINUTE_MS, 10, |_| Vec::new());
    let origin = stand_in.origin_ms();
    let cfg = following(
        Interval::M1,
        origin - 10 * MINUTE_MS,
        Some(origin + 30 * MINUTE_MS),
    );
    let started = Instant::now();
    let (summary, stored) = sync(&stand_in, &cfg, &Interrupts::new()).await;
    let summary = summary.expect("a sync");
    assert_continuous(
        &cfg,
        &stored,
        origin - 10 * MINUTE_MS,
        origin + 30 * MINUTE_MS,
    );
    assert_eq!(summary.written, 41, "each candle is written once");
    // Two passes, and a candle an iteration from the stream.
    assert_eq!(summary.iterations, 2 + 31);
    // The window closes with its last candle, pushed half a second late.
    assert_eq!(
        started.elapsed(),
        Duration::from_secs(31 * 60) + PUSHED_AFTER
    );
    // The first pass reads a page and finds the next one empty; the one
    // after the connection opens finds nothing new.
    let at_start = |asked: fn(Duration, bool) -> Asked| asked(Duration::ZERO, true);
    assert_eq!(
        stand_in.asked(),
        [
            at_start(Asked::Page),
            at_start(Asked::Page),
            at_start(Asked::Stream),
            at_start(Asked::Page),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn candles_the_stream_skips_are_filled_from_the_pages_before_the_next_one() {
    let stand_in = StandIn::new(MINUTE_MS, 10, |origin| {
        vec![Plan::Open {
            until: None,
            then: Then::Ends,
            skipped: vec![origin + 5 * MINUTE_MS, origin + 6 * MINUTE_MS],
        }]
    });
    let origin = stand_in.origin_ms();
    let cfg = following(
        Interval::M1,
        origin - 10 * MINUTE_MS,
        Some(origin + 30 * MINUTE_MS),
    );
    let (summary, stored) = sync(&stand_in, &cfg, &Interrupts::new()).await;
    let summary = summary.expect("a sync");
    assert_continuous(
        &cfg,
        &stored,
        origin - 10 * MINUTE_MS,
        origin + 30 * MINUTE_MS,
    );
    assert_eq!(summary.written, 41);
    // The two skipped candles come in one page, asked for as the candle
    // after them is pushed.
    let pages = pages(&stand_in);
    assert_eq!(pages.len(), 4);
    assert_eq!(
        pages[3],
        Asked::Page(Duration::from_secs(8 * 60) + PUSHED_AFTER, true)
    );
}

// What a sync that publishes hands on is what it stores, in the order it
// stores it: the first pass's pages, each candle the stream brings, and the
// pages that fill what the stream skipped or lost with its connection.
#[tokio::test(start_paused = true)]
async fn a_stream_sync_that_publishes_hands_on_what_it_stores_through_a_gap_and_a_lost_connection()
{
    let stand_in = StandIn::new(MINUTE_MS, 10, |origin| {
        vec![Plan::Open {
            until: Some(Duration::from_secs(12 * 60)),
            then: Then::Fails(ExchangeErrorKind::Transport),
            skipped: vec![origin + 5 * MINUTE_MS],
        }]
    });
    let origin = stand_in.origin_ms();
    let (first_ms, last_ms) = (origin - 10 * MINUTE_MS, origin + 30 * MINUTE_MS);
    let cfg = following(Interval::M1, first_ms, Some(last_ms));
    let (_tempdir, store) = store();
    let recorded = Recorded::default();
    let summary = DataSyncEngine::new(&stand_in, &store)
        .with_publisher(&recorded)
        .run(&cfg)
        .await
        .expect("a sync");
    assert_eq!(summary.written, 41);
    let stored = store
        .load_candles(&cfg.market, CandleQuery::default())
        .expect("the candles");
    assert_continuous(&cfg, &stored, first_ms, last_ms);
    let handed_on: Vec<Candle> = recorded.bars().into_iter().map(|(_, bar, _)| bar).collect();
    assert_eq!(
        handed_on, stored,
        "each candle once, in the order they opened"
    );
    assert_eq!(streams(&stand_in).len(), 2, "the connection was lost once");
}

// The network goes down for seven minutes with the stream open: the sync
// waits longer after each failure in a row, takes up the pages when the
// network is back, and loses and repeats nothing.
#[tokio::test(start_paused = true)]
async fn a_network_lost_for_minutes_is_waited_out_and_its_candles_are_filled_once() {
    let down_from = Duration::from_secs(10 * 60) + Duration::from_millis(200);
    let down_until = Duration::from_secs(17 * 60);
    let stand_in = StandIn::new(MINUTE_MS, 10, |_| Vec::new())
        .changed(|inner| inner.outage = Some((down_from, down_until)));
    let origin = stand_in.origin_ms();
    let cfg = following(
        Interval::M1,
        origin - 10 * MINUTE_MS,
        Some(origin + 30 * MINUTE_MS),
    );
    let (summary, stored) = sync(&stand_in, &cfg, &Interrupts::new()).await;
    let summary = summary.expect("a sync");
    assert_continuous(
        &cfg,
        &stored,
        origin - 10 * MINUTE_MS,
        origin + 30 * MINUTE_MS,
    );
    assert_eq!(summary.written, 41, "nothing is written twice");

    // Each attempt after the stream failed starts with a catch-up's page.
    let attempts: Vec<(Duration, bool)> = pages(&stand_in)
        .into_iter()
        .filter_map(|asked| match asked {
            Asked::Page(at, answered) if at >= down_from => Some((at, answered)),
            _ => None,
        })
        .collect();
    let failed = attempts
        .iter()
        .take_while(|(_, answered)| !answered)
        .count();
    assert!(failed >= 7, "{attempts:?}");
    let mut last = down_from;
    for (index, (at, _)) in attempts.iter().take(failed + 1).enumerate() {
        let step = Duration::from_secs(1 << index.min(6)).min(LONGEST_WAIT);
        let wait = *at - last;
        assert!(
            step / 2 <= wait && wait <= step,
            "wait {index}: {wait:?} of {step:?}"
        );
        last = *at;
    }
    let back = attempts[failed].0;
    assert!(back >= down_until);
    // The stream is opened again once, after the pages caught up.
    let reopened: Vec<Asked> = streams(&stand_in)
        .into_iter()
        .filter(|asked| matches!(asked, Asked::Stream(at, _) if *at >= down_from))
        .collect();
    assert_eq!(reopened, [Asked::Stream(back, true)]);
}

// Three days of hours, the stream cut every day a moment after a candle
// closed and before it was pushed, as Binance cuts a connection after 24
// hours, and once more by a shutdown: the pages fill the candle each cut
// takes, the next connection pushes it again, and it is stored once.
#[tokio::test(start_paused = true)]
async fn a_stream_cut_every_day_loses_and_repeats_no_candle() {
    const HOUR_MS: i64 = 60 * MINUTE_MS;
    let day = Duration::from_secs(86_400);
    let moment = Duration::from_millis(200);
    let shutdown = day + Duration::from_secs(7 * 3_600 + 7);
    let stand_in = StandIn::new(HOUR_MS, 10, |_| {
        vec![
            open_until(day + moment, Then::Ends),
            open_until(shutdown, Then::Ends),
            open_until(2 * day + moment, Then::Ends),
            open_until(3 * day + moment, Then::Ends),
        ]
    });
    let origin = stand_in.origin_ms();
    let last_ms = origin + (3 * 24 - 1) * HOUR_MS;
    let cfg = following(Interval::H1, origin - 10 * HOUR_MS, Some(last_ms));
    let (summary, stored) = sync(&stand_in, &cfg, &Interrupts::new()).await;
    let summary = summary.expect("a sync");
    assert_continuous(&cfg, &stored, origin - 10 * HOUR_MS, last_ms);
    assert_eq!(summary.written, 10 + 3 * 24);

    // Every steady connection that ended was opened again at once, after a
    // catch-up at the moment it ended; the last cut's catch-up closes the
    // window.
    assert_eq!(
        streams(&stand_in),
        [
            Asked::Stream(Duration::ZERO, true),
            Asked::Stream(day + moment, true),
            Asked::Stream(shutdown, true),
            Asked::Stream(2 * day + moment, true),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_failure_that_does_not_pass_ends_the_sync_with_what_it_stored() {
    let stand_in = StandIn::new(MINUTE_MS, 10, |_| {
        vec![open_until(
            Duration::from_secs(5 * 60) + Duration::from_millis(700),
            Then::Fails(ExchangeErrorKind::InvalidResponse),
        )]
    });
    let origin = stand_in.origin_ms();
    let cfg = following(Interval::M1, origin - 10 * MINUTE_MS, None);
    let (result, stored) = sync(&stand_in, &cfg, &Interrupts::new()).await;
    let failed = result.expect_err("a failure");
    assert_eq!(failed.to_string(), "invalid response: a garbled frame");
    assert_continuous(
        &cfg,
        &stored,
        origin - 10 * MINUTE_MS,
        origin + 4 * MINUTE_MS,
    );
}

#[tokio::test(start_paused = true)]
async fn a_stream_that_ends_before_it_was_steady_is_opened_again_after_a_wait() {
    let quick = Duration::from_millis(300);
    let stand_in = StandIn::new(MINUTE_MS, 10, |_| {
        vec![
            // Ended before the first push: nothing came on it.
            open_until(quick, Then::Ends),
            open_until(Duration::from_secs(90), Then::Ends),
        ]
    });
    let origin = stand_in.origin_ms();
    let cfg = following(
        Interval::M1,
        origin - 10 * MINUTE_MS,
        Some(origin + 2 * MINUTE_MS),
    );
    let (summary, stored) = sync(&stand_in, &cfg, &Interrupts::new()).await;
    summary.expect("a sync");
    assert_continuous(
        &cfg,
        &stored,
        origin - 10 * MINUTE_MS,
        origin + 2 * MINUTE_MS,
    );
    let opened: Vec<Duration> = streams(&stand_in)
        .into_iter()
        .filter_map(|asked| match asked {
            Asked::Stream(at, _) => Some(at),
            Asked::Page(..) => None,
        })
        .collect();
    // The first, which brought nothing, is opened again after half a second
    // to a second; the second, which brought a candle, at once.
    assert_eq!(opened.len(), 3, "{opened:?}");
    let wait = opened[1] - quick;
    assert!(FIRST_WAIT / 2 <= wait && wait <= FIRST_WAIT, "{wait:?}");
    assert_eq!(opened[2], Duration::from_secs(90));
}

#[tokio::test(start_paused = true)]
async fn an_interrupt_ends_the_wait_for_a_candle_for_a_connection_to_open_and_before_the_next() {
    for plans in [
        Vec::new(),
        vec![Plan::Slow(Duration::from_secs(600))],
        vec![Plan::Refused(ExchangeErrorKind::RateLimited); 100],
    ] {
        let stand_in = StandIn::new(MINUTE_MS, 10, |_| plans);
        let origin = stand_in.origin_ms();
        let cfg = following(Interval::M1, origin - 10 * MINUTE_MS, None);
        let interrupts = Interrupts::new();
        let asking = interrupts.clone();
        let asked_at = Duration::from_secs(150);
        tokio::spawn(async move {
            tokio::time::sleep(asked_at).await;
            asking.interrupt();
        });
        let started = Instant::now();
        let (summary, _) = sync(&stand_in, &cfg, &interrupts).await;
        summary.expect("a sync");
        assert_eq!(started.elapsed(), asked_at);
    }
}

#[tokio::test(start_paused = true)]
async fn a_stream_sync_runs_its_iterations_at_most() {
    let stand_in = StandIn::new(MINUTE_MS, 10, |_| Vec::new());
    let origin = stand_in.origin_ms();
    let cfg = DataSyncConfig {
        max_loops: Some(5),
        ..following(Interval::M1, origin - 10 * MINUTE_MS, None)
    };
    let (summary, stored) = sync(&stand_in, &cfg, &Interrupts::new()).await;
    // Two passes and three candles from the stream.
    assert_eq!(summary.expect("a sync").iterations, 5);
    assert_continuous(
        &cfg,
        &stored,
        origin - 10 * MINUTE_MS,
        origin + 2 * MINUTE_MS,
    );
}

#[tokio::test(start_paused = true)]
async fn a_sync_that_ends_with_its_first_pass_opens_no_stream() {
    let stand_in = StandIn::new(MINUTE_MS, 10, |_| Vec::new());
    let origin = stand_in.origin_ms();
    let cfg = DataSyncConfig {
        follow: false,
        ..following(Interval::M1, origin - 10 * MINUTE_MS, Some(origin))
    };
    let (summary, stored) = sync(&stand_in, &cfg, &Interrupts::new()).await;
    assert_eq!(summary.expect("a sync").iterations, 1);
    assert_eq!(stored.len(), 10);
    assert!(streams(&stand_in).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_stream_sync_of_an_exchange_that_pushes_no_candles_is_refused_before_a_request() {
    let stand_in =
        StandIn::new(MINUTE_MS, 10, |_| Vec::new()).changed(|inner| inner.streams = false);
    let origin = stand_in.origin_ms();
    let cfg = following(Interval::M1, origin - 10 * MINUTE_MS, None);
    let (result, _) = sync(&stand_in, &cfg, &Interrupts::new()).await;
    assert_eq!(
        result.expect_err("a refusal").to_string(),
        "invalid configuration: binance_spot pushes no candles, so BTCUSDT 1m cannot be \
         followed by its stream: follow it over its pages"
    );
    assert!(stand_in.asked().is_empty());
}
