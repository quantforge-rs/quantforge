//! Replacing a position's stop (ADR 0002 §7). An algo order that has not
//! triggered cannot be changed, and no page says whether Binance takes a
//! second close-all stop beside the first, so a replacement bridges, and
//! never leaves the position bare: a stop stands at every moment of it.
//!
//! That is not the same as covering all of the position at every moment.
//! Each reading is of its own moment, and the steps are separate requests,
//! which Binance does not make one. A position that grows after the bridge
//! was read back, and before the new stop is, is covered for the quantity
//! the bridge was placed for alone until the new stop, which closes all of
//! it, is in place.
//!
//! 1. **The stop to be replaced is read.** Its cancel names it by a client
//!    ID alone, and the answer to a cancel names no symbol, so only the stop
//!    read back says whose it is: it must be one of the replacement's own
//!    instrument and side, and still wait. One that no longer waits is not
//!    replaced, and nothing is placed for it: one that has ended is not in
//!    place, and one that has triggered stays listed, since the order it
//!    became still works.
//! 2. **The bridge is placed:** a reduce-only stop for the quantity its
//!    caller read the position to hold.
//! 3. **The bridge is read back**, and so is the position: the bridge must
//!    be active, as it was asked for, and cover all that the account holds
//!    by then. A position that grew meanwhile is not covered, and the
//!    replacement ends here, with the old stop in place.
//! 4. **The old stop is cancelled,** only now.
//! 5. **The new stop is placed:** the close-all stop of the position.
//! 6. **The new stop is read back**, with the position, as the bridge was.
//! 7. **The bridge is cancelled,** only now.
//!
//! Nothing is asked before the three are known to be one replacement: the
//! two requests are of one instrument and side, a close-all and a quantity,
//! each under a client ID other than the old stop's, and each a stop that
//! can be placed at all ([`BinanceFuturesClient::placeable`]). A new stop
//! that could never be placed would otherwise be found out only once the
//! old one was cancelled.
//!
//! Each step is taken once, and the sequence is the whole of it: none
//! waits on another. A cancel is sent once, where a placement or a read
//! that Binance says it did not carry out goes again as any other does. A
//! step that fails ends the sequence, and nothing more is sent, a cancel
//! least of all: the stops in place stay, the error lists them, and
//! protection failure handling takes over (ADR 0002 §8). A stop the price
//! has crossed ends it as a refusal does: the repair that follows places
//! the stop again, and is told so.
//!
//! What a failure's kind says: a reading that fails, or cannot be read,
//! says that nothing was done, whatever kind it failed with, so a failure
//! that is no rejection ([`ExchangeError::rejection`]) is of a request that
//! may have been carried out. A stop whose cancel has such an outcome is
//! listed, since it may stand. One whose placement has it is not: no number
//! names it, and it is looked up by the client ID its request carried.
//!
//! What is checked of a stop read back is the shared contract's own
//! coverage ([`CoveredStop::ours`]), so a replacement and whoever calls a
//! position protected hold a stop to one rule.

use super::client::BinanceFuturesClient;
use super::orders::refused;
use super::stop_cancel::own;
use super::stops::{By, same_stop, unread_first};
use crate::model::futures::{
    CoveredStop, RecordedStop, StopLookup, StopPlacement, StopRef, StopRequest, StopScope,
    StopStatus,
};
use crate::ports::futures::{AccountStateConnector, StopReplaceError};
use crate::ports::{ExchangeError, ExchangeErrorKind};

/// A step that ended a replacement, which was no refusal of Binance's own.
fn ended(message: String) -> ExchangeError {
    ExchangeError::api(ExchangeErrorKind::Rejected, None, message)
}

/// `err` with the step it ended, its kind kept.
fn at_step(step: &str, err: ExchangeError) -> ExchangeError {
    match err {
        ExchangeError::Api {
            kind,
            code,
            message,
            ..
        } => ExchangeError::api(kind, code, format!("{step}: {message}")),
        ExchangeError::InvalidResponse { message } => ExchangeError::InvalidResponse {
            message: format!("{step}: {message}"),
        },
        ExchangeError::InvalidRequest { message } => ExchangeError::InvalidRequest {
            message: format!("{step}: {message}"),
        },
        other => other,
    }
}

