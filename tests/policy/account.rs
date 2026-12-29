//! A profile's own line as its venue reports it, through the gateway and on
//! each backend: the policy held to the listing Binance's adapter reads,
//! the account behind the route held to the modes a profile may arm in, and
//! the same of both whichever store kept the profile. The venue is played
//! on this machine, with the demo's own listing as it was recorded
//! (`tests/fixtures/binance_futures_account_cases.json`).
//!
//! Two tests ask Binance's demo itself, on a run told to: one sends signed
//! reads and nothing else, and one, told to once more, sets a leverage and
//! puts it back. They take turns, since the first reads the leverage the
//! second changes.

use std::collections::HashMap;
use std::io::Write;
use std::sync::Arc;

use quantforge::ExchangeErrorKind;
use quantforge::automation::{AssetSettings, PolicyError, PolicyService};
use quantforge::exchange::{FuturesGateway, FuturesRoute, Lane};
use quantforge::model::futures::{
    AccountKind, Liquidation, LiquidationGap, PolicyChange, PolicyProblemKind, PoolScope,
    PositionMode, ProfileIdentity, ProfilePolicy, RiskPercent, StopFallback,
};
use quantforge::model::{
    Asset, Category, Environment, ExchangeId, InstrumentId, Leverage, Money, Refusal, Symbol,
    Venue as VenueName,
};
use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::routes::{API_KEY, credentials, demo_credentials, gateway, id};
use crate::stand_in::StandIn;
use crate::support::{Backend, Ticking, on_each_backend};

/// The cases an independent model wrote, of which the demo's listings are
/// taken.
const CASES: &str = include_str!("../fixtures/binance_futures_account_cases.json");

/// A line, the contract of it the tests trade, what that settles in, and
/// one the universe leaves out.
const LINES: [(&str, Category, ExchangeId, &str, &str, &str); 2] = [
    (
        "linear",
        Category::Linear,
        ExchangeId::BinanceLinear,
        "BTCUSDT",
        "USDT",
        "BTCUSDT_250627",
    ),
    (
        "inverse",
        Category::Inverse,
        ExchangeId::BinanceInverse,
        "BTCUSD_PERP",
        "BTC",
        "BTCUSD_260626",
    ),
];

fn symbol(name: &str) -> Symbol {
    Symbol::new(name).expect("a symbol")
}

fn whole(number: u32) -> Decimal {
    Decimal::from(number)
}

/// The listing the demo gave `line`, as the cases recorded it.
fn listing(line: &str) -> Value {
    let cases: Value = serde_json::from_str(CASES).expect("the cases");
    let name = format!("{line}-demo-instruments");
    let case = cases["cases"]
        .as_array()
        .expect("the cases")
        .iter()
        .find(|case| case["name"] == name.as_str())
        .unwrap_or_else(|| panic!("no case {name}"));
    case["venue"][0]["answer"].clone()
}

/// Binance's demo played on this machine: both lines' listings as they were
/// recorded, and the account `SgsR`, one-way, flat and in single-asset mode.
async fn demo() -> StandIn {
    let balance = |asset: &str| json!([{ "accountAlias": "SgsR", "asset": asset, "balance": "10.00000000", "availableBalance": "9.50000000" }]);
    let flat = json!([{
        "symbol": "BTCUSD_PERP", "positionAmt": "0", "entryPrice": "0.0", "markPrice": "84500.00000000",
        "unRealizedProfit": "0.00000000", "liquidationPrice": "0", "leverage": "20", "marginType": "cross",
        "isolatedMargin": "0.00000000", "positionSide": "BOTH"
    }]);
    let answers: HashMap<&str, Value> = [
        (
            "/fapi/v1/time",
            json!({ "serverTime": 1_800_000_020_000_i64 }),
        ),
        (
            "/dapi/v1/time",
            json!({ "serverTime": 1_800_000_020_000_i64 }),
        ),
        ("/fapi/v1/exchangeInfo", listing("linear")),
        ("/dapi/v1/exchangeInfo", listing("inverse")),
        ("/fapi/v3/balance", balance("USDT")),
        ("/dapi/v1/balance", balance("BTC")),
        (
            "/fapi/v1/accountConfig",
            json!({ "dualSidePosition": false, "multiAssetsMargin": false }),
        ),
        (
            "/fapi/v1/symbolConfig",
            json!([{ "symbol": "BTCUSDT", "marginType": "ISOLATED", "leverage": 5 }]),
        ),
        ("/fapi/v3/positionRisk", json!([])),
        ("/dapi/v1/positionRisk", flat),
        ("/dapi/v1/account", json!({ "positions": [] })),
        (
            "/dapi/v1/positionSide/dual",
            json!({ "dualSidePosition": false }),
        ),
    ]
    .into_iter()
    .collect();
    let answers = Arc::new(answers);
    StandIn::answering(move |request| match answers.get(request.path.as_str()) {
        Some(answer) => (200, Vec::new(), answer.clone()),
        None => (
            404,
            Vec::new(),
            json!({ "code": -5000, "msg": "no such path" }),
        ),
    })
    .await
}

