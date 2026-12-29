//! `docs/futures-conformance.md` held to the plan, the matrix and the
//! evidence ledger: its tables are generated, each between a pair of
//! markers, and rewritten with `UPDATE_SNAPSHOTS=1`. The words around them
//! are the page's own.

use std::collections::{BTreeMap, BTreeSet};

use crate::evidence;
use crate::parity;
use crate::plan::{self, FIXTURE, Held, Named, Plan};

pub(crate) const PAGE: &str = "docs/futures-conformance.md";

/// Whether this run rewrites the generated tables. Value-based on purpose:
/// a leftover `UPDATE_SNAPSHOTS=0` in the shell must not switch the guard
/// off.
fn updating() -> bool {
    matches!(
        std::env::var("UPDATE_SNAPSHOTS").ok().as_deref(),
        Some("1") | Some("true")
    )
}

fn row(cells: &[String]) -> String {
    format!("| {} |\n", cells.join(" | "))
}

fn table(header: &[&str], rows: Vec<Vec<String>>) -> String {
    let mut out = row(&header
        .iter()
        .map(|cell| (*cell).to_string())
        .collect::<Vec<_>>());
    out.push_str(&row(&vec!["---".to_string(); header.len()]));
    for cells in rows {
        out.push_str(&row(&cells));
    }
    out
}

fn code(text: &str) -> String {
    format!("`{text}`")
}

