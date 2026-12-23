//! `monitor place-order` and `monitor replace-order` against the mock
//! exchange: a limit order fitted to the market's rules, refused where the
//! account cannot fund it, and never placed twice under one client ID; a
//! resting order replaced through the venue's cancel-replace and recorded
//! as one operation of the store's ledger, a failed cancel that places
//! nothing, and an open replacement that `monitor status` lists and a
//! second command resumes without sending anything. Each order's states are
//! journaled as they come, and `monitor order-history` shows them: a limit
//! order that partially fills and is then cancelled, and one refused. A
//! placement or a cancel whose answer the store does not take into the
//! journal stands, and its command warns and succeeds.

use crate::harness::{FAKE_API_KEY, TestBed, offline_cmd, offline_cmd_with_log};
use crate::mock_binance::{
    CannedResponse, MockBinance, Scenario, exchange_info_btcusdt, order_cancel_answer,
};
use crate::offline::{journal_lacks_answer, journaled, moves, refuse_journal_rows};
use quantforge::model::execution::{
    Change, ExecutionScope, ExecutionUnit, NewOperation, OperationKind, OperationRecord,
    OrderRecord, OrderRef, Record, Replacement, Stored,
};
use quantforge::model::{Asset, InstrumentId};
use quantforge::{
    Environment, ExchangeId, ExecutionStore, KeyFingerprint, OrderLifecycle, OrderReport,
    OrderStatus, OrderSubject, RunJournalStore, Side, Symbol, TransitionSource, VenueAccountId,
    VenueOrderId,
};
use serde_json::{Value, json};

/// A limit order as Binance reports one, buying BTCUSDT.
fn limit_order(order_id: i64, client_order_id: &str, status: &str, executed_qty: &str) -> Value {
    json!({
        "symbol": "BTCUSDT",
        "orderId": order_id,
        "orderListId": -1,
        "clientOrderId": client_order_id,
        "transactTime": 1_786_066_000_000_i64,
        "price": "50000.00000000",
        "origQty": "0.00200000",
        "executedQty": executed_qty,
        "cummulativeQuoteQty": "0.00000000",
        "status": status,
        "timeInForce": "GTC",
        "type": "LIMIT",
        "side": "BUY",
        "workingTime": 1_786_066_000_000_i64,
        "fills": []
    })
}

/// An `account` envelope holding `usdt` free.
fn holding(usdt: &str) -> Value {
    json!({
        "makerCommission": 0,
        "takerCommission": 0,
        "canTrade": true,
        "balances": [
            { "asset": "BTC", "free": "0.00000000", "locked": "0.00000000" },
            { "asset": "USDT", "free": usdt, "locked": "0.00000000" }
        ]
    })
}

