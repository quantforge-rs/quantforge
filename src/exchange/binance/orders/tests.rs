//! Binance Spot's trading connector against a scripted server in this
//! process: what a limit order and a cancel-replace send, how each half of
//! a cancel-replace reads, and an order whose answer never comes, looked up
//! by its client ID and never sent again.

use std::collections::{HashMap, VecDeque};
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::Request as Incoming;
use axum::http::StatusCode as Status;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use url::Url;

use super::*;
use crate::exchange::ApiCredentials;
use crate::ports::{ExchangeErrorKind, Lookup, submit_once};
use crate::{OrderStatus, Side, TimeInForce, VenueOrderId, now_utc_ms};

/// An answer the server gives: a status and a body, after a delay.
#[derive(Clone, Debug)]
struct Answer {
    status: u16,
    body: Value,
    delay_ms: u64,
}

fn ok(body: Value) -> Answer {
    Answer {
        status: 200,
        body,
        delay_ms: 0,
    }
}

fn refused(status: u16, body: Value) -> Answer {
    Answer {
        status,
        body,
        delay_ms: 0,
    }
}

#[derive(Debug, Default)]
struct Script {
    answers: HashMap<(String, String), VecDeque<Answer>>,
    /// Every request but the clock's: its method, path and query.
    seen: Vec<(String, String, String)>,
}

type Server = Arc<Mutex<Script>>;

