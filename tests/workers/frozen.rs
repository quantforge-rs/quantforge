//! The frozen day through a server, from history to a verified rerun, on
//! each store. The goldens' candles (`tests/fixtures/golden/`,
//! `docs/golden-parity.md`) are stored as a sync leaves them: the first half
//! of the day in a packed segment, the second in the window no refresh packs
//! yet. A client reads the day back over the history routes; a job over it
//! plays the decisions the goldens record in a real worker; its result is
//! the goldens', digit for digit; its provenance names the segment history
//! serves and the one packed for the job; and a rerun from that record comes
//! out the same. The strategy itself, written in Python, is run over the
//! same day by a server in the Python package's suite
//! (`quantforge-py/tests/test_worker_jobs.py`). On SQLite and, where `QUANTFORGE_TEST_POSTGRES_URL` names a
//! server, on PostgreSQL; with the server, the two stores answer every step
//! with the same bytes, and only where the provenance was recorded differs.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use quantforge::protocol::ContentHash;
use quantforge::protocol::bundle::Bundle;
use quantforge::protocol::jobs::{
    JobResult, ProvenanceInputs, ProvenanceSegment, ProvenanceStrategy, RerunVerdict,
};
use quantforge::protocol::results::{decode_equity, decode_trades};
use quantforge::protocol::segments::{CandleRange, MarketIndex};
use quantforge::storage::segments;
use quantforge::{Candle, CandleStore, SegmentHash, SegmentStore, TimestampMs};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::backends::{Backend, Sqlite, client, ended, market, upload};
use crate::provenance::{provenance, rerun, serve, served};
use crate::results::backtest;
use crate::support::{MINUTE, Pool, bundle, roomy};

/// The dataset and the results of it, from the repository's root: both
/// frozen, the second naming the first by its hash.
const CANDLES: &str = "tests/fixtures/golden/candles.csv";
const EXPECTED: &str = "tests/fixtures/golden/sma_cross.json";

/// Noon on 2026-01-01, UTC: the day's first bar.
pub(crate) const FIRST: TimestampMs = 1_767_268_800_000;
/// The first bar of the day's second half: midnight, where the store's next
/// one-day window begins.
pub(crate) const MIDNIGHT: TimestampMs = FIRST + 720 * MINUTE;
/// The day's last bar, a minute before noon on the 2nd.
pub(crate) const LAST: TimestampMs = FIRST + 1439 * MINUTE;

/// A file of the repository, as text.
fn read(path: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
}

/// A decimal from its text, with every digit and every decimal place.
fn decimal(text: &str) -> Decimal {
    Decimal::from_str_exact(text).unwrap_or_else(|error| panic!("{text:?} is no decimal: {error}"))
}

/// The frozen day's candles, each decimal with the digits its file has.
pub(crate) fn day() -> Vec<Candle> {
    let text = read(CANDLES);
    let mut lines = text.lines();
    assert_eq!(
        lines.next(),
        Some("open_time_ms,close_time_ms,open,high,low,close,volume,trades")
    );
    lines
        .map(|line| {
            let fields: Vec<&str> = line.split(',').collect();
            let [opened, closed, open, high, low, close, volume, trades] = fields[..] else {
                panic!("{line:?} has {} fields, not 8", fields.len());
            };
            Candle {
                open_time_ms: opened.parse().expect("an open time"),
                close_time_ms: closed.parse().expect("a close time"),
                open: decimal(open),
                high: decimal(high),
                low: decimal(low),
                close: decimal(close),
                volume: decimal(volume),
                trades: (!trades.is_empty()).then(|| trades.parse().expect("a trade count")),
            }
        })
        .collect()
}

/// The goldens, which are of this file of candles, by its hash: the
/// `decisions` on every bar of the day, and the `result` the engine made of
/// them.
fn goldens() -> Value {
    let document: Value = serde_json::from_str(&read(EXPECTED)).expect("the goldens");
    assert_eq!(
        document["dataset"]["sha256"],
        hex::encode(Sha256::digest(read(CANDLES).as_bytes())),
        "the goldens are of other candles"
    );
    document
}

