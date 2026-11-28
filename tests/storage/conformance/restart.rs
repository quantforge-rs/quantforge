//! What a store's answers are worth once its database's server has gone
//! down and come back (`docs/storage-durability.md`, "What a commit
//! survives"): every write it answered is there after a clean restart and
//! after a crash, for the store that saw them and for one opened afterwards,
//! and a transaction in flight at a crash leaves nothing. SQLite has no
//! server to restart, so on SQLite these hold a store opened again on its
//! file to the same; its process dying with a write in flight is
//! `tests/storage/crash.rs`'s.

use quantforge::{
    CandleStore, InputsIdentity, JobId, JobStore, NewProvenance, PackedSegment, RunIdentity,
    RunJournalStore, SegmentHash, SegmentStore, StoreControl,
};

use super::cases;
use super::recovery::{
    MIDNIGHT, MINUTE, across_midnight, bundle, candle, job, market, rows, stored, succeeded,
};
use super::{Coded, Fixture};

/// The checks coded here: id and statement.
pub const CHECKS: &[(&str, &str)] = &[
    (
        "restart.committed_rows_survive",
        "every write the store answered before its database's server restarted, cleanly or in a crash, is there once it is back, for the store that saw it and for one opened afterwards, and the store's settings still hold",
    ),
    (
        "restart.uncommitted_rows_are_gone",
        "a transaction in flight when its writer's server crashed leaves nothing once the server is back, and the store writes the same rows afterwards",
    ),
];

pub fn check<S>(id: &str) -> Coded<S>
where
    S: CandleStore + SegmentStore + RunJournalStore + JobStore + StoreControl,
{
    match id {
        "restart.committed_rows_survive" => committed_rows_survive,
        "restart.uncommitted_rows_are_gone" => uncommitted_rows_are_gone,
        other => panic!("no restart check {other}"),
    }
}

/// Everything the store says of what the check wrote, as text.
fn told<S>(store: &S, run_id: &str, job_ids: &[&JobId]) -> Vec<String>
where
    S: CandleStore + SegmentStore + RunJournalStore + JobStore,
{
    let mut told = vec![format!("{:?}", stored(store))];
    let plan = store
        .resolve_segments(&market(), MIDNIGHT - 30 * MINUTE, MIDNIGHT + 29 * MINUTE)
        .expect("the plan");
    told.push(format!("{plan:?}"));
    for segment in &plan.segments {
        let bytes = store.load_segment(&segment.hash).expect("a read");
        told.push(format!("{}: {:?}", segment.hash, bytes.map(hex::encode)));
    }
    let json = |value: serde_json::Value| value.to_string();
    let run = store.load_run_state(run_id).expect("a read");
    told.push(json(serde_json::to_value(run).expect("JSON")));
    let events = store.list_order_events(run_id, 100).expect("the events");
    told.push(json(serde_json::to_value(events).expect("JSON")));
    let trades = store.list_closed_trades(run_id, 100).expect("the trades");
    told.push(json(serde_json::to_value(trades).expect("JSON")));
    told.push(format!("{:?}", store.jobs(100).expect("the jobs")));
    for job_id in job_ids {
        told.push(format!("{:?}", store.job_log(job_id).expect("a log")));
        told.push(format!("{:?}", store.provenance(job_id).expect("a record")));
    }
    for fill in [0x51u8, 0x52] {
        let hash = quantforge::ResultHash::from_digest([fill; 32]);
        let held = store.load_result(&hash).expect("a read");
        told.push(format!("{hash}: {:?}", held.map(hex::encode)));
    }
    told
}

/// The server restarted, where the backend has one: it started since.
fn restarted(raw: &dyn super::Raw, before: &Option<String>) {
    if before.is_some() {
        assert_ne!(&raw.server_start(), before, "the server never restarted");
    }
}

