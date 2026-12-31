//! Whose requests take a turn at a rate. A caller the policy does not let
//! in takes none, and is told of no limit; one it lets in has taken its
//! turn before the policy is asked for a market, so a request refused for
//! its market counts like any other.

use reqwest::header::AUTHORIZATION;

use super::*;
use crate::server::tests::access::{TOKEN, Without, token_only};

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

#[tokio::test]
async fn a_request_the_policy_refuses_for_its_market_has_taken_its_turn_like_any_other() {
    let bed = hour();
    let history = bed.history_with(HistoryLimits {
        max_requests_per_min: 2,
        ..HistoryLimits::default()
    });
    let jobs = Jobs::new(
        bed.server_store(),
        Admitting(runtime("3.12")),
        JobLimits {
            max_submissions_per_min: 1,
            ..JobLimits::default()
        },
    );
    let live = LiveBars::new(history.store().clone(), LiveLimits::default());
    // Lets every caller in, and keeps one symbol's bars from them all.
    let policy = Without::symbol("BTCUSDT");
    let address = start_behind(history, jobs, live, policy.clone()).await;
    let kept = query(VENUE, Some(Category::Spot), "BTCUSDT", T, T + 59 * MINUTE);

    // The request reached its route and took its turn there, before the
    // policy was asked for the market: it counts like one refused for
    // what it asks, and names no limit.
    let refused = limited(get_candles(address, &kept).await).await;
    assert_eq!(
        (refused.status, refused.code.as_str(), refused.limit),
        (403, "forbidden", Value::Null)
    );
    assert_eq!(refused.message, policy.reason());
    assert_eq!(get(address, "/v1/markets").await.status(), 200);
    // The minute's two are taken: the next is told of the rate, and
    // nothing of the market, the kept one as any other.
    let counted = "requests for markets, candles and segments this server answers";
    for response in [
        get_candles(address, &kept).await,
        get(address, "/v1/markets").await,
    ] {
        let refused = limited(response).await;
        one_too_many(&refused, "max_history_requests_per_min", 2, counted);
    }

    // A submission the policy refuses for its market takes the minute's
    // one turn the same way, and queues nothing.
    let hash = upload(address, &bundle()).await;
    let body = submission(&hash, data(Some(Category::Spot), T, T + 59 * MINUTE));
    let refused = limited(submit(address, &body).await).await;
    assert_eq!((refused.status, refused.code.as_str()), (403, "forbidden"));
    policy.keeps(false);
    let refused = limited(submit(address, &body).await).await;
    let counted = "submissions and reruns this server takes";
    one_too_many(&refused, "max_submissions_per_min", 1, counted);
    assert_eq!(bed.store.queued_jobs().expect("a count"), 0);
}
