//! What differs on the futures products: nothing but a read goes before the
//! account is confirmed, and the two lines draw on one quota; in `refusals`,
//! an order or a cancel never waits, and an entry never goes again by
//! itself.

use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::timeout;

use super::*;
use crate::exchange::binance::futures::tests::{INVERSE, LINEAR};

mod refusals;

const WEIGHT: &str = "x-mbx-used-weight-1m";
const ORDERS_10S: &str = "x-mbx-order-count-10s";
const LANES: [Lane; 3] = [Lane::Monitoring, Lane::Ordinary, Lane::Protective];

/// Both lines at one server, drawing on one quota and signing with one key.
pub(super) struct Lines {
    pub(super) linear: Transport,
    pub(super) inverse: Transport,
    pub(super) server: Server,
    pub(super) paused: Arc<Paused>,
}

impl Lines {
    /// Both lines, whose credentials are confirmed to open [`account`].
    async fn confirmed(answers: Vec<(&'static str, &'static str, Answer)>) -> Self {
        let mut lines = Self::unconfirmed(answers).await;
        lines.linear.confirm(&account());
        lines.inverse.confirm(&account());
        lines
    }

    pub(super) async fn unconfirmed(answers: Vec<(&'static str, &'static str, Answer)>) -> Self {
        let (url, server) = serve(script(answers)).await;
        let (linear, inverse, paused) = both_at(&url);
        Self {
            linear,
            inverse,
            server,
            paused,
        }
    }
}

/// Both lines at `url`, unconfirmed, and the clock they are timed by.
fn both_at(url: &Url) -> (Transport, Transport, Arc<Paused>) {
    let paused = Paused::at(LOCAL_MS);
    let mut quota = Quota::of(&LINEAR.product);
    quota.pause = paused.clone();
    let line = |product: &'static Product| {
        let mut transport = Transport::drawing_on(product, url.clone(), quota.clone());
        transport.set_credentials(credentials(API_KEY));
        transport
    };
    (line(&LINEAR.product), line(&INVERSE.product), paused)
}

pub(super) fn credentials(api_key: &str) -> ApiCredentials {
    ApiCredentials {
        api_key: api_key.to_string(),
        secret: SECRET.to_string(),
    }
}

fn account() -> VenueAccountId {
    VenueAccountId::issued("SgsR").expect("an account")
}

