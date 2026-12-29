//! Schema 13 to schema 14: a store the build before the ledger entries
//! wrote (`tests/fixtures/sqlite/schema-13.sql`) gains the table of them,
//! and each of its position cycles the word for its accounting, and keeps
//! every row it held. Every cycle that build wrote is given what its own
//! document says of its PnL, so each still reads, the closed ones whose
//! accounting is not final are found, and the store takes its first ledger
//! entry with the cycle it settles.

use quantforge::model::execution::{
    Change, Commit, ExecutionUnit, LeaseAnswer, LeaseHolder, LeaseRequest, LedgerEntryRecord,
    Record,
};
use quantforge::model::futures::{
    AccountingStatus, LedgerEntry, LedgerKind, PnlFigure, PnlSource, PositionCycleId, ProfileId,
    RealizedPnl,
};
use quantforge::model::{Asset, Money};
use quantforge::storage::sqlite::SCHEMA_VERSION;
use quantforge::{CandleStore, ExecutionStore, StoreActivation, StoreControl};
use rust_decimal::Decimal;

use crate::migration::{everything, load, shape, tables, version};

/// After everything the fixture's store holds, its leases' ends included.
const LATER: i64 = 1_793_000_000_000;

fn cycle_id(number: u64) -> PositionCycleId {
    PositionCycleId::new(number).expect("a cycle id")
}

fn usdt(amount: &str, source: PnlSource) -> PnlFigure {
    let amount: Decimal = amount.parse().expect("a decimal");
    PnlFigure {
        amount: Money::new(amount, Asset::new("USDT").expect("an asset")),
        source,
    }
}

