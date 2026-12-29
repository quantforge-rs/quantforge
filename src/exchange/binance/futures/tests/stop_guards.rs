//! What of a position's stop no case can say: a window with more forced
//! orders than an answer holds, whichever of them a full answer gives; that
//! no stop is placed and none cancelled before an account is proved; and
//! that a stop is read from Binance each time, in whichever lane.

use serde_json::{Value, json};

use super::super::lookup::{FORCED_ORDERS_PER_PAGE, TRADES_SPAN_MS};
use super::order_guards::{confirmed, param, sol};
use super::{line_of, played};
use crate::exchange::Lane;
use crate::exchange::futures::tests::{API_KEY, StandIn, credentials};
use crate::model::futures::{
    ClientOrderId, OrderOrigin, PriceProtection, StopLookup, StopRef, StopRequest, StopScope,
    TimeWindow, TriggerBasis,
};
use crate::model::{Environment, PositionSide, Price, VenueAlgoId};
use crate::ports::ExchangeErrorKind;

const SERVER_MS: i64 = 1_800_000_020_000;
const STOP_ID: &str = "qf1-k3x9p2-1-k-s1";

/// The stop of a LONG of SOLUSDT at 200.00, as QuantForge asks for one.
fn stop() -> StopRequest {
    StopRequest::new(
        sol(),
        PositionSide::Long,
        Price::new(rust_decimal::Decimal::new(20_000, 2)).expect("a price"),
        TriggerBasis::Mark,
        PriceProtection::Disabled,
        StopScope::WholePosition,
        STOP_ID.parse().expect("a client order id"),
    )
    .expect("a stop request")
}

fn held_as() -> StopRef {
    StopRef::Algo {
        algo_id: VenueAlgoId::new("2146760").expect("an algo id"),
        client_id: Some(STOP_ID.to_string()),
    }
}

/// That stop as Binance reports it while it waits.
fn row() -> Value {
    json!({
        "algoId": 2_146_760, "clientAlgoId": STOP_ID, "algoType": "CONDITIONAL",
        "orderType": "STOP_MARKET", "symbol": "SOLUSDT", "side": "SELL", "positionSide": "BOTH",
        "quantity": "0", "algoStatus": "NEW", "actualOrderId": "", "triggerPrice": "200.00",
        "workingType": "MARK_PRICE", "closePosition": true, "priceProtect": false,
        "reduceOnly": false, "updateTime": SERVER_MS,
    })
}

/// A forced order of SOLUSDT: the order `id`, placed at `time`.
fn forced(id: u64, time: i64) -> Value {
    json!({
        "orderId": id, "symbol": "SOLUSDT", "status": "FILLED",
        "clientOrderId": format!("autoclose-{id}"), "avgPrice": "190.5200", "origQty": "0.01",
        "executedQty": "0.01", "reduceOnly": false, "side": "SELL", "positionSide": "BOTH",
        "time": time, "updateTime": time,
    })
}

// No page of Binance's says which forced orders an answer gives where a
// window holds more than it has room for. So a full answer is never taken
// for the whole of its span, whichever end of it Binance gives.
#[tokio::test]
async fn a_window_with_more_forced_orders_than_an_answer_holds_is_read_whole_whichever_it_gives() {
    let first = SERVER_MS - 86_400_000;
    let window = TimeWindow::new(first, SERVER_MS).expect("a window");
    let count: u64 = 260;
    for newest in [false, true] {
        let venue = StandIn::answering(move |taken| {
            if taken.path.ends_with("/time") {
                return (200, Vec::new(), json!({ "serverTime": SERVER_MS }));
            }
            assert_eq!(taken.path, "/fapi/v1/forceOrders");
            let bound = |name: &str| -> i64 {
                let text = param(taken, name).expect("a bound");
                text.parse().expect("a time")
            };
            let (start, end) = (bound("startTime"), bound("endTime"));
            assert!(end - start <= TRADES_SPAN_MS, "a span of more than a week");
            assert_eq!(param(taken, "limit"), Some("100"));
            let inside: Vec<Value> = (0..count)
                .map(|index| {
                    (
                        10_000 + index,
                        first + i64::try_from(index / 3).expect("a time") * 7,
                    )
                })
                .filter(|(_, time)| (start..=end).contains(time))
                .map(|(id, time)| forced(id, time))
                .collect();
            let page = if newest {
                inside[inside.len().saturating_sub(FORCED_ORDERS_PER_PAGE)..].to_vec()
            } else {
                inside.into_iter().take(FORCED_ORDERS_PER_PAGE).collect()
            };
            (200, Vec::new(), Value::Array(page))
        })
        .await;
        let ports = confirmed(&venue, Lane::Protective);
        let orders = ports.orders.forced_orders(&sol(), window).await;
        let orders = orders.expect("the forced orders");
        let found: Vec<String> = orders
            .iter()
            .map(|order| order.venue_order_id.to_string())
            .collect();
        let every: Vec<String> = (0..count)
            .map(|index| (10_000 + index).to_string())
            .collect();
        assert_eq!(found, every, "newest first: {newest}");
        assert!(
            orders
                .iter()
                .all(|order| order.origin == OrderOrigin::Liquidation)
        );
        let asked = venue.paths().len();
        assert!(asked < 64, "{asked} requests for {count} forced orders");
    }
}