fn stdout_of(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The requests the mock served that would change something.
fn sent(mock: &MockBinance) -> Vec<String> {
    mock.requests()
        .into_iter()
        .filter(|request| request.method != "GET")
        .map(|request| format!("{} {}", request.method, request.path))
        .collect()
}

#[test]
fn place_order_without_yes_prints_the_order_fitted_to_the_rules_and_sends_nothing() {
    let bed = TestBed::new();
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    let mock = MockBinance::start(scenario);

    let output = offline_cmd(&bed, &mock)
        .args([
            "monitor",
            "place-order",
            "--symbol",
            "btcusdt",
            "--side",
            "buy",
            "--quantity",
            "0.001234567",
            "--price",
            "50000.019",
            "--time-in-force",
            "ioc",
        ])
        .output()
        .expect("the command runs");

    assert!(output.status.success(), "{}", stderr_of(&output));
    let stdout = stdout_of(&output);
    for line in [
        "symbol: BTCUSDT",
        "side: BUY",
        "type: LIMIT",
        "time_in_force: IOC",
        // On the market's tick and step, at their scale.
        "price: 50000.01000000",
        "quantity: 0.00123000",
        "No order sent. Re-run with --yes to place the limit order.",
    ] {
        assert!(
            stdout.lines().any(|held| held == line),
            "{line:?} in {stdout}"
        );
    }
    assert!(
        stdout.contains("client_order_id: qf-place-"),
        "the derived client ID is shown: {stdout}"
    );
    assert!(sent(&mock).is_empty(), "{:?}", mock.requests());
}

#[test]
fn place_order_refuses_a_balance_short_of_the_order_naming_what_it_needs_and_what_is_free() {
    let bed = TestBed::new();
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.account(holding("100.00000000"));
    let mock = MockBinance::start(scenario);

    let output = offline_cmd(&bed, &mock)
        .args([
            "monitor",
            "place-order",
            "--symbol",
            "BTCUSDT",
            "--side",
            "buy",
            "--quantity",
            "0.01",
            "--price",
            "50000",
            "--yes",
        ])
        .output()
        .expect("the command runs");

    assert_eq!(output.status.code(), Some(1), "{}", stdout_of(&output));
    assert!(
        stderr_of(&output).contains(
            "insufficient balance: the order needs 500 USDT, and the account holds 100 free; \
             nothing was sent"
        ),
        "{}",
        stderr_of(&output)
    );
    assert!(sent(&mock).is_empty(), "{:?}", mock.requests());
}

#[test]
fn place_order_sends_one_limit_order_with_its_time_in_force_price_quantity_and_client_id() {
    let bed = TestBed::new();
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    // The ID named is looked for first, and is not found.
    scenario.enqueue(
        "GET",
        "/api/v3/order",
        CannedResponse::api_error(400, -2013, "Order does not exist."),
    );
    scenario.account(holding("10000.00000000"));
    scenario.order_response(limit_order(7_001, "operator-order", "NEW", "0.00000000"));
    let mock = MockBinance::start(scenario);

    let output = offline_cmd(&bed, &mock)
        .args([
            "monitor",
            "place-order",
            "--symbol",
            "BTCUSDT",
            "--side",
            "buy",
            "--quantity",
            "0.002",
            "--price",
            "50000",
            "--time-in-force",
            "fok",
            "--client-order-id",
            "operator-order",
            "--yes",
        ])
        .output()
        .expect("the command runs");

    assert!(output.status.success(), "{}", stderr_of(&output));
    assert!(
        stdout_of(&output).contains("order: id=7001 client_id=Some(\"operator-order\")"),
        "{}",
        stdout_of(&output)
    );
    assert_eq!(sent(&mock), ["POST /api/v3/order"]);
    let posted = mock
        .requests()
        .into_iter()
        .find(|request| request.method == "POST")
        .expect("the order");
    for (name, value) in [
        ("side", "BUY"),
        ("type", "LIMIT"),
        ("timeInForce", "FOK"),
        ("quantity", "0.00200000"),
        ("price", "50000.00000000"),
        ("newClientOrderId", "operator-order"),
    ] {
        assert!(
            posted.has_param(name, value),
            "{name}={value} in {}",
            posted.query
        );
    }
}

// The rules are not read: a minimum raised since the first command placed
// the order cannot refuse the same command again.
#[test]
fn place_order_again_under_its_client_id_shows_that_order_before_any_rule_sends_nothing_and_fails()
{
    let bed = TestBed::new();
    let mut scenario = Scenario::new();
    scenario.order_query_response(limit_order(7_001, "operator-order", "NEW", "0.00000000"));
    let mock = MockBinance::start(scenario);

    let output = offline_cmd(&bed, &mock)
        .args([
            "monitor",
            "place-order",
            "--symbol",
            "BTCUSDT",
            "--side",
            "buy",
            "--quantity",
            "0.002",
            "--price",
            "50000",
            "--client-order-id",
            "operator-order",
            "--yes",
        ])
        .output()
        .expect("the command runs");

    // What it was asked to send was not sent: it fails, so that only an
    // order of its own reads as success.
    assert_eq!(output.status.code(), Some(1), "{}", stderr_of(&output));
    let stdout = stdout_of(&output);
    assert!(
        stdout.contains("An order is already placed as operator-order, so nothing was sent."),
        "{stdout}"
    );
    assert!(stdout.contains("order: id=7001"), "{stdout}");
    assert!(
        stderr_of(&output).contains(
            "nothing was sent, since operator-order names the order shown above: to place a new \
             one, give another --client-order-id"
        ),
        "{}",
        stderr_of(&output)
    );
    assert!(sent(&mock).is_empty(), "{:?}", mock.requests());
    assert!(
        mock.requests()
            .iter()
            .all(|request| request.path != "/api/v3/exchangeInfo"),
        "{:?}",
        mock.requests()
    );
}

/// A resting limit order as a lookup reports it, `status` with `executed`
/// of its 0.002 executed for `quote`.
fn looked_up(status: &str, executed: &str, quote: &str) -> Value {
    json!({
        "symbol": "BTCUSDT",
        "orderId": 7_002,
        "orderListId": -1,
        "clientOrderId": "lifecycle-order",
        "price": "50000.00000000",
        "origQty": "0.00200000",
        "executedQty": executed,
        "cummulativeQuoteQty": quote,
        "status": status,
        "timeInForce": "GTC",
        "type": "LIMIT",
        "side": "BUY",
        "time": 1_786_066_000_000_i64,
        "updateTime": 1_786_066_000_200_i64,
        "isWorking": true,
        "workingTime": 1_786_066_000_000_i64
    })
}

/// `monitor order-history` of `order`, named by `flag`.
fn order_history(
    bed: &TestBed,
    mock: &MockBinance,
    flag: &str,
    order: &str,
) -> std::process::Output {
    offline_cmd(bed, mock)
        .args([
            "monitor",
            "order-history",
            "--symbol",
            "BTCUSDT",
            flag,
            order,
        ])
        .output()
        .expect("the command runs")
}

/// The `transition:` lines of `stdout`, each without the time it was
/// recorded at, which the wall clock sets.
fn transitions(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|line| line.strip_prefix("transition: "))
        .map(|line| {
            let (at, rest) = line.split_once(' ').expect("a time, then the rest");
            assert!(at.ends_with('Z'), "a UTC time: {line}");
            rest.to_string()
        })
        .collect()
}

