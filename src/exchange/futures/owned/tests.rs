//! A port held to one profile, against a line that takes whatever reaches
//! it: its own orders and stops go through, and another profile's never do.

use std::sync::atomic::{AtomicUsize, Ordering};

use rust_decimal::Decimal;

use super::*;
use crate::ExchangeErrorKind;
use crate::model::futures::{ActivationEpoch, OrderLeg, OwnerTag, ProfileId};
use crate::model::{
    AccountRef, Asset, Category, OperationId, PositionSide, Quantity, Symbol, Venue, VenueAccountId,
};

/// A line's protection port that takes whatever reaches it, and counts
/// it.
#[derive(Default)]
struct Line {
    reached: AtomicUsize,
}

impl Line {
    fn reach(&self) {
        self.reached.fetch_add(1, Ordering::SeqCst);
    }
}

impl FuturesConnector for Line {
    fn exchange_id(&self) -> ExchangeId {
        ExchangeId::BybitLinear
    }

    fn environment(&self) -> Environment {
        Environment::Demo
    }

    fn capabilities(&self) -> FuturesCapabilities {
        FuturesCapabilities::default()
    }
}

#[async_trait]
impl ProtectionConnector for Line {
    async fn submit_close(&self, order: &CloseOrder) -> Result<OrderAck, ExchangeError> {
        self.reach();
        Ok(OrderAck {
            client_order_id: order.client_order_id().clone(),
            venue_order_id: None,
            acknowledged_at_ms: 1,
        })
    }

    async fn cancel_order(
        &self,
        _instrument: &InstrumentId,
        _client_order_id: &ClientOrderId,
    ) -> Result<(), ExchangeError> {
        self.reach();
        Ok(())
    }

    async fn place_stop(&self, _stop: &StopRequest) -> Result<StopPlacement, ExchangeError> {
        self.reach();
        Ok(StopPlacement::PriceCrossed)
    }

    async fn stops(&self, _instrument: &InstrumentId) -> Result<Vec<StopOrder>, ExchangeError> {
        self.reach();
        Ok(Vec::new())
    }

    async fn stop(
        &self,
        _instrument: &InstrumentId,
        _stop: &StopRef,
    ) -> Result<StopLookup, ExchangeError> {
        self.reach();
        Ok(StopLookup::NotFound { queried_at_ms: 1 })
    }

    async fn stop_sent_as(
        &self,
        _instrument: &InstrumentId,
        _client_order_id: &ClientOrderId,
    ) -> Result<StopLookup, ExchangeError> {
        self.reach();
        Ok(StopLookup::NotFound { queried_at_ms: 1 })
    }

    async fn replace_stop(
        &self,
        current: &StopRef,
        _replacement: &StopRequest,
        _bridge: &StopRequest,
    ) -> Result<StopRef, StopReplaceError> {
        self.reach();
        Ok(current.clone())
    }

    async fn cancel_stop(
        &self,
        _instrument: &InstrumentId,
        _stop: &StopRef,
    ) -> Result<(), ExchangeError> {
        self.reach();
        Ok(())
    }
}

fn instrument() -> InstrumentId {
    InstrumentId::new(
        ExchangeId::BybitLinear,
        Symbol::new("SOLUSDT").expect("a symbol"),
        Asset::new("USDT").expect("an asset"),
    )
}

fn close(owner: &OwnerTag) -> CloseOrder {
    let operation = OperationId::new(7).expect("an operation");
    let id = ClientOrderId::new(
        owner.clone(),
        ActivationEpoch(1),
        operation,
        OrderLeg::Close,
        1,
    );
    let quantity = Quantity::for_category(Category::Linear, Decimal::from(4));
    CloseOrder::new(
        instrument(),
        PositionSide::Long,
        quantity.expect("a quantity"),
        id.expect("a client order id"),
    )
    .expect("a close order")
}

// The guard is the venue's to know nothing of: whatever line is behind
// it, an order of another profile never reaches that line.
#[tokio::test]
async fn a_port_held_to_a_profile_hands_its_line_that_profiles_orders_and_no_others() {
    let account = VenueAccountId::issued("SgsR").expect("an account id");
    let profile = ProfileIdentity::new(
        ProfileId::new("trend").expect("a profile id"),
        AccountRef::new(Venue::Bybit, Environment::Demo, account).expect("an account"),
        Category::Linear,
        OwnerTag::generate(),
    )
    .expect("a profile");
    let line = Arc::new(Line::default());
    let port: Arc<dyn ProtectionConnector> = line.clone();
    let owned = Owned::by(&profile, port);
    assert_eq!(owned.exchange_id(), ExchangeId::BybitLinear);

    let own = close(profile.owner_tag());
    owned.submit_close(&own).await.expect("its own close");
    let cancelled = owned
        .cancel_order(&instrument(), own.client_order_id())
        .await;
    cancelled.expect("its own cancel");
    assert_eq!(line.reached.load(Ordering::SeqCst), 2);

    let other = close(&OwnerTag::new("zz9zz9").expect("another profile's tag"));
    let refused = [
        owned.submit_close(&other).await.err(),
        owned
            .cancel_order(&instrument(), other.client_order_id())
            .await
            .err(),
    ];
    for error in refused {
        let error = error.expect("an order of another profile");
        assert_eq!(error.kind(), ExchangeErrorKind::InvalidRequest);
        assert_eq!(
            error.to_string(),
            format!(
                "invalid request: the order {} was recorded for another profile, and this is \
                 the route of profile trend: nothing was sent",
                other.client_order_id()
            )
        );
    }
    assert_eq!(
        line.reached.load(Ordering::SeqCst),
        2,
        "nothing more reached the line"
    );
    // What reads, and what a venue's own stop is told from, passes.
    owned.stops(&instrument()).await.expect("the stops");
    assert_eq!(line.reached.load(Ordering::SeqCst), 3);
}

