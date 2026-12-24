//! A live run compared with its exchange (QUA-364), from the binary to its
//! store: a run killed as its order reaches the exchange, a run halted over
//! an order nobody journaled, a close beside a run that goes on, and what
//! `monitor status` says of where a run and its exchange stand. What each
//! difference comes to is held case by case in `tests/live_stream/drift.rs`.

use crate::account_stream::{filled, trades_of};
use crate::harness::{CliOutput, TestBed, offline_cmd, offline_std_cmd, on_each_backend};
use crate::mock_binance::{
    MockBinance, Push, Scenario, account_response, exchange_info_btcusdt, execution_reports,
    kline_row, my_trade_row, order_full_response, order_query_response,
};
use crate::offline::{
    CLOSE_RUN_ID, NEWER_RUN_ID, REPORTS, anchor_ms, journaled, moves, script_reports,
    seed_newer_dry_run, seed_open_live_run,
};
use crate::stand_in;
use quantforge::{
    BotRunState, ClosedTrade, ExchangeOrder, OrderStatus, PositionState, RunJournalStore,
    RunStatus, Side, SpotClientOrderId, SpotOrderLeg, TransitionSource, VenueOrderId,
    ms_to_rfc3339,
};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::process::{Child, Command, Output};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const RUN: &str = "e2e-drift-1";

const MINUTE: i64 = 60_000;

/// How long a step may take before the test fails instead of hanging.
const PATIENCE: Duration = Duration::from_secs(60);

fn decimal(text: &str) -> Decimal {
    text.parse().expect("a decimal")
}

/// The flags of a live run of a strategy that buys on the bars `long`
/// numbers, the third of which is the first after its warm-up, and which
/// polls once a second, `loops` times. One that polls once alone would come
/// to its next poll in an hour: while no stream is up its account is asked
/// for at that interval too, and a run slower than a second would then take
/// an answer scripted for what comes after it.
fn live_run(long: &[usize], loops: &str) -> Vec<String> {
    let poll_secs = match loops {
        "1" => "3600",
        _ => "1",
    };
    let mut flags: Vec<String> = [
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
        "--quote-order-qty",
        "100",
        "--run-id",
        RUN,
        "--poll-secs",
        poll_secs,
        "--max-loops",
        loops,
    ]
    .map(String::from)
    .to_vec();
    flags.extend(stand_in::strategy(long, &[]));
    flags
}

/// A market of three bars, the third of which the run decides on.
fn three_bars(scenario: &mut Scenario, anchor: i64) {
    scenario.klines_page(vec![
        kline_row(anchor, "10000.00000000"),
        kline_row(anchor + MINUTE, "10000.00000000"),
    ]);
    scenario.klines_page(vec![kline_row(anchor + 2 * MINUTE, "10000.00000000")]);
}

fn run_state(bed: &TestBed) -> BotRunState {
    let state = bed.store().load_run_state(RUN).expect("a read");
    state.expect("the run")
}

fn order_events(bed: &TestBed) -> Vec<ExchangeOrder> {
    let events = bed.store().list_order_events(RUN, 10);
    events.expect("the order events")
}

/// How many orders `mock` was sent.
fn orders_sent(mock: &MockBinance) -> usize {
    let requests = mock.requests().into_iter();
    requests
        .filter(|request| request.method == "POST" && request.path == "/api/v3/order")
        .count()
}

/// The report `monitor status` prints of run `run_id`, from its
/// reconciliation up to the account's balances.
fn reconciliation(report: &Output) -> String {
    assert_eq!(report.status.code(), Some(0), "{report:?}");
    let stdout = String::from_utf8_lossy(&report.stdout).into_owned();
    let (_, told) = stdout
        .split_once("\nreconciliation: ")
        .unwrap_or_else(|| panic!("no reconciliation in {stdout}"));
    let (told, _) = told.split_once("balances:\n").expect("the balances");
    told.trim_end().to_string()
}

fn status(bed: &TestBed, mock: &MockBinance, run_id: &str) -> Output {
    let mut cmd = offline_cmd(bed, mock);
    cmd.args(["monitor", "status", "--symbol", "BTCUSDT"])
        .args(["--run-id", run_id]);
    cmd.output().expect("a report")
}

