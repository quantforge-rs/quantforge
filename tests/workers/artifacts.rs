//! What a server answers once its store no longer holds an artifact as it
//! was recorded, the same on each store: a job run on the frozen day
//! (`frozen`) in a real worker, then, behind the server's back, a candle
//! corrected, or a segment, a bundle, a result, a provenance or a log
//! altered or deleted, in plain SQL on the store's own tables.
//!
//! A correction changes what history lists and nothing a job ran on.
//! Everything else is found out by its name: nothing altered is served,
//! shown or run, a rerun is refused naming every part that is not held as
//! recorded, and what is put back is taken as it was. On SQLite and, where
//! `QUANTFORGE_TEST_POSTGRES_URL` names a server, on PostgreSQL, each
//! answer in the same words.

use std::net::SocketAddr;
use std::time::Duration;

use quantforge::protocol::ContentHash;
use quantforge::protocol::segments::CandleRange;
use quantforge::storage::segments;
use quantforge::{
    BundleHash, CandleStore, JobId, JobStore, ResultHash, SegmentHash, SegmentStore, ms_to_rfc3339,
};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::backends::{Backend, client, ended, market, upload};
use crate::frozen::{
    FIRST, LAST, MIDNIGHT, body, candles_path, get, json_of, ran, segment, sma_cross, stored,
    submission, submit, text, whole_log,
};
use crate::provenance::{provenance, serve, served, verified};
use crate::support::{Pool, bundle, roomy};