// The acceptance's sequence, offline: a limit order placed, found partly
// filled, cancelled by its exchange ID, and looked up once more. The journal
// holds each state once, with the totals and the average price exact, under
// the order's own client ID, which a cancel's answer carries beside its own.
#[test]
fn a_limit_order_that_partly_fills_and_is_cancelled_shows_each_state_it_passed_through_once() {
    let bed = TestBed::new();
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.enqueue(
        "GET",
        "/api/v3/order",
        CannedResponse::api_error(400, -2013, "Order does not exist."),
    );
    scenario.account(holding("10000.00000000"));
    scenario.order_response(limit_order(7_002, "lifecycle-order", "NEW", "0.00000000"));
    // 0.0005 at 50000 and 0.0003 at 49990: 0.0008 for 39.997, at 49996.25.
    scenario.order_query_response(looked_up("PARTIALLY_FILLED", "0.00080000", "39.99700000"));
    scenario.order_cancel_response(order_cancel_answer(
        7_002,
        "lifecycle-order",
        "0.00080000",
        "39.99700000",
    ));
    scenario.order_query_response(looked_up("CANCELED", "0.00080000", "39.99700000"));
    let mock = MockBinance::start(scenario);

    let placed = offline_cmd(&bed, &mock)
        .args([
            "monitor",
            "place-order",
            "--symbol",
            "BTCUSDT",
            "--side",
            "buy",
            "--quantity",
            "0.002",
            "--price",
            "50000",
            "--client-order-id",
            "lifecycle-order",
            "--yes",
        ])
        .output()
        .expect("the command runs");
    assert!(placed.status.success(), "{}", stderr_of(&placed));

    let partly = order_history(&bed, &mock, "--client-order-id", "lifecycle-order");
    assert!(partly.status.success(), "{}", stderr_of(&partly));
    assert!(
        stdout_of(&partly).contains("order: id=7002 client_id=Some(\"lifecycle-order\")"),
        "{}",
        stdout_of(&partly)
    );

    let cancelled = offline_cmd(&bed, &mock)
        .args([
            "monitor",
            "cancel-order",
            "--symbol",
            "BTCUSDT",
            "--order-id",
            "7002",
            "--yes",
        ])
        .output()
        .expect("the command runs");
    assert!(cancelled.status.success(), "{}", stderr_of(&cancelled));

    let last = order_history(&bed, &mock, "--order-id", "7002");
    assert!(last.status.success(), "{}", stderr_of(&last));
    let stdout = stdout_of(&last);
    assert!(
        stdout.lines().any(|line| line == "transitions: 4"),
        "{stdout}"
    );
    assert_eq!(
        transitions(&stdout),
        [
            "none -> PENDING_NEW id=n/a executed_qty=0 cumulative_quote_qty=n/a avg_price=n/a \
             source=request",
            "PENDING_NEW -> NEW id=7002 executed_qty=0.00000000 \
             cumulative_quote_qty=0.00000000 avg_price=n/a source=answer",
            "NEW -> PARTIALLY_FILLED id=7002 executed_qty=0.00080000 \
             cumulative_quote_qty=39.99700000 avg_price=49996.25 source=query",
            "PARTIALLY_FILLED -> CANCELED id=7002 executed_qty=0.00080000 \
             cumulative_quote_qty=39.99700000 avg_price=49996.25 source=answer",
        ]
    );

    let rows = bed
        .store()
        .list_order_transitions(&journaled("lifecycle-order"))
        .expect("the order journal");
    assert_eq!(rows.len(), 4, "each state once: {rows:?}");
    assert!(
        rows.iter().all(|row| row.subject.run_id.is_none()),
        "an operator's order belongs to no run"
    );
    assert_eq!(rows[3].venue_time_ms, Some(1_786_066_000_500));
}

