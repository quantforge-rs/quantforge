//! What a run of the plan comes to. Every case the plan names for a cell is
//! run once, a position's life once on each store that is there, and a
//! cell's verdict for a kind of evidence is all of its cases': passed only
//! where every one ran and passed. A case that did not run is never a pass,
//! whatever kept it from running.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Mutex;

use crate::plan::{Check, Held, Kind, Plan, Suite};
use crate::suites::{Cases, GateStore, Rows};
use crate::support::Sqlite;

/// What one case, one check or one cell came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Passed,
    /// It ran, and came to something else than the plan's fixtures say.
    Failed(String),
    /// It did not run here, and why.
    NotRun(String),
}

impl Outcome {
    pub(crate) fn of(result: Result<(), String>) -> Self {
        match result {
            Ok(()) => Self::Passed,
            Err(why) => Self::Failed(why),
        }
    }

    pub(crate) const fn passed(&self) -> bool {
        matches!(self, Self::Passed)
    }

    pub(crate) const fn word(&self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed(_) => "FAILED",
            Self::NotRun(_) => "not run",
        }
    }
}

/// All of `outcomes` as one: a failure before anything, then what did not
/// run, and a pass only where every one passed and there was one at all.
pub(crate) fn all(outcomes: impl IntoIterator<Item = Outcome>) -> Outcome {
    let mut failed = Vec::new();
    let mut not_run = None;
    let mut any = false;
    for outcome in outcomes {
        any = true;
        match outcome {
            Outcome::Passed => {}
            Outcome::Failed(why) => failed.push(why),
            Outcome::NotRun(why) => not_run = not_run.or(Some(why)),
        }
    }
    if !failed.is_empty() {
        let more = failed.len().saturating_sub(3);
        let mut told = failed.into_iter().take(3).collect::<Vec<_>>().join("; ");
        if more > 0 {
            told.push_str(&format!("; and {more} more"));
        }
        return Outcome::Failed(told);
    }
    match not_run {
        Some(why) => Outcome::NotRun(why),
        None if any => Outcome::Passed,
        None => Outcome::Failed("nothing was run for it".to_string()),
    }
}

/// A backend a position's life is carried through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Store {
    Sqlite,
    Postgres,
}

impl Store {
    pub(crate) const ALL: [Self; 2] = [Self::Sqlite, Self::Postgres];

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Sqlite => "sqlite",
            Self::Postgres => "postgres",
        }
    }

    pub(crate) fn named(name: &str) -> Self {
        match name {
            "sqlite" => Self::Sqlite,
            "postgres" => Self::Postgres,
            other => panic!("the plan names a backend {other}"),
        }
    }

    /// The store a cell's lives run on: its own backend, or SQLite for a
    /// cell that spans none.
    pub(crate) fn of(cell: &Held) -> Self {
        cell.backend.as_deref().map_or(Self::Sqlite, Self::named)
    }
}

/// The version of the PostgreSQL server the tests are given, as the
/// evidence policy names one: its major.
#[cfg(feature = "postgres")]
fn postgres_version() -> Result<String, String> {
    use crate::server_helpers::{VARIABLE, query, server_url};
    let Some(url) = server_url() else {
        return Err(format!("{VARIABLE} names no PostgreSQL server"));
    };
    let rows = query(&url, "SELECT current_setting('server_version_num')");
    let number = rows
        .first()
        .and_then(|row| row.first().cloned().flatten())
        .and_then(|text| text.parse::<u32>().ok())
        .expect("the server's version");
    Ok((number / 10_000).to_string())
}

#[cfg(not(feature = "postgres"))]
fn postgres_version() -> Result<String, String> {
    Err("this build has no PostgreSQL".to_string())
}

/// The stores that are there, each with its version, and why one is not.
pub(crate) fn stores() -> BTreeMap<Store, Result<String, String>> {
    BTreeMap::from([
        (Store::Sqlite, Ok(rusqlite::version().to_string())),
        (Store::Postgres, postgres_version()),
    ])
}

/// One life of a suite, on a store.
type Life = (Suite, String, Store);

/// What every case the plan names came to.
pub(crate) struct Runs {
    pub(crate) stores: BTreeMap<Store, Result<String, String>>,
    model: BTreeMap<(Suite, String), Outcome>,
    lives: BTreeMap<Life, Outcome>,
    rows: BTreeMap<Life, Rows>,
}

