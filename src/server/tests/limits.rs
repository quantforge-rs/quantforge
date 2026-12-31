//! What a server limits, each limit exceeded and its refusal read whole:
//! the code, the limit's name and value in the envelope, and the seconds to
//! wait where a clock says when. A range and a job longer than the span, a
//! queue that is full, one submission and one history request more than a
//! minute takes, and whose requests take a turn at a rate. A session's
//! subscriptions are in `live::sessions`, and a job's CPU time, memory and
//! wall-clock time in `tests/workers/limits.rs`, where real workers run.

use reqwest::header::{AUTHORIZATION, RETRY_AFTER};
use serde_json::json;

use super::access::{TOKEN, token_only};
use super::jobs::{Admitting, bundle, data, queued, runtime, submission, submit, upload};
use super::*;
use crate::model::now_utc_ms;
use crate::ports::JobStore;

/// A refusal read whole.
#[derive(Debug)]
struct Limited {
    status: u16,
    code: String,
    message: String,
    /// The limit the envelope names, or null.
    limit: Value,
    retry_after: Option<String>,
}

/// A failed answer, after checking that it is an error envelope no cache
/// keeps.
async fn limited(response: reqwest::Response) -> Limited {
    let status = response.status().as_u16();
    assert_eq!(header(&response, CONTENT_TYPE), Some("application/json"));
    assert_eq!(header(&response, CACHE_CONTROL), Some("no-store"));
    let retry_after = header(&response, RETRY_AFTER).map(str::to_string);
    let body: Value = response.json().await.expect("an error envelope");
    let error = &body["error"];
    Limited {
        status,
        code: error["code"].as_str().expect("a code").to_string(),
        message: error["message"].as_str().expect("a message").to_string(),
        limit: error["limit"].clone(),
        retry_after,
    }
}

/// A rate's refusal: `rate_limited`, the rate named with its value, and a
/// wait of whole seconds, at least 1 and no longer than one request's share
/// of the minute.
fn one_too_many(refused: &Limited, name: &str, per_min: u64, counted: &str) {
    assert_eq!(
        (refused.status, refused.code.as_str()),
        (429, "rate_limited"),
        "{refused:?}"
    );
    assert_eq!(refused.limit, json!({"name": name, "value": per_min}));
    let wait: u64 = refused
        .retry_after
        .as_deref()
        .expect("a Retry-After")
        .parse()
        .expect("whole seconds");
    assert!((1..=60 / per_min).contains(&wait), "{wait} s");
    assert_eq!(
        refused.message,
        format!(
            "this request is one more than the {per_min} {counted} in a minute; ask again in \
             {wait} s"
        )
    );
}

/// A bed holding Spot BTCUSDT `1m` from `T` for an hour, 60 bars.
fn hour() -> Bed {
    let bed = Bed::new();
    let candles: Vec<Candle> = (0..60).map(|i| candle(T + i * MINUTE, "1", None)).collect();
    bed.store
        .upsert_candles(&market(Category::Spot), &candles)
        .expect("the candles");
    bed
}

/// Serves the job routes over `bed`'s store within `limits`, their queue
/// never started: a job waits until the test claims it.
async fn queueing(bed: &Bed, limits: JobLimits) -> SocketAddr {
    let jobs = Jobs::new(bed.server_store(), Admitting(runtime("3.12")), limits);
    start_with(bed.history(), jobs).await
}

async fn get(address: SocketAddr, path: &str) -> reqwest::Response {
    client()
        .get(format!("http://{address}{path}"))
        .send()
        .await
        .expect("a response")
}

async fn post(address: SocketAddr, path: &str) -> reqwest::Response {
    client()
        .post(format!("http://{address}{path}"))
        .send()
        .await
        .expect("a response")
}

#[tokio::test]
async fn a_range_longer_than_the_span_is_refused_naming_the_span_and_its_value() {
    let bed = hour();
    let limits = HistoryLimits {
        max_span_bars: 10,
        ..HistoryLimits::default()
    };
    let address = start(bed.history_with(limits)).await;
    let spot = Some(Category::Spot);
    let eleven = query(VENUE, spot, "BTCUSDT", T, T + 10 * MINUTE);
    let refused = limited(get_candles(address, &eleven).await).await;
    assert_eq!(
        (refused.status, refused.code.as_str()),
        (400, "invalid_request")
    );
    assert_eq!(
        refused.message,
        "the range spans 11 bars of 1m, more than the 10 this server serves in one answer; ask \
         for a shorter range"
    );
    assert_eq!(refused.limit, json!({"name": "max_span_bars", "value": 10}));
    // Asked again it is refused again: no clock makes the range shorter.
    assert_eq!(refused.retry_after, None);

    // Exactly as many pass, and a refusal that is no limit's names none.
    let ten = query(VENUE, spot, "BTCUSDT", T, T + 9 * MINUTE);
    assert_eq!(get_candles(address, &ten).await.status(), 200);
    let reversed = query(VENUE, spot, "BTCUSDT", T + MINUTE, T);
    let refused = limited(get_candles(address, &reversed).await).await;
    assert_eq!((refused.status, refused.limit), (400, Value::Null));
}

