//! What a store does under failures it did not cause and writers it does
//! not see (`docs/storage-durability.md`): a store that cannot reach its
//! database fails every call in time and changes nothing, then answers
//! again; writers storing the same candles, journaling one run or ending
//! one job at once leave each row once and whole; and a write made again,
//! as after an answer lost on its way, lands once wherever the port says
//! so. These checks are coded rather than written in the fixture, since
//! they refuse connections and race writers; each backend refuses
//! connections in its own way, through [`Raw::refuse_connections`].

use std::collections::BTreeSet;
use std::sync::{Barrier, Mutex};
use std::time::{Duration, Instant};

use quantforge::{
    BotRunState, BundleHash, Candle, CandleQuery, CandleStore, ExchangeId, ExchangeOrder,
    InputsIdentity, Interval, JobId, JobOutcome, JobPhase, JobStore, MarketId, NewJob,
    NewProvenance, PackedSegment, ResultHash, RunIdentity, RunJournalStore, SegmentHash,
    SegmentStore, StorageError, StorageErrorKind, StoreControl, StoredResult, Symbol,
};
use rust_decimal::Decimal;

use super::cases::{self, CandleText};
use super::{Bounded, Coded, Fixture, Raw};

/// The checks coded here: id and statement.
pub const CHECKS: &[(&str, &str)] = &[
    (
        "recovery.unreachable_changes_nothing",
        "while no call reaches the database, every read and write fails as unavailable within its budget and changes nothing; once calls reach it again each answers, and nothing was written twice",
    ),
    (
        "recovery.same_candles_at_once",
        "writers storing the same candles at once store each candle once and mark each window once, and a refresh packs them as one writer's",
    ),
    (
        "recovery.journal_writers_at_once",
        "writers appending to one run at once lose no event and keep each writer's own order, and writers saving one run's state at once leave one of their states whole",
    ),
    (
        "recovery.end_racing_cancel",
        "a running job's end and its cancel made at once end it once: succeeded with every result listed and held, or cancelled with none",
    ),
    (
        "recovery.asked_again_lands_once",
        "a write made again, as after an answer lost on its way, lands once where the port says so, candles, a run's state, a job's end, its log and its provenance, while an order event or a closed trade made again is a second row",
    ),
];

pub fn check<S>(id: &str) -> Coded<S>
where
    S: CandleStore + SegmentStore + RunJournalStore + JobStore + StoreControl + Bounded + Send,
{
    match id {
        "recovery.unreachable_changes_nothing" => unreachable_changes_nothing,
        "recovery.same_candles_at_once" => same_candles_at_once,
        "recovery.journal_writers_at_once" => journal_writers_at_once,
        "recovery.end_racing_cancel" => end_racing_cancel,
        "recovery.asked_again_lands_once" => asked_again_lands_once,
        other => panic!("no recovery check {other}"),
    }
}

/// 2026-10-20T00:00:00Z, a UTC midnight: two `1m` windows meet there.
pub(super) const MIDNIGHT: i64 = 1_792_454_400_000;

pub(super) const MINUTE: i64 = 60_000;

const BUDGET: Duration = Duration::from_secs(2);

/// What a loaded machine may add to a budget before a call is seen to end.
const SCHEDULING: Duration = Duration::from_secs(1);

pub(super) fn market() -> MarketId {
    MarketId::new(
        ExchangeId::BybitSpot,
        Symbol::new("BTCUSDT").expect("symbol"),
        Interval::M1,
    )
}

pub(super) fn candle(open_time_ms: i64) -> Candle {
    let close = Decimal::from_str_exact("100.10").expect("a decimal");
    Candle {
        open_time_ms,
        close_time_ms: open_time_ms + MINUTE - 1,
        open: close,
        high: close,
        low: close,
        close,
        volume: Decimal::ONE,
        trades: Some(3),
    }
}

