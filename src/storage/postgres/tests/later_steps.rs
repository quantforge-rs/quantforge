//! The steps of the schema chain since schema 13, each from the schema
//! before it, against a real database, as `steps.rs` takes the earlier
//! ones. Schema 13 adds the account log. Schema 14 adds the ledger
//! entries' table and each cycle's `accounting`: every row schema 13 held
//! is kept, and every cycle the build before the step wrote is given what
//! its own document says of its PnL, so each still reads and the closed
//! ones not final yet are found. Those cycles are that build's own rows,
//! as `tests/fixtures/sqlite/schema-13.sql` holds them: an insert of a row
//! spells the same on both backends.

use super::migrate::{column, log, reread, scratch, snapshot, tables, version};
use super::scratch::rows;
use super::seeds::{
    SEED, SEED_6, SEED_7, SEED_8, SEED_9, SEED_10, SEED_11, SEED_12, SEED_13, SEED_14,
};
use super::steps::SCHEMA_12_CHAIN;
use super::*;
use crate::model::futures::{AccountingStatus, PositionCycleId, RealizedPnl};
use crate::ports::ExecutionStore;
use crate::storage::execution::tables::CYCLES_TO_SETTLE;
use crate::storage::postgres::execution::schema::SCHEMA_14;
use crate::storage::postgres::migrate::{STEPS, Step, ensure_current_with};
use tokio_postgres::error::SqlState;

/// The chain as schema 13 knew it.
const SCHEMA_13_CHAIN: [Step; 9] = [
    STEPS[0], STEPS[1], STEPS[2], STEPS[3], STEPS[4], STEPS[5], STEPS[6], STEPS[7], STEPS[8],
];

#[test]
fn schema_13_keeps_every_row_of_schema_12_and_adds_the_account_log() {
    let Some(scratch) = scratch() else {
        return;
    };
    let store = scratch.store();
    ensure_current_with(&store.bridge, &SCHEMA_12_CHAIN, 12, "scratch").expect("schema 12");
    for seed in [
        SEED, SEED_6, SEED_7, SEED_8, SEED_9, SEED_10, SEED_11, SEED_12,
    ] {
        rows(&store, seed);
    }
    let before = snapshot(&store);
    assert!(before.iter().all(|(_, found)| !found.is_empty()), "seeded");
    assert!(!tables(&store).contains(&"account_events".to_string()));

    ensure_current_with(&store.bridge, &SCHEMA_13_CHAIN, 13, "scratch").expect("schema 13");
    assert_eq!(reread(&store, &before), before);
    assert_eq!(version(&store), ["13"]);
    assert_eq!(log(&store), ["12<-0", "13<-12"]);
    assert!(tables(&store).contains(&"account_events".to_string()));
    rows(&store, SEED_13);
    // A row is kept once in its run by its key, and in another run's log
    // beside it.
    let again = |run_id: &str| {
        let insert = format!(
            "INSERT INTO account_events(run_id, event_key, kind, event_json, recorded_at_ms) \
             VALUES ('{run_id}', 'fill|BTCUSDT|4242|28457', 'fill', '{{}}', 1)"
        );
        store.bridge.execute(Effect::Write, move |client| {
            Box::pin(async move { client.batch_execute(&insert).await })
        })
    };
    let failed = again("running").expect_err("a key held");
    let StorageError::Other(source) = &failed else {
        panic!("{failed:?}");
    };
    let code = source
        .downcast_ref::<tokio_postgres::Error>()
        .and_then(tokio_postgres::Error::code);
    assert_eq!(code, Some(&SqlState::UNIQUE_VIOLATION), "{failed:?}");
    again("stopped").expect("another run's row");
    assert_eq!(
        column(&store, "SELECT run_id FROM account_events ORDER BY seq"),
        ["running", "stopped"]
    );

    // Run again, it finds the work done.
    ensure_current_with(&store.bridge, &SCHEMA_13_CHAIN, 13, "scratch").expect("a repeat");
    assert_eq!(log(&store), ["12<-0", "13<-12"]);
}

/// PostgreSQL plans a read on a partial index only where the read's own
/// conditions imply the index's: the index is declared with the very
/// condition the read of the cycles still to settle spells.
#[test]
fn the_index_of_the_cycles_to_settle_is_declared_with_the_condition_their_read_spells() {
    let declared = format!("  ON position_cycles(cycle_id)\n  WHERE {CYCLES_TO_SETTLE};\n");
    assert!(SCHEMA_14.contains(&declared), "{SCHEMA_14}");
}

/// The cycles the build before the step wrote: one closed with no PnL
/// (2), one closed with a provisional PnL (4), one closed with a final
/// one (5), and one still open (6).
fn earlier_cycles() -> String {
    let cycles: Vec<&str> = include_str!("../../../../tests/fixtures/sqlite/schema-13.sql")
        .lines()
        .filter(|line| line.starts_with("INSERT INTO \"position_cycles\""))
        .collect();
    assert_eq!(cycles.len(), 4, "the fixture's cycles");
    cycles.join("\n")
}

