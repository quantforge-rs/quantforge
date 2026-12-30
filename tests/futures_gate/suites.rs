//! One named case of each suite, run: a read through a route, an entry
//! sized, a cycle's accounting, a position's life on a store, and a matched
//! life with the fills its store must then hold. Every one is the harness
//! of the tests that own its fixture: nothing is judged here by another
//! rule than theirs. A case that fails is caught, so that a run of the plan
//! finds every failure and not the first.

use std::any::Any;
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};

use quantforge::automation::PolicyService;
use quantforge::model::futures::ProfileId;
use quantforge::model::transfer::{
    EXECUTION_FILLS, EXECUTION_INCIDENTS, EXECUTION_INTENTS, EXECUTION_LEDGER_ENTRIES,
    EXECUTION_OPERATIONS, EXECUTION_ORDERS, MARGIN_RESERVATIONS, OUTBOX_EVENTS, POSITION_CYCLES,
    SIGNAL_DELIVERIES, SIGNAL_INBOX,
};
use quantforge::model::{TransferRow, TransferTable, VenueTradeId};
use quantforge::storage::sqlite::SqliteSnapshot;
use quantforge::{ExecutionStore, PolicyStore, TransferSource};
use serde_json::{Value, json};

use crate::plan::{Plan, Suite};
use crate::support::{Backend, Manual, Sqlite, T};
use crate::{binance, fixtures, reads, recovery, sizing_cases, stops};

/// Every fixture the plan names cases of, read once.
pub(crate) struct Cases {
    reads: reads::Fixture,
    sizing: sizing_cases::Fixture,
    orders: binance::Fixture,
    stops: stops::Fixture,
    recovery: recovery::Fixture,
    matched_sizing: Vec<sizing_cases::Case>,
    matched_fills: Vec<sizing_cases::FillCase>,
    matched_lives: binance::Fixture,
    stored_fills: BTreeMap<String, Vec<Value>>,
    matched_accounting: Vec<recovery::Accounted>,
}

fn read<T: serde::de::DeserializeOwned>(what: &str, value: &Value) -> T {
    serde_json::from_value(value.clone())
        .unwrap_or_else(|error| panic!("the plan's {what} do not read: {error}"))
}

/// What a caught failure said.
fn message(panic: Box<dyn Any + Send>) -> String {
    match panic.downcast::<String>() {
        Ok(text) => *text,
        Err(panic) => match panic.downcast::<&'static str>() {
            Ok(text) => (*text).to_string(),
            Err(_) => "it failed, and did not say why".to_string(),
        },
    }
}

/// Runs `work`, and answers what it failed with where it did.
pub(crate) fn caught(work: impl FnOnce()) -> Result<(), String> {
    catch_unwind(AssertUnwindSafe(work)).map_err(message)
}

fn missing(suite: Suite, name: &str) -> String {
    format!(
        "the plan names {name}, and the fixture of {} has no such case",
        suite.as_str()
    )
}

impl Cases {
    pub(crate) fn load(plan: &Plan) -> Self {
        let matched = &plan.matched;
        let matched_lives: binance::Fixture = read("lives", &matched.lives);
        assert_eq!(matched_lives.format, 1, "a format of lives this gate reads");
        Self {
            reads: reads::fixture(),
            sizing: sizing_cases::fixture(),
            orders: binance::fixture(),
            stops: stops::fixture(),
            recovery: recovery::fixture(),
            matched_sizing: matched
                .sizing
                .iter()
                .map(|case| read("sizing", case))
                .collect(),
            matched_fills: matched
                .fills
                .iter()
                .map(|case| read("fills", case))
                .collect(),
            matched_lives,
            stored_fills: matched.stored_fills.clone(),
            matched_accounting: matched
                .accounting
                .iter()
                .map(|case| read("accounting", case))
                .collect(),
        }
    }

    fn matched_entry(&self, id: &str) -> Option<&sizing_cases::Case> {
        self.matched_sizing.iter().find(|case| case.id == id)
    }

    fn matched_cycle(&self, name: &str) -> Option<&recovery::Accounted> {
        self.matched_accounting
            .iter()
            .find(|case| case.name == name)
    }

    /// Whether the reads' fixture has a case named `name`, of any
    /// environment: mainnet's are the crate's own tests' to run.
    pub(crate) fn reads_any(&self, name: &str) -> bool {
        self.reads.cases.iter().any(|case| case.name == name)
    }