// An operator's order has two writers where a live run follows the account:
// the command that sent it, and the run, which may record the fill before
// the command has its answer. The answer's row then lands last, and the
// order stays filled: a lookup that finds it filled says nothing new.
#[test]
fn an_order_whose_late_answer_landed_after_its_fill_is_shown_filled_once() {
    let bed = TestBed::new();
    let mut scenario = Scenario::new();
    scenario.order_query_response(looked_up("FILLED", "0.00200000", "100.00000000"));
    let mock = MockBinance::start(scenario);

    let identity = journaled("lifecycle-order");
    let subject = OrderSubject {
        exchange: identity.exchange,
        environment: identity.environment,
        account: identity.account.clone(),
        run_id: None,
        symbol: identity.symbol.clone(),
        side: Side::Buy,
        order_type: "LIMIT".to_string(),
        client_order_id: identity.client_order_id.clone(),
    };
    let report = |status, executed: &str, quote: &str| OrderReport {
        status,
        venue_order_id: Some(VenueOrderId::new("7002").expect("an order id")),
        executed_qty: Some(executed.parse().expect("a quantity")),
        cumulative_quote_qty: Some(quote.parse().expect("an amount")),
        venue_time_ms: None,
    };
    let (mut command, sent) = OrderLifecycle::requested(subject, 1_786_066_000_000);
    let mut run = command.clone();
    let filled = run
        .apply(
            &report(OrderStatus::Filled, "0.00200000", "100.00000000"),
            TransitionSource::Stream,
            1_786_066_000_100,
        )
        .expect("a fill")
        .expect("a row");
    let answered = command
        .apply(
            &report(OrderStatus::New, "0.00000000", "0.00000000"),
            TransitionSource::Answer,
            1_786_066_000_200,
        )
        .expect("an answer")
        .expect("a row");
    let store = bed.store();
    for row in [&sent, &filled, &answered] {
        assert!(store.append_order_transition(row).expect("the journal"));
    }

    let shown = order_history(&bed, &mock, "--client-order-id", "lifecycle-order");
    assert!(shown.status.success(), "{}", stderr_of(&shown));
    assert_eq!(
        transitions(&stdout_of(&shown)),
        [
            "none -> PENDING_NEW id=n/a executed_qty=0 cumulative_quote_qty=n/a avg_price=n/a \
             source=request",
            "PENDING_NEW -> FILLED id=7002 executed_qty=0.00200000 \
             cumulative_quote_qty=100.00000000 avg_price=50000 source=stream",
            "PENDING_NEW -> NEW id=7002 executed_qty=0.00000000 \
             cumulative_quote_qty=0.00000000 avg_price=n/a source=answer",
        ]
    );
    assert_eq!(
        store
            .list_order_transitions(&identity)
            .expect("the order journal"),
        [sent, filled, answered]
    );
}

/// The warning a command printed that the order journal lacks the row of
/// order `id` moving to `status`, which names the lookup that records it.
fn warned_of_row(stdout: &str, status: &str, id: &str) {
    let warned = journal_lacks_answer(stdout);
    assert_eq!(warned.len(), 1, "{stdout}");
    for said in [
        format!("the store did not take the {status} row of order {id}"),
        format!("`monitor order-history --symbol BTCUSDT --client-order-id {id}`"),
    ] {
        assert!(warned[0].contains(&said), "{said}: {}", warned[0]);
    }
}

// The store refuses the order journal's row of the placed order's answer:
// the order stands, so the command warns of the row and still succeeds.
#[test]
fn place_order_warns_and_succeeds_where_the_store_refuses_its_answers_journal_row() {
    let bed = TestBed::new();
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.enqueue(
        "GET",
        "/api/v3/order",
        CannedResponse::api_error(400, -2013, "Order does not exist."),
    );
    scenario.account(holding("10000.00000000"));
    scenario.order_response(limit_order(7_003, "unjournaled-order", "NEW", "0.00000000"));
    let mock = MockBinance::start(scenario);
    RunJournalStore::init(&bed.store()).expect("the store's tables");
    refuse_journal_rows(&bed, "NEW");

    let output = offline_cmd_with_log(&bed, &mock, "warn")
        .env("NO_COLOR", "1")
        .args([
            "monitor",
            "place-order",
            "--symbol",
            "BTCUSDT",
            "--side",
            "buy",
            "--quantity",
            "0.002",
            "--price",
            "50000",
            "--client-order-id",
            "unjournaled-order",
            "--yes",
        ])
        .output()
        .expect("the command runs");

    let stdout = stdout_of(&output);
    assert!(output.status.success(), "{}{stdout}", stderr_of(&output));
    assert!(
        stdout.contains("order: id=7003 client_id=Some(\"unjournaled-order\")"),
        "{stdout}"
    );
    warned_of_row(&stdout, "NEW", "unjournaled-order");
    let rows = bed
        .store()
        .list_order_transitions(&journaled("unjournaled-order"))
        .expect("the order journal");
    assert_eq!(
        moves(&rows),
        vec![(None, OrderStatus::PendingNew, TransitionSource::Request)]
    );
}

