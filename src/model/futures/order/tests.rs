//! What a close order refuses, which statuses can still fill, and whose a
//! fill is once its order says. What an entry order refuses is held from
//! outside the crate, with an instrument as an adapter lists one
//! (`tests/futures_contract.rs`).

use super::*;
use crate::model::futures::{ActivationEpoch, OwnerTag};
use crate::model::{Category, OperationId};
use rust_decimal::Decimal;

fn client_id(leg: OrderLeg) -> ClientOrderId {
    ClientOrderId::new(
        OwnerTag::new("k3x9p2").expect("tag"),
        ActivationEpoch(1),
        OperationId::new(5).expect("operation"),
        leg,
        1,
    )
    .expect("client order id")
}

#[test]
fn a_close_refuses_the_wrong_unit_zero_and_another_legs_id() {
    let instrument = InstrumentId::new(
        crate::model::ExchangeId::BybitInverse,
        crate::model::Symbol::new("BTCUSD").expect("symbol"),
        crate::model::Asset::new("BTC").expect("asset"),
    );
    let contracts = Quantity::for_category(Category::Inverse, Decimal::from(10)).expect("qty");
    let base = Quantity::for_category(Category::Linear, Decimal::from(10)).expect("qty");
    let zero = Quantity::for_category(Category::Inverse, Decimal::ZERO).expect("qty");
    let close = |quantity, leg| {
        CloseOrder::new(
            instrument.clone(),
            PositionSide::Long,
            quantity,
            client_id(leg),
        )
    };
    assert!(close(contracts, OrderLeg::Close).is_ok());
    assert!(close(base, OrderLeg::Close).is_err());
    assert!(close(zero, OrderLeg::Close).is_err());
    assert!(close(contracts, OrderLeg::Entry).is_err());
}

#[test]
fn only_new_and_partially_filled_orders_can_still_fill() {
    let open = [FuturesOrderStatus::New, FuturesOrderStatus::PartiallyFilled];
    assert!(open.iter().all(|status| !status.is_final()));
    let ended = [
        FuturesOrderStatus::Filled,
        FuturesOrderStatus::Canceled(CancelAttribution::ByUser),
        FuturesOrderStatus::Rejected,
        FuturesOrderStatus::Expired,
    ];
    assert!(ended.iter().all(|status| status.is_final()));
}

// A trade record that names its order by the venue's ID alone says nothing
// of who placed it. The order does, and a fill is told by its own order and
// by no other: not one of another instrument under the same number.
#[test]
fn a_fill_takes_its_origin_and_its_client_id_from_its_own_order_and_from_no_other() {
    use crate::model::{Asset, ExchangeId, Money, Price, Side, Symbol, VenueOrderId, VenueTradeId};

    let instrument = |symbol: &str| {
        InstrumentId::new(
            ExchangeId::BinanceLinear,
            Symbol::new(symbol).expect("symbol"),
            Asset::new("USDT").expect("asset"),
        )
    };
    let base = |value: i64| Quantity::for_category(Category::Linear, Decimal::from(value));
    let order = |symbol: &str, id: &str, client_id: &str, origin| FuturesOrder {
        instrument: instrument(symbol),
        venue_order_id: VenueOrderId::new(id).expect("order id"),
        client_id: Some(client_id.to_string()),
        side: Side::Sell,
        reduce_only: true,
        origin,
        status: FuturesOrderStatus::Filled,
        requested: base(4).expect("qty"),
        filled: base(4).expect("qty"),
        average_price: None,
        source: RecordSource::Query,
        updated_at_ms: 2,
    };
    let fill = |order_id: &str| FuturesFill {
        trade_id: VenueTradeId::new("698790").expect("trade id"),
        venue_order_id: VenueOrderId::new(order_id).expect("order id"),
        client_id: None,
        instrument: instrument("SOLUSDT"),
        origin: OrderOrigin::Client,
        side: Side::Sell,
        price: Price::new(Decimal::from(190)).expect("price"),
        quantity: base(4).expect("qty"),
        fee: Money::new(Decimal::ZERO, Asset::new("USDT").expect("asset")),
        realized_pnl: None,
        time_ms: 1,
        source: RecordSource::Query,
    };
    let forced = [
        order(
            "SOLUSDT",
            "8389765540",
            "autoclose-1729584000000",
            OrderOrigin::Liquidation,
        ),
        order("SOLUSDT", "8389765541", "adl_autoclose", OrderOrigin::Adl),
        // Another instrument's order under the number of the fill's own.
        order("BTCUSDT", "8389765600", "adl_autoclose", OrderOrigin::Adl),
    ];
    let liquidated = fill("8389765540").told_by(&forced);
    assert_eq!(liquidated.origin, OrderOrigin::Liquidation);
    assert_eq!(
        liquidated.client_id.as_deref(),
        Some("autoclose-1729584000000")
    );
    assert_eq!(fill("8389765541").told_by(&forced).origin, OrderOrigin::Adl);
    for unchanged in [fill("8389765600"), fill("77")] {
        assert_eq!(unchanged.clone().told_by(&forced), unchanged);
    }
    // A client ID the fill's own record carried is kept.
    let mut streamed = fill("8389765540");
    streamed.client_id = Some("as-the-stream-said".to_string());
    let told = streamed.told_by(&forced);
    assert_eq!(told.client_id.as_deref(), Some("as-the-stream-said"));
    assert_eq!(told.origin, OrderOrigin::Liquidation);
}
