//! What a close order refuses, and which statuses can still fill. What an
//! entry order refuses is held from outside the crate, with an instrument
//! as an adapter lists one (`tests/futures_contract.rs`).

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
