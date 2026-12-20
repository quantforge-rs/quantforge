//! What a [`TradingConnector`] answers for a cancel-replace, half by half,
//! and [`submit_once`]: an order sent once, and looked up by its client ID
//! where its request ended with no answer, never sent again (ADR 0002 §9,
//! on Spot). [`ExchangeError::order_rejection`] tells an exchange's refusal
//! of an order, which placed nothing, from a failure that may have placed
//! it.
//!
//! An exchange answers each half of a cancel-replace on its own, and
//! neither is assumed to follow from the other: a cancel that took effect
//! may stand beside a new order that was refused, and a new order is never
//! placed where the cancel failed. Nothing here promises a request reaches
//! the exchange exactly once: a lost answer leaves an order unknown until a
//! lookup finds it, or until the time an order may take to reach the books
//! has passed without one.

use std::future::Future;
use std::time::Duration;

use tokio::time::Instant;
use tracing::warn;

use super::{ExchangeError, ExchangeErrorKind, TradingConnector};
use crate::model::{ExchangeOrder, OrderQueryRequest, OrderRejection, Symbol, TransitionSource};

/// What became of each half of a cancel-replace, as the exchange answered
/// for it.
#[derive(Clone, Debug, PartialEq)]
pub struct CancelReplaceOutcome {
    /// The cancel of the resting order.
    pub cancel: ReplaceLeg,
    /// The limit order placed in its stead.
    pub new_order: ReplaceLeg,
}

/// One half of a cancel-replace, as the exchange answered for it.
#[derive(Clone, Debug, PartialEq)]
pub enum ReplaceLeg {
    /// The half took effect: the order cancelled, or the order placed, as
    /// the exchange reported it.
    Done(Box<ExchangeOrder>),
    /// The exchange refused the half, which did nothing.
    Failed {
        kind: ExchangeErrorKind,
        code: Option<i64>,
        message: String,
    },
    /// The exchange did not try the half: a new order is not placed once
    /// its cancel failed.
    NotAttempted,
}

impl ReplaceLeg {
    /// The order the half reported, where it took effect.
    pub fn done(&self) -> Option<&ExchangeOrder> {
        match self {
            Self::Done(order) => Some(order.as_ref()),
            Self::Failed { .. } | Self::NotAttempted => None,
        }
    }
}

/// How an order whose request ended with no answer is looked for: by its
/// client ID, a lookup every `pause_ms`, until `window_ms` after its
/// request was sent. A lookup that finds no order within that window
/// proves nothing, since an order may reach the books that long after its
/// request; one after it does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lookup {
    pub window_ms: u64,
    pub pause_ms: u64,
    /// Whether only an order that can fill no more is the answer: a market
    /// order passes through `NEW` and `PARTIALLY_FILLED` on its way, where
    /// a limit order found resting is its answer.
    pub final_only: bool,
}

impl Lookup {
    /// ADR 0002 §9's propagation delay: 30 seconds, looked up every 2.
    pub const PROPAGATION: Self = Self {
        window_ms: 30_000,
        pause_ms: 2_000,
        final_only: false,
    };

    /// The same lookup, answered only by an order that can fill no more:
    /// a market order's.
    pub const fn until_final(self) -> Self {
        Self {
            final_only: true,
            ..self
        }
    }
}

/// Sends the order `submit` places, once, and answers it as the exchange
/// reported it. Where its request ends with no answer
/// ([`ExchangeErrorKind::OutcomeUnknown`]), or with one that cannot be read
/// ([`ExchangeErrorKind::InvalidResponse`]), the order is looked up by
/// `client_order_id` on `symbol` instead of being sent again, until
/// `lookup`'s window has passed since the request: the order found is the
/// answer, once it can fill no more where `lookup` is
/// [`final_only`](Lookup::final_only). One still not found, or not final,
/// then fails as [`ExchangeErrorKind::OutcomeUnknown`], naming the client
/// ID it is to be looked up by: nothing was sent again, and it may still
/// have been placed. Every other answer is returned as it came.
pub async fn submit_once<F>(
    trading: &dyn TradingConnector,
    symbol: &Symbol,
    client_order_id: &str,
    lookup: Lookup,
    submit: F,
) -> Result<ExchangeOrder, ExchangeError>
where
    F: Future<Output = Result<ExchangeOrder, ExchangeError>>,
{
    submit_once_reported(trading, symbol, client_order_id, lookup, submit)
        .await
        .map(|(order, _)| order)
}

