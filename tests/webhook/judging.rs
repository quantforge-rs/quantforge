//! What becomes of a recorded signal after its answer, on each backend:
//! judged right after by whoever follows the inbox, kept waiting by a
//! venue that is down and never changed by it, and taken up by the next
//! process.

use std::sync::Arc;
use std::time::{Duration, Instant};

use quantforge::ExecutionStore;
use quantforge::automation::{
    ExecutionLedger, InboxService, JUDGE_BATCH, PROFILES_AT_ONCE, PolicyService, SignalVenues,
    VENUE_WAIT,
};
use quantforge::model::execution::{ExecutionScope, SignalState};
use quantforge::model::futures::ProfileId;
use quantforge::model::{AccountRef, Category, VenueAccountId};
use quantforge::ports::SystemClock;
use quantforge::ports::futures::InstrumentConnector;
use quantforge::server::{WebhookLimits, read_delivery};
use serde_json::json;

use crate::faulty::Faulty;
use crate::receiver::{Asked, DELIVERED_MS, Opened, Pace, Paced, Receiver, said};
use crate::support::{Backend, on_each_backend};

const ENTRY: &str = "trend:entry:long:SOLUSDT.P:2026-10-20T00:00:00Z";

on_each_backend!(
    a_recorded_signal_is_judged_right_after_its_answer,
    a_venue_that_is_down_delays_an_admission_and_never_changes_one,
    a_venue_that_never_answers_holds_up_its_own_profile_alone,
    a_profile_that_takes_long_keeps_no_other_profile_from_its_turn,
    a_pass_reads_no_further_ahead_than_its_host_allows,
    a_venue_is_asked_once_in_a_pass_however_often_the_pass_reads_the_store,
    a_follower_told_to_stop_leaves_a_pass_that_waits_for_a_venue,
    an_entry_is_recorded_at_the_time_its_age_was_measured_at,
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

async fn a_venue_that_never_answers_holds_up_its_own_profile_alone<B: Backend>(backend: &B)
where
    B::Store: Opened,
{
    let receiver = Receiver::start(backend).await;
    // The profile whose venue hangs is the one recorded first, with more
    // alerts than a pass reads at first: the other profile's entry lies
    // behind all of them.
    let alerts = JUDGE_BATCH + 6;
    let entry = receiver.fixture.payload("bn-linear-long-entry").bytes();
    let entry = String::from_utf8(entry).expect("a body that is text");
    for alert in 1..alerts {
        let named = entry.replace(
            "\"source\": \"trend\"",
            &format!("\"source\": \"alert-{alert}\""),
        );
        let (_, receipt) = receiver.delivered("bn-linear", named).await;
        assert_eq!(said(&receipt), ("received", None), "alert {alert}");
    }
    for (profile, payload) in [
        ("bn-linear", "bn-linear-long-entry"),
        ("by-linear", "by-linear-long-entry"),
    ] {
        let (_, receipt) = receiver.payload(profile, payload).await;
        assert_eq!(said(&receipt), ("received", None), "{payload}");
    }
    let inbox = Arc::clone(&receiver.inbox);
    let (hung, _) = receiver.venues_hung(&["bn-linear"]);
    let began = Instant::now();
    let pass = tokio::spawn(async move { inbox.judge(hung.as_ref()).await });
    // The other profile's entry is admitted while the first one's venue is
    // still being waited for.
    assert_eq!(judged(&receiver, "by-linear").await, SignalState::Admitted);
    assert!(began.elapsed() < VENUE_WAIT / 2, "{:?}", began.elapsed());
    assert!(!pass.is_finished());
    // The pass gives the venue its wait and no more, and leaves the signal
    // as it was.
    let came_to = tokio::time::timeout(VENUE_WAIT * 3, pass)
        .await
        .expect("a pass ends")
        .expect("it ends")
        .expect("a pass");
    assert_eq!(
        (came_to.admitted, came_to.waiting),
        (1, alerts),
        "{came_to:?}"
    );
    let took = began.elapsed();
    assert!(took >= VENUE_WAIT, "the pass ended after {took:?}");
    let waiting = receiver.recorded("bn-linear", ENTRY).expect("recorded");
    assert_eq!(waiting.state(), SignalState::Received);
}

async fn a_follower_told_to_stop_leaves_a_pass_that_waits_for_a_venue<B: Backend>(backend: &B)
where
    B::Store: Opened,
{
    let receiver = Receiver::start(backend).await;
    let (_, receipt) = receiver.payload("bn-linear", "bn-linear-long-entry").await;
    assert_eq!(said(&receipt), ("received", None));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let inbox = Arc::clone(&receiver.inbox);
    let (hung, asked) = receiver.venues_hung(&["bn-linear"]);
    let following = tokio::spawn(async move {
        let stopped = async {
            let _ = stopped.await;
        };
        inbox.follow(hung.as_ref(), stopped).await;
    });
    // Its first pass has asked the venue, and waits for an answer.
    tokio::time::timeout(VENUE_WAIT, asked.now.notified())
        .await
        .expect("the pass asks the venue");
    assert!(!following.is_finished());
    let told = Instant::now();
    stop.send(()).expect("still following");
    tokio::time::timeout(VENUE_WAIT, following)
        .await
        .expect("it stops before the venue's wait is over")
        .expect("it ends");
    assert!(told.elapsed() < VENUE_WAIT / 2, "{:?}", told.elapsed());
    // What the pass was on is as it was, for the next process to judge.
    let left = receiver.recorded("bn-linear", ENTRY).expect("recorded");
    assert_eq!(left.state(), SignalState::Received);
}

async fn an_entry_is_recorded_at_the_time_its_age_was_measured_at<B: Backend>(backend: &B)
where
    B::Store: Opened,
{
    let receiver = Receiver::start(backend).await;
    // The alert fired 60 seconds ago to the millisecond, which is in time,
    // and every later reading of the clock is past the limit.
    let fired_ms = receiver.fixture.signal("bn-linear-long-entry").fire_time_ms;
    receiver.clock.set(fired_ms + 60_000);
    receiver.clock.step(1);
    let (status, receipt) = receiver.payload("bn-linear", "bn-linear-long-entry").await;
    assert_eq!((status, said(&receipt)), (200, ("received", None)));
    receiver.clock.step(0);
    // Its record says it arrived when its age was measured, so the judge
    // measures the same age, and does not refuse what was taken.
    let record = receiver.recorded("bn-linear", ENTRY).expect("recorded");
    assert_eq!(record.received_at_ms(), fired_ms + 60_000);
    let pass = receiver
        .inbox
        .judge(&receiver.venues())
        .await
        .expect("a pass");
    assert_eq!((pass.admitted, pass.rejected), (1, 0), "{pass:?}");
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
    // The venue answers: every alert that waited is judged, in one pass,
    // and the venue was asked for its list once for all of them.
    let (venues, asked) = receiver.venues_counted(&["bn-linear"]);
    let pass = receiver.inbox.judge(&venues).await.expect("a pass");
    assert_eq!((pass.admitted, pass.waiting), (alerts, 0), "{pass:?}");
    assert_eq!(asked.times(), 1);
}

async fn a_venue_is_asked_once_in_a_pass_however_often_the_pass_reads_the_store<B: Backend>(
    backend: &B,
) where
    B::Store: Opened,
{
    let receiver = Receiver::start(backend).await;
    // More of one profile's exits than the pass below reads before it asks
    // a venue, so it reads the store a second time for the rest.
    let alerts = JUDGE_BATCH + 6;
    let exit = receiver.fixture.payload("bn-linear-long-exit").bytes();
    let exit = String::from_utf8(exit).expect("a body that is text");
    for alert in 0..alerts {
        let named = exit.replace(
            "\"source\": \"trend\"",
            &format!("\"source\": \"alert-{alert}\""),
        );
        assert_ne!(named, exit);
        let (_, receipt) = receiver.delivered("bn-linear", named).await;
        assert_eq!(said(&receipt), ("received", None), "alert {alert}");
    }
    let store = receiver.store.within(Duration::from_secs(5));
    let within = move |left: Duration| store.within(left);
    let inbox = InboxService::open(within, Arc::new(SystemClock), Duration::from_secs(5))
        .expect("an inbox")
        .with_read_ahead(JUDGE_BATCH);
    let (venues, asked) = receiver.venues_counted(&["bn-linear"]);
    let pass = inbox.judge(&venues).await.expect("a pass");
    assert_eq!((pass.noop, pass.waiting), (alerts, 0), "{pass:?}");
    // The list the venue gave for the first of them answered the rest,
    // those of the second read among them.
    assert_eq!(asked.times(), 1);
}

async fn a_pass_reads_no_further_ahead_than_its_host_allows<B: Backend>(backend: &B)
where
    B::Store: Opened,
{
    let receiver = Receiver::start(backend).await;
    let alerts = 80;
    let exit = receiver.fixture.payload("bn-linear-long-exit").bytes();
    let exit = String::from_utf8(exit).expect("a body that is text");
    for alert in 0..alerts {
        let named = exit.replace(
            "\"source\": \"trend\"",
            &format!("\"source\": \"alert-{alert}\""),
        );
        let (_, receipt) = receiver.delivered("bn-linear", named).await;
        assert_eq!(said(&receipt), ("received", None), "alert {alert}");
    }
    // A read-ahead that is no multiple of a pass's first read, over a store
    // that notes how many signals each read asks for.
    let faults = Arc::clone(&receiver.faults);
    let store = Faulty::new(receiver.store.within(Duration::from_secs(5)), faults);
    let within = move |left: Duration| store.within(left);
    let inbox = InboxService::open(within, Arc::new(SystemClock), Duration::from_secs(5))
        .expect("an inbox")
        .with_read_ahead(70);
    receiver.faults.read_limits();
    let pass = inbox.judge(&receiver.venues()).await.expect("a pass");
    assert_eq!((pass.noop, pass.waiting), (alerts, 0), "{pass:?}");
    // The first read, then one as far as the read-ahead and no further,
    // and, once those are judged, one past them for the rest.
    assert_eq!(receiver.faults.read_limits(), [JUDGE_BATCH, 70, 140]);
}

async fn a_profile_that_takes_long_keeps_no_other_profile_from_its_turn<B: Backend>(backend: &B)
where
    B::Store: Opened,
{
    let receiver = Receiver::start(backend).await;
    let line = receiver.fixture.line("binance linear");
    let clock = SystemClock;
    let policies = PolicyService::new(&receiver.store, &clock);
    let ledger = ExecutionLedger::new(&receiver.store, &clock);
    // One profile more than a pass judges at once, each on an account of
    // its own. The first is slow: two of its exits wait, and its venue
    // takes nearly as long over its list as a venue is given.
    let account = line.identity.account_ref();
    let asked = Arc::new(Asked::default());
    let mut listed: Vec<(ProfileId, Arc<dyn InstrumentConnector>)> = Vec::new();
    let mut first = None;
    let mut last = None;
    for number in 0..=PROFILES_AT_ONCE {
        let id = ProfileId::new(format!("extra-{number}")).expect("a profile id");
        let issued = VenueAccountId::issued(format!("77{number:04}")).expect("an account id");
        let of_its_own = AccountRef::new(account.venue(), account.environment(), issued);
        policies
            .create_profile(
                id.clone(),
                of_its_own.expect("an account"),
                Category::Linear,
            )
            .expect("a profile");
        let identity = policies.policy(&id).expect("its policy").identity().clone();
        let pace = match number {
            0 => Pace::After(VENUE_WAIT - Duration::from_millis(500)),
            _ => Pace::After(Duration::ZERO),
        };
        let venue = Paced {
            venue: receiver.venue_of(line),
            pace,
            asked: Arc::clone(&asked),
        };
        listed.push((id.clone(), Arc::new(venue)));
        for alert in 0..if number == 0 { 2 } else { 1 } {
            let body = json!({
                "version": 1,
                "kind": "exit",
                "profile": id,
                "source": format!("alert-{alert}"),
                "ticker": "SOLUSDT.P",
                "side": "long",
                "bar_time": "2026-10-20T00:00:00Z",
                "fire_time": "2026-10-20T00:15:00Z",
            });
            let (signal, payload) = read_delivery(body.to_string().as_bytes()).expect("a signal");
            let recorded = ledger
                .receive(&identity, &signal, &payload)
                .expect("recorded");
            let known = (
                ExecutionScope::of_profile(&identity),
                recorded.record().id().clone(),
            );
            first.get_or_insert_with(|| known.clone());
            last = Some(known);
        }
    }
    let (slow, waited_for) = first.expect("the first profile's exit");
    let (scope, exit) = last.expect("the last profile's exit");
    let venues: Box<SignalVenues> = Box::new(move |identity| {
        let found = listed.iter().find(|(profile, _)| profile == identity.id());
        found.map(|(_, venue)| Arc::clone(venue))
    });
    let inbox = Arc::clone(&receiver.inbox);
    let began = Instant::now();
    let pass = tokio::spawn(async move { inbox.judge(venues.as_ref()).await });
    // The last profile's exit is judged while the first profile is still
    // waiting for its venue: the fifteen that ended beside it kept no
    // place of the sixteen.
    let mut state = SignalState::Received;
    for _ in 0..1_000 {
        let held = receiver.store.signal(&scope, &exit).expect("the inbox");
        state = held.expect("recorded").record.state();
        if state.is_judged() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(state, SignalState::Noop);
    let still = receiver.store.signal(&slow, &waited_for);
    let still = still.expect("the inbox").expect("recorded").record.state();
    assert_eq!(still, SignalState::Received);
    assert!(!pass.is_finished(), "after {:?}", began.elapsed());
    let came_to = tokio::time::timeout(VENUE_WAIT * 3, pass)
        .await
        .expect("a pass ends")
        .expect("it ends")
        .expect("a pass");
    // Every exit found nothing to close, and each venue was asked once,
    // the slow one for both of its profile's exits.
    assert_eq!(
        (came_to.noop, came_to.waiting),
        (PROFILES_AT_ONCE + 2, 0),
        "{came_to:?}"
    );
    assert_eq!(asked.times(), PROFILES_AT_ONCE + 1);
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