#[tokio::test]
async fn a_job_over_a_longer_range_than_the_span_is_refused_naming_the_span_and_its_value() {
    let bed = hour();
    let limits = JobLimits {
        max_span_bars: 30,
        ..JobLimits::default()
    };
    let address = queueing(&bed, limits).await;
    let hash = upload(address, &bundle()).await;
    let longer = submission(&hash, data(Some(Category::Spot), T, T + 30 * MINUTE));
    let refused = limited(submit(address, &longer).await).await;
    assert_eq!(
        (refused.status, refused.code.as_str()),
        (400, "invalid_request")
    );
    assert_eq!(
        refused.message,
        "the range spans 31 bars of 1m, more than the 30 this server runs one job on; ask for a \
         shorter range"
    );
    assert_eq!(refused.limit, json!({"name": "max_span_bars", "value": 30}));
    assert_eq!(refused.retry_after, None);
    assert_eq!(bed.store.queued_jobs().expect("a count"), 0);

    let exactly = submission(&hash, data(Some(Category::Spot), T, T + 29 * MINUTE));
    queued(submit(address, &exactly).await).await;
}

#[tokio::test]
async fn a_submission_that_finds_the_queue_full_is_refused_until_a_job_leaves_it() {
    let bed = hour();
    let limits = JobLimits {
        max_queued: 2,
        ..JobLimits::default()
    };
    let address = queueing(&bed, limits).await;
    let hash = upload(address, &bundle()).await;
    let body = submission(&hash, data(Some(Category::Spot), T, T + 59 * MINUTE));
    let full = |refused: Limited| {
        assert_eq!(
            (refused.status, refused.code.as_str()),
            (429, "limit_exceeded"),
            "{refused:?}"
        );
        assert_eq!(
            refused.message,
            "2 jobs wait to run, and this server queues no more than 2; submit again once one \
             has started, or cancel one"
        );
        assert_eq!(
            refused.limit,
            json!({"name": "max_queued_jobs", "value": 2})
        );
        // No clock says when a job starts: the answer names no seconds.
        assert_eq!(refused.retry_after, None);
    };

    let first = queued(submit(address, &body).await).await;
    queued(submit(address, &body).await).await;
    full(limited(submit(address, &body).await).await);
    assert_eq!(bed.store.queued_jobs().expect("a count"), 2);

    // What is wrong with a submission is said before the queue is counted:
    // its sender does not wait for room to be told.
    let mut wrong = body.clone();
    wrong["backtest"]["initial_cash"] = json!("0");
    let refused = limited(submit(address, &wrong).await).await;
    assert_eq!(
        (refused.status, refused.code.as_str(), refused.limit),
        (400, "invalid_request", Value::Null)
    );

    // A job that starts leaves the queue, and one more is taken; the one
    // that runs is not counted.
    let started = bed.store.claim_job(now_utc_ms()).expect("a claim");
    assert_eq!(
        started.map(|job| job.job_id.to_string()).as_deref(),
        first["job_id"].as_str()
    );
    let third = queued(submit(address, &body).await).await;
    full(limited(submit(address, &body).await).await);

    // And so does one that is cancelled.
    let id = third["job_id"].as_str().expect("a job id");
    let cancelled = post(address, &format!("/v1/backtests/{id}/cancel")).await;
    assert_eq!(cancelled.status(), 200);
    queued(submit(address, &body).await).await;
    full(limited(submit(address, &body).await).await);
    assert_eq!(bed.store.queued_jobs().expect("a count"), 2);
}

#[tokio::test]
async fn submissions_made_at_once_never_take_more_places_than_the_queue_has() {
    let bed = hour();
    let limits = JobLimits {
        max_queued: 3,
        ..JobLimits::default()
    };
    let address = queueing(&bed, limits).await;
    let hash = upload(address, &bundle()).await;
    let body = submission(&hash, data(Some(Category::Spot), T, T + 59 * MINUTE));
    let sent = (0..12).map(|_| {
        let body = body.clone();
        tokio::spawn(async move { submit(address, &body).await.status().as_u16() })
    });
    let mut answers = Vec::new();
    for answer in sent.collect::<Vec<_>>() {
        answers.push(
            within("a submission's answer", answer)
                .await
                .expect("a task"),
        );
    }
    answers.sort_unstable();
    assert_eq!(answers, [vec![201; 3], vec![429; 9]].concat());
    assert_eq!(bed.store.queued_jobs().expect("a count"), 3);
}

