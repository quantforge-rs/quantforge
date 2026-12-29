//! A route sends the orders of its own profile alone (ADR 0002 §2). Every
//! order QuantForge sends carries, in its client ID, the owner tag of the
//! profile it was recorded for. The ports a [`super::FuturesRoute`] hands
//! out are the line's own behind [`Owned`], which holds each order to the
//! tag of the route's profile before the line is asked anything: an order
//! recorded for another profile is refused, unsent, however it came to be
//! handed to this route. So an order never reaches an account by another
//! profile's way.
//!
//! A stop is held to the same tag wherever its reference carries a client ID
//! QuantForge wrote: a stop recorded for another profile is neither cancelled
//! nor replaced by this route.
//!
//! What it does not check is what a route cannot know: the store's
//! activation epoch, which the ledger holds an order to as it is recorded,
//! and whose stop one without such a client ID is, which the ledger and the
//! line say.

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

    /// Refuses a stop whose reference carries the client ID of an order
    /// recorded for another profile. One that carries no client ID of
    /// QuantForge's is not the route's to judge.
    fn own_stop(&self, stop: &StopRef) -> Result<(), ExchangeError> {
        let client_id = match stop {
            StopRef::Algo { client_id, .. } | StopRef::Order { client_id, .. } => {
                client_id.as_deref()
            }
            StopRef::Position { .. } => None,
        };
        match client_id.and_then(ClientOrderId::parse_ours) {
            Some(id) => self.own(&id),
            None => Ok(()),
        }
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

    async fn stop_sent_as(
        &self,
        instrument: &InstrumentId,
        client_order_id: &ClientOrderId,
    ) -> Result<StopLookup, ExchangeError> {
        self.port.stop_sent_as(instrument, client_order_id).await
    }

    async fn replace_stop(
        &self,
        current: &StopRef,
        replacement: &StopRequest,
        bridge: &StopRequest,
    ) -> Result<StopRef, StopReplaceError> {
        let owned = [replacement, bridge]
            .into_iter()
            .try_for_each(|stop| self.own(stop.client_order_id()))
            .and_then(|()| self.own_stop(current));
        if let Err(source) = owned {
            // Nothing was sent, so the stop there was remains.
            return Err(StopReplaceError {
                remaining: vec![current.clone()],
                source,
            });
        }
        self.port.replace_stop(current, replacement, bridge).await
    }

    async fn cancel_stop(
        &self,
        instrument: &InstrumentId,
        stop: &StopRef,
    ) -> Result<(), ExchangeError> {
        self.own_stop(stop)?;
        self.port.cancel_stop(instrument, stop).await
    }
}

#[cfg(test)]
mod tests;
