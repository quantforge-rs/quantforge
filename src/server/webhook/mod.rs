//! The webhook route: where TradingView's alerts arrive
//! (`docs/webhook-admission.md`). It answers on a listener of its own,
//! behind the TLS edge that verifies the sender's certificate, and does
//! four things with a delivery, in this order and nothing before them:
//!
//! 1. **The edge's word.** A delivery without the verified subject its
//!    edge forwards ([`EdgeRule`]) is refused `403`, before its URL is
//!    read.
//! 2. **The URL's token.** The token selects the profile
//!    ([`WebhookRoutes`]); a URL of no profile is refused `404`.
//! 3. **The limits.** One delivery more than a profile's address takes in
//!    a minute is refused `429`, and a body that is not a signal `400`,
//!    naming everything wrong with it.
//! 4. **The record.** The signal is handed to the [`SignalInbox`] on a
//!    blocking thread, with the delivery's deadline, and answered `200`
//!    with its receipt once the inbox has recorded it. A delivery that is
//!    not known to be recorded by its deadline is answered `503`, which
//!    TradingView sends again; it is never answered `504`, which
//!    TradingView does not.
//!
//! | Route | Answer |
//! | --- | --- |
//! | `POST /hooks/{token}` | `200`, the receipt of a delivery that was recorded |
//! | `GET /healthz` | `200`, the plain text `ok`, while the listener runs: the edge's check, which carries no certificate |
//!
//! Nothing here logs a URL, a token or a body: a line names the profile
//! the URL selected, the signal's ID and what the delivery came to.

mod counts;
mod edge;
mod subject;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::http::header::CACHE_CONTROL;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tracing::{error, info, warn};

use super::rate::Rate;
use super::refusal::Refusal;
use super::signal::{read_delivery, refusal_receipt};
use crate::model::Refusal as SignalRefusalName;
use crate::model::execution::SignalState;
use crate::model::futures::{Delivery, ProfileId};
use crate::ports::{Delivered, InboxError, SignalInbox, WebhookRoutes};
use crate::protocol::signal::{MAX_SIGNAL_BYTES, SignalReceipt};

use counts::{Counts, Outcome};

pub use counts::DeliveryCounts;
pub use edge::{EdgeRule, InvalidEdgeRule};

/// What a delivery's path begins with: the profile's token follows.
pub const HOOKS_PATH: &str = "/hooks/";

/// How long a delivery may take from its arrival to its answer, unless a
/// host says otherwise: the 2 s a store's route budget is, which leaves a
/// second of TradingView's three for the connection, its TLS and the
/// answer's way back.
pub const DEFAULT_DELIVERY_BUDGET: Duration = Duration::from_secs(2);

/// How many deliveries one profile's address takes in a minute, unless a
/// host says otherwise.
pub const DEFAULT_MAX_DELIVERIES_PER_MIN: u64 = 120;

/// The name a `429` states its limit by (`protocol::Limit`): a server's
/// own, beside the protocol's.
pub const MAX_DELIVERIES_PER_MIN: &str = "max_deliveries_per_min";

/// The longest budget a listener holds a delivery to, whatever its host
/// asks for: a minute, twenty times what TradingView waits.
const LONGEST_BUDGET: Duration = Duration::from_secs(60);

/// How long past its deadline a delivery's record is waited for before it
/// is answered as not recorded: the time a thread takes to hand an answer
/// back, and no part of the store's waits, which end by the deadline.
const HANDOVER: Duration = Duration::from_millis(100);

/// What a webhook listener holds its deliveries to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WebhookLimits {
    /// How long a delivery may take from its arrival to its answer, every
    /// wait for the store in it: a minute at most.
    pub budget: Duration,
    /// How many deliveries are recorded at once, at least 1: as many as
    /// the store's pool has connections.
    pub concurrency: usize,
    /// How many deliveries one profile's address takes in a minute, at
    /// least 1.
    pub max_deliveries_per_min: u64,
}

impl Default for WebhookLimits {
    fn default() -> Self {
        Self {
            budget: DEFAULT_DELIVERY_BUDGET,
            concurrency: 8,
            max_deliveries_per_min: DEFAULT_MAX_DELIVERIES_PER_MIN,
        }
    }
}

/// A webhook listener's deliveries: the inbox they are recorded in, the
/// profiles they are for, the edge they come through and their limits.
#[derive(Clone)]
pub struct Webhooks(Arc<Inner>);

