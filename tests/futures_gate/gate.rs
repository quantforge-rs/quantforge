//! The gate's run, the plan held to the matrix and to the fixtures it
//! names, and the controls: each shows that the gate fails, or does not
//! pass, where it must.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::json;

use crate::evidence::{self, RECORD, Tested};
use crate::parity;
use crate::plan::{self, FAMILIES, Held, Kind, Plan, STORY, Suite};
use crate::suites::{Cases, GateStore as _, caught};
use crate::support::Sqlite;
use crate::verdict::{Outcome, Runs, Store, all, same_rows, stores, summary};

/// Set to `1`, it fails a run in which any cell did not pass every kind of
/// evidence a run can be, for want of a PostgreSQL server too.
const STRICT: &str = "QUANTFORGE_TEST_FUTURES_GATE_STRICT";

fn set(variable: &str) -> bool {
    std::env::var(variable).ok().as_deref() == Some("1")
}

/// Whether a cell's verdict needs a PostgreSQL server.
fn needs_postgres(cell: &Held) -> bool {
    cell.backend.as_deref() == Some("postgres")
        || cell
            .checks
            .iter()
            .any(|check| check.suite == Suite::Identity)
}

// The gate. Every case the plan names runs once, a position's life once on
// each store that is there, and no cell fails. A cell that did not run did
// not for want of PostgreSQL alone, which is no pass: it is printed as not
// run and no record is written for it. A strict run fails on it, in any
// build. So does a build with PostgreSQL that must test it
// (`QUANTFORGE_TEST_POSTGRES_REQUIRED=1`) and is named no server; in the
// SQLite-only build that variable says nothing, as to every other test
// there, since `scripts/release-check.sh` runs both builds under one set of
// variables.
#[test]
fn every_cell_of_the_plan_passes_on_each_store_that_is_there() {
    // A record names the commit that was tested: the tree is that commit
    // before anything of it is read, and is still once everything has run.
    let ledger = std::env::var(RECORD).ok().filter(|path| !path.is_empty());
    let before = ledger
        .as_ref()
        .map(|_| evidence::tested().unwrap_or_else(|why| panic!("{RECORD}: {why}")));
    let plan = plan::load();
    let cases = Cases::load(&plan);
    let runs = Runs::of(&plan.held, &cases);
    println!("{}", summary(&plan, &runs));

    let (mut failed, mut not_run) = (Vec::new(), Vec::new());
    for cell in &plan.held {
        for kind in Kind::ALL {
            match runs.cell(cell, kind) {
                Some(Outcome::Failed(why)) => {
                    failed.push(format!("{} ({}): {why}", cell.cell, kind.as_str()));
                }
                Some(Outcome::NotRun(why)) => not_run.push((cell, kind, why)),
                Some(Outcome::Passed) | None => {}
            }
        }
    }
    assert!(
        failed.is_empty(),
        "{} verdicts failed:\n{}",
        failed.len(),
        failed.join("\n")
    );
    let no_server = runs.stores[&Store::Postgres].is_err();
    for (cell, kind, why) in &not_run {
        assert!(
            no_server && needs_postgres(cell),
            "{} ({}) did not run: {why}",
            cell.cell,
            kind.as_str()
        );
    }
    // SQLite is always there: every cell that needs nothing else passed.
    for cell in plan.held.iter().filter(|cell| !needs_postgres(cell)) {
        for kind in Kind::ALL {
            let verdict = runs.cell(cell, kind);
            assert!(
                verdict.as_ref().is_none_or(Outcome::passed),
                "{} ({}): {verdict:?}",
                cell.cell,
                kind.as_str()
            );
        }
    }
    println!(
        "{} cells held; {} verdicts not run for want of PostgreSQL",
        plan.held.len(),
        not_run.len()
    );
    if set(STRICT) {
        assert!(
            not_run.is_empty(),
            "{STRICT}: {} verdicts did not run, the first {} ({})",
            not_run.len(),
            not_run[0].0.cell,
            not_run[0].2
        );
    }
    if let (Some(path), Some(before)) = (ledger, before) {
        let tested = evidence::tested().unwrap_or_else(|why| panic!("{RECORD}: {why}"));
        evidence::unmoved(&before, &tested).unwrap_or_else(|why| panic!("{RECORD}: {why}"));
        let lines = evidence::records(&plan, &runs, &tested);
        let added = evidence::append(Path::new(&path), &lines).expect("the records appended");
        println!(
            "{added} records added to {path}, of the {} this run of {} passed",
            lines.len(),
            tested.commit
        );
    }
}

