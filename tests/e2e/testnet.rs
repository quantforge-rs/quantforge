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
//! The two tests that place orders are gated by
//! [`crate::harness::skip_unless_testnet_orders!`] as well: they run only
//! where `QUANTFORGE_TEST_TESTNET_ORDERS=1` is set beside the keys. One has
//! a limit order placed, looked up, replaced and cancelled, each state of
//! it in the order journal; the other a live run's market order filled, and
//! its fills logged as the account's stream brings them, before the run
//! polls again.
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
};
use crate::stand_in;
use quantforge::{
    AccountEvent, AccountEventKind, AccountFeed, ExchangeId, OrderIdentity, RunJournalStore,
    TransitionSource, ms_to_rfc3339,
};
use rust_decimal::Decimal;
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
    let mut first_fill_ms = i64::MAX;
    for row in log(AccountEventKind::Fill) {
        let AccountEvent::Fill { source, trade } = row.event else {
            panic!("a row of another kind");
        };
        assert_eq!(source, TransitionSource::Stream, "a fill was read back");
        assert_eq!(Some(&trade.order_id), entry.order_id.as_ref());
        assert!(
            row.recorded_at_ms < next_poll_ms,
            "a fill was logged no sooner than the next poll"
        );
        filled += trade.qty;
        first_fill_ms = first_fill_ms.min(trade.time_ms);
    }
    assert_eq!(Some(filled), entry.executed_qty, "a fill is missing");
    // The exchange dates the balances a fill left no earlier than the fill:
    // the run's exit goes by such a report, and by none dated before.
    let left = log(AccountEventKind::Balances).into_iter().any(|row| {
        let source = match &row.event {
            AccountEvent::Balances { source, .. } => *source,
            _ => panic!("a row of another kind"),
        };
        source == TransitionSource::Stream && row.venue_time_ms >= Some(first_fill_ms)
    });
    assert!(
        left,
        "no balance the stream reported is dated from the entry's fills on"
    );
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