/// One life on a store of its own, with the rows the store then holds.
fn life_on(cases: &Cases, (suite, name, store): &Life) -> (Outcome, Option<Rows>) {
    fn on<B: GateStore>(
        cases: &Cases,
        backend: &B,
        suite: Suite,
        name: &str,
    ) -> (Outcome, Option<Rows>) {
        let outcome = Outcome::of(cases.on(backend, suite, name));
        let rows = outcome.passed().then(|| backend.rows());
        (outcome, rows)
    }
    match store {
        Store::Sqlite => on(cases, &Sqlite::new(), *suite, name),
        #[cfg(feature = "postgres")]
        Store::Postgres => match crate::support::postgres::Postgres::new() {
            Some(backend) => on(cases, &backend, *suite, name),
            None => (Outcome::NotRun("no PostgreSQL server".to_string()), None),
        },
        #[cfg(not(feature = "postgres"))]
        Store::Postgres => (
            Outcome::NotRun("this build has no PostgreSQL".to_string()),
            None,
        ),
    }
}

/// Runs `work` on every task, `lanes` of them at a time.
fn in_lanes<T: Send, R: Send>(
    tasks: Vec<T>,
    lanes: usize,
    work: impl Fn(&T) -> R + Sync,
) -> Vec<(T, R)> {
    let queue = Mutex::new(VecDeque::from(tasks));
    let done = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..lanes.max(1) {
            scope.spawn(|| {
                loop {
                    let next = queue.lock().expect("the queue").pop_front();
                    let Some(task) = next else {
                        return;
                    };
                    let result = work(&task);
                    done.lock().expect("the results").push((task, result));
                }
            });
        }
    });
    done.into_inner().expect("the results")
}

impl Runs {
    /// Runs every case `cells` name, once each, on the stores that are
    /// there.
    pub(crate) fn of(cells: &[Held], cases: &Cases) -> Self {
        Self::on(cells, cases, stores())
    }

    /// Runs every case `cells` name, once each, on `stores`: a life of a
    /// store that is not among them is not run.
    pub(crate) fn on(
        cells: &[Held],
        cases: &Cases,
        stores: BTreeMap<Store, Result<String, String>>,
    ) -> Self {
        let mut model = BTreeSet::new();
        let mut lives: BTreeSet<Life> = BTreeSet::new();
        for cell in cells {
            for check in &cell.checks {
                for name in check.cases() {
                    match check.suite {
                        Suite::Identity => {
                            if let Some((suite, name)) = life_named(name) {
                                lives.extend(Store::ALL.map(|store| (suite, name.clone(), store)));
                            }
                        }
                        suite if suite.on_a_store() => {
                            lives.insert((suite, name.clone(), Store::of(cell)));
                        }
                        suite => {
                            model.insert((suite, name.clone()));
                        }
                    }
                }
            }
        }
        let model = model
            .into_iter()
            .map(|(suite, name)| {
                let outcome = Outcome::of(cases.model(suite, &name));
                ((suite, name), outcome)
            })
            .collect();
        let mut ran = BTreeMap::new();
        let mut rows = BTreeMap::new();
        for store in Store::ALL {
            let of_store: Vec<Life> = lives
                .iter()
                .filter(|life| life.2 == store)
                .cloned()
                .collect();
            let came = match &stores[&store] {
                Err(why) => of_store
                    .into_iter()
                    .map(|life| (life, (Outcome::NotRun(why.clone()), None)))
                    .collect(),
                // A server takes two lanes beside what else asks it; a file
                // of its own takes as many as there are.
                Ok(_) => in_lanes(
                    of_store,
                    if store == Store::Postgres { 2 } else { 4 },
                    |life| life_on(cases, life),
                ),
            };
            for (life, (outcome, held)) in came {
                if let Some(held) = held {
                    rows.insert(life.clone(), held);
                }
                ran.insert(life, outcome);
            }
        }
        Self {
            stores,
            model,
            lives: ran,
            rows,
        }
    }

    /// How many cases ran without a store, and how many through each
    /// store, with how many of them passed.
    fn counts(&self) -> String {
        let passed = |outcomes: Vec<&Outcome>| {
            let passed = outcomes.iter().filter(|outcome| outcome.passed()).count();
            format!("{passed} of {} passed", outcomes.len())
        };
        let mut out = format!(
            "cases that need no store: {}\n",
            passed(self.model.values().collect())
        );
        for store in Store::ALL {
            let of_store = self.lives.iter().filter(|(life, _)| life.2 == store);
            let compared = self.rows.keys().filter(|life| life.2 == store).count();
            out.push_str(&format!(
                "cases through {}: {}, {compared} with their rows read\n",
                store.as_str(),
                passed(of_store.map(|(_, outcome)| outcome).collect())
            ));
        }
        out
    }

    fn life(&self, life: &Life) -> Outcome {
        let ran = self.lives.get(life).cloned();
        ran.unwrap_or_else(|| Outcome::NotRun("the run did not take it up".to_string()))
    }