struct Inner {
    inbox: Arc<dyn SignalInbox>,
    routes: WebhookRoutes,
    edge: EdgeRule,
    limits: WebhookLimits,
    turns: Arc<Semaphore>,
    rates: HashMap<ProfileId, Rate>,
    counts: Counts,
}

impl Webhooks {
    /// Deliveries for the profiles of `routes`, each recorded in `inbox`
    /// once `edge` finds it verified, within `limits`.
    pub fn new(
        inbox: Arc<dyn SignalInbox>,
        routes: WebhookRoutes,
        edge: EdgeRule,
        limits: WebhookLimits,
    ) -> Self {
        let limits = WebhookLimits {
            budget: limits.budget.min(LONGEST_BUDGET),
            concurrency: limits.concurrency.clamp(1, Semaphore::MAX_PERMITS),
            max_deliveries_per_min: limits.max_deliveries_per_min.max(1),
        };
        let rates = routes
            .profiles()
            .into_iter()
            .map(|profile| {
                let rate = Rate::new(
                    MAX_DELIVERIES_PER_MIN,
                    "deliveries this address takes",
                    limits.max_deliveries_per_min,
                );
                (profile.clone(), rate)
            })
            .collect();
        Self(Arc::new(Inner {
            inbox,
            routes,
            edge,
            limits,
            turns: Arc::new(Semaphore::new(limits.concurrency)),
            rates,
            counts: Counts::default(),
        }))
    }

    /// How many deliveries were answered so far, by what each came to.
    pub fn counts(&self) -> DeliveryCounts {
        self.0.counts.read()
    }

    fn count(&self, outcome: Outcome) {
        self.0.counts.count(outcome);
    }
}

/// Shows the profiles and the limits, and no token.
impl fmt::Debug for Webhooks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Webhooks")
            .field("routes", &self.0.routes)
            .field("edge", &self.0.edge)
            .field("limits", &self.0.limits)
            .finish_non_exhaustive()
    }
}

/// Answers `webhooks`' deliveries on `listener` until `shutdown` resolves,
/// then stops accepting connections and returns once every delivery in
/// progress has been answered.
///
/// The listener is the trusted hop behind the TLS edge, and whoever
/// reaches it can claim to be that edge: bind it where the edge alone
/// does, on the loopback address or a network of the two.
pub async fn serve_webhooks<F>(
    listener: TcpListener,
    webhooks: Webhooks,
    shutdown: F,
) -> io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    super::serve_on(super::without_delay(listener), router(webhooks), shutdown).await
}

fn router(webhooks: Webhooks) -> Router {
    Router::new()
        .route("/healthz", get(super::healthz))
        .route(&format!("{HOOKS_PATH}{{token}}"), post(deliver))
        .fallback(no_route)
        .method_not_allowed_fallback(wrong_method)
        .with_state(webhooks)
}

/// A path that is no delivery's. It is not said back: a mistyped URL
/// holds most of a token.
async fn no_route() -> Refusal {
    Refusal::not_found("no webhook answers at this address")
}

async fn wrong_method() -> Refusal {
    Refusal::method_not_allowed(
        "this address does not take that method; the Allow header lists what it takes",
    )
}