/// Thirty minutes either side of midnight: two windows.
pub(super) fn across_midnight() -> Vec<Candle> {
    (-30..30).map(|n| candle(MIDNIGHT + n * MINUTE)).collect()
}

/// The rows of `table`, as `raw` counts them.
pub(super) fn rows(raw: &dyn Raw, table: &str) -> String {
    raw.select(&format!("SELECT CAST(COUNT(*) AS TEXT) FROM {table}"))[0][0]
        .clone()
        .expect("a count")
}

pub(super) fn stored<S: CandleStore>(store: &S) -> Vec<CandleText> {
    store
        .load_candles(&market(), CandleQuery::default())
        .expect("the candles")
        .iter()
        .map(CandleText::of)
        .collect()
}

/// A call made again while another writer holds what it needs: SQLite has
/// one writer at a time.
fn past_contention<T>(
    mut call: impl FnMut() -> Result<T, StorageError>,
) -> Result<T, StorageError> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match call() {
            Err(busy)
                if busy.kind() == StorageErrorKind::Contention && Instant::now() < deadline => {}
            answer => return answer,
        }
    }
}

pub(super) fn bundle<S: JobStore>(store: &S) -> BundleHash {
    let hash = BundleHash::from_digest([0xab; 32]);
    store.store_bundle(&hash, b"tar", 0).expect("a bundle");
    hash
}

pub(super) fn job(n: u64, bundle: BundleHash) -> NewJob {
    NewJob {
        job_id: JobId::new(format!("{n:032x}")).expect("a job id"),
        bundle,
        request_json: "{}".to_string(),
        submitted_at_ms: i64::try_from(n).expect("n"),
    }
}

pub(super) fn succeeded(fill: u8) -> JobOutcome {
    JobOutcome::Succeeded {
        results_json: format!("[\"{fill}\"]"),
        results: [fill, fill + 1]
            .into_iter()
            .map(|fill| StoredResult {
                hash: ResultHash::from_digest([fill; 32]),
                size_bytes: 3,
                data: vec![fill; 3],
            })
            .collect(),
    }
}

/// `order` under another client order ID.
fn order_named(order: &ExchangeOrder, client: String) -> ExchangeOrder {
    ExchangeOrder {
        client_order_id: Some(client),
        ..order.clone()
    }
}

fn unreachable_changes_nothing<S>(fixture: &Fixture<S>)
where
    S: CandleStore + SegmentStore + RunJournalStore + JobStore + StoreControl + Bounded,
{
    let (store, raw) = (&fixture.store, &*fixture.raw);
    let cases = cases::load();
    let run = cases.run("first");
    store
        .create_run(&run, &RunIdentity::recorded(None, None))
        .expect("a run");
    store
        .upsert_candles(&market(), &[candle(MIDNIGHT)])
        .expect("a candle");
    let hash = bundle(store);
    let order = cases.order("o1");
    let bounded = store.within(BUDGET);

    let refused = raw.refuse_connections();
    type Call<'a> = (&'static str, Box<dyn Fn() -> Result<(), StorageError> + 'a>);
    let calls: Vec<Call<'_>> = vec![
        (
            "upsert_candles",
            Box::new(|| {
                bounded
                    .upsert_candles(&market(), &[candle(MIDNIGHT + MINUTE)])
                    .map(drop)
            }),
        ),
        (
            "load_candles",
            Box::new(|| {
                bounded
                    .load_candles(&market(), CandleQuery::default())
                    .map(drop)
            }),
        ),
        (
            "refresh_segments",
            Box::new(|| bounded.refresh_segments(&market()).map(drop)),
        ),
        ("save_run_state", Box::new(|| bounded.save_run_state(&run))),
        (
            "append_order_event",
            Box::new(|| bounded.append_order_event(&run.run_id, &order)),
        ),
        (
            "load_run_state",
            Box::new(|| bounded.load_run_state(&run.run_id).map(drop)),
        ),
        ("submit_job", Box::new(|| bounded.submit_job(&job(1, hash)))),
        ("claim_job", Box::new(|| bounded.claim_job(2).map(drop))),
        (
            "store_identity",
            Box::new(|| bounded.store_identity().map(drop)),
        ),
    ];
    for (name, call) in &calls {
        let began = Instant::now();
        let failure = call().expect_err(name);
        let took = began.elapsed();
        assert_eq!(
            failure.kind(),
            StorageErrorKind::Unavailable,
            "{name}: {failure}"
        );
        assert!(took < BUDGET + SCHEDULING, "{name} took {took:?}");
    }
    drop(refused);

    assert_eq!(rows(raw, "candles"), "1", "no candle of the refused writes");
    assert_eq!(rows(raw, "order_events"), "0");
    assert_eq!(rows(raw, "jobs"), "0");
    for (name, call) in &calls {
        call().unwrap_or_else(|failure| panic!("{name} once it can: {failure}"));
    }
    assert_eq!(rows(raw, "candles"), "2", "each write once");
    assert_eq!(rows(raw, "order_events"), "1");
    assert_eq!(rows(raw, "jobs"), "1");
    assert_eq!(rows(raw, "bot_runs"), "1");
}

