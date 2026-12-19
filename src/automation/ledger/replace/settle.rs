//! What settles a replacement: the venue asked about its orders, never an
//! order sent again. A request that ended with no answer is reconciled by
//! looking the new order up by its client ID and reading the original;
//! a replacement found unsettled after a restart is resumed the same way;
//! and what is left of a controlled replacement is placed once, under the
//! client ID recorded for it, handed to the connector within a lookup's
//! window of that record or not at all.

use std::time::Duration;

use rust_decimal::Decimal;
use tokio::time::Instant;
use tracing::warn;

use super::super::{ExecutionLedger, LedgerError};
use super::{Replaced, SpotReplacement, not_sent, original_of, query_of};
use crate::model::execution::{
    ExecutionScope, OperationRecord, OrderRef, SpotReplaceState, Stored,
};
use crate::model::{
    ExchangeOrder, InstrumentId, LimitOrderRequest, OrderQueryRequest, OrderStatus, Shortfall,
    Side, SpotClientOrderId, Symbol, SymbolRules,
};
use crate::ports::{ExchangeErrorKind, Lookup, ReplaceLeg, SignedConnectors, submit_once};

/// Whether a failure of a request that changes something leaves its outcome
/// unknown: it may have taken effect, so it is reconciled, never resent.
pub(super) fn unknowable(kind: ExchangeErrorKind) -> bool {
    matches!(
        kind,
        ExchangeErrorKind::OutcomeUnknown
            | ExchangeErrorKind::InvalidResponse
            | ExchangeErrorKind::Other
    )
}

/// A failed half's kind and what the venue said of it.
pub(super) fn refusal_of(leg: &ReplaceLeg) -> (ExchangeErrorKind, String) {
    match leg {
        ReplaceLeg::Failed { kind, message, .. } => (*kind, format!("{kind}: {message}")),
        ReplaceLeg::NotAttempted => (ExchangeErrorKind::Rejected, "not attempted".to_string()),
        ReplaceLeg::Done(_) => (ExchangeErrorKind::Other, "done".to_string()),
    }
}

/// Whether an order can fill no more.
fn closed(status: OrderStatus) -> bool {
    status.is_terminal()
}

/// `times` of `lookup`'s window, in the store's milliseconds.
fn windows_ms(lookup: Lookup, times: u64) -> i64 {
    i64::try_from(lookup.window_ms.saturating_mul(times)).unwrap_or(i64::MAX)
}

