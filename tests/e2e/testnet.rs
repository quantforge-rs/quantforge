//! Testnet tier: smoke against the real Binance Spot testnet.
//!
//! Gated by [`crate::harness::skip_unless_testnet!`]: without
//! `QF_API_KEY`/`QF_API_SECRET` in the test runner's
//! environment, each test returns early with a `SKIP (testnet tier)`
//! marker on stderr. The gate keys on credentials even for public
//! endpoints — exported testnet keys are the operator's opt-in to network
//! tests — and the signed read-only `monitor status` tests use them for
//! real, once passed as flags and once as env vars.
//!
//! The three tests that place orders are gated by
//! [`crate::harness::skip_unless_testnet_orders!`] as well: they run only
//! where `QUANTFORGE_TEST_TESTNET_ORDERS=1` is set beside the keys. One has
//! a limit order placed, looked up, replaced and cancelled, each state of
//! it in the order journal; one a live run's market order filled, and its
//! fills logged as the account's stream brings them, before the run polls
//! again; and one a live run killed with its position open, and started
//! again after orders were placed, cancelled and filled by hand. They take
//! turns ([`turn`]): a live run halts over an order open on its market that
//! its store does not hold, and each test has a store of its own.
//!
//! Every command carrying those keys runs through
//! [`crate::harness::assert_testnet_success`] rather than `.assert()`, so a
//! failure report can never print them.
//!
//! Fixtures use relative time windows only: testnet history is reset
//! periodically, so absolute dates would silently return zero candles.
//! Every command carries the harness's 30-second timeout because the HTTP
//! client has none of its own, or a longer one where it runs for longer.

use crate::harness::{
    CliOutput, TESTNET_BASE_URL, TestBed, TestnetEnv, assert_testnet_success, cli_cmd,
    skip_unless_testnet, skip_unless_testnet_orders, testnet_cmd, testnet_flag_cmd,
    testnet_std_cmd,
};
use crate::reconciliation::{Running, wait_until};
use crate::stand_in;
use quantforge::{
    AccountEvent, AccountEventKind, AccountFeed, ApiCredentials, CancelOrderRequest,
    ConnectorConfig, DriftAction, DriftClass, ExchangeConnectors, ExchangeError, ExchangeId,
    ExchangeOrder, LimitOrderRequest, MarketOrderRequest, OrderIdentity, OrderLifecycle,
    OrderSubject, PositionState, RunJournalStore, Side, SpotClientOrderId, SpotOrderLeg, Symbol,
    TimeInForce, TradingConnector, TransitionSource, VenueOrderId, ms_to_rfc3339, now_utc_ms,
};
use rust_decimal::Decimal;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

#[test]
fn testnet_smoke_bounded_sync_then_validate_reports_no_issues() {
    let testnet = skip_unless_testnet!();
    let bed = TestBed::new();

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64;
    let start = ms_to_rfc3339(now_ms - 5 * 60_000);
    let end = ms_to_rfc3339(now_ms);

    let mut sync = testnet_cmd(&bed, &testnet);
    sync.args([
        "data",
        "sync",
        "--symbol",
        "BTCUSDT",
        "--interval",
        "1m",
        "--start",
        &start,
        "--end",
        &end,
        "--limit",
        "5",
        "--max-loops",
        "1",
    ]);
    let output = CliOutput::parse(&assert_testnet_success(&mut sync).stdout);

    assert_eq!(output.get("iterations"), Some("1"));
    let written: u64 = output
        .get("written")
        .expect("written key")
        .parse()
        .expect("written count");
    assert!(written >= 1, "expected candles written, got {written}");
    let first_synced = output
        .get("first_synced_open_time")
        .expect("first synced key");
    assert_ne!(first_synced, "none");

    // Validation runs offline over the same bed's database.
    let mut validate = cli_cmd(&bed, "error");
    validate.args([
        "data",
        "validate",
        "--symbol",
        "BTCUSDT",
        "--interval",
        "1m",
    ]);
    let assert = validate.assert().success();

    let output = CliOutput::from_assert(&assert);
    assert_eq!(output.get("market"), Some("binance_spot BTCUSDT 1m"));
    assert_eq!(output.get("issues"), Some("0"));
}