fn settings(leverage: u32) -> AssetSettings {
    AssetSettings {
        enabled: true,
        risk_percent: Some(RiskPercent::new(whole(1)).expect("a risk percentage")),
        stop: StopFallback::Off,
        leverage: Some(Leverage::new(whole(leverage)).expect("a leverage")),
    }
}

async fn a_policy_is_held_to_the_listing_its_own_line_reads_and_its_account_to_the_modes_it_may_arm_in<
    B: Backend,
>(
    backend: &B,
) {
    let stand_in = demo().await;
    let clock = Ticking::default();
    for (name, category, line, traded, settle, dated) in LINES {
        // The operator's process: a profile on the venue's word, and its
        // asset as the venue lists it.
        let store = backend.open();
        let service = PolicyService::new(&store, &clock);
        let gateway = gateway(&stand_in);
        let venue = gateway
            .connect(category, credentials(API_KEY))
            .expect("a connector");
        service
            .create_profile_on(id(name), venue.as_ref())
            .await
            .expect("a profile");
        let listed = gateway
            .instruments(category, Lane::Ordinary)
            .expect("the line's instruments");
        let added = service
            .add_asset(
                &id(name),
                None,
                &symbol(traded),
                settings(5),
                listed.as_ref(),
            )
            .await
            .expect("a contract the line lists");
        let asset = added.policy.asset(&symbol(traded)).expect("the asset");
        assert_eq!(asset.instrument().exchange, line);
        assert_eq!(asset.instrument().settle.as_str(), settle, "{name}");

        // What rule 1 leaves out is refused by its reason, and what the
        // listing cannot be read for is not listed at all.
        let outside = service
            .add_asset(
                &id(name),
                None,
                &symbol(dated),
                settings(5),
                listed.as_ref(),
            )
            .await
            .expect_err("a dated contract");
        assert!(
            matches!(&outside, PolicyError::Rejected(problems)
            if problems[0].kind == PolicyProblemKind::OutsideUniverse),
            "{outside}"
        );
        assert!(
            outside
                .to_string()
                .contains("dated futures are outside the v0.3 universe"),
            "{outside}"
        );
        if category == Category::Linear {
            let unread = service
                .add_asset(
                    &id(name),
                    None,
                    &symbol("ELSAUSDT"),
                    settings(5),
                    listed.as_ref(),
                )
                .await
                .expect_err("a contract with a tick of zero");
            assert!(matches!(unread, PolicyError::NotListed { .. }), "{unread}");
        }

        // The check before arming: capital first, then nothing.
        let check = service
            .check(&id(name), listed.as_ref())
            .await
            .expect("a check");
        assert_eq!(check.problems.len(), 1, "{:?}", check.problems);
        assert_eq!(check.problems[0].kind, PolicyProblemKind::NoCapital);
        let capital = Money::new(whole(1_000), Asset::new(settle).expect("an asset"));
        service
            .change(&id(name), None, &PolicyChange::SetCapital(capital))
            .expect("capital");
        let check = service
            .check(&id(name), listed.as_ref())
            .await
            .expect("a check");
        assert!(check.is_ready(), "{:?}", check.problems);

        // Another process: the kept profile opens its route, and the
        // account behind it is one that may arm.
        let store = backend.open();
        let service = PolicyService::new(&store, &clock);
        let kept: ProfilePolicy = service.policy(&id(name)).expect("the kept policy");
        let route = gateway
            .open(kept.identity(), credentials(API_KEY))
            .await
            .expect("a route");
        let account = route.account(Lane::Ordinary);
        let snapshot = account.account().await.expect("the account");
        assert_eq!(&snapshot.account, kept.identity().account_ref());
        assert_eq!(snapshot.arming_refusal(), None);
        let instrument = kept.asset(&symbol(traded)).expect("the asset").instrument();
        let held = account
            .instrument_settings(instrument)
            .await
            .expect("the settings");
        assert_eq!(held.position_mode, PositionMode::OneWay);
        assert_eq!(held.arming_refusal(), None);
        let position = account.position(instrument).await.expect("the position");
        assert!(position.is_flat(), "{name}");
        assert_eq!(
            position.liquidation,
            Liquidation::Unavailable(LiquidationGap::NoPosition)
        );
        assert_eq!(position.leverage, held.leverage);
    }
}

