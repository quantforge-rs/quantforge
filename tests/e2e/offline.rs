//! Offline tier: every command talks HTTP to the local scriptable mock
//! Binance server ([`crate::mock_binance`]) with canned testnet-shaped
//! payloads — zero real network, fake credentials, deterministic outcomes.
//! Always runs. The tests that read or write the store are scenarios, listed
//! at the end, and run on each backend.

use crate::harness::{
    CliOutput, FAKE_API_KEY, FAKE_API_SECRET, TestBed, cli_cmd, isolated_cmd, mock_cmd,
    offline_cmd, offline_cmd_with_log, on_each_backend,
};
use crate::mock_binance::{
    CannedResponse, MockBinance, RecordedRequest, Scenario, account_response,
    exchange_info_btcusdt, kline_row, my_trade_row, order_ack_response, order_cancel_answer,
    order_full_response, order_query_response,
};
use crate::stand_in;
use assert_cmd::Command;
use predicates::prelude::*;
use quantforge::{
    BotRunState, ExchangeId, ExecutionMode, Interval, KeyFingerprint, MarketId, OrderIdentity,
    OrderRejection, OrderStatus, OrderTransition, PositionState, RunIdentity, RunJournalStore,
    RunStatus, RunStrategy, Symbol, TransitionSource, VenueAccountId, VenueOrderId,
};
use rust_decimal::Decimal;
use std::str::FromStr;

// The engine reads the wall clock internally (bootstrap window, poll range,
// closed-bar filter), so kline fixtures anchor to the current minute, far
// enough in the past that every bar is closed for any test runtime. All
// offsets are exact step multiples; only the anchor itself is wall-clock.
pub(crate) fn anchor_ms() -> i64 {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64;
    now_ms / 60_000 * 60_000 - 10 * 60_000
}

/// Answers the next klines request with a server error each time it is
/// sent: a read goes three times before its failure is the caller's.
fn klines_fail_each_time(scenario: &mut Scenario) {
    for _ in 0..3 {
        scenario.enqueue(
            "GET",
            "/api/v3/klines",
            CannedResponse::api_error(
                503,
                -1001,
                "Internal error; unable to process your request.",
            ),
        );
    }
}

/// The order the offline harness sends as `client_order_id` on BTCUSDT, as
/// the order journal holds it: in no environment, since the bed's store is
/// bound to none, under the fake key's account.
pub(crate) fn journaled(client_order_id: &str) -> OrderIdentity {
    OrderIdentity {
        exchange: ExchangeId::BinanceSpot,
        environment: None,
        account: Some(VenueAccountId::KeyFingerprint(KeyFingerprint::of(
            FAKE_API_KEY,
        ))),
        symbol: Symbol::new("BTCUSDT").expect("symbol"),
        client_order_id: client_order_id.to_string(),
    }
}

/// Each row's move and what reported it.
pub(crate) fn moves(
    rows: &[OrderTransition],
) -> Vec<(Option<OrderStatus>, OrderStatus, TransitionSource)> {
    rows.iter()
        .map(|row| (row.from, row.to, row.source))
        .collect()
}

/// The client ID of the order the mock was sent: the one `POST` of an order.
fn posted_client_id(mock: &MockBinance) -> String {
    let posted: Vec<RecordedRequest> = mock
        .requests()
        .into_iter()
        .filter(|request| request.method == "POST" && request.path == "/api/v3/order")
        .collect();
    let [posted] = posted.as_slice() else {
        panic!("one order sent: {posted:?}");
    };
    posted
        .param("newClientOrderId")
        .expect("a client order id")
        .to_string()
}

/// A live run of a strategy that buys on the third bar it is handed, the
/// first after the two of its warm-up, and sells on the fourth.
fn trade_run_live(mock: &MockBinance, bed: &TestBed, run_id: &str, log_level: &str) -> Command {
    let mut cmd = offline_cmd_with_log(bed, mock, log_level);
    cmd.args([
        "trade",
        "run",
        "--symbol",
        "BTCUSDT",
        "--interval",
        "1m",
        "--mode",
        "live",
        "--yes",
        "--bootstrap-bars",
        "5",
        "--poll-secs",
        "1",
        "--max-loops",
        "2",
        "--quote-order-qty",
        "100",
        "--run-id",
        run_id,
    ])
    .args(stand_in::strategy(&[3], &[4]));
    cmd
}

// The acceptance scenario: a live-mode run, entry to exit, fully offline.
// Loop 1 delivers the bar the strategy buys on (market BUY); loop 2 the one
// it sells on (account lookup + market SELL); the run then stops via
// --max-loops with a closed trade journaled.
fn live_trade_run_completes_an_entry_exit_round_trip_fully_offline(bed: &TestBed) {
    let anchor = anchor_ms();
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    // Bootstrap sync makes exactly ONE fetch: the mock ignores requested
    // ranges, so serving bars anchored below the bootstrap window leaves
    // the sync cursor non-advancing and the loop stops after this page: the
    // two bars of the warm-up.
    scenario.klines_page(vec![
        kline_row(anchor, "100.00000000"),
        kline_row(anchor + 60_000, "100.00000000"),
    ]);
    // Poll loop 1: the bar the strategy buys on advances the cursor, so a
    // second fetch follows; the empty page ends it.
    scenario.klines_page(vec![kline_row(anchor + 120_000, "110.00000000")]);
    scenario.klines_page(vec![]);
    // Poll loop 2: the bar it sells on; the drained queue then serves [] by
    // default, ending the final sync.
    scenario.klines_page(vec![kline_row(anchor + 180_000, "90.00000000")]);
    // Entry fill: 0.01 BTC for 100 USDT at 10_000, 0.00001 BTC commission
    // -> net position 0.00999.
    scenario.order_response(order_full_response(
        "BUY",
        1_001,
        "0.01000000",
        "100.00000000",
        "10000.00000000",
        "0.00001000",
    ));
    // Exit path: the venue reports the free base balance, then fills the
    // sell of the full net position at 9_000.
    scenario.account(account_response("BTC", "0.00999000"));
    scenario.order_response(order_full_response(
        "SELL",
        1_002,
        "0.00999000",
        "89.91000000",
        "9000.00000000",
        "0.08991000",
    ));
    let mock = MockBinance::start(scenario);

    trade_run_live(&mock, bed, "e2e-live-1", "error")
        .assert()
        .success()
        .stdout(predicate::str::contains("run_id: e2e-live-1\n"))
        .stdout(predicate::str::contains("processed_bars: 2\n"))
        .stdout(predicate::str::contains("submitted_orders: 2\n"))
        .stdout(predicate::str::contains("closed_trades: 1\n"));

    // The journal agrees: run stopped flat with one closed trade at the
    // venue-reported prices.
    let store = bed.store();
    let state = store
        .load_run_state("e2e-live-1")
        .expect("load run")
        .expect("run state");
    assert_eq!(state.status, RunStatus::Stopped);
    assert_eq!(state.position.qty, Decimal::ZERO);

    let trades = store.list_closed_trades("e2e-live-1", 10).expect("trades");
    assert_eq!(trades.len(), 1);
    assert_eq!(trades[0].entry_price, Decimal::from(10_000));
    assert_eq!(trades[0].exit_price, Decimal::from(9_000));
    assert_eq!(
        trades[0].qty,
        Decimal::from_str("0.00999").expect("decimal")
    );
    assert_eq!(
        trades[0].gross_quote_pnl,
        Decimal::from_str("-9.99").expect("decimal")
    );
    assert_eq!(trades[0].entry_order_id, Some(venue_id(1_001)));
    assert_eq!(trades[0].exit_order_id, Some(venue_id(1_002)));

    let events = store.list_order_events("e2e-live-1", 10).expect("events");
    assert_eq!(events.len(), 2);

    // The wire agrees: public endpoints unsigned, signed endpoints carry
    // the API key and signature, entry sizes by quote, exit by quantity.
    let requests = mock.requests();
    let exchange_info = &requests[0];
    assert_eq!(exchange_info.path, "/api/v3/exchangeInfo");
    assert!(exchange_info.has_param("symbol", "BTCUSDT"));
    assert_eq!(exchange_info.api_key, None);

    let klines: Vec<_> = requests
        .iter()
        .filter(|request| request.path == "/api/v3/klines")
        .collect();
    assert!(klines.len() >= 5, "got {}", klines.len());
    assert!(klines.iter().all(|request| {
        request.has_param("symbol", "BTCUSDT")
            && request.has_param("interval", "1m")
            && request.api_key.is_none()
    }));

    let orders: Vec<_> = requests
        .iter()
        .filter(|request| request.method == "POST" && request.path == "/api/v3/order")
        .collect();
    assert_eq!(orders.len(), 2);
    let entry = orders[0];
    assert!(entry.has_param("side", "BUY"));
    assert!(entry.has_param("type", "MARKET"));
    assert!(entry.has_param("newOrderRespType", "FULL"));
    assert!(entry.has_param("quoteOrderQty", "100"));
    assert!(!entry.has_param_named("quantity"));
    assert!(entry.has_param_named("signature"));
    assert!(entry.has_param_named("timestamp"));
    assert_eq!(entry.api_key.as_deref(), Some(FAKE_API_KEY));
    let exit = orders[1];
    assert!(exit.has_param("side", "SELL"));
    assert!(
        exit.has_param("quantity", "0.00999000"),
        "exit query: {}",
        exit.query
    );
    assert!(!exit.has_param_named("quoteOrderQty"));
    assert_eq!(exit.api_key.as_deref(), Some(FAKE_API_KEY));

    let account: Vec<_> = requests
        .iter()
        .filter(|request| request.path == "/api/v3/account")
        .collect();
    assert_eq!(account.len(), 1);
    assert!(account[0].has_param("omitZeroBalances", "true"));
    assert_eq!(account[0].api_key.as_deref(), Some(FAKE_API_KEY));
}

