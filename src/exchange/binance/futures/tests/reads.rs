//! Where a line asks, held to the paths and hosts the cases were written
//! for; which instruments a listing leaves out; and that the one setting a
//! line changes goes nowhere before its account is proved.

use std::collections::BTreeMap;

use rust_decimal::Decimal;
use serde_json::json;

use super::super::client::lines;
use super::super::endpoints::endpoints;
use super::super::instruments;
use super::super::products::{ACCOUNT_INFO_PATH, Line};
use super::cases::{environment, fixture};
use super::{LINES, line_of, played};
use crate::ExchangeErrorKind;
use crate::exchange::Lane;
use crate::exchange::futures::tests::{API_KEY, StandIn, credentials};
use crate::exchange::futures::{ByLine, FuturesEndpoints};
use crate::model::{Asset, Environment, ExchangeId, InstrumentId, Leverage, Symbol};

// The port warns of what it leaves out, and the cases name it.
#[test]
fn the_instruments_a_listing_leaves_out_are_the_ones_the_cases_name() {
    let mut left_out = 0;
    for case in fixture().cases {
        let Some(expected) = case.expected.left_out else {
            continue;
        };
        let line = LINES
            .iter()
            .find(|(name, _)| *name == case.line)
            .map(|(_, line)| line.exchange)
            .expect("a line");
        let listing = case.venue[0].answer.clone();
        let (_, found) = instruments::read(line, listing, 0).expect("a listing");
        let found: Vec<String> = found.into_iter().map(|left| left.symbol).collect();
        assert_eq!(found, expected, "{}", case.name);
        left_out += found.len();
    }
    assert!(left_out > 0, "no case leaves an instrument out");
}

#[test]
fn each_line_is_asked_at_the_paths_the_cases_were_written_for() {
    let fixture = fixture();
    for (name, line) in LINES {
        let line: &Line = line;
        let paths = &line.paths;
        let found: BTreeMap<&str, Option<&str>> = [
            ("instruments", Some(paths.instruments)),
            ("mark", Some(paths.mark)),
            ("book", Some(paths.book)),
            ("usd_index", Some(paths.usd_index)),
            ("balance", Some(line.balance_path)),
            ("positions", Some(paths.positions)),
            ("account", Some(paths.account)),
            ("modes", Some(paths.modes)),
            ("symbol_config", paths.symbol_config),
            ("brackets", Some(paths.brackets)),
            ("fees", Some(paths.fees)),
            ("leverage", Some(paths.leverage)),
            ("open_orders", Some(paths.open_orders)),
            ("open_stops", Some(paths.open_stops)),
        ]
        .into_iter()
        .collect();
        let documented: BTreeMap<&str, Option<&str>> = fixture.paths[name]
            .iter()
            .map(|(role, at)| (role.as_str(), at.as_ref().map(|at| at.path.as_str())))
            .collect();
        assert_eq!(found, documented, "{name}");
    }
    assert_eq!(ACCOUNT_INFO_PATH, fixture.account_info.path);
}

// The account's kind is asked of the wallet API where the environment has
// one, and of nothing where it has none.
#[test]
fn each_environment_is_bound_to_the_wallet_api_the_cases_name_or_to_none() {
    let fixture = fixture();
    for name in ["mainnet", "demo"] {
        let bound = endpoints(environment(name)).expect("the endpoints");
        for line in [&bound.linear, &bound.inverse] {
            let host = line.account_info.as_ref().map(url::Url::as_str);
            assert_eq!(host, fixture.account_info.hosts[name].as_deref(), "{name}");
        }
    }
}

