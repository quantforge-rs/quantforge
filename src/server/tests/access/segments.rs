//! What a segment gives away, held to the policy. A segment is fetched
//! whole, by a name that a range's answer and a job's provenance give out:
//! so a range is asked for as far as the segments of its answer reach, a
//! provenance for every bar its segments hold, and a caller that may read
//! from one bar on is named no segment that holds the bars before it. And
//! a segment answered to a request that carried a token is its sender's to
//! keep, no shared cache's, and no other token's.

use reqwest::Method;
use reqwest::header::{ETAG, IF_NONE_MATCH, VARY};

use super::super::backtesting::{Backtesting, END, Later, START, days, ran, stored};
use super::super::*;
use super::{Recording, TOKEN, ask, behind, token_only};
use crate::ports::{Access, AccessDenied, AccessPolicy};
use crate::protocol::segments::{SEGMENT_CACHE_CONTROL, SEGMENT_PRIVATE_CACHE_CONTROL};
use crate::server::selection::named;

/// Lets a caller read the bars that open at a time or after it, and none
/// before: the policy of a plan with a depth of history.
struct Since(TimestampMs);

/// What a caller that reaches further back is told.
const TOO_OLD: &str = "this caller's plan reads no bars that old";

impl AccessPolicy for Since {
    fn check(&self, _token: Option<&str>, access: &Access<'_>) -> Result<(), AccessDenied> {
        match access.range() {
            Some((start_open_ms, _)) if start_open_ms < self.0 => {
                Err(AccessDenied::forbidden(TOO_OLD))
            }
            _ => Ok(()),
        }
    }
}

/// A bed holding three days of BTCUSDT `1m` from `T`: the first two each a
/// segment, and the third the tip.
fn packed() -> Bed {
    let bed = Bed::new();
    let market = market(Category::Spot);
    bed.store.upsert_candles(&market, &days()).expect("days");
    let refreshed = bed.store.refresh_segments(&market).expect("a refresh");
    assert_eq!(refreshed.built, 2, "the first two days");
    bed
}

/// The range of BTCUSDT from `start` to `end`, asked of the server at
/// `address`.
async fn range(address: SocketAddr, start: TimestampMs, end: TimestampMs) -> reqwest::Response {
    get_candles(address, &query(VENUE, None, "BTCUSDT", start, end)).await
}

/// The open times a range's answer names: of its segments, each from its
/// first bar to its last, and of its tip.
async fn named_by(response: reqwest::Response) -> (Vec<(i64, i64)>, Vec<i64>) {
    assert_eq!(response.status(), 200);
    let answer: Value = response.json().await.expect("a range");
    let open = |value: &Value| value.as_i64().expect("an open time");
    let segments = answer["segments"].as_array().expect("segments");
    let tip = answer["tip"].as_array().expect("a tip");
    (
        segments
            .iter()
            .map(|segment| {
                let range = &segment["range"];
                (open(&range["first_open_ms"]), open(&range["last_open_ms"]))
            })
            .collect(),
        tip.iter().map(|bar| open(&bar["open_time_ms"])).collect(),
    )
}

#[tokio::test]
async fn a_range_is_refused_where_a_segment_of_its_answer_holds_bars_its_caller_may_not_read() {
    let bed = packed();
    let day = |n: i64| (T + n * DAY, T + n * DAY + 1_439 * MINUTE);
    // From a hundred minutes into the first day on, and no bar before.
    let from = T + 100 * MINUTE;
    let (address, _jobs) = behind(&bed, NoRuntime, Arc::new(Since(from))).await;

    // The range itself is the caller's to read, and its bars are in the
    // first day's segment, which holds the hundred before them too.
    for (start, end) in [
        (from, from),
        (from, from + 10 * MINUTE),
        (from, T + 2 * DAY),
    ] {
        let (status, code, message) = refusal(range(address, start, end).await).await;
        assert_eq!((status, code.as_str()), (403, "forbidden"), "{start} {end}");
        assert_eq!(message, TOO_OLD);
    }

    // From a segment's first bar on, the segments named hold nothing
    // before it: the second day's, and the tip after it.
    let (first, last) = day(1);
    let (segments, tip) = named_by(range(address, first, first + 10 * MINUTE).await).await;
    assert_eq!((segments, tip), (vec![(first, last)], Vec::new()));
    let (segments, tip) = named_by(range(address, first + MINUTE, T + 2 * DAY).await).await;
    assert_eq!((segments, tip), (vec![(first, last)], vec![T + 2 * DAY]));
    // A range the tip holds whole names no segment, and is read as asked.
    let third = T + 2 * DAY + 10 * MINUTE;
    let (segments, tip) = named_by(range(address, third, third + MINUTE).await).await;
    assert_eq!((segments, tip), (Vec::new(), vec![third, third + MINUTE]));
}