async fn deliver(State(hooks): State<Webhooks>, request: Request) -> Response {
    let arrived = Instant::now();
    let deadline = arrived + hooks.0.limits.budget;
    let (parts, body) = request.into_parts();
    if let Err(unverified) = hooks.0.edge.verify(&parts.headers) {
        hooks.count(Outcome::Unverified);
        warn!(
            reason = unverified.as_str(),
            "a delivery its edge did not verify was refused"
        );
        return Refusal::forbidden(
            "this listener takes the deliveries its TLS edge verified, and this one carries no \
             verified certificate of its sender",
        )
        .into_response();
    }
    let token = parts
        .uri
        .path()
        .strip_prefix(HOOKS_PATH)
        .unwrap_or_default();
    let Some(profile) = hooks.0.routes.profile(token).cloned() else {
        hooks.count(Outcome::UnknownRoute);
        warn!("a delivery to the address of no profile was refused");
        return no_route().await.into_response();
    };
    if let Some(Err(refusal)) = hooks.0.rates.get(&profile).map(Rate::turn) {
        hooks.count(Outcome::RateLimited);
        warn!(%profile, "a delivery past its address's rate was refused");
        return refusal.into_response();
    }
    let until = tokio::time::Instant::from_std(deadline);
    let read = axum::body::to_bytes(body, MAX_SIGNAL_BYTES + 1);
    let body = match tokio::time::timeout_at(until, read).await {
        Ok(Ok(body)) => body,
        Ok(Err(_)) => {
            hooks.count(Outcome::Invalid);
            warn!(%profile, "a delivery's body was too large, or did not arrive whole");
            return Refusal::invalid(format!(
                "the body is not a signal: it is over {MAX_SIGNAL_BYTES} bytes, or did not \
                 arrive whole"
            ))
            .into_response();
        }
        // A body that is still on its way at the deadline is no fault of
        // the delivery's: it is to come again.
        Err(_) => {
            hooks.count(Outcome::NotRecorded);
            warn!(%profile, "a delivery's body had not arrived by its deadline");
            return Refusal::unavailable(
                "the delivery did not arrive in time, and was not recorded; deliver it again",
            )
            .into_response();
        }
    };
    let (signal, payload) = match read_delivery(&body) {
        Ok(read) => read,
        Err(envelope) => {
            hooks.count(Outcome::Invalid);
            warn!(%profile, bytes = body.len(), "a delivery's body is not a signal");
            return Refusal::invalid(envelope.error.message).into_response();
        }
    };
    let signal_id = signal.id.clone();
    let not_recorded = |reason: &str| {
        hooks.count(Outcome::NotRecorded);
        warn!(%profile, %signal_id, reason, "a delivery was not recorded, and is to come again");
        Refusal::unavailable("the delivery could not be recorded in time; deliver it again")
            .into_response()
    };
    let turns = Arc::clone(&hooks.0.turns);
    let Ok(Ok(turn)) = tokio::time::timeout_at(until, turns.acquire_owned()).await else {
        return not_recorded("as many deliveries as the store takes at once were being recorded");
    };
    let inbox = Arc::clone(&hooks.0.inbox);
    let span = tracing::Span::current();
    let routed = profile.clone();
    let recording = tokio::task::spawn_blocking(move || {
        let _turn = turn;
        span.in_scope(|| inbox.deliver(&routed, &signal, &payload, deadline))
    });
    let delivered = match tokio::time::timeout_at(until + HANDOVER, recording).await {
        Ok(Ok(Ok(delivered))) => delivered,
        Ok(Ok(Err(InboxError::UnknownProfile(_)))) => {
            hooks.count(Outcome::NotRecorded);
            error!(%profile, "a webhook route selects a profile the store does not hold");
            return Refusal::internal("this server's webhook routes and its store disagree")
                .into_response();
        }
        Ok(Ok(Err(failure))) => return not_recorded(&failure.to_string()),
        Ok(Err(_)) => return not_recorded("the server failed while recording it"),
        Err(_) => return not_recorded("its record was not known by its deadline"),
    };
    hooks.count(match (delivered.delivery, delivered.record.state()) {
        (Delivery::Duplicate, _) => Outcome::Duplicate,
        (Delivery::Conflict, _) => Outcome::Conflict,
        (Delivery::New, SignalState::Rejected) => Outcome::Rejected,
        (Delivery::New, _) => Outcome::Recorded,
    });
    info!(
        %profile,
        %signal_id,
        state = delivered.answered(),
        elapsed_ms = u64::try_from(arrived.elapsed().as_millis()).unwrap_or(u64::MAX),
        "a delivery was recorded"
    );
    let receipt = receipt(&delivered);
    (StatusCode::OK, [(CACHE_CONTROL, "no-store")], Json(receipt)).into_response()
}

/// The receipt a recorded delivery is answered with: the signal's own
/// state for its first delivery, `duplicate` for one already recorded,
/// and `rejected` as a conflict for another payload under its ID.
fn receipt(delivered: &Delivered) -> SignalReceipt {
    let record = &delivered.record;
    let id = record.id().as_str();
    match (delivered.delivery, record.state()) {
        (Delivery::Duplicate, _) => SignalReceipt::duplicate(id),
        (Delivery::Conflict, _) => {
            SignalReceipt::rejected(id, SignalRefusalName::Conflict.as_str()).with_message(
                "another payload is recorded under this signal's ID, and stands; an alert \
                 fires once a bar",
            )
        }
        (Delivery::New, SignalState::Received) => SignalReceipt::received(id),
        (Delivery::New, SignalState::Admitted) => SignalReceipt::admitted(id),
        (Delivery::New, SignalState::Rejected) => match record.refusal() {
            Some(refusal) => refusal_receipt(record.signal(), refusal),
            // A record's own rules give every rejection its refusal.
            None => SignalReceipt::received(id),
        },
        (Delivery::New, SignalState::Noop) => match record.note() {
            Some(note) => SignalReceipt::noop(id).with_message(note),
            None => SignalReceipt::noop(id),
        },
    }
}
