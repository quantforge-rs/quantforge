//! What Binance's futures demo says of each line, on demand, through the
//! gateway a command uses. Two tests ask it, and neither sends an order or
//! changes a setting:
//!
//! - without a key, where `QUANTFORGE_TEST_FUTURES_GATE_LIVE=1` is set:
//!   where each line is served, what its listing holds and what rule 1
//!   makes of it, the two reference contracts with their units, and their
//!   prices;
//! - with the keys of a futures demo account, where
//!   `QUANTFORGE_TEST_FUTURES_DEMO=1` is set too: whose account they open,
//!   its kind and its modes, and each reference contract's settings,
//!   position, brackets and fee rates.
//!
//! No job sets either variable (`docs/ci.md`). What a run found is printed,
//! and written to the directory `QUANTFORGE_TEST_FUTURES_GATE_EVIDENCE`
//! names, as a file of its day and of the commit that was tested: the
//! metadata of the endpoints and the environment, the account's modes, and
//! each call that was made with what it came to and how long it took. An
//! account's ID and every amount it holds are left out of it. The first
//! test's passing run is live evidence for the cells of public data, which
//! it adds to the file `QUANTFORGE_TEST_FUTURES_GATE_RECORD` names. Orders,
//! stops and the account's stream are asked of the demo by the tests of
//! `tests/policy/`, which place them.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::future::Future;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use quantforge::exchange::{ApiCredentials, FuturesGateway, Lane};
use quantforge::model::futures::{OwnerTag, ProfileId, ProfileIdentity};
use quantforge::model::{Asset, Category, Environment, Venue};
use quantforge::now_utc_ms;
use quantforge::ports::ExchangeError;
use rust_decimal::Decimal;
use serde_json::{Map, Value, json};

use crate::evidence::{self, RECORD};
use crate::plan::{self, Plan, STORY};
use crate::reads::universe_verdict;

/// Set to `1`, it tells the tests below to ask Binance's futures demo.
const SWITCH: &str = "QUANTFORGE_TEST_FUTURES_GATE_LIVE";

/// Set to `1` beside the keys of a futures demo account, in `QF_API_KEY`
/// and `QF_API_SECRET`, it tells the second test to sign with them, as it
/// tells the demo tests of `tests/policy/`.
const FUTURES_DEMO: &str = "QUANTFORGE_TEST_FUTURES_DEMO";

/// Names the directory a run writes what it found to. Unset, a run prints
/// it and writes nothing.
const EVIDENCE: &str = "QUANTFORGE_TEST_FUTURES_GATE_EVIDENCE";

/// The file this test is, as the plan names where live evidence comes from.
const THIS: &str = "tests/futures_gate/live.rs";

/// How old a price may be and still be the venue's word of now.
const FRESH_MS: i64 = 5 * 60_000;

/// Each line with its family in the matrix, its two reference contracts,
/// and the asset whose USD index its pools are measured at.
const LINES: [(Category, &str, [&str; 2], &str); 2] = [
    (Category::Linear, "linear", ["BTCUSDT", "SOLUSDT"], "USDT"),
    (
        Category::Inverse,
        "inverse",
        ["BTCUSD_PERP", "ETHUSD_PERP"],
        "BTC",
    ),
];

/// What an inverse reference contract is worth, in USD.
const FACE_VALUES: [(&str, &str); 2] = [("BTCUSD_PERP", "100"), ("ETHUSD_PERP", "10")];

fn told(variable: &str) -> bool {
    std::env::var(variable).is_ok_and(|told| told == "1")
}

/// Every call a run made, with what it came to and how long it took.
#[derive(Default)]
struct Calls(Vec<Value>);

