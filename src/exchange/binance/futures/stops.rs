//! The position's stop (ADR 0002 §7), which Binance holds as a conditional
//! order of its algo order API and never as an ordinary order: the ordinary
//! endpoint refuses a stop on USDⓈ-M (−4120), and is to on COIN-M.
//!
//! - **One kind of stop.** `algoType=CONDITIONAL`, `type=STOP_MARKET`, of
//!   one-way mode, `positionSide=BOTH`, on the side that closes its
//!   position: `SELL` under a LONG and `BUY` over a SHORT.
//!   `workingType=MARK_PRICE` and `priceProtect` are sent by name, since
//!   Binance's own defaults are the last traded price and no protection.
//! - **What it closes is one of two things, never both.** The position's
//!   stop is `closePosition=true`: it closes whatever is held as it
//!   triggers, and carries neither a quantity nor `reduceOnly`, each of
//!   which Binance refuses beside it. A bridge is a `quantity` with
//!   `reduceOnly=true`, and no `closePosition`.
//! - **A stop goes in the protective lane**, as a close does, and is refused
//!   in any other, unsent: the shared budget takes an order of any other
//!   lane for an entry.
//! - **An answer is an acknowledgement**, read for the stop's name alone
//!   ([`super::stop_wire`]). Whether the stop stands, and covers its
//!   position, is read back.
//! - **A price that has crossed the trigger is final.** Binance refuses a
//!   stop that would trigger at once (−2021, −4142). That is told as the
//!   price having crossed, which sends the position to its protective
//!   close, and not as an error.
//! - **An outcome that is not known is told as that**, as an order's is: an
//!   answer that is lost or cannot be read, and Binance's refusal of a
//!   client ID that an open order already carries.
//! - **A stop is named by the client ID QuantForge wrote for it**, and
//!   anyone else's by Binance's own number. A query and a cancel take one of
//!   the two and no symbol, and each line's page says the number counts up
//!   "for each specific symbol": whether it names one order of an account is
//!   not said. An ID QuantForge wrote names one stop for good, since a store
//!   records a client order ID once. Every answer is held to the symbol, the
//!   number and the client ID, as far as the reference states them.
//! - **A cancel takes no protection from what remains**
//!   ([`super::stop_cancel`]).
//! - **A read of a stop is answered for its caller alone**, in whichever
//!   lane: protection is decided on what Binance says now.

use tracing::warn;

use super::super::transport::{Effect, Request};
use super::client::BinanceFuturesClient;
use super::order_wire::ONE_WAY;
use super::orders::{DUPLICATE_CLIENT_ORDER_ID, lane_name, refused, unknown};
use super::reads::by_symbol;
use super::stop_wire::{self, CONDITIONAL, MARK_PRICE, STOP_MARKET};
use super::wire::unreadable;
use crate::exchange::Lane;
use crate::model::futures::{
    ClientOrderId, PriceProtection, StopLookup, StopOrder, StopPlacement, StopRef, StopRequest,
    StopScope, TriggerBasis,
};
use crate::model::{InstrumentId, VenueAlgoId};
use crate::ports::{ExchangeError, ExchangeErrorKind};

/// Binance's refusals of a stop that would trigger as it is placed: the
/// price has already crossed its trigger.
const WOULD_TRIGGER: [i64; 2] = [-2021, -4142];

