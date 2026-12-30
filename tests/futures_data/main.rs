//! A futures line's candles from a venue played on this machine into a
//! store, tested from outside the crate, through the gateway and the engine
//! a command uses:
//! - [`sync`]: the sync cases an independent model wrote
//!   (`spikes/futures-contract/market_data_cases.py`), each run on SQLite
//!   and, where `QUANTFORGE_TEST_POSTGRES_URL` names a server, on
//!   PostgreSQL: the requests and the connections a sync makes, the candles
//!   it stores, digit for digit, what validation says of them, and the
//!   segments it packs, which both stores name alike;
//! - [`command`]: `data sync` and `data validate` with `--category`, from
//!   the store's environment to the rows it leaves;
//! - [`serve`]: `serve run --ingest` with `--ingest-category`, a server
//!   that takes a line in and sends its bars to a session by its category;
//! - [`live`]: Binance's own public hosts asked through the same gateway,
//!   only where `QUANTFORGE_TEST_FUTURES_MARKET_DATA=1` is set.
//!
//! [`stand_in`] plays the venue: one server for a line's REST API and its
//! stream route, as `FuturesGateway::at_stand_in` binds them.

mod command;
mod live;
mod serve;
mod stand_in;
mod sync;

#[cfg(feature = "postgres")]
#[allow(
    dead_code,
    unused_imports,
    reason = "the storage tests use the rest of it"
)]
#[path = "../storage/postgres/server.rs"]
mod server;
