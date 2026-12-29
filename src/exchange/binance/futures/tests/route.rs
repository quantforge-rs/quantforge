//! What a profile's route sends on Binance's lines: its own profile's
//! orders, an entry in the lane entries go in and a close, a cancel or a
//! stop in the protective one, and nothing that was recorded for another
//! profile. The route is opened as a caller opens one, through the gateway,
//! on a venue played on this machine.

use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::ExchangeErrorKind;
use crate::exchange::futures::tests::{API_KEY, StandIn, Taken, credentials};
use crate::exchange::{FuturesGateway, FuturesRoute, Lane};
use crate::model::futures::{
    ActivationEpoch, ClientOrderId, CloseOrder, ContractKind, EntryOrder, FuturesInstrument,
    InstrumentSpec, OrderLeg, OrderLookup, OwnerTag, PriceProtection, ProfileId, ProfileIdentity,
    StopLookup, StopPlacement, StopRef, StopRequest, StopScope, TradingStatus, TriggerBasis,
};
use crate::model::{
    AccountRef, Asset, Category, Environment, ExchangeId, InstrumentId, OperationId, PositionSide,
    Price, Quantity, Symbol, Venue, VenueAccountId, VenueAlgoId,
};

fn decimal(text: &str) -> Decimal {
    Decimal::from_str_exact(text).expect("a decimal")
}

fn base(text: &str) -> Quantity {
    Quantity::for_category(Category::Linear, decimal(text)).expect("a quantity")
}

/// SOLUSDT as USDⓈ-M lists it.
fn sol() -> FuturesInstrument {
    let asset = |code: &str| Asset::new(code).expect("an asset");
    let id = InstrumentId::new(
        ExchangeId::BinanceLinear,
        Symbol::new("SOLUSDT").expect("a symbol"),
        asset("USDT"),
    );
    FuturesInstrument::try_from(InstrumentSpec {
        id,
        base: asset("SOL"),
        quote: asset("USDT"),
        contract: ContractKind::Perpetual,
        status: TradingStatus::Trading,
        delist_at_ms: None,
        inverse: None,
        tick: Price::new(decimal("0.0100")).expect("a tick"),
        step: base("0.01"),
        market_step: base("0.01"),
        min_qty: base("0.01"),
        market_min_qty: base("0.01"),
        market_max_qty: base("80000"),
        min_notional: None,
        leverage: None,
        observed_at_ms: 0,
    })
    .expect("an instrument")
}

/// The value of the parameter `name` of a request's query.
fn param<'a>(taken: &'a Taken, name: &str) -> &'a str {
    let prefix = format!("{name}=");
    taken
        .query
        .split('&')
        .find_map(|pair| pair.strip_prefix(prefix.as_str()))
        .unwrap_or_default()
}

/// A venue whose account `SgsR` holds 4.38 SOL long, and which takes every
/// order, stop and cancel it is sent, and knows every order and every stop
/// it is asked for: each stop a close-all that waits at 200.00. The stop it
/// lists as open is an operator's, under a number of its own.
async fn venue() -> StandIn {
    StandIn::answering(|taken| {
        let stop = |id: &str, number: u64| {
            json!({
                "algoId": number, "clientAlgoId": id, "algoType": "CONDITIONAL",
                "orderType": "STOP_MARKET", "symbol": "SOLUSDT", "side": "SELL",
                "positionSide": "BOTH", "quantity": "0", "algoStatus": "NEW",
                "actualOrderId": "", "triggerPrice": "200.00", "workingType": "MARK_PRICE",
                "closePosition": true, "priceProtect": false, "reduceOnly": false,
                "updateTime": 1_800_000_020_000_i64,
            })
        };
        let named = |id: &str| {
            json!({
                "symbol": param(taken, "symbol"), "orderId": 8_389_765_519_u64,
                "clientOrderId": id, "status": "NEW", "side": "BUY", "positionSide": "BOTH",
                "origQty": "4.38", "executedQty": "0", "avgPrice": "0.00000",
                "reduceOnly": false, "updateTime": 1_800_000_020_000_i64,
            })
        };
        let body: Value = match (taken.method.as_str(), taken.path.as_str()) {
            (_, "/fapi/v1/time") => json!({ "serverTime": 1_800_000_020_000_i64 }),
            (_, "/fapi/v3/balance") => json!([{ "accountAlias": "SgsR", "asset": "USDT" }]),
            (_, "/fapi/v3/positionRisk") => json!([{
                "symbol": "SOLUSDT", "positionSide": "BOTH", "positionAmt": "4.38",
                "entryPrice": "234.2300", "markPrice": "236.10000000",
                "unRealizedProfit": "8.19060000", "liquidationPrice": "0", "isolatedMargin": "0",
                "notional": "1034.11800000", "marginAsset": "USDT",
                "positionInitialMargin": "206.82360000"
            }]),
            ("POST", "/fapi/v1/order") => named(param(taken, "newClientOrderId")),
            (_, "/fapi/v1/order") => named(param(taken, "origClientOrderId")),
            (_, "/fapi/v1/algoOrder") => stop(param(taken, "clientAlgoId"), 2_146_760),
            (_, "/fapi/v1/openAlgoOrders") => json!([stop(&last_stop(taken), 2_148_627)]),
            (_, "/fapi/v1/symbolConfig") => json!([{
                "symbol": "SOLUSDT", "marginType": "CROSSED", "isAutoAddMargin": false,
                "leverage": 5, "maxNotionalValue": "1000000",
            }]),
            _ => return (500, Vec::new(), json!({})),
        };
        (200, Vec::new(), body)
    })
    .await
}