/// Counts, in a sequence, each statement that updates a position cycle.
const COUNT_CYCLE_WRITES: &str = r#"
CREATE SEQUENCE cycle_writes;
CREATE FUNCTION count_cycle_write() RETURNS trigger LANGUAGE plpgsql AS
  $$ BEGIN PERFORM nextval('cycle_writes'); RETURN NULL; END $$;
CREATE TRIGGER cycle_write AFTER UPDATE ON position_cycles
  FOR EACH STATEMENT EXECUTE FUNCTION count_cycle_write();
"#;

#[test]
fn schema_14_keeps_every_row_of_schema_13_and_gives_each_cycle_its_accounting() {
    let Some(scratch) = scratch() else {
        return;
    };
    let store = scratch.store();
    ensure_current_with(&store.bridge, &SCHEMA_13_CHAIN, 13, "scratch").expect("schema 13");
    for seed in [
        SEED, SEED_6, SEED_7, SEED_8, SEED_9, SEED_10, SEED_11, SEED_12, SEED_13,
    ] {
        rows(&store, seed);
    }
    rows(&store, &earlier_cycles());
    rows(&store, COUNT_CYCLE_WRITES);
    let before = snapshot(&store);
    assert!(before.iter().all(|(_, found)| !found.is_empty()), "seeded");
    assert!(!tables(&store).contains(&"execution_ledger_entries".to_string()));

    store.init().expect("schema 14");
    // Two cycles hold a PnL, and one statement gave both their word: the
    // step's requests do not grow with the cycles, within a call's deadline.
    let written = "SELECT CASE WHEN is_called THEN last_value ELSE 0 END FROM cycle_writes";
    assert_eq!(column(&store, written), ["1"]);
    assert_eq!(reread(&store, &before), before);
    assert_eq!(version(&store), ["14"]);
    assert_eq!(log(&store), ["13<-0", "14<-13"]);
    assert!(tables(&store).contains(&"execution_ledger_entries".to_string()));
    // Each cycle says what its own document says. The seeded one holds no
    // cycle this build reads, and is left as the step found it.
    assert_eq!(
        column(
            &store,
            "SELECT CAST(cycle_id AS TEXT) || ' ' || COALESCE(accounting, '-') \
             FROM position_cycles ORDER BY cycle_id"
        ),
        ["1 -", "2 -", "4 provisional", "5 final", "6 -"]
    );
    // So each still reads, which a row whose columns and document disagree
    // never does, and the closed ones not final yet are found.
    let status = |number: u64| {
        store
            .cycle(PositionCycleId::new(number).expect("a cycle id"))
            .expect("a read")
            .unwrap_or_else(|| panic!("cycle {number}"))
            .record
            .cycle()
            .pnl()
            .map(RealizedPnl::status)
    };
    assert_eq!(
        [2, 4, 5, 6].map(status),
        [
            None,
            Some(AccountingStatus::Provisional),
            Some(AccountingStatus::Final),
            None
        ]
    );
    let waiting: Vec<u64> = store
        .provisional_cycles()
        .expect("a read")
        .iter()
        .map(|held| held.record.id().get())
        .collect();
    assert_eq!(waiting, [2, 4]);

    rows(&store, SEED_14);
    // An entry is kept once in its account under its kind and its ID; the
    // same ID under another kind, and on another account, is another row.
    let again = |venue: &str, kind: &str| {
        let insert = format!(
            "INSERT INTO execution_ledger_entries(venue, category, environment, account_kind, \
             account_id, entry_kind, entry_id, asset, amount, ledger_entry_json, time_ms, \
             recorded_at_ms) VALUES ('{venue}', 'linear', 'demo', 'venue', '12345', '{kind}', \
             '9001', 'USDT', '-0.02', '{{}}', 1, 1)"
        );
        store.bridge.execute(Effect::Write, move |client| {
            Box::pin(async move { client.batch_execute(&insert).await })
        })
    };
    let failed = again("bybit", "funding").expect_err("a key held");
    let StorageError::Other(source) = &failed else {
        panic!("{failed:?}");
    };
    let code = source
        .downcast_ref::<tokio_postgres::Error>()
        .and_then(tokio_postgres::Error::code);
    assert_eq!(code, Some(&SqlState::UNIQUE_VIOLATION), "{failed:?}");
    again("bybit", "fee").expect("another kind's row");
    again("elsewhere", "funding").expect("another account's row");
    assert_eq!(
        column(
            &store,
            "SELECT venue || ' ' || entry_kind || ' ' || amount FROM execution_ledger_entries \
             ORDER BY seq"
        ),
        [
            "bybit funding -0.01250000",
            "bybit fee -0.02",
            "elsewhere funding -0.02"
        ]
    );

    // Run again, it finds the work done.
    store.init().expect("a repeat");
    assert_eq!(log(&store), ["13<-0", "14<-13"]);
}