#[test]
fn a_schema_13_store_gains_the_ledger_entries_and_each_cycles_accounting_and_keeps_every_row() {
    let fresh_dir = tempfile::tempdir().expect("tempdir");
    let fresh = quantforge::SqliteStore::new(fresh_dir.path().join("market.sqlite"));
    CandleStore::init(&fresh).expect("fresh");
    let (_tempdir, store) = load(13);
    assert_eq!(version(&store), 13);
    let mut kept = tables(&store);
    assert!(!kept.iter().any(|held| held == "execution_ledger_entries"));
    kept.push("sqlite_sequence".to_string());
    let before: Vec<_> = kept.iter().map(|table| everything(&store, table)).collect();
    assert_eq!(everything(&store, "position_cycles").len(), 4);
    assert_eq!(everything(&store, "execution_operations").len(), 6);
    assert_eq!(everything(&store, "execution_fills").len(), 8);
    assert_eq!(everything(&store, "account_events").len(), 7);

    CandleStore::init(&store).expect("schema 14");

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
                assert_eq!(after.len(), rows_before.len() + 1, "one step logged");
            }
            // Every column a cycle had, as it was, and after them the one
            // the step adds: what each cycle's own document says.
            "position_cycles" => {
                let mut accounting = Vec::new();
                let mut had = Vec::new();
                for mut row in after {
                    accounting.push(row.pop().expect("the column the step adds"));
                    had.push(row);
                }
                assert_eq!(&had, rows_before, "{table}");
                assert_eq!(
                    accounting,
                    [
                        None,
                        Some("provisional".to_string()),
                        Some("final".to_string()),
                        None
                    ]
                );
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
    // The store stays as its operator left it: active, at its second epoch.
    let identity = store.store_identity().expect("identity");
    assert_eq!(identity.activation, StoreActivation::Active);
    assert_eq!(identity.activation_epoch.0, 2);

    // Every cycle that build wrote still reads, which a row whose columns
    // and document disagree never does, with the PnL it had.
    let cycle = |number: u64| {
        store
            .cycle(cycle_id(number))
            .expect("a read")
            .unwrap_or_else(|| panic!("cycle {number}"))
    };
    let status = |number: u64| cycle(number).record.cycle().pnl().map(RealizedPnl::status);
    assert_eq!(
        [2, 4, 5, 6].map(status),
        [
            None,
            Some(AccountingStatus::Provisional),
            Some(AccountingStatus::Final),
            None
        ]
    );
    // The closed ones whose accounting is not final: the one that build
    // recorded no PnL for, and the provisional one. The open one is not
    // among them, and the final one is done.
    let waiting = || -> Vec<u64> {
        store
            .provisional_cycles()
            .expect("a read")
            .iter()
            .map(|held| held.record.id().get())
            .collect()
    };
    assert_eq!(waiting(), [2, 4]);
    let open: Vec<u64> = store
        .open_cycles()
        .expect("a read")
        .iter()
        .map(|held| held.record.id().get())
        .collect();
    assert_eq!(open, [6]);
    // No cycle has a ledger entry, since no earlier build kept one, and
    // the operations that name a cycle are found.
    for number in [2, 4, 5, 6] {
        assert_eq!(
            store.ledger_entries(cycle_id(number)).expect("a read"),
            [],
            "cycle {number}"
        );
    }
    let operations = |number: u64| -> Vec<u64> {
        store
            .cycle_operations(cycle_id(number))
            .expect("a read")
            .iter()
            .map(|held| held.record.id().get())
            .collect()
    };
    assert_eq!(operations(2), [2]);
    assert!(operations(6).is_empty());

    // The store takes its first ledger entry, with the cycle it settles,
    // in one unit under the position's lease.
    let held = cycle(2);
    let key = held.record.key().clone();
    let request = LeaseRequest {
        key: key.clone(),
        profile: ProfileId::new("main").expect("a profile id"),
        holder: LeaseHolder::new("executor-c").expect("a holder"),
        ttl_ms: 30_000,
        now_ms: LATER,
    };
    let lease = match store.acquire_lease(&request).expect("an answer") {
        LeaseAnswer::Granted(lease) => lease,
        other => panic!("the lease is free: {other:?}"),
    };
    assert_eq!(lease.fence.get(), 3, "the token after the last one given");
    let funding = usdt("-0.01250000", PnlSource::IncomeRecords);
    let entry = LedgerEntry {
        exchange: key.instrument().exchange,
        id: "9001".to_string(),
        kind: LedgerKind::Funding,
        instrument: Some(key.instrument().clone()),
        amount: funding.amount.clone(),
        trade_id: None,
        order_id: None,
        time_ms: LATER - 1_000,
    };
    let recorded =
        LedgerEntryRecord::new(held.record.scope().clone(), entry, Some(held.record.id()))
            .expect("a record");
    let settled = RealizedPnl::from_components(
        Asset::new("USDT").expect("an asset"),
        Some(usdt("69.0726", PnlSource::Fills)),
        Some(usdt("0.1752", PnlSource::Fills)),
        Some(funding),
        Vec::new(),
    )
    .expect("a pnl")
    .finalize()
    .expect("final");
    let mut accounted = held.record.cycle().clone();
    accounted.set_pnl(settled).expect("its pnl");
    let successor = held.record.with_cycle(accounted).expect("a successor");
    let unit = ExecutionUnit::at(LATER)
        .under(lease.fence())
        .with(Change::new(Record::LedgerEntry(recorded.clone())))
        .with(Change::replace(Record::Cycle(successor), held.revision));
    assert_eq!(store.commit(&unit).expect("a commit"), Commit::Applied);
    assert_eq!(
        store
            .ledger_entry(held.record.scope(), &LedgerKind::Funding, "9001")
            .expect("a read"),
        Some(recorded.clone())
    );
    assert_eq!(
        store.ledger_entries(cycle_id(2)).expect("a read"),
        [recorded]
    );
    assert_eq!(status(2), Some(AccountingStatus::Final));
    assert_eq!(waiting(), [4]);

    CandleStore::init(&store).expect("second init");
    assert_eq!(store.migrations().expect("log").len(), 10);
}
