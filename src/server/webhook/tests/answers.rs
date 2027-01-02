//! What the inbox's answers are answered with: each record's receipt, a
//! delivery that could not be recorded, one whose record is not known by
//! its deadline, and more deliveries at once than the store takes.

use reqwest::header::RETRY_AFTER;
use serde_json::{Value, json};

use super::*;

#[tokio::test]
async fn each_answer_of_the_inbox_has_its_receipt() {
    let refused = SignalRefusal {
        refusal: SignalRefusalName::Stale,
        message: "the alert fired 75 s ago, and profile main takes entries up to 60 s old"
            .to_string(),
    };
    let stale = refused.clone();
    let cases: [(Arc<Scripted>, Value); 5] = [
        (
            Scripted::answering(|signal, payload| {
                Ok(recorded(signal, payload, Delivery::Duplicate))
            }),
            json!({"version": 1, "signal_id": ENTRY_ID, "state": "duplicate"}),
        ),
        (
            Scripted::answering(|signal, payload| {
                Ok(recorded(signal, payload, Delivery::Conflict))
            }),
            json!({
                "version": 1,
                "signal_id": ENTRY_ID,
                "state": "rejected",
                "refusal": "conflict",
                "message": "another payload is recorded under this signal's ID, and stands; an \
                            alert fires once a bar",
            }),
        ),
        (
            Scripted::answering(move |signal, payload| {
                let mut delivered = recorded(signal, payload, Delivery::New);
                let judged = delivered.record.rejected(stale.clone(), FIRED_MS + 75_000);
                delivered.record = judged.expect("a rejection");
                Ok(delivered)
            }),
            json!({
                "version": 1,
                "signal_id": ENTRY_ID,
                "state": "rejected",
                "refusal": "stale",
                "message": refused.message,
            }),
        ),
        (
            Scripted::answering(|signal, payload| {
                let mut delivered = recorded(signal, payload, Delivery::New);
                let judged = delivered.record.admitted(FIRED_MS + 3_000);
                delivered.record = judged.expect("an admission");
                Ok(delivered)
            }),
            json!({"version": 1, "signal_id": ENTRY_ID, "state": "admitted"}),
        ),
        (
            Scripted::answering(|signal, payload| {
                let mut delivered = recorded(signal, payload, Delivery::New);
                let judged = delivered.record.noop("nothing to close", FIRED_MS + 3_000);
                delivered.record = judged.expect("a no-op");
                Ok(delivered)
            }),
            json!({
                "version": 1,
                "signal_id": ENTRY_ID,
                "state": "noop",
                "message": "nothing to close",
            }),
        ),
    ];
    for (inbox, receipt) in cases {
        let (address, _) = start(inbox, WebhookLimits::default()).await;
        let (status, body) = answered(delivery(address, TOKEN, &entry())).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body, receipt);
    }
}