// The store refuses the order journal's row of the cancel's answer: the
// cancel stands, so the command warns of the row and still succeeds.
#[test]
fn cancel_order_warns_and_succeeds_where_the_store_refuses_its_answers_journal_row() {
    let bed = TestBed::new();
    let mut scenario = Scenario::new();
    scenario.order_cancel_response(order_cancel_answer(
        7_004,
        "resting-order",
        "0.00000000",
        "0.00000000",
    ));
    let mock = MockBinance::start(scenario);
    RunJournalStore::init(&bed.store()).expect("the store's tables");
    refuse_journal_rows(&bed, "CANCELED");

    let output = offline_cmd_with_log(&bed, &mock, "warn")
        .env("NO_COLOR", "1")
        .args([
            "monitor",
            "cancel-order",
            "--symbol",
            "BTCUSDT",
            "--order-id",
            "7004",
            "--yes",
        ])
        .output()
        .expect("the command runs");

    let stdout = stdout_of(&output);
    assert!(output.status.success(), "{}{stdout}", stderr_of(&output));
    assert!(stdout.contains("order: id=7004 "), "{stdout}");
    warned_of_row(&stdout, "CANCELED", "resting-order");
    let rows = bed
        .store()
        .list_order_transitions(&journaled("resting-order"))
        .expect("the order journal");
    assert!(rows.is_empty(), "{rows:?}");
}

// The order journal cannot be read once the exchange has cancelled the
// order: the cancel stands, so the command warns and succeeds, and its
// warning names the lookup that records the cancel, which the store's own
// error cannot.
#[test]
fn cancel_order_whose_journal_cannot_be_read_warns_naming_the_lookup_and_succeeds() {
    let bed = TestBed::new();
    let mut scenario = Scenario::new();
    scenario.order_cancel_response(order_cancel_answer(
        7_005,
        "unread-order",
        "0.00000000",
        "0.00000000",
    ));
    let mock = MockBinance::start(scenario);
    RunJournalStore::init(&bed.store()).expect("the store's tables");
    bed.execute("ALTER TABLE order_transitions RENAME TO order_transitions_hidden;");

    let output = offline_cmd_with_log(&bed, &mock, "warn")
        .env("NO_COLOR", "1")
        .args([
            "monitor",
            "cancel-order",
            "--symbol",
            "BTCUSDT",
            "--order-id",
            "7005",
            "--yes",
        ])
        .output()
        .expect("the command runs");

    let stdout = stdout_of(&output);
    assert!(output.status.success(), "{}{stdout}", stderr_of(&output));
    assert!(stdout.contains("order: id=7005 "), "{stdout}");
    let warned = journal_lacks_answer(&stdout);
    assert_eq!(warned.len(), 1, "{stdout}");
    assert!(
        warned[0]
            .contains("`monitor order-history --symbol BTCUSDT --client-order-id unread-order`"),
        "{}",
        warned[0]
    );
}

// Binance refuses the order and keeps nothing of it: the journal keeps the
// refusal, in Binance's words, and shows it by the order's client ID.
#[test]
fn a_refused_limit_order_shows_its_refusal_word_for_word_though_the_exchange_holds_nothing_of_it() {
    let bed = TestBed::new();
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.enqueue(
        "GET",
        "/api/v3/order",
        CannedResponse::api_error(400, -2013, "Order does not exist."),
    );
    scenario.account(holding("10000.00000000"));
    scenario.enqueue(
        "POST",
        "/api/v3/order",
        CannedResponse::api_error(
            400,
            -2010,
            "Account has insufficient balance for requested action.",
        ),
    );
    scenario.enqueue(
        "GET",
        "/api/v3/order",
        CannedResponse::api_error(400, -2013, "Order does not exist."),
    );
    let mock = MockBinance::start(scenario);

    let placed = offline_cmd(&bed, &mock)
        .args([
            "monitor",
            "place-order",
            "--symbol",
            "BTCUSDT",
            "--side",
            "buy",
            "--quantity",
            "0.002",
            "--price",
            "50000",
            "--client-order-id",
            "refused-order",
            "--yes",
        ])
        .output()
        .expect("the command runs");
    assert_eq!(placed.status.code(), Some(1), "{}", stdout_of(&placed));
    assert!(
        stderr_of(&placed).contains(
            "the exchange refused order refused-order, which placed nothing: insufficient_balance \
             (code -2010): Account has insufficient balance for requested action."
        ),
        "{}",
        stderr_of(&placed)
    );

    let shown = order_history(&bed, &mock, "--client-order-id", "refused-order");
    assert!(shown.status.success(), "{}", stderr_of(&shown));
    let stdout = stdout_of(&shown);
    assert!(
        stdout.lines().any(|line| line
            == "order: unknown to the exchange (api error: code=Some(-2013) message=Order does \
                not exist.)"),
        "{stdout}"
    );
    assert_eq!(
        transitions(&stdout),
        [
            "none -> PENDING_NEW id=n/a executed_qty=0 cumulative_quote_qty=n/a avg_price=n/a \
             source=request",
            "PENDING_NEW -> REJECTED id=n/a executed_qty=0 cumulative_quote_qty=n/a \
             avg_price=n/a source=answer rejection=\"insufficient_balance (code -2010): Account \
             has insufficient balance for requested action.\"",
        ]
    );
    let rows = bed
        .store()
        .list_order_transitions(&journaled("refused-order"))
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
}

