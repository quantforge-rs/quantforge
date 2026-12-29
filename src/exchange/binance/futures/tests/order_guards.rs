//! What of a line's orders no case can say: a window with more trades than
//! an answer holds, whichever of them a full answer gives; a close whose
//! position could not be read; that nothing but reads goes before an
//! account is proved; and that the stops and the income records are refused
//! until their stories carry them.

use serde_json::{Value, json};

use super::super::lookup::{TRADES_PER_PAGE, TRADES_SPAN_MS};
use super::orders::{decimal, listed};
use super::{line_of, played};
use crate::exchange::Lane;
use crate::exchange::futures::LinePorts;
use crate::exchange::futures::tests::{API_KEY, StandIn, Taken, credentials};
use crate::model::futures::{ClientOrderId, CloseOrder, EntryOrder, TimeWindow};
use crate::model::{
    Category, Environment, InstrumentId, PositionSide, Price, Quantity, VenueAccountId,
};
use crate::ports::ExchangeErrorKind;

/// The value of the parameter `name` of a request's query.
fn param<'a>(taken: &'a Taken, name: &str) -> Option<&'a str> {
    let prefix = format!("{name}=");
    taken
        .query
        .split('&')
        .find_map(|pair| pair.strip_prefix(prefix.as_str()))
}

fn sol() -> InstrumentId {
    serde_json::from_value(json!({
        "exchange": "BinanceLinear", "symbol": "SOLUSDT", "settle": "USDT"
    }))
    .expect("an instrument")
}

/// A row of the account's trades of SOLUSDT: the trade `id`, made at
/// `time`.
fn trade(id: u64, time: i64) -> Value {
    json!({
        "symbol": "SOLUSDT", "id": id, "orderId": 77, "side": "BUY", "positionSide": "BOTH",
        "price": "234.2300", "qty": "0.01", "commission": "0.00117115",
        "commissionAsset": "USDT", "realizedPnl": "0", "marginAsset": "USDT", "time": time,
    })
}

/// A venue that holds `count` trades, three to every seventh millisecond
/// from `first`, and gives at most a page of those a request's span holds:
/// the oldest of them, or the newest where `newest` says so.
async fn trading(first: i64, count: u64, newest: bool) -> StandIn {
    StandIn::answering(move |taken| {
        if taken.path.ends_with("/time") {
            return (
                200,
                Vec::new(),
                json!({ "serverTime": 1_800_000_020_000_i64 }),
            );
        }
        let bound = |name: &str| -> i64 {
            let text = param(taken, name).expect("a bound");
            text.parse().expect("a time")
        };
        let (start, end) = (bound("startTime"), bound("endTime"));
        assert!(end - start <= TRADES_SPAN_MS, "a span of more than a week");
        let inside: Vec<Value> = (0..count)
            .map(|index| {
                (
                    10_000 + index,
                    first + i64::try_from(index / 3).expect("a time") * 7,
                )
            })
            .filter(|(_, time)| (start..=end).contains(time))
            .map(|(id, time)| trade(id, time))
            .collect();
        let page = if newest {
            inside[inside.len().saturating_sub(TRADES_PER_PAGE)..].to_vec()
        } else {
            inside.into_iter().take(TRADES_PER_PAGE).collect()
        };
        (200, Vec::new(), Value::Array(page))
    })
    .await
}

fn confirmed(stand_in: &StandIn, lane: Lane) -> LinePorts {
    let lines = played(Environment::Demo, &stand_in.url);
    let account = VenueAccountId::issued("9001234").expect("an account");
    line_of(&lines, "linear")
        .signing_with(credentials(API_KEY))
        .confirmed(&account)
        .on(lane)
}

// No page of Binance's says which trades an answer gives where a window
// holds more than it has room for. So a full answer is never taken for the
// whole of its span, whichever end of it Binance gives.
#[tokio::test]
async fn a_window_with_more_trades_than_an_answer_holds_is_read_whole_whichever_it_gives() {
    let first = 1_800_000_020_000 - 86_400_000;
    let window = TimeWindow::new(first, 1_800_000_020_000).expect("a window");
    let count = 2_600;
    for newest in [false, true] {
        let venue = trading(first, count, newest).await;
        let ports = confirmed(&venue, Lane::Ordinary);
        let fills = ports.orders.fills(&sol(), window).await.expect("the fills");
        let found: Vec<String> = fills.iter().map(|fill| fill.trade_id.to_string()).collect();
        let every: Vec<String> = (0..count)
            .map(|index| (10_000 + index).to_string())
            .collect();
        assert_eq!(found, every, "newest first: {newest}");
        let asked = venue.paths().len();
        assert!(asked < 64, "{asked} requests for {count} trades");
    }
}

