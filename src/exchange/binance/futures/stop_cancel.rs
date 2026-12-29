//! Cancelling a stop (ADR 0002 §7, §8). A cancel is cleanup, and cleanup
//! never takes protection from what remains.
//!
//! - **Only a stop QuantForge placed.** It is named by the client ID
//!   QuantForge wrote for it, a stop's or a bridge's, and a reference that
//!   carries none, or anyone else's, is refused, unsent. Every stop of a
//!   symbol at once is never cancelled: Binance has a request for that, and
//!   it would take the operator's stops as well.
//! - **In the protective lane alone**, as a stop is placed: what a cancel is
//!   decided on is read from Binance each time, and a monitor's read may be
//!   the answer another was given a moment before. In any other lane the
//!   cancel is refused, unasked.
//! - **The stop is read first**, by that client ID, and held to the number
//!   its reference names: one that is no longer open is no stop to cancel,
//!   and nothing is sent for it.
//! - **Then the position.** Where it is flat, or held on the other side, the
//!   stop protects nothing, and is cancelled. Where it is still held on the
//!   side the stop closes, the open stops are read, and the stop is
//!   cancelled only while another of them, anyone's, is active and covers
//!   all of what is held ([`CoveredStop`]). A position's only stop stays.
//!   Another stop is one under another number and under another client ID:
//!   a row that shares either with the stop to be cancelled covers nothing.
//! - **The cancel goes once.** Its answer names the stop, and one that names
//!   another, or cannot be read, leaves open whether this one was cancelled.
//!
//! The checks and the cancel are separate requests: Binance has none that
//! cancels a stop only while another covers its position. A stop that its
//! operator cancels between the two is not seen. Where a reading fails,
//! nothing is sent, and the failure says that nothing was done, whatever
//! kind the reading failed with.

use super::super::transport::{Effect, Request};
use super::client::BinanceFuturesClient;
use super::orders::{lane_name, refused, unknown};
use super::stop_wire;
use super::stops::{By, same_stop, unread_first};
use crate::exchange::Lane;
use crate::model::futures::{ClientOrderId, CoveredStop, OrderLeg, StopRef, StopStatus};
use crate::model::{InstrumentId, VenueAlgoId};
use crate::ports::futures::AccountStateConnector;
use crate::ports::{ExchangeError, ExchangeErrorKind};

/// What a cancel that Binance answered with what cannot be read fails with:
/// an unknown outcome, since the stop may have been cancelled.
fn uncancelled(id: &str, why: &str) -> ExchangeError {
    unknown(format!(
        "binance answered the cancel of the stop {id} with what cannot be read, so whether the \
         stop was cancelled is unknown: read the stop back: {why}"
    ))
}

/// What a failed cancel of the stop `id` fails with: Binance's own refusal,
/// but for an answer that cannot be read.
fn cancel_error(id: &str, err: ExchangeError) -> ExchangeError {
    if err.kind() == ExchangeErrorKind::InvalidResponse {
        return uncancelled(id, &err.to_string());
    }
    err
}

/// What a cancel fails with where `what`, which it is decided on, could not
/// be read.
fn uncancelled_unread(id: &str, what: &str, err: &ExchangeError) -> ExchangeError {
    let said = format!("the stop {id} was not cancelled, since {what} could not be read");
    unread_first(said, err)
}

/// A cancel that was not sent, for a reason that is no failure of a
/// request: Binance was read, and what it holds does not allow the cancel.
fn not_cancelled(message: String) -> ExchangeError {
    ExchangeError::api(ExchangeErrorKind::Rejected, None, message)
}

/// Whether `other`, a stop of the open list, is another than the one a
/// cancel names by the client ID `id`, which Binance holds as `number`: one
/// under another number and under another client ID. A row that shares
/// either covers nothing here: under the same number it is the stop to be
/// cancelled, and under the same client ID the cancel may take it instead,
/// since it names its stop by that ID alone.
fn another(other: &StopRef, id: &str, number: &VenueAlgoId) -> bool {
    match other {
        StopRef::Algo { algo_id, client_id } => {
            algo_id != number && client_id.as_deref() != Some(id)
        }
        _ => false,
    }
}

/// The client ID and Binance's number of a stop QuantForge placed, which
/// `stop` must be: an algo order under a stop's or a bridge's ID of
/// QuantForge's own.
pub(super) fn own(stop: &StopRef) -> Result<(&str, &VenueAlgoId), ExchangeError> {
    let StopRef::Algo {
        algo_id,
        client_id: Some(id),
    } = stop
    else {
        return Err(refused(format!(
            "QuantForge places a stop on binance as an algo order under a client order id of its \
             own, and {stop:?} names none: it is not QuantForge's to cancel, and nothing was sent"
        )));
    };
    let ours = ClientOrderId::parse_ours(id)
        .is_some_and(|id| matches!(id.leg(), OrderLeg::Stop | OrderLeg::Bridge));
    if !ours {
        return Err(refused(format!(
            "the stop {id} carries no client order id QuantForge wrote for a stop: it is not \
             QuantForge's to cancel, and nothing was sent"
        )));
    }
    Ok((id, algo_id))
}

