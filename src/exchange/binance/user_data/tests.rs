//! Binance's user data stream read from a stand-in for its WebSocket API on
//! this machine: the signed subscription and nothing of the listen keys
//! Binance retired, its refusals without the credentials they were made
//! with, the account's events read exactly ([`events`]), and every way the
//! stream ends or fails, at a pace no test has to wait for.

mod events;
pub(crate) mod stand_in;

use std::future::poll_fn;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use serde_json::json;
use tokio::sync::Notify;
use tokio::task::{coop, yield_now};
use tokio::time::{sleep, timeout};
use url::Url;

use super::*;
use crate::ExchangeErrorKind;
use crate::exchange::ApiCredentials;
use crate::exchange::binance::client::SPOT;
use crate::exchange::binance::signing;
use stand_in::{BOUND, Script, StandIn, exchange_ms, play, refuse};

/// Sentinels no scanner takes for a credential, and that a leak shows.
const SENTINEL_NAME: &str = "stand-in-account";
const SENTINEL_SIGNER: &str = "stand-in-signer";

const FAST: Limits = Limits {
    lifetime: Duration::from_secs(3_600),
    silence: Duration::from_secs(10),
};

fn transport(url: &Url) -> Transport {
    let mut transport = Transport::new(&SPOT, url.clone());
    transport.set_credentials(ApiCredentials {
        api_key: SENTINEL_NAME.to_string(),
        secret: SENTINEL_SIGNER.to_string(),
    });
    transport
}

async fn opened(stand_in: &StandIn, limits: Limits) -> BinanceUserDataStream {
    open(&transport(&stand_in.url), limits)
        .await
        .expect("a stream")
}

async fn next(stream: &mut BinanceUserDataStream) -> Result<UserDataUpdate, ExchangeError> {
    timeout(BOUND, stream.next_update()).await.expect("in time")
}

/// An error and the errors under it, on one line.
fn chain(err: &dyn std::error::Error) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

// What replaced the listen keys Binance retired for Spot on 2026-02-20:
// one signed call, and nothing asked of the endpoints that served them.
#[tokio::test]
async fn a_stream_is_one_signed_subscription_at_binances_time_and_makes_no_listen_key_call() {
    let stand_in = StandIn::start(vec![play(|mut session| async move {
        session.subscribe(7).await;
        session.gone().await;
    })])
    .await;
    let before = exchange_ms();
    let stream = opened(&stand_in, FAST).await;
    let after = exchange_ms();
    assert_eq!(stream.subscription(), "7");
    drop(stream);
    stand_in.played().await;

    // The clock, then the connection: no `/api/v3/userDataStream` among them.
    assert_eq!(stand_in.paths(), ["/api/v3/time", "/ws-api/v3"]);
    let calls = stand_in.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0]["method"], "userDataStream.subscribe.signature");
    let params = calls[0]["params"].as_object().expect("params");
    let mut names: Vec<&str> = params.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(names, ["apiKey", "recvWindow", "signature", "timestamp"]);
    assert_eq!(params["apiKey"], SENTINEL_NAME);
    assert_eq!(params["recvWindow"], 5_000);
    // An hour ahead of this machine: Binance's time, not the local one.
    let timestamp = params["timestamp"].as_i64().expect("a timestamp");
    assert!(
        (before - 1_000..=after + 1_000).contains(&timestamp),
        "{timestamp} is not between {before} and {after}"
    );
    let signed = format!("apiKey={SENTINEL_NAME}&recvWindow=5000&timestamp={timestamp}");
    assert_eq!(
        params["signature"],
        signing::sign(SENTINEL_SIGNER, &signed).expect("a signature")
    );
}

#[tokio::test]
async fn a_client_without_credentials_connects_nowhere() {
    let stand_in = StandIn::start(Vec::new()).await;
    let refused = open(&Transport::new(&SPOT, stand_in.url.clone()), FAST)
        .await
        .expect_err("no credentials");
    assert_eq!(refused.kind(), ExchangeErrorKind::MissingCredentials);
    assert!(stand_in.paths().is_empty(), "{:?}", stand_in.paths());
}