/// The client ID of the one stop the venue lists as open: an operator's,
/// under no ID QuantForge wrote.
fn last_stop(taken: &Taken) -> String {
    format!("web_{}", taken.api_key.len())
}

/// The route of the profile `trend`, whose account is `SgsR`, on the
/// linear line of the demo `venue` plays.
async fn route(venue: &StandIn) -> FuturesRoute {
    let account = VenueAccountId::issued("SgsR").expect("an account id");
    let profile = ProfileIdentity::new(
        ProfileId::new("trend").expect("a profile id"),
        AccountRef::new(Venue::Binance, Environment::Demo, account).expect("an account"),
        Category::Linear,
        OwnerTag::generate(),
    )
    .expect("a profile");
    FuturesGateway::at_stand_in(Venue::Binance, Environment::Demo, &venue.url)
        .expect("a gateway")
        .open(&profile, credentials(API_KEY))
        .await
        .expect("a route")
}

/// An order ID of `owner`'s, for the `leg` of one operation.
fn order_id(owner: &OwnerTag, leg: OrderLeg) -> ClientOrderId {
    let operation = OperationId::new(7).expect("an operation");
    ClientOrderId::new(owner.clone(), ActivationEpoch(1), operation, leg, 1).expect("an id")
}

fn entry(owner: &OwnerTag) -> EntryOrder {
    let id = order_id(owner, OrderLeg::Entry);
    EntryOrder::new(&sol(), PositionSide::Long, base("4.38"), id, None).expect("an entry")
}

fn close(owner: &OwnerTag) -> CloseOrder {
    let id = order_id(owner, OrderLeg::Close);
    CloseOrder::new(sol().id().clone(), PositionSide::Long, base("4.38"), id).expect("a close")
}

fn stop(owner: &OwnerTag, leg: OrderLeg) -> StopRequest {
    let scope = match leg {
        OrderLeg::Bridge => StopScope::Quantity(base("4.38")),
        _ => StopScope::WholePosition,
    };
    StopRequest::new(
        sol().id().clone(),
        PositionSide::Long,
        Price::new(decimal("200.00")).expect("a price"),
        TriggerBasis::Mark,
        PriceProtection::Disabled,
        scope,
        order_id(owner, leg),
    )
    .expect("a stop request")
}

// The adapter sends an entry in the ordinary lane alone and a close in the
// protective one alone, so each going through says which lane its port is
// of: a caller of a route chooses neither.
#[tokio::test]
async fn a_route_sends_an_entry_in_the_ordinary_lane_and_a_close_and_a_cancel_in_the_protective() {
    let venue = venue().await;
    let route = route(&venue).await;
    let owner = route.profile().owner_tag().clone();
    let asked = venue.paths().len();

    let entered = route.entry().submit_entry(&entry(&owner)).await;
    let entered = entered.expect("an acknowledged entry");
    assert_eq!(entered.client_order_id, order_id(&owner, OrderLeg::Entry));
    assert_eq!(
        entered.venue_order_id.map(|id| id.to_string()).as_deref(),
        Some("8389765519")
    );
    let protection = route.protection();
    let closed = protection.submit_close(&close(&owner)).await;
    assert_eq!(
        closed.expect("an acknowledged close").client_order_id,
        order_id(&owner, OrderLeg::Close)
    );
    let (instrument, sent) = (sol().id().clone(), order_id(&owner, OrderLeg::Entry));
    let cancelled = protection.cancel_order(&instrument, &sent).await;
    cancelled.expect("an acknowledged cancel");
    let found = route
        .orders(Lane::Monitoring)
        .order(&instrument, &sent)
        .await
        .expect("a lookup");
    assert!(matches!(found, OrderLookup::Found(_)), "{found:?}");
    assert_eq!(
        venue.paths()[asked..],
        [
            "POST /fapi/v1/order",
            "GET /fapi/v3/positionRisk",
            "POST /fapi/v1/order",
            "DELETE /fapi/v1/order",
            "GET /fapi/v1/order",
        ]
    );
    let sent: Vec<&str> = ["reduceOnly", "positionSide", "type", "newOrderRespType"].to_vec();
    let orders: Vec<Taken> = venue
        .taken()
        .into_iter()
        .filter(|taken| taken.method == "POST")
        .collect();
    let said = |taken: &Taken| -> Vec<String> {
        sent.iter()
            .map(|name| param(taken, name).to_string())
            .collect()
    };
    assert_eq!(said(&orders[0]), ["", "BOTH", "MARKET", "ACK"], "an entry");
    assert_eq!(
        said(&orders[1]),
        ["true", "BOTH", "MARKET", "ACK"],
        "a close"
    );
}