fn same_candles_at_once<S>(fixture: &Fixture<S>)
where
    S: CandleStore + SegmentStore + Send,
{
    const WRITERS: usize = 4;
    let (store, raw) = (&fixture.store, &*fixture.raw);
    let batch = across_midnight();
    let writers: Vec<S> = (0..WRITERS).map(|_| (fixture.reopen)()).collect();
    let together = Barrier::new(WRITERS);
    std::thread::scope(|scope| {
        for writer in &writers {
            let (together, batch) = (&together, &batch);
            scope.spawn(move || {
                together.wait();
                past_contention(|| writer.upsert_candles(&market(), batch)).expect("the batch");
            });
        }
    });
    let expected: Vec<CandleText> = batch.iter().map(CandleText::of).collect();
    assert_eq!(stored(store), expected, "each candle once, as written");
    assert_eq!(rows(raw, "segment_dirty"), "2", "each window marked once");

    let refresh = store.refresh_segments(&market()).expect("a refresh");
    assert_eq!((refresh.built, refresh.blocked), (1, 0), "{refresh:?}");
    let plan = store
        .resolve_segments(&market(), MIDNIGHT - 30 * MINUTE, MIDNIGHT + 29 * MINUTE)
        .expect("the plan");
    let [segment] = plan.segments.as_slice() else {
        panic!("one segment below the tip: {plan:?}");
    };
    assert_eq!(
        (
            segment.first_open_ms,
            segment.last_open_ms,
            segment.bar_count
        ),
        (MIDNIGHT - 30 * MINUTE, MIDNIGHT - MINUTE, 30)
    );
}