/// Serves `answers`, queued by method and path, on a free loopback port.
/// The clock answers the local time; any other request without an answer
/// gets a 500.
async fn serve(answers: Vec<(&str, &str, Answer)>) -> (Url, Server) {
    let mut script = Script::default();
    for (method, path, answer) in answers {
        script
            .answers
            .entry((method.to_string(), path.to_string()))
            .or_default()
            .push_back(answer);
    }
    let server: Server = Arc::new(Mutex::new(script));
    let handle = server.clone();
    let router = Router::new().fallback(move |request: Incoming| {
        let server = handle.clone();
        let method = request.method().to_string();
        let path = request.uri().path().to_string();
        let query = request.uri().query().unwrap_or_default().to_string();
        async move { answer(&server, method, path, query).await }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a listener");
    let address = listener.local_addr().expect("its address");
    tokio::spawn(async move { axum::serve(listener, router).await });
    (
        Url::parse(&format!("http://{address}/")).expect("a url"),
        server,
    )
}

async fn answer(server: &Mutex<Script>, method: String, path: String, query: String) -> Response {
    if path == "/api/v3/time" {
        return axum::Json(json!({ "serverTime": now_utc_ms() })).into_response();
    }
    let next = {
        let mut script = server.lock().expect("the script");
        script.seen.push((method.clone(), path.clone(), query));
        script
            .answers
            .get_mut(&(method, path))
            .and_then(VecDeque::pop_front)
    };
    let Some(next) = next else {
        return (Status::INTERNAL_SERVER_ERROR, "unscripted").into_response();
    };
    if next.delay_ms > 0 {
        tokio::time::sleep(Duration::from_millis(next.delay_ms)).await;
    }
    let status = Status::from_u16(next.status).expect("a status");
    (status, axum::Json(next.body)).into_response()
}

fn client(url: Url) -> BinanceSpotClient {
    BinanceSpotClient::new(url).with_credentials(ApiCredentials {
        api_key: "key-sentinel".to_string(),
        secret: "secret-sentinel".to_string(),
    })
}

/// The parameters of a query, by name.
fn params(query: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(query.as_bytes())
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect()
}

fn seen(server: &Server, method: &str, path: &str) -> Vec<HashMap<String, String>> {
    server
        .lock()
        .expect("the script")
        .seen
        .iter()
        .filter(|(seen_method, seen_path, _)| seen_method == method && seen_path == path)
        .map(|(_, _, query)| params(query))
        .collect()
}

fn d(text: &str) -> Decimal {
    Decimal::from_str(text).expect("a decimal")
}

fn symbol() -> Symbol {
    Symbol::new("BTCUSDT").expect("a symbol")
}

/// A limit order as Binance answers for it.
fn order(id: i64, client_id: &str, side: &str, status: &str, executed: &str) -> Value {
    json!({
        "symbol": "BTCUSDT", "orderId": id, "orderListId": -1,
        "clientOrderId": client_id, "transactTime": 1_800_000_000_000_i64,
        "price": "50000.00000000", "origQty": "0.00100000", "executedQty": executed,
        "cummulativeQuoteQty": "0.00000000", "status": status, "timeInForce": "GTC",
        "type": "LIMIT", "side": side, "fills": []
    })
}

fn limit(client_id: &str, time_in_force: TimeInForce) -> LimitOrderRequest {
    LimitOrderRequest {
        symbol: symbol(),
        side: Side::Buy,
        quantity: d("0.00100"),
        price: d("50000.00"),
        time_in_force,
        new_client_order_id: Some(client_id.to_string()),
    }
}

fn replace(cancel_order_id: Option<&str>, cancel_client_id: Option<&str>) -> CancelReplaceRequest {
    CancelReplaceRequest {
        cancel: CancelOrderRequest {
            symbol: symbol(),
            order_id: cancel_order_id.map(|id| VenueOrderId::new(id).expect("an id")),
            client_order_id: cancel_client_id.map(str::to_string),
        },
        replacement: limit("qf-repl-new", TimeInForce::Gtc),
    }
}

#[tokio::test]
async fn a_limit_order_sends_its_time_in_force_price_and_quantity_as_given() {
    let (url, server) = serve(vec![(
        "POST",
        "/api/v3/order",
        ok(order(7, "qf-place-one", "BUY", "EXPIRED", "0.00000000")),
    )])
    .await;
    let placed = client(url)
        .submit_limit_order(&limit("qf-place-one", TimeInForce::Ioc))
        .await
        .expect("placed");
    assert_eq!(placed.status, OrderStatus::Expired);
    assert_eq!(placed.order_type, "LIMIT");
    let sent = seen(&server, "POST", "/api/v3/order");
    let [sent] = sent.as_slice() else {
        panic!("one order: {sent:?}");
    };
    for (name, value) in [
        ("symbol", "BTCUSDT"),
        ("side", "BUY"),
        ("type", "LIMIT"),
        ("timeInForce", "IOC"),
        ("quantity", "0.00100"),
        ("price", "50000.00"),
        ("newClientOrderId", "qf-place-one"),
        ("newOrderRespType", "FULL"),
    ] {
        assert_eq!(sent.get(name).map(String::as_str), Some(value), "{name}");
    }
}

#[tokio::test]
async fn a_limit_order_without_a_positive_price_is_refused_before_it_is_sent() {
    let (url, server) = serve(Vec::new()).await;
    let mut request = limit("qf-place-two", TimeInForce::Gtc);
    request.price = Decimal::ZERO;
    let refused = client(url)
        .submit_limit_order(&request)
        .await
        .expect_err("refused");
    assert_eq!(refused.kind(), ExchangeErrorKind::InvalidRequest);
    assert!(seen(&server, "POST", "/api/v3/order").is_empty());
}

#[tokio::test]
async fn a_cancel_replace_names_its_order_stops_on_failure_and_reads_both_halves() {
    let (url, server) = serve(vec![(
        "POST",
        "/api/v3/order/cancelReplace",
        ok(json!({
            "cancelResult": "SUCCESS",
            "newOrderResult": "SUCCESS",
            "cancelResponse": order(7, "cancel-id", "BUY", "CANCELED", "0.00000000"),
            "newOrderResponse": order(8, "qf-repl-new", "BUY", "NEW", "0.00000000"),
        })),
    )])
    .await;
    let outcome = client(url)
        .cancel_replace_order(&replace(Some("7"), None))
        .await
        .expect("answered");
    let cancelled = outcome.cancel.done().expect("cancelled");
    assert_eq!(cancelled.status, OrderStatus::Canceled);
    let placed = outcome.new_order.done().expect("placed");
    assert_eq!(
        placed.order_id.as_ref().map(VenueOrderId::as_str),
        Some("8")
    );
    let sent = seen(&server, "POST", "/api/v3/order/cancelReplace");
    let [sent] = sent.as_slice() else {
        panic!("one request: {sent:?}");
    };
    for (name, value) in [
        ("cancelReplaceMode", "STOP_ON_FAILURE"),
        ("cancelRestrictions", "ONLY_NEW"),
        ("cancelOrderId", "7"),
        ("type", "LIMIT"),
        ("timeInForce", "GTC"),
        ("newClientOrderId", "qf-repl-new"),
    ] {
        assert_eq!(sent.get(name).map(String::as_str), Some(value), "{name}");
    }
    assert!(!sent.contains_key("cancelOrigClientOrderId"));
}

// -2021: the cancel took effect and the new order was refused. The order
// cancelled is reported, and the refusal is classified on its own.
#[tokio::test]
async fn a_cancel_replace_whose_new_order_failed_keeps_the_cancel_that_took_effect() {
    let (url, _server) = serve(vec![(
        "POST",
        "/api/v3/order/cancelReplace",
        refused(
            409,
            json!({
                "code": -2021,
                "msg": "Order cancel-replace partially failed.",
                "data": {
                    "cancelResult": "SUCCESS",
                    "newOrderResult": "FAILURE",
                    "cancelResponse": order(7, "cancel-id", "BUY", "CANCELED", "0.00000000"),
                    "newOrderResponse": {
                        "code": -2010,
                        "msg": "Account has insufficient balance for requested action."
                    }
                }
            }),
        ),
    )])
    .await;
    let outcome = client(url)
        .cancel_replace_order(&replace(Some("7"), None))
        .await
        .expect("answered");
    assert!(outcome.cancel.done().is_some(), "{outcome:?}");
    assert_eq!(
        outcome.new_order,
        ReplaceLeg::Failed {
            kind: ExchangeErrorKind::InsufficientBalance,
            code: Some(-2010),
            message: "Account has insufficient balance for requested action.".to_string(),
        }
    );
}

// -2022, answered as a 400: the cancel failed, so no new order was tried.
// A request that names its order by client ID alone is sent once.
#[tokio::test]
async fn a_cancel_replace_whose_cancel_failed_never_tries_the_new_order() {
    let (url, server) = serve(vec![(
        "POST",
        "/api/v3/order/cancelReplace",
        refused(
            400,
            json!({
                "code": -2022,
                "msg": "Order cancel-replace failed.",
                "data": {
                    "cancelResult": "FAILURE",
                    "newOrderResult": "NOT_ATTEMPTED",
                    "cancelResponse": {
                        "code": -2011,
                        "msg": "Order was not canceled due to cancel restrictions."
                    },
                    "newOrderResponse": null
                }
            }),
        ),
    )])
    .await;
    let outcome = client(url)
        .cancel_replace_order(&replace(None, Some("qf-place-old")))
        .await
        .expect("answered");
    assert_eq!(
        outcome.cancel,
        ReplaceLeg::Failed {
            kind: ExchangeErrorKind::Rejected,
            code: Some(-2011),
            message: "Order was not canceled due to cancel restrictions.".to_string(),
        }
    );
    assert_eq!(outcome.new_order, ReplaceLeg::NotAttempted);
    let sent = seen(&server, "POST", "/api/v3/order/cancelReplace");
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].get("cancelOrigClientOrderId").map(String::as_str),
        Some("qf-place-old")
    );
}

