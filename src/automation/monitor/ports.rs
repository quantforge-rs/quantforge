//! What a monitor reaches its profile's account through, and how a host
//! routes one to it.
//!
//! **A monitor is handed no port that sends.** It follows the stream,
//! reads the account and reads the orders back; of the protection port,
//! which also places and cancels, it is left the reads alone: whatever a
//! monitor asked of it to close, place, replace or cancel is refused
//! before the venue is asked anything.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;

use crate::model::futures::{
    ClientOrderId, CloseOrder, OrderAck, ProfileIdentity, StopLookup, StopOrder, StopPlacement,
    StopRef, StopRequest,
};
use crate::model::{Environment, ExchangeId, InstrumentId};
use crate::ports::ExchangeError;
use crate::ports::futures::{
    AccountStateConnector, FuturesCapabilities, FuturesConnector, OrderQueryConnector,
    PrivateEventConnector, ProtectionConnector, StopReplaceError,
};

/// The ports of one profile's own route that its monitor reads by: the
/// account's stream, its state, its orders, fills and ledger, and its
/// stops. Each is of the profile's product line, in its environment, and
/// opens its account.
///
/// A position is reconciled on what its venue answers now, so the account,
/// the orders and the stops are the ones a route reconciles by, never ones
/// that may hand on an answer another caller was given a moment ago.
#[derive(Clone)]
pub struct MonitorPorts {
    pub events: Arc<dyn PrivateEventConnector>,
    pub account: Arc<dyn AccountStateConnector>,
    pub orders: Arc<dyn OrderQueryConnector>,
    /// Read alone: its stops, and a stop by the client ID it was sent
    /// under.
    pub protection: Arc<dyn ProtectionConnector>,
}

impl fmt::Debug for MonitorPorts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MonitorPorts")
            .field("exchange", &self.events.exchange_id())
            .field("environment", &self.events.environment())
            .finish_non_exhaustive()
    }
}

impl MonitorPorts {
    /// The product line and the environment of each port that is not of
    /// `profile`'s own, by its name, or `None` where all are.
    pub(super) fn foreign_to(&self, profile: &ProfileIdentity) -> Option<String> {
        let account = profile.account_ref();
        let own = (
            ExchangeId::from_parts(account.venue(), profile.category()),
            account.environment(),
        );
        let ports: [(&str, ExchangeId, Environment); 4] = [
            (
                "the stream",
                self.events.exchange_id(),
                self.events.environment(),
            ),
            (
                "the account",
                self.account.exchange_id(),
                self.account.environment(),
            ),
            (
                "the orders",
                self.orders.exchange_id(),
                self.orders.environment(),
            ),
            (
                "the stops",
                self.protection.exchange_id(),
                self.protection.environment(),
            ),
        ];
        ports
            .into_iter()
            .find(|(_, exchange, environment)| (*exchange, *environment) != own)
            .map(|(name, exchange, environment)| format!("{name} of {exchange} {environment}"))
    }

    /// The same ports, the protection port left its reads alone.
    pub(super) fn reading(self) -> Self {
        Self {
            protection: Arc::new(Reads(self.protection)),
            ..self
        }
    }
}

/// The way to each profile's account, for its monitor: the ports of the
/// route a host opened for that profile, by the profile's stored
/// identity, or `None` where the host has none. Nothing else chooses a
/// monitor's venue: not a symbol, not an alert, not a default.
pub type MonitorVenues = dyn Fn(&ProfileIdentity) -> Option<MonitorPorts> + Send + Sync;

/// A protection port left its reads alone.
struct Reads(Arc<dyn ProtectionConnector>);

fn sends_nothing(what: &str) -> ExchangeError {
    ExchangeError::InvalidRequest {
        message: format!("a monitor reads its account and sends nothing: it was asked to {what}"),
    }
}

impl FuturesConnector for Reads {
    fn exchange_id(&self) -> ExchangeId {
        self.0.exchange_id()
    }