#[test]
fn the_plan_holds_every_cell_the_matrix_gives_the_story_on_a_futures_family() {
    let plan = plan::load();
    let matrix = parity::load_matrix();
    assert_eq!(plan.story, STORY);
    assert_eq!(
        plan.written_by,
        "spikes/futures-contract/conformance_cases.py"
    );
    assert_eq!(
        plan.matrix_revision, matrix.revision,
        "the plan was written for another revision of the matrix: write it again"
    );
    let cells = plan::cells_of_the_story(&matrix);
    assert!(cells.len() >= 94, "only {} cells", cells.len());
    let mut planned: Vec<&str> = plan
        .held
        .iter()
        .map(|cell| cell.cell.as_str())
        .chain(plan.not_run.iter().map(|cell| cell.cell.as_str()))
        .collect();
    planned.sort_unstable();
    let mut required: Vec<&str> = cells.iter().map(|cell| cell.id.as_str()).collect();
    required.sort_unstable();
    assert_eq!(
        planned, required,
        "a cell of the story is planned once, and no other"
    );

    for cell in &plan.held {
        let capability = plan::capability(&matrix, &cell.capability);
        let of = cells
            .iter()
            .find(|of| of.id == cell.cell)
            .expect("the cell");
        assert_eq!(of.capability, cell.capability, "{}", cell.cell);
        assert_eq!(capability.requires, cell.requires, "{}", cell.cell);
        // The cell's own values, which decide what is run for it and where.
        let stated: Vec<&str> = [Some(cell.family.as_str()), cell.side.as_deref()]
            .into_iter()
            .chain([cell.backend.as_deref()])
            .flatten()
            .collect();
        for value in &stated {
            assert!(
                of.values.iter().any(|held| held == value),
                "{}: {value}",
                cell.cell
            );
        }
        assert_eq!(
            of.values.len(),
            stated.len() + usize::from(capability.spans("venue")),
            "{}: every value of the cell but its venue is stated",
            cell.cell
        );
        assert_eq!(cell.records, cell.waits_for.is_none(), "{}", cell.cell);
        assert_eq!(
            cell.live.is_some(),
            cell.requires.iter().any(|kind| kind == "live"),
            "{}: where its live evidence comes from",
            cell.cell
        );
    }
    for cell in &plan.not_run {
        let capability = plan::capability(&matrix, &cell.capability);
        assert_eq!(capability.requires, cell.requires, "{}", cell.cell);
        assert!(
            !cell.held_by.is_empty() && !cell.why.is_empty(),
            "{}",
            cell.cell
        );
        assert!(
            !plan
                .held
                .iter()
                .any(|held| held.capability == cell.capability),
            "{}: a capability is run whole or not at all",
            cell.capability
        );
    }
}

#[test]
fn the_plan_names_the_other_models_fixtures_as_they_are_now() {
    let plan = plan::load();
    assert!(plan.sources.len() >= 5, "{}", plan.sources.len());
    for source in &plan.sources {
        assert_eq!(
            plan::digest(&source.fixture),
            source.sha256,
            "{} changed since the plan was written: write the plan again with \
             `python3 -I spikes/futures-contract/conformance_cases.py --write {}`",
            source.fixture,
            plan::FIXTURE
        );
        assert!(Suite::named(&source.suite).is_some(), "{}", source.suite);
    }
}

