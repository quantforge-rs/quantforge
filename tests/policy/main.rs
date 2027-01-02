//! The policy contract of ADR 0002 §5 and §6, held to the shared cases of
//! `tests/fixtures/policy_cases.json`, which an independent Python model
//! writes (`spikes/futures-contract/policy_cases.py`): default inheritance,
//! per-asset overrides, reset to default, the refusals, what an admitted
//! entry carries, which stop it uses, and what a venue's instrument list
//! says about a policy. Every case runs on all four product lines.
//!
//! - `cases`: the fixture, and its changes as the model's.
//! - `model`: every case on the pure model, document by document.
//! - `service`: every case through the policy service on SQLite and, where
//!   `QUANTFORGE_TEST_POSTGRES_URL` names a server, on PostgreSQL, across a
//!   restart, with every revision read back.
//! - `races`: two changes made from one revision, on each backend.
//! - `intent`: the policy an admitted entry keeps, and what never reaches it.
//! - `routes`: a profile created on its venue's word, on each backend, and
//!   the one way to its account that it opens after a restart.
//! - `account`: the policy held to the listing Binance's own adapter reads,
//!   and the account behind a route to the modes a profile may arm in, on
//!   each backend.
//! - `orders`: an entry sized by the shared rules from what Binance's own
//!   adapter reads, and sent through its profile's route in its line's unit,
//!   on each backend.
//! - `stops`: a position's stop on Binance's futures demo, on a run told to
//!   twice, and what cleans up after it.
//! - `stream`: an account's stream and its ledger on Binance's futures
//!   demo, on a run told to, with its orders' events on one told twice,
//!   and a profile's monitor on the same demo, which sends no order.
//! - `docs`: `docs/automation-policy.md` held to the code and to the cases.

mod account;
mod cases;
mod docs;
/// For its `takes_turns`, by which a test asks cargo-nextest for its group.
#[allow(
    dead_code,
    unused_imports,
    reason = "the storage tests use the rest of it"
)]
#[path = "../storage/faults.rs"]
mod faults;
mod intent;
mod model;
mod orders;
mod races;
mod routes;
mod service;
mod stops;
mod stream;
mod support;

/// A venue's futures played on this machine, as the gateway's own tests use
/// it.
#[allow(dead_code, reason = "the crate's own tests use the rest of it")]
#[path = "../../src/exchange/futures/tests/stand_in.rs"]
mod stand_in;

#[cfg(feature = "postgres")]
#[allow(dead_code, reason = "the storage tests use the rest of it")]
#[path = "../storage/postgres/server.rs"]
mod server_helpers;