    fn environment(&self) -> Environment {
        self.0.environment()
    }

    fn capabilities(&self) -> FuturesCapabilities {
        self.0.capabilities()
    }
}

#[async_trait]
impl ProtectionConnector for Reads {
    async fn submit_close(&self, _order: &CloseOrder) -> Result<OrderAck, ExchangeError> {
        Err(sends_nothing("close a position"))
    }

    async fn cancel_order(
        &self,
        _instrument: &InstrumentId,
        _client_order_id: &ClientOrderId,
    ) -> Result<(), ExchangeError> {
        Err(sends_nothing("cancel an order"))
    }

    async fn place_stop(&self, _stop: &StopRequest) -> Result<StopPlacement, ExchangeError> {
        Err(sends_nothing("place a stop"))
    }

    async fn stops(&self, instrument: &InstrumentId) -> Result<Vec<StopOrder>, ExchangeError> {
        self.0.stops(instrument).await
    }

    async fn stop(
        &self,
        instrument: &InstrumentId,
        stop: &StopRef,
    ) -> Result<StopLookup, ExchangeError> {
        self.0.stop(instrument, stop).await
    }

    async fn stop_sent_as(
        &self,
        instrument: &InstrumentId,
        client_order_id: &ClientOrderId,
    ) -> Result<StopLookup, ExchangeError> {
        self.0.stop_sent_as(instrument, client_order_id).await
    }

    async fn replace_stop(
        &self,
        current: &StopRef,
        _replacement: &StopRequest,
        _bridge: &StopRequest,
    ) -> Result<StopRef, StopReplaceError> {
        // Nothing was sent, so the stop there was remains.
        Err(StopReplaceError {
            remaining: vec![current.clone()],
            source: sends_nothing("replace a stop"),
        })
    }

    async fn cancel_stop(
        &self,
        _instrument: &InstrumentId,
        _stop: &StopRef,
    ) -> Result<(), ExchangeError> {
        Err(sends_nothing("cancel a stop"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::futures::{
        ActivationEpoch, OrderLeg, OwnerTag, PriceProtection, StopScope, TriggerBasis,
    };
    use crate::model::{
        Asset, Category, OperationId, PositionSide, Price, Quantity, Symbol, VenueAlgoId,
    };
    use rust_decimal::Decimal;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A protection port that counts what it is asked, and answers reads
    /// with nothing.
    #[derive(Default)]
    struct Counted {
        asked: AtomicUsize,
    }

    impl Counted {
        fn asked(&self) -> ExchangeError {
            self.asked.fetch_add(1, Ordering::SeqCst);
            ExchangeError::InvalidRequest {
                message: "the venue was asked".to_string(),
            }
        }
    }

    impl FuturesConnector for Counted {
        fn exchange_id(&self) -> ExchangeId {
            ExchangeId::BinanceLinear
        }

        fn environment(&self) -> Environment {
            Environment::Demo
        }

        fn capabilities(&self) -> FuturesCapabilities {
            FuturesCapabilities::default()
        }
    }

    #[async_trait]
    impl ProtectionConnector for Counted {
        async fn submit_close(&self, _order: &CloseOrder) -> Result<OrderAck, ExchangeError> {
            Err(self.asked())
        }

        async fn cancel_order(
            &self,
            _instrument: &InstrumentId,
            _client_order_id: &ClientOrderId,
        ) -> Result<(), ExchangeError> {
            Err(self.asked())
        }

        async fn place_stop(&self, _stop: &StopRequest) -> Result<StopPlacement, ExchangeError> {
            Err(self.asked())
        }

        async fn stops(&self, _instrument: &InstrumentId) -> Result<Vec<StopOrder>, ExchangeError> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        }

        async fn stop(
            &self,
            _instrument: &InstrumentId,
            _stop: &StopRef,
        ) -> Result<StopLookup, ExchangeError> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            Ok(StopLookup::NotFound { queried_at_ms: 1 })
        }

        async fn stop_sent_as(
            &self,
            _instrument: &InstrumentId,
            _client_order_id: &ClientOrderId,
        ) -> Result<StopLookup, ExchangeError> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            Ok(StopLookup::NotFound { queried_at_ms: 1 })
        }

        async fn replace_stop(
            &self,
            current: &StopRef,
            _replacement: &StopRequest,
            _bridge: &StopRequest,
        ) -> Result<StopRef, StopReplaceError> {
            Err(StopReplaceError {
                remaining: vec![current.clone()],
                source: self.asked(),
            })
        }

        async fn cancel_stop(
            &self,
            _instrument: &InstrumentId,
            _stop: &StopRef,
        ) -> Result<(), ExchangeError> {
            Err(self.asked())
        }
    }