// An order no command of this store sent, and the exchange does not know:
// nothing to show, and the command says where it looked.
#[test]
fn order_history_of_an_order_neither_the_exchange_nor_the_store_holds_fails_saying_so() {
    let bed = TestBed::new();
    let mut scenario = Scenario::new();
    scenario.enqueue(
        "GET",
        "/api/v3/order",
        CannedResponse::api_error(400, -2013, "Order does not exist."),
    );
    let mock = MockBinance::start(scenario);

    let output = order_history(&bed, &mock, "--client-order-id", "nobodys-order");
    assert_eq!(output.status.code(), Some(1), "{}", stdout_of(&output));
    assert!(
        stderr_of(&output).contains(
            "the exchange knows no order nobodys-order on BTCUSDT (api error: code=Some(-2013) \
             message=Order does not exist.), and the store holds none"
        ),
        "{}",
        stderr_of(&output)
    );
}

#[test]
fn replace_order_refuses_a_store_bound_to_no_environment_before_any_request() {
    let bed = TestBed::new();
    let mock = MockBinance::start(Scenario::new());

    let output = offline_cmd(&bed, &mock)
        .args([
            "monitor",
            "replace-order",
            "--symbol",
            "BTCUSDT",
            "--order-id",
            "7001",
            "--price",
            "49000",
            "--quantity",
            "0.002",
            "--yes",
        ])
        .output()
        .expect("the command runs");

    assert_eq!(output.status.code(), Some(1), "{}", stdout_of(&output));
    assert!(
        stderr_of(&output).contains("is bound to no environment yet; bind it with"),
        "{}",
        stderr_of(&output)
    );
    assert!(mock.requests().is_empty(), "{:?}", mock.requests());
}

/// Binds the bed's store to the testnet, as an operator does once.
fn bind_to_testnet(bed: &TestBed, mock: &MockBinance) {
    let output = offline_cmd(bed, mock)
        .args(["store", "bind", "--environment", "testnet", "--yes"])
        .output()
        .expect("the command runs");
    assert!(output.status.success(), "{}", stderr_of(&output));
}

fn replace_order(bed: &TestBed, mock: &MockBinance) -> std::process::Output {
    offline_cmd(bed, mock)
        .args([
            "monitor",
            "replace-order",
            "--symbol",
            "BTCUSDT",
            "--order-id",
            "7001",
            "--price",
            "49000",
            "--quantity",
            "0.002",
            "--yes",
        ])
        .output()
        .expect("the command runs")
}

