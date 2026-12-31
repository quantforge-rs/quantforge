//! A policy that keeps one symbol's bars from its callers, handed to a
//! server whose routes know nothing of it: the symbol's range, its job and
//! its job's rerun are refused as `forbidden`, each once the market is
//! known and before anything of it is told, and every other symbol is
//! answered. And what a policy is asked, in the order it is asked, with
//! the token that came: the server for every request, then the market and
//! the range a request names.

use reqwest::Method;
use reqwest::header::AUTHORIZATION;

use super::super::backtesting::{Backtesting, END, Later, START, ran, stored};
use super::super::jobs::{Admitting, bundle, data, queued, runtime, submission, upload};
use super::super::reruns::{reran, rerun};
use super::super::*;
use super::{Recording, TOKEN, Without, ask, behind, hour_of};
use crate::protocol::ContentHash;
use crate::protocol::jobs::RerunVerdict;
use crate::server::selection::named;

/// The query string of `symbol`'s first hour, its category named or not.
fn hour(symbol: &str, category: Option<Category>) -> Vec<(&'static str, String)> {
    query(VENUE, category, symbol, T, T + 59 * MINUTE)
}

#[tokio::test]
async fn a_policy_that_keeps_one_symbol_refuses_its_range_and_answers_every_other() {
    let bed = hour_of(&["BTCUSDT", "ETHUSDT"]);
    let policy = Without::symbol("ETHUSDT");
    let (address, _jobs) = behind(&bed, NoRuntime, policy.clone()).await;

    // Refused once the market is known, its category named or not.
    for category in [Some(Category::Spot), None] {
        let response = get_candles(address, &hour("ETHUSDT", category)).await;
        let (status, code, message) = refusal(response).await;
        assert_eq!((status, code.as_str()), (403, "forbidden"), "{category:?}");
        assert_eq!(message, policy.reason());
    }
    for category in [Some(Category::Spot), None] {
        let response = get_candles(address, &hour("BTCUSDT", category)).await;
        assert_eq!(response.status(), 200, "{category:?}");
        let range: Value = response.json().await.expect("a range");
        assert_eq!(range["tip"].as_array().map(Vec::len), Some(60));
    }
    // What is no market stays what it is: a query that cannot be read is
    // refused for that, and the list of markets is no one symbol's.
    let mut misspelt = hour("ETHUSDT", None);
    misspelt[1].1 = "ethusdt".to_string();
    let (status, code, _) = refusal(get_candles(address, &misspelt).await).await;
    assert_eq!((status, code.as_str()), (400, "invalid_request"));
    let markets: Value = ask(address, &Method::GET, "/v1/markets", None)
        .await
        .json()
        .await
        .expect("the markets");
    let listed: Vec<&str> = markets["markets"]
        .as_array()
        .expect("a list")
        .iter()
        .filter_map(|market| market["symbol"].as_str())
        .collect();
    assert_eq!(listed, ["BTCUSDT", "ETHUSDT"]);

    // The policy let go, the same server answers the range.
    policy.keeps(false);
    let response = get_candles(address, &hour("ETHUSDT", None)).await;
    assert_eq!(response.status(), 200);
}

#[tokio::test]
async fn a_policy_that_keeps_one_symbol_refuses_its_job_before_anything_is_queued() {
    let bed = hour_of(&["BTCUSDT", "ETHUSDT"]);
    let policy = Without::symbol("ETHUSDT");
    let (address, _jobs) = behind(&bed, Admitting(runtime("3.12")), policy.clone()).await;
    let held = upload(address, &bundle()).await;
    let end = T + 29 * MINUTE;
    let submit = |body: Value| async move {
        client()
            .post(format!("http://{address}/v1/backtests"))
            .json(&body)
            .send()
            .await
            .expect("a response")
    };
    // Whatever bundle it names: the caller is told of the symbol, and
    // nothing of what the server holds.
    let missing = ContentHash::sha256([7; 32]);
    for (bundle, category) in [
        (held, Some(Category::Spot)),
        (held, None),
        (missing, Some(Category::Spot)),
    ] {
        let mut body = submission(&bundle, data(category, T, end));
        body["data"]["symbol"] = "ETHUSDT".into();
        let (status, code, message) = refusal(submit(body).await).await;
        assert_eq!((status, code.as_str()), (403, "forbidden"), "{category:?}");
        assert_eq!(message, policy.reason());
    }
    let jobs: Value = ask(address, &Method::GET, "/v1/backtests", None)
        .await
        .json()
        .await
        .expect("the jobs");
    assert_eq!(jobs, serde_json::json!({"jobs": []}));

    // The other symbol's job is queued, and its missing bundle named.
    let body = submission(&held, data(None, T, end));
    queued(submit(body).await).await;
    let body = submission(&missing, data(None, T, end));
    let (status, code, message) = refusal(submit(body).await).await;
    assert_eq!((status, code.as_str()), (400, "invalid_request"));
    assert!(
        message.starts_with("the server holds no bundle "),
        "{message}"
    );
}