fn live_entry_rejected_with_a_binance_error_body_fails_the_run(bed: &TestBed) {
    let anchor = anchor_ms();
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.klines_page(vec![
        kline_row(anchor, "100.00000000"),
        kline_row(anchor + 60_000, "100.00000000"),
    ]);
    scenario.klines_page(vec![]);
    scenario.klines_page(vec![kline_row(anchor + 120_000, "110.00000000")]);
    scenario.klines_page(vec![]);
    scenario.enqueue(
        "POST",
        "/api/v3/order",
        CannedResponse::api_error(
            400,
            -2010,
            "Account has insufficient balance for requested action.",
        ),
    );
    let mock = MockBinance::start(scenario);

    trade_run_live(&mock, bed, "e2e-reject-1", "error")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            ", which placed nothing: insufficient_balance (code -2010): Account has insufficient \
             balance for requested action.",
        ));

    // The failed entry is journaled as a failed run with no position.
    let store = bed.store();
    let state = store
        .load_run_state("e2e-reject-1")
        .expect("load run")
        .expect("run state");
    assert_eq!(state.status, RunStatus::Failed);
    assert_eq!(state.position.qty, Decimal::ZERO);

    // And the order as refused, in Binance's words.
    let rows = store
        .list_order_transitions(&journaled(&posted_client_id(&mock)))
        .expect("the order journal");
    assert_eq!(
        moves(&rows),
        vec![
            (None, OrderStatus::PendingNew, TransitionSource::Request),
            (
                Some(OrderStatus::PendingNew),
                OrderStatus::Rejected,
                TransitionSource::Answer
            ),
        ]
    );
    assert_eq!(
        rows[1].rejection,
        Some(OrderRejection {
            kind: "insufficient_balance".to_string(),
            code: Some(-2010),
            reason: "Account has insufficient balance for requested action.".to_string(),
        })
    );
    assert_eq!(rows[1].subject.run_id.as_deref(), Some("e2e-reject-1"));
}

// A live run that fails once it holds a position sends nothing more, an
// exit least of all: the position stays as the venue filled it, the run is
// recorded as failed with it, and a warning names the run, the quantity and
// what sells it. Loop 1 buys; loop 2 finds its exchange failing.
fn a_live_run_that_fails_with_a_position_open_holds_it_and_says_so(bed: &TestBed) {
    let anchor = anchor_ms();
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.klines_page(vec![
        kline_row(anchor, "100.00000000"),
        kline_row(anchor + 60_000, "100.00000000"),
    ]);
    scenario.klines_page(vec![kline_row(anchor + 120_000, "110.00000000")]);
    scenario.klines_page(vec![]);
    scenario.order_response(order_full_response(
        "BUY",
        1_001,
        "0.01000000",
        "100.00000000",
        "10000.00000000",
        "0.00001000",
    ));
    klines_fail_each_time(&mut scenario);
    let mock = MockBinance::start(scenario);

    // Without colour, so that a field reads `name=value`.
    let output = trade_run_live(&mock, bed, "e2e-held-1", "warn")
        .env("NO_COLOR", "1")
        .output()
        .expect("a run");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("unable to process your request"),
        "{stderr}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let warned: Vec<&str> = stdout
        .lines()
        .filter(|line| line.contains("the run failed with a position open"))
        .collect();
    assert_eq!(warned.len(), 1, "{stdout}");
    for said in [
        "WARN",
        "the run failed with a position open, and sends no further order: the position stays \
         as it is until `trade close --symbol BTCUSDT --run-id e2e-held-1` sells it or the run \
         is resumed",
        "run_id=e2e-held-1",
        "symbol=BTCUSDT",
        "position_qty=0.00999000",
    ] {
        assert!(warned[0].contains(said), "{said}: {}", warned[0]);
    }
    // No summary: the run did not run to its end.
    assert!(!stdout.contains("run_id: "), "{stdout}");

    // One order went out, the entry, and none after the failure.
    let orders: Vec<_> = mock
        .requests()
        .into_iter()
        .filter(|request| request.method == "POST" && request.path == "/api/v3/order")
        .collect();
    assert_eq!(orders.len(), 1);
    assert!(orders[0].has_param("side", "BUY"));
    let store = bed.store();
    let state = store
        .load_run_state("e2e-held-1")
        .expect("load run")
        .expect("run state");
    assert_eq!(state.status, RunStatus::Failed);
    assert_eq!(
        state.position.qty,
        Decimal::from_str("0.00999").expect("decimal")
    );
    assert_eq!(state.position.entry_order_id, Some(venue_id(1_001)));
    assert_eq!(
        store
            .list_order_events("e2e-held-1", 10)
            .expect("events")
            .len(),
        1
    );
}

// The same where it is the strategy that fails, on the bar after the one it
// bought on: the engine asks it for nothing more and sends nothing more,
// the position stays, and the command ends with the strategy's own words.
fn a_live_run_whose_strategy_fails_with_a_position_open_holds_it_and_says_so(bed: &TestBed) {
    let anchor = anchor_ms();
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.klines_page(vec![
        kline_row(anchor, "100.00000000"),
        kline_row(anchor + 60_000, "100.00000000"),
    ]);
    scenario.klines_page(vec![kline_row(anchor + 120_000, "110.00000000")]);
    scenario.klines_page(vec![]);
    scenario.klines_page(vec![kline_row(anchor + 180_000, "90.00000000")]);
    scenario.order_response(order_full_response(
        "BUY",
        1_001,
        "0.01000000",
        "100.00000000",
        "10000.00000000",
        "0.00001000",
    ));
    let mock = MockBinance::start(scenario);

    let output = offline_cmd_with_log(bed, &mock, "warn")
        .env("NO_COLOR", "1")
        .args(["trade", "run", "--symbol", "BTCUSDT", "--mode", "live"])
        .args(["--yes", "--bootstrap-bars", "5", "--poll-secs", "1"])
        .args(["--max-loops", "2", "--run-id", "e2e-raised-1"])
        .args(stand_in::with_params("long=[3], fails_on=4"))
        .output()
        .expect("a run");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("failed on bar 4"), "{stderr}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let warned: Vec<&str> = stdout
        .lines()
        .filter(|line| line.contains("the run failed with a position open"))
        .collect();
    assert_eq!(warned.len(), 1, "{stdout}");
    for said in [
        "until `trade close --symbol BTCUSDT --run-id e2e-raised-1` sells it or the run is \
         resumed",
        "run_id=e2e-raised-1",
        "position_qty=0.00999000",
    ] {
        assert!(warned[0].contains(said), "{said}: {}", warned[0]);
    }
    let orders = mock
        .requests()
        .into_iter()
        .filter(|request| request.method == "POST" && request.path == "/api/v3/order")
        .count();
    assert_eq!(orders, 1, "the entry, and nothing after the failure");
    let state = bed
        .store()
        .load_run_state("e2e-raised-1")
        .expect("load run")
        .expect("run state");
    assert_eq!(state.status, RunStatus::Failed);
    assert!(state.position.is_open(), "the position stays recorded");
    assert!(
        state
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("failed on bar 4")),
        "{:?}",
        state.last_error
    );
}

// A dry run that fails the same way holds a position no exchange knows of:
// it is recorded with the failed run, and no warning sends the operator to
// sell what is not there.
fn a_dry_run_that_fails_with_a_position_open_warns_of_nothing_to_sell(bed: &TestBed) {
    let anchor = anchor_ms();
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.klines_page(vec![
        kline_row(anchor, "100.00000000"),
        kline_row(anchor + 60_000, "100.00000000"),
    ]);
    scenario.klines_page(vec![kline_row(anchor + 120_000, "110.00000000")]);
    scenario.klines_page(vec![]);
    klines_fail_each_time(&mut scenario);
    let mock = MockBinance::start(scenario);

    let mut cmd = offline_cmd_with_log(bed, &mock, "warn");
    cmd.env("NO_COLOR", "1")
        .args([
            "trade",
            "run",
            "--symbol",
            "BTCUSDT",
            "--bootstrap-bars",
            "5",
            "--poll-secs",
            "1",
            "--max-loops",
            "2",
            "--run-id",
            "e2e-dry-held-1",
        ])
        .args(stand_in::strategy(&[3], &[4]));
    let output = cmd.output().expect("a run");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("position open"), "{stdout}");
    let state = bed
        .store()
        .load_run_state("e2e-dry-held-1")
        .expect("load run")
        .expect("run state");
    assert_eq!(
        (state.status, state.execution_mode),
        (RunStatus::Failed, ExecutionMode::DryRun)
    );
    assert!(state.position.is_open(), "the dry run had entered");
}

// The same failure with nothing held is a failed run and no warning: there
// is nothing to sell.
fn a_live_run_that_fails_flat_warns_of_no_position(bed: &TestBed) {
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    klines_fail_each_time(&mut scenario);
    let mock = MockBinance::start(scenario);

    let output = trade_run_live(&mock, bed, "e2e-flat-1", "warn")
        .output()
        .expect("a run");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("position open"), "{stdout}");
}

fn rate_limited_klines_surface_the_http_status_as_an_api_error(bed: &TestBed) {
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    // A bare 429 without a Binance error body: the client reports the HTTP
    // status itself as the error code.
    scenario.enqueue(
        "GET",
        "/api/v3/klines",
        CannedResponse::body(429, "slow down"),
    );
    let mock = MockBinance::start(scenario);

    trade_run_live(&mock, bed, "e2e-limited-1", "error")
        .assert()
        .failure()
        .stderr(predicate::str::contains("code=Some(429)"))
        .stderr(predicate::str::contains("slow down"));
}

#[test]
fn teapot_from_an_ip_ban_surfaces_the_binance_error_body() {
    let mut scenario = Scenario::new();
    // Binance's 418 carries a {code, msg} body; it must surface verbatim.
    scenario.enqueue(
        "GET",
        "/api/v3/exchangeInfo",
        CannedResponse::api_error(418, -1003, "Way too much request weight used; IP banned."),
    );
    let mock = MockBinance::start(scenario);

    let bed = TestBed::new();

    trade_run_live(&mock, &bed, "e2e-teapot-1", "error")
        .assert()
        .failure()
        .stderr(predicate::str::contains("code=Some(-1003)"))
        .stderr(predicate::str::contains("IP banned"));
    // The run had begun: it is recorded as it ended, never left as starting.
    let state = bed
        .store()
        .load_run_state("e2e-teapot-1")
        .expect("load run")
        .expect("run state");
    assert_eq!(state.status, RunStatus::Failed);
    assert!(
        state
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("IP banned")),
        "{:?}",
        state.last_error
    );
}