/// How a stop is named to Binance: by the client ID it carries, or by
/// Binance's own number for it.
#[derive(Clone, Copy, Debug)]
pub(super) enum By<'a> {
    ClientId(&'a str),
    Number(&'a VenueAlgoId),
}

/// What a stop fails with where Binance took its request and answered with
/// what cannot be read: an unknown outcome, since such an answer is no
/// refusal.
fn unread(id: &ClientOrderId, why: &str) -> ExchangeError {
    unknown(format!(
        "binance answered the stop {id} with what cannot be read, so whether it was placed is \
         unknown: look the stop up before another is placed: {why}"
    ))
}

/// What a failed placement of the stop `id` fails with: Binance's own
/// refusal, but for the two answers that leave open whether a stop stands
/// under the ID.
fn placement_error(id: &ClientOrderId, err: ExchangeError) -> ExchangeError {
    if let ExchangeError::Api {
        code: Some(DUPLICATE_CLIENT_ORDER_ID),
        message,
        ..
    } = &err
    {
        return unknown(format!(
            "binance already holds an open order under the client order id {id}, so this stop \
             was not placed beside it: look that stop up, and send nothing again under its id: \
             {message}"
        ));
    }
    if err.kind() == ExchangeErrorKind::InvalidResponse {
        return unread(id, &err.to_string());
    }
    err
}

/// Whether `found`, a stop as Binance holds it, is the one `asked` names: by
/// Binance's number, and by the client ID where the reference states one.
pub(super) fn same_stop(found: &StopRef, asked: &StopRef) -> bool {
    match (found, asked) {
        (
            StopRef::Algo {
                algo_id: held,
                client_id: carried,
            },
            StopRef::Algo { algo_id, client_id },
        ) => held == algo_id && (client_id.is_none() || client_id == carried),
        _ => false,
    }
}

/// Whether `err` is Binance's refusal of a stop the price has crossed.
fn would_trigger(err: &ExchangeError) -> bool {
    let refusal = err.kind() == ExchangeErrorKind::Rejected;
    matches!(err, ExchangeError::Api { code: Some(code), .. } if refusal && WOULD_TRIGGER.contains(code))
}

/// What a step fails with where what it is decided on could not be read,
/// and nothing was sent for it: `said`, with a kind that says nothing was
/// done, whatever kind the reading failed with. A reading's own kind could
/// say that an outcome is unknown, or that an answer cannot be read, either
/// of which would here be taken for a stop that may stand: the first is one
/// that may pass where it is asked again, and the second a refusal.
pub(super) fn unread_first(said: String, err: &ExchangeError) -> ExchangeError {
    let kind = match err.kind() {
        ExchangeErrorKind::Transport
        | ExchangeErrorKind::OutcomeUnknown
        | ExchangeErrorKind::Other => ExchangeErrorKind::Unavailable,
        ExchangeErrorKind::InvalidResponse => ExchangeErrorKind::Rejected,
        kind => kind,
    };
    ExchangeError::api(kind, None, format!("{said}: {err}"))
}

impl BinanceFuturesClient {
    /// What `stop` must be before it is sent: one of the protective lane,
    /// on the mark price, that says whether Binance protects its trigger.
    /// Answers the word `priceProtect` is sent as.
    pub(super) fn placeable(&self, stop: &StopRequest) -> Result<&'static str, ExchangeError> {
        let id = stop.client_order_id();
        if self.lane != Lane::Protective {
            return Err(refused(format!(
                "a stop is placed in the protective lane, where no limit of QuantForge's own \
                 holds it back: the stop {id} was not sent in the {} lane",
                lane_name(self.lane)
            )));
        }
        if stop.basis() != TriggerBasis::Mark {
            return Err(refused(format!(
                "a stop of QuantForge's triggers on the mark price, which is what liquidates a \
                 position: the stop {id} was not sent"
            )));
        }
        match stop.price_protection() {
            PriceProtection::Enabled => Ok("true"),
            PriceProtection::Disabled => Ok("false"),
            PriceProtection::NotApplicable => Err(refused(format!(
                "binance protects a stop's trigger or does not, and a stop says which: the stop \
                 {id} was not sent"
            ))),
        }
    }

    /// Places `stop` in this line's lane, and reads the answer for the
    /// stop's name alone.
    pub(super) async fn place_stop_order(
        &self,
        stop: &StopRequest,
    ) -> Result<StopPlacement, ExchangeError> {
        let symbol = self.symbol_of(stop.instrument())?;
        let id = stop.client_order_id();
        let protect = self.placeable(stop)?;
        let mut params = vec![
            ("algoType", CONDITIONAL.to_string()),
            ("symbol", symbol.to_string()),
            (
                "side",
                stop.position_side().closing_side().as_str().to_string(),
            ),
            ("positionSide", ONE_WAY.to_string()),
            ("type", STOP_MARKET.to_string()),
            ("triggerPrice", stop.trigger_price().to_string()),
            ("workingType", MARK_PRICE.to_string()),
            ("priceProtect", protect.to_string()),
        ];
        match stop.scope() {
            StopScope::WholePosition => params.push(("closePosition", "true".to_string())),
            StopScope::Quantity(quantity) => {
                params.push(("quantity", quantity.value().to_string()));
                params.push(("reduceOnly", "true".to_string()));
            }
        }
        params.push(("clientAlgoId", id.to_string()));
        params.push(("newOrderRespType", "ACK".to_string()));
        let request = Request::signed(Effect::Order, self.line.paths.stop, params).on(self.lane);
        match self.transport.send(request).await {
            Ok(answer) => stop_wire::placed(answer, symbol, id)
                .map(StopPlacement::Placed)
                .map_err(|why| unread(id, &why)),
            Err(err) if would_trigger(&err) => {
                warn!(
                    exchange = %self.line.exchange,
                    symbol,
                    client_order_id = %id,
                    "binance placed no stop at {}, which the price has already crossed: {err}",
                    stop.trigger_price()
                );
                Ok(StopPlacement::PriceCrossed)
            }
            Err(err) => Err(placement_error(id, err)),
        }
    }

    /// The stops among the open conditional orders of `instrument`,
    /// anyone's.
    pub(super) async fn open_stops(
        &self,
        instrument: &InstrumentId,
    ) -> Result<Vec<StopOrder>, ExchangeError> {
        let symbol = self.symbol_of(instrument)?;
        let path = self.line.paths.open_stops;
        let answer = self.signed_alone(path, by_symbol(symbol)).await?;
        let serde_json::Value::Array(rows) = answer else {
            return Err(unreadable("binance's open conditional orders are no list"));
        };
        let stops = rows
            .into_iter()
            .map(|row| stop_wire::stop(instrument, row))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(stops.into_iter().flatten().collect())
    }

    /// The stop Binance holds under `by`, which must be one of
    /// `instrument`'s, or `None` where it knows no such order.
    pub(super) async fn held(
        &self,
        instrument: &InstrumentId,
        by: By<'_>,
    ) -> Result<Option<StopOrder>, ExchangeError> {
        self.symbol_of(instrument)?;
        let (params, named) = match by {
            By::ClientId(id) => (vec![("clientAlgoId", id.to_string())], id.to_string()),
            By::Number(number) => (vec![("algoId", number.to_string())], number.to_string()),
        };
        let answer = match self.signed_alone(self.line.paths.stop, params).await {
            Ok(answer) => answer,
            Err(err) if err.kind() == ExchangeErrorKind::UnknownOrder => return Ok(None),
            Err(err) => return Err(err),
        };
        let Some(found) = stop_wire::stop(instrument, answer)? else {
            return Err(unreadable(format!(
                "binance holds {named} as a conditional order that is no stop of a position"
            )));
        };
        let StopRef::Algo { algo_id, client_id } = &found.stop else {
            return Err(unreadable(format!(
                "binance holds {named} as no algo order"
            )));
        };
        let same = match by {
            By::ClientId(id) => client_id.as_deref() == Some(id),
            By::Number(number) => algo_id == number,
        };
        if !same {
            return Err(unreadable(format!(
                "binance answered with the stop {algo_id}, and {named} was asked for"
            )));
        }
        Ok(Some(found))
    }

    /// What Binance holds of the stop sent as `id`.
    pub(super) async fn stop_under(
        &self,
        instrument: &InstrumentId,
        id: &ClientOrderId,
    ) -> Result<StopLookup, ExchangeError> {
        let found = self.held(instrument, By::ClientId(&id.to_string())).await?;
        Ok(self.looked_up(found))
    }

    /// What Binance holds of `stop`: asked by the client ID QuantForge wrote
    /// where the stop carries one, by Binance's number otherwise, and held
    /// to both.
    pub(super) async fn stop_of(
        &self,
        instrument: &InstrumentId,
        stop: &StopRef,
    ) -> Result<StopLookup, ExchangeError> {
        let StopRef::Algo { algo_id, client_id } = stop else {
            return Err(refused(format!(
                "binance holds a position's stop as an algo order, and {stop:?} names none: \
                 nothing was asked"
            )));
        };
        let ours = client_id
            .as_deref()
            .filter(|id| ClientOrderId::parse_ours(id).is_some());
        let by = ours.map_or(By::Number(algo_id), By::ClientId);
        let found = self.held(instrument, by).await?;
        if let Some(found) = found.as_ref().filter(|found| !same_stop(&found.stop, stop)) {
            return Err(unreadable(format!(
                "binance holds {:?} where {stop:?} was asked for",
                found.stop
            )));
        }
        Ok(self.looked_up(found))
    }

    fn looked_up(&self, found: Option<StopOrder>) -> StopLookup {
        match found {
            Some(stop) => StopLookup::Found(Box::new(stop)),
            None => StopLookup::NotFound {
                queried_at_ms: self.now_ms(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> ClientOrderId {
        "qf1-k3x9p2-1-k-s1".parse().expect("a client order id")
    }

    // Binance's status says it took the stop, and what came back is no JSON
    // at all. That is no refusal: whoever reads it as one places a second
    // stop beside one that may stand.
    #[test]
    fn a_stop_answered_with_what_is_no_json_has_an_unknown_outcome() {
        let unreadable = ExchangeError::InvalidResponse {
            message: "failed to decode JSON body".to_string(),
        };
        let error = placement_error(&id(), unreadable);
        assert_eq!(error.kind(), ExchangeErrorKind::OutcomeUnknown, "{error}");
        assert!(error.rejection(&id()).is_none(), "{error}");
        let said = error.to_string();
        assert!(said.contains("qf1-k3x9p2-1-k-s1") && said.contains("look the stop up"));
    }

    // A stop that would trigger at once is Binance's refusal of it, on a
    // status that refuses. The same code beside a server error proves
    // nothing of what Binance did, and is no price that has crossed.
    #[test]
    fn a_price_has_crossed_only_where_binance_refused_the_stop_for_it() {
        let refused = |kind, code| ExchangeError::api(kind, Some(code), "refused");
        for code in WOULD_TRIGGER {
            assert!(would_trigger(&refused(ExchangeErrorKind::Rejected, code)));
            let unknown = refused(ExchangeErrorKind::OutcomeUnknown, code);
            assert!(!would_trigger(&unknown), "{code}");
        }
        assert!(!would_trigger(&refused(ExchangeErrorKind::Rejected, -4045)));
        let limit = placement_error(&id(), refused(ExchangeErrorKind::Rejected, -4045));
        assert_eq!(limit.kind(), ExchangeErrorKind::Rejected);
        assert!(limit.rejection(&id()).is_some());
    }

    #[test]
    fn a_stop_is_the_one_a_reference_names_by_its_number_and_by_the_client_id_it_states() {
        let held = |number: &str, client_id: Option<&str>| StopRef::Algo {
            algo_id: VenueAlgoId::new(number).expect("an algo id"),
            client_id: client_id.map(str::to_string),
        };
        let found = held("2146760", Some("qf1-k3x9p2-1-k-s1"));
        assert!(same_stop(&found, &found));
        assert!(same_stop(&found, &held("2146760", None)));
        assert!(!same_stop(
            &found,
            &held("2146761", Some("qf1-k3x9p2-1-k-s1"))
        ));
        assert!(!same_stop(&found, &held("2146760", Some("web_Zr8pQ1x7"))));
        let position = StopRef::Position {
            instrument: serde_json::from_value(serde_json::json!({
                "exchange": "BinanceLinear", "symbol": "SOLUSDT", "settle": "USDT"
            }))
            .expect("an instrument"),
        };
        assert!(!same_stop(&found, &position) && !same_stop(&position, &position));
    }
}