#[tokio::test]
async fn a_policy_is_asked_for_a_range_as_far_as_the_segments_of_its_answer_reach() {
    let bed = packed();
    let policy = Arc::new(Recording::default());
    let (address, _jobs) = behind(&bed, NoRuntime, policy.clone()).await;
    let market = named(&market(Category::Spot));
    let asked = |start: i64, end: i64| (None, format!("history {market} {start} {end}"));
    let day = |n: i64| (T + n * DAY, T + n * DAY + 1_439 * MINUTE);

    for ((start, end), (first, last)) in [
        // Inside one segment: all of that segment.
        ((T + 100 * MINUTE, T + 110 * MINUTE), day(0)),
        // From one segment into the next: from the first's start to the
        // second's end.
        (
            (T + 100 * MINUTE, T + DAY + 5 * MINUTE),
            (day(0).0, day(1).1),
        ),
        // From a segment into the tip: as far as asked, the tip being read
        // bar by bar.
        (
            (T + DAY + 5 * MINUTE, T + 2 * DAY + 7 * MINUTE),
            (day(1).0, T + 2 * DAY + 7 * MINUTE),
        ),
        // The tip alone, and a range no bar is stored of: as asked.
        (
            (T + 2 * DAY + 5 * MINUTE, T + 2 * DAY + 7 * MINUTE),
            (T + 2 * DAY + 5 * MINUTE, T + 2 * DAY + 7 * MINUTE),
        ),
        ((T - DAY, T - MINUTE), (T - DAY, T - MINUTE)),
    ] {
        assert_eq!(range(address, start, end).await.status(), 200);
        let questions = policy.taken();
        assert_eq!(questions.len(), 2, "{questions:?}");
        assert_eq!(questions[1], asked(first, last), "{start} {end}");
    }
}

#[tokio::test]
async fn a_segment_answered_to_a_token_is_its_senders_to_keep_and_no_shared_caches() {
    let bed = packed();
    let theirs = format!("Bearer {TOKEN}");
    let (guarded, _jobs) = behind(&bed, NoRuntime, token_only()).await;
    let (open, _open_jobs) = behind(&bed, NoRuntime, Arc::new(AllowAll)).await;
    let listed = client()
        .get(format!("http://{guarded}/v1/candles"))
        .query(&query(VENUE, None, "BTCUSDT", T, T + MINUTE))
        .header(reqwest::header::AUTHORIZATION, &theirs)
        .send()
        .await
        .expect("a response");
    let range: Value = listed.json().await.expect("a range");
    let hash = range["segments"][0]["hash"].as_str().expect("a hash");
    let path = format!("/v1/segments/{hash}");

    for (address, sent, kept_by) in [
        (
            guarded,
            Some(theirs.as_str()),
            SEGMENT_PRIVATE_CACHE_CONTROL,
        ),
        // A server that answers anyone answers a token it never looks at
        // the same way, and a request without one as any cache may keep.
        (open, Some(theirs.as_str()), SEGMENT_PRIVATE_CACHE_CONTROL),
        (open, None, SEGMENT_CACHE_CONTROL),
    ] {
        let whole = ask(address, &Method::GET, &path, sent).await;
        assert_eq!(whole.status(), 200, "{sent:?}");
        assert_eq!(header(&whole, CACHE_CONTROL), Some(kept_by), "{sent:?}");
        // A copy is for a request that carries what this one carried.
        assert_eq!(header(&whole, VARY), Some("authorization"), "{sent:?}");
        let tag = header(&whole, ETAG).expect("an entity tag").to_string();
        // And the answer that says the client's copy still stands.
        let mut again = client()
            .get(format!("http://{address}{path}"))
            .header(IF_NONE_MATCH, &tag);
        if let Some(sent) = sent {
            again = again.header(reqwest::header::AUTHORIZATION, sent);
        }
        let unchanged = again.send().await.expect("a response");
        assert_eq!(unchanged.status(), 304, "{sent:?}");
        assert_eq!(header(&unchanged, CACHE_CONTROL), Some(kept_by), "{sent:?}");
        assert_eq!(header(&unchanged, VARY), Some("authorization"), "{sent:?}");
    }
    // Without its token the guarded server sends no segment at all.
    let refused = ask(guarded, &Method::GET, &path, None).await;
    let (status, code, _) = refusal(refused).await;
    assert_eq!((status, code.as_str()), (401, "unauthorized"));
}