// A run that is taken up again and fails at its first request, the market's
// rules, has failed as any run fails: it is recorded as failed, and a live
// run that holds a position says so, with the command that sells it.
fn a_resumed_live_run_that_fails_at_its_first_request_warns_of_what_it_holds(bed: &TestBed) {
    let anchor = anchor_ms();
    let mut scenario = Scenario::new();
    // The run that is resumed: it buys in its first loop, and stops holding
    // what it bought.
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.klines_page(vec![
        kline_row(anchor, "100.00000000"),
        kline_row(anchor + 60_000, "100.00000000"),
    ]);
    scenario.klines_page(vec![kline_row(anchor + 120_000, "110.00000000")]);
    scenario.order_response(order_full_response(
        "BUY",
        1_001,
        "0.01000000",
        "100.00000000",
        "10000.00000000",
        "0.00001000",
    ));
    // The same run again, refused its first request.
    scenario.enqueue(
        "GET",
        "/api/v3/exchangeInfo",
        CannedResponse::api_error(418, -1003, "Way too much request weight used; IP banned."),
    );
    let mock = MockBinance::start(scenario);
    trade_run_live(&mock, bed, "e2e-resumed-1", "error")
        .assert()
        .success();
    let held = bed
        .store()
        .load_run_state("e2e-resumed-1")
        .expect("load run")
        .expect("run state");
    assert_eq!(held.status, RunStatus::Stopped);
    assert!(held.position.is_open(), "the first run bought");
    let asked = mock.requests().len();

    let output = trade_run_live(&mock, bed, "e2e-resumed-1", "warn")
        .env("NO_COLOR", "1")
        .output()
        .expect("a run");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let warned: Vec<&str> = stdout
        .lines()
        .filter(|line| line.contains("the run failed with a position open"))
        .collect();
    assert_eq!(warned.len(), 1, "{stdout}");
    for said in [
        "until `trade close --symbol BTCUSDT --run-id e2e-resumed-1` sells it or the run is \
         resumed",
        "run_id=e2e-resumed-1",
        "position_qty=0.00999000",
    ] {
        assert!(warned[0].contains(said), "{said}: {}", warned[0]);
    }
    // Nothing was sent, and the run holds what it held, recorded as failed.
    let requests = mock.requests();
    assert_eq!(requests.len(), asked + 1, "one request, and no other");
    assert_eq!(requests[asked].path, "/api/v3/exchangeInfo");
    let state = bed
        .store()
        .load_run_state("e2e-resumed-1")
        .expect("load run")
        .expect("run state");
    assert_eq!(state.status, RunStatus::Failed);
    assert_eq!(state.position, held.position);
    assert!(
        state
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("IP banned")),
        "{:?}",
        state.last_error
    );
}

fn ack_only_order_response_aborts_the_entry_loudly(bed: &TestBed) {
    let anchor = anchor_ms();
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.klines_page(vec![
        kline_row(anchor, "100.00000000"),
        kline_row(anchor + 60_000, "100.00000000"),
    ]);
    scenario.klines_page(vec![]);
    scenario.klines_page(vec![kline_row(anchor + 120_000, "110.00000000")]);
    scenario.klines_page(vec![]);
    // An ACK response has no executedQty: the engine must refuse to update
    // position state rather than assume a fill.
    scenario.order_response(order_ack_response("BUY", 2_001));
    let mock = MockBinance::start(scenario);

    trade_run_live(&mock, bed, "e2e-ack-1", "error")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "did not report an executed quantity",
        ));
}

fn malformed_filters_degrade_loudly_and_the_run_still_completes(bed: &TestBed) {
    let mut scenario = Scenario::new();
    // Filters the client must skip: one with no filterType, one with
    // numeric values where strings are required. With no usable rules the
    // engine warns about missing step size and min-notional but proceeds.
    scenario.exchange_info(serde_json::json!({
        "symbols": [{
            "symbol": "BTCUSDT",
            "baseAsset": "BTC",
            "quoteAsset": "USDT",
            "filters": [
                { "minQty": "9.9" },
                { "filterType": "LOT_SIZE", "minQty": 1, "maxQty": 9000, "stepSize": 1 }
            ]
        }]
    }));
    let mock = MockBinance::start(scenario);

    let mut cmd = trade_run_live(&mock, bed, "e2e-malformed-1", "warn");
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("no lot-size step"))
        .stdout(predicate::str::contains("no min-notional rule"))
        .stdout(predicate::str::contains("submitted_orders: 0\n"));
}

// An entry size below the market's minimum notional is refused right after
// the run reads the rules, its first request: before any bar, account or
// order request, in words that name the rule and the smallest entry size the
// market takes. The run exists by then, and is recorded as failed.
fn an_entry_size_below_the_minimum_notional_is_refused_after_the_rules_alone(bed: &TestBed) {
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    let mock = MockBinance::start(scenario);

    let mut cmd = offline_cmd(bed, &mock);
    cmd.args([
        "trade",
        "run",
        "--symbol",
        "BTCUSDT",
        "--interval",
        "1m",
        "--mode",
        "live",
        "--yes",
        "--quote-order-qty",
        "4.5",
        "--run-id",
        "e2e-small-1",
    ])
    .args(stand_in::strategy(&[3], &[4]));
    cmd.assert().failure().stderr(predicate::str::contains(
        "invalid configuration: quote_order_qty 4.5 is below BTCUSDT's minimum notional of 5 \
         (min_notional); the nearest valid quote_order_qty is 5",
    ));

    let paths: Vec<String> = mock
        .requests()
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert_eq!(paths, ["/api/v3/exchangeInfo"]);
    let state = bed
        .store()
        .load_run_state("e2e-small-1")
        .expect("load run")
        .expect("run state");
    assert_eq!(
        (state.status, state.position),
        (RunStatus::Failed, PositionState::flat())
    );
}

/// One BTC balance, no open orders, two trades: everything `monitor status`
/// reads.
fn monitor_status_scenario() -> Scenario {
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.account(account_response("BTC", "0.05000000"));
    scenario.open_orders(serde_json::json!([]));
    scenario.my_trades(serde_json::json!([
        my_trade_row(9_001, 1_001, true),
        my_trade_row(9_002, 1_002, false)
    ]));
    scenario
}

/// Every signed `monitor status` request carried `key` in `X-MBX-APIKEY`
/// and was signed with `secret`; `case` labels the failure. The messages
/// never print either credential, so a failing run cannot leak one.
fn assert_signed_by(case: &str, requests: &[RecordedRequest], key: &str, secret: &str) {
    for path in ["/api/v3/account", "/api/v3/openOrders", "/api/v3/myTrades"] {
        let request = requests
            .iter()
            .find(|request| request.path == path)
            .unwrap_or_else(|| panic!("{case}: missing request to {path}"));
        assert!(
            request.api_key.as_deref() == Some(key),
            "{case}: {path} carried a different api key"
        );
        assert!(
            request.signed_with(secret),
            "{case}: {path} was signed with a different secret"
        );
    }
}

fn monitor_status_reads_account_orders_and_trades_offline(bed: &TestBed) {
    let mock = MockBinance::start(monitor_status_scenario());

    let mut cmd = offline_cmd(bed, &mock);
    cmd.args(["monitor", "status", "--symbol", "BTCUSDT"]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("BTC free=0.05000000"))
        .stdout(predicate::str::contains("open_orders: 0"));

    // offline_cmd supplies credentials through env vars only.
    assert_signed_by(
        "env-only credentials",
        &mock.requests(),
        FAKE_API_KEY,
        FAKE_API_SECRET,
    );
}

#[test]
fn monitor_cancel_order_sends_a_delete_when_confirmed() {
    let mut scenario = Scenario::new();
    scenario.order_cancel_response(order_cancel_answer(
        42,
        "mock-42",
        "0.00000000",
        "0.00000000",
    ));
    let mock = MockBinance::start(scenario);

    let bed = TestBed::new();

    let mut cmd = offline_cmd(&bed, &mock);
    cmd.args([
        "monitor",
        "cancel-order",
        "--symbol",
        "BTCUSDT",
        "--order-id",
        "42",
        "--yes",
    ]);
    cmd.assert().success();

    let requests = mock.requests();
    let cancel = requests
        .iter()
        .find(|request| request.method == "DELETE" && request.path == "/api/v3/order")
        .expect("delete request");
    assert!(cancel.has_param("symbol", "BTCUSDT"));
    assert!(cancel.has_param("orderId", "42"));
    assert_eq!(cancel.api_key.as_deref(), Some(FAKE_API_KEY));
}

/// A cancel whose first send Binance refuses for its timestamp, which
/// proves it unprocessed, and whose second send would be taken.
fn cancel_refused_once_for_its_timestamp() -> MockBinance {
    let mut scenario = Scenario::new();
    scenario.enqueue(
        "DELETE",
        "/api/v3/order",
        CannedResponse::api_error(
            400,
            -1021,
            "Timestamp for this request is outside of the recvWindow.",
        ),
    );
    scenario.order_cancel_response(order_cancel_answer(
        42,
        "mock-42",
        "0.00000000",
        "0.00000000",
    ));
    MockBinance::start(scenario)
}

fn sent(mock: &MockBinance) -> Vec<String> {
    mock.requests()
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect()
}

// Binance lets a client order ID name a later order once the first closes,
// so a cancel that names its order by that ID alone goes once: sent again,
// it could cancel that later order.
#[test]
fn a_cancel_by_client_order_id_alone_is_sent_once_though_binance_proves_it_unprocessed() {
    let mock = cancel_refused_once_for_its_timestamp();
    let bed = TestBed::new();

    let mut cmd = offline_cmd(&bed, &mock);
    cmd.args([
        "monitor",
        "cancel-order",
        "--symbol",
        "BTCUSDT",
        "--client-order-id",
        "my-order",
        "--yes",
    ]);
    cmd.assert()
        .failure()
        .stderr(predicate::str::contains("-1021"));

    assert_eq!(sent(&mock), ["GET /api/v3/time", "DELETE /api/v3/order"]);
    let cancel = &mock.requests()[1];
    assert!(cancel.has_param("origClientOrderId", "my-order"));
    assert!(!cancel.has_param_named("orderId"));
}

// The venue's order ID names one order for good, so a cancel that names it
// is sent again once Binance's clock is read again.
#[test]
fn a_cancel_by_venue_order_id_is_sent_again_once_binances_clock_is_read_again() {
    let mock = cancel_refused_once_for_its_timestamp();
    let bed = TestBed::new();

    let mut cmd = offline_cmd(&bed, &mock);
    cmd.args([
        "monitor",
        "cancel-order",
        "--symbol",
        "BTCUSDT",
        "--order-id",
        "42",
        "--yes",
    ]);
    cmd.assert().success();

    assert_eq!(
        sent(&mock),
        [
            "GET /api/v3/time",
            "DELETE /api/v3/order",
            "GET /api/v3/time",
            "DELETE /api/v3/order",
        ]
    );
}

// The mock's under-scripting rail: an endpoint with no queued response
// (other than klines) must answer with the loud unscripted marker so a
// missing script line fails the test immediately instead of passing on a
// silently-invented payload.
#[test]
fn unscripted_endpoints_fail_loudly_instead_of_inventing_payloads() {
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    // account/openOrders/myTrades deliberately left unscripted.
    let mock = MockBinance::start(scenario);

    let bed = TestBed::new();

    let mut cmd = offline_cmd(&bed, &mock);
    cmd.args(["monitor", "status", "--symbol", "BTCUSDT"]);
    cmd.assert().failure().stderr(predicate::str::contains(
        "unscripted mock endpoint: GET /api/v3/account",
    ));
}