    /// Whether a suite's fixture has a case named `name`.
    pub(crate) fn has(&self, suite: Suite, name: &str) -> bool {
        match suite {
            Suite::Reads => self
                .reads
                .cases
                .iter()
                .any(|case| case.name == name && case.environment == "demo"),
            Suite::Sizing => self.sizing.sizing.iter().any(|case| case.id == name),
            Suite::Accounting => self
                .recovery
                .accounting_cases
                .iter()
                .any(|case| case.name == name),
            Suite::Orders => self.orders.scenarios.iter().any(|told| told.name == name),
            Suite::Stops => self.stops.scenarios.iter().any(|told| told.name == name),
            Suite::Recovery => self.recovery.scenarios.iter().any(|told| told.name == name),
            Suite::MatchedSizing | Suite::MatchedPolicy => self.matched_entry(name).is_some(),
            Suite::MatchedFills => self.matched_fills.iter().any(|case| case.id == name),
            Suite::MatchedAccounting => self.matched_cycle(name).is_some(),
            Suite::MatchedLives => self
                .matched_lives
                .scenarios
                .iter()
                .any(|told| told.name == name),
            Suite::Identity => name
                .split_once(':')
                .and_then(|(suite, name)| Some((Suite::named(suite)?, name)))
                .is_some_and(|(suite, name)| suite.leaves_a_ledger() && self.has(suite, name)),
        }
    }

    /// One case of a suite that needs no store, run.
    pub(crate) fn model(&self, suite: Suite, name: &str) -> Result<(), String> {
        if !self.has(suite, name) {
            return Err(missing(suite, name));
        }
        caught(|| match suite {
            Suite::Reads => {
                let case = self.reads.cases.iter().find(|case| case.name == name);
                reads::run(&self.reads, case.expect("the case"));
            }
            Suite::Sizing => {
                let case = self.sizing.case(name);
                let (sized, _) = sizing_cases::replay(&self.sizing, case);
                assert_eq!(sized, case.result, "{name}");
            }
            Suite::Accounting => {
                let cases = &self.recovery.accounting_cases;
                let case = cases.iter().find(|case| case.name == name);
                let case = case.expect("the case");
                assert_eq!(recovery::made(case), case.expected, "{name}");
            }
            Suite::MatchedSizing => {
                let case = self.matched_entry(name).expect("the case");
                let (sized, _) = sizing_cases::replay(&self.sizing, case);
                assert_eq!(sized, case.result, "{name}");
            }
            Suite::MatchedFills => {
                let filled = self.matched_fills.iter().find(|case| case.id == name);
                let filled = filled.expect("the case");
                let entry = self.matched_entry(&filled.entry);
                let entry = entry.unwrap_or_else(|| panic!("{name}: no entry {}", filled.entry));
                let (_, entry) = sizing_cases::replay(&self.sizing, entry);
                let entry = entry.unwrap_or_else(|| panic!("{name}: its entry is not sized"));
                let reported = sizing_cases::fill_report(&entry, filled);
                assert_eq!(reported, filled.result, "{name}");
            }
            Suite::MatchedAccounting => {
                let case = self.matched_cycle(name).expect("the case");
                assert_eq!(recovery::made(case), case.expected, "{name}");
            }
            other => panic!("{} runs on a store", other.as_str()),
        })
    }

    /// One position's life of a suite, carried through a store of
    /// `backend`.
    pub(crate) fn on<B: GateStore>(
        &self,
        backend: &B,
        suite: Suite,
        name: &str,
    ) -> Result<(), String> {
        if !self.has(suite, name) {
            return Err(missing(suite, name));
        }
        caught(|| match suite {
            Suite::Orders => {
                let told = self.orders.scenarios.iter().find(|told| told.name == name);
                binance::scenario_on(backend, &self.orders, told.expect("the scenario"));
            }
            Suite::Stops => {
                let told = self.stops.scenarios.iter().find(|told| told.name == name);
                stops::scenario_on(backend, &self.stops, told.expect("the scenario"));
            }
            Suite::Recovery => {
                let told = self
                    .recovery
                    .scenarios
                    .iter()
                    .find(|told| told.name == name);
                recovery::scenario_on(backend, told.expect("the scenario"));
            }
            Suite::MatchedPolicy => {
                let case = self.matched_entry(name).expect("the case");
                self.sized_from_the_stores_policy(backend, case);
            }
            Suite::MatchedLives => {
                let lives = &self.matched_lives;
                let told = lives.scenarios.iter().find(|told| told.name == name);
                let told = told.expect("the scenario");
                binance::scenario_on(backend, lives, told);
                self.the_store_holds_the_life(backend, told);
            }
            other => panic!("{} runs on no store", other.as_str()),
        })
    }

    /// A matched entry sized as an executor sizes one: its policy set up
    /// through the policy service as an operator would, the store opened
    /// anew, the entry admitted under the snapshot it hands back, and sized
    /// to the model's answer.
    fn sized_from_the_stores_policy<B: GateStore>(&self, backend: &B, case: &sizing_cases::Case) {
        let name = &case.id;
        let clock = Manual::at(T);
        let id = ProfileId::new("matched").expect("a profile id");
        let listed = case.admitted_on(&self.sizing);
        {
            let store = backend.policies();
            let service = PolicyService::new(store.as_ref(), &clock);
            let identity = &case.inputs.profile;
            service
                .create_profile(
                    id.clone(),
                    identity.account_ref().clone(),
                    identity.category(),
                )
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            for change in case.changes(&listed) {
                let made = service.change(&id, None, &change);
                let made = made.unwrap_or_else(|error| panic!("{name}: {error}"));
                assert!(made.changed, "{name}: {change:?} changes nothing");
            }
        }
        let store = backend.policies();
        let service = PolicyService::new(store.as_ref(), &clock);
        let snapshot = service.entry(&id, &listed);
        let snapshot = snapshot.unwrap_or_else(|error| panic!("{name}: {error}"));
        // The model's snapshot, under this profile's name.
        let mut expected = case.inputs.snapshot.clone().expect("a snapshot");
        expected["profile"] = json!(id.as_str());
        let stored = serde_json::to_value(&snapshot).expect("a snapshot");
        assert_eq!(
            stored, expected,
            "{name}: the snapshot the store hands back"
        );
        let given = sizing_cases::Given::of(&self.sizing, &case.inputs);
        let (sized, _) = sizing_cases::answered(&case.inputs, &given, &snapshot);
        assert_eq!(sized, case.result, "{name}: sized from the store's policy");
    }