/// An entry on the line whose API is under `api`, in the ordinary lane.
fn entry(path: &'static str) -> Request<'static> {
    Request::signed(Effect::Order, path, vec![("side", "BUY".into())])
}

#[tokio::test]
async fn nothing_but_a_read_goes_to_a_futures_line_before_its_account_is_confirmed() {
    let Lines {
        mut linear,
        inverse,
        server,
        ..
    } = Lines::unconfirmed(vec![
        ("GET", "/fapi/v3/balance", ok()),
        ("POST", "/fapi/v1/order", ok()),
    ])
    .await;
    for transport in [&linear, &inverse] {
        for lane in LANES {
            for effect in [Effect::Order, Effect::Cancel] {
                let request = Request::signed(effect, "fapi/v1/order", Vec::new()).on(lane);
                let error = transport.send(request).await.expect_err("unconfirmed");
                assert_eq!(error.kind(), ExchangeErrorKind::InvalidRequest);
                assert!(
                    error
                        .to_string()
                        .contains("before the account behind the credentials is confirmed"),
                    "{error}"
                );
            }
        }
    }
    assert!(seen(&server).is_empty(), "something was sent");

    linear.send(read("fapi/v3/balance")).await.expect("a read");
    linear.confirm(&account());
    linear.send(entry("fapi/v1/order")).await.expect("an entry");
    // Other credentials may open another account.
    linear.set_credentials(credentials("other-key"));
    linear
        .send(entry("fapi/v1/order"))
        .await
        .expect_err("unconfirmed again");
    assert_eq!(
        paths(&server),
        [
            "GET /fapi/v1/time",
            "GET /fapi/v3/balance",
            "POST /fapi/v1/order"
        ]
    );
}

// The line that signs first asks its own host for the time.
#[tokio::test]
async fn both_lines_sign_by_one_reading_of_the_clock_over_exactly_what_they_send() {
    let order = || {
        let named_in_chinese = vec![("symbol", "币安人生USDT".into()), ("side", "BUY".into())];
        Request::signed(Effect::Order, "fapi/v1/order", named_in_chinese)
    };
    let cancel = || {
        let params = vec![("symbol", "BTCUSD_PERP".into())];
        Request::signed(Effect::Cancel, "dapi/v1/order", params)
    };
    let ordered = (
        "/fapi/v1/order",
        "symbol=%E5%B8%81%E5%AE%89%E4%BA%BA%E7%94%9FUSDT&side=BUY",
    );
    let cancelled = ("/dapi/v1/order", "symbol=BTCUSD_PERP");
    for (inverse_first, time, sent) in [
        (false, "/fapi/v1/time", [ordered, cancelled]),
        (true, "/dapi/v1/time", [cancelled, ordered]),
    ] {
        let lines = Lines::confirmed(vec![
            ("POST", "/fapi/v1/order", ok()),
            ("DELETE", "/dapi/v1/order", ok()),
        ])
        .await;
        if inverse_first {
            lines.inverse.send(cancel()).await.expect("a cancel");
            lines.linear.send(order()).await.expect("an order");
        } else {
            lines.linear.send(order()).await.expect("an order");
            lines.inverse.send(cancel()).await.expect("a cancel");
        }

        let seen = seen(&lines.server);
        assert_eq!(seen.len(), 3, "{seen:?}");
        assert_eq!(seen[0].1, time);
        for ((_, path, query), (to, starts)) in seen[1..].iter().zip(sent) {
            assert_eq!(path, to);
            let (payload, signature) = query.rsplit_once("&signature=").expect("signed");
            assert_eq!(
                payload,
                format!("{starts}&recvWindow=5000&timestamp={SERVER_MS}")
            );
            assert_eq!(
                signing::sign(SECRET, payload).expect("a signature"),
                signature
            );
        }
    }
}

// Binance's clock is half a minute further into its minute than the local
// one, and only one of the lines has read it.
#[tokio::test]
async fn both_lines_take_a_window_to_end_at_one_moment_whichever_has_read_the_clock() {
    for inverse_has_read in [false, true] {
        let lines = Lines::confirmed(Vec::new()).await;
        let (read, other) = if inverse_has_read {
            (&lines.inverse, &lines.linear)
        } else {
            (&lines.linear, &lines.inverse)
        };
        read.clock().record(SERVER_MS + 30_000, LOCAL_MS, LOCAL_MS);
        read.with_budget(|budget, now| budget.record_used(now, now.steady_ms, 2_160));
        other
            .wait_turn(other.turn(Effect::Read, Lane::Ordinary))
            .await
            .expect("the next minute");
        assert_eq!(lines.paused.slept(), [10_500]);
    }
}

#[tokio::test]
async fn both_lines_count_one_weight_and_monitoring_is_the_first_to_wait_for_it() {
    let lines = Lines::confirmed(vec![
        ("GET", "/fapi/v3/balance", ok().with(WEIGHT, "1200")),
        ("GET", "/dapi/v1/balance", ok()),
        ("POST", "/dapi/v1/order", ok()),
        ("GET", "/dapi/v1/balance", ok()),
    ])
    .await;
    let Lines {
        linear, inverse, ..
    } = &lines;
    linear.send(read("fapi/v3/balance")).await.expect("a read");
    inverse.send(read("dapi/v1/balance")).await.expect("a read");
    inverse
        .send(entry("dapi/v1/order"))
        .await
        .expect("an entry");
    assert!(lines.paused.slept().is_empty());

    let monitoring = read("dapi/v1/balance").on(Lane::Monitoring);
    inverse.send(monitoring).await.expect("a read");
    assert_eq!(lines.paused.slept(), [40_500]);
}

#[tokio::test]
async fn both_lines_count_an_accounts_orders_whichever_of_its_keys_signs() {
    let mut lines = Lines::confirmed(vec![
        ("POST", "/fapi/v1/order", ok().with(ORDERS_10S, "240")),
        ("POST", "/dapi/v1/order", ok()),
        ("POST", "/dapi/v1/order", ok()),
    ])
    .await;
    lines.inverse.set_credentials(credentials("other-key"));
    lines.inverse.confirm(&account());
    lines
        .linear
        .send(entry("fapi/v1/order"))
        .await
        .expect("an entry");
    let error = lines
        .inverse
        .send(entry("dapi/v1/order"))
        .await
        .expect_err("no place left");
    assert_eq!(error.kind(), ExchangeErrorKind::RateLimited);
    assert!(
        error
            .to_string()
            .contains("placed 240 of the 300 new orders binance takes in 10 seconds"),
        "{error}"
    );
    // An order that protects a position takes one of the places kept for it.
    let close = entry("dapi/v1/order").on(Lane::Protective);
    lines.inverse.send(close).await.expect("a close");
    // Another account has all of its own.
    lines.inverse.set_credentials(credentials("another-key"));
    lines
        .inverse
        .confirm(&VenueAccountId::issued("FzFz").expect("an account"));
    lines
        .inverse
        .send(entry("dapi/v1/order"))
        .await
        .expect("another account's entry");
    assert_eq!(
        paths(&lines.server),
        [
            "GET /fapi/v1/time",
            "POST /fapi/v1/order",
            "POST /dapi/v1/order",
            "POST /dapi/v1/order"
        ]
    );
    assert!(lines.paused.slept().is_empty(), "an order waited");
}

// Two places are left for entries when five go at once: the server answers
// none of them before three were refused.
#[tokio::test]
async fn entries_sent_at_once_see_each_other_before_any_is_answered() {
    let release = Arc::new(Semaphore::new(0));
    let taken = Arc::new(Mutex::new(0_u32));
    let (released, count) = (release.clone(), taken.clone());
    let router = Router::new().fallback(move |request: Incoming| {
        let (release, taken) = (released.clone(), count.clone());
        async move {
            if request.uri().path().ends_with("/time") {
                return respond(Answer::json(json!({ "serverTime": SERVER_MS })));
            }
            *taken.lock().expect("the count") += 1;
            release.acquire().await.expect("a permit").forget();
            respond(ok())
        }
    });
    let (mut linear, mut inverse, _) = both_at(&listen(router).await);
    linear.confirm(&account());
    inverse.confirm(&account());
    linear.with_budget(|budget, now| {
        budget.record_placed(now, now.steady_ms, &linear.accounts, &[None, Some(958)]);
    });

    let mut sent = JoinSet::new();
    for transport in [&linear, &inverse, &linear, &inverse, &linear] {
        let transport = transport.clone();
        sent.spawn(async move { transport.send(entry("fapi/v1/order")).await });
    }
    for _ in 0..3 {
        let refused = timeout(Duration::from_secs(10), sent.join_next())
            .await
            .expect("a refusal while the others are out")
            .expect("an entry")
            .expect("its task")
            .expect_err("no place left");
        assert_eq!(refused.kind(), ExchangeErrorKind::RateLimited);
    }
    release.add_permits(2);
    while let Some(answered) = sent.join_next().await {
        answered.expect("its task").expect("an entry");
    }
    assert_eq!(*taken.lock().expect("the count"), 2);
}

// The order API of the futures lines is another story's: until it comes,
// nothing takes a futures host for a Spot one.
#[test]
fn a_futures_line_is_never_led_to_spots_websocket_api() {
    for product in [&LINEAR.product, &INVERSE.product] {
        let url = Url::parse("https://fapi.binance.com/").expect("a url");
        let error = Transport::new(product, url)
            .ws_api_url("user data stream")
            .expect_err("no websocket api");
        assert_eq!(
            error.to_string(),
            format!(
                "invalid request: no websocket api is called for binance's {}, so it serves no \
                 user data stream",
                product.name
            )
        );
    }
}