/// The bars of the day the goldens' decision on is `decision`, counted from
/// 1 as a strategy is handed them.
fn decided(decision: &str) -> Vec<usize> {
    let goldens = goldens();
    let decisions = goldens["decisions"].as_array().expect("the decisions");
    assert_eq!(decisions.len(), 1440, "one for every bar");
    (1..)
        .zip(decisions)
        .filter(|(_, made)| *made == decision)
        .map(|(bar, _)| bar)
        .collect()
}

/// A candle as text, every decimal with its scale.
pub(crate) fn text(candle: &Candle) -> String {
    format!(
        "{} {} {} {} {} {} {} {:?}",
        candle.open_time_ms,
        candle.close_time_ms,
        candle.open,
        candle.high,
        candle.low,
        candle.close,
        candle.volume,
        candle.trades
    )
}

/// Holds `read` to the bars `expected`, and names the first that differs:
/// a day of bars is too long to print.
fn same_bars(read: &[String], expected: &[String], what: &str) {
    assert_eq!(read.len(), expected.len(), "{what}: how many bars");
    for (at, (one, other)) in read.iter().zip(expected).enumerate() {
        assert_eq!(one, other, "{what}: bar {at}");
    }
}

/// The store as a sync of the day leaves it: every candle, and the window
/// below the newest one packed.
pub(crate) fn stored<B: Backend>(backend: &B) -> Vec<Candle> {
    let day = day();
    assert_eq!(
        (day.len(), day[0].open_time_ms, day[1439].open_time_ms),
        (1440, FIRST, LAST)
    );
    let store = backend.store();
    store.upsert_candles(&market(), &day).expect("the day");
    let refreshed = store.refresh_segments(&market()).expect("a refresh");
    assert_eq!(refreshed.built, 1, "{refreshed:?}");
    day
}

pub(crate) async fn get(address: SocketAddr, path: &str) -> reqwest::Response {
    client()
        .get(format!("http://{address}{path}"))
        .send()
        .await
        .expect("a response")
}

/// The body of an answer that has to be a `200`.
pub(crate) async fn body(address: SocketAddr, path: &str) -> Vec<u8> {
    let response = get(address, path).await;
    assert_eq!(response.status(), 200, "{path}");
    response.bytes().await.expect("a body").to_vec()
}

async fn text_of(address: SocketAddr, path: &str) -> String {
    String::from_utf8(body(address, path).await).expect("text")
}

pub(crate) async fn json_of(address: SocketAddr, path: &str) -> Value {
    serde_json::from_slice(&body(address, path).await).expect("json")
}

/// The path of the day's range, or of a part of it, on the history route.
pub(crate) fn candles_path(start: TimestampMs, end: TimestampMs) -> String {
    format!(
        "/v1/candles?exchange=binance&category=spot&symbol=BTCUSDT&interval=1m\
         &start_open_ms={start}&end_open_ms={end}"
    )
}

/// A segment as the history route serves it: its bytes, and the candles
/// they open to under its name.
pub(crate) async fn segment(address: SocketAddr, hash: &ContentHash) -> (Vec<u8>, Vec<Candle>) {
    let bytes = body(address, &format!("/v1/segments/{hash}")).await;
    let name = SegmentHash::from_digest(*hash.digest());
    let candles = segments::open(&bytes, &name).expect("a segment that matches its name");
    (bytes, candles)
}

/// A bundle that plays the goldens' decisions, each on its bar.
pub(crate) fn played() -> Bundle {
    bundle(&backtest(&(decided("LongAllIn"), decided("Flat"))))
}

/// What a server answers a submission of the bundle named `hash` over the
/// day, under the goldens' settings.
pub(crate) async fn submission(address: SocketAddr, hash: &ContentHash) -> reqwest::Response {
    let body = json!({
        "bundle": hash.to_string(),
        "data": {"exchange": "binance", "category": "spot", "symbol": "BTCUSDT",
                 "interval": "1m", "start_open_ms": FIRST, "end_open_ms": LAST},
        "backtest": {"initial_cash": "10000", "fee_bps": "10", "close_out_at_end": true},
    });
    client()
        .post(format!("http://{address}/v1/backtests"))
        .json(&body)
        .send()
        .await
        .expect("a response")
}

/// Submits a job of the bundle named `hash` over the day, and answers its
/// ID.
pub(crate) async fn submit(address: SocketAddr, hash: &ContentHash) -> String {
    let response = submission(address, hash).await;
    assert_eq!(response.status(), 201);
    let status: Value = response.json().await.expect("a status");
    status["job_id"].as_str().expect("a job id").to_string()
}