/// When the run was last compared with its exchange.
fn compared_at(bed: &TestBed) -> String {
    let kind = quantforge::AccountEventKind::Reconciliation;
    let rows = bed.store().list_account_events(RUN, kind, 1);
    ms_to_rfc3339(rows.expect("the account log")[0].recorded_at_ms)
}

/// A command that keeps running, killed where a test ends before it does.
pub(crate) struct Running(Child);

impl Running {
    pub(crate) fn start(mut command: Command) -> Self {
        Self(command.spawn().expect("the command starts"))
    }

    pub(crate) fn kill(&mut self) {
        self.0.kill().expect("killed");
        self.0.wait().expect("its end");
    }

    /// Waits for it to end, and answers how it did and what it wrote to its
    /// standard error.
    fn ended(mut self) -> (Option<i32>, String) {
        let deadline = Instant::now() + PATIENCE;
        let ended = loop {
            if let Some(ended) = self.0.try_wait().expect("its status") {
                break ended;
            }
            assert!(Instant::now() < deadline, "the command did not end");
            std::thread::sleep(Duration::from_millis(50));
        };
        let mut said = String::new();
        let mut stderr = self.0.stderr.take().expect("its stderr");
        std::io::Read::read_to_string(&mut stderr, &mut said).expect("what it said");
        (ended.code(), said)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(crate) fn wait_until(what: &str, holds: impl Fn() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !holds() {
        assert!(Instant::now() < deadline, "{what} in {PATIENCE:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

// The run is killed as its entry's request reaches the exchange, which fills
// it: the store holds the request, and nothing of what came of it. Started
// again, the run finds the order by its client ID, holds what it bought, and
// sends no second one on the bar it decides on again.
fn a_run_killed_as_its_entry_fills_is_resumed_holding_it_and_sends_no_second_order(bed: &TestBed) {
    let anchor = anchor_ms();
    let entry = SpotClientOrderId::new(
        SpotOrderLeg::Entry,
        RUN,
        u64::try_from(anchor + 2 * MINUTE).expect("a bar's time"),
    );
    let mut scenario = Scenario::new();
    three_bars(&mut scenario, anchor);
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.order_response(filled());
    let running: Arc<Mutex<Option<Running>>> = Arc::default();
    let killed = Arc::clone(&running);
    scenario.on_request("POST", "/api/v3/order", move || {
        if let Some(mut run) = killed.lock().expect("the run").take() {
            run.kill();
        }
    });
    // What the run asks as it starts again: the order, its fills, and then
    // what the account holds beside the position they left.
    scenario.exchange_info(exchange_info_btcusdt());
    let mut found = order_query_response("BUY", 1_001, "0.01000000");
    found["clientOrderId"] = json!(entry.as_str());
    scenario.order_query_response(found);
    scenario.my_trades(trades_of(&filled()));
    scenario.account(account_response("BTC", "0.00999000"));
    scenario.my_trades(trades_of(&filled()));
    script_reports(&mut scenario, 1, "0.00999000");
    let mock = MockBinance::start(scenario);

    let mut command = offline_std_cmd(bed, &mock, "error");
    command.args(live_run(&[3], "1"));
    {
        // Held before the run starts: its order waits here for the run it
        // is to kill, however late this thread puts it there.
        let mut slot = running.lock().expect("the run");
        *slot = Some(Running::start(command));
    }
    wait_until("the entry was not sent", || orders_sent(&mock) == 1);
    wait_until("the run was not killed", || {
        running.lock().expect("the run").is_none()
    });
    let left = run_state(bed);
    assert_eq!(left.status, RunStatus::Running, "the run was not cut off");
    assert_eq!(left.position.qty, Decimal::ZERO);
    let rows = |id: &SpotClientOrderId| {
        let rows = bed.store().list_order_transitions(&journaled(id.as_str()));
        moves(&rows.expect("the order journal"))
    };
    let requested = (None, OrderStatus::PendingNew, TransitionSource::Request);
    assert_eq!(rows(&entry), [requested]);
    assert_eq!(order_events(bed).len(), 0);

    let mut again = offline_cmd(bed, &mock);
    let resumed = again.args(live_run(&[3], "1")).assert().success();
    let resumed = CliOutput::from_assert(&resumed);
    assert_eq!(resumed.get("processed_bars"), Some("1"));
    assert_eq!(resumed.get("submitted_orders"), Some("0"));
    assert_eq!(orders_sent(&mock), 1, "a second order was sent");
    let state = run_state(bed);
    assert_eq!(state.status, RunStatus::Stopped);
    assert_eq!(state.position.qty, decimal("0.00999"));
    assert_eq!(state.position.entry_price, Some(decimal("10000")));
    assert_eq!(
        rows(&entry),
        [
            requested,
            (
                Some(OrderStatus::PendingNew),
                OrderStatus::Filled,
                TransitionSource::Query
            )
        ]
    );
    let events = order_events(bed);
    assert_eq!(events.len(), 1);
    assert!(events[0].fills.is_some(), "the fee is not recorded");

    assert_eq!(
        reconciliation(&status(bed, &mock, RUN)),
        format!(
            "in_step\nlast_reconciliation: start at={} drifts=1 halts=0\n  order_missing adopt: \
             BUY order {entry} (venue order 1001) executed 0.01000000 BTC, which the run's \
             position lacked",
            compared_at(bed)
        )
    );
}

/// A limit order somebody placed by other means, resting at the exchange.
fn resting(order_id: i64, client_order_id: &str) -> Value {
    json!({
        "symbol": "BTCUSDT",
        "orderId": order_id,
        "orderListId": -1,
        "clientOrderId": client_order_id,
        "price": "9000.00000000",
        "origQty": "0.01000000",
        "executedQty": "0.00000000",
        "cummulativeQuoteQty": "0.00000000",
        "status": "NEW",
        "timeInForce": "GTC",
        "type": "LIMIT",
        "side": "BUY",
        "time": 1_786_066_000_000_i64,
        "updateTime": 1_786_066_000_000_i64,
        "isWorking": true
    })
}

// An order rests on the run's market that the store holds nothing of. The
// run ends before its strategy is asked anything, naming the order and what
// can be done; once `monitor order-history` has the store hold it, the same
// command goes on.
fn a_live_run_halts_over_an_order_nobody_journaled_until_order_history_records_it(bed: &TestBed) {
    let open = || json!([resting(42, "web_1")]);
    let mut scenario = Scenario::new();
    three_bars(&mut scenario, anchor_ms());
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.open_orders(open());
    let report = |scenario: &mut Scenario| {
        scenario.exchange_info(exchange_info_btcusdt());
        scenario.account(account_response("BTC", "0.00000000"));
        scenario.open_orders(open());
        scenario.my_trades(json!([]));
    };
    report(&mut scenario);
    scenario.order_query_response(resting(42, "web_1"));
    report(&mut scenario);
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.open_orders(open());
    let mock = MockBinance::start(scenario);
    let run = || {
        let mut cmd = offline_cmd(bed, &mock);
        cmd.args(live_run(&[], "1"));
        cmd.output().expect("a run")
    };

    let halted = run();
    assert_eq!(halted.status.code(), Some(1), "{halted:?}");
    let differs = "BUY order web_1 (venue order 42) is open at the exchange, and the order \
                   journal does not hold it";
    let remedy = "cancel it with `monitor cancel-order --symbol BTCUSDT --order-id 42 --yes`, or \
                  have the journal hold it, as one to leave alone, with `monitor order-history \
                  --symbol BTCUSDT --order-id 42`";
    assert_eq!(
        String::from_utf8_lossy(&halted.stderr),
        format!(
            "Error: the run's journal and its exchange differ, and the run sends nothing over \
             that: {differs}: {remedy}\n"
        )
    );
    let state = run_state(bed);
    assert_eq!(state.status, RunStatus::Failed);
    assert_eq!(state.last_processed_open_time_ms, None);
    let last = format!(
        "last_reconciliation: start at={} drifts=1 halts=1\n  order_unknown halt: {differs}",
        compared_at(bed)
    );
    assert_eq!(
        reconciliation(&status(bed, &mock, RUN)),
        format!("drifts=1 halts=1\n  order_unknown halt: {differs}\n    remedy: {remedy}\n{last}")
    );

    let mut history = offline_cmd(bed, &mock);
    history
        .args(["monitor", "order-history", "--symbol", "BTCUSDT"])
        .args(["--order-id", "42"])
        .assert()
        .success();
    // The run has not been compared since.
    assert_eq!(
        reconciliation(&status(bed, &mock, RUN)),
        format!("in_step\n{last}")
    );
    let went_on = run();
    assert_eq!(went_on.status.code(), Some(0), "{went_on:?}");
    assert!(run_state(bed).last_processed_open_time_ms.is_some());
    assert_eq!(orders_sent(&mock), 0);
}

// `trade close` sells what a run holds while the run goes on: what it
// recorded stands, and the run, told of the sell by the stream, takes it off
// its position and ends, rather than enter again against its operator.
fn a_close_beside_a_run_that_goes_on_is_recorded_once_and_ends_the_run(bed: &TestBed) {
    let sold = || {
        order_full_response(
            "SELL",
            1_002,
            "0.00999000",
            "99.90000000",
            "10000.00000000",
            "0.09990000",
        )
    };
    let mut scenario = Scenario::new();
    three_bars(&mut scenario, anchor_ms());
    for _ in 0..3 {
        // The run's, the close's, and the run's as it is compared.
        scenario.exchange_info(exchange_info_btcusdt());
    }
    scenario.ws_api(|request, answer| {
        let events = execution_reports(request, answer).into_iter();
        events.map(Push::Event).collect()
    });
    // What the run reads as its stream opens; then the close; and then the
    // run, which holds its position still as it is compared.
    for btc in ["0.00000000", "0.00999000", "0.00000000"] {
        scenario.account(account_response("BTC", btc));
    }
    scenario.my_trades(json!([]));
    scenario.my_trades(trades_of(&sold()));
    scenario.order_response(filled());
    scenario.order_response(sold());
    let mut found = order_query_response("SELL", 1_002, "0.00999000");
    found["cummulativeQuoteQty"] = json!("99.90000000");
    scenario.order_query_response(found);
    scenario.my_trades(trades_of(&sold()));
    let mock = MockBinance::start(scenario);

    let mut command = offline_std_cmd(bed, &mock, "error");
    command.args(live_run(&[3], "60"));
    let run = Running::start(command);
    wait_until("the run did not enter", || {
        let state = bed.store().load_run_state(RUN).expect("a read");
        state.is_some_and(|state| state.position.is_open())
    });
    offline_cmd(bed, &mock)
        .args(["trade", "close", "--symbol", "BTCUSDT", "--run-id", RUN])
        .arg("--yes")
        .assert()
        .success();
    let (code, said) = run.ended();
    assert_eq!(code, Some(1), "{said}");
    assert!(
        said.contains(
            "a `trade close`, or another process that drives the run, sent it while the run \
             went on: start the run again once nothing else acts on it"
        ),
        "{said}"
    );
    assert_eq!(orders_sent(&mock), 2, "the entry and the close");
    let state = run_state(bed);
    assert_eq!(state.status, RunStatus::Failed);
    assert!(!state.position.is_open(), "the run took the close back");
    assert_eq!(order_events(bed).len(), 2);
    let trades = bed.store().list_closed_trades(RUN, 10);
    let trades = trades.expect("the closed trades");
    assert_eq!(trades.len(), 1);
    assert_eq!(trades[0].qty, decimal("0.00999"));
}

/// Has `trade close` sell what the seeded run holds, which has to succeed.
fn close(bed: &TestBed, mock: &MockBinance) {
    offline_cmd(bed, mock)
        .args(["trade", "close", "--symbol", "BTCUSDT", "--yes"])
        .args(["--run-id", CLOSE_RUN_ID])
        .assert()
        .success();
}

// The run beside a close has recorded what its sell left by the time the
// close has its answer: the order event and the closed trade are there once.
fn a_close_whose_sell_the_run_has_recorded_writes_it_no_second_time(bed: &TestBed) {
    let seeded = seed_open_live_run(bed);
    let sold = order_full_response(
        "SELL",
        1_002,
        "0.01000000",
        "110.00000000",
        "11000.00000000",
        "0.11000000",
    );
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.account(account_response("BTC", "0.01000000"));
    scenario.order_response(sold);
    // By the run's own clock, and with the fills it read from the account's
    // trades left out.
    let id = VenueOrderId::new("1002").expect("an order id");
    let event = ExchangeOrder {
        symbol: seeded.market.symbol.clone(),
        side: Side::Sell,
        order_type: "MARKET".to_string(),
        status: OrderStatus::Filled,
        order_id: Some(id.clone()),
        client_order_id: None,
        requested_qty: Some(decimal("0.01")),
        requested_quote_qty: None,
        executed_qty: Some(decimal("0.01")),
        cumulative_quote_qty: Some(decimal("110")),
        avg_price: None,
        transact_time_ms: None,
        fills: None,
        raw: Value::Null,
    };
    let trade = ClosedTrade {
        symbol: seeded.market.symbol.clone(),
        entry_time_ms: 1,
        exit_time_ms: 2,
        entry_price: decimal("10000"),
        exit_price: decimal("11000"),
        qty: decimal("0.01"),
        gross_quote_pnl: decimal("10"),
        entry_order_id: seeded.position.entry_order_id,
        exit_order_id: Some(id),
    };
    let store = bed.store();
    let written = (event.clone(), trade.clone());
    scenario.on_request("POST", "/api/v3/order", move || {
        let (event, trade) = &written;
        let appended = store.append_order_event(CLOSE_RUN_ID, event);
        appended.expect("the run's event");
        let appended = store.append_closed_trade(CLOSE_RUN_ID, trade);
        appended.expect("the run's trade");
    });
    let mock = MockBinance::start(scenario);

    close(bed, &mock);
    assert_eq!(orders_sent(&mock), 1);
    let events = bed.store().list_order_events(CLOSE_RUN_ID, 10);
    assert_eq!(events.expect("the order events"), [event]);
    let trades = bed.store().list_closed_trades(CLOSE_RUN_ID, 10);
    assert_eq!(trades.expect("the closed trades"), [trade]);
}

/// Has a close sell the 0.01 BTC the seeded run holds, which by the time the
/// sell is answered is recorded as `meanwhile` makes of it: the run goes on
/// beside the close. Answers the run as it recorded itself and as the close
/// left it, and what the close said.
fn closed_beside(
    bed: &TestBed,
    meanwhile: impl FnOnce(&mut BotRunState),
) -> (BotRunState, BotRunState, String) {
    let mut recorded = seed_open_live_run(bed);
    recorded.updated_at_ms += 1;
    meanwhile(&mut recorded);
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
    let (store, run) = (bed.store(), recorded.clone());
    scenario.on_request("POST", "/api/v3/order", move || {
        store.save_run_state(&run).expect("the run's own record");
    });
    let mock = MockBinance::start(scenario);

    let mut command = offline_std_cmd(bed, &mock, "warn");
    command
        .args(["trade", "close", "--symbol", "BTCUSDT", "--yes"])
        .args(["--run-id", CLOSE_RUN_ID]);
    let closed = command.output().expect("a close");
    assert_eq!(closed.status.code(), Some(0), "{closed:?}");
    assert_eq!(orders_sent(&mock), 1);
    let events = bed.store().list_order_events(CLOSE_RUN_ID, 10);
    assert_eq!(events.expect("the order events").len(), 1);
    let left = bed.store().load_run_state(CLOSE_RUN_ID).expect("a read");
    (
        recorded,
        left.expect("the run"),
        String::from_utf8_lossy(&closed.stdout).into_owned(),
    )
}

fn closed_trades(bed: &TestBed) -> usize {
    let trades = bed.store().list_closed_trades(CLOSE_RUN_ID, 10);
    trades.expect("the closed trades").len()
}

// The run was told of the sell before the close had its answer, took it off
// its position and halted: that, and the bar it decided on last, stand, and
// what the sell closed is the run's to record, which knows it.
fn a_close_whose_sell_the_run_has_taken_leaves_the_runs_record_as_it_is(bed: &TestBed) {
    let (recorded, left, said) = closed_beside(bed, |run| {
        run.position = PositionState::flat();
        run.status = RunStatus::Failed;
        run.stopped_at_ms = Some(run.updated_at_ms);
        run.last_error = Some("the run's journal and its exchange differ".to_string());
        run.last_processed_open_time_ms = run.last_processed_open_time_ms.map(|at| at + MINUTE);
    });
    assert_eq!(left, recorded);
    assert_eq!(closed_trades(bed), 0);
    assert!(
        said.contains(
            "the run has recorded another position since this command read it, and that stands"
        ),
        "{said}"
    );
}

// The run has decided on another bar since the close read it, and does not
// know of the sell. The close takes that off its position, and leaves it the
// bar, on which it would otherwise decide once more.
fn a_close_of_a_run_that_has_gone_on_since_takes_its_sell_off_and_nothing_else(bed: &TestBed) {
    let (recorded, left, said) = closed_beside(bed, |run| {
        run.last_processed_open_time_ms = run.last_processed_open_time_ms.map(|at| at + MINUTE);
    });
    assert!(left.updated_at_ms > recorded.updated_at_ms);
    assert_eq!(left.stopped_at_ms, Some(left.updated_at_ms));
    let expected = BotRunState {
        position: PositionState::flat(),
        status: RunStatus::Stopped,
        stopped_at_ms: left.stopped_at_ms,
        updated_at_ms: left.updated_at_ms,
        ..recorded
    };
    assert_eq!(left, expected);
    assert_eq!(closed_trades(bed), 1);
    assert!(!said.contains("recorded another position"), "{said}");
}

// The run has failed since, for a reason of its own that is an operator's to
// read: the sell is off its position, and it has failed all the same.
fn a_close_of_a_run_that_has_failed_since_keeps_what_the_run_failed_with(bed: &TestBed) {
    let (recorded, left, _) = closed_beside(bed, |run| {
        run.status = RunStatus::Failed;
        run.stopped_at_ms = Some(run.updated_at_ms);
        run.last_error = Some("the exchange did not answer".to_string());
    });
    let expected = BotRunState {
        position: PositionState::flat(),
        updated_at_ms: left.updated_at_ms,
        ..recorded
    };
    assert_eq!(left, expected);
    assert_eq!(closed_trades(bed), 1);
}

// The account has 0.004 of the seeded run's 0.01 BTC. A close sells that
// much of it, and the rest stays in the run's record, over which the run
// would halt again: a report says so, with what is left to do about it.
fn a_close_sells_what_the_account_has_of_a_position_and_the_run_halts_over_the_rest(bed: &TestBed) {
    seed_open_live_run(bed);
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.account(account_response("BTC", "0.00400000"));
    scenario.order_response(order_full_response(
        "SELL",
        1_002,
        "0.00400000",
        "44.00000000",
        "11000.00000000",
        "0.04400000",
    ));
    script_reports(&mut scenario, 1, "0.00000000");
    let mock = MockBinance::start(scenario);

    close(bed, &mock);
    assert_eq!(orders_sent(&mock), 1);
    let state = bed.store().load_run_state(CLOSE_RUN_ID).expect("a read");
    assert_eq!(state.expect("the run").position.qty, decimal("0.006"));
    assert_eq!(
        reconciliation(&status(bed, &mock, CLOSE_RUN_ID)),
        format!(
            "drifts=1 halts=1\n  position_mismatch halt: the run's position is 0.00600000 BTC, but \
             the account holds 0.00000000 BTC free and 0.00000000 locked\n    remedy: see what \
             moved it with `monitor trades --symbol BTCUSDT`; then put it back, or sell what the \
             account still has of it with `trade close --symbol BTCUSDT --run-id {CLOSE_RUN_ID} \
             --yes` and start a new run, under another --run-id, since this one halts again over \
             the rest\nlast_reconciliation: none"
        )
    );
}

// The seeded run holds 0.01 BTC. Each report says where it and the exchange
// stand now, which is another thing than what it was last stopped for.
fn a_report_says_where_a_live_run_and_its_exchange_stand(bed: &TestBed) {
    seed_open_live_run(bed);
    let report = |scenario: Scenario, command: &[&str]| {
        let mock = MockBinance::start(scenario);
        let mut cmd = offline_cmd(bed, &mock);
        cmd.args(command)
            .args(["--symbol", "BTCUSDT", "--run-id", CLOSE_RUN_ID]);
        cmd.output().expect("a report")
    };
    for command in REPORTS {
        let mut scenario = Scenario::new();
        script_reports(&mut scenario, 1, "0.01000000");
        assert_eq!(
            reconciliation(&report(scenario, command)),
            "in_step\nlast_reconciliation: none",
            "{command:?}"
        );

        // Most of it was sold by hand, and another order rests.
        let mut scenario = Scenario::new();
        scenario.exchange_info(exchange_info_btcusdt());
        scenario.account(account_response("BTC", "0.00400000"));
        scenario.open_orders(json!([resting(42, "web_1")]));
        let sell = my_trade_row(9_002, 1_002, false);
        let sold_at = ms_to_rfc3339(sell["time"].as_i64().expect("a time"));
        scenario.my_trades(json!([my_trade_row(9_001, 1_001, true), sell]));
        scenario.order_query_response({
            let mut order = order_query_response("SELL", 1_002, "0.01000000");
            order["clientOrderId"] = json!("web_2");
            order
        });
        assert_eq!(
            reconciliation(&report(scenario, command)),
            format!(
                "drifts=3 halts=3
  order_unknown halt: BUY order web_1 (venue order 42) is open at the exchange, and the order \
                 journal does not hold it
    remedy: cancel it with `monitor cancel-order --symbol BTCUSDT --order-id 42 --yes`, or have \
                 the journal hold it, as one to leave alone, with `monitor order-history \
                 --symbol BTCUSDT --order-id 42`
  position_mismatch halt: the run's position is 0.01 BTC, but the account holds 0.00400000 BTC \
                 free and 0.00000000 locked
    remedy: see what moved it with `monitor trades --symbol BTCUSDT`; then put it back, or sell \
                 what the account still has of it with `trade close --symbol BTCUSDT --run-id \
                 {CLOSE_RUN_ID} --yes` and start a new run, under another --run-id, since this one \
                 halts again over the rest
  order_unknown halt: SELL order web_2 (venue order 1002) sold 0.01000000 BTC at {sold_at}, \
                 since the run's entry, and the order journal does not hold it: what it sold may \
                 be the run's
    remedy: where it was not, have the journal hold it with `monitor order-history --symbol \
                 BTCUSDT --order-id 1002`, and start the run again; where it was, start a new \
                 run, under another --run-id, with nothing held
last_reconciliation: none"
            ),
            "{command:?}"
        );
    }

    // The exchange does not say what the sell was: the rest is reported.
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.account(account_response("BTC", "0.01000000"));
    scenario.open_orders(json!([]));
    scenario.my_trades(json!([my_trade_row(9_002, 1_002, false)]));
    let told = reconciliation(&report(scenario, REPORTS[0]));
    assert!(told.starts_with("unknown reason=\""), "{told}");
    assert!(
        told.contains("unscripted mock endpoint: GET /api/v3/order"),
        "{told}"
    );
}

fn a_report_compares_no_dry_run_and_no_run_of_another_key(bed: &TestBed) {
    seed_open_live_run(bed);
    seed_newer_dry_run(bed);
    let mut scenario = Scenario::new();
    script_reports(&mut scenario, 2, "0.00000000");
    let mock = MockBinance::start(scenario);
    assert_eq!(
        reconciliation(&status(bed, &mock, NEWER_RUN_ID)),
        "none\nlast_reconciliation: none"
    );
    let mut cmd = offline_cmd(bed, &mock);
    cmd.env("QF_API_KEY", "another-key-of-the-tests")
        .args(["monitor", "status", "--symbol", "BTCUSDT"])
        .args(["--run-id", CLOSE_RUN_ID]);
    let told = reconciliation(&cmd.output().expect("a report"));
    assert!(told.starts_with("unknown reason=\""), "{told}");
    assert!(told.ends_with("\nlast_reconciliation: none"), "{told}");
}

on_each_backend!(
    a_run_killed_as_its_entry_fills_is_resumed_holding_it_and_sends_no_second_order,
    a_live_run_halts_over_an_order_nobody_journaled_until_order_history_records_it,
    a_close_beside_a_run_that_goes_on_is_recorded_once_and_ends_the_run,
    a_close_whose_sell_the_run_has_recorded_writes_it_no_second_time,
    a_close_whose_sell_the_run_has_taken_leaves_the_runs_record_as_it_is,
    a_close_of_a_run_that_has_gone_on_since_takes_its_sell_off_and_nothing_else,
    a_close_of_a_run_that_has_failed_since_keeps_what_the_run_failed_with,
    a_close_sells_what_the_account_has_of_a_position_and_the_run_halts_over_the_rest,
    a_report_says_where_a_live_run_and_its_exchange_stand,
    a_report_compares_no_dry_run_and_no_run_of_another_key,
);
