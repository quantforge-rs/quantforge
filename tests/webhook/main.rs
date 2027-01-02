//! Webhook admission from outside the crate (`docs/webhook-admission.md`):
//! the route of `server::serve_webhooks` over `automation::InboxService`
//! and a store of each backend, SQLite and, where
//! `QUANTFORGE_TEST_POSTGRES_URL` names a server, PostgreSQL, run as the
//! controlled receiver TradingView's deliveries are tried against.
//!
//! - `receiver`: the receiver, with the profiles of the shared signal cases
//!   (`tests/fixtures/signal_cases.json`) set up as an operator would, a
//!   token for each, and a store whose commits a test can fail.
//! - `faulty`: that store.
//! - `deliveries`: the alert templates as TradingView renders them, every
//!   delivery case of the fixture, one alert to two profiles, an alert at
//!   another profile's address, and a stale entry.
//! - `judging`: a recorded signal judged right after its answer, a venue
//!   that is down, and a restart.
//! - `failures`: a store that cannot answer, one whose writer holds it,
//!   a commit whose answer is lost, and a store that cannot keep a commit.
//! - `edge`: the reference TLS edge, `deploy/edge/haproxy.cfg`, in front of
//!   the receiver, where `QUANTFORGE_TEST_HAPROXY` names an `haproxy`.
//! - `docs`: `docs/webhook-admission.md` and the edge's configuration held
//!   to the code.

mod deliveries;
mod docs;
mod edge;
mod failures;
mod faulty;
mod judging;
mod receiver;

/// The shared signal cases, as the signal tests read them.
#[allow(dead_code, reason = "the signal tests use the rest of it")]
#[path = "../signals/cases.rs"]
mod cases;

/// The stores of each backend, as the policy tests open them.
#[allow(dead_code, reason = "the policy tests use the rest of it")]
#[path = "../policy/support.rs"]
mod support;

#[cfg(feature = "postgres")]
#[allow(dead_code, reason = "the storage tests use the rest of it")]
#[path = "../storage/postgres/server.rs"]
mod server_helpers;
