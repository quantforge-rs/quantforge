//! PostgreSQL, reached through the bridge of ADR 0001: tokio-postgres and
//! deadpool-postgres on a two-thread runtime the store owns, so that the
//! synchronous storage ports can call it from any context: an async
//! handler, a current-thread test, a `spawn_blocking` thread, a plain one.
//!
//! - `runner`: the runtime, and the reply channel callers block on, with
//!   the refusals for a call from the bridge's own thread or from another
//!   process.
//! - `bridge`: the bounded pool on it, each call's deadline, the query
//!   cancelled past it, and what a lost answer means for a read and for a
//!   write.
//! - `durability`: what every connection is given, and what it found.
//! - `tls`: the rustls connector.
//! - `schema`: the DDL of every schema version, and the lock `init` takes.
//! - `migrate`: the chain that creates the schema and brings an earlier one
//!   forward, one transaction per step (`docs/storage-schema.md`).
//! - `candles`: `CandleStore`, with SQLite's semantics and batches that
//!   mark the windows they change in the same transaction.
//! - `coverage`: the markets the candle table holds, each read in two
//!   indexed steps.
//! - `jobs`: `JobStore`, each change one guarded statement, a claim
//!   skipping what another claim holds locked.
//! - `provenance`: each job's provenance, recorded once in a transaction
//!   that holds its job and finds every segment it names.
//! - `journal`: `RunJournalStore`, one statement per call, with
//!   `transitions`, the order journal, and `account_events`, the account
//!   log, each row of both appended once by its key.
//! - `policies`: `PolicyStore`, a profile with its first revision in one
//!   transaction, and each later revision one guarded insert.
//! - `control`: `StoreControl`, the store's record, its activation and
//!   legacy runs.
//! - `execution`: `ExecutionStore`, each unit one transaction that locks
//!   what it decides on, with the leases and the pool revisions.
//! - `segments`: `SegmentStore`, each window and plan read in one snapshot
//!   and written back only over the revision it read.
//! - `transfer`: the store's rows for a transfer, read in byte order and
//!   written in batches that skip what it holds, and the record of a copy.
//! - `copying`: the guard every other write keeps while a copy is
//!   unfinished.
//!
//! [`PostgresStore`] connects, answers, creates its schema, and serves
//! every storage port. A host selects it through `storage::factory`.

mod account_events;
mod activation;
mod batch;
mod bridge;
mod candles;
mod control;
mod copying;
mod coverage;
mod durability;
mod execution;
mod job_logs;
mod jobs;
mod journal;
mod migrate;
mod policies;
mod provenance;
mod runner;
mod schema;
mod segments;
#[cfg(test)]
mod tests;
mod tls;
mod transfer;
mod transitions;

use std::fmt;
use std::time::Duration;

use tokio_postgres::types::{FromSql, Type};
use tracing::info;

use crate::ports::StorageError;
use crate::storage::settings::PostgresSettings;
use bridge::{Bridge, Effect, Sessions};

/// A limit as PostgreSQL takes it; one beyond `i64` is no limit at all.
fn limit(value: usize) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// A PostgreSQL database behind the bridge; see the module docs. Dropping
/// it closes its pool, then stops its runtime in the background, so it may
/// be dropped inside async code.
pub struct PostgresStore {
    bridge: Bridge,
    /// The connection without user or password, for `Debug`.
    shown: String,
}

impl PostgresStore {
    /// Builds the pool on the bridge and checks, from the bridge, that the
    /// database answers, so that a wrong URL, password or CA fails here.
    pub fn connect(settings: &PostgresSettings) -> Result<Self, StorageError> {
        Self::connected(settings, Sessions::Writing)
    }

    /// The same database, read and never written: every session of its pool
    /// is read-only, so no call through it creates the schema, changes it or
    /// writes a row, and a call that would is refused by the server itself.
    /// Its durability is not judged, since it commits nothing.
    pub fn connect_read_only(settings: &PostgresSettings) -> Result<Self, StorageError> {
        Self::connected(settings, Sessions::ReadOnly)
    }

    fn connected(settings: &PostgresSettings, sessions: Sessions) -> Result<Self, StorageError> {
        let store = Self {
            bridge: Bridge::new(settings, sessions)?,
            shown: settings.connection.to_string(),
        };
        store.ping()?;
        Ok(store)
    }

    /// The schema version the database records, 0 for one that holds none
    /// of our tables, read without changing anything. Tables of ours
    /// without a recorded version are refused.
    pub(crate) fn recorded_version(&self) -> Result<u32, StorageError> {
        migrate::recorded_version(&self.bridge)
    }

    /// Creates the schema in a database that holds none and brings an
    /// earlier one to the version this build writes, one transaction per
    /// step under an advisory lock, so processes starting together create
    /// it once; run again, it changes nothing. A database from a newer
    /// build is refused as [`StorageError::SchemaUnsupported`], and one
    /// holding tables of ours without a recorded version is refused too,
    /// both untouched. An answer lost on the way is
    /// [`StorageError::OutcomeUnknown`], and running `init` again is safe.
    pub fn init(&self) -> Result<(), StorageError> {
        migrate::ensure_current(&self.bridge, &self.shown)?;
        info!(connection = %self.shown, "postgres store initialized");
        Ok(())
    }

    /// The same store and pool, each call through it bounded by `budget`:
    /// waiting for a connection, for locks and for statements together. It
    /// shares the pool's connections, so it costs no connection of its own.
    pub fn within(&self, budget: Duration) -> Self {
        Self {
            bridge: self.bridge.within(budget),
            shown: self.shown.clone(),
        }
    }

    /// Runs `SELECT 1` on a pooled connection.
    pub fn ping(&self) -> Result<(), StorageError> {
        self.bridge.execute(Effect::Read, |client| {
            Box::pin(async move { client.batch_execute("SELECT 1").await })
        })
    }

    /// The one column `statement` selects of the row its one parameter,
    /// the text `key`, names: `None` when the store holds no such row.
    fn keyed<T>(&self, statement: &'static str, key: String) -> Result<Option<T>, StorageError>
    where
        T: for<'a> FromSql<'a> + Send + 'static,
    {
        self.bridge.execute(Effect::Read, move |client| {
            Box::pin(async move {
                client
                    .query_typed_opt(statement, &[(&key, Type::TEXT)])
                    .await?
                    .map(|row| row.try_get(0))
                    .transpose()
            })
        })
    }
}

impl fmt::Debug for PostgresStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostgresStore")
            .field("connection", &self.shown)
            .field("bridge", &self.bridge)
            .finish()
    }
}