impl BinanceFuturesClient {
    /// Reads `placed` back, which `asked` was acknowledged as, with the
    /// position: `Err` says why it does not count as protecting it.
    async fn verified(&self, asked: &StopRequest, placed: &StopRef) -> Result<(), ExchangeError> {
        let id = asked.client_order_id();
        let unread = |what: &str, err: ExchangeError| {
            let said = format!("the stop {id} is not verified, since {what} could not be read");
            unread_first(said, &err)
        };
        let found = self.stop_under(asked.instrument(), id).await;
        let found = match found.map_err(|err| unread("it", err))? {
            StopLookup::Found(found) => found,
            StopLookup::NotFound { .. } => {
                return Err(ended(format!(
                    "binance acknowledged the stop {id} and does not hold it when it is read back"
                )));
            }
        };
        if !same_stop(&found.stop, placed) || found.scope != asked.scope() {
            return Err(ended(format!(
                "binance holds the stop {id} as {:?}, closing {:?}, and it was acknowledged as \
                 {placed:?}, closing {:?}",
                found.stop,
                found.scope,
                asked.scope()
            )));
        }
        let position = self.position(asked.instrument()).await;
        let position = position.map_err(|err| unread("the position", err))?;
        let recorded = RecordedStop {
            trigger_price: asked.trigger_price(),
            basis: asked.basis(),
            price_protection: asked.price_protection(),
        };
        match CoveredStop::ours(&found, &position, &recorded) {
            Ok(_) => Ok(()),
            Err(gap) => Err(ended(format!(
                "the stop {id} does not protect the position as it is read back: {gap}"
            ))),
        }
    }

    /// Reads `current`, the stop sent as `id` that `replacement` is to take
    /// the place of: it must be one of the replacement's instrument and
    /// side, and still wait. `Err` lists what is in place, and nothing was
    /// sent.
    async fn waiting(
        &self,
        current: &StopRef,
        id: &str,
        replacement: &StopRequest,
    ) -> Result<(), StopReplaceError> {
        let left =
            |remaining: Vec<StopRef>, source: ExchangeError| StopReplaceError { remaining, source };
        let stays = || vec![current.clone()];
        let found = self.held(replacement.instrument(), By::ClientId(id)).await;
        let found = found.map_err(|err| {
            let said = format!("the stop {id} was not replaced, since it could not be read");
            left(stays(), unread_first(said, &err))
        })?;
        let Some(found) = found else {
            // Binance may yet come to know it: it is listed, and looked up.
            let message = format!(
                "binance holds no stop under {id}: it was not replaced, and nothing was sent"
            );
            let source = ExchangeError::api(ExchangeErrorKind::UnknownOrder, None, message);
            return Err(left(stays(), source));
        };
        if !same_stop(&found.stop, current) {
            let message = format!(
                "binance holds {:?} where {current:?} was to be replaced: nothing was sent",
                found.stop
            );
            return Err(left(stays(), ended(message)));
        }
        if found.position_side != replacement.position_side() {
            let message = format!(
                "the stop {id} closes a {} position, and its replacement a {} one: nothing was sent",
                found.position_side,
                replacement.position_side()
            );
            return Err(left(stays(), refused(message)));
        }
        if found.status != StopStatus::Active {
            // A stop that no longer waits is not replaced. One that has
            // ended is not in place; one that has triggered still works,
            // through the order it became, and stays listed.
            let remaining = match found.status {
                StopStatus::Triggered => stays(),
                _ => Vec::new(),
            };
            let message = format!(
                "binance holds no waiting stop under {id}, which it has as {:?}: it was not \
                 replaced, and nothing was sent",
                found.status
            );
            let source = ExchangeError::api(ExchangeErrorKind::UnknownOrder, None, message);
            return Err(left(remaining, source));
        }
        Ok(())
    }

