//! The SQLite store under the shared conformance suite, the raw view of
//! its database the suite reads through `rusqlite`, and stores starting
//! together on a new file.

use quantforge::{CandleStore, SqliteStore, StorageError};
use rusqlite::Connection;
use rusqlite::types::ValueRef;
use std::any::Any;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::conformance::{self, Backend, Bounded, Fixture, Raw};
use crate::faults::Unopenable;

/// A `SqliteStore` on a file of its own in a temporary directory.
pub struct Sqlite;

impl Backend for Sqlite {
    type Store = SqliteStore;
    const NAME: &'static str = "sqlite";

    fn fresh() -> Fixture<SqliteStore> {
        let tempdir = tempfile::tempdir().expect("tempdir");
        let path = tempdir.path().join("market.sqlite");
        let reopen = {
            let path = path.clone();
            // As a restarted process opens it: a new store, initialized.
            move || {
                let store = SqliteStore::new(&path);
                CandleStore::init(&store).expect("init");
                store
            }
        };
        Fixture {
            store: reopen(),
            raw: Box::new(SqliteRaw(path)),
            reopen: Box::new(reopen),
            guard: Box::new(tempdir),
        }
    }
}

/// The raw view of a SQLite database file.
pub struct SqliteRaw(pub PathBuf);

impl SqliteRaw {
    fn connection(&self) -> Connection {
        open(&self.0)
    }
}

fn open(path: &Path) -> Connection {
    Connection::open(path).expect("open the database")
}

impl Raw for SqliteRaw {
    fn backend(&self) -> &'static str {
        "sqlite"
    }

    fn select(&self, sql: &str) -> Vec<Vec<Option<String>>> {
        let connection = self.connection();
        let mut stmt = connection.prepare(sql).expect("prepare");
        let columns = stmt.column_count();
        let rows = stmt
            .query_map([], |row| {
                (0..columns)
                    .map(|index| {
                        Ok(match row.get_ref(index)? {
                            ValueRef::Null => None,
                            ValueRef::Integer(value) => Some(value.to_string()),
                            ValueRef::Text(text) => {
                                Some(String::from_utf8(text.to_vec()).expect("utf-8"))
                            }
                            other => panic!("select text, not {other:?}: {sql}"),
                        })
                    })
                    .collect::<Result<Vec<_>, rusqlite::Error>>()
            })
            .expect("query");
        rows.collect::<Result<_, _>>().expect("rows")
    }

    fn execute(&self, sql: &str) {
        self.connection().execute_batch(sql).expect("execute");
    }

    fn value_types(&self, table: &str, column: &str) -> Vec<String> {
        let sql = format!(
            "SELECT DISTINCT typeof({column}) FROM {table} WHERE {column} IS NOT NULL ORDER BY 1"
        );
        self.select(&sql)
            .into_iter()
            .map(|row| row.into_iter().next().flatten().expect("a type"))
            .collect()
    }

    fn blob(&self, bytes: &[u8]) -> String {
        format!("X'{}'", hex::encode(bytes))
    }

    fn write_refusal(&self, table: &str) -> [String; 2] {
        [
            format!(
                "CREATE TRIGGER refuse_writes BEFORE INSERT ON {table} \
                 BEGIN SELECT RAISE(ABORT, 'refused'); END"
            ),
            "DROP TRIGGER refuse_writes".to_string(),
        ]
    }

    /// One writer at a time holds the whole database.
    fn hold_writes(&self, _table: &str) -> Box<dyn Any> {
        let connection = self.connection();
        connection
            .execute_batch("BEGIN IMMEDIATE")
            .expect("the write lock");
        Box::new(connection)
    }

    /// A store opens a connection per call, so none outlives its call.
    fn end_connections(&self) {}

    fn refuse_connections(&self) -> Box<dyn Any> {
        Box::new(Unopenable::at(&self.0))
    }

    /// Dropped, the connection rolls the transaction back, as a writer's
    /// dying process leaves it to recovery.
    fn hold_uncommitted(&self, sql: &str) -> Box<dyn Any> {
        let connection = self.connection();
        connection
            .execute_batch(&format!("BEGIN IMMEDIATE; {sql}"))
            .expect("the uncommitted writes");
        Box::new(connection)
    }

    fn restart_server(&self, _crash: bool) {}

    fn server_start(&self) -> Option<String> {
        None
    }
}

impl Bounded for SqliteStore {
    fn within(&self, budget: Duration) -> Self {
        SqliteStore::within(self, budget)
    }
}

#[test]
fn candles() {
    conformance::candles::<Sqlite>();
}

#[test]
fn journal() {
    conformance::journal::<Sqlite>();
}

#[test]
fn control() {
    conformance::control::<Sqlite>();
}

#[test]
fn segments() {
    conformance::segments::<Sqlite>();
}

#[test]
fn jobs() {
    conformance::jobs::<Sqlite>();
}

#[test]
fn policies() {
    conformance::policies::<Sqlite>();
}

#[test]
fn execution() {
    conformance::execution::run::<Sqlite>();
}

#[test]
fn recovery() {
    conformance::recovery::<Sqlite>();
}

#[test]
fn restart() {
    conformance::restart::<Sqlite>();
}

#[test]
fn durability() {
    conformance::durability::<Sqlite>();
}

/// Stores opening a new file at once, as processes started together do,
/// create its schema once: every `init` answers, the chain runs once, and
/// the store has one record.
#[test]
fn stores_starting_together_create_the_schema_once() {
    let tempdir = tempfile::tempdir().expect("tempdir");
    let path = tempdir.path().join("market.sqlite");
    let stores: Vec<SqliteStore> = (0..8).map(|_| SqliteStore::new(&path)).collect();
    let barrier = std::sync::Barrier::new(stores.len());
    let outcomes: Vec<Result<(), StorageError>> = std::thread::scope(|scope| {
        let started: Vec<_> = stores
            .iter()
            .map(|store| {
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    CandleStore::init(store)
                })
            })
            .collect();
        started
            .into_iter()
            .map(|thread| thread.join().expect("a store's thread"))
            .collect()
    });
    for outcome in &outcomes {
        assert!(outcome.is_ok(), "{outcome:?}");
    }
    let raw = SqliteRaw(path);
    let count = |table: &str| raw.select(&format!("SELECT CAST(COUNT(*) AS TEXT) FROM {table}"));
    assert_eq!(count("schema_migrations"), [[Some("1".to_string())]]);
    assert_eq!(count("store_control"), [[Some("1".to_string())]]);
}