impl Calls {
    async fn timed<T>(
        &mut self,
        call: &str,
        of: Option<&str>,
        work: impl Future<Output = Result<T, ExchangeError>>,
    ) -> Result<T, ExchangeError> {
        let started = Instant::now();
        let result = work.await;
        let outcome = match &result {
            Ok(_) => "ok",
            Err(error) => error.kind().as_str(),
        };
        self.0.push(json!({
            "call": call,
            "of": of,
            "outcome": outcome,
            "took_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        }));
        result
    }
}

fn stored<T: serde::Serialize>(value: T) -> Value {
    serde_json::to_value(value).expect("the stored form")
}

fn decimal(value: &Value, what: &str) -> Decimal {
    let text = value
        .as_str()
        .unwrap_or_else(|| panic!("{what} is not written as text"));
    Decimal::from_str_exact(text).unwrap_or_else(|error| panic!("{what}: {error}"))
}

fn today() -> String {
    let today = time::OffsetDateTime::now_utc().date();
    format!(
        "{:04}-{:02}-{:02}",
        today.year(),
        u8::from(today.month()),
        today.day()
    )
}

/// Writes what a run found of a family to the evidence directory, where
/// one is named, and answers where. A run of a tree that is a commit names
/// its file by the day and by that commit, and the file is written once: a
/// later run of another commit writes a file of its own, and a later run of
/// the same commit and day leaves the first one's as it is, so that nothing
/// replaces a file a record links to. A tree with changes of its own has
/// no record, and its file, named by the day alone, is replaced.
fn written(family: &str, what: &str, commit: Option<&str>, found: &Value) -> Option<PathBuf> {
    let text = serde_json::to_string_pretty(found).expect("the evidence as text");
    println!("{text}");
    let directory = std::env::var(EVIDENCE)
        .ok()
        .filter(|path| !path.is_empty())?;
    std::fs::create_dir_all(&directory).expect("the evidence directory");
    let path = Path::new(&directory).join(evidence_file(family, what, &today(), commit));
    let wrote = write_evidence(&path, &format!("{text}\n"), commit.is_some());
    if !wrote.expect("the evidence written") {
        println!(
            "{} stands as an earlier run of this commit wrote it",
            path.display()
        );
    }
    Some(path)
}

/// Writes `text` to `path`, and answers whether it did. A file of a commit
/// is one a record may link to: it is made, never replaced, and where it is
/// there already nothing is written. It has its name only once it is
/// whole: it is written beside the name first, under a name of this call's
/// own, and given the name only where no file has it, so a write that
/// fails part-way leaves nothing a later run would take for evidence, and
/// the next run writes it.
fn write_evidence(path: &Path, text: &str, of_a_commit: bool) -> std::io::Result<bool> {
    static CALLS: AtomicU64 = AtomicU64::new(0);
    if !of_a_commit {
        std::fs::write(path, text)?;
        return Ok(true);
    }
    let moment = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos());
    let mut beside = path.as_os_str().to_owned();
    beside.push(format!(
        ".{}.{moment}.{}.part",
        std::process::id(),
        CALLS.fetch_add(1, Ordering::Relaxed)
    ));
    publish_whole(&PathBuf::from(beside), path, text)
}

/// Writes `text` to a new file at `beside`, gives it the name `path` where
/// no file has that name, and removes `beside`. The file at `beside` is
/// made anew and never opened where one is there: one that a run left as
/// it stopped may still be a link to a file it published, and writing to
/// it would write that file.
fn publish_whole(beside: &Path, path: &Path, text: &str) -> std::io::Result<bool> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(beside)
        .map_err(|error| std::io::Error::other(format!("{}: {error}", beside.display())))?;
    // A link is refused where the name is taken, and replaces nothing.
    let made = file
        .write_all(text.as_bytes())
        .and_then(|()| std::fs::hard_link(beside, path));
    drop(file);
    let _ = std::fs::remove_file(beside);
    match made {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error),
    }
}