// testnet_flag_cmd leaves the child environment without any QF_* value, so
// the flags are the only credential source.
#[test]
fn testnet_monitor_status_authenticates_with_credential_flags_and_an_empty_environment() {
    let testnet = skip_unless_testnet!();
    let bed = TestBed::new();

    let mut status = testnet_flag_cmd(&bed, &testnet);
    status.args(["monitor", "status", "--symbol", "BTCUSDT"]);
    let output = CliOutput::parse(&assert_testnet_success(&mut status).stdout);

    assert_eq!(output.get("symbol"), Some("BTCUSDT"));
    assert_eq!(output.get("latest_run_id"), None, "no run was named");
    assert!(output.get("open_orders").is_some(), "missing open_orders");
}

#[test]
fn testnet_monitor_status_authenticates_with_env_credentials() {
    let testnet = skip_unless_testnet!();
    let bed = TestBed::new();

    let mut status = testnet_cmd(&bed, &testnet);
    status
        .args(["monitor", "status", "--symbol", "BTCUSDT"])
        .args(stand_in::NAMED);
    let output = CliOutput::parse(&assert_testnet_success(&mut status).stdout);

    assert_eq!(output.get("symbol"), Some("BTCUSDT"));
    assert_eq!(output.get("latest_run_id"), Some("none"));
    assert!(output.get("open_orders").is_some(), "missing open_orders");
}

// Places orders: a buy worth about 20 USDT, resting at four fifths of the
// last close where it cannot fill, looked up by its client order ID and
// among the open orders, replaced once through the venue's cancel-replace,
// and cancelled, the order journal holding each state each order passed
// through, once. A failure on the way cancels what it left resting.
#[test]
fn testnet_limit_order_is_placed_looked_up_replaced_and_cancelled_through_the_cli() {
    let testnet = skip_unless_testnet_orders!();
    let _turn = turn();
    let bed = TestBed::new();
    let mut bind = testnet_cmd(&bed, &testnet);
    bind.args(["store", "bind", "--environment", "testnet", "--yes"]);
    assert_testnet_success(&mut bind);

    let close = last_close();
    let price = share_of(close, Decimal::new(8, 1));
    let new_price = share_of(close, Decimal::new(75, 2));
    let quantity = Decimal::from(20)
        .checked_div(price)
        .expect("a quantity")
        .round_dp(5)
        .to_string();
    let (price, new_price) = (price.to_string(), new_price.to_string());
    let id = format!("qf-e2e-{}", quantforge::now_utc_ms());
    let place = [
        "monitor",
        "place-order",
        "--symbol",
        "BTCUSDT",
        "--side",
        "buy",
        "--quantity",
        &quantity,
        "--price",
        &price,
        "--client-order-id",
        &id,
        "--yes",
    ];
    let mut resting = Resting {
        bed: &bed,
        testnet: &testnet,
        orders: Vec::new(),
    };

    let placed = run(&bed, &testnet, &place);
    let order = placed.get("order").expect("the order placed");
    let venue_id = field(order, "id").to_string();
    resting.orders.push(venue_id.clone());
    assert!(order.contains("status=NEW"), "{order}");
    assert_eq!(placed.get("client_order_id"), Some(id.as_str()));
    let history = |flag: &str, order: &str| {
        let shown = run(
            &bed,
            &testnet,
            &[
                "monitor",
                "order-history",
                "--symbol",
                "BTCUSDT",
                flag,
                order,
            ],
        );
        shown
            .get_all("transition")
            .iter()
            .map(|row| moved(row))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        history("--client-order-id", &id),
        ["none -> PENDING_NEW", "PENDING_NEW -> NEW"]
    );

    // Looked up: by its client order ID, which a second command with the
    // same ID finds, shows and does not send again, failing since its own
    // terms were not sent, and among the open orders. Never `.assert()`:
    // its report prints the keys.
    let mut again = testnet_cmd(&bed, &testnet);
    again.args(place);
    let output = again.output().expect("run testnet command");
    let refusal = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(output.status.code(), Some(1), "{refusal}");
    assert!(
        refusal.contains(&format!(
            "nothing was sent, since {id} names the order shown above"
        )),
        "{refusal}"
    );
    let shown = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        shown.contains(&format!(
            "An order is already placed as {id}, so nothing was sent."
        )),
        "{shown}"
    );
    assert!(shown.contains(&format!("order: id={venue_id} ")), "{shown}");
    let mut open = testnet_cmd(&bed, &testnet);
    open.args(["monitor", "orders", "--symbol", "BTCUSDT"]);
    let listed = String::from_utf8_lossy(&assert_testnet_success(&mut open).stdout).into_owned();
    assert!(
        listed.contains(&format!("order: id={venue_id} ")),
        "{listed}"
    );

    let replaced = run(
        &bed,
        &testnet,
        &[
            "monitor",
            "replace-order",
            "--symbol",
            "BTCUSDT",
            "--client-order-id",
            &id,
            "--price",
            &new_price,
            "--quantity",
            &quantity,
            "--yes",
        ],
    );
    assert_eq!(replaced.get("replacement_state"), Some("accepted"));
    let new_order = replaced.get("new_order").expect("the new order");
    let new_id = field(new_order, "id").to_string();
    resting.orders.push(new_id.clone());
    assert!(new_order.contains("status=NEW"), "{new_order}");
    let original = replaced.get("original_order").expect("the order replaced");
    assert!(original.contains("status=CANCELED"), "{original}");
    assert_eq!(
        history("--client-order-id", &id),
        [
            "none -> PENDING_NEW",
            "PENDING_NEW -> NEW",
            "NEW -> CANCELED"
        ]
    );
    let status = run(
        &bed,
        &testnet,
        &["monitor", "status", "--symbol", "BTCUSDT"],
    );
    assert_eq!(status.get("open_replacements"), Some("0"));

    let cancelled = run(
        &bed,
        &testnet,
        &[
            "monitor",
            "cancel-order",
            "--symbol",
            "BTCUSDT",
            "--order-id",
            &new_id,
            "--yes",
        ],
    );
    let cancelled = cancelled.get("order").expect("the order cancelled");
    assert!(cancelled.contains("status=CANCELED"), "{cancelled}");
    resting.orders.clear();
    assert_eq!(
        history("--order-id", &new_id),
        ["none -> NEW", "NEW -> CANCELED"]
    );
}

