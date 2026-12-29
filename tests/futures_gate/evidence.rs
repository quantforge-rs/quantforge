//! The records a run of the gate may add to the evidence ledger
//! (`docs/parity/evidence.jsonl`, `docs/parity/README.md`): one for each
//! cell and kind of evidence that passed whole, of the cells whose
//! capability the gate's cases are the whole of. A record names the commit
//! that was tested, so none is written from a tree with changes of its own,
//! and none can be committed with the code it names.

use std::path::Path;
use std::process::Command;

use serde_json::{Map, Value, json};

use crate::parity;
use crate::plan::{FIXTURE, Held, Kind, Plan, STORY, Suite};
use crate::verdict::{Outcome, Runs, Store};

/// Names the file a run appends its records to. Unset, a run writes none.
pub(crate) const RECORD: &str = "QUANTFORGE_TEST_FUTURES_GATE_RECORD";

/// The code a run tested, and the day it ran.
#[derive(Clone, Debug)]
pub(crate) struct Tested {
    pub(crate) commit: String,
    pub(crate) date: String,
}

fn git(arguments: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(env!("CARGO_MANIFEST_DIR"))
        .args(arguments)
        .output()
        .map_err(|error| format!("git {} did not run: {error}", arguments.join(" ")))?;
    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            arguments.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Refuses a tree that `git status --porcelain` says holds changes: a
/// record names the commit that was tested, and such a tree is none.
pub(crate) fn whole(changed: &str) -> Result<(), String> {
    if changed.trim().is_empty() {
        return Ok(());
    }
    Err(format!(
        "the tree has changes that no commit holds, and a record names the commit that was \
         tested: commit or drop them first\n{changed}"
    ))
}

/// The commit the working tree is at, where the tree is that commit and
/// nothing more, and today's date in UTC.
pub(crate) fn tested() -> Result<Tested, String> {
    whole(&git(&["status", "--porcelain"])?)?;
    let today = time::OffsetDateTime::now_utc().date();
    Ok(Tested {
        commit: git(&["rev-parse", "HEAD"])?,
        date: format!(
            "{:04}-{:02}-{:02}",
            today.year(),
            u8::from(today.month()),
            today.day()
        ),
    })
}

/// The version of the store a cell's real-store evidence is of: the
/// PostgreSQL server's where the cell compares the two stores, and the
/// cell's own store's otherwise.
fn backend_version(cell: &Held, runs: &Runs) -> Option<String> {
    let compares = cell
        .checks
        .iter()
        .any(|check| check.suite == Suite::Identity);
    let store = if compares {
        Store::Postgres
    } else {
        Store::of(cell)
    };
    runs.stores.get(&store)?.clone().ok()
}

/// The records of a run, one JSON line each, in the plan's order.
pub(crate) fn records(plan: &Plan, runs: &Runs, tested: &Tested) -> Vec<String> {
    let mut lines = Vec::new();
    for cell in plan.held.iter().filter(|cell| cell.records) {
        for kind in Kind::ALL {
            if runs.cell(cell, kind) != Some(Outcome::Passed) {
                continue;
            }
            let mut record = Map::new();
            record.insert("cell".to_string(), json!(cell.cell));
            record.insert("result".to_string(), json!("pass"));
            record.insert("story".to_string(), json!(STORY));
            record.insert("matrix_revision".to_string(), json!(plan.matrix_revision));
            record.insert("commit".to_string(), json!(tested.commit));
            record.insert("kind".to_string(), json!(kind.as_str()));
            if kind == Kind::RealStore {
                let Some(version) = backend_version(cell, runs) else {
                    continue;
                };
                record.insert("backend_version".to_string(), json!(version));
            }
            record.insert("fixture".to_string(), json!(FIXTURE));
            record.insert("date".to_string(), json!(tested.date));
            lines.push(Value::Object(record).to_string());
        }
    }
    lines
}

/// Appends `lines` to the file at `path`, each once: a line the file
/// already holds is not written again.
pub(crate) fn append(path: &Path, lines: &[String]) -> std::io::Result<usize> {
    let held = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    let mut text = held.clone();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    let mut added = 0;
    for line in lines {
        if !held.lines().any(|written| written == line) {
            text.push_str(line);
            text.push('\n');
            added += 1;
        }
    }
    std::fs::write(path, text)?;
    Ok(added)
}

/// The passing records the ledger holds of the gate's story, as
/// `(cell, kind)`.
pub(crate) fn recorded() -> Vec<(String, String)> {
    parity::parse_evidence(&parity::read(parity::EVIDENCE))
        .into_iter()
        .map(|record| record.unwrap_or_else(|error| panic!("{}: {error}", parity::EVIDENCE)))
        .filter(|record| record.story == STORY && record.result == parity::Outcome::Pass)
        .map(|record| (record.cell, record.kind.as_str().to_string()))
        .collect()
}