#[tokio::test]
async fn a_delivery_the_inbox_could_not_record_is_answered_503_to_be_sent_again() {
    let failing = Scripted::answering(|_, _| {
        Err(InboxError::NotRecorded {
            reason: "storage unavailable: postgres://store.internal refused".to_string(),
        })
    });
    let (address, webhooks) = start(failing, WebhookLimits::default()).await;
    let response = delivery(address, TOKEN, &entry())
        .send()
        .await
        .expect("an answer");
    // 503, which TradingView sends again; never 504, which it does not.
    assert_eq!(response.status(), 503);
    assert_eq!(response.headers()[RETRY_AFTER.as_str()], "1");
    let body: Value = response.json().await.expect("a JSON body");
    assert_eq!(
        refusal(&body),
        (
            "unavailable",
            "the delivery could not be recorded in time; deliver it again"
        )
    );
    // The store's own words stay in the log.
    assert!(!body.to_string().contains("store.internal"), "{body}");
    assert_eq!(webhooks.counts().not_recorded, 1);

    let unknown = Scripted::answering(|_, _| Err(InboxError::UnknownProfile(profile())));
    let (address, _) = start(unknown, WebhookLimits::default()).await;
    let (status, body) = answered(delivery(address, TOKEN, &entry())).await;
    assert_eq!(status, 500);
    assert_eq!(refusal(&body).0, "internal");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delivery_whose_record_is_not_known_by_its_deadline_is_not_acknowledged() {
    let limits = WebhookLimits {
        budget: Duration::from_millis(200),
        ..WebhookLimits::default()
    };
    let inbox = Scripted::slow(Duration::from_millis(1_500));
    let (address, webhooks) = start(Arc::clone(&inbox), limits).await;
    let asked = Instant::now();
    let (status, body) = answered(delivery(address, TOKEN, &entry())).await;
    let took = asked.elapsed();
    assert_eq!(status, 503, "{body}");
    assert!(
        took < Duration::from_millis(1_200),
        "answered after {took:?}"
    );
    assert_eq!(inbox.asked(), 1);
    assert_eq!(webhooks.counts().not_recorded, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deliveries_past_the_ones_recorded_at_once_wait_their_turn_and_no_longer_than_their_deadline()
 {
    let limits = WebhookLimits {
        budget: Duration::from_millis(1_000),
        concurrency: 1,
        ..WebhookLimits::default()
    };
    // The first takes its turn for most of the deadline; the rest find none.
    let inbox = Scripted::slow(Duration::from_millis(700));
    let (address, webhooks) = start(Arc::clone(&inbox), limits).await;
    let asked = Instant::now();
    let sent = (0..4).map(|_| tokio::spawn(answered(delivery(address, TOKEN, &entry()))));
    let mut statuses = Vec::new();
    for answer in sent.collect::<Vec<_>>() {
        statuses.push(answer.await.expect("an answer").0);
    }
    let took = asked.elapsed();
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 503, 503, 503]);
    assert!(
        took < Duration::from_millis(2_500),
        "answered after {took:?}"
    );
    let counts = webhooks.counts();
    assert_eq!((counts.recorded, counts.not_recorded), (1, 3));
}

#[tokio::test]
async fn a_body_still_on_its_way_at_the_deadline_is_answered_503_and_not_as_the_deliverys_fault() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let limits = WebhookLimits {
        budget: Duration::from_millis(200),
        ..WebhookLimits::default()
    };
    let inbox = Scripted::recording();
    let (address, webhooks) = start(Arc::clone(&inbox), limits).await;
    // The head of a delivery, and half of the body it says it brings.
    let mut sender = tokio::net::TcpStream::connect(address)
        .await
        .expect("a connection");
    let head = format!(
        "POST {HOOKS_PATH}{TOKEN} HTTP/1.1\r\nhost: localhost\r\n{}: {SUBJECT}\r\ncontent-type: \
         application/json\r\ncontent-length: 400\r\n\r\n{{\"version\": 1, ",
        EdgeRule::SUBJECT_HEADER
    );
    sender.write_all(head.as_bytes()).await.expect("sent");
    let mut answer = vec![0; 256];
    let read = tokio::time::timeout(Duration::from_secs(5), sender.read(&mut answer))
        .await
        .expect("an answer within five seconds")
        .expect("an answer");
    let answer = String::from_utf8_lossy(&answer[..read]);
    assert!(answer.starts_with("HTTP/1.1 503 "), "{answer}");
    assert_eq!(inbox.asked(), 0);
    let counts = webhooks.counts();
    assert_eq!((counts.not_recorded, counts.invalid), (1, 0));
}

#[tokio::test]
async fn limits_no_listener_can_keep_are_held_to_ones_it_can() {
    // A budget past the end of time, more turns than there are, and a rate
    // of none: a delivery is recorded all the same.
    let limits = WebhookLimits {
        budget: Duration::MAX,
        concurrency: usize::MAX,
        max_deliveries_per_min: 0,
    };
    let (address, _) = start(Scripted::recording(), limits).await;
    assert_eq!(answered(delivery(address, TOKEN, &entry())).await.0, 200);
    // At least one delivery a minute, and no more than it says.
    assert_eq!(answered(delivery(address, TOKEN, &entry())).await.0, 429);
    let none_at_once = WebhookLimits {
        concurrency: 0,
        ..WebhookLimits::default()
    };
    let (address, _) = start(Scripted::recording(), none_at_once).await;
    assert_eq!(answered(delivery(address, TOKEN, &entry())).await.0, 200);
}
