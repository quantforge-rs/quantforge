//! A Spot replacement (ALG-766): one operation of the shared ledger,
//! numbered before anything is sent, that ties the resting limit order it
//! replaces to the order that replaces it, and moves through the parity
//! matrix's `spot_replace` states (`docs/execution-store.md`).
//!
//! - **Its identity comes first.** The operation names the original, and
//!   the new order's client ID is recorded with it, before any request; a
//!   process that dies after that finds both, and asks the venue about
//!   them before anything else ([`ExecutionLedger::resume_replacement`]).
//! - **Each half answers for itself.** An original that has filled
//!   nothing is replaced by the venue's cancel-replace, whose new order is
//!   placed only once the cancel has taken effect. An original that has
//!   filled in part, or that fills while the change is on its way, is
//!   cancelled first; its final state and fills are read back, and only
//!   what is left of the new quantity is placed, under the same client ID.
//!   Either way the new order is handed to the connector within a
//!   lookup's window of that ID's record or not at all, since a resume
//!   counts from the record; a pause the connector then waits out can
//!   still delay its send (QUA-686). A change its fills already meet
//!   cancels what is left and places nothing.
//! - **Nothing is sent twice.** A request that ends with no answer is
//!   looked up by its client ID, never sent again; a cancel that fails
//!   places nothing; and an order of an unsettled replacement is resumed,
//!   never replaced anew. Nothing promises a request reaches the venue
//!   exactly once: what cannot be proven stays `outcome_unknown`.
//!
//! The new order rests behind every order already at its price, so a
//! replacement gives up the original's place in the queue; and between a
//! controlled cancel and its new order, nothing rests at all.

mod record;
mod settle;

use rust_decimal::Decimal;

use super::{ExecutionLedger, LedgerError};
use crate::model::execution::{
    ExecutionScope, NewOperation, OperationKind, OperationRecord, OrderRef, Replacement, Stored,
};
use crate::model::{
    CancelOrderRequest, CancelReplaceRequest, ExchangeOrder, InstrumentId, LimitOrderRequest,
    OrderQueryRequest, OrderStatus, Side, SpotClientOrderId, SpotOrderLeg, Symbol, SymbolRules,
    TimeInForce,
};
use crate::ports::{Lookup, ReplaceLeg, SignedConnectors};

use self::record::NewLeg;

/// A replacement asked for: the resting limit order to replace, and the
/// limit order that takes its place.
#[derive(Clone, Copy, Debug)]
pub struct SpotReplacement<'r> {
    /// The account's own scope on a Spot product line: no profile.
    pub scope: &'r ExecutionScope,
    pub instrument: &'r InstrumentId,
    /// The order to replace, by its venue ID, its client ID or both.
    pub original: &'r OrderRef,
    /// The new limit price, fitted to the market's rules before it is sent.
    pub price: Decimal,
    /// The order's new total quantity, what the original has filled
    /// included: only what is left of it is placed.
    pub quantity: Decimal,
    pub time_in_force: TimeInForce,
    pub rules: &'r SymbolRules,
    /// What the new order's client ID is derived from, with the
    /// operation's number: the store's ID, so that two stores on one
    /// account never send one client ID for two orders.
    pub owner: &'r str,
}

/// What a replacement came to, as the ledger holds it now.
#[derive(Clone, Debug)]
pub struct Replaced {
    pub operation: Stored<OperationRecord>,
    /// The original, as the venue last reported it.
    pub original: Option<ExchangeOrder>,
    /// The order that replaced it, as the venue reported it.
    pub replacement: Option<ExchangeOrder>,
    /// What the state does not say: why the change did not take effect,
    /// or took effect in part, or what is still unknown.
    pub note: Option<String>,
    /// Whether an earlier replacement of the same order was resumed in
    /// place of the one asked for, which was not sent: the state is the
    /// earlier one's, whose terms the ledger does not keep.
    pub resumed: bool,
}

/// What the change comes to on the venue, decided from the original.
enum Plan {
    /// The original's fills already meet the new quantity: what is left of
    /// it is cancelled, and nothing is placed.
    CancelOnly,
    /// A new order for what is left of the new quantity.
    Place,
}

