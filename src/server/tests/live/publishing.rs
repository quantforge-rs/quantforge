//! A server's sessions as the publisher of a sync: the data sync engine
//! stores an exchange's bars in the server's store and hands each to the
//! server once the store has it. A session is sent each bar once, with the
//! time the server took it in; nothing of a write the store did not take;
//! and the server counts how long each bar it handed on took.

use std::time::Instant;

use super::*;
use crate::engine::EngineError;
use crate::engine::data_sync::{DataSyncConfig, DataSyncEngine, DataSyncSummary, SyncTransport};
use crate::ports::klines::tests::{HISTORY_START_MS, History};
use crate::ports::{Arrival, CommittedBar, Publisher, StorageErrorKind};

/// The open time of the exchange's bar `index`.
fn open(index: i64) -> TimestampMs {
    HISTORY_START_MS + index * MINUTE
}

/// A sync of the exchange's bars `first` through `last` into `store`, each
/// handed to `live` once the store has it.
async fn sync(
    history: &History,
    store: &dyn CandleStore,
    live: &LiveBars,
    (first, last): (i64, i64),
) -> Result<DataSyncSummary, EngineError> {
    let cfg = DataSyncConfig {
        market: market(Category::Spot),
        start_time_ms: Some(open(first)),
        end_time_ms: Some(open(last)),
        batch_limit: 1000,
        follow: false,
        poll_interval: Duration::from_secs(5),
        max_loops: None,
        transport: SyncTransport::Rest,
    };
    DataSyncEngine::new(history, store)
        .with_publisher(live)
        .run(&cfg)
        .await
}

/// A server over `bed` whose store holds the exchange's first bar, and a
/// session that follows the market from the next bar to close.
async fn followed(bed: &Bed, history: &History) -> (LiveBars, Client) {
    let (address, live) = stream(bed, LiveLimits::default()).await;
    let first = sync(history, &bed.store, &live, (0, 0)).await;
    assert_eq!(first.expect("the first bar").written, 1);
    let mut client = Client::open(address).await;
    client.say(&subscribe(&market(Category::Spot), None)).await;
    client.settled().await;
    (live, client)
}

#[tokio::test]
async fn a_session_is_sent_each_bar_a_sync_stores_once_with_when_the_server_took_it_in() {
    let bed = Bed::new();
    let history = History::new(40, 10);
    let (live, mut client) = followed(&bed, &history).await;

    let before_ms = crate::model::now_utc_ms();
    let summary = sync(&history, &bed.store, &live, (1, 30)).await;
    assert_eq!(summary.expect("a sync").written, 30);
    for index in 1..=30 {
        let (_, closed) = client.bar().await;
        assert_eq!(closed.bar.open_time_ms, open(index), "each bar in its turn");
        let ingest_ms = closed.ingest_ms.expect("when the server took it in");
        assert!(ingest_ms >= before_ms, "bar {index}: {ingest_ms}");
        let stored = bed
            .store
            .load_recent_candles_up_to(&market(Category::Spot), open(index), 1)
            .expect("the stored bar");
        assert_eq!(stored[0].open_time_ms, closed.bar.open_time_ms);
        assert_eq!(stored[0].close.to_string(), closed.bar.close.to_string());
    }

    // A sync that stores the same bars again hands them on again, and the
    // server passes them over: no session is sent a bar twice.
    let again = sync(&history, &bed.store, &live, (1, 30)).await;
    again.expect("a sync of the same bars");
    client.settled().await;

    // Every bar handed on was counted, the one no session followed too,
    // and none that was passed over.
    let latency = live.latency();
    assert_eq!(latency.ingest_to_publish.count(), 31);
    assert_eq!(latency.commit_to_publish.count(), 31);
    assert!(latency.commit_to_publish.sum() <= latency.ingest_to_publish.sum());
    assert!(latency.ingest_to_publish.percentile(50).is_some());
}

