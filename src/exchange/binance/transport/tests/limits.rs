//! What the transport waits for and what it refuses: a 429's pause, a
//! 418's ban, and the minute's request weight.

use std::pin::pin;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;
use tokio::time::timeout;

use super::super::budget::Gate;
use super::*;

// What an order was decided on may not outlast a pause: it goes once.
#[tokio::test]
async fn an_order_answered_429_fails_unsent_again_and_the_next_order_waits_out_its_pause() {
    let (transport, server, paused) = start(vec![
        (
            "POST",
            "/api/v3/order",
            Answer::error(429, -1015, "Too many new orders.").with("retry-after", "7"),
        ),
        ("POST", "/api/v3/order", ok()),
    ])
    .await;
    let error = transport.send(order()).await.expect_err("refused");
    assert_eq!(error.kind(), ExchangeErrorKind::RateLimited);
    assert!(error.to_string().contains("Too many new orders"), "{error}");
    assert!(paused.slept().is_empty());
    transport.send(order()).await.expect("the next order");
    assert_eq!(paused.slept(), [7_000]);
    assert_eq!(
        paths(&server),
        [
            "GET /api/v3/time",
            "POST /api/v3/order",
            "POST /api/v3/order"
        ]
    );
}

#[tokio::test]
async fn a_429_pause_past_a_minute_fails_and_holds_back_every_request_unsent() {
    let (transport, server, paused) = start(vec![(
        "GET",
        "/api/v3/klines",
        Answer::error(429, -1003, "Too much request weight used.").with("retry-after", "90"),
    )])
    .await;
    let error = transport.send(klines()).await.expect_err("held back");
    assert_eq!(error.kind(), ExchangeErrorKind::RateLimited);

    let error = transport.send(order()).await.expect_err("held back");
    assert_eq!(error.kind(), ExchangeErrorKind::RateLimited);
    assert!(
        error
            .to_string()
            .contains("no requests until 2027-01-15T07:51:50Z"),
        "{error}"
    );
    assert_eq!(paths(&server), ["GET /api/v3/klines"]);
    assert!(paused.slept().is_empty());
}

// Spot's 429s name their pause. One that does not says nothing of when to
// ask again: on Spot the request fails, and holds no other back.
#[tokio::test]
async fn a_429_that_names_no_pause_fails_its_request_and_holds_back_no_other_on_spot() {
    for code in [-1003, -1015] {
        let limited = || Answer::error(429, code, "Too many.");
        let (transport, server, paused) = start(vec![
            ("GET", "/api/v3/klines", limited()),
            ("POST", "/api/v3/order", limited()),
            ("GET", "/api/v3/klines", ok()),
            ("POST", "/api/v3/order", ok()),
        ])
        .await;
        transport.send(klines()).await.expect_err("limited");
        transport.send(order()).await.expect_err("limited");
        transport.send(klines()).await.expect("the next read");
        transport.send(order()).await.expect("the next order");
        assert!(paused.slept().is_empty(), "{code}");
        assert_eq!(paths(&server).len(), 5, "{code}");
    }
}

#[tokio::test]
async fn a_418_bans_every_request_until_the_end_it_names_and_nothing_goes_again() {
    let banned = "Way too much request weight used; IP banned until 1800000200000. \
                  Please use WebSocket Streams for live updates to avoid bans.";
    let (transport, server, paused) = start(vec![
        ("GET", "/api/v3/klines", Answer::error(418, -1003, banned)),
        ("GET", "/api/v3/klines", Answer::json(json!([]))),
    ])
    .await;
    let error = transport.send(klines()).await.expect_err("banned");
    assert_eq!(error.kind(), ExchangeErrorKind::RateLimited);
    let message = error.to_string();
    assert!(
        message.contains("binance has banned this ip until 2027-01-15T08:03:20Z"),
        "{message}"
    );
    assert!(message.contains(banned), "{message}");

    let error = transport.send(order()).await.expect_err("still banned");
    assert!(
        error.to_string().contains("until 2027-01-15T08:03:20Z"),
        "{error}"
    );
    assert_eq!(paths(&server), ["GET /api/v3/klines"]);

    paused.sleep(780_000).await;
    transport.send(klines()).await.expect("the ban is over");
    assert_eq!(paths(&server).len(), 2);
}

