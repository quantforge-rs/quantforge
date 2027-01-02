//! Deliveries through the route and the inbox service, on each backend:
//! the alert templates as TradingView renders them, every delivery case of
//! the shared fixture, one alert to two profiles, an alert at another
//! profile's address, and entries that arrive too late or too early.

use quantforge::ExecutionStore;
use quantforge::model::execution::SignalState;
use serde_json::Value;

use crate::receiver::{DELIVERED_MS, Opened, Receiver, said};
use crate::support::{Backend, on_each_backend};

/// The ID of the alert every line's long entry is: the fixture's payloads
/// share everything a signal names.
const ENTRY: &str = "trend:entry:long:SOLUSDT.P:2026-10-20T00:00:00Z";

on_each_backend!(
    every_alert_template_is_recorded_as_tradingview_renders_it_and_judged,
    every_delivery_case_is_answered_as_the_inbox_holds_it,
    one_alert_to_two_profiles_is_two_signals_each_in_its_own_account,
    an_alert_at_another_profiles_address_is_recorded_there_as_refused,
    an_entry_is_held_to_its_age_as_it_arrives_and_a_late_resend_is_still_a_duplicate,
);

/// A template of `docs/signal-payload.md`, made an alert's message as an
/// operator makes one, and rendered as TradingView renders it on a chart
/// of the profile's venue.
async fn every_alert_template_is_recorded_as_tradingview_renders_it_and_judged<B: Backend>(
    backend: &B,
) where
    B::Store: Opened,
{
    let receiver = Receiver::start(backend).await;
    let fixture = &receiver.fixture;
    assert_eq!(fixture.templates.len(), 6);
    let mut ids = Vec::new();
    for template in &fixture.templates {
        // The two constants an operator changes: the profile, and a name
        // for the alert.
        let mut message = template
            .template
            .replace("\"profile\": \"main\"", "\"profile\": \"bn-linear\"")
            .replace(
                "\"source\": \"trend\"",
                &format!("\"source\": \"{}\"", template.name),
            );
        for (placeholder, rendered) in &fixture.rendered_with {
            let rendered = match placeholder.as_str() {
                "{{exchange}}" => "BINANCE",
                _ => rendered.as_str(),
            };
            message = message.replace(placeholder, rendered);
        }
        assert!(!message.contains("{{"), "{}: {message}", template.name);
        let sent: Value = serde_json::from_str(&message).expect("a message that is JSON");
        let id = format!(
            "{}:{}:{}:SOLUSDT.P:2026-10-20T00:00:00Z",
            template.name,
            sent["kind"].as_str().expect("a kind"),
            sent["side"].as_str().expect("a side"),
        );
        let (status, receipt) = receiver.delivered("bn-linear", message).await;
        assert_eq!(status, 200, "{}: {receipt}", template.name);
        assert_eq!(receipt["signal_id"], id, "{}", template.name);
        assert_eq!(said(&receipt), ("received", None), "{}", template.name);
        ids.push(id);
    }
    // Judged right after, oldest first. Each entry is admitted with its
    // intent: which of them is sent is decided under its position's lease,
    // by whoever sends one. The exits close nothing that fired before them.
    let judged = receiver
        .inbox
        .judge(&receiver.venues())
        .await
        .expect("a pass");
    assert_eq!(judged.waiting, 0, "{judged:?}");
    assert_eq!((judged.admitted, judged.rejected, judged.noop), (4, 0, 2));
    for (id, template) in ids.iter().zip(&receiver.fixture.templates) {
        let record = receiver.recorded("bn-linear", id).expect("recorded");
        let intent = receiver.store.intent(record.scope(), record.id());
        let intent = intent.expect("the intents");
        if template.name.starts_with("entry") {
            assert_eq!(record.state(), SignalState::Admitted, "{id}");
            assert!(intent.is_some(), "{id}");
        } else {
            assert_eq!(record.state(), SignalState::Noop, "{id}");
            assert!(intent.is_none(), "{id}");
        }
    }
}