/// Runs the goldens' decisions over the day to its end, and answers the
/// job's ID once it has succeeded.
pub(crate) async fn ran(address: SocketAddr) -> String {
    let hash = upload(address, &played()).await;
    let job = submit(address, &hash).await;
    let state = ended(address, &job).await;
    assert_eq!(state["kind"], "succeeded", "{state}");
    job
}

/// The first page of a job's log once it says the log is complete: a job's
/// end is written before its log is said to have ended.
pub(crate) async fn whole_log(address: SocketAddr, job: &str) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let page = json_of(address, &format!("/v1/backtests/{job}/logs")).await;
        if page["complete"] == true {
            return page;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the log of job {job} is not complete: {page}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// `value` without its `job_id`, which no two runs share.
fn unnamed(mut value: Value) -> Value {
    value.as_object_mut().expect("an object").remove("job_id");
    value
}

/// What a server told of the frozen day, the job's name and the clock
/// aside: everything two stores have to say alike.
#[cfg_attr(
    not(feature = "postgres"),
    allow(
        dead_code,
        reason = "two stores are compared where there is a PostgreSQL"
    )
)]
struct Told {
    markets: String,
    range: String,
    /// Each segment the day's bars are read from, by name, as it is served.
    segments: Vec<(String, Vec<u8>)>,
    /// The submission as the server accepted it.
    submission: Value,
    /// The job's summary, and each file of its result: its name, its hash
    /// and its bytes.
    metrics: Value,
    results: Vec<(String, String, Vec<u8>)>,
    /// What the job ran on, the identity of it, and the strategy.
    inputs: ProvenanceInputs,
    identity: ContentHash,
    strategy: ProvenanceStrategy,
    schema_version: u32,
    log: Value,
    rerun: Value,
    /// Where the provenance was recorded: the one thing that differs.
    backend: String,
}