#[test]
fn replace_order_replaces_a_resting_order_through_cancel_replace_and_records_it_accepted() {
    let bed = TestBed::new();
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.order_query_response(limit_order(7_001, "operator-order", "NEW", "0.00000000"));
    scenario.account(holding("10000.00000000"));
    scenario.enqueue(
        "POST",
        "/api/v3/order/cancelReplace",
        CannedResponse::json(json!({
            "cancelResult": "SUCCESS",
            "newOrderResult": "SUCCESS",
            "cancelResponse": limit_order(7_001, "operator-order", "CANCELED", "0.00000000"),
            "newOrderResponse": limit_order(7_002, "replacing", "NEW", "0.00000000"),
        })),
    );
    let mock = MockBinance::start(scenario);
    bind_to_testnet(&bed, &mock);

    let output = replace_order(&bed, &mock);

    assert!(output.status.success(), "{}", stderr_of(&output));
    let stdout = stdout_of(&output);
    for line in [
        "replaces: 7001",
        "operation_id: 1",
        "replacement_state: accepted",
    ] {
        assert!(
            stdout.lines().any(|held| held == line),
            "{line:?} in {stdout}"
        );
    }
    assert!(stdout.contains("replaced_by: 7002 (qf-repl-"), "{stdout}");
    assert!(stdout.contains("new_order: id=7002"), "{stdout}");
    assert_eq!(sent(&mock), ["POST /api/v3/order/cancelReplace"]);
    let posted = mock
        .requests()
        .into_iter()
        .find(|request| request.method == "POST")
        .expect("the cancel-replace");
    for (name, value) in [
        ("cancelReplaceMode", "STOP_ON_FAILURE"),
        ("cancelRestrictions", "ONLY_NEW"),
        ("cancelOrderId", "7001"),
        ("type", "LIMIT"),
        ("cancelOrigClientOrderId", "operator-order"),
        ("timeInForce", "GTC"),
        ("price", "49000.00000000"),
        ("quantity", "0.00200000"),
    ] {
        assert!(
            posted.has_param(name, value),
            "{name}={value} in {}",
            posted.query
        );
    }

    let store = bed.store();
    let operation = store
        .operation(quantforge::model::OperationId::new(1).expect("an id"))
        .expect("the store reads")
        .expect("the operation");
    let replacement = operation.record.replacement().expect("a replacement");
    assert_eq!(replacement.state().as_str(), "accepted");
    assert!(store.unsettled_replacements().expect("reads").is_empty());
}

#[test]
fn replace_order_whose_cancel_fails_places_nothing_and_fails_naming_its_state() {
    let bed = TestBed::new();
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.order_query_response(limit_order(7_001, "operator-order", "NEW", "0.00000000"));
    scenario.account(holding("10000.00000000"));
    scenario.enqueue(
        "POST",
        "/api/v3/order/cancelReplace",
        CannedResponse::body(
            400,
            &json!({
                "code": -2022,
                "msg": "Order cancel-replace failed.",
                "data": {
                    "cancelResult": "FAILURE",
                    "newOrderResult": "NOT_ATTEMPTED",
                    "cancelResponse": { "code": -2011, "msg": "Unknown order sent." },
                    "newOrderResponse": null
                }
            })
            .to_string(),
        ),
    );
    // Read again after the failed cancel: it filled in the meantime.
    scenario.order_query_response(limit_order(7_001, "operator-order", "FILLED", "0.00200000"));
    let mock = MockBinance::start(scenario);
    bind_to_testnet(&bed, &mock);

    let output = replace_order(&bed, &mock);

    assert_eq!(output.status.code(), Some(1), "{}", stdout_of(&output));
    let stdout = stdout_of(&output);
    assert!(
        stdout
            .lines()
            .any(|line| line == "replacement_state: rejected"),
        "{stdout}"
    );
    let stderr = stderr_of(&output);
    assert!(
        stderr.contains("the replacement is rejected: the cancel failed")
            && stderr.contains("so no new order was placed; the order is FILLED"),
        "{stderr}"
    );
    assert_eq!(sent(&mock), ["POST /api/v3/order/cancelReplace"]);
}

/// Records a replacement of order 7001, by the account `api_key` reaches,
/// that stopped before anything was sent for it, as a process that died
/// there leaves one.
fn seed_stopped_replacement(bed: &TestBed, api_key: &str) -> Stored<OperationRecord> {
    let account = VenueAccountId::KeyFingerprint(KeyFingerprint::of(api_key));
    let scope = ExecutionScope::of_account(ExchangeId::BinanceSpot, Environment::Testnet, account);
    let instrument = InstrumentId::new(
        ExchangeId::BinanceSpot,
        Symbol::new("BTCUSDT").expect("a symbol"),
        Asset::new("USDT").expect("an asset"),
    );
    let original =
        OrderRef::new(None, Some(VenueOrderId::new("7001").expect("an id"))).expect("an order");
    bed.store()
        .begin_operation(
            &NewOperation {
                scope,
                kind: OperationKind::SpotReplace,
                key: None,
                instrument,
                signal: None,
                cycle: None,
                replacement: Some(Replacement::of(original)),
            },
            1_786_066_000_000,
        )
        .expect("the operation")
}