// Places a market order: a buy of 20 USDT by a live run that enters as it
// starts, whose first poll follows at once and the next one twenty seconds
// later. The account's stream brings the order's fills, all of them, before
// that next poll. The position is sold again, as it is where the test fails.
#[test]
fn testnet_market_orders_fills_come_by_the_stream_before_the_next_poll() {
    let testnet = skip_unless_testnet_orders!();
    let _turn = turn();
    let bed = TestBed::new();
    let mut bind = testnet_cmd(&bed, &testnet);
    bind.args(["store", "bind", "--environment", "testnet", "--yes"]);
    assert_testnet_success(&mut bind);

    const POLL_SECS: i64 = 20;
    let run_id = format!("e2e-{}", quantforge::now_utc_ms());
    let mut held = Held {
        bed: &bed,
        testnet: &testnet,
        run_id: Some(run_id.clone()),
    };
    let mut live = testnet_cmd(&bed, &testnet);
    live.timeout(Duration::from_secs(90))
        .args(["trade", "run", "--symbol", "BTCUSDT", "--interval", "1m"])
        .args(["--mode", "live", "--yes", "--run-id", &run_id])
        .args(["--bootstrap-bars", "5", "--bootstrap-enter"])
        .args(["--quote-order-qty", "20", "--max-loops", "2"])
        .args(["--poll-secs", &POLL_SECS.to_string()])
        .args(stand_in::strategy(&[1, 2, 3, 4, 5, 6], &[]));
    let ran = CliOutput::parse(&assert_testnet_success(&mut live).stdout);
    assert_eq!(ran.get("submitted_orders"), Some("1"));

    let store = bed.store();
    let log = |kind| {
        store
            .list_account_events(&run_id, kind, 100)
            .expect("the account log")
    };
    let orders = store.list_order_events(&run_id, 10).expect("order events");
    let entry = orders.first().expect("the entry");
    let recorded = store.run_identity(&run_id).expect("the run's identity");
    let recorded = recorded.expect("a run");
    let moves = store
        .list_order_transitions(&OrderIdentity {
            exchange: ExchangeId::BinanceSpot,
            environment: recorded.environment,
            account: recorded.account,
            symbol: entry.symbol.clone(),
            client_order_id: entry.client_order_id.clone().expect("a client id"),
        })
        .expect("the order journal");
    // Before the entry went out, by the clock that dates the log's rows. The
    // run polled as it had entered, and again so long after it.
    let requested_ms = moves.first().expect("the request").recorded_at_ms;
    let next_poll_ms = requested_ms + POLL_SECS * 1_000;
    let mut filled = Decimal::ZERO;
    for row in log(AccountEventKind::Fill) {
        let AccountEvent::Fill { source, trade } = row.event else {
            panic!("a row of another kind");
        };
        // The log reaches back a minute before the run started, and so
        // takes what another test traded on the account just before.
        if Some(&trade.order_id) != entry.order_id.as_ref() {
            continue;
        }
        assert_eq!(source, TransitionSource::Stream, "a fill was read back");
        assert!(
            row.recorded_at_ms < next_poll_ms,
            "a fill was logged no sooner than the next poll"
        );
        filled += trade.qty;
    }
    assert_eq!(Some(filled), entry.executed_qty, "a fill is missing");
    let feeds: Vec<AccountEvent> = log(AccountEventKind::Feed)
        .into_iter()
        .rev()
        .map(|row| row.event)
        .collect();
    assert!(
        matches!(
            feeds.as_slice(),
            [
                AccountEvent::Feed(AccountFeed::Live { connection: 1, .. }),
                AccountEvent::Feed(AccountFeed::Ended),
            ]
        ),
        "{feeds:?}"
    );

    let closed = held.sell().expect("a position to sell");
    assert!(
        closed.status.success(),
        "the position was not sold: {}",
        String::from_utf8_lossy(&closed.stderr)
    );
}

