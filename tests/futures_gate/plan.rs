//! The gate's plan, as an independent model wrote it
//! (`spikes/futures-contract/conformance_cases.py`), and the cells the
//! parity matrix gives the gate's story on the two futures families.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::parity;

/// The fixture the model writes.
pub(crate) const FIXTURE: &str = "tests/fixtures/binance_futures_conformance_cases.json";

/// The story the matrix gives the gate's evidence to.
pub(crate) const STORY: &str = "ALG-765";

/// The two futures families, as the matrix names them.
pub(crate) const FAMILIES: [&str; 2] = ["linear", "inverse"];

/// A kind of evidence a run of the gate can be: a replay of what a venue
/// answers, and a store that is really there. Live evidence is asked of the
/// venue itself (`live`), and is no run of the plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Kind {
    Replay,
    RealStore,
}

impl Kind {
    pub(crate) const ALL: [Self; 2] = [Self::Replay, Self::RealStore];

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Replay => "replay",
            Self::RealStore => "real_store",
        }
    }
}

/// What runs a case: each suite reads one section of one fixture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Suite {
    Reads,
    Sizing,
    Accounting,
    Orders,
    Stops,
    Recovery,
    MatchedSizing,
    MatchedFills,
    MatchedAccounting,
    MatchedPolicy,
    MatchedLives,
    Identity,
}

impl Suite {
    pub(crate) const ALL: [Self; 12] = [
        Self::Reads,
        Self::Sizing,
        Self::Accounting,
        Self::Orders,
        Self::Stops,
        Self::Recovery,
        Self::MatchedSizing,
        Self::MatchedFills,
        Self::MatchedAccounting,
        Self::MatchedPolicy,
        Self::MatchedLives,
        Self::Identity,
    ];

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Reads => "reads",
            Self::Sizing => "sizing",
            Self::Accounting => "accounting",
            Self::Orders => "orders",
            Self::Stops => "stops",
            Self::Recovery => "recovery",
            Self::MatchedSizing => "matched_sizing",
            Self::MatchedFills => "matched_fills",
            Self::MatchedAccounting => "matched_accounting",
            Self::MatchedPolicy => "matched_policy",
            Self::MatchedLives => "matched_lives",
            Self::Identity => "identity",
        }
    }

    pub(crate) fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|suite| suite.as_str() == name)
    }

    /// Whether a case of the suite goes through a store, and so runs once
    /// on each backend.
    pub(crate) const fn on_a_store(self) -> bool {
        matches!(
            self,
            Self::Orders | Self::Stops | Self::Recovery | Self::MatchedPolicy | Self::MatchedLives
        )
    }

    /// Whether a case of the suite is a position's life, which leaves rows
    /// in a store's ledger that the two stores can be compared by.
    pub(crate) const fn leaves_a_ledger(self) -> bool {
        matches!(
            self,
            Self::Orders | Self::Stops | Self::Recovery | Self::MatchedLives
        )
    }

    /// The kinds of evidence a passing case of the suite is.
    pub(crate) fn kinds(self) -> &'static [Kind] {
        match self {
            Self::Identity => &[Kind::RealStore],
            suite if suite.on_a_store() => &[Kind::Replay, Kind::RealStore],
            _ => &[Kind::Replay],
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    pub(crate) format: u32,
    pub(crate) written_by: String,
    #[allow(dead_code, reason = "says what the file is, to whoever opens it")]
    pub(crate) note: String,
    pub(crate) story: String,
    pub(crate) matrix_revision: u32,
    pub(crate) sources: Vec<Source>,
    pub(crate) suites: BTreeMap<String, Vec<String>>,
    pub(crate) operations: Vec<Operation>,
    pub(crate) held: Vec<Held>,
    pub(crate) not_run: Vec<NotRun>,
    pub(crate) supported: Vec<Supported>,
    pub(crate) optional_values: Vec<OptionalValue>,
    pub(crate) matched: Matched,
}

/// A fixture of another model that the plan names cases of, pinned by the
/// hash it had as the plan was written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Source {
    pub(crate) suite: String,
    pub(crate) fixture: String,
    pub(crate) sha256: String,
}

/// An operation the story promises, and the capability whose cells it is
/// evidence for.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Operation {
    pub(crate) id: String,
    pub(crate) capability: String,
    pub(crate) per: String,
    pub(crate) what: String,
}

/// One cell the gate runs.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Held {
    pub(crate) cell: String,
    pub(crate) capability: String,
    pub(crate) family: String,
    pub(crate) side: Option<String>,
    pub(crate) backend: Option<String>,
    pub(crate) requires: Vec<String>,
    /// Whether a passing run is recorded in the evidence ledger: only where
    /// the gate's cases are the whole of the capability's statement.
    pub(crate) records: bool,
    /// What the statement also holds that is not written yet.
    pub(crate) waits_for: Option<String>,
    pub(crate) checks: Vec<Check>,
    pub(crate) live: Option<Live>,
}

/// One operation of a cell: the cases that show it done, and the others
/// run beside them, which must pass too and are never the evidence of it.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Check {
    pub(crate) operation: String,
    pub(crate) suite: Suite,
    pub(crate) positive: Vec<String>,
    pub(crate) edges: Vec<String>,
}

impl Check {
    pub(crate) fn cases(&self) -> impl Iterator<Item = &String> {
        self.positive.iter().chain(&self.edges)
    }
}

/// Where a cell's live evidence comes from, and whether it needs an
/// account's keys.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Live {
    pub(crate) by: String,
    pub(crate) keys: bool,
}