// -1021 refuses a request's timestamp, which proves it unprocessed: a
// cancel-replace that names its order by venue ID is signed again by
// Binance's clock and sent again, and one that names it by client ID alone
// is sent once all the same.
#[tokio::test]
async fn a_cancel_replace_naming_its_order_by_client_id_alone_is_never_sent_again() {
    let skew = || {
        refused(
            400,
            json!({ "code": -1021, "msg": "Timestamp for this request is outside of the recvWindow." }),
        )
    };
    let both = ok(json!({
        "cancelResult": "SUCCESS",
        "newOrderResult": "SUCCESS",
        "cancelResponse": order(7, "qf-place-old", "BUY", "CANCELED", "0.00000000"),
        "newOrderResponse": order(8, "qf-repl-new", "BUY", "NEW", "0.00000000"),
    }));
    let path = "/api/v3/order/cancelReplace";
    let (url, server) = serve(vec![
        ("POST", path, skew()),
        ("POST", path, skew()),
        ("POST", path, both),
    ])
    .await;
    let trading = client(url);
    let once = trading
        .cancel_replace_order(&replace(None, Some("qf-place-old")))
        .await
        .expect_err("refused");
    assert_eq!(once.kind(), ExchangeErrorKind::ClockSkew);
    assert_eq!(seen(&server, "POST", path).len(), 1, "sent once");

    let outcome = trading
        .cancel_replace_order(&replace(Some("7"), None))
        .await
        .expect("answered once the clock was read again");
    assert!(outcome.new_order.done().is_some(), "{outcome:?}");
    assert_eq!(seen(&server, "POST", path).len(), 3);
}

