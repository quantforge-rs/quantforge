//! The adapter's reads held to the cases an independent model wrote
//! (`spikes/futures-contract/account_cases.py`): for each call of a port,
//! the requests it must send, in order, each on its own host, signed or not,
//! with its query as it is encoded; the answer Binance gives each; and what
//! the call must come to, digit for digit, in the shared contract's stored
//! form. A case's two hosts, the line's and the wallet API's, are each a
//! server of this machine, and its clock moves on with every answer, so
//! that a time a call stamps says after which answer it was read
//! (`script`).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};

use super::script::{Asked, Played, Script};
use crate::exchange::Lane;
use crate::exchange::futures::LinePorts;
use crate::exchange::futures::tests::StandIn;
use crate::model::futures::{AccountSnapshot, FuturesInstrument, InstrumentSettings};
use crate::model::{Asset, Environment, InstrumentId, Leverage, TimestampMs};
use crate::ports::{Clock, ExchangeError};

/// The fixture `account_cases.py` writes.
const CASES: &str =
    include_str!("../../../../../tests/fixtures/binance_futures_account_cases.json");

#[derive(Deserialize)]
pub(super) struct Fixture {
    format: u32,
    now_ms: TimestampMs,
    tick_ms: i64,
    pub(super) paths: HashMap<String, BTreeMap<String, Option<At>>>,
    pub(super) account_info: AccountInfoAt,
    pub(super) cases: Vec<Case>,
}

#[derive(Deserialize)]
pub(super) struct At {
    pub(super) path: String,
}

#[derive(Deserialize)]
pub(super) struct AccountInfoAt {
    pub(super) path: String,
    pub(super) hosts: HashMap<String, Option<String>>,
}

#[derive(Deserialize)]
pub(super) struct Case {
    pub(super) name: String,
    pub(super) line: String,
    environment: String,
    call: String,
    account: String,
    instrument: Option<InstrumentId>,
    asset: Option<String>,
    leverage: Option<String>,
    pub(super) venue: VecDeque<Asked>,
    pub(super) expected: Expected,
}

#[derive(Deserialize)]
pub(super) struct Expected {
    ok: Option<Value>,
    error: Option<String>,
    pub(super) left_out: Option<Vec<String>>,
    universe: Option<BTreeMap<String, String>>,
    arming: Option<String>,
}

pub(super) fn fixture() -> Fixture {
    let fixture: Fixture = serde_json::from_str(CASES).expect("the cases");
    assert_eq!(fixture.format, 1, "a format this test reads");
    fixture
}

pub(super) fn environment(name: &str) -> Environment {
    match name {
        "mainnet" => Environment::Mainnet,
        "demo" => Environment::Demo,
        other => panic!("no case is of {other}"),
    }
}

/// The ports of the case's line, signed with the test key, confirmed for
/// the case's account and timed by `clock`, with the line at `rest` and the
/// wallet API, where the line's environment has one, at `wallet`.
fn ports(case: &Case, rest: &StandIn, wallet: &StandIn, clock: Arc<dyn Clock>) -> LinePorts {
    let environment = environment(&case.environment);
    let line = Played {
        environment,
        line: &case.line,
        account: &case.account,
        lane: Lane::Ordinary,
    };
    line.ports(rest, wallet, clock)
}