// Drives the library client directly (no CLI consumer calls GET
// /api/v3/order today): a query-shaped response without fills must parse
// with `fills: None` — missing fill data, not an empty fill list.
#[tokio::test]
async fn order_query_without_fills_parses_as_missing_fill_data() {
    let mut scenario = Scenario::new();
    scenario.order_query_response(order_query_response("SELL", 77, "0.01000000"));
    let mock = MockBinance::start(scenario);

    let client = quantforge::exchange::binance::BinanceSpotClient::new(
        url::Url::parse(&mock.base_url()).expect("mock url"),
    )
    .with_credentials(quantforge::ApiCredentials {
        api_key: FAKE_API_KEY.to_string(),
        secret: FAKE_API_SECRET.to_string(),
    });

    let order = quantforge::TradingConnector::query_order(
        &client,
        &quantforge::OrderQueryRequest {
            symbol: quantforge::Symbol::new("BTCUSDT").expect("symbol"),
            order_id: Some(venue_id(77)),
            client_order_id: None,
        },
    )
    .await
    .expect("query order");

    assert_eq!(order.order_id, Some(venue_id(77)));
    assert_eq!(order.fills, None);
    assert_eq!(
        order.executed_qty,
        Some(Decimal::from_str("0.01").expect("decimal"))
    );
    assert!(order.average_price().is_some());
}

// Commands read the exchange clock only before their first signed request,
// so this drives a reading from the library, the way bindings will: through
// the registry, never the adapter. Signed connectors share the client, so
// the credentials must still stay off this public endpoint.
#[tokio::test]
async fn server_time_reads_the_exchange_clock_through_the_registry() {
    let mut scenario = Scenario::new();
    scenario.server_time(1_499_827_319_559);
    let mock = MockBinance::start(scenario);

    let connectors = quantforge::exchange::connect(
        quantforge::ExchangeId::BinanceSpot,
        quantforge::ConnectorConfig {
            base_url: url::Url::parse(&mock.base_url()).expect("mock url"),
            credentials: Some(quantforge::ApiCredentials {
                api_key: FAKE_API_KEY.to_string(),
                secret: FAKE_API_SECRET.to_string(),
            }),
        },
    )
    .expect("connectors");
    assert!(
        connectors
            .market_data
            .capabilities()
            .market_data
            .server_time
    );

    let server_time = connectors
        .market_data
        .server_time()
        .await
        .expect("server time");

    assert_eq!(server_time, 1_499_827_319_559);
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        (requests[0].method.as_str(), requests[0].path.as_str()),
        ("GET", "/api/v3/time")
    );
    assert_eq!(requests[0].api_key, None, "a public endpoint");
}

// The named trivial offline-tier e2e: TestBed + isolation + parser, no
// mock, no network.
fn offline_smoke_data_validate_runs_green_on_an_isolated_fresh_db(bed: &TestBed) {
    let mut cmd = cli_cmd(bed, "error");
    cmd.args([
        "data",
        "validate",
        "--symbol",
        "BTCUSDT",
        "--interval",
        "1m",
    ]);
    let assert = cmd.assert().success();

    let output = CliOutput::from_assert(&assert);
    assert_eq!(output.get("market"), Some("binance_spot BTCUSDT 1m"));
    assert_eq!(output.get("candles"), Some("0"));
    assert_eq!(output.get("issues"), Some("0"));
}

// Isolation proofs are behavioral: a developer shell that sources .env
// exports a base-URL override and real credentials, so if env_clear ever
// regresses these fail locally while staying trivially green in CI.

#[test]
fn isolated_commands_use_the_default_base_url_ignoring_the_shell_environment() {
    // The startup log (info level, stdout) names the effective base URL;
    // data validate never touches the network.
    let bed = TestBed::new();
    let mut cmd = cli_cmd(&bed, "info");
    cmd.args([
        "data",
        "validate",
        "--symbol",
        "BTCUSDT",
        "--interval",
        "1m",
    ]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("https://api.binance.com/"));
}

#[test]
fn isolated_commands_do_not_inherit_shell_credentials() {
    // Unroutable URL backstop: if isolation regressed AND the credential
    // gate somehow passed, the run would still die on a refused connection
    // instead of reaching a real exchange.
    let bed = TestBed::new();
    let mut cmd = cli_cmd(&bed, "error");
    cmd.arg("--base-url")
        .arg("http://127.0.0.1:9/")
        .args([
            "trade", "run", "--symbol", "BTCUSDT", "--mode", "live", "--yes",
        ])
        .args(stand_in::strategy(&[3], &[4]));
    cmd.assert().failure().stderr(predicate::str::contains(
        "trade run --mode live requires exchange credentials",
    ));
}

// Credential sources. The mock accepts any key and signature, so these
// assert on the wire instead: `X-MBX-APIKEY` names the key that was used,
// and `signed_with` recomputes the HMAC to name the secret. Each source
// gets distinct values so every assertion can tell which one won. Failure
// messages name a credential by label and never print its value.

const KEY_FROM_FLAG: &str = "key-from-flag";
const SECRET_FROM_FLAG: &str = "secret-from-flag";
const KEY_FROM_ENV: &str = "key-from-env";
const SECRET_FROM_ENV: &str = "secret-from-env";

/// Every credential value above with its label, for leak checks.
const SENTINELS: [(&str, &str); 4] = [
    ("key from flag", KEY_FROM_FLAG),
    ("secret from flag", SECRET_FROM_FLAG),
    ("key from env", KEY_FROM_ENV),
    ("secret from env", SECRET_FROM_ENV),
];

const MONITOR_STATUS: [&str; 4] = ["monitor", "status", "--symbol", "BTCUSDT"];
const FLAG_CREDENTIALS: [&str; 4] = ["--api-key", KEY_FROM_FLAG, "--api-secret", SECRET_FROM_FLAG];

#[test]
fn monitor_status_authenticates_with_credential_flags_and_an_empty_environment() {
    let mock = MockBinance::start(monitor_status_scenario());
    let bed = TestBed::new();

    // mock_cmd starts from a cleared environment, so no QF_* variable is
    // set. Warn level would show the shell-history warning, but piped
    // stdio is not an interactive terminal.
    let mut cmd = mock_cmd(&bed, &mock, "warn");
    cmd.args(MONITOR_STATUS).args(FLAG_CREDENTIALS);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("open_orders: 0"))
        .stdout(predicate::str::contains("shell history").not());

    assert_signed_by(
        "flags only",
        &mock.requests(),
        KEY_FROM_FLAG,
        SECRET_FROM_FLAG,
    );
}

#[test]
fn credential_flags_override_env_vars_on_either_side_of_the_subcommand() {
    for flags_first in [true, false] {
        let mock = MockBinance::start(monitor_status_scenario());
        let bed = TestBed::new();

        let mut cmd = mock_cmd(&bed, &mock, "error");
        cmd.env("QF_API_KEY", KEY_FROM_ENV)
            .env("QF_API_SECRET", SECRET_FROM_ENV);
        if flags_first {
            cmd.args(FLAG_CREDENTIALS).args(MONITOR_STATUS);
        } else {
            cmd.args(MONITOR_STATUS).args(FLAG_CREDENTIALS);
        }
        cmd.assert().success();

        let case = if flags_first {
            "flags before the subcommand"
        } else {
            "flags after the subcommand"
        };
        assert_signed_by(case, &mock.requests(), KEY_FROM_FLAG, SECRET_FROM_FLAG);
    }
}

// Both env vars are set in every case, so the one flag must beat its own
// variable while the other credential still falls back to its variable.
#[test]
fn a_credential_flag_overrides_only_its_own_env_var() {
    let cases = [
        (
            "key flag over both env vars",
            ["--api-key", KEY_FROM_FLAG],
            (KEY_FROM_FLAG, SECRET_FROM_ENV),
        ),
        (
            "secret flag over both env vars",
            ["--api-secret", SECRET_FROM_FLAG],
            (KEY_FROM_ENV, SECRET_FROM_FLAG),
        ),
    ];
    for (case, flag, (key, secret)) in cases {
        let mock = MockBinance::start(monitor_status_scenario());
        let bed = TestBed::new();

        let mut cmd = mock_cmd(&bed, &mock, "error");
        cmd.env("QF_API_KEY", KEY_FROM_ENV)
            .env("QF_API_SECRET", SECRET_FROM_ENV)
            .args(MONITOR_STATUS)
            .args(flag);
        cmd.assert().success();

        assert_signed_by(case, &mock.requests(), key, secret);
    }
}

#[test]
fn missing_credentials_name_both_the_flags_and_the_env_vars() {
    let of_a_run = stand_in::strategy(&[3], &[4]);
    let mut run = vec![
        "trade", "run", "--symbol", "BTCUSDT", "--mode", "live", "--yes",
    ];
    run.extend(of_a_run.iter().map(String::as_str));
    let cases: [(&[&str], &str); 3] = [
        (
            &["monitor", "status", "--symbol", "BTCUSDT"],
            "monitor commands require exchange credentials",
        ),
        (
            &[
                "trade", "close", "--symbol", "BTCUSDT", "--run-id", "any", "--yes",
            ],
            "trade close requires exchange credentials",
        ),
        (&run, "trade run --mode live requires exchange credentials"),
    ];
    for (args, subject) in cases {
        // Unroutable URL backstop: a gate regression dies on a refused
        // connection instead of reaching a real exchange.
        let bed = TestBed::new();
        let mut cmd = cli_cmd(&bed, "error");
        cmd.arg("--base-url").arg("http://127.0.0.1:9/").args(args);
        cmd.assert()
            .failure()
            .stderr(predicate::str::contains(format!(
                "{subject}: pass --api-key and --api-secret, or set \
                 QF_API_KEY and QF_API_SECRET"
            )));
    }
}

#[test]
fn half_configured_or_blank_credentials_count_as_missing() {
    struct Case {
        name: &'static str,
        env: &'static [(&'static str, &'static str)],
        flags: &'static [&'static str],
    }
    // The last case is a failed `--api-key "$(cat missing-file)"`:
    // the empty flag must fail closed instead of falling back to the valid
    // env key it overrides.
    let cases = [
        Case {
            name: "key flag only",
            env: &[],
            flags: &["--api-key", KEY_FROM_FLAG],
        },
        Case {
            name: "blank env key",
            env: &[("QF_API_KEY", "")],
            flags: &["--api-secret", SECRET_FROM_FLAG],
        },
        Case {
            name: "blank key flag over a valid env pair",
            env: &[
                ("QF_API_KEY", KEY_FROM_ENV),
                ("QF_API_SECRET", SECRET_FROM_ENV),
            ],
            flags: &["--api-key", ""],
        },
    ];
    for case in cases {
        let bed = TestBed::new();
        let mut cmd = cli_cmd(&bed, "error");
        cmd.envs(case.env.iter().copied())
            .arg("--base-url")
            .arg("http://127.0.0.1:9/")
            .args(MONITOR_STATUS)
            .args(case.flags);
        let assert = cmd.assert().failure().stderr(predicate::str::contains(
            "monitor commands require exchange credentials",
        ));

        let stderr = String::from_utf8_lossy(&assert.get_output().stderr);
        for (label, value) in SENTINELS {
            assert!(
                !stderr.contains(value),
                "{}: stderr echoed the {label}",
                case.name
            );
        }
    }
}

