//! Deliveries a store could not take, on each backend: a store that
//! cannot be reached, a commit whose answer was lost after it landed and
//! one lost with its commit, a writer that holds a SQLite store, and a
//! store whose settings cannot keep a commit. A delivery is acknowledged
//! only where its record is proven, and sent again it is recorded once.

use std::sync::Arc;
use std::time::{Duration, Instant};

use quantforge::StorageError;
use quantforge::automation::{InboxService, PolicyError};
use quantforge::model::execution::SignalState;
use quantforge::model::futures::ProfileId;
use quantforge::ports::{SystemClock, WebhookRoutes};
use quantforge::server::WebhookLimits;
use reqwest::header::RETRY_AFTER;
use serde_json::Value;

use crate::faulty::{Faults, Faulty};
use crate::receiver::{Opened, Receiver, said, token};
use crate::support::{Backend, Sqlite, on_each_backend};

const ENTRY: &str = "trend:entry:long:SOLUSDT.P:2026-10-20T00:00:00Z";

on_each_backend!(
    a_store_that_cannot_be_reached_is_answered_503_and_the_resend_is_recorded,
    a_commit_whose_answer_was_lost_is_acknowledged_only_once_its_record_is_found,
    a_record_that_landed_and_could_not_be_proven_is_judged_all_the_same,
    a_commit_that_lands_after_its_delivery_was_refused_is_judged_without_a_resend,
    a_commit_that_lands_late_is_judged_however_many_deliveries_came_meanwhile,
    a_lost_answer_whose_commit_did_not_land_is_not_acknowledged,
    a_store_that_cannot_keep_a_commit_takes_no_delivery,
);

/// The refusal of a delivery that was not recorded: `503`, to be sent
/// again, and never `504`.
async fn not_recorded(receiver: &Receiver, profile: &str, payload: &str) {
    let body = receiver.fixture.payload(payload).bytes();
    let response = receiver
        .deliver(profile, body)
        .send()
        .await
        .expect("an answer");
    assert_eq!(response.status(), 503);
    assert_eq!(response.headers()[RETRY_AFTER.as_str()], "1");
    let body: Value = response.json().await.expect("a JSON body");
    assert_eq!(body["error"]["code"], "unavailable");
    assert_eq!(
        body["error"]["message"],
        "the delivery could not be recorded in time; deliver it again"
    );
}

async fn a_store_that_cannot_be_reached_is_answered_503_and_the_resend_is_recorded<B: Backend>(
    backend: &B,
) where
    B::Store: Opened,
{
    let receiver = Receiver::start(backend).await;
    receiver.faults.down(true);
    // TradingView sends a delivery four times at most.
    for _ in 0..4 {
        not_recorded(&receiver, "bn-linear", "bn-linear-long-entry").await;
    }
    receiver.faults.down(false);
    assert_eq!(receiver.faults.commits(), 0);
    assert!(receiver.recorded("bn-linear", ENTRY).is_none());
    // The store answers again, and the alert's next delivery is its first.
    let (status, receipt) = receiver.payload("bn-linear", "bn-linear-long-entry").await;
    assert_eq!((status, said(&receipt)), (200, ("received", None)));
    assert_eq!(receiver.noted("bn-linear", ENTRY), 1);
    let counts = receiver.webhooks.counts();
    assert_eq!((counts.not_recorded, counts.recorded), (4, 1));
}

async fn a_commit_whose_answer_was_lost_is_acknowledged_only_once_its_record_is_found<B: Backend>(
    backend: &B,
) where
    B::Store: Opened,
{
    let receiver = Receiver::start(backend).await;
    // The commit lands, and the store's answer never comes.
    receiver.faults.lose_after_commit(1);
    let (status, receipt) = receiver.payload("by-linear", "by-linear-long-entry").await;
    assert_eq!(status, 200, "{receipt}");
    // Found by its profile, its ID and its payload's hash: recorded, and
    // answered as the delivery already recorded that it now is.
    assert_eq!(said(&receipt), ("duplicate", None));
    assert_eq!(receipt["signal_id"], ENTRY);
    // The write was made once, and never again to mend an answer.
    assert_eq!(receiver.faults.commits(), 1);
    let record = receiver.recorded("by-linear", ENTRY).expect("recorded");
    assert_eq!(record.state(), SignalState::Received);
    assert_eq!(receiver.noted("by-linear", ENTRY), 1);
    // Another payload under that ID, whose answer is lost too: what the
    // inbox holds is not what this delivery brought, so nothing proves its
    // own record, and it is not acknowledged.
    receiver.faults.lose_after_commit(1);
    not_recorded(&receiver, "by-linear", "another-price").await;
    // Sent again it is the conflict it is, and the first delivery stands.
    let (_, conflict) = receiver.payload("by-linear", "another-price").await;
    assert_eq!(said(&conflict), ("rejected", Some("conflict")));
    let held = receiver.recorded("by-linear", ENTRY).expect("recorded");
    assert_eq!(held.payload_hash(), record.payload_hash());
    let judged = receiver
        .inbox
        .judge(&receiver.venues())
        .await
        .expect("a pass");
    assert_eq!((judged.admitted, judged.read()), (1, 1), "{judged:?}");
}