fn committed_rows_survive<S>(fixture: &Fixture<S>)
where
    S: CandleStore + SegmentStore + RunJournalStore + JobStore + StoreControl,
{
    let (store, raw) = (&fixture.store, &*fixture.raw);
    let cases = cases::load();

    // Before a clean restart: candles and their segment, a run and an
    // event, two jobs queued.
    store
        .upsert_candles(&market(), &across_midnight())
        .expect("the candles");
    store.refresh_segments(&market()).expect("a refresh");
    let run = cases.run("first");
    store
        .create_run(&run, &RunIdentity::recorded(None, None))
        .expect("a run");
    store
        .append_order_event(&run.run_id, &cases.order("o1"))
        .expect("an event");
    let hash = bundle(store);
    let (first, second) = (job(1, hash), job(2, hash));
    store.submit_job(&first).expect("a job");
    store.submit_job(&second).expect("a job");
    let job_ids = [&first.job_id, &second.job_id];
    let before_restart = told(store, &run.run_id, &job_ids);
    let started = raw.server_start();
    raw.restart_server(false);
    restarted(raw, &started);
    assert_eq!(
        told(store, &run.run_id, &job_ids),
        before_restart,
        "the store that saw the clean restart"
    );
    assert_eq!(
        told(&(fixture.reopen)(), &run.run_id, &job_ids),
        before_restart,
        "a store opened after the clean restart"
    );

    // After it, before a crash: another event, a closed trade and a new
    // state, and the first job run to its end, provenance and log first.
    store
        .append_order_event(&run.run_id, &cases.order("o2"))
        .expect("an event after the restart");
    store
        .append_closed_trade(&run.run_id, &cases.trade("t1"))
        .expect("a trade");
    let state = quantforge::BotRunState {
        last_processed_open_time_ms: Some(MIDNIGHT),
        ..run.clone()
    };
    store.save_run_state(&state).expect("a save");
    store.claim_job(3).expect("a claim").expect("the first job");
    let packed = PackedSegment {
        hash: SegmentHash::from_digest([0x33; 32]),
        payload_len: 16,
        data: vec![0x33; 3],
    };
    let provenance = NewProvenance {
        identity: InputsIdentity::of(b"inputs"),
        provenance_json: "{}".to_string(),
        segments: vec![packed.hash],
        packed: vec![packed],
    };
    assert!(
        store
            .record_provenance(&first.job_id, &provenance, 4)
            .expect("a record")
    );
    assert!(
        store
            .store_job_log(&first.job_id, "{\"lines\":[]}", 5)
            .expect("a log")
    );
    assert!(
        store
            .finish_job(&first.job_id, &succeeded(0x51), 6)
            .expect("an end")
    );

    let before = told(store, &run.run_id, &job_ids);
    let migrations = rows(raw, "schema_migrations");
    let started = raw.server_start();
    raw.restart_server(true);
    restarted(raw, &started);
    assert_eq!(
        told(store, &run.run_id, &job_ids),
        before,
        "the store that saw the crash"
    );
    let reopened = (fixture.reopen)();
    assert_eq!(
        told(&reopened, &run.run_id, &job_ids),
        before,
        "a store opened afterwards"
    );
    let report = store.durability().expect("the report");
    assert!(report.is_met(), "{:?}", report.problem());
    assert_eq!(
        rows(raw, "schema_migrations"),
        migrations,
        "a store opened after the crash migrates nothing again"
    );
}

fn uncommitted_rows_are_gone<S>(fixture: &Fixture<S>)
where
    S: CandleStore + SegmentStore + RunJournalStore + JobStore + StoreControl,
{
    let (store, raw) = (&fixture.store, &*fixture.raw);
    let committed = candle(MIDNIGHT - MINUTE);
    store
        .upsert_candles(&market(), std::slice::from_ref(&committed))
        .expect("a candle");
    let started = raw.server_start();
    let held = raw.hold_uncommitted(&format!(
        "INSERT INTO candles (exchange, symbol, interval, open_time_ms, close_time_ms, open, \
         high, low, close, volume, trades) VALUES ('bybit_spot', 'BTCUSDT', '1m', {open}, {close}, \
         '100.10', '100.10', '100.10', '100.10', '1', 3); \
         INSERT INTO segment_dirty (exchange, symbol, interval, window_start_ms) \
         VALUES ('bybit_spot', 'BTCUSDT', '1m', {open});",
        open = MIDNIGHT,
        close = MIDNIGHT + MINUTE - 1
    ));
    raw.restart_server(true);
    restarted(raw, &started);
    drop(held);
    assert_eq!(
        stored(store),
        [cases::CandleText::of(&committed)],
        "nothing of the transaction in flight"
    );
    assert_eq!(
        rows(raw, "segment_dirty"),
        "1",
        "only the committed candle's mark"
    );

    store
        .upsert_candles(&market(), &[candle(MIDNIGHT)])
        .expect("the same candle, by the store");
    assert_eq!(stored(store).len(), 2);
    assert_eq!(rows(raw, "segment_dirty"), "2");
}