#[test]
fn a_file_of_a_commit_is_written_whole_and_once_and_one_of_no_commit_is_replaced() {
    let dir = tempfile::tempdir().expect("a directory");
    let files = || {
        let mut names: Vec<String> = std::fs::read_dir(dir.path())
            .expect("the directory")
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    };
    let name = "binance-inverse-demo-2026-12-29-0123456789ab.json";
    let linked = dir.path().join(name);
    assert!(write_evidence(&linked, "the first run\n", true).expect("written"));
    assert!(!write_evidence(&linked, "a later run\n", true).expect("left as it is"));
    let held = std::fs::read_to_string(&linked).expect("the file");
    assert_eq!(
        held, "the first run\n",
        "a later run replaced a file of a commit"
    );
    // Nothing is left beside it, whichever way a write ended.
    assert_eq!(files(), [name]);

    // A write that fails gives the name to nothing, so the next one writes
    // the file: a directory that is not there yet fails the first.
    let later = dir.path().join("later").join(name);
    assert!(write_evidence(&later, "the first run\n", true).is_err());
    assert!(!later.exists(), "a failed write left a file under the name");
    std::fs::create_dir(dir.path().join("later")).expect("the directory");
    assert!(write_evidence(&later, "the second run\n", true).expect("written"));
    let held = std::fs::read_to_string(&later).expect("the file");
    assert_eq!(held, "the second run\n");
    std::fs::remove_dir_all(dir.path().join("later")).expect("removed");

    // A run that stopped after it gave the file its name left the name it
    // wrote under, still a link to that file. Nothing is ever written
    // through it: a call that is handed the same name fails, and the file
    // a record links to is as it was.
    let left = dir.path().join(format!("{name}.left.part"));
    std::fs::hard_link(&linked, &left).expect("a link left behind");
    let other = dir
        .path()
        .join("binance-linear-demo-2026-12-29-0123456789ab.json");
    assert!(publish_whole(&left, &other, "another run\n").is_err());
    let held = std::fs::read_to_string(&linked).expect("the file");
    assert_eq!(
        held, "the first run\n",
        "a name left behind was written through"
    );
    assert!(!other.exists());
    std::fs::remove_file(&left).expect("removed");

    let loose = dir.path().join("binance-inverse-demo-2026-12-29.json");
    assert!(write_evidence(&loose, "the first run\n", false).expect("written"));
    assert!(write_evidence(&loose, "a later run\n", false).expect("written"));
    let held = std::fs::read_to_string(&loose).expect("the file");
    assert_eq!(held, "a later run\n");
    assert_eq!(
        files(),
        [
            "binance-inverse-demo-2026-12-29-0123456789ab.json",
            "binance-inverse-demo-2026-12-29.json"
        ]
    );
}

/// The name of the file a run of `day` writes for a family: of the commit
/// that was tested where the tree is one, by its first twelve digits.
fn evidence_file(family: &str, what: &str, day: &str, commit: Option<&str>) -> String {
    let of = commit.map_or_else(String::new, |commit| {
        format!("-{}", commit.get(..12).unwrap_or(commit))
    });
    format!("binance-{family}-demo-{what}{day}{of}.json")
}

#[test]
fn a_run_of_a_commit_writes_a_file_no_other_commits_run_replaces() {
    let (first, second) = (
        "0123456789abcdef0123456789abcdef01234567",
        "89abcdef0123456789abcdef0123456789abcdef",
    );
    let day = "2026-12-29";
    assert_eq!(
        evidence_file("inverse", "", day, Some(first)),
        "binance-inverse-demo-2026-12-29-0123456789ab.json"
    );
    assert_ne!(
        evidence_file("inverse", "", day, Some(first)),
        evidence_file("inverse", "", day, Some(second))
    );
    assert_eq!(
        evidence_file("linear", "account-", day, Some(second)),
        "binance-linear-demo-account-2026-12-29-89abcdef0123.json"
    );
    // A tree that is no commit has no record to link to its file.
    assert_eq!(
        evidence_file("linear", "", day, None),
        "binance-linear-demo-2026-12-29.json"
    );
}

/// Where each kind of the line's traffic goes, as the gateway binds it.
fn endpoints(gateway: &FuturesGateway, category: Category) -> Value {
    let endpoints = gateway.endpoints(category).expect("the line's endpoints");
    json!({
        "rest": endpoints.rest.as_str(),
        "public_stream": endpoints.public_stream.as_str(),
        "market_stream": endpoints.market_stream.as_str(),
        "private_stream": endpoints.private_stream.as_str(),
        "order_api": endpoints.order_api.as_str(),
        "account_info": endpoints.account_info.as_ref().map(|url| url.as_str()),
    })
}

