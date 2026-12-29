//! The protection port (ADR 0002 §1, §7, §8): the one futures port that can
//! only reduce. It closes a position, reduce-only, cancels what is still open
//! of an order, and holds the position's stop: placed, read back, replaced
//! without ever leaving the position bare, and cancelled only where that
//! takes no protection from what the account still holds.
//!
//! What it checks of a position, it checks as the position was read: no
//! venue makes a reading and the request after it one step. A replacement
//! and a cancel each say below what that leaves open.

use super::{ExchangeError, FuturesConnector};
#[allow(unused_imports, reason = "the documentation below names them")]
use super::{ExchangeErrorKind, FuturesCapabilities, OrderQueryConnector};
use crate::model::InstrumentId;
use crate::model::futures::{
    ClientOrderId, CloseOrder, OrderAck, StopLookup, StopOrder, StopPlacement, StopRef, StopRequest,
};
use async_trait::async_trait;
use thiserror::Error;

/// The port that can only reduce: a reduce-only close, and the position's
/// stop. Every order it sends is reduce-only, so a duplicate can never add
/// exposure.
#[async_trait]
pub trait ProtectionConnector: FuturesConnector {
    /// Sends a reduce-only market close. Like an entry, its answer is an
    /// acknowledgement only, and an unknown outcome is looked up.
    ///
    /// The close is held to what the account still holds, read from the
    /// venue just before it is sent: nothing is sent where the position is
    /// flat or held on the other side, and no more than is still held is
    /// sent, so a close of a position that was reduced or closed meanwhile
    /// closes what is left of it, or nothing. What is sent is reduce-only
    /// at the venue as well, which holds where the position moves between
    /// that reading and the order. A close that was not sent fails with an
    /// error whose [`ExchangeError::rejection`] says that nothing executed.
    async fn submit_close(&self, order: &CloseOrder) -> Result<OrderAck, ExchangeError>;

    /// Cancels what is still open of the order QuantForge sent as
    /// `client_order_id`; never an order anyone else placed. A cancel can
    /// only take away what might still fill. Its answer is an
    /// acknowledgement too: how the order ended, and what it had filled,
    /// is read back with [`OrderQueryConnector::order`]. The request goes
    /// once, whatever the venue proves of one that failed, since a venue
    /// may let the ID name a later order once this one has ended: a caller
    /// that still wants the cancel asks again.
    ///
    /// An error of kind [`ExchangeErrorKind::UnknownOrder`] says the venue
    /// holds no open order under the ID: it has ended already, or was never
    /// placed. One of kind [`ExchangeErrorKind::OutcomeUnknown`] says the
    /// cancel may stand.
    async fn cancel_order(
        &self,
        instrument: &InstrumentId,
        client_order_id: &ClientOrderId,
    ) -> Result<(), ExchangeError>;

    /// Places a stop on the mark price, which the venue holds from then
    /// on, or reports that the price has already crossed it, which is
    /// final. A stop can only close: all of its position, whatever that
    /// holds as it triggers, or the quantity a bridge covers. It is never
    /// sent to a venue's ordinary order endpoint where the venue keeps its
    /// conditional orders apart.
    ///
    /// The answer is an acknowledgement: that the venue took the stop, and
    /// the ID it gave it. It proves no protection. A position counts as
    /// protected only once its stop is read back, active and covering all
    /// of it ([`CoveredStop`](crate::model::futures::CoveredStop)).
    ///
    /// An error of kind [`ExchangeErrorKind::OutcomeUnknown`] says the stop
    /// may stand: it is looked up with [`Self::stop_sent_as`] before
    /// another is placed.
    async fn place_stop(&self, stop: &StopRequest) -> Result<StopPlacement, ExchangeError>;

    /// The instrument's stops, anyone's: its stop inventory, kept apart
    /// from ordinary open orders. Only what protects a position is one: a
    /// stop-market order that can only close. A take-profit, a stop with a
    /// limit price, a trailing stop and a conditional order that may open
    /// exposure are none, so none is ever taken for protection.
    async fn stops(&self, instrument: &InstrumentId) -> Result<Vec<StopOrder>, ExchangeError>;

