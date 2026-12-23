//! Persistence: one adapter namespace per backend, the segment format every
//! backend packs its candles into, and how a host picks a backend and opens
//! it: [`settings`] resolves the backend and its settings, [`factory`]
//! opens the store they describe as an [`AnyStore`], or, for a host that
//! only reads, as a [`CandleReader`] ([`reader`]), which creates, migrates
//! and writes nothing. SQLite and PostgreSQL,
//! the latter in `postgres` and built with the `postgres` feature, have
//! every store. `common`, `runs`, `transitions`, `account_events`, `jobs`,
//! `policies`, `execution` and `refresh` hold what both backends share, the
//! execution store's every decision among it, and [`retry_conflicts`] is
//! how a caller runs a transaction again.

mod account_events;
mod any;
mod common;
mod execution;
pub mod factory;
mod jobs;
mod policies;
#[cfg(feature = "postgres")]
pub mod postgres;
#[cfg(test)]
mod races;
pub mod reader;
mod refresh;
mod retry;
mod runs;
pub mod segments;
pub mod settings;
pub mod sqlite;
mod transitions;

pub use any::AnyStore;
pub use reader::CandleReader;
pub use retry::retry_conflicts;
pub use sqlite::SqliteStore;
