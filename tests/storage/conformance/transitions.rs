//! The order journal's steps: rows of every order lifecycle case, as the
//! lifecycle's own oracle wrote them, appended and read back by the
//! order's identity, by a market and the moment they were recorded since,
//! or as the orders of a market whose end no row holds, every decimal
//! compared as its text and every key as the oracle derived it.

use std::str::FromStr;

use quantforge::model::KeyFingerprint;
use quantforge::{
    Environment, ExchangeId, OrderIdentity, OrderRejection, OrderScope, OrderStatus, OrderSubject,
    OrderTransition, RunJournalStore, Side, StorageError, Symbol, TransitionSource, VenueAccountId,
    VenueOrderId,
};
use rust_decimal::Decimal;
use serde::Deserialize;

use super::cases::Cases;
use super::{Step, expect_refused};

/// A row of the order journal, every field as the oracle spells it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitionText {
    pub subject: SubjectText,
    pub venue_order_id: Option<String>,
    pub from: Option<String>,
    pub to: String,
    pub executed_qty: String,
    pub cumulative_quote_qty: Option<String>,
    pub average_price: Option<String>,
    pub rejection: Option<RejectionText>,
    pub source: String,
    pub venue_time_ms: Option<i64>,
    pub recorded_at_ms: i64,
    pub key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubjectText {
    pub exchange: String,
    pub environment: Option<String>,
    pub account: Option<AccountText>,
    pub run_id: Option<String>,
    pub symbol: String,
    pub side: String,
    pub order_type: String,
    pub client_order_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountText {
    pub kind: String,
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RejectionText {
    pub kind: String,
    pub code: Option<i64>,
    pub reason: String,
}

/// What names an order in a step that reads its rows.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderIdentityText {
    pub exchange: String,
    pub environment: Option<String>,
    pub account: Option<AccountText>,
    pub symbol: String,
    pub client_order_id: String,
}

/// What the orders of one market that one account placed share.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderScopeText {
    pub exchange: String,
    pub environment: Option<String>,
    pub account: Option<AccountText>,
    pub symbol: String,
}

fn exchange(name: &str) -> ExchangeId {
    ExchangeId::from_storage_name(name).unwrap_or_else(|| panic!("no exchange {name}"))
}

fn environment(name: Option<&str>) -> Option<Environment> {
    name.map(|name| {
        Environment::ALL
            .into_iter()
            .find(|environment| environment.as_str() == name)
            .unwrap_or_else(|| panic!("no environment {name}"))
    })
}

fn account(text: Option<&AccountText>) -> Option<VenueAccountId> {
    text.map(|account| match account.kind.as_str() {
        "venue" => VenueAccountId::issued(&account.id).expect("venue account"),
        "key_fingerprint" => {
            VenueAccountId::KeyFingerprint(KeyFingerprint::new(&account.id).expect("fingerprint"))
        }
        other => panic!("no account kind {other}"),
    })
}

fn account_text(account: Option<&VenueAccountId>) -> Option<AccountText> {
    account.map(|account| AccountText {
        kind: match account {
            VenueAccountId::Venue(_) => "venue",
            VenueAccountId::KeyFingerprint(_) => "key_fingerprint",
        }
        .to_string(),
        id: account.as_str().to_string(),
    })
}

fn decimal(text: &str) -> Decimal {
    Decimal::from_str(text).unwrap_or_else(|error| panic!("{text}: {error}"))
}

fn status(text: &str) -> OrderStatus {
    OrderStatus::from_str(text).expect("an order state")
}

impl OrderIdentityText {
    pub fn identity(&self) -> OrderIdentity {
        OrderIdentity {
            exchange: exchange(&self.exchange),
            environment: environment(self.environment.as_deref()),
            account: account(self.account.as_ref()),
            symbol: Symbol::new(&self.symbol).expect("symbol"),
            client_order_id: self.client_order_id.clone(),
        }
    }
}

impl OrderScopeText {
    pub fn scope(&self) -> OrderScope {
        OrderScope {
            exchange: exchange(&self.exchange),
            environment: environment(self.environment.as_deref()),
            account: account(self.account.as_ref()),
            symbol: Symbol::new(&self.symbol).expect("symbol"),
        }
    }
}