    /// Whether the two stores hold the same rows after the same life.
    fn identical(&self, named: &str) -> Outcome {
        let Some((suite, name)) = life_named(named) else {
            return Outcome::Failed(format!("{named} names no life of a store"));
        };
        let on = |store: Store| (suite, name.clone(), store);
        let each = all(Store::ALL.map(|store| match self.life(&on(store)) {
            Outcome::Failed(why) => Outcome::Failed(format!("on {}: {why}", store.as_str())),
            other => other,
        }));
        if !each.passed() {
            return each;
        }
        match (
            self.rows.get(&on(Store::Sqlite)),
            self.rows.get(&on(Store::Postgres)),
        ) {
            (Some(sqlite), Some(postgres)) => same_rows(named, sqlite, postgres),
            _ => Outcome::Failed(format!("{named}: a store's rows were not read")),
        }
    }

    /// What one check of a cell came to: every case it names, those that
    /// show the operation done and those run beside them.
    pub(crate) fn check(&self, cell: &Held, check: &Check) -> Outcome {
        if check.positive.is_empty() {
            return Outcome::Failed(format!(
                "the plan names no case that shows {} done",
                check.operation
            ));
        }
        all(check.cases().map(|name| match check.suite {
            Suite::Identity => self.identical(name),
            suite if suite.on_a_store() => self.life(&(suite, name.clone(), Store::of(cell))),
            suite => {
                let ran = self.model.get(&(suite, name.clone())).cloned();
                ran.unwrap_or_else(|| Outcome::NotRun("the run did not take it up".to_string()))
            }
        }))
    }

    /// What a cell came to for one kind of evidence, or `None` where its
    /// capability does not require that kind.
    pub(crate) fn cell(&self, cell: &Held, kind: Kind) -> Option<Outcome> {
        if !cell
            .requires
            .iter()
            .any(|required| required == kind.as_str())
        {
            return None;
        }
        let of_kind: Vec<&Check> = cell
            .checks
            .iter()
            .filter(|check| check.suite.kinds().contains(&kind))
            .collect();
        if of_kind.is_empty() {
            return Some(Outcome::Failed(format!(
                "no check of the plan is {} evidence of it",
                kind.as_str()
            )));
        }
        Some(all(of_kind
            .into_iter()
            .map(|check| self.check(cell, check))))
    }
}

/// Whether two stores hold the same rows after the life `named`: every
/// table of the ledger, row for row and value for value, and at least one
/// row at all.
pub(crate) fn same_rows(named: &str, sqlite: &Rows, postgres: &Rows) -> Outcome {
    for (table, left) in sqlite {
        let Some(right) = postgres.get(table) else {
            return Outcome::Failed(format!("{named}: {table} was not read from PostgreSQL"));
        };
        if left.len() != right.len() {
            return Outcome::Failed(format!(
                "{named}: {table} holds {} rows in SQLite and {} in PostgreSQL",
                left.len(),
                right.len()
            ));
        }
        if let Some(at) = left
            .iter()
            .zip(right)
            .position(|(left, right)| left != right)
        {
            return Outcome::Failed(format!(
                "{named}: row {} of {table} differs: {:?} in SQLite, {:?} in PostgreSQL",
                at + 1,
                left[at],
                right[at]
            ));
        }
    }
    if sqlite.values().all(Vec::is_empty) {
        return Outcome::Failed(format!("{named}: the life left no row to compare"));
    }
    Outcome::Passed
}

/// The suite and the name of a life an identity check names, as
/// `suite:name`.
pub(crate) fn life_named(named: &str) -> Option<(Suite, String)> {
    let (suite, name) = named.split_once(':')?;
    let suite = Suite::named(suite).filter(|suite| suite.leaves_a_ledger())?;
    Some((suite, name.to_string()))
}

/// One line for each held cell: what it came to for each kind it requires
/// that a run can be, and why where it did not pass.
pub(crate) fn summary(plan: &Plan, runs: &Runs) -> String {
    let mut out = String::new();
    for (store, version) in &runs.stores {
        let version = match version {
            Ok(version) => format!("version {version}"),
            Err(why) => format!("not there: {why}"),
        };
        out.push_str(&format!("{}: {version}\n", store.as_str()));
    }
    out.push_str(&runs.counts());
    for cell in &plan.held {
        let mut told = Vec::new();
        let mut why = Vec::new();
        for kind in Kind::ALL {
            if let Some(outcome) = runs.cell(cell, kind) {
                told.push(format!("{} {}", kind.as_str(), outcome.word()));
                if let Outcome::Failed(reason) | Outcome::NotRun(reason) = outcome {
                    why.push(reason);
                }
            }
        }
        out.push_str(&format!("{}: {}", cell.cell, told.join(", ")));
        if !why.is_empty() {
            why.dedup();
            out.push_str(&format!(" ({})", why.join("; ")));
        }
        out.push('\n');
    }
    out
}