// Places orders: a live run buys 20 USDT of BTCUSDT and is killed holding
// it. What is done by hand since, through the exchange's own API as somebody
// at its website would, is what the run finds as it starts again: an order
// of `monitor place-order` cancelled, which it records; an order resting that
// no store holds, which halts it until that is cancelled; and all it held
// sold, which halts it for good. A new run is then left as one killed between
// its entry's request and its record, with the entry filled: it holds what
// that bought as it starts again. What a run holds is sold as the test ends.
#[test]
fn testnet_what_was_done_by_hand_since_a_run_was_killed_is_settled_or_halts_it_at_its_start() {
    let testnet = skip_unless_testnet_orders!();
    let _turn = turn();
    let bed = TestBed::new();
    let mut bind = testnet_cmd(&bed, &testnet);
    bind.args(["store", "bind", "--environment", "testnet", "--yes"]);
    assert_testnet_success(&mut bind);
    let by_hand = ByHand::new(&testnet);
    let at = now_utc_ms();
    let run_id = format!("e2e-{at}");
    let mut held = Held {
        bed: &bed,
        testnet: &testnet,
        run_id: Some(run_id.clone()),
    };
    let mut resting = Resting {
        bed: &bed,
        testnet: &testnet,
        orders: Vec::new(),
    };
    let long = [1, 2, 3, 4, 5, 6];
    let start = |run_id: &str, long: &[usize]| {
        let mut again = testnet_cmd(&bed, &testnet);
        again
            .timeout(Duration::from_secs(60))
            .args(live_run(run_id, long, "1"));
        let output = again.output().expect("run testnet command");
        let said = String::from_utf8_lossy(&output.stderr).into_owned();
        (output.status.code(), said)
    };
    let went_on = (Some(0), String::new());
    let monitor = |args: &[&str]| run(&bed, &testnet, &[&["monitor"], args].concat());

    let mut command = testnet_std_cmd(&bed, &testnet);
    command.args(live_run(&run_id, &long, "60"));
    let mut running = Running::start(command);
    wait_until("the run did not enter", || {
        position(&bed, &run_id).is_some_and(|position| position.is_open())
    });
    running.kill();

    let close = last_close();
    let price = share_of(close, Decimal::new(8, 1));
    let quantity = Decimal::from(20)
        .checked_div(price)
        .expect("a quantity")
        .round_dp(5);
    let placed = monitor(&[
        "place-order",
        "--symbol",
        "BTCUSDT",
        "--side",
        "buy",
        "--quantity",
        &quantity.to_string(),
        "--price",
        &price.to_string(),
        "--yes",
    ]);
    let ours = field(placed.get("order").expect("the order placed"), "id").to_string();
    resting.orders.push(ours.clone());
    by_hand.cancels(&ours);
    resting.orders.clear();
    assert_eq!(start(&run_id, &long), went_on);
    assert_eq!(
        differed(&bed, &run_id),
        [(DriftClass::OrderMissing, DriftAction::Record, Some(ours))]
    );

    let theirs = by_hand.rests(&format!("web-{at}"), quantity, price);
    resting.orders.push(theirs.clone());
    let (code, said) = start(&run_id, &long);
    assert_eq!(code, Some(1), "{said}");
    assert!(
        said.contains("the order journal does not hold it"),
        "{said}"
    );
    let unknown = [(
        DriftClass::OrderUnknown,
        DriftAction::Halt,
        Some(theirs.clone()),
    )];
    assert_eq!(differed(&bed, &run_id), unknown);
    let status = ["status", "--symbol", "BTCUSDT", "--run-id"];
    let shown = monitor(&[&status[..], &[&run_id]].concat());
    assert_eq!(shown.get("reconciliation"), Some("drifts=1 halts=1"));
    let cancel = ["cancel-order", "--symbol", "BTCUSDT", "--yes", "--order-id"];
    monitor(&[&cancel[..], &[&theirs]].concat());
    resting.orders.clear();
    assert_eq!(start(&run_id, &long), went_on);
    assert_eq!(differed(&bed, &run_id), []);

    // The account may still hold more than the run does: the testnet gives
    // one some of each asset.
    let qty = position(&bed, &run_id).expect("the run").qty;
    let qty = qty.trunc_with_scale(5);
    let sold = by_hand.trades(&format!("web-{at}-sold"), Side::Sell, qty);
    held.run_id = None;
    let (code, said) = start(&run_id, &long);
    assert_eq!(code, Some(1), "{said}");
    let sold = (DriftClass::OrderUnknown, DriftAction::Halt, id_of(&sold));
    assert!(differed(&bed, &run_id).contains(&sold), "{said}");

    let run_id = format!("e2e-{at}-anew");
    assert_eq!(start(&run_id, &[]), went_on);
    let store = bed.store();
    let recorded = store.run_identity(&run_id).expect("the run's identity");
    let recorded = recorded.expect("a run");
    let minute = u64::try_from(at / 60_000 * 60_000).expect("a bar's time");
    let entry = SpotClientOrderId::new(SpotOrderLeg::Entry, &run_id, minute);
    let subject = OrderSubject {
        exchange: ExchangeId::BinanceSpot,
        environment: recorded.environment,
        account: recorded.account,
        symbol: btcusdt(),
        client_order_id: entry.as_str().to_string(),
        side: Side::Buy,
        order_type: "MARKET".to_string(),
        run_id: Some(run_id.clone()),
    };
    let (_, request) = OrderLifecycle::requested(subject, now_utc_ms() - 60_000);
    let request = store.append_order_transition(&request);
    request.expect("the request's row");
    let bought = by_hand.trades(entry.as_str(), Side::Buy, qty);
    held.run_id = Some(run_id.clone());
    let started = start(&run_id, &[]);
    let taken = position(&bed, &run_id).expect("the run");
    if taken.entry_order_id != bought.order_id {
        // The run does not hold it, so no close of the run would sell it.
        held.run_id = None;
        by_hand.trades(&format!("web-{at}-back"), Side::Sell, qty);
    }
    assert_eq!(started, went_on);
    assert_eq!(
        differed(&bed, &run_id),
        [(DriftClass::OrderMissing, DriftAction::Adopt, id_of(&bought))]
    );
    assert_eq!(taken.entry_order_id, bought.order_id);
    let shown = monitor(&[&status[..], &[&run_id]].concat());
    assert_eq!(shown.get("reconciliation"), Some("in_step"));
    let closed = held.sell().expect("a position to sell");
    assert!(
        closed.status.success(),
        "the position was not sold: {}",
        String::from_utf8_lossy(&closed.stderr)
    );
}