#[test]
fn every_case_the_plan_names_is_in_its_fixture_and_is_evidence_its_cell_requires() {
    let plan = plan::load();
    let cases = Cases::load(&plan);
    let stated: BTreeMap<&str, Vec<&str>> = plan
        .suites
        .iter()
        .map(|(suite, kinds)| (suite.as_str(), kinds.iter().map(String::as_str).collect()))
        .collect();
    let known: BTreeMap<&str, Vec<&str>> = Suite::ALL
        .into_iter()
        .map(|suite| {
            let kinds = suite.kinds().iter().map(|kind| kind.as_str()).collect();
            (suite.as_str(), kinds)
        })
        .collect();
    assert_eq!(stated, known, "what a suite's run is evidence of");

    for cell in &plan.held {
        let at = &cell.cell;
        assert!(!cell.checks.is_empty(), "{at}: nothing is checked");
        for check in &cell.checks {
            assert!(
                !check.positive.is_empty(),
                "{at}: no case shows {} done",
                check.operation
            );
            let both: Vec<_> = check
                .positive
                .iter()
                .filter(|name| check.edges.contains(name))
                .collect();
            assert!(both.is_empty(), "{at}: {both:?} are evidence and beside it");
            for name in check.cases() {
                assert!(
                    cases.has(check.suite, name),
                    "{at}: {} has no case {name}",
                    check.suite.as_str()
                );
            }
            assert!(
                plan.operations
                    .iter()
                    .any(|operation| operation.id == check.operation
                        && operation.capability == cell.capability),
                "{at}: {} is no operation of {}",
                check.operation,
                cell.capability
            );
        }
        // Every kind the cell requires that a run can be is some check's.
        for kind in Kind::ALL {
            let required = cell
                .requires
                .iter()
                .any(|required| required == kind.as_str());
            let provided = cell
                .checks
                .iter()
                .any(|check| check.suite.kinds().contains(&kind));
            assert!(
                !required || provided,
                "{at}: nothing is {} evidence",
                kind.as_str()
            );
        }
    }
    for row in &plan.supported {
        for of in &row.cases {
            for name in &of.names {
                let held = match Suite::named(&of.suite) {
                    Some(suite) => cases.has(suite, name),
                    // What only the crate's own tests can run: a mainnet case.
                    None => of.suite == "adapter" && cases.reads_any(name),
                };
                assert!(held, "{}: {} has no case {name}", row.what, of.suite);
            }
        }
    }
}

#[test]
fn every_promised_operation_has_a_case_that_shows_it_done_on_each_family_side_and_store() {
    let plan = plan::load();
    let promised = [
        "metadata",
        "account",
        "position",
        "leverage",
        "entry",
        "close",
        "stop_inspect",
        "stop_replace",
        "stop_recover",
        "liquidation",
        "private_recovery",
        "accounting",
    ];
    for operation in promised {
        assert!(
            plan.operations
                .iter()
                .any(|planned| planned.id == operation),
            "the story promises {operation}, and the plan has no such operation"
        );
    }
    for operation in &plan.operations {
        let sides: &[Option<&str>] = match operation.per.as_str() {
            "family" => &[None],
            "side" | "backend" => &[Some("long"), Some("short")],
            other => panic!("{}: an operation is not per {other}", operation.id),
        };
        let backends: &[Option<&str>] = match operation.per.as_str() {
            "backend" => &[Some("sqlite"), Some("postgres")],
            _ => &[None],
        };
        for family in FAMILIES {
            for side in sides {
                for backend in backends {
                    let shown = plan.held.iter().any(|cell| {
                        cell.capability == operation.capability
                            && cell.family == family
                            && cell.side.as_deref() == *side
                            && cell.backend.as_deref() == *backend
                            && cell.checks.iter().any(|check| {
                                check.operation == operation.id && !check.positive.is_empty()
                            })
                    });
                    assert!(
                        shown,
                        "no case shows {} done on {family} {side:?} {backend:?}",
                        operation.id
                    );
                }
            }
        }
    }
}

#[test]
fn the_two_inverse_contracts_of_different_worth_are_sized_apart_and_carried_through_each_store() {
    let plan = plan::load();
    let faces: BTreeMap<&str, &str> = plan
        .matched
        .contracts
        .iter()
        .filter(|contract| contract.line == "inverse")
        .map(|contract| {
            assert_eq!(
                contract.settle,
                contract.symbol.split("USD").next().expect("a coin")
            );
            (
                contract.symbol.as_str(),
                contract.face.as_deref().expect("a face value"),
            )
        })
        .collect();
    assert_eq!(
        faces,
        BTreeMap::from([("BTCUSD_PERP", "100"), ("ETHUSD_PERP", "10")])
    );
    for side in ["long", "short"] {
        let of = |symbol: &str| {
            let life = plan
                .matched
                .economics
                .iter()
                .find(|life| life.symbol == symbol && life.side == side);
            life.unwrap_or_else(|| panic!("no matched life of {symbol} {side}"))
        };
        let (btc, eth) = (of("BTCUSD_PERP"), of("ETHUSD_PERP"));
        assert_eq!(btc.face_value.as_deref(), Some("100"));
        assert_eq!(eth.face_value.as_deref(), Some("10"));
        // The same inputs, and never the same count of contracts.
        assert_ne!(
            btc.quantity["Contracts"], eth.quantity["Contracts"],
            "{side}"
        );
        assert_eq!(
            (btc.capital.asset.as_str(), eth.capital.asset.as_str()),
            ("BTC", "ETH")
        );
        assert_eq!(
            (btc.net.asset.as_str(), eth.net.asset.as_str()),
            ("BTC", "ETH")
        );
        let worth = |life: &plan::Economics| life.notional_usd.parse::<i64>().expect("whole USD");
        let step: i64 = btc.step_usd.parse().expect("whole USD");
        assert!(
            (worth(btc) - worth(eth)).abs() < step,
            "{side}: {} and {} USD are not the same exposure",
            btc.notional_usd,
            eth.notional_usd
        );
        // Each is carried through each store, with what it then holds.
        for backend in ["sqlite", "postgres"] {
            let cell = format!("futures.venue_equivalence/{backend}/inverse/{side}");
            let cell = plan.held.iter().find(|held| held.cell == cell);
            let cell = cell.unwrap_or_else(|| panic!("no cell of {backend} inverse {side}"));
            let lives: BTreeSet<&str> = cell
                .checks
                .iter()
                .filter(|check| check.suite == Suite::MatchedLives)
                .flat_map(|check| check.positive.iter().map(String::as_str))
                .collect();
            assert_eq!(
                lives,
                BTreeSet::from([btc.life.as_str(), eth.life.as_str()]),
                "{backend} {side}"
            );
        }
    }
    assert_eq!(plan.matched.inputs["capital_usd"], json!("15000"));
    assert_eq!(
        plan.matched.economics.len(),
        8,
        "four contracts, long and short"
    );
    for life in &plan.matched.economics {
        assert_eq!(
            life.line == "inverse",
            life.face_value.is_some(),
            "{}",
            life.life
        );
        assert!(
            plan.matched.stored_fills.contains_key(&life.life),
            "{}",
            life.life
        );
    }
}