/// The whole chain on one store, each link held to the frozen files.
async fn the_frozen_day<B: Backend>(backend: &B) -> Told {
    let day = stored(backend);
    let whole: Vec<String> = day.iter().map(text).collect();
    let pool = Pool::start(1, roomy());
    let (address, _jobs) = serve(served(backend), &pool).await;

    // History: the market, and the day as one packed segment and the bars
    // after it, which read back as exactly the candles of the file.
    let markets = text_of(address, "/v1/markets").await;
    let index: MarketIndex = serde_json::from_str(&markets).expect("the markets");
    let [listed] = &index.markets[..] else {
        panic!("one market, not {index:?}");
    };
    assert_eq!(
        (
            listed.exchange.as_str(),
            listed.category.as_str(),
            listed.symbol.as_str(),
            listed.interval.as_str(),
            listed.first_open_ms,
            listed.last_open_ms
        ),
        ("binance", "spot", "BTCUSDT", "1m", FIRST, LAST)
    );
    let range_text = text_of(address, &candles_path(FIRST, LAST)).await;
    let range: CandleRange = serde_json::from_str(&range_text).expect("a range");
    let [packed] = &range.segments[..] else {
        panic!("one segment, not {:?}", range.segments);
    };
    assert_eq!(
        (
            packed.range.first_open_ms,
            packed.range.last_open_ms,
            packed.range.bar_count
        ),
        (FIRST, MIDNIGHT - MINUTE, 720)
    );
    let (first_half, opened) = segment(address, &packed.hash).await;
    assert_eq!(
        u64::try_from(first_half.len()).expect("a size"),
        packed.size_bytes
    );
    let mut read_back: Vec<String> = opened.iter().map(text).collect();
    read_back.extend(range.tip.iter().map(|bar| {
        text(&Candle {
            open_time_ms: bar.open_time_ms,
            close_time_ms: bar.close_time_ms,
            open: bar.open.get(),
            high: bar.high.get(),
            low: bar.low.get(),
            close: bar.close.get(),
            volume: bar.volume.get(),
            trades: bar.trades,
        })
    }));
    assert_eq!(range.tip.len(), 720);
    same_bars(&read_back, &whole, "history reads back the frozen day");

    // The job, in a real worker: its result is the goldens', digit for
    // digit, and each file is the bytes its hash names.
    let job = ran(address).await;
    let status = json_of(address, &format!("/v1/backtests/{job}")).await;
    let expected = goldens()["result"].clone();
    let answered: JobResult =
        serde_json::from_value(json_of(address, &format!("/v1/backtests/{job}/result")).await)
            .expect("a result");
    let metrics = serde_json::to_value(&answered.metrics).expect("json");
    let summary: serde_json::Map<String, Value> = [
        "initial_cash",
        "final_equity",
        "total_return_pct",
        "max_drawdown_pct",
        "trade_count",
    ]
    .into_iter()
    .map(|field| (field.to_string(), expected[field].clone()))
    .collect();
    assert_eq!(metrics, Value::Object(summary));
    let mut results = Vec::new();
    for link in &answered.results {
        let bytes = body(address, &link.path).await;
        let digest: [u8; 32] = Sha256::digest(&bytes).into();
        assert_eq!(ContentHash::sha256(digest), link.hash, "{}", link.name);
        results.push((link.name.clone(), link.hash.to_string(), bytes));
    }
    let names: Vec<&str> = results.iter().map(|(name, ..)| name.as_str()).collect();
    assert_eq!(names, ["metrics", "trades", "equity"]);
    let trades: Vec<Value> = decode_trades(&results[1].2)
        .expect("the trades")
        .iter()
        .map(|trade| {
            json!({
                "symbol": trade.symbol,
                "entry_time_ms": trade.entry_time_ms,
                "exit_time_ms": trade.exit_time_ms,
                "entry_price": trade.entry_price.to_string(),
                "exit_price": trade.exit_price.to_string(),
                "qty": trade.qty.to_string(),
                "gross_quote_pnl": trade.gross_quote_pnl.to_string(),
                "entry_order_id": null,
                "exit_order_id": null,
            })
        })
        .collect();
    assert_eq!(Value::Array(trades), expected["trades"]);
    let curve: Vec<Value> = decode_equity(&results[2].2)
        .expect("the curve")
        .iter()
        .map(
            |point| json!({"open_time_ms": point.open_time_ms, "equity": point.equity.to_string()}),
        )
        .collect();
    assert_eq!(Value::Array(curve), expected["equity_curve"]);

    // Its provenance: the segment history lists, then the one packed for
    // the job from the bars history sends unpacked, which is served under
    // its name as well; and the files the job lists.
    let recorded = provenance(address, &job).await;
    let data = &recorded.inputs.data;
    assert_eq!(
        (data.start_open_ms, data.end_open_ms, data.bar_count),
        (FIRST, LAST, 1440)
    );
    let [from_history, for_the_job] = &data.segments[..] else {
        panic!("two segments, not {:?}", data.segments);
    };
    assert_eq!(
        from_history,
        &ProvenanceSegment {
            hash: packed.hash,
            first_open_ms: FIRST,
            last_open_ms: MIDNIGHT - MINUTE,
            bar_count: 720,
        }
    );
    assert_eq!(
        (
            for_the_job.first_open_ms,
            for_the_job.last_open_ms,
            for_the_job.bar_count
        ),
        (MIDNIGHT, LAST, 720)
    );
    let (second_half, opened) = segment(address, &for_the_job.hash).await;
    let second: Vec<String> = opened.iter().map(text).collect();
    same_bars(&second, &whole[720..], "the segment packed for the job");
    assert_eq!(
        recorded.identity,
        recorded.inputs.identity().expect("an identity")
    );
    assert_eq!(recorded.recorded.backend, B::NAME);
    assert_eq!(recorded.strategy.entry, "strategy.py:Hold");
    assert_eq!(
        Value::Object(recorded.strategy.params.clone()),
        json!({
            "workload": "backtest",
            "long": decided("LongAllIn"),
            "flat": decided("Flat"),
        })
    );
    let hashes: Vec<String> = results.iter().map(|(_, hash, _)| hash.clone()).collect();
    let listed: Vec<String> = recorded
        .results
        .iter()
        .flatten()
        .map(|file| file.hash.to_string())
        .collect();
    assert_eq!(listed, hashes);
    assert_eq!(
        serde_json::to_value(&recorded.results).expect("json"),
        status["state"]["results"]
    );

    // A rerun from that record, in a worker of its own: the same files.
    let report = rerun(address, &job).await;
    assert_eq!(report.verdict, RerunVerdict::Verified, "{report:?}");
    assert_eq!(report.identity, recorded.identity);
    let compared: Vec<(Option<String>, Option<String>)> = report
        .results
        .iter()
        .map(|file| {
            (
                file.recorded.map(|hash| hash.to_string()),
                file.rerun.map(|hash| hash.to_string()),
            )
        })
        .collect();
    let same: Vec<(Option<String>, Option<String>)> = hashes
        .iter()
        .map(|hash| (Some(hash.clone()), Some(hash.clone())))
        .collect();
    assert_eq!(compared, same);

    // What the job said, and how the server lists it.
    let log = whole_log(address, &job).await;
    assert_eq!(
        log,
        json!({
            "job_id": job,
            "lines": [],
            "dropped_lines": 0,
            "next_after": 0,
            "progress": {"bars_done": 1440, "bars_total": 1440},
            "complete": true,
        })
    );
    let list = json_of(address, "/v1/backtests").await;
    assert_eq!(list, json!({"jobs": [status]}));

    Told {
        markets,
        range: range_text,
        segments: vec![
            (packed.hash.to_string(), first_half),
            (for_the_job.hash.to_string(), second_half),
        ],
        submission: status["submission"].clone(),
        metrics,
        results,
        inputs: recorded.inputs,
        identity: recorded.identity,
        strategy: recorded.strategy,
        schema_version: recorded.recorded.schema_version,
        log: unnamed(log),
        rerun: unnamed(serde_json::to_value(&report).expect("json")),
        backend: recorded.recorded.backend,
    }
}