// Rail 14 for the one setting a line changes: what the change is decided on
// is read, and the change itself goes nowhere before the account is proved.
#[tokio::test]
async fn a_line_whose_account_is_not_confirmed_reads_for_a_leverage_and_sets_none() {
    let stand_in = StandIn::answering(|request| {
        let body = match request.path.as_str() {
            "/fapi/v1/time" => json!({ "serverTime": 1_800_000_020_000_i64 }),
            "/fapi/v1/leverageBracket" => json!([{ "symbol": "SOLUSDT", "brackets": [
                { "bracket": 1, "initialLeverage": 100, "notionalCap": 5000, "notionalFloor": 0 }
            ] }]),
            "/fapi/v1/symbolConfig" => json!([{
                "symbol": "SOLUSDT", "marginType": "ISOLATED", "leverage": 5
            }]),
            "/fapi/v3/positionRisk" | "/fapi/v1/openOrders" | "/fapi/v1/openAlgoOrders" => {
                json!([])
            }
            _ => return (500, Vec::new(), json!({})),
        };
        (200, Vec::new(), body)
    })
    .await;
    let lines = played(Environment::Demo, &stand_in.url);
    let line = line_of(&lines, "linear").signing_with(credentials(API_KEY));
    let instrument = InstrumentId::new(
        ExchangeId::BinanceLinear,
        Symbol::new("SOLUSDT").expect("a symbol"),
        Asset::new("USDT").expect("an asset"),
    );
    let twenty = Leverage::new(Decimal::from(20)).expect("a leverage");
    let error = line
        .on(Lane::Ordinary)
        .leverage
        .set_leverage(&instrument, twenty)
        .await
        .expect_err("an unproved account");
    assert_eq!(error.kind(), ExchangeErrorKind::InvalidRequest);
    assert_eq!(
        error.to_string(),
        "invalid request: no setting change goes to binance's usd-m futures before the account \
         behind the credentials is confirmed to be the profile's"
    );
    assert_eq!(
        stand_in.paths(),
        [
            "GET /fapi/v1/time",
            "GET /fapi/v1/leverageBracket",
            "GET /fapi/v3/positionRisk",
            "GET /fapi/v1/symbolConfig",
            "GET /fapi/v1/openOrders",
            "GET /fapi/v1/openAlgoOrders",
        ]
    );
}

// Both lines ask one wallet API from one IP: what it limits, it limits for
// both, and the one that comes second is not sent.
#[tokio::test]
async fn a_pause_the_wallet_api_asks_of_one_line_holds_back_the_other_lines_read_of_it() {
    let rest = StandIn::answering(|request| {
        let body = match request.path.as_str() {
            path if path.ends_with("/time") => json!({ "serverTime": 1_800_000_020_000_i64 }),
            path if path.ends_with("/balance") => json!([{
                "accountAlias": "SgsR", "asset": "BTC", "balance": "1", "availableBalance": "1"
            }]),
            "/fapi/v1/accountConfig" => {
                json!({ "dualSidePosition": false, "multiAssetsMargin": false })
            }
            _ => return (500, Vec::new(), json!({})),
        };
        (200, Vec::new(), body)
    })
    .await;
    let wallet = StandIn::answering(|request| {
        if request.path.ends_with("/time") {
            return (
                200,
                Vec::new(),
                json!({ "serverTime": 1_800_000_020_000_i64 }),
            );
        }
        let paused = json!({ "code": -1003, "msg": "Too much request weight used." });
        (429, vec![("retry-after", "120")], paused)
    })
    .await;
    let endpoints = || FuturesEndpoints {
        rest: rest.url.clone(),
        public_stream: rest.url.clone(),
        market_stream: rest.url.clone(),
        private_stream: rest.url.clone(),
        order_api: rest.url.clone(),
        account_info: Some(wallet.url.clone()),
    };
    let lines = lines(
        Environment::Mainnet,
        ByLine {
            linear: endpoints(),
            inverse: endpoints(),
        },
    );
    for (name, _) in LINES {
        let line = line_of(&lines, name).signing_with(credentials(API_KEY));
        let error = line
            .on(Lane::Ordinary)
            .account
            .account()
            .await
            .expect_err("a paused wallet api");
        assert_eq!(
            error.kind(),
            ExchangeErrorKind::RateLimited,
            "{name}: {error}"
        );
    }
    let asked = wallet.paths();
    let kinds = asked.iter().filter(|path| path.ends_with("/account/info"));
    assert_eq!(kinds.count(), 1, "a paused api was asked again: {asked:?}");
}
