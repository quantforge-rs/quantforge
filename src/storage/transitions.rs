//! The order journal's rows as both backends' columns spell them
//! (`order_transitions`, schema 12), so that the two write and read a row
//! alike: the order's identity, the states it moved between, its totals as
//! exact decimal text with their scale, a refusal's three columns, and the
//! row's key, which keeps it once.

use std::str::FromStr;

use crate::model::{
    ExchangeId, ModelError, OrderRejection, OrderScope, OrderStatus, OrderSubject, OrderTransition,
    Side, Symbol, TransitionSource, VenueOrderId,
};
use crate::ports::StorageError;
use crate::storage::common::read_decimal;
use crate::storage::runs::{account_columns, account_from_columns, parse_environment};

/// The columns a row is written to and read from, after `seq`, in the
/// order of the DDL and of [`TransitionRow`]'s fields: a literal, so that
/// each backend's statements are whole at compile time.
macro_rules! columns {
    () => {
        "transition_key, exchange, environment, account_kind, account_id, run_id, symbol, side, \
         order_type, client_order_id, venue_order_id, from_status, status, executed_qty, \
         cumulative_quote_qty, average_price, rejection_kind, rejection_code, rejection_reason, \
         source, venue_time_ms, recorded_at_ms"
    };
}
pub(crate) use columns;

/// The states that end an order, as the `status` column spells them, for a
/// statement to look for.
macro_rules! final_states {
    () => {
        "'FILLED', 'CANCELED', 'REJECTED', 'EXPIRED'"
    };
}
pub(crate) use final_states;

/// The columns that name the orders of one market that one account placed,
/// as a read of their rows matches them: those of [`OrderScope`], each as
/// its column spells it.
#[derive(Debug)]
pub(crate) struct ScopeColumns {
    pub(crate) exchange: String,
    pub(crate) environment: Option<String>,
    pub(crate) account_kind: Option<String>,
    pub(crate) account_id: Option<String>,
    pub(crate) symbol: String,
}

impl ScopeColumns {
    pub(crate) fn of(scope: &OrderScope) -> Self {
        let (account_kind, account_id) = account_columns(scope.account.as_ref());
        Self {
            exchange: scope.exchange.as_str().to_string(),
            environment: scope
                .environment
                .map(|environment| environment.as_str().to_string()),
            account_kind: account_kind.map(str::to_string),
            account_id: account_id.map(str::to_string),
            symbol: scope.symbol.as_str().to_string(),
        }
    }
}

/// A row as its columns hold it.
#[derive(Debug)]
pub(crate) struct TransitionRow {
    pub(crate) transition_key: String,
    pub(crate) exchange: String,
    pub(crate) environment: Option<String>,
    pub(crate) account_kind: Option<String>,
    pub(crate) account_id: Option<String>,
    pub(crate) run_id: Option<String>,
    pub(crate) symbol: String,
    pub(crate) side: String,
    pub(crate) order_type: String,
    pub(crate) client_order_id: String,
    pub(crate) venue_order_id: Option<String>,
    pub(crate) from_status: Option<String>,
    pub(crate) status: String,
    pub(crate) executed_qty: String,
    pub(crate) cumulative_quote_qty: Option<String>,
    pub(crate) average_price: Option<String>,
    pub(crate) rejection_kind: Option<String>,
    pub(crate) rejection_code: Option<i64>,
    pub(crate) rejection_reason: Option<String>,
    pub(crate) source: String,
    pub(crate) venue_time_ms: Option<i64>,
    pub(crate) recorded_at_ms: i64,
}