#[tokio::test]
async fn reads_wait_for_the_next_minute_at_90_percent_of_the_weight_and_orders_never_do() {
    let (transport, server, paused) = start(vec![
        (
            "GET",
            "/api/v3/account",
            ok().with("x-mbx-used-weight-1m", "5400"),
        ),
        ("POST", "/api/v3/order", ok()),
        ("GET", "/api/v3/klines", Answer::json(json!([]))),
    ])
    .await;
    transport
        .send(read("api/v3/account"))
        .await
        .expect("account");
    transport.send(order()).await.expect("the order");
    assert!(paused.slept().is_empty(), "an order waited for the weight");

    transport.send(klines()).await.expect("klines");
    assert_eq!(paused.slept(), [40_500]);
    assert_eq!(
        paths(&server),
        [
            "GET /api/v3/time",
            "GET /api/v3/account",
            "POST /api/v3/order",
            "GET /api/v3/klines"
        ]
    );
}

// The fixture `errors.rate_limit_backoff` caught this: a pause that a
// public read was answered with, before the clock was read, came back
// once the clock was read ten minutes behind, as a pause that far away.
#[tokio::test]
async fn a_pause_is_kept_by_the_steady_clock_so_a_later_clock_reading_cannot_bring_it_back() {
    let (transport, server, paused) = start(vec![
        (
            "GET",
            "/api/v3/klines",
            Answer::error(429, -1003, "Too much request weight used.").with("retry-after", "1"),
        ),
        ("GET", "/api/v3/klines", Answer::json(json!([]))),
        (
            "GET",
            "/api/v3/time",
            Answer::json(json!({ "serverTime": LOCAL_MS - 600_000 })),
        ),
        ("GET", "/api/v3/account", ok()),
        ("GET", "/api/v3/klines", Answer::json(json!([]))),
    ])
    .await;
    transport.send(klines()).await.expect("klines once paused");
    transport
        .send(read("api/v3/account"))
        .await
        .expect("account");
    transport.send(klines()).await.expect("klines once more");
    assert_eq!(paused.slept(), [1_000]);
    assert_eq!(
        paths(&server),
        [
            "GET /api/v3/klines",
            "GET /api/v3/klines",
            "GET /api/v3/time",
            "GET /api/v3/account",
            "GET /api/v3/klines"
        ]
    );
}

// The machine's clock is set ten minutes ahead during a two-minute ban,
// then as far behind: the ban ends once two minutes have passed by the
// steady clock, neither sooner nor later.
#[tokio::test]
async fn setting_the_local_clock_neither_ends_nor_stretches_a_ban() {
    let (transport, server, paused) = start(vec![
        (
            "GET",
            "/api/v3/klines",
            Answer::error(418, -1003, "IP banned.").with("retry-after", "120"),
        ),
        ("GET", "/api/v3/klines", Answer::json(json!([]))),
    ])
    .await;
    transport.send(klines()).await.expect_err("banned");
    paused.set_now(LOCAL_MS + 600_000);
    transport.send(klines()).await.expect_err("still banned");
    paused.set_now(LOCAL_MS - 600_000);
    paused.sleep(120_000).await;
    transport.send(klines()).await.expect("the ban is over");
    assert_eq!(paths(&server), ["GET /api/v3/klines", "GET /api/v3/klines"]);
}