// A stop's reference names its client ID as raw text. Where that is an
// ID QuantForge wrote for another profile, the stop is that profile's,
// and this route neither cancels nor replaces it.
#[tokio::test]
async fn a_port_held_to_a_profile_cancels_and_replaces_no_stop_of_another_profile() {
    use crate::model::futures::{PriceProtection, StopScope, TriggerBasis};
    use crate::model::{Price, VenueAlgoId};

    let account = VenueAccountId::issued("SgsR").expect("an account id");
    let profile = ProfileIdentity::new(
        ProfileId::new("trend").expect("a profile id"),
        AccountRef::new(Venue::Bybit, Environment::Demo, account).expect("an account"),
        Category::Linear,
        OwnerTag::generate(),
    )
    .expect("a profile");
    let line = Arc::new(Line::default());
    let port: Arc<dyn ProtectionConnector> = line.clone();
    let owned = Owned::by(&profile, port);
    let id = |owner: &OwnerTag, leg| {
        let operation = OperationId::new(7).expect("an operation");
        ClientOrderId::new(owner.clone(), ActivationEpoch(1), operation, leg, 1).expect("an id")
    };
    let held_as = |client_id: Option<String>| StopRef::Algo {
        algo_id: VenueAlgoId::new("2146760").expect("an algo id"),
        client_id,
    };
    let request = |owner: &OwnerTag, leg| {
        let scope = match leg {
            OrderLeg::Bridge => {
                let quantity = Quantity::for_category(Category::Linear, Decimal::from(4));
                StopScope::Quantity(quantity.expect("a quantity"))
            }
            _ => StopScope::WholePosition,
        };
        StopRequest::new(
            instrument(),
            PositionSide::Long,
            Price::new(Decimal::from(200)).expect("a price"),
            TriggerBasis::Mark,
            PriceProtection::Disabled,
            scope,
            id(owner, leg),
        )
        .expect("a stop request")
    };
    let own = profile.owner_tag().clone();
    let other = OwnerTag::new("zz9zz9").expect("another profile's tag");
    let theirs = held_as(Some(id(&other, OrderLeg::Stop).to_string()));

    let cancelled = owned.cancel_stop(&instrument(), &theirs).await;
    let replaced = owned
        .replace_stop(
            &theirs,
            &request(&own, OrderLeg::Stop),
            &request(&own, OrderLeg::Bridge),
        )
        .await
        .expect_err("a stop of another profile");
    assert_eq!(replaced.remaining, [theirs], "the stop there was remains");
    for error in [
        cancelled.expect_err("another profile's stop"),
        replaced.source,
    ] {
        assert_eq!(error.kind(), ExchangeErrorKind::InvalidRequest);
        assert!(
            error
                .to_string()
                .contains("was recorded for another profile, and this is the route of profile"),
            "{error}"
        );
    }
    assert_eq!(line.reached.load(Ordering::SeqCst), 0, "nothing was sent");

    // Its own stop goes to the line, and so does one whose reference
    // says nothing a route can judge: an operator's client ID, none at
    // all, or the stop a position holds. The line decides those.
    let position = StopRef::Position {
        instrument: instrument(),
    };
    for passed in [
        held_as(Some(id(&own, OrderLeg::Stop).to_string())),
        held_as(Some("web_Zr8pQ1x7".to_string())),
        held_as(None),
        position,
    ] {
        let cancelled = owned.cancel_stop(&instrument(), &passed).await;
        cancelled.expect("a stop the line decides");
    }
    assert_eq!(line.reached.load(Ordering::SeqCst), 4);
    // A lookup by the client ID a stop was sent under reads, and passes.
    let sent = id(&other, OrderLeg::Stop);
    let found = owned.stop_sent_as(&instrument(), &sent).await;
    found.expect("a lookup");
    assert_eq!(line.reached.load(Ordering::SeqCst), 5);
}