impl TransitionRow {
    /// `transition` as its columns: each decimal as `Decimal::to_string`
    /// writes it, which keeps its scale and reads back exactly.
    pub(crate) fn of(transition: &OrderTransition) -> Self {
        let subject = &transition.subject;
        let (kind, id) = account_columns(subject.account.as_ref());
        let rejection = transition.rejection.as_ref();
        Self {
            transition_key: transition.key(),
            exchange: subject.exchange.as_str().to_string(),
            environment: subject.environment.map(|env| env.as_str().to_string()),
            account_kind: kind.map(str::to_string),
            account_id: id.map(str::to_string),
            run_id: subject.run_id.clone(),
            symbol: subject.symbol.as_str().to_string(),
            side: subject.side.as_str().to_string(),
            order_type: subject.order_type.clone(),
            client_order_id: subject.client_order_id.clone(),
            venue_order_id: transition
                .venue_order_id
                .as_ref()
                .map(|id| id.as_str().to_string()),
            from_status: transition.from.map(|status| status.as_str().to_string()),
            status: transition.to.as_str().to_string(),
            executed_qty: transition.executed_qty.to_string(),
            cumulative_quote_qty: transition.cumulative_quote_qty.map(|qty| qty.to_string()),
            average_price: transition.average_price.map(|price| price.to_string()),
            rejection_kind: rejection.map(|rejection| rejection.kind.clone()),
            rejection_code: rejection.and_then(|rejection| rejection.code),
            rejection_reason: rejection.map(|rejection| rejection.reason.clone()),
            source: transition.source.as_str().to_string(),
            venue_time_ms: transition.venue_time_ms,
            recorded_at_ms: transition.recorded_at_ms,
        }
    }

    /// The row the columns hold, or the refusal of a column no build
    /// writes: a state, a side, a source or an identifier out of its form,
    /// decimal text no `Decimal` holds exactly, or a refusal's columns
    /// apart.
    pub(crate) fn transition(self) -> Result<OrderTransition, StorageError> {
        let invalid = |error: ModelError| StorageError::InvalidArgument(error.to_string());
        let exchange = ExchangeId::from_storage_name(&self.exchange).ok_or_else(|| {
            StorageError::InvalidArgument(format!(
                "order journal row {:?} names exchange {:?}, which this build does not know",
                self.transition_key, self.exchange
            ))
        })?;
        let rejection = match (
            self.rejection_kind,
            self.rejection_code,
            self.rejection_reason,
        ) {
            (None, None, None) => None,
            (Some(kind), code, Some(reason)) => Some(OrderRejection { kind, code, reason }),
            (kind, code, reason) => {
                return Err(StorageError::InvalidArgument(format!(
                    "order journal row {:?} has a refusal of kind {kind:?}, code {code:?} and \
                     reason {reason:?}, which is not one",
                    self.transition_key
                )));
            }
        };
        let decimal = |text: Option<String>| {
            text.as_deref()
                .map(read_decimal)
                .transpose()
                .map_err(StorageError::from)
        };
        Ok(OrderTransition {
            subject: OrderSubject {
                exchange,
                environment: self
                    .environment
                    .as_deref()
                    .map(parse_environment)
                    .transpose()
                    .map_err(invalid)?,
                account: account_from_columns(
                    self.account_kind.as_deref(),
                    self.account_id.as_deref(),
                )?,
                run_id: self.run_id,
                symbol: Symbol::new(self.symbol).map_err(invalid)?,
                side: Side::from_str(&self.side).map_err(invalid)?,
                order_type: self.order_type,
                client_order_id: self.client_order_id,
            },
            venue_order_id: self
                .venue_order_id
                .map(VenueOrderId::new)
                .transpose()
                .map_err(invalid)?,
            from: self
                .from_status
                .as_deref()
                .map(OrderStatus::from_str)
                .transpose()
                .map_err(invalid)?,
            to: OrderStatus::from_str(&self.status).map_err(invalid)?,
            executed_qty: read_decimal(&self.executed_qty)?,
            cumulative_quote_qty: decimal(self.cumulative_quote_qty)?,
            average_price: decimal(self.average_price)?,
            rejection,
            source: TransitionSource::from_str(&self.source).map_err(invalid)?,
            venue_time_ms: self.venue_time_ms,
            recorded_at_ms: self.recorded_at_ms,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_states_a_statement_takes_for_an_orders_end_are_the_machines_final_ones() {
        let ends: Vec<String> = OrderStatus::ALL
            .into_iter()
            .filter(|status| status.is_terminal())
            .map(|status| format!("'{status}'"))
            .collect();
        assert_eq!(final_states!(), ends.join(", "));
    }
}
