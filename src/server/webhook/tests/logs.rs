//! What the route logs of a delivery, and what it never does.

use std::io;
use std::sync::{Mutex, PoisonError};

use serde_json::json;
use tracing_subscriber::EnvFilter;

use super::*;

/// Where a test's subscriber writes.
#[derive(Clone, Default)]
struct Written(Arc<Mutex<Vec<u8>>>);

impl io::Write for Written {
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        let mut written = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        written.extend_from_slice(line);
        Ok(line.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn no_line_logged_of_a_delivery_holds_its_address_its_token_or_its_body() {
    let written = Written::default();
    let writer = written.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new("trace"))
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    let wrong = "no-profile-has-this-token-abcdefghijklmnop";
    // While one subscriber exists, tracing asks the thread that meets a line
    // first who reads it, and keeps the answer: another test's thread, which
    // has none, would silence the line for this one. With a second
    // subscriber it asks every one, and the lines met so far are asked again.
    let subscriber = tracing::Dispatch::new(subscriber);
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    tracing::dispatcher::with_default(&subscriber, || {
        tracing::callsite::rebuild_interest_cache();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        runtime.block_on(async {
            let (address, _) = start(Scripted::recording(), WebhookLimits::default()).await;
            assert_eq!(answered(delivery(address, TOKEN, &entry())).await.0, 200);
            assert_eq!(answered(delivery(address, wrong, &entry())).await.0, 404);
            let mut invalid = entry();
            invalid["password"] = json!("a-members-value-in-the-body");
            assert_eq!(answered(delivery(address, TOKEN, &invalid)).await.0, 400);
            let unverified = client()
                .post(format!("http://{address}/hooks/{TOKEN}"))
                .json(&entry());
            assert_eq!(answered(unverified).await.0, 403);
        });
    });
    let written = written.0.lock().unwrap_or_else(PoisonError::into_inner);
    let text = String::from_utf8_lossy(&written);
    // The lines are there, and name the profile and the signal.
    assert!(text.contains("a delivery was recorded"), "{text}");
    assert!(text.contains("profile=main"), "{text}");
    assert!(text.contains(&format!("signal_id={ENTRY_ID}")), "{text}");
    assert!(
        text.contains("a delivery to the address of no profile was refused"),
        "{text}"
    );
    assert!(text.contains("a delivery's body is not a signal"), "{text}");
    assert!(
        text.contains("a delivery its edge did not verify was refused"),
        "{text}"
    );
    // A failure names which of them was logged, and prints none of them.
    let kept_out = [
        ("the profile's address", TOKEN),
        ("the address of no profile", wrong),
        ("a delivery's path", "/hooks/"),
        ("a value of the body", "a-members-value-in-the-body"),
        ("a member of the body", "password"),
        ("a price of the body", "234.23"),
        ("the certificate's subject", SUBJECT),
    ];
    for (what, text_of_it) in kept_out {
        assert!(!text.contains(text_of_it), "{what} is logged");
    }
}