#[tokio::test]
async fn a_refused_subscription_says_why_and_never_with_the_key_or_the_signature() {
    for (status, code, said, kind) in [
        (
            401,
            -2015,
            "Invalid API-key, IP, or permissions for action.",
            ExchangeErrorKind::Unauthorized,
        ),
        (
            401,
            -2014,
            "API-key format invalid.",
            ExchangeErrorKind::Unauthorized,
        ),
        (
            400,
            -1022,
            "Signature for this request is not valid.",
            ExchangeErrorKind::Unauthorized,
        ),
        (
            400,
            -1102,
            "Mandatory parameter 'timestamp' was not sent.",
            ExchangeErrorKind::InvalidRequest,
        ),
    ] {
        let stand_in = StandIn::start(vec![play(move |mut session| async move {
            let call = session.call().await;
            // An answer that echoes the call, as a proxy in between may.
            let echoed = format!("{said} {}", call["params"]);
            session
                .answer(
                    &call,
                    status,
                    json!({ "error": { "code": code, "msg": echoed } }),
                )
                .await;
            session.gone().await;
        })])
        .await;
        let refused = open(&transport(&stand_in.url), FAST)
            .await
            .expect_err("a refusal");
        assert_eq!(refused.kind(), kind, "{code}");
        let ExchangeError::Api { code: told, .. } = &refused else {
            panic!("an api error, not {refused:?}");
        };
        assert_eq!(*told, Some(code));
        // The answer was as good as it is certain: nothing is called again.
        let calls = stand_in.calls();
        assert_eq!(calls.len(), 1, "{code}");
        let signature = calls[0]["params"]["signature"].as_str().expect("signed");
        let text = format!("{} {refused:?}", chain(&refused));
        assert!(text.contains(said), "{text}");
        assert!(text.contains("[signature]"), "{text}");
        assert!(text.contains("[api key]"), "{text}");
        for secret in [signature, SENTINEL_NAME, SENTINEL_SIGNER] {
            assert!(!text.contains(secret), "{code}: a credential is shown");
        }
        stand_in.played().await;
    }
}

#[tokio::test]
async fn a_key_binance_stops_taking_fails_the_stream_it_opened() {
    let stand_in = StandIn::start(vec![play(|mut session| async move {
        session.subscribe(0).await;
        session
            .send(&json!({
                "id": null, "status": 401,
                "error": {
                    "code": -2015,
                    "msg": "Invalid API-key, IP, or permissions for action."
                }
            }))
            .await;
        session.gone().await;
    })])
    .await;
    let mut stream = opened(&stand_in, FAST).await;
    let failed = next(&mut stream).await.expect_err("a revoked key");
    assert_eq!(failed.kind(), ExchangeErrorKind::Unauthorized);
    assert_eq!(
        failed.to_string(),
        "api error: code=Some(-2015) message=Invalid API-key, IP, or permissions for action."
    );
    drop(stream);
    stand_in.played().await;
}

#[tokio::test]
async fn a_refused_timestamp_is_called_once_more_at_binances_clock_read_again() {
    let skewed = || {
        json!({ "error": {
            "code": -1021, "msg": "Timestamp for this request is outside of the recvWindow."
        } })
    };
    let stand_in = StandIn::start(vec![
        play(move |mut session| async move {
            let call = session.call().await;
            session.answer(&call, 400, skewed()).await;
            session.subscribe(5).await;
            session.gone().await;
        }),
        play(move |mut session| async move {
            for _ in 0..2 {
                let call = session.call().await;
                session.answer(&call, 400, skewed()).await;
            }
            session.gone().await;
        }),
    ])
    .await;
    let transport = transport(&stand_in.url);
    let stream = open(&transport, FAST).await.expect("a stream");
    assert_eq!(stream.subscription(), "5");
    assert_eq!(
        stand_in.paths(),
        ["/api/v3/time", "/ws-api/v3", "/api/v3/time"]
    );
    let calls = stand_in.calls();
    assert_ne!(calls[0]["id"], calls[1]["id"]);

    // Refused twice, it fails.
    let refused = open(&transport, FAST).await.expect_err("refused twice");
    assert_eq!(refused.kind(), ExchangeErrorKind::ClockSkew);
    assert_eq!(stand_in.calls().len(), 4);
    drop(stream);
    stand_in.played().await;
}

