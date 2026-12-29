//! The adapter held to its documentation as `spikes/futures-contract/`
//! transcribed it on the day it was read: every endpoint, limit and path,
//! and what every error code and answer means, on both lines. And whose
//! account a key opens, asked of a server on this machine. `cases` holds
//! what it reads to the cases an independent model wrote, `reads` where it
//! asks to the same cases, `orders` what it sends and reads back of an
//! order to the cases of a second model, each against the venue `script`
//! plays, `order_guards` what of an order no case can say, `route` what a
//! profile's route sends of them, `market` its candles and their stream to
//! the cases of a third, `stops` a position's stop and the orders Binance
//! placed itself to the cases of a fourth, `stop_guards` what of a stop no
//! case can say, and `page` the venue's page in `docs/` to all of them.

mod cases;
mod market;
mod order_guards;
mod orders;
mod page;
mod reads;
mod route;
mod script;
mod stop_guards;
mod stops;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::json;
use url::Url;

use super::super::types::BinanceApiError;
use super::client::lines;
use super::endpoints::endpoints;
use super::errors::{classify_inverse, classify_linear};
use super::products::Line;
/// The two products, which the transport's tests send for as well.
pub(in crate::exchange::binance) use super::products::{INVERSE, LINEAR};
use crate::exchange::futures::tests::{API_KEY, SECRET, StandIn, credentials};
use crate::exchange::futures::{ByLine, FuturesEndpoints, FuturesLine};
use crate::exchange::{Lane, binance::signing};
use crate::model::futures::OrderLookupGuarantee;
use crate::model::{AccountRef, Environment, Venue, VenueAccountId};
use crate::ports::futures::{AccountIdSource, FuturesCapabilities, StopReplacement};
use crate::{ExchangeError, ExchangeErrorKind};

/// The fixtures `endpoints.py` and `error_cases.py` write.
const ENDPOINTS: &str = include_str!("../../../../tests/fixtures/binance_futures_endpoints.json");
const ERRORS: &str = include_str!("../../../../tests/fixtures/binance_futures_errors.json");

const LINES: [(&str, &Line); 2] = [("linear", &LINEAR), ("inverse", &INVERSE)];

#[derive(Deserialize)]
struct Documented {
    format: u32,
    read: String,
    endpoints: Vec<Row>,
    paths: HashMap<String, Paths>,
    limits: Limits,
    changes: Vec<Change>,
}

#[derive(Deserialize)]
struct Row {
    line: String,
    environment: String,
    rest: String,
    public_stream: String,
    market_stream: String,
    private_stream: String,
    order_api: String,
}

#[derive(Deserialize)]
struct Paths {
    time: String,
    balance: String,
}

#[derive(Deserialize)]
struct Limits {
    shared_by: Vec<String>,
    weight: Limit,
    orders: Vec<Limit>,
}

#[derive(Deserialize)]
struct Limit {
    scope: String,
    seconds: i64,
    limit: u32,
    header: String,
}

#[derive(Deserialize)]
struct Change {
    effective: String,
    lines: Vec<String>,
}

#[derive(Deserialize)]
struct Errors {
    format: u32,
    codes: HashMap<String, Vec<(i64, String, String, String)>>,
    answers: Vec<Answer>,
}

#[derive(Deserialize)]
struct Answer {
    what: String,
    status: u16,
    body: String,
    kind: String,
}

fn documented() -> Documented {
    let documented: Documented = serde_json::from_str(ENDPOINTS).expect("the endpoints");
    assert_eq!(documented.format, 1, "a format this test reads");
    documented
}

fn errors() -> Errors {
    let errors: Errors = serde_json::from_str(ERRORS).expect("the errors");
    assert_eq!(errors.format, 1, "a format this test reads");
    errors
}

fn line_of<'a, T>(lines: &'a ByLine<T>, name: &str) -> &'a T {
    match name {
        "linear" => &lines.linear,
        "inverse" => &lines.inverse,
        other => panic!("no line is called {other}"),
    }
}

/// Both lines of `environment`, played by the server of this machine at
/// `url`: each endpoint keeps the path it is documented at, its streams
/// over `ws` there.
pub(super) fn lines_at(environment: Environment, url: &Url) -> ByLine<Arc<dyn FuturesLine>> {
    let documented = endpoints(environment).expect("the endpoints");
    lines(
        environment,
        ByLine {
            linear: documented.linear.played_by(url),
            inverse: documented.inverse.played_by(url),
        },
    )
}