    /// One stop, finished ones included: how it ended, and the order it
    /// became where it triggered, by whose ID its fills are found.
    async fn stop(
        &self,
        instrument: &InstrumentId,
        stop: &StopRef,
    ) -> Result<StopLookup, ExchangeError>;

    /// The stop QuantForge sent as `client_order_id`, finished ones
    /// included. It settles a placement whose outcome is unknown, and a
    /// stop whose identity was recorded before a request that may never
    /// have left. Where a venue's stops carry no client ID
    /// ([`FuturesCapabilities::stop_client_ids`]), it is the stop the
    /// instrument's position holds. "Not found" proves as little as it does
    /// of an order.
    async fn stop_sent_as(
        &self,
        instrument: &InstrumentId,
        client_order_id: &ClientOrderId,
    ) -> Result<StopLookup, ExchangeError>;

    /// Replaces `current` with `replacement` without ever leaving the
    /// position bare, bridging with `bridge` where the venue cannot change
    /// a stop in place.
    ///
    /// A bridged replacement is one fixed sequence, each step taken once.
    /// Nothing is asked unless both requests are stops the venue can be
    /// sent, so that no stop is cancelled for one that could never take its
    /// place. `current` is read first: it must be a stop of the
    /// replacement's own instrument and side, and still wait. The bridge is
    /// placed and read back, active, as it was asked for and covering what
    /// the account holds then; only after that is `current` cancelled.
    /// `replacement` is placed and read back the same way; only after that
    /// is the bridge cancelled. A step that fails ends the sequence: nothing
    /// more is sent, a cancel least of all. A stop the price has already
    /// crossed ends it as any refusal does.
    ///
    /// A stop stands at every moment of the sequence. Whether it covers all
    /// of the position is known as each reading found it, and the sequence
    /// is not one step at the venue: a position that grows after the bridge
    /// was read back is covered for the bridge's quantity alone until
    /// `replacement`, which closes all of it, is in place.
    ///
    /// On failure the error lists every stop known to be in place, and
    /// protection failure handling takes over. Where `current` no longer
    /// waited, nothing was placed for it: it is not listed where it had
    /// ended, and is where it had triggered, since the order it became
    /// still works. Where the error is no rejection
    /// ([`ExchangeError::rejection`]), the request the sequence ended on
    /// may have been carried out all the same. A cancel's stop is then
    /// listed, since it may stand. A placement's stop is not, since no
    /// reference names it yet: it is looked up by the client ID of its
    /// request ([`Self::stop_sent_as`]).
    async fn replace_stop(
        &self,
        current: &StopRef,
        replacement: &StopRequest,
        bridge: &StopRequest,
    ) -> Result<StopRef, StopReplaceError>;

    /// Cancels a stop QuantForge placed on `instrument`: never one the
    /// operator placed, and never protection on what remains (ADR 0002 §8).
    /// The stop is read, and then the position. Where that is flat, or held
    /// on the other side, the stop protects nothing and is cancelled. Where
    /// it is still held on the side the stop closes, the stop is cancelled
    /// only while another stop, active and covering all of it, stays in
    /// place.
    ///
    /// That is a check made before the cancel, which no venue makes one
    /// step with it: a stop that somebody else cancels between the two is
    /// not seen, another cancel of the same caller's included. A caller
    /// takes one cancel of a position's stops at a time.
    ///
    /// An error of kind [`ExchangeErrorKind::UnknownOrder`] says the venue
    /// holds no open stop under the reference: it has ended already, or the
    /// venue does not know it. The second proves as little as it does of a
    /// lookup, so a stop is taken for gone only once it is read back as
    /// ended ([`Self::stop_sent_as`]). One of kind
    /// [`ExchangeErrorKind::OutcomeUnknown`] says the cancel may stand. Any
    /// other failure says that nothing was cancelled.
    async fn cancel_stop(
        &self,
        instrument: &InstrumentId,
        stop: &StopRef,
    ) -> Result<(), ExchangeError>;
}

/// A stop replacement that stopped part-way, and the stops it left in
/// place.
#[derive(Debug, Error)]
#[error("stop replacement stopped part-way, leaving {} stops in place", .remaining.len())]
pub struct StopReplaceError {
    pub remaining: Vec<StopRef>,
    #[source]
    pub source: ExchangeError,
}