impl ExecutionLedger<'_> {
    /// The unsettled replacement of `original`, if one is under way.
    pub(super) fn unsettled_of(
        &self,
        scope: &ExecutionScope,
        instrument: &InstrumentId,
        original: &OrderRef,
    ) -> Result<Option<Stored<OperationRecord>>, LedgerError> {
        let same = |held: &OrderRef| match (held.venue_order_id(), original.venue_order_id()) {
            (Some(held), Some(asked)) => held == asked,
            _ => {
                held.client_order_id().is_some()
                    && held.client_order_id() == original.client_order_id()
            }
        };
        Ok(self
            .store
            .unsettled_replacements()?
            .into_iter()
            .find(|operation| {
                let record = &operation.record;
                record.scope() == scope
                    && record.instrument() == instrument
                    && record
                        .replacement()
                        .is_some_and(|replacement| same(replacement.original()))
            }))
    }

    /// Refuses a new order the account cannot fund
    /// ([`SymbolRules::limit_order_cost`]): what is free counts, and what
    /// is locked as well where `counting_locked`, since a cancel may
    /// release it.
    pub(super) async fn fundable(
        &self,
        signed: SignedConnectors<'_>,
        rules: &SymbolRules,
        side: Side,
        price: Decimal,
        quantity: Decimal,
        counting_locked: bool,
    ) -> Result<(), LedgerError> {
        let (asset, required) = rules
            .limit_order_cost(side, price, quantity)
            .ok_or_else(|| not_sent("the new order's worth overflows"))?;
        let balances = signed.account.account_balances().await?;
        match Shortfall::of(&balances, asset, required, counting_locked) {
            Some(short) => Err(not_sent(short.to_string())),
            None => Ok(()),
        }
    }

    /// Rejects a replacement whose request was refused whole, with the
    /// original as it stands, where it can be read.
    pub(super) async fn refuse_all(
        &self,
        signed: SignedConnectors<'_>,
        operation: Stored<OperationRecord>,
        kind: &str,
        note: String,
    ) -> Result<Replaced, LedgerError> {
        let symbol = &operation.record.instrument().symbol;
        let original = signed
            .trading
            .query_order(&query_of(symbol, original_of(&operation)?))
            .await
            .ok();
        let operation = self.reject(&operation, kind, &note)?;
        Ok(Replaced {
            operation,
            original,
            replacement: None,
            note: Some(note),
            resumed: false,
        })
    }

    /// The original once it can fill no more, read again every
    /// `lookup.pause_ms` until `lookup.window_ms` has passed; `None` where
    /// it never read so.
    pub(super) async fn settled_original(
        &self,
        signed: SignedConnectors<'_>,
        symbol: &Symbol,
        original: &OrderRef,
        lookup: Lookup,
    ) -> Result<Option<ExchangeOrder>, LedgerError> {
        let started = Instant::now();
        loop {
            if let Ok(order) = signed
                .trading
                .query_order(&query_of(symbol, original))
                .await
                && closed(order.status)
            {
                return Ok(Some(order));
            }
            if started.elapsed() >= Duration::from_millis(lookup.window_ms) {
                return Ok(None);
            }
            tokio::time::sleep(Duration::from_millis(lookup.pause_ms)).await;
        }
    }

    /// Places what is left of a controlled replacement, once, as `id`: the
    /// cancel has taken effect, and `original` is its final state.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn place_rest(
        &self,
        signed: SignedConnectors<'_>,
        ask: &SpotReplacement<'_>,
        operation: Stored<OperationRecord>,
        original: ExchangeOrder,
        side: Side,
        id: SpotClientOrderId,
        remaining: Decimal,
        lookup: Lookup,
    ) -> Result<Replaced, LedgerError> {
        let left = |operation, note: String| Replaced {
            operation,
            original: Some(original.clone()),
            replacement: None,
            note: Some(note),
            resumed: false,
        };
        let fitted = ask.rules.limit_order(side, ask.price, remaining);
        let (price, quantity) = match fitted {
            Ok(fitted) => fitted,
            Err(breach) => {
                let note = format!(
                    "the order was cancelled, and what was left to place breaks the market's \
                     rules, so nothing was placed: {}",
                    breach.worded("remaining quantity's order")
                );
                let kind = ExchangeErrorKind::RuleViolation.as_str();
                let operation = self.partially_applied(&operation, kind, &note)?;
                return Ok(left(operation, note));
            }
        };
        // The cancel has released what the original held: only what is
        // free counts now.
        match self
            .fundable(signed, ask.rules, side, price, quantity, false)
            .await
        {
            Ok(()) => {}
            Err(LedgerError::NotSent(short)) => {
                let note =
                    format!("the order was cancelled, and the new order was not placed: {short}");
                let kind = ExchangeErrorKind::InsufficientBalance.as_str();
                let operation = self.partially_applied(&operation, kind, &note)?;
                return Ok(left(operation, note));
            }
            // The venue refuses an order the account cannot fund: a check
            // that could not be made is no reason to leave the change half
            // done.
            Err(error) => warn!(
                %error,
                "the balance could not be read before the replacement's new order, so the venue \
                 alone checks it"
            ),
        }
        // The last step before the send.
        if self.too_late_to_send(&operation, lookup)? {
            let note = format!(
                "the order was cancelled, and the new order was not sent: {} s had passed since \
                 it was recorded, and a lookup could not tell one sent so late from one never \
                 placed; place what is left, {side} {quantity} at {price}, with `monitor \
                 place-order`",
                lookup.window_ms / 1_000
            );
            let operation = self.partially_applied(&operation, "not_sent", &note)?;
            return Ok(left(operation, note));
        }
        let symbol = &ask.instrument.symbol;
        let request = LimitOrderRequest {
            symbol: symbol.clone(),
            side,
            quantity,
            price,
            time_in_force: ask.time_in_force,
            new_client_order_id: Some(id.to_string()),
        };
        let placed = submit_once(
            signed.trading,
            symbol,
            id.as_str(),
            lookup,
            signed.trading.submit_limit_order(&request),
        )
        .await;
        match placed {
            Ok(placed) => {
                let operation = self.accept(&operation, Some(&placed))?;
                Ok(Replaced {
                    operation,
                    original: Some(original),
                    replacement: Some(placed),
                    note: None,
                    resumed: false,
                })
            }
            Err(error) if unknowable(error.kind()) => {
                let operation = self.mark_unknown(&operation)?;
                Ok(left(
                    operation,
                    format!(
                        "the order was cancelled, and what became of the new order is unknown: \
                         {error}"
                    ),
                ))
            }
            Err(error) => {
                let note = format!(
                    "the order was cancelled, and the venue refused the new order: {error}"
                );
                let operation = self.partially_applied(&operation, error.kind().as_str(), &note)?;
                Ok(left(operation, note))
            }
        }
    }

    /// Settles a replacement whose request ended with no answer, in the
    /// command that sent it: the new order is looked up by its client ID
    /// until `lookup`'s window has passed, then the original is read.
    /// Nothing is sent.
    pub(super) async fn reconcile(
        &self,
        signed: SignedConnectors<'_>,
        operation: Stored<OperationRecord>,
        lookup: Lookup,
    ) -> Result<Replaced, LedgerError> {
        let started = Instant::now();
        loop {
            let waited = started.elapsed() >= Duration::from_millis(lookup.window_ms);
            let resumed = self.look(signed, &operation, waited).await?;
            if waited
                || resumed.operation.record.replacement().map(|r| r.state())
                    != Some(SpotReplaceState::OutcomeUnknown)
            {
                return Ok(resumed);
            }
            tokio::time::sleep(Duration::from_millis(lookup.pause_ms)).await;
        }
    }

    /// Settles a replacement found unsettled, as a process that starts does
    /// for each, and as a second command for the same order does: its new
    /// order is looked up by the client ID recorded for it, and the
    /// original is read. Nothing is sent. Until twice `lookup`'s window
    /// has passed since the new order was recorded, an order not found
    /// proves nothing, and the replacement stays unsettled: a replacement
    /// hands its new order to the connector up to one window after
    /// recording it, and the order may reach the books one window after
    /// that, or later where the connector waited out a pause (QUA-686).
    pub async fn resume_replacement(
        &self,
        signed: SignedConnectors<'_>,
        operation: &Stored<OperationRecord>,
        lookup: Lookup,
    ) -> Result<Replaced, LedgerError> {
        let recorded_ms = self.recorded_ms(operation)?;
        let waited = recorded_ms.is_none_or(|recorded_ms| {
            self.clock.now_ms().saturating_sub(recorded_ms) >= windows_ms(lookup, 2)
        });
        self.look(signed, operation, waited).await
    }

    /// Whether `lookup`'s window has passed since the replacement's new
    /// order was recorded. A resume counts from that record, so an order
    /// sent so late could still be on its way when a resume takes its
    /// absence for proof that it was never placed: it is not sent.
    pub(super) fn too_late_to_send(
        &self,
        operation: &Stored<OperationRecord>,
        lookup: Lookup,
    ) -> Result<bool, LedgerError> {
        Ok(self.recorded_ms(operation)?.is_some_and(|recorded_ms| {
            self.clock.now_ms().saturating_sub(recorded_ms) >= windows_ms(lookup, 1)
        }))
    }

    /// When the replacement's new order was recorded, where it has one.
    fn recorded_ms(&self, operation: &Stored<OperationRecord>) -> Result<Option<i64>, LedgerError> {
        let Some(replacement) = operation.record.replacement() else {
            return Ok(None);
        };
        let ordered = replacement
            .replacement()
            .filter(|named| *named != replacement.original())
            .and_then(OrderRef::client_order_id);
        let Some(id) = ordered else {
            return Ok(None);
        };
        Ok(self
            .store
            .order(operation.record.scope(), id)?
            .map(|order| order.record.recorded_at_ms()))
    }

    /// One look at the venue for a replacement: settled where what it
    /// reports proves an outcome, and left unsettled, marked unknown,
    /// where it does not. Where `waited`, a new order not found proves it
    /// was never placed.
    async fn look(
        &self,
        signed: SignedConnectors<'_>,
        operation: &Stored<OperationRecord>,
        waited: bool,
    ) -> Result<Replaced, LedgerError> {
        let replacement = operation
            .record
            .replacement()
            .ok_or_else(|| not_sent("the operation is no replacement"))?;
        let state = replacement.state();
        let symbol = &operation.record.instrument().symbol;
        if state.is_terminal() {
            return Ok(Replaced {
                operation: operation.clone(),
                original: None,
                replacement: None,
                note: None,
                resumed: false,
            });
        }
        let original = replacement.original().clone();
        let unknown = |ledger: &Self, note: String| -> Result<Replaced, LedgerError> {
            Ok(Replaced {
                operation: ledger.mark_unknown(operation)?,
                original: None,
                replacement: None,
                note: Some(note),
                resumed: false,
            })
        };
        let new_order = replacement
            .replacement()
            .filter(|named| **named != original)
            .and_then(OrderRef::client_order_id)
            .map(str::to_string);
        if replacement.replacement().is_none() {
            // Nothing was named, so nothing was sent.
            let note = "the replacement stopped before anything was sent for it".to_string();
            let operation = self.reject(operation, "not_sent", &note)?;
            return Ok(Replaced {
                operation,
                original: None,
                replacement: None,
                note: Some(note),
                resumed: false,
            });
        }
        if let Some(id) = &new_order {
            let query = OrderQueryRequest {
                symbol: symbol.clone(),
                order_id: None,
                client_order_id: Some(id.clone()),
            };
            match signed.trading.query_order(&query).await {
                Ok(placed) => {
                    let operation = self.accept(operation, Some(&placed))?;
                    return Ok(Replaced {
                        operation,
                        original: None,
                        replacement: Some(placed),
                        note: None,
                        resumed: false,
                    });
                }
                Err(error) if error.kind() != ExchangeErrorKind::UnknownOrder => {
                    return unknown(
                        self,
                        format!("the new order {id} could not be looked up: {error}"),
                    );
                }
                Err(_) if !waited => {
                    return unknown(
                        self,
                        format!(
                            "the new order {id} is not found yet, which proves nothing so soon \
                             after it was sent: resume the replacement later"
                        ),
                    );
                }
                Err(_) => {}
            }
        }
        let read = signed
            .trading
            .query_order(&query_of(symbol, &original))
            .await;
        let original_now = match read {
            Ok(order) => order,
            Err(error) => {
                return unknown(
                    self,
                    format!("the order replaced could not be read: {error}"),
                );
            }
        };
        let status = original_now.status;
        let cancelled = matches!(status, OrderStatus::Canceled | OrderStatus::Expired);
        let (to, note) = match (&new_order, cancelled, closed(status)) {
            // A cancel-only change: the original stands, reduced to its fills.
            (None, true, _) => (SpotReplaceState::Accepted, None),
            (Some(id), true, _) => (
                SpotReplaceState::PartiallyApplied,
                Some(format!(
                    "the order is {}, and no new order {id} was ever placed; nothing rests in \
                     its place",
                    status.as_str()
                )),
            ),
            (_, false, true) => (
                SpotReplaceState::Rejected,
                Some(format!(
                    "the order {} before it could be replaced, and nothing replaced it",
                    status.as_str()
                )),
            ),
            (_, false, false) if waited => (
                SpotReplaceState::Rejected,
                Some(format!(
                    "neither half took effect: the order still rests as {}",
                    status.as_str()
                )),
            ),
            (_, false, false) => {
                return unknown(
                    self,
                    "the order still rests, which proves nothing so soon after the change was \
                     sent: resume the replacement later"
                        .to_string(),
                );
            }
        };
        let operation = match (to, &note) {
            (SpotReplaceState::Accepted, _) => self.accept(operation, None)?,
            (SpotReplaceState::PartiallyApplied, Some(note)) => {
                self.partially_applied(operation, "not_placed", note)?
            }
            (_, Some(note)) => self.reject(operation, "not_placed", note)?,
            (_, None) => self.reject(operation, "not_placed", "neither half took effect")?,
        };
        Ok(Replaced {
            operation,
            original: Some(original_now),
            replacement: None,
            note,
            resumed: false,
        })
    }
}
