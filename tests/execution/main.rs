//! The execution store of ADR 0002 §15, from outside the crate
//! (`docs/execution-store.md`): the inbox, the ledger, the outbox and the
//! leases, on SQLite and, where `QUANTFORGE_TEST_POSTGRES_URL` names a
//! server, on PostgreSQL.
//!
//! - `support`: a store of each backend that can be opened again, as a
//!   process starting on it would, and a raw view of its tables.
//! - `fixtures`: two profiles on two venues that share everything a
//!   signal names, with their signals, intents and orders.
//! - `venue`: a venue that answers queries and takes no order.
//! - `smoke`: one signal from its delivery to its first fill, unit by
//!   unit.
//! - `admission`: deliveries through the ledger: recorded once, sent again
//!   and in conflict, judged in place, and what the store's records refuse.
//! - `orders`: an attempt recorded before it is sent, the venue's evidence,
//!   and a restart that asks the venue and sends nothing.
//! - `between`: what another writer does between admission's look and its
//!   write, and the second look an entry gets before its order is recorded.
//! - `workers`: two workers on one intent, a lease that was taken, and a
//!   store that is not active.
//! - `replace`: Spot replacements, each one operation recorded before its
//!   request, every half of the change as `spot_venue`, a venue a test
//!   scripts, answered it, and a replacement found unsettled resumed by
//!   queries alone.
//! - `binance`: one position's life on Binance's futures, as an
//!   independent model wrote it, sent through a profile's own route to a
//!   venue played on this machine and carried through the ledger: an answer
//!   that is lost, a partial fill and its cancel, a close sent twice, and a
//!   position its operator reduced or closed by hand.
//! - `stops`: one position's life with its stop on Binance's futures, as
//!   another independent model wrote it, kept in the store through a
//!   profile's own route: a stop's identity recorded before its request,
//!   what Binance called it and the order it became, and the position's
//!   protection decided on a stop read back.
//! - `recovery`: one position's life on Binance's futures as a third
//!   independent model wrote it, followed on its account's stream, which
//!   `account_venue` plays with the venue's answers, and read back into
//!   the store: what a restart finds, what an event asks for, a cycle that
//!   closes only where the snapshot and the fills agree, and what it made,
//!   provisional until its ledger has settled.
//! - `lives`: the tests of those three: every life carried whole on each
//!   backend, and what a cycle made. They stand apart from the harnesses,
//!   which the futures conformance gate (`tests/futures_gate/`) compiles
//!   too.
//! - `monitor`: the monitor of one profile's account, against an account
//!   `monitor_venue` plays in memory: what a process that starts holds
//!   back, a stream lost, restored and gone quiet, a position changed and
//!   closed by hand, one that is nobody's shown and left alone, a reading
//!   that fails, and the same symbol on two accounts kept apart.
//! - `monitor_docs`: `docs/futures-monitor.md` held to the code.
//! - `isolation`: the same alert on two venues.
//! - `crash`: a writer that dies right after each step of a signal's
//!   life, and one killed at no step in particular, with what each left
//!   resumed.
//! - `docs`: `docs/execution-store.md` held to the code and to the shared
//!   cases.

mod account_venue;
mod admission;
mod between;
mod binance;
mod crash;
mod docs;
mod fixtures;
mod isolation;
mod lives;
mod monitor;
mod monitor_docs;
mod monitor_venue;
mod orders;
mod recovery;
mod replace;
mod smoke;
mod spot_venue;
mod stops;
mod support;
mod venue;
mod workers;

/// A venue's futures played on this machine, as the gateway's own tests use
/// it.
#[allow(dead_code, reason = "the crate's own tests use the rest of it")]
#[path = "../../src/exchange/futures/tests/stand_in.rs"]
mod stand_in;

#[cfg(feature = "postgres")]
#[allow(dead_code, reason = "the storage tests use the rest of it")]
#[path = "../storage/postgres/server.rs"]
mod server_helpers;