/// The live records of a passing public run: one for each cell the plan
/// says this file is the live evidence of, without a key.
fn live_records(
    plan: &Plan,
    family: &str,
    tested: &evidence::Tested,
    link: Option<&Path>,
) -> Vec<String> {
    plan.held
        .iter()
        .filter(|cell| cell.records && cell.family == family)
        .filter(|cell| {
            cell.live
                .as_ref()
                .is_some_and(|live| live.by == THIS && !live.keys)
        })
        .map(|cell| {
            let mut record = Map::new();
            record.insert("cell".to_string(), json!(cell.cell));
            record.insert("result".to_string(), json!("pass"));
            record.insert("story".to_string(), json!(STORY));
            record.insert("matrix_revision".to_string(), json!(plan.matrix_revision));
            record.insert("commit".to_string(), json!(tested.commit));
            record.insert("kind".to_string(), json!("live"));
            record.insert("environment".to_string(), json!("demo"));
            if let Some(link) = link {
                record.insert("link".to_string(), json!(link.to_string_lossy()));
            }
            record.insert("date".to_string(), json!(tested.date));
            Value::Object(record).to_string()
        })
        .collect()
}

// Public data of both lines of the demo, with no key: the listing and what
// rule 1 keeps and refuses of it, the reference contracts in their own
// units, the two inverse ones each worth what its listing says, and prices
// that are the venue's word of now. It is the live evidence of
// `data.instruments`, `futures.universe` and `data.prices`.
#[tokio::test]
async fn on_the_futures_demo_each_line_lists_and_prices_its_contracts_without_a_key() {
    if !told(SWITCH) {
        eprintln!("skipping: {SWITCH} is unset");
        return;
    }
    let plan = plan::load();
    // Before anything is written: a record names a tree that is a commit.
    let tested = evidence::tested();
    let gateway =
        FuturesGateway::new(Venue::Binance, Environment::Demo).expect("the demo's gateway");
    let mut records = Vec::new();
    for (category, family, contracts, index_asset) in LINES {
        let mut calls = Calls::default();
        let market = gateway
            .instruments(category, Lane::Monitoring)
            .expect("the line's instruments");
        let listed = calls.timed("instruments", None, market.instruments()).await;
        let listed = listed.unwrap_or_else(|error| panic!("{family}: the listing: {error}"));
        let mut refused: BTreeMap<&str, usize> = BTreeMap::new();
        let mut kept = 0_usize;
        for instrument in &listed {
            match universe_verdict(instrument) {
                "kept" => kept += 1,
                reason => *refused.entry(reason).or_default() += 1,
            }
        }
        assert!(kept > 0, "{family}: rule 1 keeps no contract of the demo");
        assert!(
            !refused.is_empty(),
            "{family}: the demo lists nothing rule 1 refuses"
        );

        let (mut specs, mut prices) = (Map::new(), Map::new());
        for symbol in contracts {
            let instrument = listed
                .iter()
                .find(|listed| listed.id().symbol.as_str() == symbol)
                .unwrap_or_else(|| panic!("{family}: the demo lists no {symbol}"));
            assert!(instrument.universe().is_ok(), "{symbol}: rule 1 keeps it");
            let spec = stored(instrument);
            let unit = match category {
                Category::Inverse => "Contracts",
                _ => "Base",
            };
            assert!(
                spec["market_step"].get(unit).is_some(),
                "{symbol}: its quantity is in {unit}: {}",
                spec["market_step"]
            );
            let face = FACE_VALUES.iter().find(|(of, _)| *of == symbol);
            match face {
                Some((_, face)) => assert_eq!(
                    decimal(&spec["inverse"]["face_value"], "the face value"),
                    decimal(&json!(face), "the face value"),
                    "{symbol}: what one contract is worth"
                ),
                None => assert!(spec["inverse"].is_null(), "{symbol}: a linear contract"),
            }
            assert!(
                decimal(&spec["tick"], "the tick") > Decimal::ZERO,
                "{symbol}"
            );

            let snapshot = calls
                .timed("prices", Some(symbol), market.prices(instrument.id()))
                .await;
            let snapshot = snapshot.unwrap_or_else(|error| panic!("{symbol}: its prices: {error}"));
            let now = now_utc_ms();
            assert!(
                (now - snapshot.marked_at_ms).abs() <= FRESH_MS,
                "{symbol}: a mark of {} at {now}",
                snapshot.marked_at_ms
            );
            let told = stored(&snapshot);
            assert!(
                decimal(&told["mark"], "the mark") > Decimal::ZERO,
                "{symbol}"
            );
            assert!(
                snapshot.index.is_some() && snapshot.bid.is_some() && snapshot.ask.is_some(),
                "{symbol}: an index and a book: {told}"
            );
            assert!(
                decimal(&told["bid"], "the bid") <= decimal(&told["ask"], "the ask"),
                "{symbol}: {told}"
            );
            specs.insert(symbol.to_string(), spec);
            prices.insert(symbol.to_string(), told);
        }
        let asset = Asset::new(index_asset).expect("an asset");
        let index = calls
            .timed("usd_index", Some(index_asset), market.usd_index(&asset))
            .await;
        let index = index.unwrap_or_else(|error| panic!("{family}: its USD index: {error}"));
        let found = json!({
            "venue": "binance",
            "environment": "demo",
            "family": family,
            "read_at_ms": now_utc_ms(),
            "commit": tested.as_ref().map(|tested| tested.commit.as_str()).ok(),
            "endpoints": endpoints(&gateway, category),
            "listing": { "instruments": listed.len(), "kept": kept, "refused": refused },
            "contracts": specs,
            "prices": prices,
            "usd_index": {
                "asset": index.asset,
                "price": index.price,
                "source": index.source,
                "observed_at_ms": index.observed_at_ms,
            },
            "calls": calls.0,
        });
        let commit = tested.as_ref().map(|tested| tested.commit.as_str()).ok();
        let link = written(family, "", commit, &found);
        if let Ok(tested) = &tested {
            records.extend(live_records(&plan, family, tested, link.as_deref()));
        }
    }
    let Some(ledger) = std::env::var(RECORD).ok().filter(|path| !path.is_empty()) else {
        return;
    };
    let tested = tested.unwrap_or_else(|why| panic!("{RECORD}: {why}"));
    let added = evidence::append(Path::new(&ledger), &records).expect("the records appended");
    println!(
        "{added} live records added to {ledger}, for {}",
        tested.commit
    );
}