// One account placed too many orders: its new orders are held back on
// every clone of the client that signs with its API key, given anew or
// again, and those of another account are not.
#[tokio::test]
async fn a_pause_of_new_orders_holds_back_every_order_signed_with_the_accounts_key_alone() {
    let (transport, server, _) = start(vec![
        (
            "POST",
            "/api/v3/order",
            Answer::error(429, -1015, "Too many new orders.").with("retry-after", "90"),
        ),
        ("POST", "/api/v3/order", ok()),
    ])
    .await;
    let error = transport.send(order()).await.expect_err("held back");
    assert_eq!(error.kind(), ExchangeErrorKind::RateLimited);
    let signing_with = |api_key: &str, secret: &str| {
        let mut clone = transport.clone();
        clone.set_credentials(ApiCredentials {
            api_key: api_key.to_string(),
            secret: secret.to_string(),
        });
        clone
    };
    for held in [transport.clone(), signing_with(API_KEY, SECRET)] {
        let error = held.send(order()).await.expect_err("still held back");
        assert!(
            error.to_string().contains("more than a minute away"),
            "{error}"
        );
    }
    signing_with("other-key", "other-secret")
        .send(order())
        .await
        .expect("the other account's order");
    assert_eq!(
        paths(&server),
        [
            "GET /api/v3/time",
            "POST /api/v3/order",
            "POST /api/v3/order"
        ]
    );
}

// Another request on the same client met a ban while an order waited for
// the first reading of the clock: the order waits its turn again before it
// is signed, so the ban refuses it unsent.
#[tokio::test]
async fn an_order_that_waited_for_the_first_clock_read_is_held_to_a_ban_met_meanwhile() {
    let asked = Arc::new(Notify::new());
    let answer_clock = Arc::new(Notify::new());
    let orders = Arc::new(Mutex::new(0_u32));
    let (asked_by, answer_by, orders_by) = (asked.clone(), answer_clock.clone(), orders.clone());
    let router = Router::new().fallback(move |request: Incoming| {
        let (asked, answer_clock, orders) =
            (asked_by.clone(), answer_by.clone(), orders_by.clone());
        async move {
            match request.uri().path() {
                "/api/v3/time" => {
                    asked.notify_one();
                    answer_clock.notified().await;
                    respond(Answer::json(json!({ "serverTime": SERVER_MS })))
                }
                "/api/v3/klines" => {
                    respond(Answer::error(418, -1003, "IP banned.").with("retry-after", "120"))
                }
                _ => {
                    *orders.lock().expect("the orders") += 1;
                    respond(ok())
                }
            }
        }
    });
    let mut transport = Transport::new(&SPOT, listen(router).await);
    transport.set_credentials(ApiCredentials {
        api_key: API_KEY.to_string(),
        secret: SECRET.to_string(),
    });
    transport.set_pause(Paused::at(LOCAL_MS));

    let waiting = tokio::spawn({
        let transport = transport.clone();
        async move { transport.send(order()).await }
    });
    timeout(Duration::from_secs(10), asked.notified())
        .await
        .expect("the clock read");
    let error = transport.send(klines()).await.expect_err("banned");
    assert_eq!(error.kind(), ExchangeErrorKind::RateLimited);
    answer_clock.notify_one();
    let error = timeout(Duration::from_secs(10), waiting)
        .await
        .expect("the order's end")
        .expect("the order's task")
        .expect_err("refused");
    assert!(error.to_string().contains("banned this ip"), "{error}");
    assert_eq!(*orders.lock().expect("the orders"), 0);
}