// A refusal that carries no halves answers for none of them.
#[tokio::test]
async fn a_cancel_replace_refused_without_its_halves_is_an_error() {
    let (url, _server) = serve(vec![(
        "POST",
        "/api/v3/order/cancelReplace",
        refused(
            400,
            json!({ "code": -1102, "msg": "Mandatory parameter 'price' was not sent." }),
        ),
    )])
    .await;
    let failed = client(url)
        .cancel_replace_order(&replace(Some("7"), None))
        .await
        .expect_err("refused");
    assert_eq!(failed.kind(), ExchangeErrorKind::InvalidRequest);
}

/// A client whose requests wait `timeout_ms` for an answer, in place of the
/// transport's 10 seconds.
fn impatient(url: Url, timeout_ms: u64) -> BinanceSpotClient {
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(timeout_ms))
        .build()
        .expect("an http client");
    client(url).with_http(http)
}

const QUICK: Lookup = Lookup {
    window_ms: 1_500,
    pause_ms: 100,
    final_only: false,
};

// The order's request times out after Binance took it: the order is looked
// up by its client ID until it shows, and stands as found. One order was
// sent, and none again.
#[tokio::test]
async fn an_order_whose_answer_never_came_is_found_by_its_client_id_and_never_sent_again() {
    let stalled = Answer {
        delay_ms: 2_000,
        ..ok(order(9, "qf-place-slow", "BUY", "NEW", "0.00000000"))
    };
    let not_yet = refused(
        400,
        json!({ "code": -2013, "msg": "Order does not exist." }),
    );
    let (url, server) = serve(vec![
        ("POST", "/api/v3/order", stalled),
        ("GET", "/api/v3/order", not_yet),
        (
            "GET",
            "/api/v3/order",
            ok(order(9, "qf-place-slow", "BUY", "NEW", "0.00000000")),
        ),
    ])
    .await;
    let trading = impatient(url, 300);
    let request = limit("qf-place-slow", TimeInForce::Gtc);
    let found = submit_once(
        &trading,
        &request.symbol,
        "qf-place-slow",
        QUICK,
        trading.submit_limit_order(&request),
    )
    .await
    .expect("found");
    assert_eq!(found.order_id.as_ref().map(VenueOrderId::as_str), Some("9"));
    assert_eq!(seen(&server, "POST", "/api/v3/order").len(), 1, "sent once");
    let lookups = seen(&server, "GET", "/api/v3/order");
    assert_eq!(lookups.len(), 2, "{lookups:?}");
    for lookup in lookups {
        assert_eq!(
            lookup.get("origClientOrderId").map(String::as_str),
            Some("qf-place-slow")
        );
    }
}