impl ExecutionLedger<'_> {
    /// Replaces a resting limit order as `ask` says, recording each step
    /// in the ledger before the request it leads to, and answers what it
    /// came to. An unsettled replacement of the same order is resumed
    /// instead, and nothing new is sent ([`LedgerError::NotSent`] is never
    /// its answer, and [`Replaced::resumed`] says so). An order that is not an open limit order, new amounts
    /// the market's rules refuse, and a balance that cannot fund the new
    /// order are refused before anything is recorded or sent.
    pub async fn replace_spot(
        &self,
        signed: SignedConnectors<'_>,
        ask: &SpotReplacement<'_>,
        lookup: Lookup,
    ) -> Result<Replaced, LedgerError> {
        if let Some(open) = self.unsettled_of(ask.scope, ask.instrument, ask.original)? {
            let id = open.record.id();
            let mut resumed = self.resume_replacement(signed, &open, lookup).await?;
            let said = resumed
                .note
                .take()
                .map(|note| format!("; {note}"))
                .unwrap_or_default();
            resumed.note = Some(format!(
                "operation {id} was already replacing this order, so it was resumed and nothing \
                 new was sent{said}"
            ));
            resumed.resumed = true;
            return Ok(resumed);
        }
        let symbol = &ask.instrument.symbol;
        let original = signed
            .trading
            .query_order(&query_of(symbol, ask.original))
            .await?;
        let (side, executed) = replaceable(&original)?;
        let remaining = ask
            .quantity
            .checked_sub(executed)
            .ok_or_else(|| not_sent("the new quantity less the fills overflows"))?;
        let plan = if remaining <= Decimal::ZERO {
            Plan::CancelOnly
        } else {
            let (price, quantity) = ask
                .rules
                .limit_order(side, ask.price, remaining)
                .map_err(|breach| not_sent(breach.worded("replacement")))?;
            // The cancel may release what the original holds: all of it
            // counts as available here, and the venue has the last word.
            self.fundable(signed, ask.rules, side, price, quantity, true)
                .await?;
            Plan::Place
        };

        let original_ref =
            OrderRef::new(original.client_order_id.clone(), original.order_id.clone())?;
        let operation = self.store.begin_operation(
            &NewOperation {
                scope: ask.scope.clone(),
                kind: OperationKind::SpotReplace,
                key: None,
                instrument: ask.instrument.clone(),
                signal: None,
                cycle: None,
                replacement: Some(Replacement::of(original_ref.clone())),
            },
            self.clock.now_ms(),
        )?;
        match plan {
            Plan::CancelOnly => {
                let operation = self.record_leg(&operation, NewLeg::CancelOnly)?;
                self.cancel_then_new(signed, ask, operation, side, None, lookup)
                    .await
            }
            Plan::Place => {
                let id = SpotClientOrderId::new(
                    SpotOrderLeg::Replacement,
                    ask.owner,
                    operation.record.id().get(),
                );
                let operation = self.record_leg(&operation, NewLeg::Order(id.as_str()))?;
                let native = executed.is_zero()
                    && original.status == OrderStatus::New
                    && signed.trading.capabilities().orders.cancel_replace;
                if native {
                    self.native(signed, ask, operation, side, id, lookup).await
                } else {
                    self.cancel_then_new(signed, ask, operation, side, Some(id), lookup)
                        .await
                }
            }
        }
    }

    /// The venue's own cancel-replace, for an original that has filled
    /// nothing: each half as it answered. A cancel refused because the
    /// original has filled in part since is followed by the controlled
    /// path; any other failed cancel places nothing. Nothing is sent once a
    /// window has passed since the new order was recorded.
    async fn native(
        &self,
        signed: SignedConnectors<'_>,
        ask: &SpotReplacement<'_>,
        operation: Stored<OperationRecord>,
        side: Side,
        id: SpotClientOrderId,
        lookup: Lookup,
    ) -> Result<Replaced, LedgerError> {
        let symbol = &ask.instrument.symbol;
        let (price, quantity) = ask
            .rules
            .limit_order(side, ask.price, ask.quantity)
            .map_err(|breach| not_sent(breach.worded("replacement")))?;
        let request = CancelReplaceRequest {
            cancel: cancel_of(symbol, original_of(&operation)?),
            replacement: LimitOrderRequest {
                symbol: symbol.clone(),
                side,
                quantity,
                price,
                time_in_force: ask.time_in_force,
                new_client_order_id: Some(id.to_string()),
            },
        };
        // The last step before the send: its new order is handed over
        // within a window of its record, or nothing is.
        if self.too_late_to_send(&operation, lookup)? {
            let note = format!(
                "nothing was sent: {} s had passed since the new order was recorded, and a \
                 lookup could not tell one sent so late from one never placed; run the command \
                 again",
                lookup.window_ms / 1_000
            );
            let operation = self.reject(&operation, "not_sent", &note)?;
            return Ok(Replaced {
                operation,
                original: None,
                replacement: None,
                note: Some(note),
                resumed: false,
            });
        }
        let outcome = match signed.trading.cancel_replace_order(&request).await {
            Ok(outcome) => outcome,
            Err(error) if settle::unknowable(error.kind()) => {
                let operation = self.mark_unknown(&operation)?;
                return self.reconcile(signed, operation, lookup).await;
            }
            Err(error) => {
                let note = format!("the venue refused the cancel-replace whole: {error}");
                return self
                    .refuse_all(signed, operation, error.kind().as_str(), note)
                    .await;
            }
        };
        match (&outcome.cancel, &outcome.new_order) {
            (ReplaceLeg::Done(cancelled), ReplaceLeg::Done(placed)) => {
                let operation = self.accept(&operation, Some(placed))?;
                Ok(Replaced {
                    operation,
                    original: Some(cancelled.as_ref().clone()),
                    replacement: Some(placed.as_ref().clone()),
                    note: None,
                    resumed: false,
                })
            }
            (ReplaceLeg::Done(cancelled), ReplaceLeg::Failed { kind, message, .. }) => {
                let note = format!(
                    "the order was cancelled, and the venue refused the new order ({kind}: \
                     {message}); nothing rests in its place"
                );
                let operation = self.partially_applied(&operation, kind.as_str(), &note)?;
                Ok(Replaced {
                    operation,
                    original: Some(cancelled.as_ref().clone()),
                    replacement: None,
                    note: Some(note),
                    resumed: false,
                })
            }
            (_, ReplaceLeg::Done(placed)) => {
                // Not under STOP_ON_FAILURE; told all the same.
                let note = "the new order was placed and the cancel failed: both orders may rest"
                    .to_string();
                let operation = self.partially_applied_with(&operation, placed, &note)?;
                Ok(Replaced {
                    operation,
                    original: None,
                    replacement: Some(placed.as_ref().clone()),
                    note: Some(note),
                    resumed: false,
                })
            }
            (cancel, _) => {
                let original = signed
                    .trading
                    .query_order(&query_of(symbol, original_of(&operation)?))
                    .await?;
                if original.status == OrderStatus::PartiallyFilled {
                    return self
                        .cancel_then_new(signed, ask, operation, side, Some(id), lookup)
                        .await;
                }
                let (kind, said) = settle::refusal_of(cancel);
                let note = format!(
                    "the cancel failed ({said}), so no new order was placed; the order is {}",
                    original.status.as_str()
                );
                let operation = self.reject(&operation, kind.as_str(), &note)?;
                Ok(Replaced {
                    operation,
                    original: Some(original),
                    replacement: None,
                    note: Some(note),
                    resumed: false,
                })
            }
        }
    }

    /// The controlled path: the original cancelled, its final state and
    /// fills read back, and only what is left of the new quantity placed,
    /// as `id`. Without `id`, the change was met by fills and nothing is
    /// placed. A cancel that fails, or whose outcome is unknown, places
    /// nothing.
    async fn cancel_then_new(
        &self,
        signed: SignedConnectors<'_>,
        ask: &SpotReplacement<'_>,
        operation: Stored<OperationRecord>,
        side: Side,
        id: Option<SpotClientOrderId>,
        lookup: Lookup,
    ) -> Result<Replaced, LedgerError> {
        let symbol = &ask.instrument.symbol;
        let original_ref = original_of(&operation)?.clone();
        match signed
            .trading
            .cancel_order(&cancel_of(symbol, &original_ref))
            .await
        {
            Ok(_) => {}
            Err(error) if settle::unknowable(error.kind()) => {
                let operation = self.mark_unknown(&operation)?;
                return self.reconcile(signed, operation, lookup).await;
            }
            Err(error) => {
                let note = format!("the cancel failed ({error}), so no new order was placed");
                return self
                    .refuse_all(signed, operation, error.kind().as_str(), note)
                    .await;
            }
        }
        let Some(original) = self
            .settled_original(signed, symbol, &original_ref, lookup)
            .await?
        else {
            let operation = self.mark_unknown(&operation)?;
            return Ok(Replaced {
                operation,
                original: None,
                replacement: None,
                note: Some(
                    "the order was cancelled, and its final state could not be read back, so \
                     nothing was placed yet: resume the replacement to settle it"
                        .to_string(),
                ),
                resumed: false,
            });
        };
        // The cancel has taken effect: what is left to place, where it
        // cannot be told, is never guessed at, and nothing is placed.
        let remaining = match original.executed_qty {
            Some(executed) => ask
                .quantity
                .checked_sub(executed)
                .ok_or("the new quantity less its fills overflows"),
            None => Err("the venue did not report what it filled"),
        };
        match (id, remaining) {
            (Some(id), Ok(remaining)) if remaining > Decimal::ZERO => {
                self.place_rest(
                    signed, ask, operation, original, side, id, remaining, lookup,
                )
                .await
            }
            (Some(_), Err(why)) => {
                let note =
                    format!("the order was cancelled, and {why}, so no new order was placed");
                let operation = self.partially_applied(&operation, "not_placed", &note)?;
                Ok(Replaced {
                    operation,
                    original: Some(original),
                    replacement: None,
                    note: Some(note),
                    resumed: false,
                })
            }
            _ => {
                let operation = self.accept_filled(&operation)?;
                let fills = original
                    .executed_qty
                    .map_or_else(String::new, |executed| format!(", {executed},"));
                Ok(Replaced {
                    operation,
                    original: Some(original),
                    replacement: None,
                    note: Some(format!(
                        "the order's fills{fills} meet the new quantity: what was left of it \
                         was cancelled, and nothing was placed"
                    )),
                    resumed: false,
                })
            }
        }
    }
}