/// The flags of a live run that buys 20 USDT of BTCUSDT as it starts, where
/// its strategy is long from one of the bars `long` numbers, and polls once
/// a second, `loops` times.
fn live_run(run_id: &str, long: &[usize], loops: &str) -> Vec<String> {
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
        "--bootstrap-enter",
        "--quote-order-qty",
        "20",
        "--poll-secs",
        "1",
        "--run-id",
        run_id,
        "--max-loops",
        loops,
    ]
    .map(String::from)
    .to_vec();
    flags.extend(stand_in::strategy(long, &[]));
    flags
}

/// What run `run_id` holds, once it is recorded.
fn position(bed: &TestBed, run_id: &str) -> Option<PositionState> {
    let state = bed.store().load_run_state(run_id).expect("the run's state");
    state.map(|state| state.position)
}

/// Where run `run_id` and the exchange differed as they were last compared:
/// of which class, what was done, and the exchange's ID of the order.
fn differed(bed: &TestBed, run_id: &str) -> Vec<(DriftClass, DriftAction, Option<String>)> {
    let kind = AccountEventKind::Reconciliation;
    let rows = bed.store().list_account_events(run_id, kind, 1);
    let row = rows.expect("the account log").pop();
    let AccountEvent::Reconciliation(made) = row.expect("a comparison").event else {
        panic!("a row of another kind");
    };
    let drifts = made.drifts.into_iter();
    drifts
        .map(|drift| {
            let id = drift.order.and_then(|order| order.venue_order_id);
            (drift.class, drift.action, id.map(|id| id.to_string()))
        })
        .collect()
}