// A 418 whose `Retry-After` dates its ban, and whose body has yet to come:
// the ban refuses every other request already, unsent. The body then takes
// 100 of the ban's 120 seconds, and the ban still ends 120 seconds after
// the headers came.
#[tokio::test]
async fn a_418_bans_from_its_headers_until_its_retry_after_has_passed_however_slow_its_body() {
    let release = Arc::new(Notify::new());
    let (url, taken) = teapot(true, Some(release.clone())).await;
    let paused = Paused::at(LOCAL_MS);
    let mut transport = Transport::new(&SPOT, url);
    transport.set_pause(paused.clone());

    let first = tokio::spawn({
        let transport = transport.clone();
        async move { transport.send(klines()).await }
    });
    timeout(Duration::from_secs(10), async {
        while transport.wait_turn(clock_turn(&transport)).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("a ban before the body");
    let error = transport.send(klines()).await.expect_err("banned");
    assert!(error.to_string().contains("banned this ip"), "{error}");
    assert_eq!(*taken.lock().expect("the count"), 1);

    paused.sleep(100_000).await;
    release.notify_one();
    let error = timeout(Duration::from_secs(10), first)
        .await
        .expect("the first request's end")
        .expect("its task")
        .expect_err("banned");
    assert_eq!(error.kind(), ExchangeErrorKind::RateLimited);
    paused.sleep(19_999).await;
    let banned = transport.wait_turn(clock_turn(&transport)).await;
    assert!(banned.is_err(), "the ban's last millisecond");
    paused.sleep(1).await;
    transport
        .wait_turn(clock_turn(&transport))
        .await
        .expect("the ban's end, 120 seconds after the headers");
}

// The connection closes before the end of a 418's body, which has no
// `Retry-After`: the ban its status announces still stands, for Binance's
// shortest, and nothing is sent again.
#[tokio::test]
async fn a_418_whose_body_is_lost_still_bans_and_nothing_is_sent_again() {
    let (url, taken) = teapot(false, None).await;
    let mut transport = Transport::new(&SPOT, url);
    transport.set_pause(Paused::at(LOCAL_MS));

    let error = transport.send(klines()).await.expect_err("banned");
    assert_eq!(error.kind(), ExchangeErrorKind::RateLimited);
    assert!(
        error
            .to_string()
            .contains("binance has banned this ip until"),
        "{error}"
    );
    transport.send(klines()).await.expect_err("still banned");
    assert_eq!(*taken.lock().expect("the count"), 1);
}

// As a caller with a time limit of its own does.
#[tokio::test]
async fn a_429_whose_caller_gives_up_before_its_body_comes_pauses_every_request_all_the_same() {
    let head = "HTTP/1.1 429 Too Many Requests\r\nretry-after: 7\r\n\
                x-mbx-used-weight-1m: 6000\r\ncontent-length: 64\r\n\r\n{\"code\":-1003,";
    let (url, _) = cut_short(head.to_string(), Some(Arc::default())).await;
    let paused = Paused::at(LOCAL_MS);
    let mut transport = Transport::new(&SPOT, url);
    transport.set_pause(paused.clone());

    let asked = tokio::spawn({
        let transport = transport.clone();
        async move { transport.send(klines()).await }
    });
    weight_is_stated(&transport).await;
    asked.abort();
    assert!(asked.await.expect_err("given up").is_cancelled());
    transport
        .wait_turn(clock_turn(&transport))
        .await
        .expect("the pause's end");
    assert_eq!(paused.slept(), [7_000]);
}

// The headers date the pause, and only the body says that it is of new
// orders alone.
#[tokio::test]
async fn what_waits_for_a_429s_body_goes_as_soon_as_it_is_of_new_orders_alone() {
    let head = "HTTP/1.1 429 Too Many Requests\r\nretry-after: 7\r\n\
                x-mbx-used-weight-1m: 6000\r\nconnection: close\r\n\r\n\
                {\"code\":-1015,\"msg\":\"Too many new orders.\"}";
    let release = Arc::new(Notify::new());
    let (url, _) = cut_short(head.to_string(), Some(release.clone())).await;
    let mut transport = Transport::new(&SPOT, url);
    transport.set_pause(Arc::new(Still));

    let asked = tokio::spawn({
        let transport = transport.clone();
        async move { transport.send(klines().once()).await }
    });
    weight_is_stated(&transport).await;
    let mut cancel = pin!(transport.wait_turn(transport.turn(Effect::Cancel, Lane::Ordinary)));
    under_way(cancel.as_mut()).await;
    release.notify_one();
    timeout(Duration::from_secs(10), cancel)
        .await
        .expect("the body")
        .expect("a cancel's turn");
    let error = asked.await.expect("its task").expect_err("limited");
    assert!(error.to_string().contains("Too many new orders"), "{error}");
}

// Binance's Spot answers always name the pause, where there is one.
#[tokio::test]
async fn a_spot_429_that_names_no_pause_holds_nothing_back_while_its_body_is_on_its_way() {
    let head = "HTTP/1.1 429 Too Many Requests\r\nx-mbx-used-weight-1m: 6000\r\n\
                content-length: 64\r\n\r\n{\"code\":-1003,";
    let (url, _) = cut_short(head.to_string(), Some(Arc::default())).await;
    let mut transport = Transport::new(&SPOT, url);
    transport.set_pause(Arc::new(Still));

    let asked = tokio::spawn({
        let transport = transport.clone();
        async move { transport.send(klines().once()).await }
    });
    weight_is_stated(&transport).await;
    timeout(
        Duration::from_secs(10),
        transport.wait_turn(clock_turn(&transport)),
    )
    .await
    .expect("no wait")
    .expect("a clock read's turn");
    assert!(!asked.is_finished());
}

// A 200 whose body is lost on its way: the weight its headers state
// counts all the same, and a read after it waits for the next minute.
#[tokio::test]
async fn the_weight_an_answer_states_counts_though_its_body_is_lost() {
    let head = "HTTP/1.1 200 OK\r\nx-mbx-used-weight-1m: 5400\r\ncontent-length: 64\r\n\r\n{";
    let (url, taken) = cut_short(head.to_string(), None).await;
    let paused = Paused::at(LOCAL_MS);
    let mut transport = Transport::new(&SPOT, url);
    transport.set_credentials(ApiCredentials {
        api_key: API_KEY.to_string(),
        secret: SECRET.to_string(),
    });
    transport.set_pause(paused.clone());

    let error = transport.send(order()).await.expect_err("no whole answer");
    assert_eq!(error.kind(), ExchangeErrorKind::OutcomeUnknown);
    assert!(paused.slept().is_empty());
    transport
        .wait_turn(transport.turn(Effect::Read, Lane::Ordinary))
        .await
        .expect("a read's turn");
    assert_eq!(paused.slept(), [40_500]);
    // The clock's request and the order's, each sent once.
    assert_eq!(*taken.lock().expect("the count"), 2);
}

/// Waits until `transport` has read the headers of an answer that states the
/// whole of a minute's weight as used.
pub(super) async fn weight_is_stated(transport: &Transport) {
    let turn = transport.turn(Effect::Read, Lane::Ordinary);
    let may_go =
        || transport.with_budget(|budget, now| matches!(budget.gate(now, turn, &[]), Gate::Go));
    timeout(Duration::from_secs(10), async {
        while may_go() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the headers");
}

/// The turn of a clock read, which waits for nothing but a pause or a ban.
fn clock_turn(transport: &Transport) -> Turn {
    transport.turn(Effect::Read, Lane::Protective)
}

/// A server that answers each request with the head of a 418, with a
/// `Retry-After` of two minutes where `retry_after` says so, and the start
/// of its body, and that ends the connection there: at once, or once
/// `release` is notified. It returns its URL and the count of the
/// connections it took.
async fn teapot(retry_after: bool, release: Option<Arc<Notify>>) -> (Url, Arc<Mutex<u32>>) {
    let head = format!(
        "HTTP/1.1 418 I'm a teapot\r\n{}content-length: 64\r\n\r\n{{\"code\":-1003,",
        if retry_after {
            "retry-after: 120\r\n"
        } else {
            ""
        }
    );
    cut_short(head, release).await
}

/// A server that answers each request with `head`, an answer's head and
/// the start of its body, and ends the connection there: at once, or once
/// `release` is notified. It returns its URL and the count of the
/// connections it took.
pub(super) async fn cut_short(
    head: String,
    release: Option<Arc<Notify>>,
) -> (Url, Arc<Mutex<u32>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a listener");
    let url = Url::parse(&format!(
        "http://{}/",
        listener.local_addr().expect("its address")
    ))
    .expect("a url");
    let taken = Arc::new(Mutex::new(0_u32));
    let count = taken.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            *count.lock().expect("the count") += 1;
            let (head, release) = (head.clone(), release.clone());
            tokio::spawn(async move {
                let mut asked = Vec::new();
                let mut buffer = [0_u8; 1024];
                while !asked.windows(4).any(|end| end == b"\r\n\r\n") {
                    match socket.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(read) => asked.extend_from_slice(&buffer[..read]),
                    }
                }
                socket
                    .write_all(head.as_bytes())
                    .await
                    .expect("the answer's head");
                if let Some(release) = release {
                    release.notified().await;
                }
            });
        }
    });
    (url, taken)
}