// Nothing shows within the window: the order stays unknown, named by its
// client ID, and is not sent again.
#[tokio::test]
async fn an_order_never_found_stays_unknown_and_is_never_sent_again() {
    let stalled = Answer {
        delay_ms: 2_000,
        ..ok(order(9, "qf-place-lost", "BUY", "NEW", "0.00000000"))
    };
    let missing = || {
        refused(
            400,
            json!({ "code": -2013, "msg": "Order does not exist." }),
        )
    };
    let mut answers = vec![("POST", "/api/v3/order", stalled)];
    answers.extend((0..40).map(|_| ("GET", "/api/v3/order", missing())));
    let (url, server) = serve(answers).await;
    let trading = impatient(url, 300);
    let request = limit("qf-place-lost", TimeInForce::Gtc);
    let unknown = submit_once(
        &trading,
        &request.symbol,
        "qf-place-lost",
        QUICK,
        trading.submit_limit_order(&request),
    )
    .await
    .expect_err("unknown");
    assert_eq!(unknown.kind(), ExchangeErrorKind::OutcomeUnknown);
    let message = unknown.to_string();
    assert!(
        message.contains("no order qf-place-lost on BTCUSDT was found"),
        "{message}"
    );
    assert!(message.contains("nothing was sent again"), "{message}");
    assert_eq!(seen(&server, "POST", "/api/v3/order").len(), 1, "sent once");
    assert!(seen(&server, "GET", "/api/v3/order").len() >= 2);
}

// A refusal is an answer: nothing is looked up.
#[tokio::test]
async fn a_refused_order_is_not_looked_up() {
    let (url, server) = serve(vec![(
        "POST",
        "/api/v3/order",
        refused(
            400,
            json!({ "code": -2010, "msg": "Account has insufficient balance for requested action." }),
        ),
    )])
    .await;
    let trading = client(url);
    let request = limit("qf-place-poor", TimeInForce::Gtc);
    let refusal = submit_once(
        &trading,
        &request.symbol,
        "qf-place-poor",
        QUICK,
        trading.submit_limit_order(&request),
    )
    .await
    .expect_err("refused");
    assert_eq!(refusal.kind(), ExchangeErrorKind::InsufficientBalance);
    assert!(seen(&server, "GET", "/api/v3/order").is_empty());
}

// Binance took the order, and its answer cannot be read: what it did is as
// unknown as where no answer came, so the order is looked up by its client
// ID, and never sent again.
#[tokio::test]
async fn an_order_whose_answer_cannot_be_read_is_looked_up_by_its_client_id() {
    let (url, server) = serve(vec![
        ("POST", "/api/v3/order", ok(json!("<html>taken</html>"))),
        (
            "GET",
            "/api/v3/order",
            ok(order(9, "qf-place-garbled", "BUY", "NEW", "0.00000000")),
        ),
    ])
    .await;
    let trading = client(url);
    let request = limit("qf-place-garbled", TimeInForce::Gtc);
    let found = submit_once(
        &trading,
        &request.symbol,
        "qf-place-garbled",
        QUICK,
        trading.submit_limit_order(&request),
    )
    .await
    .expect("found");
    assert_eq!(found.order_id.as_ref().map(VenueOrderId::as_str), Some("9"));
    assert_eq!(seen(&server, "POST", "/api/v3/order").len(), 1, "sent once");
    let lookups = seen(&server, "GET", "/api/v3/order");
    let [lookup] = lookups.as_slice() else {
        panic!("one lookup: {lookups:?}");
    };
    assert_eq!(
        lookup.get("origClientOrderId").map(String::as_str),
        Some("qf-place-garbled")
    );
}