async fn every_delivery_case_is_answered_as_the_inbox_holds_it<B: Backend>(backend: &B)
where
    B::Store: Opened,
{
    let cases = Receiver::start(backend).await.fixture.deliveries;
    assert_eq!(cases.len(), 11);
    for case in &cases {
        // Each case begins on an inbox that holds nothing.
        let Some(backend) = backend.another() else {
            return;
        };
        let receiver = Receiver::start(&backend).await;
        let signal = |payload: &str| receiver.fixture.signal(payload).id;
        for (step, delivery) in case.steps.iter().enumerate() {
            // Each alert arrives two seconds after it fired.
            let fired_ms = receiver.fixture.signal(&delivery.payload).fire_time_ms;
            receiver.clock.set(fired_ms + 2_000);
            let (status, receipt) = receiver.payload(&delivery.profile, &delivery.payload).await;
            assert_eq!(status, 200, "{} step {step}: {receipt}", case.id);
            let expected = match delivery.outcome.as_str() {
                "new" => ("received", None),
                "duplicate" => ("duplicate", None),
                "conflict" => ("rejected", Some("conflict")),
                other => panic!("{}: an outcome {other}", case.id),
            };
            assert_eq!(said(&receipt), expected, "{} step {step}", case.id);
            assert_eq!(
                receipt["signal_id"],
                signal(&delivery.payload).as_str(),
                "{} step {step}",
                case.id
            );
        }
        // One record for each signal, whatever was delivered after it, and
        // a note of every delivery.
        for first in case.steps.iter().filter(|step| step.outcome == "new") {
            let id = signal(&first.payload);
            let record = receiver.recorded(&first.profile, id.as_str());
            let record = record.unwrap_or_else(|| panic!("{}: {id} is recorded", case.id));
            assert_eq!(record.state(), SignalState::Received, "{}", case.id);
            assert_eq!(
                record.payload_hash(),
                &receiver.fixture.signal(&first.payload).payload_hash
            );
            let same = |step: &&crate::cases::DeliveryStep| {
                step.profile == first.profile && signal(&step.payload) == id
            };
            assert_eq!(
                receiver.noted(&first.profile, id.as_str()),
                case.steps.iter().filter(same).count(),
                "{}",
                case.id
            );
        }
    }
}

async fn one_alert_to_two_profiles_is_two_signals_each_in_its_own_account<B: Backend>(backend: &B)
where
    B::Store: Opened,
{
    let receiver = Receiver::start(backend).await;
    for (profile, payload) in [
        ("bn-linear", "bn-linear-long-entry"),
        ("bn-inverse", "bn-inverse-long-entry"),
        ("by-linear", "by-linear-long-entry"),
    ] {
        let (status, receipt) = receiver.payload(profile, payload).await;
        assert_eq!(
            (status, said(&receipt)),
            (200, ("received", None)),
            "{profile}"
        );
    }
    // What was recorded before each answer: the venue, the account, the
    // environment and the product family of the profile the URL selected.
    let linear = receiver.recorded("bn-linear", ENTRY).expect("recorded");
    let other = receiver.recorded("by-linear", ENTRY).expect("recorded");
    assert_eq!(linear.id(), other.id());
    for (profile, record) in [("bn-linear", &linear), ("by-linear", &other)] {
        let identity = &receiver.fixture.line_of(profile).identity;
        assert_eq!(record.scope(), &receiver.scope(profile));
        assert_eq!(
            record.scope().account(),
            identity.account_ref().venue_account_id()
        );
        assert_eq!(record.profile(), identity.id());
    }
    assert_ne!(linear.scope(), other.scope());
    // An inverse alert is another ticker's, so another signal's.
    let inverse = receiver.fixture.signal("bn-inverse-long-entry").id;
    assert!(receiver.recorded("bn-inverse", inverse.as_str()).is_some());
    assert!(receiver.recorded("bn-linear", inverse.as_str()).is_none());

    let judged = receiver
        .inbox
        .judge(&receiver.venues())
        .await
        .expect("a pass");
    assert_eq!((judged.admitted, judged.waiting), (3, 0), "{judged:?}");
    // Each intent is for its own profile's account and instrument, and
    // every event tells of its own profile's signal.
    for profile in ["bn-linear", "by-linear"] {
        let scope = receiver.scope(profile);
        let intent = receiver
            .store
            .intent(&scope, linear.id())
            .expect("the intents");
        let intent = intent.expect("an intent").record;
        let identity = &receiver.fixture.line_of(profile).identity;
        assert_eq!(intent.profile(), identity.id());
        assert_eq!(intent.key().account(), identity.account_ref());
        assert_eq!(
            intent.key().instrument().venue(),
            identity.account_ref().venue()
        );
    }
    let events = receiver.store.pending_events(100).expect("the outbox");
    assert_eq!(events.len(), 3);
    for event in events {
        let event = event.record;
        let profile = event.scope().profile().expect("a profile's event").as_str();
        assert_eq!(event.scope(), &receiver.scope(profile));
        let signal = event.signal().expect("a signal's event");
        assert!(receiver.recorded(profile, signal.as_str()).is_some());
    }
}