#[test]
fn help_never_prints_credential_env_values() {
    for args in [&["--help"][..], &["monitor", "status", "--help"][..]] {
        let mut cmd = isolated_cmd();
        cmd.env("QF_API_KEY", KEY_FROM_ENV)
            .env("QF_API_SECRET", SECRET_FROM_ENV)
            .args(args);
        cmd.assert()
            .success()
            .stdout(predicate::str::contains("[env: QF_API_KEY]"))
            .stdout(predicate::str::contains("[env: QF_API_SECRET]"))
            .stdout(predicate::str::contains(KEY_FROM_ENV).not())
            .stdout(predicate::str::contains(SECRET_FROM_ENV).not());
    }
}

#[test]
fn credentials_never_appear_in_trace_output() {
    let mock = MockBinance::start(monitor_status_scenario());
    let bed = TestBed::new();

    // The flags carry the values in use and the env vars a shadowed pair;
    // neither may surface in any log line or error.
    let mut cmd = mock_cmd(&bed, &mock, "trace");
    cmd.env("QF_API_KEY", KEY_FROM_ENV)
        .env("QF_API_SECRET", SECRET_FROM_ENV)
        .args(MONITOR_STATUS)
        .args(FLAG_CREDENTIALS);
    let assert = cmd.assert().success();
    // The run really authenticated; an early failure would make the leak
    // check below pass vacuously.
    assert_signed_by(
        "trace-level run",
        &mock.requests(),
        KEY_FROM_FLAG,
        SECRET_FROM_FLAG,
    );

    let output = assert.get_output();
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    for (label, value) in SENTINELS {
        assert!(
            !printed.contains(value),
            "the {label} appeared in the output"
        );
    }
}

// The released variable names are no longer read: a shell that still
// exports them gets the missing-credentials error, which names the new
// ones, before any request.
#[test]
fn the_released_credential_variable_names_are_no_longer_read() {
    let mock = MockBinance::start(monitor_status_scenario());
    let bed = TestBed::new();

    let mut cmd = mock_cmd(&bed, &mock, "error");
    cmd.env("QF_BINANCE_API_KEY", KEY_FROM_ENV)
        .env("QF_BINANCE_API_SECRET", SECRET_FROM_ENV)
        .args(MONITOR_STATUS);
    cmd.assert().failure().stderr(predicate::str::contains(
        "monitor commands require exchange credentials: pass --api-key and --api-secret, \
         or set QF_API_KEY and QF_API_SECRET",
    ));
    assert!(
        mock.requests().is_empty(),
        "a request went out without credentials"
    );
}

// `trade close --run-id` sells this command's symbol, so a run recorded for
// another market is refused before any request. The interval alone may
// differ: it does not change what is sold.

pub(crate) const CLOSE_RUN_ID: &str = "e2e-close-guard";

/// A live run on BTCUSDT 1m holding 0.01 BTC bought at 10_000, journaled
/// the way `trade run` leaves an open position.
pub(crate) fn seed_open_live_run(bed: &TestBed) -> BotRunState {
    seed_live_run(bed, open_live_run())
}

/// Records `state` under the identity a live `trade close` carries under
/// the offline harness: an unbound store and the fake key's fingerprint.
pub(crate) fn seed_live_run(bed: &TestBed, state: BotRunState) -> BotRunState {
    let identity = RunIdentity::recorded(
        None,
        Some(VenueAccountId::KeyFingerprint(KeyFingerprint::of(
            FAKE_API_KEY,
        ))),
    );
    bed.store()
        .create_run(&state, &identity)
        .expect("create run");
    state
}

/// The run `seed_open_live_run` records, before it is recorded.
pub(crate) fn open_live_run() -> BotRunState {
    let recorded = RunStrategy::python_bundle(
        stand_in::ENTRY,
        &format!("sha256:{}", "ab".repeat(32)),
        serde_json::Map::new(),
    );
    BotRunState {
        run_id: CLOSE_RUN_ID.to_string(),
        market: MarketId::new(
            ExchangeId::BinanceSpot,
            Symbol::new("BTCUSDT").expect("symbol"),
            Interval::M1,
        ),
        strategy_name: recorded.name,
        strategy_config: recorded.config,
        execution_mode: ExecutionMode::Live,
        status: RunStatus::Running,
        last_processed_open_time_ms: Some(1_704_067_200_000),
        started_at_ms: 1_704_067_200_000,
        updated_at_ms: 1_704_067_260_000,
        stopped_at_ms: None,
        last_error: None,
        position: PositionState {
            qty: Decimal::from_str("0.01").expect("decimal"),
            entry_price: Some(Decimal::from(10_000)),
            entry_time_ms: Some(1_704_067_200_000),
            entry_order_id: Some(venue_id(1_001)),
        },
    }
}

/// A venue order ID from a number, as the mock Binance issues them.
fn venue_id(number: i64) -> VenueOrderId {
    VenueOrderId::new(number.to_string()).expect("venue order id")
}

fn trade_close_refuses_a_run_recorded_for_another_symbol_before_any_request(bed: &TestBed) {
    let mock = MockBinance::start(Scenario::new());
    let seeded = seed_open_live_run(bed);

    let mut cmd = offline_cmd(bed, &mock);
    cmd.args([
        "trade",
        "close",
        "--symbol",
        "ETHUSDT",
        "--run-id",
        CLOSE_RUN_ID,
        "--yes",
    ]);
    cmd.assert().failure().stderr(predicate::str::contains(
        "run e2e-close-guard was recorded for market binance_spot BTCUSDT, but this \
         invocation targets binance_spot ETHUSDT; refusing to close it",
    ));

    assert!(
        mock.requests().is_empty(),
        "the refused close still sent a request"
    );
    let state = bed
        .store()
        .load_run_state(CLOSE_RUN_ID)
        .expect("load run")
        .expect("run state");
    assert_eq!(state, seeded, "the refused close changed the run");
}

// The positive control: the guard compares the normalized symbol and
// ignores the interval, so the close goes on to its two lookups, the signed
// one after a reading of the exchange's clock, and, without --yes, previews
// the sell.
fn trade_close_by_run_id_accepts_the_runs_symbol_in_any_case_at_any_interval(bed: &TestBed) {
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.account(account_response("BTC", "0.01000000"));
    let mock = MockBinance::start(scenario);
    seed_open_live_run(bed);

    let mut cmd = offline_cmd(bed, &mock);
    cmd.args([
        "trade",
        "close",
        "--symbol",
        "btcusdt",
        "--interval",
        "5m",
        "--run-id",
        CLOSE_RUN_ID,
    ]);
    cmd.assert()
        .success()
        .stdout(predicate::str::contains("run_id: e2e-close-guard\n"))
        .stdout(predicate::str::contains(
            "No order sent. Re-run with --yes to execute the market sell.",
        ));

    let paths: Vec<String> = mock
        .requests()
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert_eq!(
        paths,
        ["/api/v3/exchangeInfo", "/api/v3/time", "/api/v3/account"]
    );
}

// The close itself: the sell is journaled, the position goes flat, and the
// trade is recorded at the prices the venue reported.
fn trade_close_with_yes_sells_the_position_and_journals_the_trade(bed: &TestBed) {
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.account(account_response("BTC", "0.01000000"));
    scenario.order_response(order_full_response(
        "SELL",
        1_002,
        "0.01000000",
        "110.00000000",
        "11000.00000000",
        "0.11000000",
    ));
    let mock = MockBinance::start(scenario);
    seed_open_live_run(bed);

    let mut cmd = offline_cmd(bed, &mock);
    cmd.args([
        "trade",
        "close",
        "--symbol",
        "BTCUSDT",
        "--run-id",
        CLOSE_RUN_ID,
        "--yes",
    ]);
    cmd.assert().success();

    let store = bed.store();
    let state = store
        .load_run_state(CLOSE_RUN_ID)
        .expect("load run")
        .expect("run state");
    assert_eq!(state.status, RunStatus::Stopped);
    assert_eq!(state.position.qty, Decimal::ZERO);
    let events = store.list_order_events(CLOSE_RUN_ID, 10).expect("events");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].order_id, Some(venue_id(1_002)));
    let trades = store.list_closed_trades(CLOSE_RUN_ID, 10).expect("trades");
    assert_eq!(trades.len(), 1);
    assert_eq!(trades[0].entry_price, Decimal::from(10_000));
    assert_eq!(trades[0].exit_price, Decimal::from(11_000));

    // The sell, journaled before it was sent and filled from its answer,
    // under the run.
    let rows = store
        .list_order_transitions(&journaled(&posted_client_id(&mock)))
        .expect("the order journal");
    assert_eq!(
        moves(&rows),
        vec![
            (None, OrderStatus::PendingNew, TransitionSource::Request),
            (
                Some(OrderStatus::PendingNew),
                OrderStatus::Filled,
                TransitionSource::Answer
            ),
        ]
    );
    let filled = &rows[1];
    assert_eq!(filled.subject.run_id.as_deref(), Some(CLOSE_RUN_ID));
    assert_eq!(filled.venue_order_id, Some(venue_id(1_002)));
    assert_eq!(
        [
            filled.executed_qty.to_string(),
            filled
                .cumulative_quote_qty
                .map(|qty| qty.to_string())
                .unwrap_or_default(),
            filled
                .average_price
                .map(|price| price.to_string())
                .unwrap_or_default(),
        ],
        ["0.01000000", "110.00000000", "11000"]
    );
}