// Rail 14 for a position's stop: before the account behind the credentials
// is proved, a line reads, and places no stop and cancels none.
#[tokio::test]
async fn a_line_whose_account_is_not_confirmed_places_no_stop_and_cancels_none() {
    let venue = StandIn::answering(|taken| {
        let body = match taken.path.as_str() {
            "/fapi/v1/time" => json!({ "serverTime": SERVER_MS }),
            "/fapi/v1/algoOrder" => row(),
            // Nothing is held, so nothing would hold the cancel back.
            "/fapi/v3/positionRisk" => json!([]),
            "/fapi/v1/symbolConfig" => json!([{
                "symbol": "SOLUSDT", "marginType": "CROSSED", "isAutoAddMargin": false,
                "leverage": 5, "maxNotionalValue": "1000000",
            }]),
            _ => return (500, Vec::new(), json!({})),
        };
        (200, Vec::new(), body)
    })
    .await;
    let lines = played(Environment::Demo, &venue.url);
    let unproved = line_of(&lines, "linear").signing_with(credentials(API_KEY));
    let protection = unproved.on(Lane::Protective).protection;
    let unsent = "before the account behind the credentials is confirmed to be the profile's";
    let refused = [
        protection.place_stop(&stop()).await.err(),
        protection.cancel_stop(&sol(), &held_as()).await.err(),
    ];
    for error in refused {
        let error = error.expect("a stop or its cancel of an unproved account");
        assert_eq!(error.kind(), ExchangeErrorKind::InvalidRequest, "{error}");
        assert!(error.to_string().contains(unsent), "{error}");
    }
    let asked = venue.paths();
    assert!(
        asked.iter().all(|request| request.starts_with("GET ")),
        "{asked:?}"
    );
    assert!(
        asked.contains(&"GET /fapi/v1/algoOrder".to_string()),
        "{asked:?}"
    );
}

// Protection is decided on what Binance says now: in the monitoring lane
// too, where a read is otherwise answered with what another like it was told
// within the last second.
#[tokio::test]
async fn a_stop_and_the_inventory_are_asked_of_binance_each_time_in_any_lane() {
    let venue = StandIn::answering(|taken| {
        let body = match taken.path.as_str() {
            "/fapi/v1/time" => json!({ "serverTime": SERVER_MS }),
            "/fapi/v1/algoOrder" => row(),
            "/fapi/v1/openAlgoOrders" => json!([row()]),
            _ => json!([]),
        };
        (200, Vec::new(), body)
    })
    .await;
    let ports = confirmed(&venue, Lane::Monitoring);
    let id: ClientOrderId = STOP_ID.parse().expect("a client order id");
    for _ in 0..2 {
        let listed = ports.protection.stops(&sol()).await.expect("the stops");
        assert_eq!(listed.len(), 1);
        let by_reference = ports.protection.stop(&sol(), &held_as()).await;
        let by_client_id = ports.protection.stop_sent_as(&sol(), &id).await;
        for looked in [by_reference, by_client_id] {
            let looked = looked.expect("a lookup");
            assert!(matches!(looked, StopLookup::Found(_)), "{looked:?}");
        }
    }
    let asked = |path: &str| venue.paths().iter().filter(|asked| *asked == path).count();
    assert_eq!(
        asked("GET /fapi/v1/openAlgoOrders"),
        2,
        "{:?}",
        venue.paths()
    );
    assert_eq!(asked("GET /fapi/v1/algoOrder"), 4, "{:?}", venue.paths());
}