/// A refusal: its status, its code and its message. An answer that is no
/// error envelope, such as a file sent where a refusal was due, has neither.
async fn refusal(response: reqwest::Response) -> (u16, String, String) {
    let status = response.status().as_u16();
    let body = response.bytes().await.expect("a body");
    let envelope: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let said = |field: &str| {
        envelope["error"][field]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    (status, said("code"), said("message"))
}

fn refused(status: u16, code: &str, message: String) -> (u16, String, String) {
    (status, code.to_string(), message)
}

/// What the server answers a request for the job's rerun.
async fn rerun_asked(address: SocketAddr, job: &str) -> reqwest::Response {
    client()
        .post(format!("http://{address}/v1/backtests/{job}/rerun"))
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .expect("a response")
}

fn segment_name(hash: &ContentHash) -> SegmentHash {
    SegmentHash::from_digest(*hash.digest())
}

/// The bytes the store keeps of a segment.
fn kept_segment<B: Backend>(backend: &B, hash: &ContentHash) -> Vec<u8> {
    backend
        .store()
        .load_segment(&segment_name(hash))
        .expect("a read")
        .expect("the segment")
}

/// A correction to each half of the day, the packed window packed again,
/// changes what history lists, and nothing a job ran on: the segments the
/// job read stay served under their names, its provenance stands as it was
/// recorded, and its rerun comes out the same. A job over the corrected
/// day is another job.
async fn a_correction_changes_what_history_lists_and_nothing_a_job_ran_on<B: Backend>(backend: &B) {
    let day = stored(backend);
    let pool = Pool::start(1, roomy());
    let (address, _jobs) = serve(served(backend), &pool).await;
    let job = ran(address).await;
    let recorded = provenance(address, &job).await;
    let [first, second] = &recorded.inputs.data.segments[..] else {
        panic!("two segments, not {:?}", recorded.inputs.data.segments);
    };
    let before = (
        segment(address, &first.hash).await.0,
        segment(address, &second.hash).await.0,
    );

    // A bar of the packed half and a bar of the other, each at another
    // close, and the packed window packed again.
    let mut corrected = [day[100].clone(), day[1000].clone()];
    for bar in &mut corrected {
        bar.close = Decimal::new(1, 8);
    }
    let store = backend.store();
    store
        .upsert_candles(&market(), &corrected)
        .expect("the corrections");
    let refreshed = store.refresh_segments(&market()).expect("a refresh");
    assert_eq!(refreshed.built, 1, "{refreshed:?}");

    // History lists another segment for the first half, which holds the
    // corrected bar, and sends the second half's with its tip.
    let range: CandleRange =
        serde_json::from_value(json_of(address, &candles_path(FIRST, LAST)).await)
            .expect("a range");
    let [packed] = &range.segments[..] else {
        panic!("one segment, not {:?}", range.segments);
    };
    assert_ne!(packed.hash, first.hash);
    let (_, opened) = segment(address, &packed.hash).await;
    assert_eq!(text(&opened[100]), text(&corrected[0]));
    assert_eq!(range.tip[280].close.to_string(), "0.00000001");

    // What the job read is served as it was, under the names it recorded.
    assert!(segment(address, &first.hash).await.0 == before.0);
    assert!(segment(address, &second.hash).await.0 == before.1);
    assert_eq!(provenance(address, &job).await, recorded);
    verified(address, &job, &recorded).await;

    // A job over the corrected day reads other segments, under another
    // identity; and each is rerun to its own result.
    let next = ran(address).await;
    let after = provenance(address, &next).await;
    assert_ne!(after.identity, recorded.identity);
    assert_eq!(after.inputs.data.segments[0].hash, packed.hash);
    assert_ne!(after.inputs.data.segments[1].hash, second.hash);
    verified(address, &next, &after).await;
    verified(address, &job, &recorded).await;
}

/// A segment altered is never served, and one deleted is not there: a rerun
/// is refused naming both, a job that would read the altered one fails
/// before it runs, and both put back are taken as they were.
async fn a_segment_altered_or_lost_is_never_served_and_refuses_the_rerun_that_names_it<
    B: Backend,
>(
    backend: &B,
) {
    stored(backend);
    let pool = Pool::start(1, roomy());
    let (address, _jobs) = serve(served(backend), &pool).await;
    let job = ran(address).await;
    let recorded = provenance(address, &job).await;
    let [first, second] = &recorded.inputs.data.segments[..] else {
        panic!("two segments, not {:?}", recorded.inputs.data.segments);
    };
    let kept = (
        kept_segment(backend, &first.hash),
        kept_segment(backend, &second.hash),
    );

    // The second half's bytes under the first half's name, a segment that
    // reads and is not the one named; and the second half's own row gone.
    backend.execute(&format!(
        "UPDATE segments SET data = {} WHERE hash = '{}'",
        backend.blob(&kept.1),
        first.hash
    ));
    backend.execute(&format!(
        "DELETE FROM segments WHERE hash = '{}'",
        second.hash
    ));
    assert_eq!(
        refusal(get(address, &format!("/v1/segments/{}", first.hash)).await).await,
        refused(
            500,
            "internal",
            format!("the server's copy of segment {} is damaged", first.hash)
        )
    );
    assert_eq!(
        refusal(get(address, &format!("/v1/segments/{}", second.hash)).await).await,
        refused(
            404,
            "not_found",
            format!("the server holds no segment {}", second.hash)
        )
    );
    assert_eq!(
        refusal(rerun_asked(address, &job).await).await,
        refused(
            409,
            "conflict",
            format!(
                "job {job} cannot be rerun: the server's copy of segment {} is altered: the \
                 payload hashes to {}, not to {}; the server no longer holds segment {}, which \
                 held the bars from {} to {}",
                first.hash,
                second.hash,
                first.hash,
                second.hash,
                ms_to_rfc3339(MIDNIGHT),
                ms_to_rfc3339(LAST)
            )
        )
    );

    // A job over the day reads its first half from the segment the index
    // names: it fails before any worker runs it, and records nothing.
    let next = submit(address, &recorded.inputs.code_hash).await;
    let state = ended(address, &next).await;
    assert_eq!(
        state["error"],
        json!({
            "code": "internal",
            "message": format!("the server's copy of segment {} is damaged", first.hash),
        }),
        "{state}"
    );
    assert_eq!(
        refusal(get(address, &format!("/v1/backtests/{next}/provenance")).await).await,
        refused(
            409,
            "conflict",
            format!(
                "job {next} has no provenance: it ended before the server read its inputs, or a \
                 build that recorded none ran it"
            )
        )
    );

    // Each put back as it was: served, and rerun to the same result.
    backend.execute(&format!(
        "UPDATE segments SET data = {} WHERE hash = '{}'",
        backend.blob(&kept.0),
        first.hash
    ));
    let payload = segments::decompress(&kept.1).expect("a payload");
    backend.execute(&format!(
        "INSERT INTO segments (hash, format, payload_len, data) VALUES ('{}', 1, {}, {})",
        second.hash,
        payload.len(),
        backend.blob(&kept.1)
    ));
    assert!(segment(address, &first.hash).await.0 == kept.0);
    assert!(segment(address, &second.hash).await.0 == kept.1);
    verified(address, &job, &recorded).await;
}

/// Other code under a bundle's name is found out by its hash: the rerun is
/// refused, and a job of it fails before it runs. A bundle deleted refuses
/// the rerun and a submission, and uploaded again it is what it was.
async fn a_bundle_altered_or_lost_refuses_the_rerun_and_the_jobs_that_name_it<B: Backend>(
    backend: &B,
) {
    stored(backend);
    let pool = Pool::start(1, roomy());
    let (address, _jobs) = serve(served(backend), &pool).await;
    let job = ran(address).await;
    let recorded = provenance(address, &job).await;
    let code_hash = recorded.inputs.code_hash;
    let name = BundleHash::from_digest(*code_hash.digest());
    let held = |backend: &B| backend.store().load_bundle(&name).expect("a read");
    let kept = held(backend).expect("the bundle");

    // Another bundle's tar under this one's name: it reads back as a
    // bundle, and is not the one the job names.
    let other = bundle(r#"workload = "report""#).canonical_tar();
    let other_digest: [u8; 32] = Sha256::digest(&other).into();
    backend.execute(&format!(
        "UPDATE bundles SET data = {} WHERE code_hash = '{code_hash}'",
        backend.blob(&other)
    ));
    assert_eq!(
        refusal(rerun_asked(address, &job).await).await,
        refused(
            409,
            "conflict",
            format!(
                "job {job} cannot be rerun: the server's copy of bundle {code_hash} is altered: \
                 it hashes to {}",
                ContentHash::sha256(other_digest)
            )
        )
    );
    let next = submit(address, &code_hash).await;
    let state = ended(address, &next).await;
    assert_eq!(
        state["error"],
        json!({"code": "internal", "message": "the server cannot read the job's bundle"}),
        "{state}"
    );

    backend.execute(&format!(
        "DELETE FROM bundles WHERE code_hash = '{code_hash}'"
    ));
    assert_eq!(held(backend), None);
    assert_eq!(
        refusal(rerun_asked(address, &job).await).await,
        refused(
            409,
            "conflict",
            format!("job {job} cannot be rerun: the server no longer holds bundle {code_hash}")
        )
    );
    assert_eq!(
        refusal(submission(address, &code_hash).await).await,
        refused(
            400,
            "invalid_request",
            format!(
                "the server holds no bundle {code_hash}; upload it first with PUT \
                 /v1/bundles/{code_hash}"
            )
        )
    );

    // Uploaded again, it is the bundle it was, and the job reruns from it.
    assert_eq!(upload(address, &sma_cross()).await, code_hash);
    assert!(held(backend).as_deref() == Some(kept.as_slice()));
    verified(address, &job, &recorded).await;
}

/// A result altered or deleted is never sent: the file's route and the
/// summary's refuse, a client that holds the file is told so without a
/// read, the files left whole are still sent, and what is put back is.
async fn a_result_altered_or_lost_is_never_sent<B: Backend>(backend: &B) {
    stored(backend);
    let pool = Pool::start(1, roomy());
    let (address, _jobs) = serve(served(backend), &pool).await;
    let job = ran(address).await;
    let recorded = provenance(address, &job).await;
    let listed = recorded.results.clone().expect("the results");
    let [metrics, trades, equity] = &listed[..] else {
        panic!("three results, not {listed:?}");
    };
    let store = backend.store();
    let kept = |hash: &ContentHash| {
        store
            .load_result(&ResultHash::from_digest(*hash.digest()))
            .expect("a read")
            .expect("the result")
    };
    let stored_as = [kept(&metrics.hash), kept(&trades.hash), kept(&equity.hash)];
    let path = |file: &str| format!("/v1/backtests/{job}/result/{file}");
    let whole = [
        body(address, &path("metrics.json")).await,
        body(address, &path("trades.arrow")).await,
        body(address, &path("equity.arrow")).await,
    ];

    // The curve's stored bytes under the trades' name: a file that unpacks,
    // and is not the one the job lists.
    backend.execute(&format!(
        "UPDATE job_results SET data = {} WHERE hash = '{}'",
        backend.blob(&stored_as[2]),
        trades.hash
    ));
    let damaged = |result: &str| {
        refused(
            500,
            "internal",
            format!("the server's copy of job {job}'s {result} result is damaged"),
        )
    };
    assert_eq!(
        refusal(get(address, &path("trades.arrow")).await).await,
        damaged("trades")
    );
    let cached = client()
        .get(format!("http://{address}{}", path("trades.arrow")))
        .header("if-none-match", format!("\"{}\"", trades.hash))
        .send()
        .await
        .expect("a response");
    assert_eq!(cached.status(), 304);
    assert!(body(address, &path("equity.arrow")).await == whole[2]);

    // The summary's row gone: neither it nor the result's listing is sent.
    backend.execute(&format!(
        "DELETE FROM job_results WHERE hash = '{}'",
        metrics.hash
    ));
    assert_eq!(
        refusal(get(address, &path("metrics.json")).await).await,
        damaged("metrics")
    );
    assert_eq!(
        refusal(get(address, &format!("/v1/backtests/{job}/result")).await).await,
        damaged("metrics")
    );

    // The job reads as it did, and what it ran on: a rerun holds what it
    // produces to the hashes the job lists, which nothing changed.
    let status = json_of(address, &format!("/v1/backtests/{job}")).await;
    assert_eq!(status["state"]["kind"], "succeeded");
    assert_eq!(provenance(address, &job).await, recorded);
    verified(address, &job, &recorded).await;

    // Each put back as it was: the same files again, byte for byte.
    backend.execute(&format!(
        "UPDATE job_results SET data = {} WHERE hash = '{}'",
        backend.blob(&stored_as[1]),
        trades.hash
    ));
    backend.execute(&format!(
        "INSERT INTO job_results (hash, size_bytes, data, stored_at_ms) VALUES ('{}', {}, {}, 0)",
        metrics.hash,
        metrics.size_bytes,
        backend.blob(&stored_as[0])
    ));
    for (file, bytes) in ["metrics.json", "trades.arrow", "equity.arrow"]
        .into_iter()
        .zip(&whole)
    {
        assert!(&body(address, &path(file)).await == bytes, "{file}");
    }
}

/// A provenance that no longer hashes to its identity is never shown and
/// never rerun from, one deleted is said to be missing, and one put back
/// is what it was; a log that does not read is refused, and one deleted
/// reads as the log of a job that wrote nothing.
async fn a_provenance_or_a_log_altered_is_never_shown<B: Backend>(backend: &B) {
    stored(backend);
    let pool = Pool::start(1, roomy());
    let (address, _jobs) = serve(served(backend), &pool).await;
    let job = ran(address).await;
    let recorded = provenance(address, &job).await;
    let id = JobId::new(job.as_str()).expect("a job id");
    let kept = backend
        .store()
        .provenance(&id)
        .expect("a read")
        .expect("the record");
    let shown = format!("/v1/backtests/{job}/provenance");
    let damaged = refused(
        500,
        "internal",
        format!("the server's copy of job {job}'s provenance is damaged"),
    );

    // The fee the job ran with, changed in its record: the inputs no longer
    // hash to the identity they were recorded under.
    backend.execute(&format!(
        "UPDATE job_provenance SET provenance_json = replace(provenance_json, \
         '\"fee_bps\":\"10\"', '\"fee_bps\":\"1\"') WHERE job_id = '{job}'"
    ));
    let altered = backend.store().provenance(&id).expect("a read");
    assert_ne!(altered.as_ref(), Some(&kept), "the record was not altered");
    assert_eq!(refusal(get(address, &shown).await).await, damaged);
    assert_eq!(refusal(rerun_asked(address, &job).await).await, damaged);

    // The record as it was, under another identity.
    let json = kept.provenance_json.replace('\'', "''");
    backend.execute(&format!(
        "UPDATE job_provenance SET provenance_json = '{json}', identity = 'sha256:{}' \
         WHERE job_id = '{job}'",
        "0".repeat(64)
    ));
    assert_eq!(refusal(get(address, &shown).await).await, damaged);
    assert_eq!(refusal(rerun_asked(address, &job).await).await, damaged);

    // Deleted, the job is one that recorded none.
    backend.execute(&format!(
        "DELETE FROM job_provenance WHERE job_id = '{job}'"
    ));
    let none = refused(
        409,
        "conflict",
        format!(
            "job {job} has no provenance: it ended before the server read its inputs, or a build \
             that recorded none ran it"
        ),
    );
    assert_eq!(refusal(get(address, &shown).await).await, none);
    assert_eq!(refusal(rerun_asked(address, &job).await).await, none);

    // Put back as the store kept it: shown as it was, and rerun from.
    backend.execute(&format!(
        "INSERT INTO job_provenance (job_id, identity, provenance_json, backend, schema_version, \
         recorded_at_ms) VALUES ('{job}', '{}', '{json}', '{}', {}, {})",
        kept.identity, kept.backend, kept.schema_version, kept.recorded_at_ms
    ));
    assert_eq!(provenance(address, &job).await, recorded);
    verified(address, &job, &recorded).await;

    // A job that writes three lines, read by another server on the store,
    // which holds nothing of the job but what the store keeps.
    let talks = upload(address, &bundle("workload = \"log\"\nlines = 3")).await;
    let talker = submit(address, &talks).await;
    assert_eq!(ended(address, &talker).await["kind"], "succeeded");
    whole_log(address, &talker).await;
    let (other, _other_jobs) = serve(served(backend), &pool).await;
    let log = format!("/v1/backtests/{talker}/logs");
    let read = json_of(other, &log).await;
    assert_eq!(read["lines"].as_array().map(Vec::len), Some(3), "{read}");
    assert_eq!(read["complete"], true);

    backend.execute(&format!(
        "UPDATE job_logs SET log_json = 'not json' WHERE job_id = '{talker}'"
    ));
    assert_eq!(
        refusal(get(other, &log).await).await,
        refused(
            500,
            "internal",
            format!("the server cannot read the log of job {talker}")
        )
    );
    let status = json_of(other, &format!("/v1/backtests/{talker}")).await;
    assert_eq!(status["state"]["kind"], "succeeded");

    backend.execute(&format!("DELETE FROM job_logs WHERE job_id = '{talker}'"));
    assert_eq!(
        json_of(other, &log).await,
        json!({"job_id": talker, "lines": [], "dropped_lines": 0, "next_after": 0,
               "complete": true})
    );
}

/// Each scenario as a test per backend: `<scenario>::sqlite`, and
/// `<scenario>::postgres` with the feature.
macro_rules! on_each_backend {
    ($($scenario:ident),* $(,)?) => {$(
        mod $scenario {
            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn sqlite() {
                super::$scenario(&crate::backends::Sqlite::new()).await;
            }

            #[cfg(feature = "postgres")]
            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn postgres() {
                if let Some(backend) = crate::backends::postgres::Postgres::new() {
                    super::$scenario(&backend).await;
                }
            }
        }
    )*};
}

on_each_backend!(
    a_correction_changes_what_history_lists_and_nothing_a_job_ran_on,
    a_segment_altered_or_lost_is_never_served_and_refuses_the_rerun_that_names_it,
    a_bundle_altered_or_lost_refuses_the_rerun_and_the_jobs_that_name_it,
    a_result_altered_or_lost_is_never_sent,
    a_provenance_or_a_log_altered_is_never_shown,
);
