//! A line's reads held to the cases an independent model wrote
//! (`spikes/futures-contract/account_cases.py`), from outside the crate:
//! the instruments, the prices, the account, its positions and settings,
//! and the one setting that is changed. The crate's own tests replay every
//! case against the adapter's ports. Here a case goes the way a caller's
//! does: through the gateway, and through the route of a profile whose
//! account the venue names as the route is opened.
//!
//! Only the demo's cases run: a stand-in plays a test environment alone, so
//! mainnet's, with the wallet API's word on an account's kind, stay the
//! crate's own tests'.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use quantforge::exchange::{ApiCredentials, FuturesGateway, FuturesRoute, Lane};
use quantforge::model::futures::{
    AccountSnapshot, FuturesInstrument, InstrumentSettings, ProfileIdentity, UniverseRefusal,
};
use quantforge::model::{Asset, Environment, InstrumentId, Leverage, TimestampMs, Venue};
use quantforge::ports::{Clock, ExchangeError};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::parity;
use crate::stand_in::{Answer, StandIn, Taken};
use crate::support::block_on;

/// The fixture `account_cases.py` writes.
pub(crate) const CASES: &str = "tests/fixtures/binance_futures_account_cases.json";

#[derive(Deserialize)]
pub(crate) struct Fixture {
    format: u32,
    now_ms: TimestampMs,
    tick_ms: i64,
    pub(crate) cases: Vec<Case>,
}

#[derive(Deserialize)]
pub(crate) struct Case {
    pub(crate) name: String,
    line: String,
    pub(crate) environment: String,
    call: String,
    account: String,
    instrument: Option<InstrumentId>,
    asset: Option<String>,
    leverage: Option<String>,
    venue: VecDeque<Asked>,
    expected: Expected,
}

/// One request a case's venue is to be sent, and what it answers.
#[derive(Clone, Deserialize)]
struct Asked {
    host: String,
    method: String,
    path: String,
    query: String,
    signed: bool,
    status: u16,
    answer: Value,
}

#[derive(Deserialize)]
struct Expected {
    ok: Option<Value>,
    error: Option<String>,
    universe: Option<BTreeMap<String, String>>,
    arming: Option<String>,
}

pub(crate) fn fixture() -> Fixture {
    let fixture: Fixture = serde_json::from_str(&parity::read(CASES)).expect("the cases");
    assert_eq!(fixture.format, 1, "a format this gate reads");
    fixture
}

/// A venue as a case scripts it. Until the route is open it says whose
/// account a key opens, and nothing else; from then on it is to be sent the
/// case's requests, in order, and nothing else.
struct Script {
    account: String,
    left: Mutex<Option<VecDeque<Asked>>>,
    answered: AtomicI64,
    wrong: Mutex<Vec<String>>,
}

impl Script {
    fn answer(&self, taken: &Taken) -> Answer {
        if taken.path.ends_with("/time") {
            return (
                200,
                Vec::new(),
                json!({ "serverTime": 1_800_000_020_000_i64 }),
            );
        }
        let mut wrong = self.wrong.lock().expect("the mismatches");
        let mut left = self.left.lock().expect("the script");
        let Some(left) = left.as_mut() else {
            if taken.path.ends_with("/balance") {
                let balances = json!([{ "accountAlias": self.account, "asset": "USDT" }]);
                return (200, Vec::new(), balances);
            }
            wrong.push(format!(
                "{} {} before the route was open",
                taken.method, taken.path
            ));
            return (500, Vec::new(), json!({}));
        };
        let Some(next) = left.pop_front() else {
            wrong.push(format!("an unexpected {} {}", taken.method, taken.path));
            return (500, Vec::new(), json!({}));
        };
        // A signed query ends with the receive window, the time and the
        // signature, which the case does not state.
        let signed_part = taken.query.find("recvWindow=");
        let params = match signed_part {
            Some(0) => "",
            Some(at) => &taken.query[..at - 1],
            None => taken.query.as_str(),
        };
        let sent = (taken.method.as_str(), taken.path.as_str(), params);
        let due = (
            next.method.as_str(),
            next.path.as_str(),
            next.query.as_str(),
        );
        if sent != due {
            wrong.push(format!("{sent:?} was sent where {due:?} was due"));
        }
        let signed = !taken.api_key.is_empty() && taken.query.contains("signature=");
        let bare = taken.api_key.is_empty() && signed_part.is_none();
        if next.signed != signed || next.signed == bare {
            wrong.push(format!(
                "{} {} is to be {}",
                next.method,
                next.path,
                if next.signed {
                    "signed with the key"
                } else {
                    "sent without a key"
                }
            ));
        }
        self.answered.fetch_add(1, Ordering::SeqCst);
        (next.status, Vec::new(), next.answer)
    }
}

/// A clock that reads a case's time, and its tick more for every answer
/// the case's venue has given, so that a time a call stamps says after
/// which answer it was read.
#[derive(Debug)]
struct Ticking {
    answered: Arc<Script>,
    now_ms: TimestampMs,
    tick_ms: i64,
}

impl std::fmt::Debug for Script {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Script").finish_non_exhaustive()
    }
}

impl Clock for Ticking {
    fn now_ms(&self) -> TimestampMs {
        self.now_ms + self.tick_ms * self.answered.answered.load(Ordering::SeqCst)
    }
}

