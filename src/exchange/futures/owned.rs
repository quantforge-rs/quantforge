//! A route sends the orders of its own profile alone (ADR 0002 §2). Every
//! order QuantForge sends carries, in its client ID, the owner tag of the
//! profile it was recorded for. The ports a [`super::FuturesRoute`] hands
//! out are the line's own behind [`Owned`], which holds each order to the
//! tag of the route's profile before the line is asked anything: an order
//! recorded for another profile is refused, unsent, however it came to be
//! handed to this route. So an order never reaches an account by another
//! profile's way.
//!
//! What it does not check is what a route cannot know: the store's
//! activation epoch, which the ledger holds an order to as it is recorded,
//! and whose stop a venue's stop is, which is told from the ledger.

use std::sync::Arc;

use async_trait::async_trait;

use crate::model::futures::{
    ClientOrderId, CloseOrder, EntryOrder, OrderAck, ProfileIdentity, StopLookup, StopOrder,
    StopPlacement, StopRef, StopRequest,
};
use crate::model::{Environment, ExchangeId, InstrumentId};
use crate::ports::ExchangeError;
use crate::ports::futures::{
    EntryConnector, FuturesCapabilities, FuturesConnector, ProtectionConnector, StopReplaceError,
};

/// A port of a line, held to the orders of one profile.
pub(super) struct Owned<P: ?Sized> {
    profile: ProfileIdentity,
    port: Arc<P>,
}

impl<P: ?Sized> Owned<P> {
    pub(super) fn by(profile: &ProfileIdentity, port: Arc<P>) -> Self {
        Self {
            profile: profile.clone(),
            port,
        }
    }

    /// Refuses an order whose client ID another profile's tag is in.
    fn own(&self, id: &ClientOrderId) -> Result<(), ExchangeError> {
        if id.owner() == self.profile.owner_tag() {
            return Ok(());
        }
        Err(ExchangeError::InvalidRequest {
            message: format!(
                "the order {id} was recorded for another profile, and this is the route of \
                 profile {}: nothing was sent",
                self.profile.id()
            ),
        })
    }
}

impl<P: FuturesConnector + ?Sized> FuturesConnector for Owned<P> {
    fn exchange_id(&self) -> ExchangeId {
        self.port.exchange_id()
    }

    fn environment(&self) -> Environment {
        self.port.environment()
    }

    fn capabilities(&self) -> FuturesCapabilities {
        self.port.capabilities()
    }
}

#[async_trait]
impl EntryConnector for Owned<dyn EntryConnector> {
    async fn submit_entry(&self, order: &EntryOrder) -> Result<OrderAck, ExchangeError> {
        self.own(order.client_order_id())?;
        self.port.submit_entry(order).await
    }
}

#[async_trait]
impl ProtectionConnector for Owned<dyn ProtectionConnector> {
    async fn submit_close(&self, order: &CloseOrder) -> Result<OrderAck, ExchangeError> {
        self.own(order.client_order_id())?;
        self.port.submit_close(order).await
    }

    async fn cancel_order(
        &self,
        instrument: &InstrumentId,
        client_order_id: &ClientOrderId,
    ) -> Result<(), ExchangeError> {
        self.own(client_order_id)?;
        self.port.cancel_order(instrument, client_order_id).await
    }

    async fn place_stop(&self, stop: &StopRequest) -> Result<StopPlacement, ExchangeError> {
        self.own(stop.client_order_id())?;
        self.port.place_stop(stop).await
    }

    async fn stops(&self, instrument: &InstrumentId) -> Result<Vec<StopOrder>, ExchangeError> {
        self.port.stops(instrument).await
    }

    async fn stop(
        &self,
        instrument: &InstrumentId,
        stop: &StopRef,
    ) -> Result<StopLookup, ExchangeError> {
        self.port.stop(instrument, stop).await
    }

    async fn replace_stop(
        &self,
        current: &StopRef,
        replacement: &StopRequest,
        bridge: &StopRequest,
    ) -> Result<StopRef, StopReplaceError> {
        for stop in [replacement, bridge] {
            if let Err(source) = self.own(stop.client_order_id()) {
                // Nothing was sent, so the stop there was remains.
                return Err(StopReplaceError {
                    remaining: vec![current.clone()],
                    source,
                });
            }
        }
        self.port.replace_stop(current, replacement, bridge).await
    }

    async fn cancel_stop(&self, stop: &StopRef) -> Result<(), ExchangeError> {
        self.port.cancel_stop(stop).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rust_decimal::Decimal;

    use super::*;
    use crate::ExchangeErrorKind;
    use crate::model::futures::{ActivationEpoch, OrderLeg, OwnerTag, ProfileId};
    use crate::model::{
        AccountRef, Asset, Category, OperationId, PositionSide, Quantity, Symbol, Venue,
        VenueAccountId,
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

        async fn replace_stop(
            &self,
            current: &StopRef,
            _replacement: &StopRequest,
            _bridge: &StopRequest,
        ) -> Result<StopRef, StopReplaceError> {
            self.reach();
            Ok(current.clone())
        }

        async fn cancel_stop(&self, _stop: &StopRef) -> Result<(), ExchangeError> {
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
}