#[test]
fn every_line_is_bound_to_its_documented_endpoints_in_each_environment() {
    let mut rows = 0;
    for environment in [
        Environment::Mainnet,
        Environment::Testnet,
        Environment::Demo,
    ] {
        let documented: Vec<Row> = documented()
            .endpoints
            .into_iter()
            .filter(|row| row.environment == environment.as_str())
            .collect();
        if documented.is_empty() {
            let error = endpoints(environment).expect_err("no such system is documented");
            assert_eq!(error.kind(), ExchangeErrorKind::InvalidRequest);
            continue;
        }
        let bound = endpoints(environment).expect("the endpoints");
        for row in documented {
            let bound = line_of(&bound, &row.line);
            for (bound, documented) in [
                (&bound.rest, &row.rest),
                (&bound.public_stream, &row.public_stream),
                (&bound.market_stream, &row.market_stream),
                (&bound.private_stream, &row.private_stream),
                (&bound.order_api, &row.order_api),
            ] {
                assert_eq!(bound.as_str(), documented, "{} {environment}", row.line);
            }
            rows += 1;
        }
    }
    assert_eq!(rows, 4, "rows of the documentation");
}

#[test]
fn both_products_count_against_the_documented_limits_and_read_the_documented_paths() {
    let documented = documented();
    let limits = &documented.limits;
    assert_eq!(limits.shared_by, ["linear", "inverse"]);
    assert_eq!(limits.weight.seconds, 60);
    for (name, line) in LINES {
        let product = &line.product;
        assert_eq!(product.used_weight_header, limits.weight.header, "{name}");
        assert_eq!(product.weight_per_minute, limits.weight.limit, "{name}");
        let windows = product
            .futures
            .as_ref()
            .expect("what a futures product adds")
            .order_windows;
        let documented_windows: Vec<(i64, u32, &str)> = limits
            .orders
            .iter()
            .map(|window| (window.seconds * 1_000, window.limit, window.header.as_str()))
            .collect();
        let windows: Vec<(i64, u32, &str)> = windows
            .iter()
            .map(|window| (window.length_ms, window.limit, window.count_header))
            .collect();
        assert_eq!(windows, documented_windows, "{name}");
        let paths = &documented.paths[name];
        assert_eq!(product.time_path, paths.time);
        assert_eq!(line.balance_path, paths.balance);
    }
}