    /// Places `asked`, which a price that has crossed it ends as any other
    /// refusal does.
    async fn placed(&self, asked: &StopRequest) -> Result<StopRef, ExchangeError> {
        match self.place_stop_order(asked).await? {
            StopPlacement::Placed(placed) => Ok(placed),
            StopPlacement::PriceCrossed => Err(ended(format!(
                "binance placed no stop {} at {}, which the price has already crossed",
                asked.client_order_id(),
                asked.trigger_price()
            ))),
        }
    }

    /// Replaces `current` with `replacement`, bridged by `bridge`.
    pub(super) async fn replace_stop_bridged(
        &self,
        current: &StopRef,
        replacement: &StopRequest,
        bridge: &StopRequest,
    ) -> Result<StopRef, StopReplaceError> {
        let left = |remaining: &[&StopRef], source: ExchangeError| StopReplaceError {
            remaining: remaining.iter().map(|stop| (*stop).clone()).collect(),
            source,
        };
        // Nothing is asked before all of it is known to be one replacement.
        let (old_id, old_number) = own(current).map_err(|err| left(&[current], err))?;
        let apart = replacement.instrument() == bridge.instrument()
            && replacement.position_side() == bridge.position_side()
            && replacement.scope() == StopScope::WholePosition
            && matches!(bridge.scope(), StopScope::Quantity(_));
        // A stop's request and a bridge's carry IDs of their own already.
        // Neither may be the one that names the stop to be replaced.
        let named_apart = [replacement, bridge]
            .iter()
            .all(|stop| stop.client_order_id().to_string() != old_id);
        if !apart || !named_apart {
            let message = format!(
                "a stop is replaced by a stop of the whole position, bridged by a stop for a \
                 quantity of the same position, each under a client order id of its own: \
                 {old_id} was not replaced, and nothing was sent"
            );
            return Err(left(&[current], refused(message)));
        }
        // Neither stop is one that could never be placed: no stop is cancelled
        // for one that cannot take its place.
        for stop in [bridge, replacement] {
            self.placeable(stop)
                .map_err(|err| left(&[current], at_step("the stop was not replaced", err)))?;
        }
        self.waiting(current, old_id, replacement).await?;

        let bridged = self.placed(bridge).await;
        let bridged = bridged.map_err(|err| left(&[current], at_step("the bridge", err)))?;
        if let Err(err) = self.verified(bridge, &bridged).await {
            let step = "the bridge was placed, and the stop it bridges was not cancelled";
            return Err(left(&[current, &bridged], at_step(step, err)));
        }
        if let Err(err) = self.cancel_named(old_id, old_number).await {
            let step = "the bridge is in place, and the cancel of the stop it bridges failed";
            // A stop that is no longer open is not in place: any other may be.
            let remaining: &[&StopRef] = match err.kind() {
                ExchangeErrorKind::UnknownOrder => &[&bridged],
                _ => &[current, &bridged],
            };
            return Err(left(remaining, at_step(step, err)));
        }
        let placed = self.placed(replacement).await.map_err(|err| {
            let step = "the bridge is in place, the old stop is cancelled, and the new stop";
            left(&[&bridged], at_step(step, err))
        })?;
        if let Err(err) = self.verified(replacement, &placed).await {
            let step = "the new stop was placed, and the bridge was not cancelled";
            return Err(left(&[&bridged, &placed], at_step(step, err)));
        }
        let (bridge_id, bridge_number) =
            own(&bridged).map_err(|err| left(&[&placed, &bridged], err))?;
        if let Err(err) = self.cancel_named(bridge_id, bridge_number).await {
            let step = "the new stop is in place, and the cancel of the bridge failed";
            let remaining: &[&StopRef] = match err.kind() {
                ExchangeErrorKind::UnknownOrder => &[&placed],
                _ => &[&placed, &bridged],
            };
            return Err(left(remaining, at_step(step, err)));
        }
        Ok(placed)
    }
}
