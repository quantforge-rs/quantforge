//! Schema 12 to schema 13: a store the build before the account log wrote
//! (`tests/fixtures/sqlite/schema-12.sql`) gains the log, and keeps every
//! row it held: its runs, its jobs, its execution store's records and its
//! order journal among them. No run that build drove has a row in the log,
//! a row appended twice is held once, and the orders that build left open
//! are found, each where its last row left it.

use quantforge::model::KeyFingerprint;
use quantforge::storage::sqlite::SCHEMA_VERSION;
use quantforge::{
    AccountEvent, AccountEventKind, AccountFeed, AccountRecord, CandleStore, Environment,
    ExchangeId, OrderScope, OrderStatus, RunJournalStore, StoreControl, Symbol, VenueAccountId,
};

use crate::migration::{everything, load, shape, tables, version};

#[test]
fn a_schema_12_store_gains_the_account_log_and_keeps_every_row() {
    let fresh_dir = tempfile::tempdir().expect("tempdir");
    let fresh = quantforge::SqliteStore::new(fresh_dir.path().join("market.sqlite"));
    CandleStore::init(&fresh).expect("fresh");
    let (_tempdir, store) = load(12);
    assert_eq!(version(&store), 12);
    let mut kept = tables(&store);
    assert!(!kept.iter().any(|held| held == "account_events"));
    kept.push("sqlite_sequence".to_string());
    let before: Vec<_> = kept.iter().map(|table| everything(&store, table)).collect();
    assert_eq!(everything(&store, "bot_runs").len(), 2);
    assert_eq!(everything(&store, "order_transitions").len(), 6);

    CandleStore::init(&store).expect("schema 13");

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
                assert_eq!(after.len(), rows_before.len() + 2, "two steps logged");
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
        (4..14).map(|from| (from, from + 1)).collect::<Vec<_>>()
    );

    // No run the earlier build drove has a row: nothing is made up of what
    // its exchange told it.
    for run_id in ["run-a", "run-b"] {
        for kind in AccountEventKind::ALL {
            assert_eq!(
                store.list_account_events(run_id, kind, 10).expect("a read"),
                []
            );
        }
    }

    // What that build's order journal leaves open: a limit buy filled in
    // part, and a sell nothing answered, but not the one refused.
    let mut scope = OrderScope {
        exchange: ExchangeId::BinanceSpot,
        environment: Some(Environment::Testnet),
        account: Some(VenueAccountId::KeyFingerprint(
            KeyFingerprint::new("abcdefabcdefabcd").expect("fingerprint"),
        )),
        symbol: Symbol::new("BTCUSDT").expect("symbol"),
    };
    let open: Vec<(String, OrderStatus, String)> = store
        .unsettled_orders(&scope)
        .expect("a read")
        .into_iter()
        .map(|row| {
            (
                row.subject.client_order_id,
                row.to,
                row.executed_qty.to_string(),
            )
        })
        .collect();
    assert_eq!(
        open,
        [
            (
                "qf-place-1".to_string(),
                OrderStatus::PartiallyFilled,
                "0.00400000".to_string()
            ),
            (
                "qf-place-3".to_string(),
                OrderStatus::PendingNew,
                "0".to_string()
            ),
        ]
    );
    scope.account = None;
    assert_eq!(store.unsettled_orders(&scope).expect("a read"), []);

    // A row goes in once, however often it is appended.
    let ended = AccountRecord::new(
        "run-b",
        AccountEvent::Feed(AccountFeed::Ended),
        None,
        1_792_900_000_000,
    );
    assert!(store.append_account_event(&ended).expect("appended"));
    assert!(!store.append_account_event(&ended).expect("again"));
    assert_eq!(
        store
            .list_account_events("run-b", AccountEventKind::Feed, 10)
            .expect("a read"),
        [ended]
    );

    CandleStore::init(&store).expect("second init");
    assert_eq!(store.migrations().expect("log").len(), 10);
}
