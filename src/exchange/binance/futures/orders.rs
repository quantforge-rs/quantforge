//! The orders a line sends (ADR 0002 §1, §9): a market entry, the only
//! one that opens exposure; a reduce-only market close; and the cancel of
//! what is still open of an order QuantForge sent. Each is one order of
//! one-way mode, `positionSide=BOTH`, under the client ID its caller
//! recorded before the request.
//!
//! - **An answer is an acknowledgement.** `newOrderRespType=ACK` is asked
//!   for by name, so that Binance answers as it takes the order and not
//!   once the order has ended, and the answer is read for the order's name
//!   alone ([`super::order_wire`]). What filled is [`super::lookup`]'s to
//!   read back.
//! - **An entry goes in the ordinary lane, and a close in the protective
//!   one.** The shared budget takes an order of the protective lane to be
//!   one that cannot open exposure, and holds it back for nothing but
//!   Binance's own refusals: an entry sent there would take the room kept
//!   for protecting positions, and go again after a refusal it must not
//!   go again after. So each is refused in any other lane, unsent.
//! - **An entry is one request.** Binance holds the order to its rules, the
//!   account's margin and its leverage as it arrives, and what it refuses
//!   is refused for good. The entry goes a second time only where Binance
//!   refused its timestamp ([`super::super::transport`]).
//! - **A close is held to what is still held.** The position is read
//!   first: nothing is sent where it is flat or held on the other side,
//!   and no more than is still held is sent, so a close of a position that
//!   was reduced or closed meanwhile closes what is left of it, or nothing.
//!   What is sent is `reduceOnly=true`, which holds at Binance where the
//!   position moves between that reading and the order: such an order
//!   opens and reverses nothing. Where the position cannot be read, nothing
//!   is sent, and the failure says so.
//! - **An outcome that is not known is told as that.** An order whose
//!   answer is lost, or cannot be read, may stand, and so may one Binance
//!   refuses because an open order already carries its client ID: each
//!   fails as an unknown outcome, which no caller takes for a refusal, and
//!   the order is looked up by its client ID before anything else.
//!
//! Binance attaches no stop to an entry, so an entry that asks for one is
//! refused, unsent. The stops themselves are placed and read through the
//! algo order API, which arrives with ALG-763: until then the protection
//! port refuses each of them.

use async_trait::async_trait;
use tracing::warn;

use super::super::transport::{Effect, Request};
use super::client::BinanceFuturesClient;
use super::order_wire::{self, ONE_WAY};
use crate::exchange::Lane;
use crate::model::futures::{
    ClientOrderId, CloseOrder, EntryOrder, OrderAck, StopLookup, StopOrder, StopPlacement, StopRef,
    StopRequest,
};
use crate::model::{InstrumentId, Quantity, Side};
use crate::ports::futures::{EntryConnector, ProtectionConnector, StopReplaceError};
use crate::ports::{ExchangeError, ExchangeErrorKind};

/// Binance's refusal of a new order whose client ID an open order of the
/// account already carries.
const DUPLICATE_CLIENT_ORDER_ID: i64 = -4116;

fn refused(message: String) -> ExchangeError {
    ExchangeError::InvalidRequest { message }
}

fn lane_name(lane: Lane) -> &'static str {
    match lane {
        Lane::Monitoring => "monitoring",
        Lane::Ordinary => "ordinary",
        Lane::Protective => "protective",
    }
}

fn unknown(message: String) -> ExchangeError {
    ExchangeError::api(ExchangeErrorKind::OutcomeUnknown, None, message)
}

/// What an order fails with where Binance took its request and answered
/// with what cannot be read: an unknown outcome, since such an answer is
/// no refusal.
fn unread(id: &ClientOrderId, why: &str) -> ExchangeError {
    unknown(format!(
        "binance answered the order {id} with what cannot be read, so whether it was placed is \
         unknown: look the order up before anything is sent again: {why}"
    ))
}

/// What a failed placement of the order `id` fails with: Binance's own
/// refusal, but for the two answers that leave open whether an order
/// stands under the ID.
fn placement_error(id: &ClientOrderId, err: ExchangeError) -> ExchangeError {
    if let ExchangeError::Api {
        code: Some(DUPLICATE_CLIENT_ORDER_ID),
        message,
        ..
    } = &err
    {
        return unknown(format!(
            "binance already holds an open order under the client order id {id}, so this one was \
             not placed beside it: look that order up, and send nothing again under its id: \
             {message}"
        ));
    }
    if err.kind() == ExchangeErrorKind::InvalidResponse {
        return unread(id, &err.to_string());
    }
    err
}

/// What a cancel that Binance answered with what cannot be read fails
/// with: an unknown outcome, since the order may have been cancelled.
fn uncancelled(id: &ClientOrderId, why: &str) -> ExchangeError {
    unknown(format!(
        "binance answered the cancel of {id} with what cannot be read, so whether the order was \
         cancelled is unknown: look the order up: {why}"
    ))
}