/// Records a replacement of order 7001, by the bed's account, that named
/// its new order `new_order` and stopped before an answer came for it.
fn seed_named_replacement(bed: &TestBed, new_order: &str) {
    let operation = seed_stopped_replacement(bed, FAKE_API_KEY);
    let record = &operation.record;
    let replacement = record.replacement().expect("a replacement");
    let named = OrderRef::new(Some(new_order.to_string()), None).expect("its new order");
    let next = record
        .with_replacement(replacement.replaced_by(named))
        .expect("named");
    let order = OrderRecord::recorded(
        record.scope().clone(),
        record.id(),
        new_order,
        record.instrument().clone(),
        1_786_066_000_000,
    )
    .expect("its record");
    let unit = ExecutionUnit::at(1_786_066_000_000)
        .with(Change::replace(Record::Operation(next), operation.revision))
        .with(Change::new(Record::Order(order)));
    bed.store().commit(&unit).expect("committed");
}

/// What `monitor status` answers, scripted.
fn script_status(scenario: &mut Scenario) {
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.account(holding("10000.00000000"));
    scenario.open_orders(json!([]));
    scenario.my_trades(json!([]));
}

#[test]
fn status_lists_an_open_replacement_and_a_second_command_resumes_it_sending_nothing() {
    let bed = TestBed::new();
    let mut scenario = Scenario::new();
    script_status(&mut scenario);
    // The second command reads the rules, and asks nothing else.
    scenario.exchange_info(exchange_info_btcusdt());
    script_status(&mut scenario);
    let mock = MockBinance::start(scenario);
    bind_to_testnet(&bed, &mock);
    seed_stopped_replacement(&bed, FAKE_API_KEY);

    let status = offline_cmd(&bed, &mock)
        .args(["monitor", "status", "--symbol", "BTCUSDT"])
        .output()
        .expect("the command runs");
    assert!(status.status.success(), "{}", stderr_of(&status));
    let report = stdout_of(&status);
    assert!(
        report.ends_with(
            "open_replacements: 1\n  operation_id=1 state=pending replaces=7001 replaced_by=none\n"
        ),
        "{report}"
    );

    let again = replace_order(&bed, &mock);
    assert_eq!(again.status.code(), Some(1), "{}", stdout_of(&again));
    let stderr = stderr_of(&again);
    assert!(
        stderr.contains(
            "the replacement is rejected: operation 1 was already replacing this order, so it \
             was resumed and nothing new was sent; the replacement stopped before anything was \
             sent for it"
        ),
        "{stderr}"
    );
    assert!(sent(&mock).is_empty(), "{:?}", mock.requests());

    let after = offline_cmd(&bed, &mock)
        .args(["monitor", "status", "--symbol", "BTCUSDT"])
        .output()
        .expect("the command runs");
    assert!(
        stdout_of(&after).ends_with("open_replacements: 0\n"),
        "{}",
        stdout_of(&after)
    );
}

// Two accounts share the store: the report shows the replacements of the
// one its credentials reach, never the other's beside its balances.
#[test]
fn status_lists_the_open_replacements_of_its_own_account_alone() {
    let bed = TestBed::new();
    let mut scenario = Scenario::new();
    script_status(&mut scenario);
    let mock = MockBinance::start(scenario);
    bind_to_testnet(&bed, &mock);
    seed_stopped_replacement(&bed, "another-accounts-key");
    seed_stopped_replacement(&bed, FAKE_API_KEY);

    let status = offline_cmd(&bed, &mock)
        .args(["monitor", "status", "--symbol", "BTCUSDT"])
        .output()
        .expect("the command runs");
    assert!(status.status.success(), "{}", stderr_of(&status));
    let report = stdout_of(&status);
    assert!(
        report.ends_with(
            "open_replacements: 1\n  operation_id=2 state=pending replaces=7001 replaced_by=none\n"
        ),
        "{report}"
    );
}

// An earlier replacement of the order took effect: the command resumes it,
// sends nothing, and fails, since the terms it was given were never sent.
#[test]
fn replace_order_resuming_an_earlier_replacement_fails_though_that_one_took_effect() {
    let bed = TestBed::new();
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.order_query_response(limit_order(7_002, "qf-repl-seeded", "NEW", "0.00000000"));
    let mock = MockBinance::start(scenario);
    bind_to_testnet(&bed, &mock);
    seed_named_replacement(&bed, "qf-repl-seeded");

    let output = replace_order(&bed, &mock);
    assert_eq!(output.status.code(), Some(1), "{}", stdout_of(&output));
    let stdout = stdout_of(&output);
    assert!(
        stdout
            .lines()
            .any(|line| line == "replacement_state: accepted"),
        "{stdout}"
    );
    let stderr = stderr_of(&output);
    assert!(
        stderr.contains(
            "the replacement is accepted: operation 1 was already replacing this order, so it \
             was resumed and nothing new was sent"
        ),
        "{stderr}"
    );
    assert!(sent(&mock).is_empty(), "{:?}", mock.requests());
}