// The store refuses the order journal's row of the filled sell: the trade
// is recorded all the same, and since the sell and what it closed stand,
// the command warns of the row the journal lacks and succeeds.
fn trade_close_records_the_trade_warns_and_succeeds_where_the_store_refuses_the_sells_journal_row(
    bed: &TestBed,
) {
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.account(account_response("BTC", "0.01000000"));
    scenario.order_response(order_full_response(
        "SELL",
        1_002,
        "0.01000000",
        "110.00000000",
        "11000.00000000",
        "0.11000000",
    ));
    let mock = MockBinance::start(scenario);
    seed_open_live_run(bed);
    refuse_journal_rows(bed, "FILLED");

    let output = offline_cmd_with_log(bed, &mock, "warn")
        .env("NO_COLOR", "1")
        .args([
            "trade",
            "close",
            "--symbol",
            "BTCUSDT",
            "--run-id",
            CLOSE_RUN_ID,
            "--yes",
        ])
        .output()
        .expect("the command runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}{stdout}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("order: id=1002 "), "{stdout}");
    let id = posted_client_id(&mock);
    let warned = journal_lacks_answer(&stdout);
    assert_eq!(warned.len(), 1, "{stdout}");
    for said in [
        format!("the store did not take the FILLED row of order {id}"),
        format!("`monitor order-history --symbol BTCUSDT --client-order-id {id}`"),
    ] {
        assert!(warned[0].contains(&said), "{said}: {}", warned[0]);
    }

    let store = bed.store();
    let trades = store.list_closed_trades(CLOSE_RUN_ID, 10).expect("trades");
    assert_eq!(trades.len(), 1, "the round trip is recorded");
    assert_eq!(
        (trades[0].entry_price, trades[0].exit_price),
        (Decimal::from(10_000), Decimal::from(11_000))
    );
    let state = store
        .load_run_state(CLOSE_RUN_ID)
        .expect("load run")
        .expect("run state");
    assert_eq!(
        (state.status, state.position.qty),
        (RunStatus::Stopped, Decimal::ZERO)
    );
    let rows = store
        .list_order_transitions(&journaled(&id))
        .expect("the order journal");
    assert_eq!(
        moves(&rows),
        vec![(None, OrderStatus::PendingNew, TransitionSource::Request)]
    );
}

// The closed trade is in the store before the order journal's row of the
// filled sell is written, so that the row, however long the store keeps
// it waiting, never holds the trade back: the store here takes that row
// only once the run's closed trade is in.
fn trade_close_writes_the_closed_trade_before_the_sells_journal_row(bed: &TestBed) {
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.account(account_response("BTC", "0.01000000"));
    scenario.order_response(order_full_response(
        "SELL",
        1_002,
        "0.01000000",
        "110.00000000",
        "11000.00000000",
        "0.11000000",
    ));
    let mock = MockBinance::start(scenario);
    seed_open_live_run(bed);
    let refusal = if bed.postgres_url().is_some() {
        "CREATE FUNCTION fill_after_trade() RETURNS trigger LANGUAGE plpgsql AS $$ \
         BEGIN IF NEW.status = 'FILLED' AND NOT EXISTS \
         (SELECT 1 FROM closed_trades WHERE run_id = NEW.run_id) THEN \
         RAISE EXCEPTION 'the fill came before its closed trade'; END IF; RETURN NEW; END $$; \
         CREATE TRIGGER fill_after_trade BEFORE INSERT ON order_transitions \
         FOR EACH ROW EXECUTE FUNCTION fill_after_trade();"
    } else {
        "CREATE TRIGGER fill_after_trade BEFORE INSERT ON order_transitions \
         WHEN NEW.status = 'FILLED' AND NOT EXISTS \
         (SELECT 1 FROM closed_trades WHERE run_id = NEW.run_id) \
         BEGIN SELECT RAISE(ABORT, 'the fill came before its closed trade'); END;"
    };
    bed.execute(refusal);

    let output = offline_cmd_with_log(bed, &mock, "warn")
        .env("NO_COLOR", "1")
        .args([
            "trade",
            "close",
            "--symbol",
            "BTCUSDT",
            "--run-id",
            CLOSE_RUN_ID,
            "--yes",
        ])
        .output()
        .expect("the command runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}{stdout}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(journal_lacks_answer(&stdout), Vec::<&str>::new());
    let rows = bed
        .store()
        .list_order_transitions(&journaled(&posted_client_id(&mock)))
        .expect("the order journal");
    assert_eq!(
        moves(&rows),
        vec![
            (None, OrderStatus::PendingNew, TransitionSource::Request),
            (
                Some(OrderStatus::PendingNew),
                OrderStatus::Filled,
                TransitionSource::Answer
            ),
        ]
    );
}

// The store refuses the order journal's row of the filled sell: the sell
// stands, so `monitor close-position` warns of the row and still succeeds.
fn close_position_warns_and_succeeds_where_the_store_refuses_its_sells_journal_row(bed: &TestBed) {
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.account(account_response("BTC", "0.01000000"));
    scenario.order_response(order_full_response(
        "SELL",
        1_003,
        "0.01000000",
        "110.00000000",
        "11000.00000000",
        "0.11000000",
    ));
    let mock = MockBinance::start(scenario);
    RunJournalStore::init(&bed.store()).expect("the store's tables");
    refuse_journal_rows(bed, "FILLED");

    let output = offline_cmd_with_log(bed, &mock, "warn")
        .env("NO_COLOR", "1")
        .args(["monitor", "close-position", "--symbol", "BTCUSDT", "--yes"])
        .output()
        .expect("the command runs");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{}{stdout}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("order: id=1003 "), "{stdout}");
    let id = posted_client_id(&mock);
    let warned = journal_lacks_answer(&stdout);
    assert_eq!(warned.len(), 1, "{stdout}");
    for said in [
        format!("the store did not take the FILLED row of order {id}"),
        format!("`monitor order-history --symbol BTCUSDT --client-order-id {id}`"),
    ] {
        assert!(warned[0].contains(&said), "{said}: {}", warned[0]);
    }
    let rows = bed
        .store()
        .list_order_transitions(&journaled(&id))
        .expect("the order journal");
    assert_eq!(
        moves(&rows),
        vec![(None, OrderStatus::PendingNew, TransitionSource::Request)]
    );
}

/// Makes the order journal of `bed`'s store refuse every row that moves an
/// order to `status`, such as `FILLED`.
pub(crate) fn refuse_journal_rows(bed: &TestBed, status: &'static str) {
    let refusal = if bed.postgres_url().is_some() {
        format!(
            "CREATE FUNCTION refuse_journal_rows() RETURNS trigger LANGUAGE plpgsql AS $$ \
             BEGIN IF NEW.status = '{status}' THEN \
             RAISE EXCEPTION 'scripted order-journal refusal'; END IF; RETURN NEW; END $$; \
             CREATE TRIGGER refuse_journal_rows BEFORE INSERT ON order_transitions \
             FOR EACH ROW EXECUTE FUNCTION refuse_journal_rows();"
        )
    } else {
        format!(
            "CREATE TRIGGER refuse_journal_rows BEFORE INSERT ON order_transitions \
             WHEN NEW.status = '{status}' \
             BEGIN SELECT RAISE(ABORT, 'scripted order-journal refusal'); END;"
        )
    };
    bed.execute(&refusal);
}

/// The warning lines of `stdout` that say the order journal does not hold
/// the exchange's answer to a command.
pub(crate) fn journal_lacks_answer(stdout: &str) -> Vec<&str> {
    stdout
        .lines()
        .filter(|line| {
            line.contains("the exchange acted, but the order journal does not hold its answer")
        })
        .collect()
}

// A sell the market's rules refuse is refused before it is sent: more than
// one market order may sell, here, naming the rule and the largest quantity
// the market takes. The run keeps what it holds.
fn trade_close_refuses_a_sell_the_markets_rules_refuse_before_sending_it(bed: &TestBed) {
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.account(account_response("BTC", "200.00000000"));
    let mock = MockBinance::start(scenario);
    let mut held = open_live_run();
    held.position.qty = Decimal::from(200);
    let seeded = seed_live_run(bed, held);

    let mut cmd = offline_cmd(bed, &mock);
    cmd.args([
        "trade",
        "close",
        "--symbol",
        "BTCUSDT",
        "--run-id",
        CLOSE_RUN_ID,
        "--yes",
    ]);
    cmd.assert()
        .failure()
        .stdout(predicate::str::contains("sell_qty: 200.00000000\n"))
        .stderr(predicate::str::contains(
            "the sell breaks the market's rules, so none was sent: sell quantity 200 is above \
             BTCUSDT's market-order maximum quantity of 141.67845966 (market_max_qty); the \
             nearest valid sell quantity is 141.67845",
        ));

    let paths: Vec<String> = mock
        .requests()
        .into_iter()
        .map(|request| request.path)
        .collect();
    assert_eq!(
        paths,
        ["/api/v3/exchangeInfo", "/api/v3/time", "/api/v3/account"]
    );
    let state = bed
        .store()
        .load_run_state(CLOSE_RUN_ID)
        .expect("load run")
        .expect("run state");
    assert_eq!(state, seeded, "the refused close changed the run");
}

// `monitor status --run-id` and `monitor watch --run-id` report the run the
// ID names, beside the account of the command's symbol. A run of the same
// strategy on the market started since, a dry run among them, is the
// latest, which `--entry` reports: by its ID, the older run is still
// reported. A run of another market, and an ID no run has, are refused
// before any request. With neither flag the report is the account's alone.

pub(crate) const NEWER_RUN_ID: &str = "e2e-newer-dry";

/// The report of `monitor status`, and that of one loop of `monitor watch`.
pub(crate) const REPORTS: [&[&str]; 2] = [
    &["monitor", "status"],
    &["monitor", "watch", "--max-loops", "1"],
];

/// What the exchange answers `reports` reports of an account that holds
/// `btc`, with nothing open and no trades.
pub(crate) fn script_reports(scenario: &mut Scenario, reports: usize, btc: &str) {
    for _ in 0..reports {
        scenario.exchange_info(exchange_info_btcusdt());
        scenario.account(account_response("BTC", btc));
        scenario.open_orders(serde_json::json!([]));
        scenario.my_trades(serde_json::json!([]));
    }
}

/// A flat dry run of the strategy `seed_open_live_run` records, on its
/// market, started and updated after it: the latest run of that strategy
/// there.
pub(crate) fn seed_newer_dry_run(bed: &TestBed) {
    let older = open_live_run();
    let later_ms = older.updated_at_ms + 60_000;
    let state = BotRunState {
        run_id: NEWER_RUN_ID.to_string(),
        execution_mode: ExecutionMode::DryRun,
        status: RunStatus::Stopped,
        started_at_ms: later_ms,
        updated_at_ms: later_ms,
        stopped_at_ms: Some(later_ms),
        position: PositionState::flat(),
        ..older
    };
    bed.store()
        .create_run(&state, &RunIdentity::recorded(None, None))
        .expect("create run");
}

fn monitor_reports_by_run_id_the_run_a_newer_run_of_its_strategy_hides(bed: &TestBed) {
    // A report by the strategy's entry, then one by the run's ID of each
    // command: the account holds what the run does.
    let mut scenario = Scenario::new();
    script_reports(&mut scenario, 1 + REPORTS.len(), "0.01000000");
    let mock = MockBinance::start(scenario);
    seed_open_live_run(bed);
    seed_newer_dry_run(bed);

    // By the strategy's entry, the report is the newer run's.
    let mut latest = offline_cmd(bed, &mock);
    latest
        .args(["monitor", "status", "--symbol", "BTCUSDT"])
        .args(stand_in::NAMED);
    let output = CliOutput::from_assert(&latest.assert().success());
    assert_eq!(output.get("latest_run_id"), Some(NEWER_RUN_ID));
    assert_eq!(output.get("position_qty"), Some("0"));

    // By its ID, it is the run that holds the position, under the key that
    // says how it was chosen. The symbol is compared as it is normalized,
    // and the interval is not compared.
    for command in REPORTS {
        let mut by_id = offline_cmd(bed, &mock);
        by_id.args(command).args([
            "--symbol",
            "btcusdt",
            "--interval",
            "5m",
            "--run-id",
            CLOSE_RUN_ID,
        ]);
        let output = CliOutput::from_assert(&by_id.assert().success());
        assert_eq!(output.get("run_id"), Some(CLOSE_RUN_ID), "{command:?}");
        assert_eq!(output.get("latest_run_id"), None, "{command:?}");
        assert_eq!(output.get("run_identity"), Some("recorded"), "{command:?}");
        assert_eq!(output.get("run_status"), Some("running"), "{command:?}");
        assert_eq!(output.get("position_qty"), Some("0.01"), "{command:?}");
        assert_eq!(output.get("entry_price"), Some("10000"), "{command:?}");
        assert_eq!(output.get("open_orders"), Some("0"), "{command:?}");
    }
}

fn monitor_refuses_a_run_id_of_another_market_or_of_no_run_before_any_request(bed: &TestBed) {
    let mock = MockBinance::start(Scenario::new());
    seed_open_live_run(bed);

    for command in REPORTS {
        let mut elsewhere = offline_cmd(bed, &mock);
        elsewhere
            .args(command)
            .args(["--symbol", "ETHUSDT", "--run-id", CLOSE_RUN_ID]);
        elsewhere.assert().code(1).stderr(predicate::str::contains(
            "run e2e-close-guard was recorded for market binance_spot BTCUSDT, but this \
             invocation targets binance_spot ETHUSDT; refusing to report it beside another \
             market's balances and trades",
        ));
        let mut unknown = offline_cmd(bed, &mock);
        unknown
            .args(command)
            .args(["--symbol", "BTCUSDT", "--run-id", "e2e-no-such-run"]);
        unknown.assert().code(1).stderr(predicate::str::contains(
            "no run found for run_id=e2e-no-such-run",
        ));
    }

    assert!(
        mock.requests().is_empty(),
        "a refused report still sent a request"
    );
}

fn a_report_with_no_run_named_shows_the_account_alone_and_says_how_to_name_one(bed: &TestBed) {
    let mut scenario = Scenario::new();
    script_reports(&mut scenario, REPORTS.len(), "0.01000000");
    let mock = MockBinance::start(scenario);
    // The store holds a run on the command's market, and a report that was
    // not asked for it says neither that nor that there is none.
    seed_open_live_run(bed);

    for command in REPORTS {
        let mut unnamed = offline_cmd(bed, &mock);
        unnamed.args(command).args(["--symbol", "BTCUSDT"]);
        let assert = unnamed.assert().success();
        let report = String::from_utf8_lossy(&assert.get_output().stdout);
        let (head, account) = report.split_once("balances:\n").expect("the balances");
        let after_the_clock: Vec<&str> = head
            .lines()
            .skip_while(|line| !line.starts_with("time_utc_ms: "))
            .skip(1)
            .collect();
        assert_eq!(
            after_the_clock,
            [
                "hint: no run was named, so none is shown; name a strategy's latest run with \
                 --entry, or any run with --run-id"
            ],
            "{command:?}"
        );
        assert_eq!(
            account,
            "  BTC free=0.01000000 locked=0.00000000\n  USDT free=10000.00000000 \
             locked=0.00000000\nopen_orders: 0\nrecent_trades: 0\nopen_replacements: 0\n",
            "{command:?}"
        );
    }
}

// A run is recorded under its strategy's entry, and found by it: `--entry`
// names it to `trade close` and to `monitor status`. The run here is one
// its strategy failed with a position open, which is what `trade close` is
// then for.

const FAILED_RUN_ID: &str = "e2e-failed-close";
const FAILED_ENTRY: &str = "crossover.py:Crossover";

/// A live run on BTCUSDT 1m, recorded as `trade run` records one, that
/// failed holding 0.01 BTC bought at 10_000.
fn seed_failed_run(bed: &TestBed) -> BotRunState {
    let mut params = serde_json::Map::new();
    params.insert("fast".to_string(), 20.into());
    params.insert("slow".to_string(), 50.into());
    let recorded =
        RunStrategy::python_bundle(FAILED_ENTRY, &format!("sha256:{}", "ab".repeat(32)), params);
    seed_live_run(
        bed,
        BotRunState {
            run_id: FAILED_RUN_ID.to_string(),
            strategy_name: recorded.name,
            strategy_config: recorded.config,
            status: RunStatus::Failed,
            stopped_at_ms: Some(1_704_067_260_000),
            last_error: Some(
                "the strategy \"Crossover\" failed in on_bar, at the bar that opened at \
                 1704067260000: ZeroDivisionError: division by zero; its traceback is in the \
                 job's log"
                    .to_string(),
            ),
            ..open_live_run()
        },
    )
}

fn trade_close_finds_a_run_by_its_strategys_entry_and_sells_what_it_holds(bed: &TestBed) {
    let mut scenario = Scenario::new();
    // The preview's two lookups, then the close's, then its sell.
    for _ in 0..2 {
        scenario.exchange_info(exchange_info_btcusdt());
        scenario.account(account_response("BTC", "0.01000000"));
    }
    scenario.order_response(order_full_response(
        "SELL",
        1_002,
        "0.01000000",
        "110.00000000",
        "11000.00000000",
        "0.11000000",
    ));
    // What `monitor status` reads once the position is closed, twice.
    script_reports(&mut scenario, 2, "0.00000000");
    let mock = MockBinance::start(scenario);
    let seeded = seed_failed_run(bed);
    let close = |extra: &[&str]| {
        let mut cmd = offline_cmd(bed, &mock);
        cmd.args(["trade", "close", "--symbol", "BTCUSDT"])
            .args(extra);
        cmd.output().expect("a close")
    };

    // Another strategy has no run here: refused before any request, saying
    // how a run is found.
    let other = ["--entry", "crossover.py:Other"];
    let refused = close(&[other[0], other[1], "--yes"]);
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert_eq!(
        String::from_utf8_lossy(&refused.stderr),
        "Error: no run found for market=BTCUSDT interval=1m entry=crossover.py:Other; runs are \
         found by --interval and --entry, so pass the interval the bot traded on and the entry \
         its `strategy:` line named, or name the run with --run-id\n"
    );
    assert!(mock.requests().is_empty(), "a refused close sent a request");

    // Named by its entry, the run is found: looked at first, then sold.
    let named = ["--entry", FAILED_ENTRY];
    let preview = close(&named);
    assert_eq!(preview.status.code(), Some(0), "{preview:?}");
    assert_eq!(
        String::from_utf8_lossy(&preview.stdout),
        "run_id: e2e-failed-close\nsell_qty: 0.01000000\nNo order sent. Re-run with --yes to \
         execute the market sell.\n"
    );
    let sold = close(&[named[0], named[1], "--yes"]);
    assert_eq!(sold.status.code(), Some(0), "{sold:?}");
    let orders: Vec<_> = mock
        .requests()
        .into_iter()
        .filter(|request| request.method == "POST" && request.path == "/api/v3/order")
        .collect();
    assert_eq!(orders.len(), 1, "one sell");
    assert!(orders[0].has_param("side", "SELL"));
    assert!(orders[0].has_param("quantity", "0.01000000"));

    // The run is flat and stopped, its failure answered, and still the
    // bundle's: the close changed nothing of what names its strategy.
    let store = bed.store();
    let state = store
        .load_run_state(FAILED_RUN_ID)
        .expect("load run")
        .expect("run state");
    assert_eq!(
        (state.status, &state.last_error),
        (RunStatus::Stopped, &None)
    );
    assert_eq!(state.position, PositionState::flat());
    assert_eq!(
        (&state.strategy_name, &state.strategy_config),
        (&seeded.strategy_name, &seeded.strategy_config)
    );
    let trades = store.list_closed_trades(FAILED_RUN_ID, 10).expect("trades");
    assert_eq!(trades.len(), 1);
    assert_eq!(trades[0].entry_price, Decimal::from(10_000));
    assert_eq!(trades[0].exit_price, Decimal::from(11_000));
    assert_eq!(trades[0].exit_order_id, Some(venue_id(1_002)));

    // And `monitor status` finds it by the same entry.
    let report = |named: [&str; 2]| {
        let mut status = offline_cmd(bed, &mock);
        status
            .args(["monitor", "status", "--symbol", "BTCUSDT"])
            .args(named);
        CliOutput::from_assert(&status.assert().success())
    };
    let output = report(named);
    assert_eq!(output.get("latest_run_id"), Some(FAILED_RUN_ID));
    assert_eq!(output.get("run_status"), Some("stopped"));
    assert_eq!(output.get("position_qty"), Some("0"));
    assert_eq!(output.get("open_orders"), Some("0"));
    assert_eq!(output.get("hint"), None);
    // By the other, it reports the account, that there is no such run, and
    // how one is found.
    let output = report(other);
    assert_eq!(output.get("latest_run_id"), Some("none"));
    assert_eq!(output.get("run_status"), None);
    assert_eq!(
        output.get("hint"),
        Some(
            "runs are found by --interval and --entry; pass the interval the bot traded on and \
             the entry its `strategy:` line named"
        )
    );
    assert_eq!(output.get("open_orders"), Some("0"));
}

// `--exchange binance` and `QF_EXCHANGE=binance` spell out the default
// exchange, so every step must print and request exactly what the default
// does, but for the backtest's progress lines, which follow the clock. Each
// variant gets a fresh bed and a fresh mock with the same script.
#[test]
fn naming_the_default_exchange_changes_no_output_and_no_request() {
    // Five closed 1m bars from 2024-01-01T00:00:00Z: fixed and long past,
    // so every variant syncs, validates, and backtests the same candles.
    fn scenario() -> Scenario {
        let mut scenario = Scenario::new();
        let closes = [
            "100.00000000",
            "101.00000000",
            "102.00000000",
            "101.00000000",
            "100.00000000",
        ];
        scenario.klines_page(
            (0i64..)
                .zip(closes)
                .map(|(index, close)| kline_row(1_704_067_200_000 + index * 60_000, close))
                .collect(),
        );
        scenario.open_orders(serde_json::json!([]));
        scenario
    }
    let strategy = stand_in::strategy(&[3], &[4]);
    let with_strategy = |command: &[&str]| -> Vec<String> {
        let named = command.iter().map(ToString::to_string);
        named.chain(strategy.iter().cloned()).collect()
    };
    let without: [&[&str]; 3] = [
        &[
            "data",
            "sync",
            "--symbol",
            "BTCUSDT",
            "--interval",
            "1m",
            "--start",
            "2024-01-01T00:00:00Z",
            "--end",
            "2024-01-01T00:05:00Z",
        ],
        &[
            "data",
            "validate",
            "--symbol",
            "BTCUSDT",
            "--interval",
            "1m",
        ],
        &["monitor", "orders", "--symbol", "BTCUSDT"],
    ];
    let mut steps: Vec<Vec<String>> = without
        .iter()
        .map(|step| step.iter().map(ToString::to_string).collect())
        .collect();
    // Once the candles are there.
    steps.push(with_strategy(&[
        "backtest",
        "--symbol",
        "BTCUSDT",
        "--interval",
        "1m",
    ]));
    // The live preview prints its endpoint, so it runs without the mock and
    // shows the exchange's default base URL.
    let preview = with_strategy(&["trade", "run", "--symbol", "BTCUSDT", "--mode", "live"]);

    type Select = fn(&mut Command);
    let variants: [(&str, Select); 3] = [
        ("the default", |_| {}),
        ("--exchange binance", |cmd| {
            cmd.args(["--exchange", "binance"]);
        }),
        ("QF_EXCHANGE=binance", |cmd| {
            cmd.env("QF_EXCHANGE", "binance");
        }),
    ];

    let mut runs = Vec::new();
    for (variant, select) in variants {
        let mock = MockBinance::start(scenario());
        let bed = TestBed::new();
        let mut outputs = Vec::new();
        for step in &steps {
            let mut cmd = offline_cmd(&bed, &mock);
            select(&mut cmd);
            outputs.push(cmd.args(step).output().expect("run step"));
        }
        let mut cmd = cli_cmd(&bed, "error");
        select(&mut cmd);
        outputs.push(cmd.args(&preview).output().expect("run preview"));

        // Signed requests differ only in their clock and the signature over it.
        let requests: Vec<_> = mock
            .requests()
            .into_iter()
            .map(|request| {
                let query: Vec<String> = request
                    .query
                    .split('&')
                    .filter(|pair| {
                        !pair.starts_with("timestamp=") && !pair.starts_with("signature=")
                    })
                    .map(str::to_string)
                    .collect();
                (request.method, request.path, query, request.api_key)
            })
            .collect();
        runs.push((variant, outputs, requests));
    }

    let (_, expected_outputs, expected_requests) = &runs[0];
    for (step, output) in expected_outputs.iter().enumerate() {
        assert!(
            output.status.success(),
            "step {step} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert!(
        String::from_utf8_lossy(&expected_outputs[steps.len()].stdout)
            .contains("with REAL orders via https://api.binance.com/ (PRODUCTION)"),
        "the preview did not show the default endpoint"
    );
    let paths: Vec<&str> = expected_requests
        .iter()
        .map(|(_, path, _, _)| path.as_str())
        .collect();
    assert!(
        paths.contains(&"/api/v3/klines") && paths.contains(&"/api/v3/openOrders"),
        "the steps did not reach the exchange: {paths:?}"
    );

    // How far the backtest was each time the command asked is up to the
    // clock; that it was at its end is not.
    let backtest = steps.len() - 1;
    for (variant, outputs, _) in &runs {
        let stdout = String::from_utf8_lossy(&outputs[backtest].stdout);
        assert!(
            stdout.lines().any(|line| line == "progress: 5 of 5 bars"),
            "{variant}: the backtest did not reach its end: {stdout}"
        );
    }
    let printed = |output: &std::process::Output| -> Vec<String> {
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| !line.starts_with("progress:"))
            .map(str::to_string)
            .collect()
    };

    for (variant, outputs, requests) in &runs[1..] {
        for (step, (output, expected)) in outputs.iter().zip(expected_outputs).enumerate() {
            assert_eq!(
                output.status.code(),
                expected.status.code(),
                "{variant}, step {step}: exit status"
            );
            assert_eq!(
                printed(output),
                printed(expected),
                "{variant}, step {step}: stdout"
            );
            assert_eq!(
                String::from_utf8_lossy(&output.stderr),
                String::from_utf8_lossy(&expected.stderr),
                "{variant}, step {step}: stderr"
            );
        }
        assert_eq!(requests, expected_requests, "{variant}: requests");
    }
}

// A day of closed 1m bars and the first minute of the next: data sync packs
// the day into a segment and leaves the minute as the tip. Syncing the same
// bars again changes no candle, so it packs nothing.
fn data_sync_packs_each_closed_day_into_a_segment_once(bed: &TestBed) {
    const DAY_START: i64 = 1_704_067_200_000; // 2024-01-01T00:00:00Z
    let bars = || {
        (0..1441)
            .map(|minute| kline_row(DAY_START + minute * 60_000, "100.00000000"))
            .collect::<Vec<_>>()
    };
    let mut scenario = Scenario::new();
    scenario.klines_page(bars());
    scenario.klines_page(bars());
    let mock = MockBinance::start(scenario);
    let sync = || {
        let mut cmd = offline_cmd(bed, &mock);
        cmd.args([
            "data",
            "sync",
            "--symbol",
            "BTCUSDT",
            "--interval",
            "1m",
            "--start",
            "2024-01-01T00:00:00Z",
            "--end",
            "2024-01-02T00:00:00Z",
        ]);
        CliOutput::from_assert(&cmd.assert().success())
    };

    let first = sync();
    assert_eq!(first.get("written"), Some("1441"));
    assert_eq!(first.get("last_open_time"), Some("2024-01-02T00:00:00Z"));
    assert_eq!(first.get("segments_built"), Some("1"));

    let again = sync();
    assert_eq!(again.get("written"), Some("1441"));
    assert_eq!(again.get("segments_built"), Some("0"));
}

// Three days of minutes are 4320 bars, more than one request returns: the
// sync asks for them in pages of 1000, each from the bar after the page
// before, and stores every bar once, as data validate counts them.
fn data_sync_pages_a_multi_day_window_of_minutes_and_stores_each_bar_once(bed: &TestBed) {
    const START: i64 = 1_704_067_200_000; // 2024-01-01T00:00:00Z
    const BARS: i64 = 3 * 1_440;
    let mut scenario = Scenario::new();
    for first in (0..BARS).step_by(1_000) {
        scenario.klines_page(
            (first..BARS.min(first + 1_000))
                .map(|minute| kline_row(START + minute * 60_000, "100.00000000"))
                .collect(),
        );
    }
    let mock = MockBinance::start(scenario);

    let mut cmd = offline_cmd(bed, &mock);
    cmd.args([
        "data",
        "sync",
        "--symbol",
        "BTCUSDT",
        "--interval",
        "1m",
        "--start",
        "2024-01-01T00:00:00Z",
        "--end",
        "2024-01-03T23:59:00Z",
    ]);
    let synced = CliOutput::from_assert(&cmd.assert().success());
    assert_eq!(synced.get("written"), Some("4320"));
    assert_eq!(synced.get("last_open_time"), Some("2024-01-03T23:59:00Z"));

    let pages: Vec<RecordedRequest> = mock
        .requests()
        .into_iter()
        .filter(|request| request.path == "/api/v3/klines")
        .collect();
    assert_eq!(pages.len(), 5, "{pages:?}");
    for (page, request) in (0i64..).zip(&pages) {
        let start = START + page * 1_000 * 60_000;
        assert!(
            request.has_param("startTime", &start.to_string()),
            "{request:?}"
        );
        assert!(request.has_param("limit", "1000"), "{request:?}");
    }

    let mut cmd = cli_cmd(bed, "error");
    cmd.args([
        "data",
        "validate",
        "--symbol",
        "BTCUSDT",
        "--interval",
        "1m",
    ]);
    let validated = CliOutput::from_assert(&cmd.assert().success());
    assert_eq!(validated.get("candles"), Some("4320"));
    assert_eq!(validated.get("issues"), Some("0"));
}

on_each_backend!(
    live_trade_run_completes_an_entry_exit_round_trip_fully_offline,
    live_entry_rejected_with_a_binance_error_body_fails_the_run,
    a_live_run_that_fails_with_a_position_open_holds_it_and_says_so,
    a_live_run_whose_strategy_fails_with_a_position_open_holds_it_and_says_so,
    a_resumed_live_run_that_fails_at_its_first_request_warns_of_what_it_holds,
    a_dry_run_that_fails_with_a_position_open_warns_of_nothing_to_sell,
    a_live_run_that_fails_flat_warns_of_no_position,
    rate_limited_klines_surface_the_http_status_as_an_api_error,
    ack_only_order_response_aborts_the_entry_loudly,
    malformed_filters_degrade_loudly_and_the_run_still_completes,
    an_entry_size_below_the_minimum_notional_is_refused_after_the_rules_alone,
    monitor_status_reads_account_orders_and_trades_offline,
    offline_smoke_data_validate_runs_green_on_an_isolated_fresh_db,
    trade_close_refuses_a_run_recorded_for_another_symbol_before_any_request,
    trade_close_by_run_id_accepts_the_runs_symbol_in_any_case_at_any_interval,
    trade_close_with_yes_sells_the_position_and_journals_the_trade,
    trade_close_records_the_trade_warns_and_succeeds_where_the_store_refuses_the_sells_journal_row,
    trade_close_writes_the_closed_trade_before_the_sells_journal_row,
    close_position_warns_and_succeeds_where_the_store_refuses_its_sells_journal_row,
    trade_close_refuses_a_sell_the_markets_rules_refuse_before_sending_it,
    monitor_reports_by_run_id_the_run_a_newer_run_of_its_strategy_hides,
    monitor_refuses_a_run_id_of_another_market_or_of_no_run_before_any_request,
    a_report_with_no_run_named_shows_the_account_alone_and_says_how_to_name_one,
    trade_close_finds_a_run_by_its_strategys_entry_and_sells_what_it_holds,
    data_sync_packs_each_closed_day_into_a_segment_once,
    data_sync_pages_a_multi_day_window_of_minutes_and_stores_each_bar_once,
);