fn named(cases: &[Named]) -> String {
    cases
        .iter()
        .map(|of| {
            let names: Vec<String> = of.names.iter().map(|name| code(name)).collect();
            format!("{}: {}", of.suite, names.join(", "))
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn operations(plan: &Plan) -> String {
    table(
        &["Operation", "Cells of", "What a passing case shows"],
        plan.operations
            .iter()
            .map(|operation| {
                vec![
                    code(&operation.id),
                    code(&operation.capability),
                    operation.what.clone(),
                ]
            })
            .collect(),
    )
}

/// One operation of a capability: the cases that show it done on any of
/// its cells, those run beside them, and the suites that run them.
#[derive(Default)]
struct Checked<'p> {
    operation: &'p str,
    done: BTreeSet<&'p str>,
    beside: BTreeSet<&'p str>,
    suites: BTreeSet<&'static str>,
}

/// The held cells of each capability, in the plan's order.
fn by_capability(plan: &Plan) -> Vec<(&str, Vec<&Held>)> {
    let mut found: Vec<(&str, Vec<&Held>)> = Vec::new();
    for cell in &plan.held {
        match found
            .iter_mut()
            .find(|(capability, _)| *capability == cell.capability)
        {
            Some((_, cells)) => cells.push(cell),
            None => found.push((&cell.capability, vec![cell])),
        }
    }
    found
}

fn cells(plan: &Plan, recorded: &[(String, String)]) -> String {
    let rows = by_capability(plan)
        .into_iter()
        .map(|(capability, cells)| {
            // Each operation with the cases of all its cells, counted once.
            let mut checked: Vec<Checked<'_>> = Vec::new();
            for check in cells.iter().flat_map(|cell| &cell.checks) {
                let known = checked
                    .iter()
                    .position(|of| of.operation == check.operation);
                let at = known.unwrap_or_else(|| {
                    checked.push(Checked {
                        operation: &check.operation,
                        ..Checked::default()
                    });
                    checked.len() - 1
                });
                let of = &mut checked[at];
                of.done.extend(check.positive.iter().map(String::as_str));
                of.beside.extend(check.edges.iter().map(String::as_str));
                of.suites.insert(check.suite.as_str());
            }
            let checked = checked
                .into_iter()
                .map(|of| {
                    let suites: Vec<String> = of.suites.into_iter().map(code).collect();
                    let beside = match of.beside.len() {
                        0 => String::new(),
                        count => format!(" and {count} beside them"),
                    };
                    format!(
                        "{}: {} that show it done{beside}, of {}",
                        code(of.operation),
                        of.done.len(),
                        suites.join(", ")
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            let first = cells[0];
            let ledger = match &first.waits_for {
                Some(why) => format!("no: {why}"),
                None => {
                    let kinds = first.requires.iter().map(|kind| {
                        let held = cells
                            .iter()
                            .filter(|cell| recorded.contains(&(cell.cell.clone(), kind.clone())))
                            .count();
                        format!("{kind} {held} of {}", cells.len())
                    });
                    format!("yes: {}", kinds.collect::<Vec<_>>().join(", "))
                }
            };
            let live = match &first.live {
                None => "none is required".to_string(),
                Some(live) if live.keys => format!("{}, with an account's keys", code(&live.by)),
                Some(live) => format!("{}, without a key", code(&live.by)),
            };
            vec![
                code(capability),
                cells.len().to_string(),
                checked,
                first.requires.join(", "),
                live,
                ledger,
            ]
        })
        .collect();
    table(
        &[
            "Capability",
            "Cells",
            "Checked by",
            "Requires",
            "Live evidence by",
            "Recorded in the ledger",
        ],
        rows,
    )
}

fn not_run(plan: &Plan) -> String {
    let mut found: Vec<(&str, usize, &str, &str, &[String])> = Vec::new();
    for cell in &plan.not_run {
        match found
            .iter_mut()
            .find(|(capability, ..)| *capability == cell.capability)
        {
            Some((_, count, ..)) => *count += 1,
            None => found.push((
                &cell.capability,
                1,
                &cell.held_by,
                &cell.why,
                &cell.requires,
            )),
        }
    }
    table(
        &[
            "Capability",
            "Cells",
            "Requires",
            "Held by",
            "Why the gate does not run it",
        ],
        found
            .into_iter()
            .map(|(capability, count, held_by, why, requires)| {
                vec![
                    code(capability),
                    count.to_string(),
                    requires.join(", "),
                    code(held_by),
                    why.to_string(),
                ]
            })
            .collect(),
    )
}

fn supported(plan: &Plan) -> String {
    table(
        &["", "USDⓈ-M (linear)", "COIN-M (inverse)", "Shown by"],
        plan.supported
            .iter()
            .map(|row| {
                vec![
                    row.what.clone(),
                    row.linear.clone(),
                    row.inverse.clone(),
                    named(&row.cases),
                ]
            })
            .collect(),
    )
}

fn optional_values(plan: &Plan) -> String {
    table(
        &[
            "Value",
            "Absent when",
            "Shown as",
            "Shown by",
            "Read instead",
            "Shown by",
        ],
        plan.optional_values
            .iter()
            .map(|value| {
                vec![
                    value.field.clone(),
                    value.absent_when.clone(),
                    format!("{}: {}", value.representation, value.shown_as),
                    named(&value.cases),
                    value.other_source.clone(),
                    named(&value.other_cases),
                ]
            })
            .collect(),
    )
}

fn matched(plan: &Plan) -> String {
    let unit = |name: &str| match name {
        "Base" => "base asset",
        "Contracts" => "contracts",
        other => panic!("no quantity is in {other}"),
    };
    table(
        &[
            "Contract",
            "Side",
            "A contract is worth",
            "Capital",
            "Quantity",
            "Worth in USD",
            "Net of the cycle",
        ],
        plan.matched
            .economics
            .iter()
            .map(|life| {
                let (name, quantity) = life.quantity.iter().next().expect("a quantity");
                vec![
                    code(&life.symbol),
                    life.side.clone(),
                    life.face_value
                        .as_ref()
                        .map_or_else(|| "—".to_string(), |face| format!("{face} USD")),
                    format!("{} {}", life.capital.amount, life.capital.asset),
                    format!("{quantity} {}", unit(name)),
                    life.notional_usd.clone(),
                    format!("{} {}", life.net.amount, life.net.asset),
                ]
            })
            .collect(),
    )
}

fn evidence_revision(
    plan: &Plan,
    matrix: &parity::Matrix,
    recorded: &[(String, String)],
) -> String {
    let mut out = format!(
        "- The matrix: revision {}, of `{}`.\n- The plan: `{FIXTURE}`, `{}`.\n",
        matrix.revision,
        parity::MATRIX,
        plan::digest(FIXTURE)
    );
    for source in &plan.sources {
        out.push_str(&format!(
            "- The cases of `{}`: `{}`, `{}`.\n",
            source.suite, source.fixture, source.sha256
        ));
    }
    let held: BTreeSet<&str> = plan.held.iter().map(|cell| cell.cell.as_str()).collect();
    let mut by_kind: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (cell, kind) in recorded {
        if held.contains(cell.as_str()) {
            by_kind.entry(kind).or_default().insert(cell);
        }
    }
    let recordable = plan.held.iter().filter(|cell| cell.records).count();
    if by_kind.is_empty() {
        out.push_str(&format!(
            "- The ledger: no record of {} yet, for any of the {recordable} cells it may record.\n",
            plan.story
        ));
    } else {
        let kinds: Vec<String> = by_kind
            .iter()
            .map(|(kind, cells)| format!("{kind} for {}", cells.len()))
            .collect();
        out.push_str(&format!(
            "- The ledger: passing records of {} for {} of the {recordable} cells it may record.\n",
            plan.story,
            kinds.join(", ")
        ));
    }
    for blocker in &matrix.blockers {
        let narrowed: Vec<String> = blocker
            .cells
            .iter()
            .map(|(axis, value)| format!("{axis} {value}"))
            .collect();
        if plan
            .held
            .iter()
            .any(|cell| cell.capability == blocker.capability)
        {
            out.push_str(&format!(
                "- Blocked by unverified item {}: `{}` ({}). {}.\n",
                blocker.item,
                blocker.capability,
                narrowed.join(", "),
                blocker.effect
            ));
        }
    }
    out
}

/// Every generated table of the page, by the name its markers carry.
pub(crate) fn blocks(plan: &Plan) -> Vec<(&'static str, String)> {
    let matrix = parity::load_matrix();
    let recorded = evidence::recorded();
    vec![
        ("operations", operations(plan)),
        ("cells", cells(plan, &recorded)),
        ("not run", not_run(plan)),
        ("supported", supported(plan)),
        ("optional values", optional_values(plan)),
        ("matched", matched(plan)),
        (
            "evidence revision",
            evidence_revision(plan, &matrix, &recorded),
        ),
    ]
}

/// The page with the block `name` holding `text`, or why it cannot.
fn with_block(page: &str, name: &str, text: &str) -> Result<String, String> {
    let (begin, end) = (
        format!("<!-- begin: {name} -->\n"),
        format!("<!-- end: {name} -->"),
    );
    let start = page
        .find(&begin)
        .ok_or_else(|| format!("{PAGE} has no `{}`", begin.trim_end()))?
        + begin.len();
    let stop = page[start..]
        .find(&end)
        .ok_or_else(|| format!("{PAGE} has no `{end}`"))?
        + start;
    Ok(format!("{}{text}{}", &page[..start], &page[stop..]))
}

#[test]
fn the_page_shows_the_plan_the_matrix_and_the_ledger_as_they_are() {
    let plan = plan::load();
    let page = parity::read(PAGE);
    let mut generated = page.clone();
    for (name, text) in blocks(&plan) {
        generated =
            with_block(&generated, name, &text).unwrap_or_else(|problem| panic!("{problem}"));
    }
    if updating() {
        std::fs::write(parity::path(PAGE), &generated).expect("write the page");
        return;
    }
    if generated != page {
        let line = page
            .lines()
            .zip(generated.lines())
            .position(|(old, new)| old != new)
            .unwrap_or_else(|| page.lines().count().min(generated.lines().count()));
        panic!(
            "{PAGE} differs from line {}; run `UPDATE_SNAPSHOTS=1 cargo test --test futures_gate page::`",
            line + 1
        );
    }
}

#[test]
fn a_page_without_a_table_s_markers_is_refused() {
    let page = "# A page\n\n<!-- begin: cells -->\nold\n<!-- end: cells -->\n";
    assert_eq!(
        with_block(page, "cells", "new\n").as_deref(),
        Ok("# A page\n\n<!-- begin: cells -->\nnew\n<!-- end: cells -->\n")
    );
    assert!(with_block(page, "matched", "new\n").is_err());
    let unclosed = "<!-- begin: cells -->\nold\n";
    assert!(with_block(unclosed, "cells", "new\n").is_err());
}