// A token closes the server and no cache in front of it: what a request
// without one was answered, a shared cache hands on for as long as the
// header of the test above lets it. The access page says so with that
// header, and it and the configuration page say in the same words how an
// operator takes the copies back: each time such a server is given a token,
// and after the token, the last instance without one and the last answer of
// one, since a purge before any of them is undone.
#[test]
fn the_pages_say_what_a_shared_cache_keeps_of_a_server_that_took_no_token_and_when_it_is_purged() {
    let read = |page: &str| {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(page);
        let text = std::fs::read_to_string(&path).expect("the page");
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let access = read("docs/server-access.md");
    let configuration = read("docs/configuration.md");
    for said in [
        "each time a server that answered requests without a token is given one",
        "the first time or again after a run without one",
        "purge `/v1/segments/` from every cache in front of it",
        "only once it runs with the token, no instance without one still answers",
        "no answer of such an instance is still on its way to a cache",
    ] {
        assert!(access.contains(said), "docs/server-access.md: {said}");
        assert!(
            configuration.contains(said),
            "docs/configuration.md: {said}"
        );
    }
    for said in [
        format!("without a token goes out as `Cache-Control: {SEGMENT_CACHE_CONTROL}`"),
        "a purge made earlier is undone by the next such answer to reach a cache".to_string(),
        "A copy that is left stays readable until its year ends".to_string(),
    ] {
        assert!(access.contains(&said), "docs/server-access.md: {said}");
    }
}

// The store of `stored`: its first day is a segment, and a job packs the
// rest of its range for itself. The job's range starts a hundred minutes
// into that first day.
#[tokio::test]
async fn a_provenance_is_answered_to_who_may_read_every_bar_its_segments_hold() {
    for (bound, readable) in [(T, true), (START, false)] {
        let bed = Bed::new();
        stored(&bed);
        // The job itself is the caller's to run: its range starts at the
        // bound or after it, and the server reads its bars.
        let worker = Backtesting::new(Later::Same);
        let (address, jobs) = behind(&bed, worker, Arc::new(Since(bound))).await;
        assert_eq!(jobs.start().await.expect("a started queue"), 0);
        let (job, status) = ran(address).await;
        assert_eq!(status["state"]["kind"], "succeeded", "{status}");

        // Its provenance names the first day's segment, which holds the
        // hundred bars before the range too.
        let path = format!("/v1/backtests/{job}/provenance");
        let answered = ask(address, &Method::GET, &path, None).await;
        if readable {
            assert_eq!(answered.status(), 200);
            let provenance: Value = answered.json().await.expect("a provenance");
            let first = &provenance["inputs"]["data"]["segments"][0];
            assert_eq!(first["first_open_ms"], T);
            assert!(first["hash"].is_string());
        } else {
            let (status, code, message) = refusal(answered).await;
            assert_eq!((status, code.as_str()), (403, "forbidden"));
            assert_eq!(message, TOO_OLD);
            // What names no segment is answered as before.
            for rest in ["", "/result", "/logs"] {
                let path = format!("/v1/backtests/{job}{rest}");
                let answered = ask(address, &Method::GET, &path, None).await;
                assert_eq!(answered.status(), 200, "{path}");
            }
        }
    }
}

#[tokio::test]
async fn a_policy_is_asked_for_a_provenance_as_for_the_range_its_segments_hold() {
    let bed = Bed::new();
    stored(&bed);
    let policy = Arc::new(Recording::default());
    let worker = Backtesting::new(Later::Same);
    let (address, jobs) = behind(&bed, worker, policy.clone()).await;
    assert_eq!(jobs.start().await.expect("a started queue"), 0);
    let (job, status) = ran(address).await;
    assert_eq!(status["state"]["kind"], "succeeded", "{status}");
    policy.taken();

    let path = format!("/v1/backtests/{job}/provenance");
    assert_eq!(ask(address, &Method::GET, &path, None).await.status(), 200);
    let market = named(&market(Category::Spot));
    // From the first bar of the first day's segment, before the job's
    // range, to the range's end, which a segment packed for the job holds.
    assert_eq!(
        policy.taken(),
        [
            (None, "server".to_string()),
            (None, format!("history {market} {T} {END}"))
        ]
    );
}
