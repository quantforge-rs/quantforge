//! A range asked under the agreed version with the query it names, an
//! answer for another market or range refused, and a segment downloaded by
//! its name and held to the size listed.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::RawQuery;
use axum::http::StatusCode;
use axum::routing::get;

use super::super::tests::{json, refusal, serve, speaking};
use super::super::{ClientError, RemoteClient};
use crate::protocol::ErrorCode;
use crate::protocol::segments::{CandleRange, CandleRangeQuery, SegmentEntry};

const EMPTY: &str = "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

fn query(symbol: &str) -> CandleRangeQuery {
    CandleRangeQuery {
        exchange: "binance".to_string(),
        category: Some("spot".to_string()),
        symbol: symbol.to_string(),
        interval: "1m".to_string(),
        start_open_ms: 60_000,
        end_open_ms: 180_000,
    }
}

/// An answer for BTCUSDT's bars from 60000 to 180000, with one bar in its
/// tip.
const RANGE: &str = r#"{"exchange":"binance","category":"spot","symbol":"BTCUSDT","interval":"1m","start_open_ms":60000,"end_open_ms":180000,"segments":[],"tip":[{"open_time_ms":120000,"close_time_ms":179999,"open":"1.10","high":"1.10","low":"1.10","close":"1.10","volume":"0.50000000","trades":7}]}"#;

fn entry(size_bytes: u64) -> SegmentEntry {
    let json = format!(
        r#"{{"hash":"{EMPTY}","format":1,"exchange":"binance","category":"spot","symbol":"BTCUSDT","interval":"1m","range":{{"first_open_ms":0,"last_open_ms":60000,"bar_count":2}},"size_bytes":{size_bytes}}}"#
    );
    serde_json::from_str(&json).expect("an entry")
}

#[tokio::test]
async fn a_range_is_asked_under_the_agreed_version_with_the_query_it_names() {
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let record = asked.clone();
    let rest = Router::new().route(
        "/v1/candles",
        get(move |RawQuery(query): RawQuery| {
            let record = record.clone();
            async move {
                record
                    .lock()
                    .expect("the record")
                    .push(query.unwrap_or_default());
                json(StatusCode::OK, RANGE)
            }
        }),
    );
    let (url, _) = serve(speaking(rest)).await;
    let client = RemoteClient::connect(url, None).await.expect("connected");

    let range = client.candles(&query("BTCUSDT")).await.expect("a range");
    assert_eq!(
        range,
        serde_json::from_str::<CandleRange>(RANGE).expect("the range")
    );
    assert_eq!(range.tip[0].close.to_string(), "1.10");
    assert_eq!(
        *asked.lock().expect("the record"),
        [
            "exchange=binance&category=spot&symbol=BTCUSDT&interval=1m&start_open_ms=60000\
             &end_open_ms=180000"
        ]
    );
}

#[tokio::test]
async fn an_answer_for_another_market_or_another_range_is_refused() {
    let rest = Router::new().route("/v1/candles", get(|| async { json(StatusCode::OK, RANGE) }));
    let (url, _) = serve(speaking(rest)).await;
    let client = RemoteClient::connect(url.clone(), None)
        .await
        .expect("connected");

    let error = client
        .candles(&query("ETHUSDT"))
        .await
        .expect_err("refused");
    assert_eq!(
        error.to_string(),
        format!(
            "the server at {url} answered a query for the bars of binance ETHUSDT 1m with those \
             of binance spot BTCUSDT 1m; is it a QuantForge server?"
        )
    );

    let other_category = CandleRangeQuery {
        category: Some("linear".to_string()),
        ..query("BTCUSDT")
    };
    let error = client.candles(&other_category).await.expect_err("refused");
    assert!(
        matches!(error, ClientError::NotQuantForge { .. }),
        "{error}"
    );

    let other_range = CandleRangeQuery {
        end_open_ms: 240_000,
        ..query("BTCUSDT")
    };
    let error = client.candles(&other_range).await.expect_err("refused");
    assert_eq!(
        error.to_string(),
        format!(
            "the server at {url} answered a query for the bars that open from 60000 to 240000 \
             with those from 60000 to 180000; is it a QuantForge server?"
        )
    );

    // A query that leaves the category out takes the one the server names.
    let legacy = CandleRangeQuery {
        category: None,
        ..query("BTCUSDT")
    };
    assert_eq!(
        client.candles(&legacy).await.expect("a range").category,
        "spot"
    );
}

#[tokio::test]
async fn a_refused_range_is_the_servers_refusal_word_for_word() {
    let rest = Router::new().route(
        "/v1/candles",
        get(|| async {
            refusal(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "the range spans 5 bars of 1m, more than the 2 this server serves in one answer",
            )
        }),
    );
    let (url, _) = serve(speaking(rest)).await;
    let client = RemoteClient::connect(url, None).await.expect("connected");
    let error = client
        .candles(&query("BTCUSDT"))
        .await
        .expect_err("refused");
    assert_eq!(error.code(), Some(ErrorCode::InvalidRequest));
    assert_eq!(
        error.to_string(),
        "the range spans 5 bars of 1m, more than the 2 this server serves in one answer"
    );
}

#[tokio::test]
async fn a_segment_is_downloaded_by_its_name_and_held_to_the_size_listed() {
    let rest = Router::new()
        .route(
            &format!("/v1/segments/{EMPTY}"),
            get(|| async { b"a frame".to_vec() }),
        )
        .fallback(|| async {
            refusal(
                StatusCode::NOT_FOUND,
                "not_found",
                "the server holds no such segment",
            )
        });
    let (url, seen) = serve(speaking(rest)).await;
    let client = RemoteClient::connect(url.clone(), None)
        .await
        .expect("connected");

    let bytes = client.segment(&entry(7)).await.expect("a segment");
    assert_eq!(bytes, b"a frame");
    let paths: Vec<String> = seen
        .lock()
        .expect("the record")
        .iter()
        .map(|(path, _)| path.clone())
        .collect();
    assert_eq!(
        paths,
        ["/version".to_string(), format!("/v1/segments/{EMPTY}")]
    );

    let error = client.segment(&entry(8)).await.expect_err("refused");
    assert_eq!(
        error.to_string(),
        format!(
            "the server at {url} sent segment {EMPTY} as 7 bytes, where the range lists 8 bytes"
        )
    );

    let mut gone = entry(7);
    gone.hash = "sha256:0000000000000000000000000000000000000000000000000000000000000000"
        .parse()
        .expect("a hash");
    let error = client.segment(&gone).await.expect_err("refused");
    assert_eq!(error.code(), Some(ErrorCode::NotFound));
}