/// What a failed cancel of the order `id` fails with: Binance's own
/// refusal, but for an answer that cannot be read.
fn cancel_error(id: &ClientOrderId, err: ExchangeError) -> ExchangeError {
    if err.kind() == ExchangeErrorKind::InvalidResponse {
        return uncancelled(id, &err.to_string());
    }
    err
}

/// What a close fails with where the position it would close could not be
/// read. Nothing was sent, so it fails with a kind that says nothing
/// executed, whatever kind the reading failed with: one that says the
/// request may be made again where the reading may pass, and a refusal
/// where what Binance answered cannot be read as a one-way position.
fn unsent(id: &ClientOrderId, symbol: &str, err: &ExchangeError) -> ExchangeError {
    let kind = match err.kind() {
        ExchangeErrorKind::Transport
        | ExchangeErrorKind::OutcomeUnknown
        | ExchangeErrorKind::Other => ExchangeErrorKind::Unavailable,
        ExchangeErrorKind::InvalidResponse => ExchangeErrorKind::Rejected,
        kind => kind,
    };
    ExchangeError::api(
        kind,
        None,
        format!(
            "the close {id} was not sent, since what the account holds of {symbol} could not be \
             read: {err}"
        ),
    )
}

/// One market order as it is sent.
struct Placement<'a> {
    symbol: &'a str,
    side: Side,
    quantity: Quantity,
    id: &'a ClientOrderId,
    reduce_only: bool,
}

impl BinanceFuturesClient {
    /// Sends `placement` in this line's lane, and reads the answer for the
    /// order's name alone.
    async fn place(&self, placement: Placement<'_>) -> Result<OrderAck, ExchangeError> {
        let Placement {
            symbol,
            side,
            quantity,
            id,
            reduce_only,
        } = placement;
        let mut params = vec![
            ("symbol", symbol.to_string()),
            ("side", side.as_str().to_string()),
            ("positionSide", ONE_WAY.to_string()),
            ("type", "MARKET".to_string()),
            ("quantity", quantity.value().to_string()),
        ];
        if reduce_only {
            params.push(("reduceOnly", "true".to_string()));
        }
        params.push(("newClientOrderId", id.to_string()));
        params.push(("newOrderRespType", "ACK".to_string()));
        let request = Request::signed(Effect::Order, self.line.paths.order, params).on(self.lane);
        match self.transport.send(request).await {
            Ok(answer) => order_wire::acknowledged(answer, symbol, id, self.now_ms())
                .map_err(|why| unread(id, &why)),
            Err(err) => Err(placement_error(id, err)),
        }
    }
}

#[async_trait]
impl EntryConnector for BinanceFuturesClient {
    async fn submit_entry(&self, order: &EntryOrder) -> Result<OrderAck, ExchangeError> {
        let symbol = self.symbol_of(order.instrument())?;
        let id = order.client_order_id();
        if self.lane != Lane::Ordinary {
            return Err(refused(format!(
                "an entry is sent in the ordinary lane, which leaves room for what protects a \
                 position: the entry {id} was not sent in the {} lane",
                lane_name(self.lane)
            )));
        }
        if order.attached_stop().is_some() {
            return Err(refused(format!(
                "binance attaches no stop to an entry: the entry {id} was not sent, and its stop \
                 is placed after its first fill"
            )));
        }
        self.place(Placement {
            symbol,
            side: order.side().opening_side(),
            quantity: order.quantity(),
            id,
            reduce_only: false,
        })
        .await
    }
}

/// What every stop of the protection port fails with until the algo order
/// API is carried (ALG-763).
fn stops_to_come() -> ExchangeError {
    refused(
        "binance's futures stops are placed and read through its algo order api, which this \
         build does not carry yet: nothing was sent"
            .to_string(),
    )
}

#[async_trait]
impl ProtectionConnector for BinanceFuturesClient {
    async fn submit_close(&self, order: &CloseOrder) -> Result<OrderAck, ExchangeError> {
        let instrument = order.instrument();
        let symbol = self.symbol_of(instrument)?;
        let id = order.client_order_id();
        if self.lane != Lane::Protective {
            return Err(refused(format!(
                "a close is sent in the protective lane, where no limit of QuantForge's own holds \
                 it back: the close {id} was not sent in the {} lane",
                lane_name(self.lane)
            )));
        }
        let held = self.exposure_of(instrument).await;
        let held = held.map_err(|err| unsent(id, symbol, &err))?;
        let not_sent = |why: String| {
            ExchangeError::api(
                ExchangeErrorKind::Rejected,
                None,
                format!("the close {id} was not sent: {why}"),
            )
        };
        let Some((side, size)) = held else {
            return Err(not_sent(format!("the account holds nothing of {symbol}")));
        };
        let closes = order.closes();
        if side != closes {
            return Err(not_sent(format!(
                "the account holds a {side} position of {symbol}, and the close is of a {closes} \
                 one"
            )));
        }
        let asked = order.quantity();
        let quantity = if asked.value() > size.value() {
            warn!(
                exchange = %self.line.exchange,
                symbol,
                client_order_id = %id,
                "a close of {asked} was asked for and {size} is still held: closing what is held"
            );
            size
        } else {
            asked
        };
        self.place(Placement {
            symbol,
            side: closes.closing_side(),
            quantity,
            id,
            reduce_only: true,
        })
        .await
    }