async fn an_alert_at_another_profiles_address_is_recorded_there_as_refused<B: Backend>(backend: &B)
where
    B::Store: Opened,
{
    let receiver = Receiver::start(backend).await;
    // The alert names by-linear, and its URL is bn-linear's.
    let (status, receipt) = receiver.payload("bn-linear", "by-linear-long-entry").await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(said(&receipt), ("rejected", Some("ambiguous_selection")));
    let message = receipt["message"].as_str().expect("a message");
    assert!(
        message.starts_with(
            "the alert names profile by-linear, and its URL selects profile bn-linear"
        ),
        "{message}"
    );
    // Recorded for the profile the URL selected, and nowhere else.
    let record = receiver.recorded("bn-linear", ENTRY).expect("recorded");
    assert_eq!(record.state(), SignalState::Rejected);
    assert_eq!(record.scope(), &receiver.scope("bn-linear"));
    assert!(receiver.recorded("by-linear", ENTRY).is_none());
    // It stays refused: the same alert again is the same delivery again,
    // and the alert that is bn-linear's own under that ID is a conflict.
    let (_, again) = receiver.payload("bn-linear", "by-linear-long-entry").await;
    assert_eq!(said(&again), ("duplicate", None));
    let (_, own) = receiver
        .payload("bn-linear", "by-linear-long-entry-as-bn")
        .await;
    assert_eq!(said(&own), ("rejected", Some("conflict")));
    let judged = receiver
        .inbox
        .judge(&receiver.venues())
        .await
        .expect("a pass");
    assert_eq!(judged.read(), 0, "{judged:?}");
    assert!(
        receiver
            .store
            .unsettled_intents()
            .expect("the intents")
            .is_empty()
    );
    let counts = receiver.webhooks.counts();
    assert_eq!(
        (counts.rejected, counts.duplicate, counts.conflict),
        (1, 1, 1)
    );
}

async fn an_entry_is_held_to_its_age_as_it_arrives_and_a_late_resend_is_still_a_duplicate<
    B: Backend,
>(
    backend: &B,
) where
    B::Store: Opened,
{
    let receiver = Receiver::start(backend).await;
    let short = receiver.fixture.signal("bn-linear-short-entry").id;
    // In time: recorded, and judged later.
    let (_, receipt) = receiver.payload("bn-linear", "bn-linear-short-entry").await;
    assert_eq!(said(&receipt), ("received", None));
    // 75 seconds after the alerts fired.
    receiver.clock.set(DELIVERED_MS + 73_000);
    // The same delivery again is the first one again, whatever the time.
    let (_, again) = receiver.payload("bn-linear", "bn-linear-short-entry").await;
    assert_eq!(said(&again), ("duplicate", None));
    let held = receiver
        .recorded("bn-linear", short.as_str())
        .expect("recorded");
    assert_eq!(held.state(), SignalState::Received);
    // An entry that first arrives now is too old, and recorded as that.
    let (status, stale) = receiver.payload("bn-linear", "bn-linear-long-entry").await;
    assert_eq!(status, 200);
    assert_eq!(said(&stale), ("rejected", Some("stale")));
    assert_eq!(
        stale["message"],
        "the alert fired 75 s ago, and profile bn-linear takes entries up to 60 s old"
    );
    let record = receiver.recorded("bn-linear", ENTRY).expect("recorded");
    assert_eq!(record.state(), SignalState::Rejected);
    // An exit never expires.
    let (_, exit) = receiver.payload("bn-linear", "bn-linear-long-exit").await;
    assert_eq!(said(&exit), ("received", None));
    // The entry that arrived in time is judged by when it arrived.
    let judged = receiver
        .inbox
        .judge(&receiver.venues())
        .await
        .expect("a pass");
    assert_eq!(
        (judged.admitted, judged.rejected, judged.noop),
        (1, 0, 1),
        "{judged:?}"
    );
    let held = receiver
        .recorded("bn-linear", short.as_str())
        .expect("recorded");
    assert_eq!(held.state(), SignalState::Admitted);
    // An alert from more than five seconds ahead is refused too.
    receiver.clock.set(DELIVERED_MS - 12_000);
    let (_, early) = receiver.payload("by-linear", "by-linear-long-entry").await;
    assert_eq!(said(&early).0, "rejected", "{early}");
}
