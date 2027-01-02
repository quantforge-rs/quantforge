//! What becomes of a recorded signal after its answer, on each backend:
//! judged right after by whoever follows the inbox, kept waiting by a
//! venue that is down and never changed by it, and taken up by the next
//! process.

use std::sync::Arc;
use std::time::Duration;

use quantforge::ExecutionStore;
use quantforge::automation::JUDGE_BATCH;
use quantforge::model::execution::SignalState;
use quantforge::server::WebhookLimits;

use crate::receiver::{DELIVERED_MS, Opened, Receiver, said};
use crate::support::{Backend, on_each_backend};

const ENTRY: &str = "trend:entry:long:SOLUSDT.P:2026-10-20T00:00:00Z";

on_each_backend!(
    a_recorded_signal_is_judged_right_after_its_answer,
    a_venue_that_is_down_delays_an_admission_and_never_changes_one,
    however_many_of_one_profiles_signals_wait_another_profiles_is_judged,
    what_an_earlier_process_recorded_is_judged_by_the_next,
);

/// Waits until `profile`'s entry is judged, and answers what it came to:
/// a bounded wait, a hundred times longer than it takes.
async fn judged(receiver: &Receiver, profile: &str) -> SignalState {
    for _ in 0..1_000 {
        let record = receiver.recorded(profile, ENTRY).expect("recorded");
        if record.state().is_judged() {
            return record.state();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{profile}'s entry was not judged in ten seconds");
}

async fn a_recorded_signal_is_judged_right_after_its_answer<B: Backend>(backend: &B)
where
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
    // Nothing waits, and nothing is asked of a venue for the answer.
    let (status, receipt) = receiver.payload("bn-linear", "bn-linear-long-entry").await;
    assert_eq!((status, said(&receipt)), (200, ("received", None)));
    assert_eq!(judged(&receiver, "bn-linear").await, SignalState::Admitted);
    // And the next one, of another profile.
    let (_, receipt) = receiver.payload("bn-inverse", "bn-inverse-long-exit").await;
    assert_eq!(said(&receipt), ("received", None));
    let exit = receiver.fixture.signal("bn-inverse-long-exit").id;
    for _ in 0..1_000 {
        let record = receiver
            .recorded("bn-inverse", exit.as_str())
            .expect("recorded");
        if record.state().is_judged() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let record = receiver
        .recorded("bn-inverse", exit.as_str())
        .expect("recorded");
    assert_eq!(record.state(), SignalState::Noop);
    stop.send(()).expect("still following");
    tokio::time::timeout(Duration::from_secs(10), following)
        .await
        .expect("it stops when told")
        .expect("it ends");
}

async fn a_venue_that_is_down_delays_an_admission_and_never_changes_one<B: Backend>(backend: &B)
where
    B::Store: Opened,
{
    let receiver = Receiver::start(backend).await;
    for (profile, payload) in [
        ("bn-linear", "bn-linear-long-entry"),
        ("bn-linear", "bn-linear-long-exit"),
        ("by-linear", "by-linear-long-entry"),
    ] {
        // Answered all the same: no venue is asked before the answer.
        let (status, receipt) = receiver.payload(profile, payload).await;
        assert_eq!(
            (status, said(&receipt)),
            (200, ("received", None)),
            "{payload}"
        );
    }
    // Binance's linear list cannot be read: its profile's signals wait, in
    // their order, and the other profile's is judged.
    let down = receiver.venues_but(&["bn-linear"]);
    let pass = receiver.inbox.judge(&down).await.expect("a pass");
    assert_eq!((pass.admitted, pass.waiting), (1, 2), "{pass:?}");
    assert_eq!(judged(&receiver, "by-linear").await, SignalState::Admitted);
    let waiting = receiver.recorded("bn-linear", ENTRY).expect("recorded");
    assert_eq!(waiting.state(), SignalState::Received);
    // Ten minutes on the venue answers. The entry arrived in time, and is
    // held to that time: admitted, with the policy as it stands.
    receiver.clock.set(DELIVERED_MS + 600_000);
    let pass = receiver
        .inbox
        .judge(&receiver.venues())
        .await
        .expect("a pass");
    assert_eq!(
        (pass.admitted, pass.noop, pass.waiting),
        (1, 1, 0),
        "{pass:?}"
    );
    let admitted = receiver.recorded("bn-linear", ENTRY).expect("recorded");
    assert_eq!(admitted.state(), SignalState::Admitted);
    assert_eq!(admitted.received_at_ms(), DELIVERED_MS);
    assert_eq!(admitted.judged_at_ms(), Some(DELIVERED_MS + 600_000));
    // A pass with nothing to judge reads nothing.
    let pass = receiver
        .inbox
        .judge(&receiver.venues())
        .await
        .expect("a pass");
    assert_eq!(pass.read(), 0);
}

async fn however_many_of_one_profiles_signals_wait_another_profiles_is_judged<B: Backend>(
    backend: &B,
) where
    B::Store: Opened,
{
    let limits = WebhookLimits {
        max_deliveries_per_min: 1_000,
        ..WebhookLimits::default()
    };
    let receiver = Receiver::start_with(backend, limits, true).await;
    // More alerts of one profile than a pass reads at first, and than it
    // reads next, each with a name of its own, and then one of another
    // profile.
    let alerts = 2 * JUDGE_BATCH + 6;
    let entry = receiver.fixture.payload("bn-linear-long-entry").bytes();
    let entry = String::from_utf8(entry).expect("a body that is text");
    for alert in 0..alerts {
        let named = entry.replace(
            "\"source\": \"trend\"",
            &format!("\"source\": \"alert-{alert}\""),
        );
        assert_ne!(named, entry);
        let (status, receipt) = receiver.delivered("bn-linear", named).await;
        assert_eq!(
            (status, said(&receipt)),
            (200, ("received", None)),
            "alert {alert}"
        );
    }
    let (_, receipt) = receiver.payload("by-linear", "by-linear-long-entry").await;
    assert_eq!(said(&receipt), ("received", None));
    // The first profile's venue is down: all of its alerts wait, and the
    // other profile's, recorded after every one of them, is judged.
    let down = receiver.venues_but(&["bn-linear"]);
    let pass = receiver.inbox.judge(&down).await.expect("a pass");
    assert_eq!((pass.admitted, pass.waiting), (1, alerts), "{pass:?}");
    assert_eq!(judged(&receiver, "by-linear").await, SignalState::Admitted);
    // The venue answers: every alert that waited is judged, in one pass.
    let pass = receiver
        .inbox
        .judge(&receiver.venues())
        .await
        .expect("a pass");
    assert_eq!((pass.admitted, pass.waiting), (alerts, 0), "{pass:?}");
}

async fn what_an_earlier_process_recorded_is_judged_by_the_next<B: Backend>(backend: &B)
where
    B::Store: Opened,
{
    let earlier = Receiver::start(backend).await;
    let (_, receipt) = earlier.payload("bn-linear", "bn-linear-long-entry").await;
    assert_eq!(said(&receipt), ("received", None));
    // The process ends before it judged the signal, and another starts.
    let next = Receiver::restart(backend).await;
    let held = next.recorded("bn-linear", ENTRY).expect("recorded");
    assert_eq!(held.state(), SignalState::Received);
    // The same alert sent again meanwhile is the delivery it was.
    let (_, again) = next.payload("bn-linear", "bn-linear-long-entry").await;
    assert_eq!(said(&again), ("duplicate", None));
    let pass = next.inbox.judge(&next.venues()).await.expect("a pass");
    assert_eq!((pass.admitted, pass.waiting), (1, 0), "{pass:?}");
    assert_eq!(judged(&next, "bn-linear").await, SignalState::Admitted);
    // One signal, one intent, two deliveries noted.
    assert_eq!(next.noted("bn-linear", ENTRY), 2);
    assert_eq!(
        next.store.unsettled_intents().expect("the intents").len(),
        1
    );
}