/// [`submit_once`], saying also what reported the order: its request's
/// answer ([`TransitionSource::Answer`]), or a lookup made because the
/// request ended without one ([`TransitionSource::Query`]).
pub async fn submit_once_reported<F>(
    trading: &dyn TradingConnector,
    symbol: &Symbol,
    client_order_id: &str,
    lookup: Lookup,
    submit: F,
) -> Result<(ExchangeOrder, TransitionSource), ExchangeError>
where
    F: Future<Output = Result<ExchangeOrder, ExchangeError>>,
{
    let sent = Instant::now();
    // An answer that cannot be read came from an exchange that took the
    // request: what it did is as unknown as where none came.
    let unanswered = match submit.await {
        Err(error)
            if matches!(
                error.kind(),
                ExchangeErrorKind::OutcomeUnknown | ExchangeErrorKind::InvalidResponse
            ) =>
        {
            error
        }
        answered => return answered.map(|order| (order, TransitionSource::Answer)),
    };
    warn!(
        client_order_id,
        %symbol,
        "the order's request ended with no answer that could be read, so it is looked up by its \
         client order id and not sent again: {unanswered}"
    );
    let window = Duration::from_millis(lookup.window_ms);
    let query = OrderQueryRequest {
        symbol: symbol.clone(),
        order_id: None,
        client_order_id: Some(client_order_id.to_string()),
    };
    loop {
        let last = sent.elapsed() >= window;
        match trading.query_order(&query).await {
            Ok(order) if !lookup.final_only || order.status.is_terminal() => {
                warn!(
                    client_order_id,
                    status = order.status.as_str(),
                    "the order whose request ended with no answer was found, and stands as found"
                );
                return Ok((order, TransitionSource::Query));
            }
            Ok(order) if last => {
                return Err(ExchangeError::api(
                    ExchangeErrorKind::OutcomeUnknown,
                    None,
                    format!(
                        "the order's request ended with no answer ({unanswered}), and order \
                         {client_order_id} on {symbol} was still {} {} s after it; nothing was \
                         sent again: look it up by that client order id before sending it again",
                        order.status.as_str(),
                        lookup.window_ms / 1_000
                    ),
                ));
            }
            Ok(_) => tokio::time::sleep(Duration::from_millis(lookup.pause_ms)).await,
            Err(error) if last => {
                return Err(ExchangeError::api(
                    ExchangeErrorKind::OutcomeUnknown,
                    None,
                    format!(
                        "the order's request ended with no answer ({unanswered}), and no order \
                         {client_order_id} on {symbol} was found within {} s of it (the last \
                         lookup: {error}); nothing was sent again, and it may still have been \
                         placed: look it up by that client order id before sending it again",
                        lookup.window_ms / 1_000
                    ),
                ));
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(lookup.pause_ms)).await,
        }
    }
}

impl ExchangeError {
    /// The exchange's refusal of an order's request, where this error is
    /// one: the exchange answered, or the request never left, and nothing
    /// was placed. It carries the error's kind in the exchange error
    /// vocabulary, the exchange's own code where it sent one, and its
    /// reason word for word. `None` for a failed transport, an answer that
    /// could not be read, an unknown outcome or an error no adapter
    /// classified, after any of which the order may have been placed.
    pub fn order_rejection(&self) -> Option<OrderRejection> {
        let kind = self.kind();
        match kind {
            ExchangeErrorKind::InvalidRequest
            | ExchangeErrorKind::MissingCredentials
            | ExchangeErrorKind::Unauthorized
            | ExchangeErrorKind::ClockSkew
            | ExchangeErrorKind::RateLimited
            | ExchangeErrorKind::Unavailable
            | ExchangeErrorKind::UnknownSymbol
            | ExchangeErrorKind::UnknownOrder
            | ExchangeErrorKind::InsufficientBalance
            | ExchangeErrorKind::RuleViolation
            | ExchangeErrorKind::Rejected => {}
            ExchangeErrorKind::Transport
            | ExchangeErrorKind::InvalidResponse
            | ExchangeErrorKind::OutcomeUnknown
            | ExchangeErrorKind::Other => return None,
        }
        let (code, reason) = match self {
            Self::Api { code, message, .. } => (*code, message.clone()),
            Self::InvalidRequest { message } | Self::InvalidResponse { message } => {
                (None, message.clone())
            }
            Self::MissingCredentials | Self::Transport(_) => (None, self.to_string()),
        };
        Some(OrderRejection {
            kind: kind.as_str().to_string(),
            code,
            reason,
        })
    }
}