/// The chain as a test per backend: `sqlite`, and `postgres` with the
/// feature.
mod the_frozen_day_runs_from_history_to_a_verified_rerun {
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sqlite() {
        super::the_frozen_day(&super::Sqlite::new()).await;
    }

    #[cfg(feature = "postgres")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn postgres() {
        if let Some(backend) = crate::backends::postgres::Postgres::new() {
            super::the_frozen_day(&backend).await;
        }
    }
}

/// The same candles on SQLite and on PostgreSQL: the same history, the same
/// segments, the same result, the same inputs under the same identity, the
/// same log and the same rerun, byte for byte; only where the job's
/// provenance was recorded differs, which is no part of what it ran on.
#[cfg(feature = "postgres")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_stores_tell_the_frozen_day_alike_but_for_where_it_was_recorded() {
    let Some(postgres) = crate::backends::postgres::Postgres::new() else {
        return;
    };
    let on_sqlite = the_frozen_day(&Sqlite::new()).await;
    let on_postgres = the_frozen_day(&postgres).await;
    assert_eq!(
        (on_sqlite.backend.as_str(), on_postgres.backend.as_str()),
        ("sqlite", "postgres")
    );
    let (a, b) = (on_sqlite, on_postgres);
    assert_eq!(a.markets, b.markets);
    assert_eq!(a.range, b.range);
    // Bytes by their name only: a difference is said, never printed.
    let named = |files: &[(String, Vec<u8>)]| -> Vec<String> {
        files.iter().map(|(name, _)| name.clone()).collect()
    };
    assert_eq!(named(&a.segments), named(&b.segments));
    for ((name, one), (_, other)) in a.segments.iter().zip(&b.segments) {
        assert!(one == other, "segment {name}: every byte");
    }
    assert_eq!(a.submission, b.submission);
    assert_eq!(a.metrics, b.metrics);
    let listed = |files: &[(String, String, Vec<u8>)]| -> Vec<(String, String)> {
        files
            .iter()
            .map(|(name, hash, _)| (name.clone(), hash.clone()))
            .collect()
    };
    assert_eq!(listed(&a.results), listed(&b.results));
    for ((name, _, one), (_, _, other)) in a.results.iter().zip(&b.results) {
        assert!(one == other, "{name}: every byte");
    }
    assert_eq!(a.inputs, b.inputs);
    assert_eq!(a.identity, b.identity);
    assert_eq!(a.strategy, b.strategy);
    assert_eq!(a.schema_version, b.schema_version);
    assert_eq!(a.log, b.log);
    assert_eq!(a.rerun, b.rerun);
}