fn journal_writers_at_once<S>(fixture: &Fixture<S>)
where
    S: RunJournalStore + Send,
{
    const WRITERS: usize = 2;
    const EVENTS: usize = 25;
    let store = &fixture.store;
    let cases = cases::load();
    let run = cases.run("first");
    store
        .create_run(&run, &RunIdentity::recorded(None, None))
        .expect("a run");
    let order = cases.order("o1");
    let writers: Vec<S> = (0..WRITERS).map(|_| (fixture.reopen)()).collect();
    let together = Barrier::new(WRITERS);
    let saved = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for (n, writer) in writers.iter().enumerate() {
            let (together, order, run, saved) = (&together, &order, &run, &saved);
            scope.spawn(move || {
                together.wait();
                for event in 0..EVENTS {
                    let named = order_named(order, format!("writer-{n}-{event:02}"));
                    past_contention(|| writer.append_order_event(&run.run_id, &named))
                        .expect("an event");
                    let state = BotRunState {
                        last_processed_open_time_ms: Some(i64::try_from(event).expect("n")),
                        updated_at_ms: i64::try_from(n * 1_000 + event).expect("n"),
                        ..run.clone()
                    };
                    past_contention(|| writer.save_run_state(&state)).expect("a save");
                    saved.lock().expect("the saves").push(state);
                }
            });
        }
    });

    let events = store
        .list_order_events(&run.run_id, 10 * EVENTS)
        .expect("the events");
    assert_eq!(events.len(), WRITERS * EVENTS, "no event lost");
    // Newest first: oldest first, each writer's events are in its order.
    for n in 0..WRITERS {
        let prefix = format!("writer-{n}-");
        let own: Vec<String> = events
            .iter()
            .rev()
            .filter_map(|event| event.client_order_id.clone())
            .filter(|client| client.starts_with(&prefix))
            .collect();
        let expected: Vec<String> = (0..EVENTS).map(|e| format!("{prefix}{e:02}")).collect();
        assert_eq!(own, expected, "writer {n}'s order");
    }
    let state = store
        .load_run_state(&run.run_id)
        .expect("a read")
        .expect("the run");
    let saved = saved.into_inner().expect("the saves");
    let json = |state: &BotRunState| serde_json::to_value(state).expect("JSON");
    let written: BTreeSet<String> = saved.iter().map(|s| json(s).to_string()).collect();
    assert!(
        written.contains(&json(&state).to_string()),
        "the state read back is none that was saved: {state:?}"
    );
}

fn end_racing_cancel<S>(fixture: &Fixture<S>)
where
    S: JobStore + Send,
{
    const ROUNDS: u64 = 8;
    let store = &fixture.store;
    let hash = bundle(store);
    let [ender, canceller] = [(fixture.reopen)(), (fixture.reopen)()];
    for n in 1..=ROUNDS {
        let fill = u8::try_from(n * 2).expect("a fill");
        let new = job(n, hash);
        store.submit_job(&new).expect("a job");
        store.claim_job(10).expect("a claim").expect("the job");
        let together = Barrier::new(2);
        let (ended, cancelled) = std::thread::scope(|scope| {
            let end = scope.spawn(|| {
                together.wait();
                past_contention(|| ender.finish_job(&new.job_id, &succeeded(fill), 20))
            });
            let cancel = scope.spawn(|| {
                together.wait();
                past_contention(|| canceller.cancel_job(&new.job_id, 20))
            });
            (
                end.join().expect("the end"),
                cancel.join().expect("the cancel"),
            )
        });
        let ended = ended.expect("an end");
        let seen = cancelled.expect("a cancel").expect("the job").phase;
        let record = store.job(&new.job_id).expect("a read").expect("the job");
        match record.phase {
            JobPhase::Succeeded => {
                assert!(ended, "round {n}: succeeded, by an end that says it lost");
                assert_eq!(seen, JobPhase::Succeeded, "round {n}: the cancel saw");
                assert_eq!(record.results_json, Some(format!("[\"{fill}\"]")));
                for fill in [fill, fill + 1] {
                    let held = store
                        .load_result(&ResultHash::from_digest([fill; 32]))
                        .expect("a read");
                    assert_eq!(held, Some(vec![fill; 3]), "round {n}: a result listed");
                }
            }
            JobPhase::Cancelled => {
                assert!(!ended, "round {n}: cancelled, by an end that says it won");
                assert_eq!(seen, JobPhase::Cancelled, "round {n}: the cancel saw");
                assert_eq!(record.results_json, None, "round {n}");
                let held = store
                    .load_result(&ResultHash::from_digest([fill; 32]))
                    .expect("a read");
                assert_eq!(held, None, "round {n}: a result of an end that lost");
            }
            other => panic!("round {n}: the job is {other:?}"),
        }
    }
}