/// Set to `1` beside `QUANTFORGE_TEST_FUTURES_DEMO`, it tells the last test
/// below to change a setting of the demo account: a leverage, which it puts
/// back.
const DEMO_SETTINGS: &str = "QUANTFORGE_TEST_FUTURES_DEMO_SETTINGS";

/// The turn of a test that reads or changes the demo account: one changes
/// the leverage another compares across two reads, and one opens positions
/// that another would read (`orders`). A test takes
/// it before it looks for its keys, so that every run under cargo-nextest,
/// the ones that skip included, holds the group's filter to the test's name.
pub(crate) async fn turn() -> tokio::sync::MutexGuard<'static, ()> {
    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    crate::faults::takes_turns("futures-demo-account");
    TURN.lock().await
}

/// The route of an account's profile on `category` through `gateway`, made
/// from what the venue itself says of the credentials.
pub(crate) async fn route_through(
    gateway: &FuturesGateway,
    credentials: &quantforge::exchange::ApiCredentials,
    category: Category,
) -> FuturesRoute {
    let venue = gateway
        .connect(category, credentials.clone())
        .expect("a connector");
    let account = venue.account_ref().await.expect("the account");
    let profile = ProfileIdentity::new(
        id("demo"),
        account,
        category,
        quantforge::model::futures::OwnerTag::generate(),
    )
    .expect("a profile");
    let route = gateway.open(&profile, credentials.clone()).await;
    route.expect("a route")
}

/// The demo's gateway, and the route of an account's profile on `category`.
pub(crate) async fn demo_route(
    credentials: &quantforge::exchange::ApiCredentials,
    category: Category,
) -> (FuturesGateway, FuturesRoute) {
    let gateway =
        FuturesGateway::new(VenueName::Binance, Environment::Demo).expect("the demo's gateway");
    let route = route_through(&gateway, credentials, category).await;
    (gateway, route)
}