/// A cell of the story that the gate does not run, and what holds it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NotRun {
    pub(crate) cell: String,
    pub(crate) capability: String,
    #[allow(
        dead_code,
        reason = "the cell's own values, as a held cell states them"
    )]
    pub(crate) family: String,
    #[allow(
        dead_code,
        reason = "the cell's own values, as a held cell states them"
    )]
    pub(crate) side: Option<String>,
    #[allow(
        dead_code,
        reason = "the cell's own values, as a held cell states them"
    )]
    pub(crate) backend: Option<String>,
    pub(crate) requires: Vec<String>,
    pub(crate) held_by: String,
    pub(crate) why: String,
}

/// Cases of one suite, by name. `adapter` names cases only the crate's own
/// tests can run.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Named {
    pub(crate) suite: String,
    pub(crate) names: Vec<String>,
}

/// One row of what the adapter takes and refuses on each line.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Supported {
    pub(crate) what: String,
    pub(crate) linear: String,
    pub(crate) inverse: String,
    pub(crate) cases: Vec<Named>,
}

/// A value the matrix says the venue does not give: how it is shown, and
/// the other source that is read instead.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OptionalValue {
    pub(crate) field: String,
    pub(crate) absent_when: String,
    pub(crate) representation: String,
    pub(crate) shown_as: String,
    pub(crate) cases: Vec<Named>,
    pub(crate) other_source: String,
    pub(crate) other_cases: Vec<Named>,
}

/// One position's life on four contracts, from the same economic inputs.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Matched {
    pub(crate) inputs: BTreeMap<String, Value>,
    pub(crate) contracts: Vec<Contract>,
    pub(crate) economics: Vec<Economics>,
    pub(crate) sizing: Vec<Value>,
    pub(crate) fills: Vec<Value>,
    pub(crate) lives: Value,
    pub(crate) stored_fills: BTreeMap<String, Vec<Value>>,
    pub(crate) accounting: Vec<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Contract {
    pub(crate) line: String,
    pub(crate) symbol: String,
    #[allow(
        dead_code,
        reason = "what the contract is of, beside what it settles in"
    )]
    pub(crate) base: String,
    pub(crate) settle: String,
    #[allow(
        dead_code,
        reason = "the price each life's alert expects, for a reader"
    )]
    pub(crate) price: String,
    pub(crate) face: Option<String>,
}

/// What one matched life comes to, for a reader: its quantity in its own
/// unit, and what that is worth.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Economics {
    pub(crate) life: String,
    pub(crate) line: String,
    pub(crate) symbol: String,
    pub(crate) side: String,
    pub(crate) face_value: Option<String>,
    pub(crate) quantity: BTreeMap<String, String>,
    pub(crate) notional_usd: String,
    pub(crate) step_usd: String,
    pub(crate) capital: Money,
    pub(crate) net: Money,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Money {
    pub(crate) amount: String,
    pub(crate) asset: String,
}

/// The plan as the fixture holds it.
pub(crate) fn load() -> Plan {
    let plan: Plan = serde_json::from_str(&parity::read(FIXTURE))
        .unwrap_or_else(|error| panic!("{FIXTURE} does not parse: {error}"));
    assert_eq!(plan.format, 1, "a format this gate reads");
    plan
}

/// The hash of a file under the crate root, as the plan writes one.
pub(crate) fn digest(relative: &str) -> String {
    let path = parity::path(relative);
    let bytes = std::fs::read(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

/// One cell of the matrix: its ID, its capability, and its values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Cell {
    pub(crate) id: String,
    pub(crate) capability: String,
    pub(crate) values: Vec<String>,
}

/// The stories a keyed table of the matrix gives a cell: under `all`, and
/// under every key whose dot-separated parts are all among its values.
pub(crate) fn owners(keyed: &parity::Keyed, values: &[String]) -> Vec<String> {
    let mut found: Vec<String> = keyed
        .iter()
        .filter(|(key, _)| {
            key.as_str() == "all"
                || key
                    .split('.')
                    .all(|part| values.iter().any(|value| value == part))
        })
        .flat_map(|(_, stories)| stories.iter().cloned())
        .collect();
    found.sort();
    found.dedup();
    found
}

/// Every required cell of the ledger, tombstones left out.
pub(crate) fn required_cells(matrix: &parity::Matrix) -> Vec<Cell> {
    let ledger = parity::read(parity::LEDGER);
    let mut lines = ledger.lines();
    assert_eq!(
        lines.next(),
        Some(format!("revision {}", matrix.revision).as_str()),
        "the cell ledger is of the matrix's revision"
    );
    lines
        .filter(|line| !line.is_empty() && !line.contains(' '))
        .map(|line| {
            let mut parts = line.split('/');
            let capability = parts.next().expect("a capability").to_string();
            Cell {
                id: line.to_string(),
                capability,
                values: parts.map(str::to_string).collect(),
            }
        })
        .collect()
}

/// The cells on a futures family whose evidence the matrix gives the
/// gate's story.
pub(crate) fn cells_of_the_story(matrix: &parity::Matrix) -> Vec<Cell> {
    required_cells(matrix)
        .into_iter()
        .filter(|cell| {
            FAMILIES
                .iter()
                .any(|family| cell.values.iter().any(|value| value == family))
        })
        .filter(|cell| {
            let capability = capability(matrix, &cell.capability);
            owners(&capability.evidence, &cell.values)
                .iter()
                .any(|story| story == STORY)
        })
        .collect()
}

pub(crate) fn capability<'m>(matrix: &'m parity::Matrix, id: &str) -> &'m parity::Capability {
    matrix
        .capabilities
        .iter()
        .find(|capability| capability.id == id)
        .unwrap_or_else(|| panic!("the matrix has no capability {id}"))
}