/// The demo account's credentials, where the run was told to sign with
/// them. Told to and given none, it fails: a check that was asked for never
/// passes by being skipped.
fn demo_credentials() -> Option<ApiCredentials> {
    if !told(SWITCH) || !told(FUTURES_DEMO) {
        eprintln!("skipping: {SWITCH} and {FUTURES_DEMO} are not both set");
        return None;
    }
    let value = |name: &str| std::env::var(name).ok();
    let credentials = ApiCredentials::resolve(value("QF_API_KEY"), value("QF_API_SECRET"));
    Some(credentials.expect("the demo account's QF_API_KEY and QF_API_SECRET"))
}

// Signed reads of both lines of the demo, with an account's keys: whose
// account they open, its kind, and each reference contract's position mode,
// margin mode and leverage, its position, its brackets and its fee rates.
// Nothing is sent but reads, and what is written names no account and no
// amount. It has not run: it needs the keys of a futures demo account.
#[tokio::test]
async fn on_the_futures_demo_each_line_says_its_accounts_kind_and_modes() {
    let Some(credentials) = demo_credentials() else {
        return;
    };
    // Before anything is written: the commit a file is named by.
    let tested = evidence::tested().ok().map(|tested| tested.commit);
    let gateway =
        FuturesGateway::new(Venue::Binance, Environment::Demo).expect("the demo's gateway");
    for (category, family, contracts, _) in LINES {
        let mut calls = Calls::default();
        let connector = gateway
            .connect(category, credentials.clone())
            .expect("a connector");
        let account = calls
            .timed("account_ref", None, connector.account_ref())
            .await;
        let account = account.unwrap_or_else(|error| panic!("{family}: whose account: {error}"));
        let issued = account.venue_account_id().is_venue_issued();
        let profile = ProfileIdentity::new(
            ProfileId::new("gate").expect("a profile id"),
            account,
            category,
            OwnerTag::generate(),
        )
        .expect("a profile");
        let route = gateway.open(&profile, credentials.clone()).await;
        let route = route.unwrap_or_else(|error| panic!("{family}: no route: {error}"));
        let state = route.account(Lane::Monitoring);
        let market = route.instruments(Lane::Monitoring);

        let snapshot = calls.timed("account", None, state.account()).await;
        let snapshot = snapshot.unwrap_or_else(|error| panic!("{family}: the account: {error}"));
        let arming = snapshot.arming_refusal();
        let told = stored(&snapshot);
        let assets: Vec<&Value> = told["wallets"]
            .as_array()
            .map(|wallets| {
                wallets
                    .iter()
                    .map(|wallet| &wallet["balance"]["asset"])
                    .collect()
            })
            .unwrap_or_default();

        let listed = calls.timed("instruments", None, market.instruments()).await;
        let listed = listed.unwrap_or_else(|error| panic!("{family}: the listing: {error}"));
        let mut by_contract = Map::new();
        for symbol in contracts {
            let instrument = listed
                .iter()
                .find(|listed| listed.id().symbol.as_str() == symbol)
                .unwrap_or_else(|| panic!("{family}: the demo lists no {symbol}"));
            let id = instrument.id();
            let settings = calls
                .timed(
                    "instrument_settings",
                    Some(symbol),
                    state.instrument_settings(id),
                )
                .await;
            let settings =
                settings.unwrap_or_else(|error| panic!("{symbol}: its settings: {error}"));
            let refusal = settings.arming_refusal();
            let settings = stored(&settings);
            let position = calls
                .timed("position", Some(symbol), state.position(id))
                .await;
            let position =
                position.unwrap_or_else(|error| panic!("{symbol}: its position: {error}"));
            let position = stored(&position);
            let brackets = calls
                .timed(
                    "leverage_brackets",
                    Some(symbol),
                    state.leverage_brackets(id),
                )
                .await;
            let brackets =
                brackets.unwrap_or_else(|error| panic!("{symbol}: its brackets: {error}"));
            let brackets = stored(&brackets);
            let top = brackets
                .as_array()
                .and_then(|brackets| brackets.first())
                .map(|bracket| bracket["max_leverage"].clone());
            let fees = calls
                .timed("fee_rates", Some(symbol), state.fee_rates(id))
                .await;
            let fees = fees.unwrap_or_else(|error| panic!("{symbol}: its fee rates: {error}"));
            by_contract.insert(
                symbol.to_string(),
                json!({
                    "position_mode": settings["position_mode"],
                    "margin_mode": settings["margin_mode"],
                    "leverage": settings["leverage"],
                    "arming_refusal": refusal.map(|refusal| refusal.refusal.as_str()),
                    // Which way it is held, never how much or at what price.
                    "held": position["exposure"].get("side"),
                    "liquidation": position["liquidation"]
                        .as_object()
                        .and_then(|told| told.keys().next().cloned()),
                    "brackets": brackets.as_array().map(Vec::len),
                    "highest_leverage": top,
                    "fee_rates": stored(fees),
                }),
            );
        }
        let found = json!({
            "venue": "binance",
            "environment": "demo",
            "family": family,
            "read_at_ms": now_utc_ms(),
            "endpoints": endpoints(&gateway, category),
            "account": {
                "id": if issued { "issued by the venue, left out" } else { "none issued: a key's fingerprint, left out" },
                "kind": told["kind"],
                "multi_asset_margin": told["multi_asset_margin"],
                "arming_refusal": arming.map(|refusal| refusal.refusal.as_str()),
                "wallets_in": assets,
            },
            "contracts": by_contract,
            "calls": calls.0,
        });
        written(family, "account-", tested.as_deref(), &found);
    }
}