    async fn cancel_order(
        &self,
        instrument: &InstrumentId,
        client_order_id: &ClientOrderId,
    ) -> Result<(), ExchangeError> {
        let symbol = self.symbol_of(instrument)?;
        let params = vec![
            ("symbol", symbol.to_string()),
            ("origClientOrderId", client_order_id.to_string()),
        ];
        // The client ID alone names the order, and Binance lets it name a
        // later one once this one has ended: the cancel is sent once.
        let request = Request::signed(Effect::Cancel, self.line.paths.order, params)
            .on(self.lane)
            .once();
        match self.transport.send(request).await {
            Ok(answer) => order_wire::acknowledged(answer, symbol, client_order_id, self.now_ms())
                .map(|_| ())
                .map_err(|why| uncancelled(client_order_id, &why)),
            Err(err) => Err(cancel_error(client_order_id, err)),
        }
    }

    async fn place_stop(&self, _stop: &StopRequest) -> Result<StopPlacement, ExchangeError> {
        Err(stops_to_come())
    }

    async fn stops(&self, _instrument: &InstrumentId) -> Result<Vec<StopOrder>, ExchangeError> {
        Err(stops_to_come())
    }

    async fn stop(
        &self,
        _instrument: &InstrumentId,
        _stop: &StopRef,
    ) -> Result<StopLookup, ExchangeError> {
        Err(stops_to_come())
    }

    /// Nothing is sent, so the stop there was is the one that remains.
    async fn replace_stop(
        &self,
        current: &StopRef,
        _replacement: &StopRequest,
        _bridge: &StopRequest,
    ) -> Result<StopRef, StopReplaceError> {
        Err(StopReplaceError {
            remaining: vec![current.clone()],
            source: stops_to_come(),
        })
    }

    async fn cancel_stop(&self, _stop: &StopRef) -> Result<(), ExchangeError> {
        Err(stops_to_come())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> ClientOrderId {
        "qf1-k3x9p2-1-7-e1".parse().expect("a client order id")
    }

    fn unreadable() -> ExchangeError {
        ExchangeError::InvalidResponse {
            message: "failed to decode JSON body".to_string(),
        }
    }

    // Binance's status says it took the request, and what came back is no
    // JSON at all: a proxy's page, or nothing. That is no refusal, of an
    // order or of a cancel, and whoever reads it as one ends an intent
    // whose order may stand.
    #[test]
    fn an_order_or_a_cancel_answered_with_what_is_no_json_has_an_unknown_outcome() {
        for error in [
            placement_error(&id(), unreadable()),
            cancel_error(&id(), unreadable()),
        ] {
            assert_eq!(error.kind(), ExchangeErrorKind::OutcomeUnknown, "{error}");
            assert!(error.rejection(&id()).is_none(), "{error}");
            let said = error.to_string();
            assert!(said.contains("qf1-k3x9p2-1-7-e1") && said.contains("look the order up"));
        }
    }

    #[test]
    fn an_order_binance_refuses_keeps_its_kind_but_for_a_client_id_an_open_order_carries() {
        let refused = |kind, code| ExchangeError::api(kind, Some(code), "refused");
        let margin = placement_error(
            &id(),
            refused(ExchangeErrorKind::InsufficientBalance, -2019),
        );
        assert_eq!(margin.kind(), ExchangeErrorKind::InsufficientBalance);
        assert!(margin.rejection(&id()).is_some());
        // Whatever kind its line's page gives the code, or gives it none.
        for kind in [ExchangeErrorKind::Rejected, ExchangeErrorKind::Other] {
            let duplicate = placement_error(&id(), refused(kind, DUPLICATE_CLIENT_ORDER_ID));
            assert_eq!(
                duplicate.kind(),
                ExchangeErrorKind::OutcomeUnknown,
                "{kind}"
            );
            assert!(duplicate.rejection(&id()).is_none(), "{kind}");
            assert!(
                duplicate.to_string().contains(
                    "binance already holds an open order under the client order id \
                     qf1-k3x9p2-1-7-e1"
                ),
                "{duplicate}"
            );
        }
        let gone = cancel_error(&id(), refused(ExchangeErrorKind::UnknownOrder, -2011));
        assert_eq!(gone.kind(), ExchangeErrorKind::UnknownOrder);
    }
}