#[tokio::test]
async fn the_stream_ends_with_its_subscription_its_connection_or_its_lifetime() {
    let ends: [(StreamEnd, bool, Script); 4] = [
        (
            StreamEnd::Terminated,
            true,
            play(|mut session| async move {
                session.subscribe(0).await;
                session
                    .event(0, json!({ "e": "eventStreamTerminated", "E": 1 }))
                    .await;
                assert!(session.gone().await, "a close");
            }),
        ),
        (
            StreamEnd::Shutdown,
            true,
            play(|mut session| async move {
                session.subscribe(0).await;
                // It is about the connection, and names no subscription.
                session
                    .send(&json!({ "event": { "e": "serverShutdown", "E": 1, "T": 2 } }))
                    .await;
                assert!(session.gone().await, "a close");
            }),
        ),
        (
            StreamEnd::Closed,
            true,
            play(|mut session| async move {
                session.subscribe(0).await;
                session.close().await;
            }),
        ),
        (
            StreamEnd::Lifetime,
            false,
            play(|mut session| async move {
                session.subscribe(0).await;
                assert!(session.gone().await, "a close");
            }),
        ),
    ];
    for (expected, long_lived, script) in ends {
        let stand_in = StandIn::start(vec![script]).await;
        let limits = if long_lived {
            FAST
        } else {
            Limits {
                lifetime: Duration::from_millis(300),
                ..FAST
            }
        };
        let mut stream = opened(&stand_in, limits).await;
        assert_eq!(
            next(&mut stream).await.expect("an end"),
            UserDataUpdate::Ended(expected)
        );
        stand_in.played().await;
    }
}

/// Polls `stream` for its next update once, as a task that may read once
/// more and write nothing before tokio has it yield, and drops the call: what
/// it answered, where it did.
async fn polled_once(
    stream: &mut BinanceUserDataStream,
) -> Option<Result<UserDataUpdate, ExchangeError>> {
    yield_now().await;
    let whole = poll_fn(|cx| {
        let mut spent = 0;
        while let Poll::Ready(unit) = coop::poll_proceed(cx) {
            unit.made_progress();
            spent += 1;
        }
        Poll::Ready(spent)
    })
    .await;
    yield_now().await;
    let mut next = stream.next_update();
    poll_fn(|cx| {
        for _ in 1..whole {
            if let Poll::Ready(unit) = coop::poll_proceed(cx) {
                unit.made_progress();
            }
        }
        Poll::Ready(match next.as_mut().poll(cx) {
            Poll::Ready(answered) => Some(answered),
            Poll::Pending => None,
        })
    })
    .await
}

// A run drops the call where it has something else to do by then.
#[tokio::test]
async fn a_call_dropped_as_it_closes_the_connection_leaves_the_end_to_the_next_one() {
    for (end, event) in [
        (
            StreamEnd::Terminated,
            json!({ "subscriptionId": 0, "event": { "e": "eventStreamTerminated", "E": 1 } }),
        ),
        (
            StreamEnd::Shutdown,
            json!({ "event": { "e": "serverShutdown", "E": 1, "T": 2 } }),
        ),
    ] {
        let up = Arc::new(Notify::new());
        let stand_in = StandIn::start(vec![play({
            let up = up.clone();
            move |mut session| async move {
                session.subscribe(0).await;
                // Not in one read with the answer.
                up.notified().await;
                session.send(&event).await;
                assert!(session.gone().await, "a close");
            }
        })])
        .await;
        let mut stream = opened(&stand_in, FAST).await;
        up.notify_one();
        let mut dropped = 0;
        let answered = timeout(BOUND, async {
            loop {
                if let Some(answered) = polled_once(&mut stream).await {
                    return answered;
                }
                dropped += usize::from(stream.ended.is_some());
                sleep(Duration::from_millis(1)).await;
            }
        });
        let answered = answered.await.expect("in time").expect("an end");
        assert_eq!(answered, UserDataUpdate::Ended(end));
        assert_eq!(
            dropped, 1,
            "no call was dropped as it closed the connection"
        );
        stand_in.played().await;
    }
}