#[test]
fn every_value_the_matrix_says_binance_lacks_is_shown_with_its_reason_and_its_other_source() {
    let plan = plan::load();
    let matrix = parity::load_matrix();
    let cases = Cases::load(&plan);
    let listed: Vec<(&str, &str, &str)> = matrix
        .optional_values
        .iter()
        .map(|value| {
            assert_eq!(value.venue, "binance");
            (
                value.field.as_str(),
                value.absent_when.as_str(),
                value.representation.as_str(),
            )
        })
        .collect();
    let shown: Vec<(&str, &str, &str)> = plan
        .optional_values
        .iter()
        .map(|value| {
            (
                value.field.as_str(),
                value.absent_when.as_str(),
                value.representation.as_str(),
            )
        })
        .collect();
    assert_eq!(shown, listed, "each value the matrix lists, and no other");
    for value in &plan.optional_values {
        assert!(!value.shown_as.is_empty() && !value.other_source.is_empty());
        assert!(!value.cases.is_empty(), "{}: no case shows it", value.field);
        for of in value.cases.iter().chain(&value.other_cases) {
            let suite = Suite::named(&of.suite);
            let suite = suite.unwrap_or_else(|| panic!("{}: no suite {}", value.field, of.suite));
            assert!(!of.names.is_empty(), "{}: {}", value.field, of.suite);
            for name in &of.names {
                assert!(cases.has(suite, name), "{}: no case {name}", value.field);
                // Each is a case some cell runs, so the gate's run holds it.
                let run = plan.held.iter().any(|cell| {
                    cell.checks
                        .iter()
                        .any(|check| check.suite == suite && check.cases().any(|held| held == name))
                });
                assert!(run, "{}: no cell runs {name}", value.field);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Controls: where the gate must not pass.

/// The held cell `id`, with one change made to it.
fn changed(plan: &Plan, id: &str, change: impl FnOnce(&mut Held)) -> Held {
    let mut cell = plan
        .held
        .iter()
        .find(|cell| cell.cell == id)
        .unwrap_or_else(|| panic!("the plan holds no {id}"))
        .clone();
    change(&mut cell);
    cell
}

#[test]
fn a_case_that_did_not_run_is_never_a_pass_and_nothing_at_all_is_a_failure() {
    let (passed, failed, not_run) = (
        Outcome::Passed,
        Outcome::Failed("it differs".to_string()),
        Outcome::NotRun("no server".to_string()),
    );
    assert_eq!(all([passed.clone(), passed.clone()]), passed);
    assert_eq!(all([passed.clone(), not_run.clone()]), not_run);
    assert_eq!(
        all([not_run.clone(), passed.clone(), failed.clone()]),
        failed
    );
    assert!(matches!(all([]), Outcome::Failed(_)));
    assert!(!not_run.passed() && !failed.passed());
}

#[test]
fn a_check_with_no_case_that_shows_its_operation_done_fails_whatever_runs_beside_it() {
    let plan = plan::load();
    let cases = Cases::load(&plan);
    let id = "futures.leverage/binance/inverse";
    let whole = changed(&plan, id, |_| {});
    let runs = Runs::of(std::slice::from_ref(&whole), &cases);
    assert_eq!(runs.cell(&whole, Kind::Replay), Some(Outcome::Passed));
    // The same cases, all of them moved beside the evidence.
    let hollow = changed(&plan, id, |cell| {
        for check in &mut cell.checks {
            let moved = std::mem::take(&mut check.positive);
            check.edges.extend(moved);
        }
    });
    let runs = Runs::of(std::slice::from_ref(&hollow), &cases);
    let verdict = runs.cell(&hollow, Kind::Replay);
    assert!(
        matches!(&verdict, Some(Outcome::Failed(why)) if why.contains("no case that shows leverage done")),
        "{verdict:?}"
    );
    // A cell with no check at all is no pass either.
    let empty = changed(&plan, id, |cell| cell.checks.clear());
    let runs = Runs::of(std::slice::from_ref(&empty), &cases);
    assert!(matches!(
        runs.cell(&empty, Kind::Replay),
        Some(Outcome::Failed(_))
    ));
    // And a kind the capability does not require has no verdict.
    assert_eq!(runs.cell(&whole, Kind::RealStore), None);
}

#[test]
fn a_case_the_plan_names_and_no_fixture_has_fails() {
    let plan = plan::load();
    let cases = Cases::load(&plan);
    for (id, kind) in [
        ("futures.position/binance/linear/long", Kind::Replay),
        ("futures.sizing/binance/inverse/short", Kind::Replay),
        ("futures.entry/binance/sqlite/linear/short", Kind::RealStore),
    ] {
        let cell = changed(&plan, id, |cell| {
            cell.checks[0].positive[0].push_str("-that-nobody-wrote");
        });
        let runs = Runs::of(std::slice::from_ref(&cell), &cases);
        let verdict = runs.cell(&cell, kind);
        assert!(
            matches!(&verdict, Some(Outcome::Failed(why)) if why.contains("has no such case")),
            "{id}: {verdict:?}"
        );
    }
}

#[test]
fn a_cell_whose_store_is_not_there_is_not_run_and_never_recorded() {
    let plan = plan::load();
    let cases = Cases::load(&plan);
    let cells: Vec<Held> = [
        "futures.venue_equivalence/sqlite/inverse/long",
        "futures.venue_equivalence/postgres/inverse/long",
        "futures.backend_identity/binance/inverse/long",
    ]
    .into_iter()
    .map(|id| {
        changed(&plan, id, |cell| {
            // One life is enough to tell.
            for check in &mut cell.checks {
                check.positive.truncate(1);
            }
        })
    })
    .collect();
    let mut without = stores();
    without.insert(
        Store::Postgres,
        Err("no server in this control".to_string()),
    );
    let runs = Runs::on(&cells, &cases, without);
    let not_run = Some(Outcome::NotRun("no server in this control".to_string()));
    assert_eq!(runs.cell(&cells[0], Kind::Replay), Some(Outcome::Passed));
    assert_eq!(runs.cell(&cells[0], Kind::RealStore), Some(Outcome::Passed));
    assert_eq!(runs.cell(&cells[1], Kind::Replay), not_run);
    assert_eq!(runs.cell(&cells[1], Kind::RealStore), not_run);
    assert_eq!(runs.cell(&cells[2], Kind::RealStore), not_run);

    let tested = Tested {
        commit: "0123456789abcdef0123456789abcdef01234567".to_string(),
        date: "2026-12-29".to_string(),
    };
    let ran = Plan {
        held: cells,
        ..plan::load()
    };
    let lines = evidence::records(&ran, &runs, &tested);
    let records: Vec<parity::Record> = parity::parse_evidence(&lines.join("\n"))
        .into_iter()
        .map(|record| record.expect("a record the ledger reads"))
        .collect();
    let written: Vec<(&str, &str)> = records
        .iter()
        .map(|record| (record.cell.as_str(), record.kind.as_str()))
        .collect();
    assert_eq!(
        written,
        [
            ("futures.venue_equivalence/sqlite/inverse/long", "replay"),
            (
                "futures.venue_equivalence/sqlite/inverse/long",
                "real_store"
            ),
        ]
    );
    for record in &records {
        assert_eq!(record.result, parity::Outcome::Pass);
        assert_eq!(
            (record.story.as_str(), record.matrix_revision),
            (STORY, plan.matrix_revision)
        );
        assert_eq!(
            (&record.commit, &record.date),
            (&tested.commit, &tested.date)
        );
        assert_eq!(record.fixture.as_deref(), Some(plan::FIXTURE));
        let real = record.kind == parity::EvidenceKind::RealStore;
        let version = real.then(|| rusqlite::version().to_string());
        assert_eq!(record.backend_version, version);
        assert_eq!(
            (
                &record.environment,
                &record.platform,
                &record.digest,
                &record.note
            ),
            (&None, &None, &None, &None)
        );
    }
}

#[test]
fn a_cell_that_waits_for_what_is_not_written_is_run_and_never_recorded() {
    let plan = plan::load();
    let cases = Cases::load(&plan);
    let id = "futures.entry/binance/sqlite/inverse/short";
    let cell = changed(&plan, id, |cell| {
        cell.checks
            .retain(|check| check.suite == Suite::MatchedLives);
    });
    assert!(
        !cell.records && cell.waits_for.is_some(),
        "{id} waits for its executor"
    );
    let runs = Runs::of(std::slice::from_ref(&cell), &cases);
    assert_eq!(runs.cell(&cell, Kind::Replay), Some(Outcome::Passed));
    assert_eq!(runs.cell(&cell, Kind::RealStore), Some(Outcome::Passed));
    let tested = Tested {
        commit: "0123456789abcdef0123456789abcdef01234567".to_string(),
        date: "2026-12-29".to_string(),
    };
    let ran = Plan {
        held: vec![cell],
        ..plan::load()
    };
    assert_eq!(
        evidence::records(&ran, &runs, &tested),
        Vec::<String>::new()
    );
    // Every cell the plan records is one whose capability names no such
    // wait, and every capability is recorded whole or not at all.
    let mut by_capability: BTreeMap<&str, BTreeSet<bool>> = BTreeMap::new();
    for cell in &plan.held {
        by_capability
            .entry(&cell.capability)
            .or_default()
            .insert(cell.records);
    }
    for (capability, records) in by_capability {
        assert_eq!(
            records.len(),
            1,
            "{capability} is recorded for some cells only"
        );
    }
}

#[test]
fn an_answer_of_another_contracts_formula_fails_its_matched_case() {
    let plan = plan::load();
    let whole = Cases::load(&plan);
    let (btc, eth) = (
        "matched-inverse-BTCUSD_PERP-long",
        "matched-inverse-ETHUSD_PERP-long",
    );
    assert_eq!(whole.model(Suite::MatchedSizing, eth), Ok(()));
    let quantity = |plan: &Plan, id: &str| {
        let case = plan.matched.sizing.iter().find(|case| case["id"] == id);
        case.expect("the case")["result"]["qty"].clone()
    };
    assert_ne!(quantity(&plan, btc), quantity(&plan, eth));

    // The count of the 100 USD contract, expected of the 10 USD one.
    let mut copied = plan::load();
    let count = quantity(&plan, btc);
    for case in &mut copied.matched.sizing {
        if case["id"] == eth {
            case["result"]["qty"] = count.clone();
        }
    }
    let failed = Cases::load(&copied).model(Suite::MatchedSizing, eth);
    assert!(failed.is_err(), "a copied contract count passed");

    // What the cycle made, as a tenth of it: a face value of 100 for 10.
    let mut copied = plan::load();
    for case in &mut copied.matched.accounting {
        if case["name"] == eth {
            let gross = &mut case["expected"]["pnl"]["gross"]["amount"]["amount"];
            *gross = json!(format!("{}0", gross.as_str().expect("an amount")));
        }
    }
    let failed = Cases::load(&copied).model(Suite::MatchedAccounting, eth);
    assert!(failed.is_err(), "a copied face value passed the accounting");

    // A fill the store would have to hold in another unit.
    let mut copied = plan::load();
    let fill = &mut copied.matched.stored_fills.get_mut(eth).expect("the fills")[0];
    let contracts = fill["quantity"]["Contracts"].clone();
    fill["quantity"] = json!({ "Base": contracts });
    let failed = Cases::load(&copied).on(&Sqlite::new(), Suite::MatchedLives, eth);
    let failed = failed.expect_err("a fill in another unit passed");
    assert!(failed.contains("as the store holds it"), "{failed}");
    assert_eq!(whole.on(&Sqlite::new(), Suite::MatchedLives, eth), Ok(()));
}

#[test]
fn the_same_life_leaves_the_same_rows_in_two_stores_and_one_changed_value_is_told() {
    let plan = plan::load();
    let cases = Cases::load(&plan);
    let name = "matched-inverse-ETHUSD_PERP-short";
    let (first, second) = (Sqlite::new(), Sqlite::new());
    for store in [&first, &second] {
        assert_eq!(cases.on(store, Suite::MatchedLives, name), Ok(()));
    }
    let (left, mut right) = (first.rows(), second.rows());
    assert_eq!(same_rows(name, &left, &right), Outcome::Passed);
    for table in [
        "execution_fills",
        "execution_orders",
        "position_cycles",
        "signal_inbox",
    ] {
        assert!(!left[table].is_empty(), "the life leaves rows in {table}");
    }

    // One value of one fill, changed in one of the two.
    let fill = right.get_mut("execution_fills").expect("the fills");
    let last = fill[0].len() - 1;
    fill[0][last] = quantforge::model::TransferValue::Text("changed".to_string());
    let differs = same_rows(name, &left, &right);
    assert!(
        matches!(&differs, Outcome::Failed(why) if why.contains("row 1 of execution_fills differs")),
        "{differs:?}"
    );
    // A row that one of the two lacks.
    let mut short = second.rows();
    short.get_mut("execution_orders").expect("the orders").pop();
    assert!(matches!(same_rows(name, &left, &short), Outcome::Failed(_)));
    // And two stores that hold nothing agree on nothing.
    let empty = Sqlite::new().rows();
    assert!(matches!(
        same_rows(name, &empty, &empty),
        Outcome::Failed(_)
    ));
}

#[test]
fn a_failing_case_is_caught_with_what_it_said() {
    assert_eq!(caught(|| ()), Ok(()));
    assert_eq!(
        caught(|| panic!("the stop is {}", "200.0000")),
        Err("the stop is 200.0000".to_string())
    );
    assert_eq!(caught(|| panic!("no words")), Err("no words".to_string()));
    let other = caught(|| std::panic::panic_any(7_u8));
    assert_eq!(other, Err("it failed, and did not say why".to_string()));
}

#[test]
fn records_are_appended_once_each_and_name_a_tree_that_is_a_commit() {
    let dir = tempfile::tempdir().expect("a directory");
    let ledger = dir.path().join("evidence.jsonl");
    let lines = [r#"{"cell":"a"}"#.to_string(), r#"{"cell":"b"}"#.to_string()];
    assert_eq!(evidence::append(&ledger, &lines[..1]).expect("appended"), 1);
    assert_eq!(evidence::append(&ledger, &lines).expect("appended"), 1);
    assert_eq!(evidence::append(&ledger, &lines).expect("appended"), 0);
    let twice = [
        lines[1].clone(),
        r#"{"cell":"c"}"#.to_string(),
        r#"{"cell":"c"}"#.to_string(),
    ];
    assert_eq!(evidence::append(&ledger, &twice).expect("appended"), 1);
    let written = std::fs::read_to_string(&ledger).expect("the ledger");
    assert_eq!(
        written,
        "{\"cell\":\"a\"}\n{\"cell\":\"b\"}\n{\"cell\":\"c\"}\n"
    );

    // What a file holds is never written again: a last line without its
    // end is given one, and the new lines follow it.
    let open = dir.path().join("open.jsonl");
    std::fs::write(&open, "{\"cell\":\"z\"}").expect("a file");
    assert_eq!(evidence::append(&open, &lines[..1]).expect("appended"), 1);
    let written = std::fs::read_to_string(&open).expect("the file");
    assert_eq!(written, "{\"cell\":\"z\"}\n{\"cell\":\"a\"}\n");

    // A tree with a change of its own is no commit, and nothing is recorded
    // of it.
    assert_eq!(evidence::whole(""), Ok(()));
    assert_eq!(evidence::whole("\n"), Ok(()));
    for changed in [
        " M src/lib.rs",
        "?? notes.txt",
        "A  tests/new.rs\n M Cargo.toml",
    ] {
        let refused = evidence::whole(changed).expect_err("a tree with changes");
        assert!(
            refused.contains("changes that no commit holds") && refused.contains(changed),
            "{refused}"
        );
    }
    // Nor of a tree that was at another commit before the run read its
    // inputs than once it had ended.
    let at = |commit: &str| Tested {
        commit: commit.repeat(40),
        date: "2026-12-29".to_string(),
    };
    assert_eq!(evidence::unmoved(&at("a"), &at("a")), Ok(()));
    let moved = evidence::unmoved(&at("a"), &at("b")).expect_err("a tree that moved");
    assert!(
        moved.contains(&"a".repeat(40)) && moved.contains(&"b".repeat(40)),
        "{moved}"
    );
    // Where this tree is one, the commit it names is a whole SHA.
    if let Ok(tested) = evidence::tested() {
        assert_eq!(tested.commit.len(), 40, "{}", tested.commit);
        assert!(tested.commit.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(tested.date.len(), 10, "{}", tested.date);
    }
}

// The gate's run and the live test may end together, and each appends its
// records to the one file: writers that hold the file's lock from their
// reading to their write, and write nothing but their own new lines, lose
// none and write none twice.
#[test]
fn writers_that_append_at_once_lose_none_of_each_others_records() {
    let dir = tempfile::tempdir().expect("a directory");
    let ledger = dir.path().join("evidence.jsonl");
    let (writers, each) = (8_usize, 25_usize);
    std::thread::scope(|scope| {
        for writer in 0..writers {
            let ledger = &ledger;
            scope.spawn(move || {
                for record in 0..each {
                    let line = format!(r#"{{"cell":"{writer}/{record}"}}"#);
                    // Each line once, and once more with the one before it.
                    let before = format!(r#"{{"cell":"{writer}/{}"}}"#, record.saturating_sub(1));
                    let added = evidence::append(ledger, &[before, line]).expect("appended");
                    assert_eq!(added, 1, "writer {writer}, record {record}");
                }
            });
        }
    });
    let written = std::fs::read_to_string(&ledger).expect("the ledger");
    let lines: BTreeSet<&str> = written.lines().collect();
    assert_eq!(written.lines().count(), writers * each, "no line twice");
    assert_eq!(lines.len(), writers * each, "and none lost");
}

/// Names the ledger the child below appends to, and which writer it is.
const APPENDER: &str = "QUANTFORGE_TEST_FUTURES_GATE_APPENDER";

/// The records every appender of a test writes, one at a time.
const SHARED_RECORDS: usize = 30;

/// Not a test: the child the test below starts, which returns at once
/// everywhere else. It appends the records every appender has, one call
/// each, and a record of its own after each.
#[test]
fn appender() {
    let Ok(told) = std::env::var(APPENDER) else {
        return;
    };
    let (writer, ledger) = told.split_once(' ').expect("a writer and a ledger");
    for record in 0..SHARED_RECORDS {
        let shared = format!(r#"{{"cell":"shared/{record}"}}"#);
        let own = format!(r#"{{"cell":"{writer}/{record}"}}"#);
        evidence::append(Path::new(ledger), &[shared]).expect("appended");
        assert_eq!(
            evidence::append(Path::new(ledger), &[own]).expect("appended"),
            1
        );
    }
}

// Under cargo-nextest every test is a process of its own, so the gate and
// the live test are two processes that append to one ledger. Processes that
// all append the same records at once write each of them once, and lose
// none of their own.
#[test]
fn processes_that_append_at_once_write_each_record_once() {
    let dir = tempfile::tempdir().expect("a directory");
    let ledger = dir.path().join("evidence.jsonl");
    let writers = 6_usize;
    let mut children: Vec<std::process::Child> = (0..writers)
        .map(|writer| {
            std::process::Command::new(std::env::current_exe().expect("this test binary"))
                .args(["gate::appender", "--exact", "--nocapture"])
                .env(APPENDER, format!("{writer} {}", ledger.display()))
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("an appender")
        })
        .collect();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    for (writer, child) in children.iter_mut().enumerate() {
        let end = loop {
            match child.try_wait().expect("the appender's end") {
                Some(end) => break end,
                None if std::time::Instant::now() >= deadline => {
                    let _ = child.kill();
                    panic!("appender {writer} did not end in time");
                }
                None => std::thread::sleep(std::time::Duration::from_millis(20)),
            }
        };
        assert!(end.success(), "appender {writer}: {end:?}");
    }
    let written = std::fs::read_to_string(&ledger).expect("the ledger");
    let lines: BTreeSet<&str> = written.lines().collect();
    assert_eq!(
        written.lines().count(),
        lines.len(),
        "a record was written twice"
    );
    assert_eq!(
        lines.len(),
        SHARED_RECORDS * (writers + 1),
        "a record was lost"
    );
    for record in 0..SHARED_RECORDS {
        let shared = format!(r#"{{"cell":"shared/{record}"}}"#);
        assert!(lines.contains(shared.as_str()), "{shared}");
    }
}