fn btcusdt() -> Symbol {
    Symbol::new("BTCUSDT").expect("a symbol")
}

/// The exchange's ID of `order`.
fn id_of(order: &ExchangeOrder) -> Option<String> {
    order.order_id.as_ref().map(ToString::to_string)
}

/// The turn of a test that places orders.
fn turn() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    crate::faults::takes_turns("testnet-orders");
    // One that failed has put its orders away too.
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Somebody who trades on the account beside QuantForge: what they send is
/// in no store.
struct ByHand {
    runtime: tokio::runtime::Runtime,
    connectors: ExchangeConnectors,
}

impl ByHand {
    fn new(testnet: &TestnetEnv) -> Self {
        let credentials = ApiCredentials {
            api_key: testnet.api_key.clone(),
            secret: testnet.api_secret.clone(),
        };
        let config = ConnectorConfig {
            base_url: url::Url::parse(TESTNET_BASE_URL).expect("the testnet url"),
            credentials: Some(credentials),
        };
        let connectors = quantforge::exchange::connect(ExchangeId::BinanceSpot, config);
        Self {
            runtime: tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime"),
            connectors: connectors.expect("connectors"),
        }
    }

    fn trading(&self) -> &dyn TradingConnector {
        self.connectors.signed().expect("signed connectors").trading
    }

    /// A limit buy placed as `client_order_id`, resting: the exchange's ID.
    fn rests(&self, client_order_id: &str, quantity: Decimal, price: Decimal) -> String {
        let request = LimitOrderRequest {
            symbol: btcusdt(),
            side: Side::Buy,
            quantity,
            price,
            time_in_force: TimeInForce::Gtc,
            new_client_order_id: Some(client_order_id.to_string()),
        };
        let placed = self
            .runtime
            .block_on(self.trading().submit_limit_order(&request));
        id_of(&answered(placed)).expect("an order id")
    }

    fn cancels(&self, order_id: &str) {
        let request = CancelOrderRequest {
            symbol: btcusdt(),
            order_id: Some(VenueOrderId::new(order_id).expect("an order id")),
            client_order_id: None,
        };
        answered(self.runtime.block_on(self.trading().cancel_order(&request)));
    }