/// What the case's call comes to, in the contract's stored form.
async fn call(case: &Case, ports: &LinePorts) -> Result<Value, ExchangeError> {
    fn stored<T: serde::Serialize>(value: T) -> Value {
        serde_json::to_value(value).expect("the stored form")
    }
    let instrument = || case.instrument.clone().expect("the case's instrument");
    match case.call.as_str() {
        "instruments" => ports.instruments.instruments().await.map(stored),
        "prices" => ports.instruments.prices(&instrument()).await.map(stored),
        "usd_index" => {
            let asset = Asset::new(case.asset.clone().expect("the case's asset")).expect("asset");
            let index = ports.instruments.usd_index(&asset).await?;
            Ok(json!({
                "asset": index.asset,
                "price": index.price,
                "source": index.source,
                "observed_at_ms": index.observed_at_ms,
            }))
        }
        "account" => ports.account.account().await.map(stored),
        "position" => ports.account.position(&instrument()).await.map(stored),
        "positions" => ports.account.positions().await.map(stored),
        "instrument_settings" => {
            let settings = ports.account.instrument_settings(&instrument()).await;
            settings.map(stored)
        }
        "leverage_brackets" => {
            let brackets = ports.account.leverage_brackets(&instrument()).await;
            brackets.map(stored)
        }
        "fee_rates" => ports.account.fee_rates(&instrument()).await.map(stored),
        "set_leverage" => {
            let asked = case.leverage.clone().expect("the case's leverage");
            let asked = Leverage::try_from(asked).expect("a leverage");
            let set = ports.leverage.set_leverage(&instrument(), asked).await;
            set.map(stored)
        }
        other => panic!("no port has a call {other}"),
    }
}

/// An answer read back from its stored form, which checks it again.
fn read_back<T: serde::de::DeserializeOwned>(case: &Case, answer: &Value) -> T {
    serde_json::from_value(answer.clone())
        .unwrap_or_else(|err| panic!("{}: the answer does not read back: {err}", case.name))
}

/// What the model's checks say of an answer the adapter gave: which
/// instruments universe rule 1 keeps, and whether an account may arm.
fn judged(case: &Case, answer: &Value) -> (Option<BTreeMap<String, String>>, Option<String>) {
    match case.call.as_str() {
        "instruments" => {
            let listed: Vec<FuturesInstrument> = read_back(case, answer);
            let verdicts = listed.iter().map(|instrument| {
                let verdict = match instrument.universe() {
                    Ok(()) => "kept",
                    Err(refusal) => {
                        use crate::model::futures::UniverseRefusal::*;
                        match refusal {
                            TradFi => "tradfi",
                            Dated { .. } => "dated",
                            NotTrading { .. } => "not_trading",
                            NotUsdtSettled { .. } => "not_usdt_settled",
                        }
                    }
                };
                (instrument.id().symbol.to_string(), verdict.to_string())
            });
            (Some(verdicts.collect()), None)
        }
        "account" => {
            let account: AccountSnapshot = read_back(case, answer);
            let refusal = account.arming_refusal();
            (
                None,
                refusal.map(|refusal| refusal.refusal.as_str().to_string()),
            )
        }
        "instrument_settings" => {
            let settings: InstrumentSettings = read_back(case, answer);
            let refusal = settings.arming_refusal();
            (
                None,
                refusal.map(|refusal| refusal.refusal.as_str().to_string()),
            )
        }
        _ => (None, None),
    }
}

#[tokio::test]
async fn every_call_asks_what_the_cases_say_and_comes_to_what_they_say() {
    let fixture = fixture();
    assert!(fixture.cases.len() >= 80, "found {}", fixture.cases.len());
    for case in &fixture.cases {
        let name = &case.name;
        let script = Script::of(case.venue.clone());
        let (rest, wallet) = (script.host("rest").await, script.host("account_info").await);
        let clock = script.clock(fixture.now_ms, fixture.tick_ms);
        let outcome = call(case, &ports(case, &rest, &wallet, clock)).await;

        let (wrong, left) = script.faults();
        assert!(wrong.is_empty(), "{name}: {wrong:?}");
        assert_eq!(left, 0, "{name}: requests of the case that were never sent");
        match (&case.expected.ok, &case.expected.error) {
            (Some(expected), None) => {
                let answer = outcome.unwrap_or_else(|err| panic!("{name}: {err}"));
                assert_eq!(&answer, expected, "{name}");
                let (universe, arming) = judged(case, &answer);
                assert_eq!(universe, case.expected.universe, "{name}");
                assert_eq!(arming, case.expected.arming, "{name}");
            }
            (None, Some(kind)) => {
                let error = outcome.expect_err(name);
                assert_eq!(error.kind().as_str(), kind, "{name}: {error}");
            }
            other => panic!("{name}: a case comes to one thing, not {other:?}"),
        }
    }
}
