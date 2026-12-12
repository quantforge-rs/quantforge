//! Jobs that start while their candles are being written. A writer corrects
//! a candle in every window of the range, adds one after it and refreshes
//! the segments, round after round, while jobs are submitted over the
//! range, each on a worker of its own. Every job runs on what its
//! provenance names: each segment it names opens to the bars its name says,
//! however the candles changed since, and its rerun from that record is
//! verified. On each backend.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use quantforge::protocol::ContentHash;
use quantforge::{Candle, CandleStore, SegmentStore, StorageError, StorageErrorKind};
use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::backends::{Backend, Sqlite, client, ended, market, upload};
use crate::frozen::segment;
use crate::provenance::{provenance, serve, served, verified};
use crate::results::{backtest, twelve_trades};
use crate::support::{MINUTE, Pool, T, bundle, candles, roomy};

/// Two days and the start of a third: two windows to pack, and a tip.
const BARS: i64 = 2 * 1440 + 600;

/// How many jobs start while the writer writes.
const JOBS: usize = 5;

/// The candle at `index` minutes from `T`, as round `round` corrects it.
fn corrected(index: i64, round: i64) -> Candle {
    let close = Decimal::new(200_000 + round, 2);
    Candle {
        open_time_ms: T + index * MINUTE,
        close_time_ms: T + (index + 1) * MINUTE - 1,
        open: close,
        high: close,
        low: close,
        close,
        volume: Decimal::ONE,
        trades: Some(1),
    }
}

/// `call`, made again while another writer holds what it needs or the
/// store is out of time.
fn retried<T>(mut call: impl FnMut() -> Result<T, StorageError>) -> T {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match call() {
            Ok(answer) => return answer,
            Err(busy)
                if matches!(
                    busy.kind(),
                    StorageErrorKind::Contention | StorageErrorKind::Unavailable
                ) && Instant::now() < deadline => {}
            Err(failure) => panic!("the writer's store failed: {failure}"),
        }
    }
}

/// Corrects a candle in each of the three windows and adds one after the
/// last, then refreshes the segments, until `stop`; counts its rounds.
fn write_until_stopped<S: CandleStore + SegmentStore>(
    store: &S,
    stop: &AtomicBool,
    rounds: &AtomicUsize,
) {
    let mut round: i64 = 0;
    while !stop.load(Ordering::SeqCst) {
        let mut batch: Vec<Candle> = (0..3)
            .map(|day| corrected(day * 1440 + (round * 37) % 600, round))
            .collect();
        batch.push(corrected(BARS + round, round));
        retried(|| store.upsert_candles(&market(), &batch));
        retried(|| store.refresh_segments(&market()));
        rounds.fetch_add(1, Ordering::SeqCst);
        round += 1;
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Once the writer has done `at_least` rounds, within a minute.
async fn written(rounds: &AtomicUsize, at_least: usize) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while rounds.load(Ordering::SeqCst) < at_least {
        assert!(
            Instant::now() < deadline,
            "the writer did {} rounds in a minute",
            rounds.load(Ordering::SeqCst)
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Submits a job of the bundle named `hash` over the stored range, and
/// answers its ID.
async fn submit_over_the_range(address: std::net::SocketAddr, hash: &ContentHash) -> String {
    let body = json!({
        "bundle": hash.to_string(),
        "data": {"exchange": "binance", "category": "spot", "symbol": "BTCUSDT",
                 "interval": "1m", "start_open_ms": T, "end_open_ms": T + (BARS - 1) * MINUTE},
        "backtest": {"initial_cash": "10000", "fee_bps": "10", "close_out_at_end": true},
    });
    let response = client()
        .post(format!("http://{address}/v1/backtests"))
        .json(&body)
        .send()
        .await
        .expect("a response");
    assert_eq!(response.status(), 201);
    let status: Value = response.json().await.expect("a status");
    status["job_id"].as_str().expect("a job id").to_string()
}

async fn jobs_started_while_candles_are_written_run_on_what_their_provenance_names<B: Backend>(
    backend: &B,
) {
    let store = backend.store();
    store
        .upsert_candles(&market(), &candles(BARS))
        .expect("the candles");
    store.refresh_segments(&market()).expect("a refresh");
    let pool = Pool::start(1, roomy());
    let (address, _jobs) = serve(served(backend), &pool).await;
    let hash = upload(address, &bundle(&backtest(&twelve_trades()))).await;

    let (stop, rounds) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicUsize::new(0)),
    );
    let writer = {
        let (stop, rounds, store) = (Arc::clone(&stop), Arc::clone(&rounds), backend.store());
        std::thread::spawn(move || write_until_stopped(&store, &stop, &rounds))
    };
    // How many rounds the writer had done when the job before ended. The
    // next round may have begun before that, so a job waits for the one
    // after it: a whole round falls between any two jobs, and after the last.
    let (mut jobs, mut done) = (Vec::new(), 0);
    for _ in 0..JOBS {
        written(&rounds, done + 2).await;
        let job = submit_over_the_range(address, &hash).await;
        let state = ended(address, &job).await;
        assert_eq!(state["kind"], "succeeded", "{state}");
        jobs.push(job);
        done = rounds.load(Ordering::SeqCst);
    }
    written(&rounds, done + 2).await;
    stop.store(true, Ordering::SeqCst);
    writer.join().expect("the writer");

    for job in &jobs {
        let recorded = provenance(address, job).await;
        let named = &recorded.inputs.data.segments;
        assert!(!named.is_empty(), "job {job} names no segment");
        for entry in named {
            let (_, bars) = segment(address, &entry.hash).await;
            assert_eq!(
                u32::try_from(bars.len()).expect("a count"),
                entry.bar_count,
                "segment {} of job {job}",
                entry.hash
            );
            let first = bars.first().map(|bar| bar.open_time_ms);
            let last = bars.last().map(|bar| bar.open_time_ms);
            assert_eq!(
                (first, last),
                (Some(entry.first_open_ms), Some(entry.last_open_ms))
            );
        }
        verified(address, job, &recorded).await;
    }
}

mod jobs_started_while_candles_are_written_run_on_what_their_provenance_names {
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sqlite() {
        super::jobs_started_while_candles_are_written_run_on_what_their_provenance_names(
            &super::Sqlite::new(),
        )
        .await;
    }

    #[cfg(feature = "postgres")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn postgres() {
        if let Some(backend) = crate::backends::postgres::Postgres::new() {
            super::jobs_started_while_candles_are_written_run_on_what_their_provenance_names(
                &backend,
            )
            .await;
        }
    }
}