    /// A market order for `quantity` BTC, filled.
    fn trades(&self, client_order_id: &str, side: Side, quantity: Decimal) -> ExchangeOrder {
        let request = MarketOrderRequest {
            symbol: btcusdt(),
            side,
            quantity: Some(quantity),
            quote_order_qty: None,
            new_client_order_id: Some(client_order_id.to_string()),
        };
        let traded = answered(
            self.runtime
                .block_on(self.trading().submit_market_order(&request)),
        );
        assert_eq!(traded.executed_qty, Some(quantity), "{}", traded.status);
        traded
    }
}

/// What the exchange answered an order sent by hand.
fn answered(answer: Result<ExchangeOrder, ExchangeError>) -> ExchangeOrder {
    answer.unwrap_or_else(|error| panic!("an order sent by hand: {error}"))
}

/// The run a test entered a position by, sold as the test ends, so that
/// none is left open on the testnet.
struct Held<'t> {
    bed: &'t TestBed,
    testnet: &'t TestnetEnv,
    run_id: Option<String>,
}

impl Held<'_> {
    /// Sells what the run holds, unless it was sold: a sale that fails is
    /// tried again as this is dropped. Never `.assert()`: its report prints
    /// the keys.
    fn sell(&mut self) -> Option<std::process::Output> {
        let run_id = self.run_id.as_ref()?;
        let mut close = testnet_cmd(self.bed, self.testnet);
        close
            .args(["trade", "close", "--symbol", "BTCUSDT"])
            .args(["--run-id", run_id, "--yes"]);
        let closed = close.output().ok()?;
        if closed.status.success() {
            self.run_id = None;
        }
        Some(closed)
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let _ = self.sell();
    }
}

/// A testnet command's output, the command run as [`assert_testnet_success`]
/// runs it.
fn run(bed: &TestBed, testnet: &TestnetEnv, args: &[&str]) -> CliOutput {
    let mut cmd = testnet_cmd(bed, testnet);
    cmd.args(args);
    CliOutput::parse(&assert_testnet_success(&mut cmd).stdout)
}

/// The testnet's last BTCUSDT close, read through the registry.
fn last_close() -> Decimal {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    runtime.block_on(async {
        let connectors = quantforge::exchange::connect(
            quantforge::ExchangeId::BinanceSpot,
            quantforge::ConnectorConfig {
                base_url: url::Url::parse(TESTNET_BASE_URL).expect("the testnet url"),
                credentials: None,
            },
        )
        .expect("connectors");
        let candles = connectors
            .market_data
            .fetch_klines(&quantforge::KlineRequest {
                symbol: quantforge::Symbol::new("BTCUSDT").expect("a symbol"),
                interval: quantforge::Interval::M1,
                start_time_ms: None,
                end_time_ms: None,
                limit: Some(1),
            })
            .await
            .expect("the latest candle");
        candles.last().expect("a candle").close
    })
}

/// `share` of `close`, on BTCUSDT's tick.
fn share_of(close: Decimal, share: Decimal) -> Decimal {
    close.checked_mul(share).expect("a price").round_dp(2)
}

/// The move a `transition:` line shows, `from -> to`, without its time.
fn moved(row: &str) -> String {
    let words: Vec<&str> = row.split_whitespace().collect();
    words.get(1..4).expect("a move").join(" ")
}

/// The value of `name=` in an `order:` line.
fn field<'l>(line: &'l str, name: &str) -> &'l str {
    let prefix = format!("{name}=");
    line.split_whitespace()
        .find_map(|token| token.strip_prefix(prefix.as_str()))
        .expect("the field")
}

/// The orders a test placed and has not cancelled yet: cancelled as it
/// fails, so none is left resting on the testnet.
struct Resting<'t> {
    bed: &'t TestBed,
    testnet: &'t TestnetEnv,
    orders: Vec<String>,
}

impl Drop for Resting<'_> {
    fn drop(&mut self) {
        for order_id in &self.orders {
            let mut cancel = testnet_cmd(self.bed, self.testnet);
            cancel.args([
                "monitor",
                "cancel-order",
                "--symbol",
                "BTCUSDT",
                "--order-id",
                order_id,
                "--yes",
            ]);
            // Never `.assert()`: its report prints the keys. An order
            // already cancelled answers an error, which is the point.
            let _ = cancel.output();
        }
    }
}