async fn a_record_that_landed_and_could_not_be_proven_is_judged_all_the_same<B: Backend>(
    backend: &B,
) where
    B::Store: Opened,
{
    let receiver = Receiver::start(backend).await;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let inbox = Arc::clone(&receiver.inbox);
    let venues = receiver.venues();
    let following = tokio::spawn(async move {
        let stopped = async {
            let _ = stopped.await;
        };
        inbox.follow(venues.as_ref(), stopped).await;
    });
    // The commit lands, its answer is lost, and the look for its record is
    // not answered either: nothing proves it, so it is not acknowledged.
    receiver.faults.lose_after_commit(1);
    receiver.faults.fail_signal_reads(1);
    not_recorded(&receiver, "bn-linear", "bn-linear-long-exit").await;
    // It is there all the same, and whoever follows the inbox is told to
    // look: an exit is not left unjudged until some other delivery comes.
    let exit = receiver.fixture.signal("bn-linear-long-exit").id;
    let mut state = SignalState::Received;
    for _ in 0..1_000 {
        let record = receiver
            .recorded("bn-linear", exit.as_str())
            .expect("recorded");
        state = record.state();
        if state.is_judged() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(state, SignalState::Noop);
    // TradingView's resend is the duplicate it is.
    let (_, again) = receiver.payload("bn-linear", "bn-linear-long-exit").await;
    assert_eq!(said(&again), ("duplicate", None));
    stop.send(()).expect("still following");
    tokio::time::timeout(Duration::from_secs(10), following)
        .await
        .expect("it stops when told")
        .expect("it ends");
}

async fn a_commit_that_lands_after_its_delivery_was_refused_is_judged_without_a_resend<B: Backend>(
    backend: &B,
) where
    B::Store: Opened,
{
    let receiver = Receiver::start(backend).await;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let inbox = Arc::clone(&receiver.inbox);
    let venues = receiver.venues();
    let following = tokio::spawn(async move {
        let stopped = async {
            let _ = stopped.await;
        };
        inbox.follow(venues.as_ref(), stopped).await;
    });
    // The store gives no answer for the write, and the look for its record
    // finds none: the write has not landed yet. It does, a second and a
    // half later, after the pass the refusal asked for has found nothing.
    receiver.faults.land_late(1);
    not_recorded(&receiver, "bn-linear", "bn-linear-long-exit").await;
    let exit = receiver.fixture.signal("bn-linear-long-exit").id;
    assert!(receiver.recorded("bn-linear", exit.as_str()).is_none());
    // No delivery follows, and the signal is judged all the same: whoever
    // follows the inbox goes on looking while such a write may still land.
    let mut state = None;
    for _ in 0..1_000 {
        let record = receiver.recorded("bn-linear", exit.as_str());
        state = record.map(|record| record.state());
        if state.is_some_and(SignalState::is_judged) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(state, Some(SignalState::Noop));
    stop.send(()).expect("still following");
    tokio::time::timeout(Duration::from_secs(10), following)
        .await
        .expect("it stops when told")
        .expect("it ends");
}

async fn a_commit_that_lands_late_is_judged_however_many_deliveries_came_meanwhile<B: Backend>(
    backend: &B,
) where
    B::Store: Opened,
{
    let limits = WebhookLimits {
        max_deliveries_per_min: 1_000,
        ..WebhookLimits::default()
    };
    let receiver = Receiver::start_with(backend, limits, true).await;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let inbox = Arc::clone(&receiver.inbox);
    let venues = receiver.venues();
    let following = tokio::spawn(async move {
        let stopped = async {
            let _ = stopped.await;
        };
        inbox.follow(venues.as_ref(), stopped).await;
    });
    // The store gives no answer for an exit's write, and holds the write
    // back until the test lets it land.
    receiver.faults.hold_back(1);
    not_recorded(&receiver, "bn-linear", "bn-linear-long-exit").await;
    // Meanwhile another profile's alerts keep coming, each judged before
    // the next is sent, so each is a pass of its own: more passes than a
    // minute has seconds.
    let entry = receiver.fixture.payload("by-linear-long-entry").bytes();
    let entry = String::from_utf8(entry).expect("a body that is text");
    for alert in 0..70 {
        let named = entry.replace(
            "\"source\": \"trend\"",
            &format!("\"source\": \"alert-{alert}\""),
        );
        let (status, receipt) = receiver.delivered("by-linear", named).await;
        assert_eq!(
            (status, said(&receipt)),
            (200, ("received", None)),
            "alert {alert}"
        );
        let id = format!("alert-{alert}:entry:long:SOLUSDT.P:2026-10-20T00:00:00Z");
        let mut judged = false;
        for _ in 0..1_000 {
            let record = receiver.recorded("by-linear", &id).expect("recorded");
            judged = record.state().is_judged();
            if judged {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(judged, "alert {alert} is judged");
    }
    // The write lands now, with no delivery after it, and is judged: the
    // follower looks for it by the clock, whatever else woke it.
    assert_eq!(receiver.faults.land_held(), 1);
    let exit = receiver.fixture.signal("bn-linear-long-exit").id;
    let mut state = None;
    for _ in 0..1_000 {
        let record = receiver.recorded("bn-linear", exit.as_str());
        state = record.map(|record| record.state());
        if state.is_some_and(SignalState::is_judged) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(state, Some(SignalState::Noop));
    stop.send(()).expect("still following");
    tokio::time::timeout(Duration::from_secs(10), following)
        .await
        .expect("it stops when told")
        .expect("it ends");
}

async fn a_lost_answer_whose_commit_did_not_land_is_not_acknowledged<B: Backend>(backend: &B)
where
    B::Store: Opened,
{
    let receiver = Receiver::start(backend).await;
    receiver.faults.lose_before_commit(1);
    not_recorded(&receiver, "bn-linear", "bn-linear-long-entry").await;
    assert_eq!(receiver.faults.commits(), 1);
    assert!(receiver.recorded("bn-linear", ENTRY).is_none());
    // TradingView sends it again five seconds later: its first delivery.
    let (status, receipt) = receiver.payload("bn-linear", "bn-linear-long-entry").await;
    assert_eq!((status, said(&receipt)), (200, ("received", None)));
    assert_eq!(receiver.noted("bn-linear", ENTRY), 1);
}

async fn a_store_that_cannot_keep_a_commit_takes_no_delivery<B: Backend>(backend: &B)
where
    B::Store: Opened,
{
    let faults = Arc::new(Faults::default());
    let store = Faulty::new(backend.open().any(), Arc::clone(&faults));
    let open = |store: Faulty| {
        let within = move |left: Duration| store.within(left);
        InboxService::open(within, Arc::new(SystemClock), Duration::from_secs(5))
    };
    // As the store stands, it keeps its commits.
    let inbox = open(store.within(Duration::from_secs(5))).expect("an inbox");
    // A route to a profile the store does not hold is found before a
    // delivery is.
    let stranger = ProfileId::new("nobody").expect("a profile id");
    let routes = WebhookRoutes::new()
        .with(stranger.clone(), &token("nobody"))
        .expect("a route");
    match inbox.check_routes(&routes) {
        Err(PolicyError::UnknownProfile(profile)) => assert_eq!(profile, stranger),
        other => panic!("an unknown profile, not {other:?}"),
    }
    // With a setting short of a durable commit, no inbox opens over it.
    faults.weaken();
    match open(store) {
        Err(StorageError::DurabilityUnmet(problem)) => {
            assert!(
                problem.contains("synchronous is off, and needs full"),
                "{problem}"
            );
        }
        other => panic!("a refusal, not {:?}", other.map(|_| ())),
    }
}

/// SQLite's one writer, held by another connection for longer than a
/// delivery may take: the delivery waits no longer than its deadline, is
/// not acknowledged, and is recorded when it comes again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_writer_that_holds_the_store_keeps_a_delivery_no_longer_than_its_deadline() {
    let backend = Sqlite::new();
    let limits = WebhookLimits {
        budget: Duration::from_millis(600),
        ..WebhookLimits::default()
    };
    let receiver = Receiver::start_with(&backend, limits, true).await;
    let path = backend.open().path().to_path_buf();
    let writer = rusqlite::Connection::open(path).expect("a connection");
    writer
        .execute_batch("BEGIN IMMEDIATE")
        .expect("the write lock");
    let asked = Instant::now();
    not_recorded(&receiver, "bn-linear", "bn-linear-long-entry").await;
    let took = asked.elapsed();
    // The store's wait for the lock is three quarters of the budget, and
    // the answer comes by the deadline and the 100 ms the route gives a
    // thread to hand its answer back. The margin past that is the test's
    // own: a request made and read on a machine that runs other tests.
    let budget = limits.budget;
    let margin = Duration::from_millis(500);
    assert!(took >= budget / 2, "refused after {took:?}");
    assert!(
        took < budget + Duration::from_millis(100) + margin,
        "refused after {took:?}"
    );
    writer.execute_batch("COMMIT").expect("the lock given back");
    assert!(receiver.recorded("bn-linear", ENTRY).is_none());
    let (status, receipt) = receiver.payload("bn-linear", "bn-linear-long-entry").await;
    assert_eq!((status, said(&receipt)), (200, ("received", None)));
}