// Signed reads of Binance's futures demo, on a run told to, and no order and
// no change. It answers three items of docs/futures-venues.md for the
// account of the keys: what a liquidation price of 0 is on a flat position
// (8), that a demo account is read as a standard one with its real modes
// (12), and that a signed read by a symbol outside ASCII is accepted (21).
#[tokio::test]
async fn on_the_futures_demo_each_line_reads_its_instruments_its_account_and_its_positions() {
    let _turn = turn().await;
    let Some(credentials) = demo_credentials() else {
        return;
    };
    for (name, category, line, traded, settle, _) in LINES {
        let (gateway, route) = demo_route(&credentials, category).await;
        let market = gateway
            .instruments(category, Lane::Ordinary)
            .expect("the line's instruments");
        let listed = market.instruments().await.expect("the listing");
        let reference = listed
            .iter()
            .find(|instrument| instrument.id().symbol == symbol(traded))
            .unwrap_or_else(|| panic!("the demo lists no {traded}"));
        assert_eq!(reference.universe(), Ok(()), "{name}");
        assert_eq!(reference.id().settle.as_str(), settle);
        assert_eq!(
            reference.spec().inverse.is_some(),
            category == Category::Inverse
        );
        let instrument = reference.id();

        let prices = market.prices(instrument).await.expect("the prices");
        if let (Some(bid), Some(ask)) = (prices.bid, prices.ask) {
            assert!(bid <= ask, "{name}: a crossed book");
        }
        let index = market
            .usd_index(&Asset::new(settle).expect("an asset"))
            .await
            .expect("the index");
        assert!(!index.source.is_empty());

        let account = route.account(Lane::Ordinary);
        let snapshot = account.account().await.expect("the account");
        assert_eq!(&snapshot.account, route.profile().account_ref());
        assert_eq!(snapshot.kind, AccountKind::Standard);
        assert_eq!(
            snapshot.multi_asset_margin.is_some(),
            category == Category::Linear
        );
        let pooled = snapshot
            .pools
            .iter()
            .any(|pool| pool.scope == PoolScope::AccountUsd);
        assert_eq!(pooled, snapshot.multi_asset_margin == Some(true), "{name}");
        assert_eq!(
            snapshot.pools.len() == 1 && pooled,
            pooled,
            "{name}: one usd pool"
        );

        let held = account
            .instrument_settings(instrument)
            .await
            .expect("the settings");
        let refusal = held.arming_refusal().map(|refusal| refusal.refusal);
        let hedge = held.position_mode == PositionMode::Hedge;
        assert_eq!(refusal, hedge.then_some(Refusal::HedgeMode), "{name}");
        let brackets = account
            .leverage_brackets(instrument)
            .await
            .expect("the brackets");
        assert!(!brackets.is_empty(), "{name}: no bracket");
        for bracket in &brackets {
            assert_eq!(bracket.cap.asset(), &instrument.settle, "{name}");
        }
        let fees = account.fee_rates(instrument).await.expect("the fee rates");
        assert!(fees.taker >= Decimal::ZERO, "{name}");

        if hedge {
            let error = account.position(instrument).await.expect_err("hedge mode");
            assert_eq!(error.kind(), ExchangeErrorKind::InvalidResponse, "{error}");
            continue;
        }
        let position = account.position(instrument).await.expect("the position");
        assert_eq!(position.leverage, held.leverage, "{name}");
        assert_eq!(position.margin_mode, held.margin_mode, "{name}");
        if position.is_flat() {
            let none = Liquidation::Unavailable(LiquidationGap::NoPosition);
            assert_eq!(position.liquidation, none, "{name}");
        }
        for open in account.positions().await.expect("every position") {
            assert_eq!(open.instrument.exchange, line);
            assert!(
                !open.is_flat(),
                "{name}: a flat position among the open ones"
            );
        }
        if category == Category::Linear {
            let outside_ascii = listed
                .iter()
                .find(|instrument| !instrument.id().symbol.as_str().is_ascii())
                .expect("a symbol outside ascii on the demo");
            account
                .position(outside_ascii.id())
                .await
                .expect("a signed read by a symbol outside ascii");
        }
    }
}

/// Sets `asked` on `instrument` and reads it back, and says what went wrong
/// in place of failing: its caller has a leverage to put back first.
async fn set_and_read_back(
    route: &FuturesRoute,
    instrument: &InstrumentId,
    asked: Leverage,
) -> Result<(), String> {
    let set = route
        .leverage(Lane::Ordinary)
        .set_leverage(instrument, asked)
        .await
        .map_err(|err| format!("setting {asked} failed: {err}"))?;
    if set != asked {
        return Err(format!("asked to set {asked}, the adapter answered {set}"));
    }
    let held = route
        .account(Lane::Ordinary)
        .instrument_settings(instrument)
        .await
        .map_err(|err| format!("{asked} was set and could not be read back: {err}"))?;
    if held.leverage != asked {
        return Err(format!("{asked} was set and {} is held", held.leverage));
    }
    Ok(())
}