#[tokio::test]
async fn one_request_for_a_job_more_than_a_minute_takes_is_refused_with_the_seconds_to_wait() {
    let bed = hour();
    let limits = JobLimits {
        max_submissions_per_min: 3,
        ..JobLimits::default()
    };
    let address = queueing(&bed, limits).await;
    // An upload asks for no job, and takes no turn.
    let hash = upload(address, &bundle()).await;
    let body = submission(&hash, data(Some(Category::Spot), T, T + 59 * MINUTE));
    let counted = "submissions and reruns this server takes";

    // A submission, one that is refused for what it holds, and a rerun
    // each take a turn.
    let job = queued(submit(address, &body).await).await;
    let id = job["job_id"].as_str().expect("a job id");
    let mut wrong = body.clone();
    wrong["backtest"]["fee_bps"] = json!("-1");
    assert_eq!(submit(address, &wrong).await.status(), 400);
    let rerun = format!("/v1/backtests/{id}/rerun");
    assert_eq!(post(address, &rerun).await.status(), 409);

    // The next of either is one too many, whatever it holds: nothing of it
    // is read, so none of it was taken.
    for response in [
        submit(address, &body).await,
        submit(address, &json!({"no": "submission"})).await,
        post(address, &rerun).await,
    ] {
        let refused = limited(response).await;
        one_too_many(&refused, "max_submissions_per_min", 3, counted);
    }
    assert_eq!(bed.store.queued_jobs().expect("a count"), 1);

    // The routes that ask for no job answer as before.
    for path in [
        "/v1/backtests",
        "/v1/runtime",
        &format!("/v1/backtests/{id}"),
    ] {
        assert_eq!(get(address, path).await.status(), 200, "{path}");
    }
    let cancel = format!("/v1/backtests/{id}/cancel");
    assert_eq!(post(address, &cancel).await.status(), 200);
}

#[tokio::test]
async fn one_history_request_more_than_a_minute_answers_is_refused_on_each_history_route() {
    let bed = hour();
    let limits = HistoryLimits {
        max_requests_per_min: 4,
        ..HistoryLimits::default()
    };
    let address = start(bed.history_with(limits)).await;
    let range = query(VENUE, Some(Category::Spot), "BTCUSDT", T, T + 59 * MINUTE);
    let segment = format!("/v1/segments/sha256:{}", "ab".repeat(32));
    let counted = "requests for markets, candles and segments this server answers";

    // Each route takes a turn, whatever it answers, a HEAD as a GET.
    assert_eq!(get(address, "/v1/markets").await.status(), 200);
    assert_eq!(get_candles(address, &range).await.status(), 200);
    assert_eq!(get(address, &segment).await.status(), 404);
    let head = client().head(format!("http://{address}/v1/markets"));
    assert_eq!(head.send().await.expect("a response").status(), 200);

    for response in [
        get(address, "/v1/markets").await,
        get_candles(address, &range).await,
        get(address, &segment).await,
        // Refused before its query is read.
        get(address, "/v1/candles?exchange=nowhere").await,
    ] {
        let refused = limited(response).await;
        one_too_many(&refused, "max_history_requests_per_min", 4, counted);
    }
    let head = client().head(format!("http://{address}/v1/markets"));
    let refused = head.send().await.expect("a response");
    assert_eq!(refused.status(), 429);
    assert!(header(&refused, RETRY_AFTER).is_some());

    // What is no history request is answered as before.
    for path in ["/healthz", "/version", "/v1/runtime", "/v1/backtests"] {
        assert_eq!(get(address, path).await.status(), 200, "{path}");
    }
}

#[tokio::test]
async fn a_caller_the_policy_keeps_out_takes_no_turn_at_a_rate() {
    let bed = hour();
    let limits = HistoryLimits {
        max_requests_per_min: 1,
        ..HistoryLimits::default()
    };
    let history = bed.history_with(limits);
    let (jobs, live) = (
        idle(&history),
        LiveBars::new(history.store().clone(), LiveLimits::default()),
    );
    let address = start_behind(history, jobs, live, token_only()).await;
    let markets = format!("http://{address}/v1/markets");
    for _ in 0..3 {
        let kept_out = client().get(&markets).send().await.expect("a response");
        assert_eq!(kept_out.status(), 401);
    }
    let let_in = || {
        client()
            .get(&markets)
            .header(AUTHORIZATION, format!("Bearer {TOKEN}"))
    };
    assert_eq!(let_in().send().await.expect("a response").status(), 200);
    let refused = limited(let_in().send().await.expect("a response")).await;
    assert_eq!(
        (refused.status, refused.code.as_str()),
        (429, "rate_limited")
    );
    // Told of the limit only once let in.
    let kept_out = limited(client().get(&markets).send().await.expect("a response")).await;
    assert_eq!(
        (kept_out.status, kept_out.limit, kept_out.retry_after),
        (401, Value::Null, None)
    );
}