/// The profile whose account is the case's, on the case's line.
fn identity(case: &Case) -> ProfileIdentity {
    let category = match case.line.as_str() {
        "linear" => "Linear",
        "inverse" => "Inverse",
        other => panic!("{}: no line is {other}", case.name),
    };
    serde_json::from_value(json!({
        "id": "main",
        "account_ref": {
            "venue": "Binance",
            "environment": "Demo",
            "venue_account_id": { "Venue": case.account },
        },
        "category": category,
        "owner_tag": "k3x9p2",
    }))
    .expect("a profile's identity")
}

fn stored<T: serde::Serialize>(value: T) -> Value {
    serde_json::to_value(value).expect("the stored form")
}

/// What the case's call comes to, in the contract's stored form.
async fn call(case: &Case, route: &FuturesRoute) -> Result<Value, ExchangeError> {
    let lane = Lane::Ordinary;
    let instrument = || case.instrument.clone().expect("the case's instrument");
    match case.call.as_str() {
        "instruments" => route.instruments(lane).instruments().await.map(stored),
        "prices" => route
            .instruments(lane)
            .prices(&instrument())
            .await
            .map(stored),
        "usd_index" => {
            let asset = Asset::new(case.asset.clone().expect("the case's asset")).expect("asset");
            let index = route.instruments(lane).usd_index(&asset).await?;
            Ok(json!({
                "asset": index.asset,
                "price": index.price,
                "source": index.source,
                "observed_at_ms": index.observed_at_ms,
            }))
        }
        "account" => route.account(lane).account().await.map(stored),
        "position" => route
            .account(lane)
            .position(&instrument())
            .await
            .map(stored),
        "positions" => route.account(lane).positions().await.map(stored),
        "instrument_settings" => {
            let settings = route.account(lane).instrument_settings(&instrument()).await;
            settings.map(stored)
        }
        "leverage_brackets" => {
            let brackets = route.account(lane).leverage_brackets(&instrument()).await;
            brackets.map(stored)
        }
        "fee_rates" => route
            .account(lane)
            .fee_rates(&instrument())
            .await
            .map(stored),
        "set_leverage" => {
            let asked = case.leverage.clone().expect("the case's leverage");
            let asked = Leverage::try_from(asked).expect("a leverage");
            let set = route
                .leverage(lane)
                .set_leverage(&instrument(), asked)
                .await;
            set.map(stored)
        }
        other => panic!("{}: no port has a call {other}", case.name),
    }
}

/// What universe rule 1 says of an instrument, by the word the model's
/// cases have for it.
pub(crate) fn universe_verdict(instrument: &FuturesInstrument) -> &'static str {
    match instrument.universe() {
        Ok(()) => "kept",
        Err(UniverseRefusal::TradFi) => "tradfi",
        Err(UniverseRefusal::Dated { .. }) => "dated",
        Err(UniverseRefusal::NotTrading { .. }) => "not_trading",
        Err(UniverseRefusal::NotUsdtSettled { .. }) => "not_usdt_settled",
    }
}

/// What the model's own checks say of an answer the adapter gave: which
/// instruments universe rule 1 keeps, and whether an account may arm.
fn judged(case: &Case, answer: &Value) -> (Option<BTreeMap<String, String>>, Option<String>) {
    fn read_back<T: serde::de::DeserializeOwned>(case: &Case, answer: &Value) -> T {
        serde_json::from_value(answer.clone())
            .unwrap_or_else(|error| panic!("{}: the answer does not read back: {error}", case.name))
    }
    match case.call.as_str() {
        "instruments" => {
            let listed: Vec<FuturesInstrument> = read_back(case, answer);
            let verdicts = listed.iter().map(|instrument| {
                let verdict = universe_verdict(instrument).to_string();
                (instrument.id().symbol.to_string(), verdict)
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

/// Sends the case's call through a profile's own route to a venue the case
/// scripts, and fails where it asks or comes to anything but what the case
/// says.
pub(crate) fn run(fixture: &Fixture, case: &Case) {
    let name = &case.name;
    assert_eq!(
        case.environment, "demo",
        "{name}: a stand-in plays a test environment"
    );
    assert!(
        case.venue.iter().all(|asked| asked.host == "rest"),
        "{name}: a demo line has one host"
    );
    block_on(async {
        let script = Arc::new(Script {
            account: case.account.clone(),
            left: Mutex::new(None),
            answered: AtomicI64::new(0),
            wrong: Mutex::default(),
        });
        let venue = {
            let script = script.clone();
            StandIn::answering(move |taken| script.answer(taken)).await
        };
        let clock = Arc::new(Ticking {
            answered: script.clone(),
            now_ms: fixture.now_ms,
            tick_ms: fixture.tick_ms,
        });
        let gateway = FuturesGateway::at_stand_in(Venue::Binance, Environment::Demo, &venue.url)
            .expect("a gateway")
            .timed_by(clock);
        let credentials = ApiCredentials {
            api_key: "key-sentinel".to_string(),
            secret: "secret-sentinel".to_string(),
        };
        let route = gateway.open(&identity(case), credentials).await;
        let route = route.unwrap_or_else(|error| panic!("{name}: no route: {error}"));
        *script.left.lock().expect("the script") = Some(case.venue.clone());

        let outcome = call(case, &route).await;

        let wrong = script.wrong.lock().expect("the mismatches").clone();
        assert!(wrong.is_empty(), "{name}: {wrong:?}");
        let left = script.left.lock().expect("the script");
        let left = left.as_ref().map_or(0, VecDeque::len);
        assert_eq!(left, 0, "{name}: requests of the case that were never sent");
        match (&case.expected.ok, &case.expected.error) {
            (Some(expected), None) => {
                let answer = outcome.unwrap_or_else(|error| panic!("{name}: {error}"));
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
    });
}