#[tokio::test]
async fn a_millisecond_that_fills_an_answer_cannot_be_read_whole_and_fails_the_call() {
    let at = 1_800_000_000_000_i64;
    let venue = StandIn::answering(move |taken| {
        if taken.path.ends_with("/time") {
            return (
                200,
                Vec::new(),
                json!({ "serverTime": 1_800_000_020_000_i64 }),
            );
        }
        let bound = |name: &str| -> i64 {
            let text = param(taken, name).expect("a bound");
            text.parse().expect("a time")
        };
        let page: Vec<Value> = if (bound("startTime")..=bound("endTime")).contains(&at) {
            (0..1_000).map(|id| trade(id, at)).collect()
        } else {
            Vec::new()
        };
        (200, Vec::new(), Value::Array(page))
    })
    .await;
    let ports = confirmed(&venue, Lane::Ordinary);
    let window = TimeWindow::new(at - 3, at + 2).expect("a window");
    let error = ports
        .orders
        .fills(&sol(), window)
        .await
        .expect_err("a crowded millisecond");
    assert_eq!(error.kind(), ExchangeErrorKind::InvalidResponse);
    assert!(
        error
            .to_string()
            .contains("1000 trades of SOLUSDT or more in one millisecond, 1800000000000"),
        "{error}"
    );
}

// What is decided on a lookup is decided on what Binance says now: in the
// monitoring lane too, where a read is otherwise answered with what another
// like it was told within the last second.
#[tokio::test]
async fn a_lookup_and_a_window_of_trades_are_asked_of_binance_each_time_in_any_lane() {
    let venue = StandIn::answering(|taken| {
        let body = match taken.path.as_str() {
            "/fapi/v1/time" => json!({ "serverTime": 1_800_000_020_000_i64 }),
            "/fapi/v1/order" => json!({
                "symbol": "SOLUSDT", "orderId": 8_389_765_519_u64,
                "clientOrderId": "qf1-k3x9p2-1-7-e1", "side": "BUY", "positionSide": "BOTH",
                "status": "NEW", "origQty": "4.38", "executedQty": "0", "avgPrice": "0.00000",
                "reduceOnly": false, "updateTime": 1_800_000_020_000_i64,
            }),
            _ => json!([]),
        };
        (200, Vec::new(), body)
    })
    .await;
    let ports = confirmed(&venue, Lane::Monitoring);
    let id: ClientOrderId = "qf1-k3x9p2-1-7-e1".parse().expect("a client order id");
    let window = TimeWindow::new(1_800_000_000_000, 1_800_000_020_000).expect("a window");
    for _ in 0..2 {
        ports.orders.order(&sol(), &id).await.expect("a lookup");
        ports
            .orders
            .fills(&sol(), window)
            .await
            .expect("the trades");
    }
    let asked = |path: &str| venue.paths().iter().filter(|asked| *asked == path).count();
    assert_eq!(asked("GET /fapi/v1/order"), 2, "{:?}", venue.paths());
    assert_eq!(asked("GET /fapi/v1/userTrades"), 2, "{:?}", venue.paths());
}

fn close(quantity: &str) -> CloseOrder {
    let id: ClientOrderId = "qf1-k3x9p2-1-b-c1".parse().expect("a client order id");
    let quantity = Quantity::for_category(Category::Linear, decimal(quantity)).expect("quantity");
    CloseOrder::new(sol(), PositionSide::Long, quantity, id).expect("a close order")
}

// A reading that fails says nothing of an order that was never sent: its
// own kind could say the close may have executed, and whoever reads that
// looks for an order Binance was never sent.
#[tokio::test]
async fn a_close_whose_position_cannot_be_read_sends_nothing_and_says_that_nothing_executed() {
    let venue = StandIn::answering(|taken| {
        if taken.path.ends_with("/time") {
            return (
                200,
                Vec::new(),
                json!({ "serverTime": 1_800_000_020_000_i64 }),
            );
        }
        // What neither line's documentation calls a failure: the outcome of
        // a request so answered is unknown.
        (
            502,
            Vec::new(),
            json!({ "code": -1000, "msg": "An unknown error occured." }),
        )
    })
    .await;
    let ports = confirmed(&venue, Lane::Protective);
    let order = close("4.38");
    let error = ports
        .protection
        .submit_close(&order)
        .await
        .expect_err("no position read");
    assert_eq!(error.kind(), ExchangeErrorKind::Unavailable, "{error}");
    assert!(
        error.to_string().contains(
            "the close qf1-k3x9p2-1-b-c1 was not sent, since what the account holds of SOLUSDT \
             could not be read"
        ),
        "{error}"
    );
    assert!(error.rejection(order.client_order_id()).is_some());
    let asked = venue.paths();
    assert!(!asked.is_empty(), "the position was never asked for");
    assert!(
        asked.iter().all(|request| request.starts_with("GET ")),
        "{asked:?}"
    );
}

