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
//! The one test that places orders, a limit order placed, looked up,
//! replaced and cancelled, each state of it in the order journal, is gated
//! by [`crate::harness::skip_unless_testnet_orders!`] as well: it runs only
//! where `QUANTFORGE_TEST_TESTNET_ORDERS=1` is set beside the keys.
//!
//! Every command carrying those keys runs through
//! [`crate::harness::assert_testnet_success`] rather than `.assert()`, so a
//! failure report can never print them.
//!
//! Fixtures use relative time windows only: testnet history is reset
//! periodically, so absolute dates would silently return zero candles.
//! Every command carries the harness's 30-second timeout because the HTTP
//! client has none of its own.

use crate::harness::{
    CliOutput, TESTNET_BASE_URL, TestBed, TestnetEnv, assert_testnet_success, cli_cmd,
    skip_unless_testnet, skip_unless_testnet_orders, testnet_cmd, testnet_flag_cmd,
};
use crate::stand_in;
use quantforge::ms_to_rfc3339;
use rust_decimal::Decimal;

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
