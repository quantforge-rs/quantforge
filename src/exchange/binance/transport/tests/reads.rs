//! Monitoring reads: each is sent once for everyone who asks for the same
//! at once, and no other lane is answered with what a monitor was told.

use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::timeout;

use super::futures::{Lines, credentials};
use super::*;

const BALANCE: &str = "fapi/v3/balance";

fn monitor() -> Request<'static> {
    read(BALANCE).on(Lane::Monitoring)
}

/// A server that answers each balance read with `status`, `code` and the
/// number of the read, once `release` gives it a permit; and a transport to
/// it, which signs, and the clock it is timed by.
async fn counting(
    status: u16,
    code: i64,
    release: Arc<Semaphore>,
) -> (Transport, Arc<Mutex<u32>>, Arc<Paused>) {
    let taken = Arc::new(Mutex::new(0_u32));
    let count = taken.clone();
    let router = Router::new().fallback(move |request: Incoming| {
        let (release, taken) = (release.clone(), count.clone());
        async move {
            if request.uri().path().ends_with("/time") {
                return respond(Answer::json(json!({ "serverTime": SERVER_MS })));
            }
            release.acquire().await.expect("a permit").forget();
            let number = {
                let mut taken = taken.lock().expect("the count");
                *taken += 1;
                *taken
            };
            respond(Answer {
                status,
                ..Answer::json(json!({ "code": code, "msg": "failed", "read": number }))
            })
        }
    });
    let paused = Paused::at(LOCAL_MS);
    let mut transport = Transport::new(
        &crate::exchange::binance::futures::tests::LINEAR.product,
        listen(router).await,
    );
    transport.set_credentials(credentials(API_KEY));
    transport.set_pause(paused.clone());
    (transport, taken, paused)
}

/// Spawns `monitors` reads of the same, and returns once each of them has
/// the one answer to come.
async fn ask_at_once(
    transport: &Transport,
    monitors: usize,
) -> JoinSet<Result<Value, ExchangeError>> {
    let mut asked = JoinSet::new();
    for _ in 0..monitors {
        let transport = transport.clone();
        asked.spawn(async move { transport.send(monitor()).await });
    }
    timeout(Duration::from_secs(10), async {
        while transport.quota.reads.askers() != [monitors] {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("every monitor waiting for one read");
    asked
}

#[tokio::test]
async fn monitors_that_ask_the_same_at_once_are_answered_by_one_read() {
    let release = Arc::new(Semaphore::new(0));
    let (transport, taken, _) = counting(200, 0, release.clone()).await;
    let mut asked = ask_at_once(&transport, 4).await;
    release.add_permits(4);
    while let Some(answered) = asked.join_next().await {
        let answer = answered.expect("its task").expect("an answer");
        assert_eq!(answer["read"], 1);
    }
    assert_eq!(*taken.lock().expect("the count"), 1);
}

// Each send of the read fails, and the last failure is everyone's who
// waited for it. Whoever asks after that asks Binance again. A refusal is
// sent once, so its whole exchange takes no time by the paused clock.
#[tokio::test]
async fn a_failure_is_shared_with_who_waited_for_it_and_with_nobody_later() {
    for (status, code, kind, sends) in [
        (500, -1000, ExchangeErrorKind::OutcomeUnknown, 3),
        (400, -1121, ExchangeErrorKind::UnknownSymbol, 1),
    ] {
        let release = Arc::new(Semaphore::new(0));
        let (transport, taken, _) = counting(status, code, release.clone()).await;
        let mut asked = ask_at_once(&transport, 3).await;
        release.add_permits(12);
        let mut messages = Vec::new();
        while let Some(answered) = asked.join_next().await {
            let error = answered.expect("its task").expect_err("a failure");
            assert_eq!(error.kind(), kind);
            messages.push(error.to_string());
        }
        messages.dedup();
        let failed = format!("api error: code=Some({code}) message=failed");
        assert_eq!(messages, [failed]);
        assert_eq!(*taken.lock().expect("the count"), sends, "one read");

        transport.send(monitor()).await.expect_err("another");
        assert_eq!(*taken.lock().expect("the count"), 2 * sends);
    }
}

#[tokio::test]
async fn a_monitoring_read_is_answered_for_a_second_and_every_other_lane_asks_binance() {
    let release = Arc::new(Semaphore::new(100));
    let (transport, _, paused) = counting(200, 0, release).await;
    let read_number = async |request| {
        let answer = transport.send(request).await.expect("an answer");
        answer["read"].as_u64().expect("a number")
    };
    assert_eq!(read_number(monitor()).await, 1);
    assert_eq!(read_number(monitor()).await, 1);
    assert_eq!(read_number(read(BALANCE)).await, 2);
    assert_eq!(read_number(read(BALANCE).on(Lane::Protective)).await, 3);
    paused.sleep(1_000).await;
    assert_eq!(read_number(monitor()).await, 1);
    paused.sleep(1).await;
    assert_eq!(read_number(monitor()).await, 4);
    // One that asks alone is sent each time, and leaves no answer behind
    // for the next monitor: that one is still answered with the fourth.
    assert_eq!(read_number(monitor().alone()).await, 5);
    assert_eq!(read_number(monitor().alone()).await, 6);
    assert_eq!(read_number(monitor()).await, 4);
}

// What differs in any part is another read: under a key beside another
// secret, Binance refuses what it answers its owner. The slots of answers
// that are no longer fresh are forgotten as the next one is asked for.
#[tokio::test]
async fn reads_that_differ_in_line_parameters_or_credentials_are_each_sent() {
    let mut lines = Lines::unconfirmed(vec![
        ("GET", "/fapi/v3/balance", ok()),
        ("GET", "/fapi/v3/balance", ok()),
        ("GET", "/fapi/v3/balance", ok()),
        ("GET", "/fapi/v3/balance", ok()),
        ("GET", "/fapi/v3/balance", ok()),
        ("GET", "/fapi/v3/balance", ok()),
        ("GET", "/fapi/v3/balance", ok()),
    ])
    .await;
    let with = |symbol: &str| {
        let params = vec![("symbol", symbol.to_string())];
        Request::signed(Effect::Read, BALANCE, params).on(Lane::Monitoring)
    };
    let mut another_secret = lines.linear.clone();
    another_secret.set_credentials(ApiCredentials {
        secret: "another-secret".to_string(),
        ..credentials(API_KEY)
    });
    for _ in 0..2 {
        lines.linear.send(monitor()).await.expect("a read");
        another_secret.send(monitor()).await.expect("its own read");
        lines.inverse.send(monitor()).await.expect("the other line");
        for symbol in ["BTCUSDT", "ETHUSDT"] {
            lines.linear.send(with(symbol)).await.expect("a symbol");
        }
        let unsigned = Request::public(BALANCE, Vec::new()).on(Lane::Monitoring);
        lines.linear.send(unsigned).await.expect("an unsigned read");
    }
    let reads = |server: &Server| {
        let sent = paths(server);
        sent.iter().filter(|path| !path.ends_with("/time")).count()
    };
    assert_eq!(reads(&lines.server), 6);
    assert_eq!(lines.linear.quota.reads.askers().len(), 6);

    lines.linear.set_credentials(credentials("other-key"));
    lines.paused.sleep(1_001).await;
    lines.linear.send(monitor()).await.expect("another key's");
    assert_eq!(reads(&lines.server), 7);
    assert_eq!(lines.linear.quota.reads.askers().len(), 1);
}