    fn instrument() -> InstrumentId {
        InstrumentId::new(
            ExchangeId::BinanceLinear,
            Symbol::new("SOLUSDT").expect("a symbol"),
            Asset::new("USDT").expect("an asset"),
        )
    }

    fn owner() -> OwnerTag {
        OwnerTag::new("k3x9p2").expect("an owner tag")
    }

    fn sent_as(leg: OrderLeg) -> ClientOrderId {
        let operation = OperationId::new(7).expect("an operation id");
        ClientOrderId::new(owner(), ActivationEpoch(1), operation, leg, 1).expect("a client id")
    }

    fn a_stop() -> StopRequest {
        StopRequest::new(
            instrument(),
            PositionSide::Long,
            Price::new(Decimal::from(220)).expect("a price"),
            TriggerBasis::Mark,
            PriceProtection::Disabled,
            StopScope::WholePosition,
            sent_as(OrderLeg::Stop),
        )
        .expect("a stop request")
    }

    fn block_on<F: std::future::Future>(work: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime")
            .block_on(work)
    }

    #[test]
    fn a_monitors_protection_port_reads_and_refuses_whatever_sends_before_its_venue_is_asked() {
        let venue = Arc::new(Counted::default());
        let reads = Reads(venue.clone());
        let stop = StopRef::Algo {
            algo_id: VenueAlgoId::new("4400000009").expect("an algo id"),
            client_id: None,
        };
        block_on(async {
            let size = Quantity::for_category(Category::Linear, Decimal::ONE).expect("a size");
            let close = CloseOrder::new(
                instrument(),
                PositionSide::Long,
                size,
                sent_as(OrderLeg::Close),
            )
            .expect("a close");
            let refusals = [
                reads.submit_close(&close).await.map(|_| ()),
                reads
                    .cancel_order(&instrument(), &sent_as(OrderLeg::Entry))
                    .await,
                reads.place_stop(&a_stop()).await.map(|_| ()),
                reads.cancel_stop(&instrument(), &stop).await,
            ];
            for refused in refusals {
                let refused = refused.expect_err("nothing is sent");
                assert!(
                    refused
                        .to_string()
                        .contains("a monitor reads its account and sends nothing"),
                    "{refused}"
                );
            }
            let replaced = reads.replace_stop(&stop, &a_stop(), &a_stop()).await;
            let replaced = replaced.expect_err("nothing is sent");
            assert_eq!(
                replaced.remaining,
                std::slice::from_ref(&stop),
                "the stop there was remains"
            );
            assert_eq!(
                venue.asked.load(Ordering::SeqCst),
                0,
                "the venue was asked nothing"
            );

            // What reads is handed on.
            assert!(reads.stops(&instrument()).await.expect("a read").is_empty());
            reads.stop(&instrument(), &stop).await.expect("a read");
            let (sol, id) = (instrument(), sent_as(OrderLeg::Stop));
            reads.stop_sent_as(&sol, &id).await.expect("a read");
            assert_eq!(venue.asked.load(Ordering::SeqCst), 3);
        });
    }
}