#[tokio::test]
async fn a_write_the_store_does_not_take_reaches_no_session_and_its_bars_do_once_it_is_taken() {
    let bed = Bed::new();
    let history = History::new(40, 10);
    let (live, mut client) = followed(&bed, &history).await;

    // Another writer holds the store for longer than this sync's writes
    // wait: its first page is not committed, and the sync ends there.
    let holder = bed.connection();
    holder
        .execute_batch("BEGIN IMMEDIATE")
        .expect("the store's write lock");
    let impatient = bed.store.within(Duration::from_millis(300));
    let failed = sync(&history, &impatient, &live, (1, 20)).await;
    let failed = failed.expect_err("a write that waited too long");
    assert!(
        matches!(&failed, EngineError::Storage(error) if error.kind() == StorageErrorKind::Contention),
        "{failed}"
    );
    holder.execute_batch("ROLLBACK").expect("the lock let go");

    // The exchange was asked, and no one was told: the store holds none of
    // those bars.
    assert_eq!(
        history.asked().len(),
        2,
        "the first bar's page, and this one"
    );
    client.settled().await;
    let newest = bed.store.max_open_time_ms(&market(Category::Spot));
    assert_eq!(newest.expect("the newest bar"), Some(open(0)));
    assert_eq!(live.latency().ingest_to_publish.count(), 1);

    // Made again, the write lands, and the session is sent every bar once.
    let summary = sync(&history, &bed.store, &live, (1, 20)).await;
    assert_eq!(summary.expect("a sync").written, 20);
    for index in 1..=20 {
        let (_, closed) = client.bar().await;
        assert_eq!(closed.bar.open_time_ms, open(index), "each bar in its turn");
    }
    client.settled().await;
}

// A session whose queue is full is handed its bars as what it lost, which
// it is told as it is closed. The hand-over of each bar is over all the
// same, so a slow client takes no bar's time out of the count.
#[tokio::test]
async fn a_bar_that_a_session_which_fell_behind_lost_is_counted_like_any_other() {
    let bed = Bed::new();
    let history = History::new(40, 10);
    let limits = LiveLimits {
        queue_frames: 4,
        ..LiveLimits::default()
    };
    let (address, live) = stream(&bed, limits).await;
    let first = sync(&history, &bed.store, &live, (0, 0)).await;
    first.expect("the first bar");
    let mut client = Client::open(address).await;
    client.say(&subscribe(&market(Category::Spot), None)).await;
    client.settled().await;

    // Twelve bars before the session takes one: four find room.
    let summary = sync(&history, &bed.store, &live, (1, 12)).await;
    assert_eq!(summary.expect("a sync").written, 12);
    let latency = live.latency();
    assert_eq!(latency.ingest_to_publish.count(), 13);
    assert_eq!(latency.commit_to_publish.count(), 13);

    // The session is sent none of them, told which it lost, and closed.
    let lost = client.gap().await;
    assert_eq!(lost.reason, GapReason::SlowConsumer);
    assert_eq!((lost.first_open_ms, lost.last_open_ms), (open(1), open(12)));
    let (code, _) = client.closed().await;
    assert_eq!(code, CloseCode::SlowConsumer);
}

#[tokio::test]
async fn a_bar_handed_on_is_counted_from_when_it_came_in_and_from_when_the_store_had_it() {
    let bed = Bed::new();
    let (_, live) = stream(&bed, LiveLimits::default()).await;
    let btc = market(Category::Spot);
    let now = Instant::now();
    let earlier = |millis| now.checked_sub(Duration::from_millis(millis));
    let arrival = Arrival {
        ingest_ms: T,
        ingested: earlier(40).expect("a clock that has run for a while"),
        committed: earlier(3).expect("a clock that has run for a while"),
    };
    let publisher: &dyn Publisher = &live;
    for minute in [0, 1, 1, 0] {
        let handed_on = publisher.publish(&CommittedBar {
            market: &btc,
            candle: &bar(minute),
            arrival,
        });
        // A bar that does not open after the market's last is no failure.
        handed_on.expect("nothing the server's sessions refuse");
    }

    // The two that were new took 40 ms and more from their arrival, and 3
    // ms and more from the store's answer.
    let latency = live.latency();
    assert_eq!(latency.ingest_to_publish.count(), 2);
    assert_eq!(latency.commit_to_publish.count(), 2);
    assert!(latency.ingest_to_publish.sum() >= Duration::from_millis(80));
    assert!(latency.commit_to_publish.sum() >= Duration::from_millis(6));
    assert!(latency.commit_to_publish.sum() < latency.ingest_to_publish.sum());
    let slowest = latency.ingest_to_publish.percentile(100);
    assert!(slowest.is_none_or(|bound| bound >= Duration::from_millis(50)));
}