fn asked_again_lands_once<S>(fixture: &Fixture<S>)
where
    S: CandleStore + RunJournalStore + JobStore,
{
    let (store, raw) = (&fixture.store, &*fixture.raw);
    let cases = cases::load();

    let batch = across_midnight();
    store.upsert_candles(&market(), &batch).expect("the batch");
    let marks =
        raw.select("SELECT window_start_ms, CAST(id AS TEXT) FROM segment_dirty ORDER BY 1");
    store.upsert_candles(&market(), &batch).expect("again");
    assert_eq!(rows(raw, "candles"), "60");
    assert_eq!(
        raw.select("SELECT window_start_ms, CAST(id AS TEXT) FROM segment_dirty ORDER BY 1"),
        marks,
        "the same candles mark nothing again"
    );

    let run = cases.run("first");
    store
        .create_run(&run, &RunIdentity::recorded(None, None))
        .expect("a run");
    let saved = BotRunState {
        last_processed_open_time_ms: Some(MIDNIGHT),
        ..run.clone()
    };
    store.save_run_state(&saved).expect("a save");
    store.save_run_state(&saved).expect("again");
    let state = store.load_run_state(&run.run_id).expect("a read");
    let json = |state: &BotRunState| serde_json::to_value(state).expect("JSON");
    assert_eq!(state.as_ref().map(json), Some(json(&saved)));
    assert_eq!(rows(raw, "bot_runs"), "1");

    let hash = bundle(store);
    let new = job(1, hash);
    store.submit_job(&new).expect("a job");
    store.claim_job(2).expect("a claim").expect("the job");
    let provenance = NewProvenance {
        identity: InputsIdentity::of(b"inputs"),
        provenance_json: "{}".to_string(),
        segments: vec![SegmentHash::from_digest([0x33; 32])],
        packed: vec![PackedSegment {
            hash: SegmentHash::from_digest([0x33; 32]),
            payload_len: 16,
            data: vec![0x33; 3],
        }],
    };
    assert!(
        store
            .record_provenance(&new.job_id, &provenance, 3)
            .expect("a record")
    );
    assert!(
        !store
            .record_provenance(&new.job_id, &provenance, 4)
            .expect("again")
    );
    assert!(
        store
            .store_job_log(&new.job_id, "{\"lines\":1}", 5)
            .expect("a log")
    );
    assert!(
        !store
            .store_job_log(&new.job_id, "{\"lines\":2}", 6)
            .expect("again")
    );
    assert!(
        store
            .finish_job(&new.job_id, &succeeded(0x51), 7)
            .expect("an end")
    );
    assert!(
        !store
            .finish_job(&new.job_id, &succeeded(0x51), 8)
            .expect("again")
    );
    let record = store.job(&new.job_id).expect("a read").expect("the job");
    assert_eq!(
        (record.phase, record.finished_at_ms),
        (JobPhase::Succeeded, Some(7))
    );
    let recorded = store
        .provenance(&new.job_id)
        .expect("a read")
        .expect("the record");
    assert_eq!(recorded.recorded_at_ms, 3);
    assert_eq!(
        store.job_log(&new.job_id).expect("a read").as_deref(),
        Some("{\"lines\":1}")
    );
    assert_eq!(rows(raw, "job_results"), "2");
    assert_eq!(rows(raw, "job_provenance"), "1");
    assert_eq!(rows(raw, "segments"), "1");

    let order = cases.order("o1");
    store
        .append_order_event(&run.run_id, &order)
        .expect("an event");
    store
        .append_order_event(&run.run_id, &order)
        .expect("again");
    assert_eq!(
        rows(raw, "order_events"),
        "2",
        "an append made again is a second row"
    );
    let trade = cases.trade("t1");
    store
        .append_closed_trade(&run.run_id, &trade)
        .expect("a trade");
    store
        .append_closed_trade(&run.run_id, &trade)
        .expect("again");
    assert_eq!(
        rows(raw, "closed_trades"),
        "2",
        "an append made again is a second row"
    );
}