/// Whether the test owes the account a change back to `before`, once it has
/// asked it to hold `set` instead: only a leverage the account is read to
/// hold from this test is undone. One that somebody else has set since, or
/// that cannot be read, is left as it is, and said.
fn owed(held: Result<Leverage, String>, before: Leverage, set: Leverage) -> Result<bool, String> {
    match held {
        Ok(held) if held == before => Ok(false),
        Ok(held) if held == set => Ok(true),
        Ok(held) => Err(format!(
            "the account holds {held}, which this test neither found nor set: left as it is"
        )),
        Err(err) => Err(format!(
            "what the account holds could not be read, so nothing was written: {err}"
        )),
    }
}

/// Puts `before` back where the account still holds `set`, the leverage
/// this test asked for.
async fn put_back(
    route: &FuturesRoute,
    instrument: &InstrumentId,
    before: Leverage,
    set: Leverage,
) -> Result<(), String> {
    let held = route
        .account(Lane::Ordinary)
        .instrument_settings(instrument)
        .await;
    let held = held
        .map(|held| held.leverage)
        .map_err(|err| err.to_string());
    if owed(held, before, set)? {
        set_and_read_back(route, instrument, before).await?;
    }
    Ok(())
}

// The demo test below cleans up after itself, and after nobody else: an
// operator, or another run, may have set a leverage since it read its own.
#[test]
fn the_demo_tests_cleanup_puts_back_only_a_leverage_the_test_set_itself() {
    let [before, set, another] =
        [20, 2, 7].map(|times| Leverage::new(whole(times)).expect("a leverage"));
    assert_eq!(owed(Ok(before), before, set), Ok(false));
    assert_eq!(owed(Ok(set), before, set), Ok(true));
    let left = owed(Ok(another), before, set).expect_err("a leverage of somebody else's");
    assert!(
        left.contains("holds 7") && left.contains("left as it is"),
        "{left}"
    );
    let unread = owed(Err("no answer".to_string()), before, set).expect_err("no reading");
    assert!(
        unread.contains("nothing was written: no answer"),
        "{unread}"
    );
}

// The one change this adapter makes, on a run told to twice: a leverage set
// on each line's reference contract, read back, and put back where the
// account still holds what the test set, with what failed of each said
// apart. It needs the contract flat with no order open, as the adapter
// does. A run that is cut short leaves the leverage it set: the line it
// writes first, which `cargo test` shows as it is written, says what to put
// back by hand.
#[tokio::test]
async fn on_the_futures_demo_a_leverage_is_set_read_back_and_put_back() {
    let _turn = turn().await;
    let Some(credentials) = demo_credentials() else {
        return;
    };
    if !std::env::var(DEMO_SETTINGS).is_ok_and(|told| told == "1") {
        eprintln!("skipping: {DEMO_SETTINGS} is unset");
        return;
    }
    for (name, category, _, traded, ..) in LINES {
        let (gateway, route) = demo_route(&credentials, category).await;
        let market = gateway
            .instruments(category, Lane::Ordinary)
            .expect("the line's instruments");
        let listed = market.instruments().await.expect("the listing");
        let instrument = listed
            .iter()
            .find(|instrument| instrument.id().symbol == symbol(traded))
            .unwrap_or_else(|| panic!("the demo lists no {traded}"))
            .id();
        let account = route.account(Lane::Ordinary);
        let before = account
            .instrument_settings(instrument)
            .await
            .expect("the settings")
            .leverage;
        let two = Leverage::new(whole(2)).expect("a leverage");
        let three = Leverage::new(whole(3)).expect("a leverage");
        let other = if before == two { three } else { two };
        writeln!(
            std::io::stderr(),
            "the futures demo holds a leverage of {before} for {traded}: setting {other}, then \
             putting {before} back"
        )
        .expect("the line written");
        let changed = set_and_read_back(&route, instrument, other).await;
        let restored = put_back(&route, instrument, before, other).await;
        assert!(
            changed.is_ok() && restored.is_ok(),
            "{name}: {traded} was at a leverage of {before}; the change to {other}: {changed:?}; \
             putting {before} back: {restored:?}"
        );
    }
}

on_each_backend!(
    a_policy_is_held_to_the_listing_its_own_line_reads_and_its_account_to_the_modes_it_may_arm_in,
);