impl TransitionText {
    /// The row the text spells.
    pub fn transition(&self) -> OrderTransition {
        let subject = &self.subject;
        OrderTransition {
            subject: OrderSubject {
                exchange: exchange(&subject.exchange),
                environment: environment(subject.environment.as_deref()),
                account: account(subject.account.as_ref()),
                run_id: subject.run_id.clone(),
                symbol: Symbol::new(&subject.symbol).expect("symbol"),
                side: Side::from_str(&subject.side).expect("side"),
                order_type: subject.order_type.clone(),
                client_order_id: subject.client_order_id.clone(),
            },
            venue_order_id: self
                .venue_order_id
                .as_deref()
                .map(|id| VenueOrderId::new(id).expect("venue order id")),
            from: self.from.as_deref().map(status),
            to: status(&self.to),
            executed_qty: decimal(&self.executed_qty),
            cumulative_quote_qty: self.cumulative_quote_qty.as_deref().map(decimal),
            average_price: self.average_price.as_deref().map(decimal),
            rejection: self.rejection.as_ref().map(|rejection| OrderRejection {
                kind: rejection.kind.clone(),
                code: rejection.code,
                reason: rejection.reason.clone(),
            }),
            source: TransitionSource::from_str(&self.source).expect("source"),
            venue_time_ms: self.venue_time_ms,
            recorded_at_ms: self.recorded_at_ms,
        }
    }

    /// A row as text, every decimal as its own: what a store read back is
    /// compared as.
    pub fn of(row: &OrderTransition) -> Self {
        let subject = &row.subject;
        Self {
            subject: SubjectText {
                exchange: subject.exchange.as_str().to_string(),
                environment: subject
                    .environment
                    .map(|environment| environment.as_str().to_string()),
                account: account_text(subject.account.as_ref()),
                run_id: subject.run_id.clone(),
                symbol: subject.symbol.as_str().to_string(),
                side: subject.side.as_str().to_string(),
                order_type: subject.order_type.clone(),
                client_order_id: subject.client_order_id.clone(),
            },
            venue_order_id: row
                .venue_order_id
                .as_ref()
                .map(|id| id.as_str().to_string()),
            from: row.from.map(|from| from.as_str().to_string()),
            to: row.to.as_str().to_string(),
            executed_qty: row.executed_qty.to_string(),
            cumulative_quote_qty: row.cumulative_quote_qty.map(|quote| quote.to_string()),
            average_price: row.average_price.map(|price| price.to_string()),
            rejection: row.rejection.as_ref().map(|rejection| RejectionText {
                kind: rejection.kind.clone(),
                code: rejection.code,
                reason: rejection.reason.clone(),
            }),
            source: row.source.as_str().to_string(),
            venue_time_ms: row.venue_time_ms,
            recorded_at_ms: row.recorded_at_ms,
            key: row.key(),
        }
    }
}

impl Cases {
    pub fn transition(&self, name: &str) -> OrderTransition {
        let text = self
            .transitions
            .get(name)
            .unwrap_or_else(|| panic!("no transition named {name}"));
        let row = text.transition();
        assert_eq!(&TransitionText::of(&row), text, "{name} spelled back");
        row
    }
}

/// Holds the rows a store read to the ones named, compared as their text.
fn read(
    cases: &Cases,
    outcome: Result<Vec<OrderTransition>, StorageError>,
    expect: &[String],
    what: &str,
) {
    let found: Vec<TransitionText> = outcome
        .expect("a read of transitions")
        .iter()
        .map(TransitionText::of)
        .collect();
    let expected: Vec<TransitionText> = expect
        .iter()
        .map(|name| cases.transitions[name].clone())
        .collect();
    assert_eq!(found, expected, "{what}");
}

/// Runs an order journal step; `false` for a step of another port.
pub fn step<S: RunJournalStore + ?Sized>(cases: &Cases, store: &S, step: &Step) -> bool {
    match step {
        Step::AppendTransition { transition, expect } => {
            let appended = store
                .append_order_transition(&cases.transition(transition))
                .expect("append transition");
            assert_eq!(appended, *expect, "{transition} appended");
        }
        Step::ListTransitions {
            order,
            expect,
            refused,
        } => {
            let outcome = store.list_order_transitions(&order.identity());
            let what = format!("the rows of {}", order.client_order_id);
            match (expect, refused) {
                (Some(expect), None) => read(cases, outcome, expect, &what),
                (None, Some(refused)) => expect_refused(outcome, refused, &what),
                _ => panic!("a listing of transitions expects rows or a refusal"),
            }
        }
        Step::TransitionsSince {
            scope,
            since_ms,
            expect,
            refused,
        } => {
            let outcome = store.list_order_transitions_since(&scope.scope(), *since_ms);
            let what = format!("the rows of {scope:?} since {since_ms}");
            match (expect, refused) {
                (Some(expect), None) => read(cases, outcome, expect, &what),
                (None, Some(refused)) => expect_refused(outcome, refused, &what),
                _ => panic!("a listing of transitions expects rows or a refusal"),
            }
        }
        Step::UnsettledOrders { scope, expect } => {
            let what = format!("the unsettled orders of {scope:?}");
            read(cases, store.unsettled_orders(&scope.scope()), expect, &what);
        }
        _ => return false,
    }
    true
}
