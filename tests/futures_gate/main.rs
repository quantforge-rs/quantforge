//! The futures conformance gate (`docs/futures-conformance.md`): Binance's
//! USDⓈ-M and COIN-M lines held to the cells of the parity matrix whose
//! evidence is this gate's, by cases the Rust did not choose.
//!
//! An independent model (`spikes/futures-contract/conformance_cases.py`)
//! writes the plan: for each cell, the cases of the other models that show
//! its operation done, and the ones run beside them. The gate runs every
//! one, through the public gateway and a profile's own route, at a venue
//! played on this machine, and through the ledger on SQLite and, where
//! `QUANTFORGE_TEST_POSTGRES_URL` names a server, on PostgreSQL. A cell
//! passes a kind of evidence only where every case of it ran and passed:
//! a case that did not run, a store that is not there and a case the plan
//! names and no fixture has are each not a pass, and a plan that names no
//! case for an operation fails.
//!
//! - `plan`: the fixture, and the cells the matrix gives the gate's story.
//! - `suites`: one named case of each suite, run: a read, a sized entry, a
//!   cycle's accounting, a position's life on a store, and a matched life
//!   with the fills its store must then hold.
//! - `reads`: a line's reads, each the requests it must send to a venue a
//!   case scripts, through a profile's own route.
//! - `verdict`: what a run of the plan comes to, cell by cell and kind by
//!   kind, with the same lives' rows compared between the two stores.
//! - `evidence`: the records a run may add to `docs/parity/evidence.jsonl`.
//! - `page`: `docs/futures-conformance.md` held to the plan and to the
//!   evidence ledger.
//! - `gate`: the run itself, the plan held to the matrix and to the
//!   fixtures it names, and the controls that show the gate can fail.
//! - `live`: what Binance's futures demo says, on demand: each line's
//!   listing, prices and endpoints without a key, and the account's modes
//!   with one.
//!
//! Run it alone, with what it found:
//! `cargo test --test futures_gate -- --nocapture`.

mod evidence;
mod gate;
mod live;
mod page;
mod plan;
mod reads;
mod suites;
mod verdict;

/// The three models' lives as the execution tests carry them
/// (`tests/execution/`), whose own tests run each of them whole.
#[allow(dead_code, reason = "the execution tests use the rest of it")]
#[path = "../execution/account_venue.rs"]
mod account_venue;
#[allow(dead_code, reason = "the execution tests use the rest of it")]
#[path = "../execution/binance.rs"]
mod binance;
#[allow(dead_code, reason = "the execution tests use the rest of it")]
#[path = "../execution/fixtures.rs"]
mod fixtures;
#[allow(dead_code, reason = "the execution tests use the rest of it")]
#[path = "../execution/recovery.rs"]
mod recovery;
#[allow(dead_code, reason = "the execution tests use the rest of it")]
#[path = "../execution/stops.rs"]
mod stops;
#[allow(
    dead_code,
    unused_macros,
    unused_imports,
    reason = "the execution tests use the rest of it"
)]
#[path = "../execution/support.rs"]
mod support;

/// The sizing cases as the sizing tests read and replay them
/// (`tests/sizing/`).
#[allow(dead_code, reason = "the sizing tests use the rest of it")]
#[path = "../sizing/cases.rs"]
mod sizing_cases;

/// The parity matrix's files (`tests/parity/`), which that target holds to
/// their rules.
#[allow(dead_code, reason = "the parity tests use the rest of it")]
#[path = "../parity/model.rs"]
mod parity;

/// A venue's futures played on this machine, as the gateway's own tests use
/// it.
#[allow(dead_code, reason = "the crate's own tests use the rest of it")]
#[path = "../../src/exchange/futures/tests/stand_in.rs"]
mod stand_in;

#[cfg(feature = "postgres")]
#[allow(dead_code, reason = "the storage tests use the rest of it")]
#[path = "../storage/postgres/server.rs"]
mod server_helpers;