/// An order's side and fills, where it is an open limit order: what a
/// replacement starts from.
fn replaceable(original: &ExchangeOrder) -> Result<(Side, Decimal), LedgerError> {
    let name = original
        .order_id
        .as_ref()
        .map(|id| id.as_str().to_string())
        .or_else(|| original.client_order_id.clone())
        .unwrap_or_default();
    if !matches!(
        original.status,
        OrderStatus::New | OrderStatus::PartiallyFilled
    ) {
        return Err(not_sent(format!(
            "order {name} is {}, so there is nothing to replace",
            original.status.as_str()
        )));
    }
    if !original.order_type.eq_ignore_ascii_case("LIMIT") {
        return Err(not_sent(format!(
            "order {name} is a {} order, and only a limit order is replaced",
            original.order_type
        )));
    }
    let executed = original.executed_qty.ok_or_else(|| {
        not_sent(format!(
            "the venue did not report what order {name} has filled"
        ))
    })?;
    Ok((original.side, executed))
}

fn not_sent(reason: impl Into<String>) -> LedgerError {
    LedgerError::NotSent(reason.into())
}

/// The original the operation names.
fn original_of(operation: &Stored<OperationRecord>) -> Result<&OrderRef, LedgerError> {
    operation
        .record
        .replacement()
        .map(Replacement::original)
        .ok_or_else(|| {
            LedgerError::Model(crate::model::ModelError::InvalidRecord {
                record: "ledger write",
                reason: format!(
                    "operation {} replaces nothing, and is no replacement",
                    operation.record.id()
                ),
            })
        })
}

/// A lookup of `order` on `symbol`, by every ID it is known by.
fn query_of(symbol: &Symbol, order: &OrderRef) -> OrderQueryRequest {
    OrderQueryRequest {
        symbol: symbol.clone(),
        order_id: order.venue_order_id().cloned(),
        client_order_id: order.client_order_id().map(str::to_string),
    }
}

/// A cancel of `order` on `symbol`, by every ID it is known by.
fn cancel_of(symbol: &Symbol, order: &OrderRef) -> CancelOrderRequest {
    CancelOrderRequest {
        symbol: symbol.clone(),
        order_id: order.venue_order_id().cloned(),
        client_order_id: order.client_order_id().map(str::to_string),
    }
}