#[tokio::test]
async fn a_stream_that_falls_silent_breaks_off_or_cannot_be_read_fails() {
    let quiet = Limits {
        silence: Duration::from_millis(150),
        ..FAST
    };
    let failures: [(Limits, ExchangeErrorKind, &str, Script); 4] = [
        (
            quiet,
            ExchangeErrorKind::Transport,
            "transport error: nothing came on binance's user data stream for 150ms",
            play(|mut session| async move {
                session.subscribe(0).await;
                session.gone().await;
            }),
        ),
        (
            FAST,
            ExchangeErrorKind::Transport,
            "transport error: binance's user data stream broke off: ",
            play(|mut session| async move {
                session.subscribe(0).await;
                // The connection goes without a close.
            }),
        ),
        (
            FAST,
            ExchangeErrorKind::InvalidResponse,
            "invalid response: an event of binance's user data stream could not be read \
             (executionReport): missing field `s`",
            play(|mut session| async move {
                session.subscribe(0).await;
                session.event(0, json!({ "e": "executionReport" })).await;
                session.gone().await;
            }),
        ),
        (
            FAST,
            ExchangeErrorKind::InvalidResponse,
            "invalid response: a frame of binance's user data stream could not be read: it is \
             neither an answer nor an event",
            play(|mut session| async move {
                session.subscribe(0).await;
                session.send(&json!({ "B": [{ "a": "ETH" }] })).await;
                session.gone().await;
            }),
        ),
    ];
    for (limits, kind, message, script) in failures {
        let stand_in = StandIn::start(vec![script]).await;
        let mut stream = opened(&stand_in, limits).await;
        let failed = next(&mut stream).await.expect_err("a failure");
        assert_eq!(failed.kind(), kind, "{message}");
        // What the connection broke off with follows; nothing follows the
        // others, of a frame or an event least of all.
        match message.strip_suffix(": ") {
            Some(_) => assert!(chain(&failed).starts_with(message), "{}", chain(&failed)),
            None => assert_eq!(chain(&failed), message),
        }
        drop(stream);
        stand_in.played().await;
    }
}

#[tokio::test]
async fn a_connection_refused_or_closed_before_it_answers_opens_no_stream() {
    let stand_in = StandIn::start(vec![
        refuse(403, &[], ""),
        play(|mut session| async move {
            session.call().await;
            session.close().await;
        }),
    ])
    .await;
    let transport = transport(&stand_in.url);
    let refused = open(&transport, FAST).await.expect_err("a refused upgrade");
    assert_eq!(refused.kind(), ExchangeErrorKind::RateLimited);
    assert_eq!(
        refused.to_string(),
        "api error: code=Some(403) message=binance refused to open its user data stream with \
         http 403 Forbidden"
    );
    let failed = open(&transport, FAST).await.expect_err("no answer");
    assert_eq!(
        chain(&failed),
        "transport error: binance closed its user data stream before it answered"
    );
    stand_in.played().await;
}

// A connection that ended is never taken up again: the next one subscribes
// anew, with a call signed at its own time.
#[tokio::test]
async fn every_connection_is_subscribed_by_a_call_of_its_own() {
    let one = |id| {
        play(move |mut session| async move {
            session.subscribe(id).await;
            session
                .event(id, json!({ "e": "eventStreamTerminated", "E": 1 }))
                .await;
            session.gone().await;
        })
    };
    let stand_in = StandIn::start(vec![one(0), one(1)]).await;
    let transport = transport(&stand_in.url);
    for id in ["0", "1"] {
        let mut stream = open(&transport, FAST).await.expect("a stream");
        assert_eq!(stream.subscription(), id);
        assert_eq!(
            next(&mut stream).await.expect("an end"),
            UserDataUpdate::Ended(StreamEnd::Terminated)
        );
        // So that the next call is signed at another millisecond.
        sleep(Duration::from_millis(5)).await;
    }
    let calls = stand_in.calls();
    let of = |name: &str| [&calls[0]["params"][name], &calls[1]["params"][name]];
    assert!(calls.iter().all(|call| call["method"] == SUBSCRIBE));
    assert_ne!(calls[0]["id"], calls[1]["id"]);
    assert_ne!(of("timestamp")[0], of("timestamp")[1]);
    assert_ne!(of("signature")[0], of("signature")[1]);
    // The clock is read once, for the first of them.
    assert_eq!(
        stand_in.paths(),
        ["/api/v3/time", "/ws-api/v3", "/ws-api/v3"]
    );
    stand_in.played().await;
}