/// The kind each line gives an answer of `status` with `body`, read as the
/// transport reads it.
fn kinds(status: u16, body: &str) -> [(&'static str, ExchangeErrorKind); 2] {
    let status = StatusCode::from_u16(status).expect("a status");
    let (code, message) = match serde_json::from_str::<BinanceApiError>(body) {
        Ok(error) => (Some(error.code), error.msg),
        Err(_) => (None, body.to_string()),
    };
    [
        ("linear", classify_linear(status, code, &message)),
        ("inverse", classify_inverse(status, code, &message)),
    ]
}

#[test]
fn every_documented_code_is_read_as_its_own_lines_page_means_it() {
    let errors = errors();
    for (line, count) in [("linear", 207), ("inverse", 155)] {
        let codes = &errors.codes[line];
        assert_eq!(codes.len(), count, "{line}");
        for (code, name, message, expected) in codes {
            let body = json!({ "code": code, "msg": message }).to_string();
            let kinds: BTreeMap<_, _> = kinds(400, &body).into_iter().collect();
            assert_eq!(kinds[line].as_str(), expected, "{line} {code} {name}");
        }
    }
}

// The tables hold no code its page does not list, so none is taken for a
// refusal on the word of another product's page.
#[test]
fn a_code_its_page_does_not_list_is_no_refusal() {
    let errors = errors();
    let listed: HashMap<&str, Vec<i64>> = errors
        .codes
        .iter()
        .map(|(line, codes)| {
            let codes = codes.iter().map(|(code, ..)| *code).collect();
            (line.as_str(), codes)
        })
        .collect();
    for code in -9_999..=0 {
        let body = json!({ "code": code, "msg": "unlisted" }).to_string();
        for (line, kind) in kinds(400, &body) {
            if !listed[line].contains(&code) {
                assert_eq!(kind, ExchangeErrorKind::Other, "{line} {code}");
            }
        }
    }
}

#[test]
fn every_documented_answer_means_the_same_on_both_lines() {
    let answers = errors().answers;
    assert!(answers.len() >= 25, "found {}", answers.len());
    for answer in answers {
        for (line, kind) in kinds(answer.status, &answer.body) {
            assert_eq!(kind.as_str(), answer.kind, "{line}: {}", answer.what);
        }
    }
}

/// `line` in `environment`, whose endpoints are all at `url`.
fn played(environment: Environment, url: &Url) -> ByLine<Arc<dyn FuturesLine>> {
    let endpoints = || FuturesEndpoints {
        rest: url.clone(),
        public_stream: url.clone(),
        market_stream: url.clone(),
        private_stream: url.clone(),
        order_api: url.clone(),
        account_info: None,
    };
    lines(
        environment,
        ByLine {
            linear: endpoints(),
            inverse: endpoints(),
        },
    )
}

async fn account(line: &Arc<dyn FuturesLine>, api_key: &str) -> Result<AccountRef, ExchangeError> {
    let connector = line.signing_with(credentials(api_key)).on(Lane::Ordinary);
    connector.identity.account_ref().await
}

#[tokio::test]
async fn each_line_reads_its_account_from_its_own_balances_signed() {
    let stand_in = StandIn::of(&[(API_KEY, "SgsR")]).await;
    let lines = played(Environment::Mainnet, &stand_in.url);
    let documented = documented();
    for (name, _) in LINES {
        let line = line_of(&lines, name);
        let found = account(line, API_KEY).await.expect("an account");
        let expected = VenueAccountId::issued("SgsR").expect("an id");
        assert_eq!(
            found,
            AccountRef::new(Venue::Binance, Environment::Mainnet, expected).expect("a ref")
        );
        let asked = stand_in.taken().pop().expect("a request");
        assert_eq!(asked.path, format!("/{}", documented.paths[name].balance));
        assert_eq!(asked.api_key, API_KEY);
        let (payload, signature) = asked.query.rsplit_once("&signature=").expect("signed");
        assert!(payload.starts_with("recvWindow=5000&timestamp="), "{name}");
        assert_eq!(
            signing::sign(SECRET, payload).expect("a signature"),
            signature
        );
    }
}

// A profile on mainnet needs the venue's own ID; on demo, where the venue
// may give none, the key's fingerprint stands in.
#[tokio::test]
async fn an_account_binance_does_not_name_is_refused_on_mainnet_and_its_key_stands_in_on_demo() {
    let stand_in = StandIn::of(&[(API_KEY, "")]).await;
    for (name, _) in LINES {
        let mainnet = played(Environment::Mainnet, &stand_in.url);
        let error = account(line_of(&mainnet, name), API_KEY)
            .await
            .expect_err("no id on mainnet");
        assert!(
            error
                .to_string()
                .contains("needs the venue's account id, not a key fingerprint"),
            "{error}"
        );
        let demo = played(Environment::Demo, &stand_in.url);
        let found = account(line_of(&demo, name), API_KEY)
            .await
            .expect("a stand-in for the id");
        assert_eq!(
            found.venue_account_id(),
            &VenueAccountId::fingerprint(API_KEY)
        );
    }
}

#[tokio::test]
async fn a_line_without_credentials_asks_for_no_account() {
    let stand_in = StandIn::of(&[(API_KEY, "SgsR")]).await;
    let lines = played(Environment::Demo, &stand_in.url);
    for (name, _) in LINES {
        let connector = line_of(&lines, name).on(Lane::Ordinary).identity;
        let error = connector.account_ref().await.expect_err("no credentials");
        assert_eq!(error.kind(), ExchangeErrorKind::MissingCredentials);
    }
    assert!(stand_in.taken().is_empty());
}

// What a line says of itself. Of a lookup, the least it can: how soon
// Binance finds an order is not measured, so "not found" proves nothing. Of
// a stop, ADR 0002 §7: after the first fill, bridged, its end attributed.
#[test]
fn each_line_names_its_account_by_binances_id_and_takes_no_lookup_that_finds_nothing_for_proof() {
    let lines = played(
        Environment::Demo,
        &Url::parse("http://127.0.0.1:9/").expect("a url"),
    );
    for (name, _) in LINES {
        let capabilities = line_of(&lines, name)
            .on(Lane::Ordinary)
            .orders
            .capabilities();
        let expected = FuturesCapabilities {
            stop_replacement: StopReplacement::Bridge,
            stop_at_entry: false,
            stop_client_ids: true,
            cancel_attribution: true,
            account_id: AccountIdSource::Venue,
            order_lookup: OrderLookupGuarantee {
                visibility_verified: false,
                unfilled_retention_ms: 3 * 86_400_000,
            },
            ..FuturesCapabilities::default()
        };
        assert_eq!(capabilities, expected, "{name}");
        assert!(
            !capabilities.stop_at_entry,
            "{name}: binance attaches no stop to an entry"
        );
    }
}