    /// After a matched life: the store holds each fill as the model
    /// normalized it, in the contract's own unit and settlement asset, and
    /// the cycle made of those very fills what the model worked out.
    fn the_store_holds_the_life<B: Backend>(&self, backend: &B, told: &binance::Scenario) {
        let name = &told.name;
        let store = backend.open();
        let line = fixtures::line(&format!("binance {}", told.instrument.category()));
        let scope = line.trading(told.instrument.symbol.as_str()).scope();
        let expected = self
            .stored_fills
            .get(name)
            .unwrap_or_else(|| panic!("{name}: the plan states no fills for it"));
        assert!(!expected.is_empty(), "{name}: a life has fills");
        let mut fills = Vec::new();
        for expected in expected {
            let trade = expected["trade_id"].as_str().expect("a trade's id");
            let trade = VenueTradeId::new(trade).expect("an id");
            let held = store
                .fill(&scope, &told.instrument, &trade)
                .expect("a read");
            let held = held.unwrap_or_else(|| panic!("{name}: the store holds no fill {trade}"));
            let stored = serde_json::to_value(held.fill()).expect("the stored form");
            assert_eq!(
                &stored, expected,
                "{name}: fill {trade} as the store holds it"
            );
            fills.push(held.fill().clone());
        }
        let cycle = self
            .matched_cycle(name)
            .unwrap_or_else(|| panic!("{name}: the plan states no accounting for it"));
        let made = recovery::made_of(cycle, &fills);
        assert_eq!(
            made, cycle.expected,
            "{name}: what the cycle made of the store's fills"
        );
    }
}

/// The tables of the execution store a transfer carries: its signals,
/// operations, intents, orders, fills, cycles, ledger entries,
/// reservations, incidents and outbox. What each store keeps for itself,
/// its leases and its own record, is left out, as a transfer leaves it.
pub(crate) const LEDGER_TABLES: [TransferTable; 11] = [
    SIGNAL_INBOX,
    SIGNAL_DELIVERIES,
    EXECUTION_OPERATIONS,
    EXECUTION_INTENTS,
    EXECUTION_ORDERS,
    EXECUTION_FILLS,
    POSITION_CYCLES,
    EXECUTION_LEDGER_ENTRIES,
    MARGIN_RESERVATIONS,
    EXECUTION_INCIDENTS,
    OUTBOX_EVENTS,
];

/// Every row of [`LEDGER_TABLES`] as a store holds it: nothing parsed,
/// nothing normalized, each table in the order of its key.
pub(crate) type Rows = BTreeMap<&'static str, Vec<TransferRow>>;

fn rows_of(source: &dyn TransferSource) -> Rows {
    LEDGER_TABLES
        .iter()
        .map(|table| {
            let mut rows: Vec<TransferRow> = Vec::new();
            loop {
                let after = rows.last().map(|row| row[table.key_index()].clone());
                let batch = source
                    .read_rows(table, None, after.as_ref(), 500)
                    .unwrap_or_else(|error| panic!("the rows of {}: {error}", table.name));
                if batch.is_empty() {
                    break;
                }
                rows.extend(batch);
            }
            (table.name, rows)
        })
        .collect()
}

/// A backend as the gate reads it: its ledger's rows as a transfer reads
/// them, and its policies as a process that starts on it does.
pub(crate) trait GateStore: Backend {
    fn rows(&self) -> Rows;

    /// The store, opened anew, as the policy service asks one.
    fn policies(&self) -> Box<dyn PolicyStore>;
}

impl GateStore for Sqlite {
    fn rows(&self) -> Rows {
        let address = self.address();
        let path = address.strip_prefix("sqlite:").expect("a file's address");
        rows_of(&SqliteSnapshot::open(path).expect("a snapshot of the store"))
    }

    fn policies(&self) -> Box<dyn PolicyStore> {
        Box::new(self.open())
    }
}

#[cfg(feature = "postgres")]
impl GateStore for crate::support::postgres::Postgres {
    fn rows(&self) -> Rows {
        rows_of(&self.open())
    }

    fn policies(&self) -> Box<dyn PolicyStore> {
        Box::new(self.open())
    }
}