impl BinanceFuturesClient {
    /// Cancels `stop`, which QuantForge placed on `instrument`, unless that
    /// would take the last protection from a position still held.
    pub(super) async fn cancel_own_stop(
        &self,
        instrument: &InstrumentId,
        stop: &StopRef,
    ) -> Result<(), ExchangeError> {
        let symbol = self.symbol_of(instrument)?;
        let (id, number) = own(stop)?;
        if self.lane != Lane::Protective {
            return Err(refused(format!(
                "a stop is cancelled in the protective lane, where the position and the stops it \
                 is decided on are read from binance each time: the stop {id} was not cancelled \
                 in the {} lane",
                lane_name(self.lane)
            )));
        }
        let no_longer = |how: &str| {
            let message = format!("binance holds no open stop under {id}: {how}");
            ExchangeError::api(ExchangeErrorKind::UnknownOrder, None, message)
        };
        let found = self.held(instrument, By::ClientId(id)).await;
        let found = found.map_err(|err| uncancelled_unread(id, "the stop", &err))?;
        let Some(found) = found else {
            return Err(no_longer("it knows none"));
        };
        if !same_stop(&found.stop, stop) {
            return Err(not_cancelled(format!(
                "binance holds {:?} where {stop:?} was to be cancelled: nothing was sent",
                found.stop
            )));
        }
        if found.status != StopStatus::Active {
            return Err(no_longer(&format!("it has ended as {:?}", found.status)));
        }
        let position = self.position(instrument).await;
        let position = position.map_err(|err| uncancelled_unread(id, "the position", &err))?;
        if let Some(exposure) = position
            .exposure
            .filter(|held| !held.size.is_zero() && held.side == found.position_side)
        {
            let others = self.open_stops(instrument).await;
            let others = others.map_err(|err| uncancelled_unread(id, "the other stops", &err))?;
            let covered = others.iter().any(|other| {
                another(&other.stop, id, number) && CoveredStop::operators(other, &position).is_ok()
            });
            if !covered {
                return Err(not_cancelled(format!(
                    "the stop {id} was not cancelled: no other stop covers the {} position of {} \
                     {symbol}, and a cancel takes no protection from what is still held",
                    exposure.side, exposure.size
                )));
            }
        }
        self.cancel_named(id, number).await
    }

    /// Sends the cancel of the stop Binance holds as `number` under the
    /// client ID `id`, once, and reads the answer for the stop's name.
    pub(super) async fn cancel_named(
        &self,
        id: &str,
        number: &VenueAlgoId,
    ) -> Result<(), ExchangeError> {
        let params = vec![("clientAlgoId", id.to_string())];
        let request = Request::signed(Effect::Cancel, self.line.paths.stop, params)
            .on(self.lane)
            .once();
        match self.transport.send(request).await {
            Ok(answer) => {
                stop_wire::cancelled(answer, id, number).map_err(|why| uncancelled(id, &why))
            }
            Err(err) => Err(cancel_error(id, err)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::VenueOrderId;

    fn held_as(client_id: Option<&str>) -> StopRef {
        StopRef::Algo {
            algo_id: VenueAlgoId::new("2146760").expect("an algo id"),
            client_id: client_id.map(str::to_string),
        }
    }

    // Binance's status says it took the cancel, and what came back is no
    // JSON at all: that is no refusal, and the stop may be gone.
    #[test]
    fn a_cancel_answered_with_what_is_no_json_has_an_unknown_outcome() {
        let unreadable = ExchangeError::InvalidResponse {
            message: "failed to decode JSON body".to_string(),
        };
        let error = cancel_error("qf1-k3x9p2-1-k-s1", unreadable);
        assert_eq!(error.kind(), ExchangeErrorKind::OutcomeUnknown, "{error}");
        let said = error.to_string();
        assert!(said.contains("qf1-k3x9p2-1-k-s1") && said.contains("read the stop back"));
        let gone = ExchangeError::api(ExchangeErrorKind::UnknownOrder, Some(-2011), "gone");
        assert_eq!(
            cancel_error("qf1-k3x9p2-1-k-s1", gone).kind(),
            ExchangeErrorKind::UnknownOrder
        );
    }

    // Only an algo order under a stop's or a bridge's client ID of
    // QuantForge's own is its to cancel: the layout says so, not a prefix.
    #[test]
    fn a_stop_is_quantforges_to_cancel_only_under_a_stop_id_it_wrote() {
        for ours in ["qf1-k3x9p2-1-k-s1", "qf1-k3x9p2-1-k-b1"] {
            let stop = held_as(Some(ours));
            let (id, number) = own(&stop).expect("a stop of its own");
            assert_eq!((id, number.as_str()), (ours, "2146760"));
        }
        let ordinary = StopRef::Order {
            order_id: VenueOrderId::new("8389765519").expect("an order id"),
            client_id: Some("qf1-k3x9p2-1-k-s1".to_string()),
        };
        for theirs in [
            held_as(None),
            held_as(Some("web_Zr8pQ1x7")),
            held_as(Some("qf1-k3x9p2-1-k-e1")),
            held_as(Some("qf1-k3x9p2-1-k-c1")),
            held_as(Some("qf1-K3X9P2-1-k-s1")),
            held_as(Some("qf1-k3x9p2-1-k-s1-x")),
            ordinary,
        ] {
            let error = own(&theirs).expect_err("no stop of its own");
            assert_eq!(
                error.kind(),
                ExchangeErrorKind::InvalidRequest,
                "{theirs:?}"
            );
            assert!(error.to_string().ends_with("nothing was sent"), "{error}");
        }
    }
}