// Rail 14 for a line's orders: before the account behind the credentials is
// proved, a line reads, and sends no order and no cancel.
#[tokio::test]
async fn a_line_whose_account_is_not_confirmed_sends_no_order_and_no_cancel() {
    let venue = StandIn::answering(|taken| {
        let body = match taken.path.as_str() {
            "/fapi/v1/time" => json!({ "serverTime": 1_800_000_020_000_i64 }),
            "/fapi/v3/positionRisk" => json!([{
                "symbol": "SOLUSDT", "positionSide": "BOTH", "positionAmt": "4.38",
                "entryPrice": "234.2300", "markPrice": "236.10000000",
                "unRealizedProfit": "8.19060000", "liquidationPrice": "0", "isolatedMargin": "0",
                "notional": "1034.11800000", "marginAsset": "USDT",
                "positionInitialMargin": "206.82360000"
            }]),
            _ => return (500, Vec::new(), json!({})),
        };
        (200, Vec::new(), body)
    })
    .await;
    let lines = played(Environment::Demo, &venue.url);
    let unproved = line_of(&lines, "linear").signing_with(credentials(API_KEY));
    let id: ClientOrderId = "qf1-k3x9p2-1-7-e1".parse().expect("a client order id");
    let quantity = Quantity::for_category(Category::Linear, decimal("4.38")).expect("quantity");
    let entry = EntryOrder::new(
        &listed(&sol()),
        PositionSide::Long,
        quantity,
        id.clone(),
        None,
    );
    let entry = entry.expect("an entry order");
    let unsent = "before the account behind the credentials is confirmed to be the profile's";
    let ordinary = unproved.on(Lane::Ordinary);
    let protective = unproved.on(Lane::Protective);
    let refused = [
        ordinary.entry.submit_entry(&entry).await.err(),
        protective
            .protection
            .submit_close(&close("4.38"))
            .await
            .err(),
        protective.protection.cancel_order(&sol(), &id).await.err(),
    ];
    for error in refused {
        let error = error.expect("an order or a cancel of an unproved account");
        assert_eq!(error.kind(), ExchangeErrorKind::InvalidRequest, "{error}");
        assert!(error.to_string().contains(unsent), "{error}");
    }
    assert_eq!(
        venue.paths(),
        ["GET /fapi/v1/time", "GET /fapi/v3/positionRisk"]
    );
}

// Until their stories land, the stops and the income records are refused
// before anything is asked: no half of either is carried.
#[tokio::test]
async fn the_stops_and_the_ledger_are_refused_unasked_until_their_stories_carry_them() {
    use crate::model::VenueAlgoId;
    use crate::model::futures::{PriceProtection, StopRef, StopRequest, StopScope, TriggerBasis};

    let venue = StandIn::answering(|_| (500, Vec::new(), json!({}))).await;
    let ports = confirmed(&venue, Lane::Protective);
    let stop = |leg: &str| {
        let id: ClientOrderId = format!("qf1-k3x9p2-1-c-{leg}1").parse().expect("an id");
        let scope = if leg == "s" {
            StopScope::WholePosition
        } else {
            let quantity = Quantity::for_category(Category::Linear, decimal("4.38"));
            StopScope::Quantity(quantity.expect("quantity"))
        };
        StopRequest::new(
            sol(),
            PositionSide::Long,
            Price::new(decimal("200.00")).expect("a price"),
            TriggerBasis::Mark,
            PriceProtection::Disabled,
            scope,
            id,
        )
        .expect("a stop request")
    };
    let current = StopRef::Algo {
        algo_id: VenueAlgoId::new("2146760").expect("an algo id"),
        client_id: None,
    };
    let protection = &ports.protection;
    let window = TimeWindow::new(0, 1).expect("a window");
    let refused = [
        protection.place_stop(&stop("s")).await.err(),
        protection.stops(&sol()).await.err(),
        protection.stop(&sol(), &current).await.err(),
        protection.cancel_stop(&current).await.err(),
        ports.orders.ledger(window).await.err(),
    ];
    for error in refused {
        let error = error.expect("what this build does not carry");
        assert_eq!(error.kind(), ExchangeErrorKind::InvalidRequest, "{error}");
        assert!(error.to_string().contains("this build"), "{error}");
    }
    let replaced = protection
        .replace_stop(&current, &stop("s"), &stop("b"))
        .await;
    let left = replaced.expect_err("no replacement");
    assert_eq!(left.remaining, [current], "the stop there was remains");
    assert!(venue.taken().is_empty(), "nothing is asked for either");
}
