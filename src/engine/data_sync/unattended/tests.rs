//! A sync left to itself, on a paused clock: a write that fails, lands with
//! its answer lost, or is rolled back is waited out and made again, each
//! candle handed on once; a failure that does not pass earns the longest
//! wait; and a stop ends the wait.

use std::time::Duration;

use crate::engine::Interrupts;
use crate::engine::data_sync::DataSyncEngine;
use crate::engine::data_sync::sink::tests::{
    Fault, Flaky, asked, open, opens, store, stored, window,
};
use crate::ports::klines::tests::History;
use crate::ports::publisher::tests::Recorded;

#[tokio::test(start_paused = true)]
async fn an_unattended_sync_waits_each_failure_out_and_hands_every_candle_on_once() {
    let (_tempdir, store) = store();
    // The first page is stored; the second is held up, lands with its
    // answer lost, is rolled back, and finds the store away, in turn.
    let faults = [Fault::Busy, Fault::Lost, Fault::RolledBack, Fault::Away];
    let flaky = Flaky::new(store, std::iter::once(None).chain(faults.map(Some)));
    let history = History::new(25, 10);
    let recorded = Recorded::default();
    let began = tokio::time::Instant::now();
    let summary = DataSyncEngine::new(&history, &flaky)
        .with_publisher(&recorded)
        .unattended()
        .run(&window(0, 24))
        .await
        .expect("a sync that goes on");

    assert_eq!(recorded.open_times(), opens(0..25), "each once, in order");
    assert_eq!(stored(&flaky.store), opens(0..25));
    assert_eq!(summary.last_open_time_ms, Some(open(24)));
    // The page that was stored is not asked for again: the sync goes on
    // from the candle after it, each time.
    let again = [0, 10, 10, 10, 10, 10, 20].map(open);
    assert_eq!(asked(&history), again);
    // A second, two, four and eight, each cut to between half and all.
    let waited = began.elapsed();
    let most = Duration::from_secs(16);
    assert!(
        Duration::from_millis(7_500) <= waited && waited < most,
        "{waited:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn an_unattended_sync_gives_a_failure_that_does_not_pass_the_longest_wait() {
    let (_tempdir, store) = store();
    let flaky = Flaky::new(store, [Some(Fault::Broken)]);
    let history = History::new(5, 10);
    let recorded = Recorded::default();
    let began = tokio::time::Instant::now();
    DataSyncEngine::new(&history, &flaky)
        .with_publisher(&recorded)
        .unattended()
        .run(&window(0, 4))
        .await
        .expect("a sync that goes on");
    assert_eq!(recorded.open_times(), opens(0..5));
    let waited = began.elapsed();
    let most = Duration::from_secs(61);
    assert!(
        Duration::from_secs(30) <= waited && waited < most,
        "{waited:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn an_unattended_sync_ends_when_it_is_asked_to_stop_while_it_waits() {
    let (_tempdir, store) = store();
    let mut flaky = Flaky::new(store, []);
    flaky.then = Some(Fault::Away);
    let history = History::new(5, 10);
    let recorded = Recorded::default();
    let interrupts = Interrupts::new();
    let engine = DataSyncEngine::new(&history, &flaky)
        .with_publisher(&recorded)
        .with_interrupts(&interrupts)
        .unattended();
    let cfg = window(0, 4);
    let stop = async {
        tokio::time::sleep(Duration::from_secs(90)).await;
        interrupts.interrupt();
    };
    let (summary, ()) = tokio::join!(engine.run(&cfg), stop);
    let summary = summary.expect("a sync that was stopped");
    assert_eq!(summary.written, 0);
    assert_eq!(recorded.open_times(), Vec::<i64>::new());
    assert_eq!(stored(&flaky.store), Vec::<i64>::new());
    // It kept trying until then, and no longer.
    assert!(asked(&history).len() > 3, "{:?}", asked(&history));
}