#[tokio::test]
async fn a_job_is_run_again_only_by_who_may_run_it_now() {
    let bed = Bed::new();
    stored(&bed);
    let policy = Without::symbol("BTCUSDT");
    policy.keeps(false);
    let worker = Backtesting::new(Later::Same);
    let handed = Arc::clone(&worker.handed);
    let (address, jobs) = behind(&bed, worker, policy.clone()).await;
    assert_eq!(jobs.start().await.expect("a started queue"), 0);
    let (job, status) = ran(address).await;
    assert_eq!(status["state"]["kind"], "succeeded", "{status}");

    // The symbol kept since: the job stands, and is not run again.
    policy.keeps(true);
    let (status, code, message) = refusal(rerun(address, &job).await).await;
    assert_eq!((status, code.as_str()), (403, "forbidden"));
    assert_eq!(message, policy.reason());
    assert_eq!(handed.lock().expect("the runs").len(), 1, "it ran again");
    let stands = ask(address, &Method::GET, &format!("/v1/backtests/{job}"), None).await;
    assert_eq!(stands.status(), 200);
    // Nor is the caller told what the job ran on, which names the
    // segments that hold the symbol's bars.
    let path = format!("/v1/backtests/{job}/provenance");
    let (status, code, message) = refusal(ask(address, &Method::GET, &path, None).await).await;
    assert_eq!((status, code.as_str()), (403, "forbidden"));
    assert_eq!(message, policy.reason());

    policy.keeps(false);
    assert_eq!(reran(address, &job).await.verdict, RerunVerdict::Verified);
}

#[tokio::test]
async fn a_policy_is_asked_for_the_server_first_and_then_for_the_market_and_range_a_request_names()
{
    let bed = Bed::new();
    stored(&bed);
    let policy = Arc::new(Recording::default());
    let worker = Backtesting::new(Later::Same);
    let (address, jobs) = behind(&bed, worker, policy.clone()).await;
    assert_eq!(jobs.start().await.expect("a started queue"), 0);
    let theirs = Some(TOKEN.to_string());
    let bearer = format!("Bearer {TOKEN}");
    let named = named(&market(Category::Spot));
    let server = |token: &Option<String>| (token.clone(), "server".to_string());

    // A probe asks nothing, and a route that names no market the server
    // alone, with the token that came or none.
    ask(address, &Method::GET, "/healthz", Some(&bearer)).await;
    assert_eq!(policy.taken(), []);
    for path in ["/version", "/v1/markets", "/v1/runtime", "/nope"] {
        ask(address, &Method::GET, path, Some(&bearer)).await;
        assert_eq!(policy.taken(), [server(&theirs)], "{path}");
        ask(address, &Method::GET, path, None).await;
        assert_eq!(policy.taken(), [server(&None)], "{path}");
    }

    // A range: the market its category was found for, from the first bar
    // of the segment that holds its start, to its end, which is in the tip.
    let range = client()
        .get(format!("http://{address}/v1/candles"))
        .query(&query(VENUE, None, "BTCUSDT", START, END))
        .header(AUTHORIZATION, &bearer)
        .send()
        .await
        .expect("a response");
    assert_eq!(range.status(), 200);
    assert_eq!(
        policy.taken(),
        [
            server(&theirs),
            (theirs.clone(), format!("history {named} {T} {END}"))
        ]
    );

    // A job, and the same job run again: its kind, market and range, each
    // asked once.
    let (job, status) = ran(address).await;
    assert_eq!(status["state"]["kind"], "succeeded", "{status}");
    let asked_of_job = (None, format!("job backtest {named} {START} {END}"));
    let asked: Vec<_> = policy
        .taken()
        .into_iter()
        .filter(|(_, what)| what != "server")
        .collect();
    assert_eq!(asked, std::slice::from_ref(&asked_of_job));
    assert_eq!(rerun(address, &job).await.status(), 200);
    assert_eq!(policy.taken(), [server(&None), asked_of_job]);
}
