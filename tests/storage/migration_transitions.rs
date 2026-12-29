//! Schema 11 to schema 12: a store the build before the order journal wrote
//! (`tests/fixtures/sqlite/schema-11.sql`) gains the journal, and keeps
//! every row it held: its runs with their order events and closed trades,
//! its jobs with a provenance, and its execution store's records among
//! them. No order that build sent has a row in the journal, and a row
//! appended twice is held once.

use quantforge::storage::sqlite::SCHEMA_VERSION;
use quantforge::{
    CandleStore, Environment, ExchangeId, JobStore, OrderLifecycle, OrderSubject, RunJournalStore,
    Side, StoreControl, Symbol,
};

use crate::migration::{everything, load, shape, tables, version};

#[test]
fn a_schema_11_store_gains_the_order_journal_and_keeps_every_row() {
    let fresh_dir = tempfile::tempdir().expect("tempdir");
    let fresh = quantforge::SqliteStore::new(fresh_dir.path().join("market.sqlite"));
    CandleStore::init(&fresh).expect("fresh");
    let (_tempdir, store) = load(11);
    assert_eq!(version(&store), 11);
    let mut kept = tables(&store);
    assert!(!kept.iter().any(|held| held == "order_transitions"));
    kept.push("sqlite_sequence".to_string());
    let before: Vec<_> = kept.iter().map(|table| everything(&store, table)).collect();
    assert_eq!(everything(&store, "order_events").len(), 2);
    assert_eq!(everything(&store, "job_provenance").len(), 1);

    CandleStore::init(&store).expect("the chain");

    assert_eq!(version(&store), SCHEMA_VERSION);
    assert_eq!(shape(&store), shape(&fresh), "not the fresh schema");
    for (table, rows_before) in kept.iter().zip(&before) {
        let after = everything(&store, table);
        match table.as_str() {
            "meta" => assert_eq!(
                after,
                [[
                    Some("schema_version".to_string()),
                    Some(SCHEMA_VERSION.to_string())
                ]]
            ),
            "schema_migrations" => {
                assert_eq!(after[..rows_before.len()], rows_before[..], "the log kept");
                assert_eq!(after.len(), rows_before.len() + 3, "three steps logged");
            }
            _ => assert_eq!(&after, rows_before, "{table}"),
        }
    }
    let steps: Vec<(u32, u32)> = store
        .migrations()
        .expect("log")
        .iter()
        .map(|step| (step.from_version, step.to_version))
        .collect();
    assert_eq!(
        steps,
        [
            (4, 5),
            (5, 6),
            (6, 7),
            (7, 8),
            (8, 9),
            (9, 10),
            (10, 11),
            (11, 12),
            (12, 13),
            (13, 14)
        ]
    );
    assert_eq!(
        everything(&store, "order_transitions"),
        Vec::<Vec<Option<String>>>::new()
    );

    // No order the earlier build sent has a row in the journal: its order
    // events stay as they were, and nothing is made up from them. Its runs
    // are legacy, recorded under no environment and no account.
    let subject = |client_order_id: &str, environment| OrderSubject {
        exchange: ExchangeId::BinanceSpot,
        environment,
        account: None,
        run_id: Some("run-b".to_string()),
        symbol: Symbol::new("BTCUSDT").expect("symbol"),
        side: Side::Buy,
        order_type: "MARKET".to_string(),
        client_order_id: client_order_id.to_string(),
    };
    for client_order_id in ["qf-entry-1", "qf-dry-1"] {
        assert_eq!(
            store
                .list_order_transitions(&subject(client_order_id, None).identity())
                .expect("a read"),
            []
        );
    }
    assert_eq!(store.jobs(100).expect("the jobs").len(), 11);

    // An order's first row goes in once, however often it is appended.
    let entry = subject("qf-entry-2", Some(Environment::Testnet));
    let (_, requested) = OrderLifecycle::requested(entry.clone(), 1_792_900_000_000);
    assert!(store.append_order_transition(&requested).expect("appended"));
    assert!(!store.append_order_transition(&requested).expect("again"));
    assert_eq!(
        store
            .list_order_transitions(&entry.identity())
            .expect("a read"),
        [requested]
    );

    CandleStore::init(&store).expect("second init");
    assert_eq!(store.migrations().expect("log").len(), 10);
}