// An order carries the tag of the profile it was recorded for, and a route
// is one profile's way to its account: whatever hands it another's order,
// nothing is sent.
#[tokio::test]
async fn a_route_sends_nothing_that_was_recorded_for_another_profile() {
    let venue = venue().await;
    let route = route(&venue).await;
    let asked = venue.paths().len();
    let other = OwnerTag::new("zz9zz9").expect("another profile's tag");
    assert_ne!(&other, route.profile().owner_tag());
    let protection = route.protection();
    let current = StopRef::Algo {
        algo_id: VenueAlgoId::new("2146760").expect("an algo id"),
        client_id: None,
    };
    let own = route.profile().owner_tag().clone();
    let replaced = protection
        .replace_stop(
            &current,
            &stop(&own, OrderLeg::Stop),
            &stop(&other, OrderLeg::Bridge),
        )
        .await
        .expect_err("a bridge of another profile");
    assert_eq!(replaced.remaining, [current], "the stop there was remains");
    let refused = [
        route.entry().submit_entry(&entry(&other)).await.err(),
        protection.submit_close(&close(&other)).await.err(),
        protection
            .cancel_order(sol().id(), &order_id(&other, OrderLeg::Entry))
            .await
            .err(),
        protection
            .place_stop(&stop(&other, OrderLeg::Stop))
            .await
            .err(),
        Some(replaced.source),
    ];
    for error in refused {
        let error = error.expect("an order of another profile");
        assert_eq!(error.kind(), ExchangeErrorKind::InvalidRequest, "{error}");
        let said = error.to_string();
        assert!(
            said.contains(
                "was recorded for another profile, and this is the route of profile trend"
            ) && said.ends_with("nothing was sent"),
            "{said}"
        );
    }
    assert_eq!(venue.paths().len(), asked, "nothing was sent or asked");
}

// A stop is an order of the protective lane, as a close is, and the adapter
// places one in no other: a route's stop going through says which lane its
// protection port is of. It is read back and cancelled by the client ID its
// own profile wrote, and the only stop of a position still held stays.
#[tokio::test]
async fn a_route_places_and_reads_its_own_profiles_stop_and_cancels_no_stop_of_another() {
    let venue = venue().await;
    let route = route(&venue).await;
    let own = route.profile().owner_tag().clone();
    let other = OwnerTag::new("zz9zz9").expect("another profile's tag");
    let instrument = sol().id().clone();
    let protection = route.protection();
    let asked = venue.paths().len();

    let request = stop(&own, OrderLeg::Stop);
    let placed = protection.place_stop(&request).await.expect("a stop");
    let StopPlacement::Placed(held_as) = placed else {
        panic!("a stop the price has not crossed: {placed:?}");
    };
    let id = request.client_order_id();
    let found = protection.stop_sent_as(&instrument, id).await;
    let StopLookup::Found(found) = found.expect("a lookup") else {
        panic!("a stop binance holds");
    };
    assert_eq!(found.stop, held_as);
    // The position is held, and the stop the venue lists as open is an
    // operator's that covers all of it: the cancel takes no protection away.
    protection
        .cancel_stop(&instrument, &held_as)
        .await
        .expect("a stop another covers");
    assert_eq!(
        venue.paths()[asked..],
        [
            "POST /fapi/v1/algoOrder",
            "GET /fapi/v1/algoOrder",
            "GET /fapi/v1/algoOrder",
            "GET /fapi/v3/positionRisk",
            "GET /fapi/v1/symbolConfig",
            "GET /fapi/v1/openAlgoOrders",
            "DELETE /fapi/v1/algoOrder",
        ]
    );
    let sent = venue.taken();
    let placed = sent.iter().find(|taken| taken.method == "POST");
    let placed = placed.expect("the stop's request");
    let said: Vec<&str> = [
        "type",
        "workingType",
        "priceProtect",
        "closePosition",
        "quantity",
    ]
    .map(|name| param(placed, name))
    .to_vec();
    assert_eq!(said, ["STOP_MARKET", "MARK_PRICE", "false", "true", ""]);

    // Another profile's stop, by the client ID that profile wrote: this
    // route neither cancels it nor replaces it, and asks nothing for it.
    let asked = venue.paths().len();
    let theirs = StopRef::Algo {
        algo_id: VenueAlgoId::new("2146761").expect("an algo id"),
        client_id: Some(order_id(&other, OrderLeg::Stop).to_string()),
    };
    let cancelled = protection.cancel_stop(&instrument, &theirs).await;
    let replaced = protection
        .replace_stop(
            &theirs,
            &stop(&own, OrderLeg::Stop),
            &stop(&own, OrderLeg::Bridge),
        )
        .await
        .expect_err("a stop of another profile");
    assert_eq!(replaced.remaining, [theirs]);
    for error in [cancelled.expect_err("another profile's"), replaced.source] {
        assert_eq!(error.kind(), ExchangeErrorKind::InvalidRequest, "{error}");
        assert!(
            error
                .to_string()
                .contains("was recorded for another profile"),
            "{error}"
        );
    }
    assert_eq!(venue.paths().len(), asked, "nothing was sent or asked");
}
