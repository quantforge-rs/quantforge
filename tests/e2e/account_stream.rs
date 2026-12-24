//! A live run that follows its account by the exchange's stream (ALG-691),
//! from the binary to its store: the mock exchange serves the WebSocket API
//! beside its REST endpoints ([`Scenario::ws_api`]), the run subscribes with
//! a signed request, and its fills and balances come by the events pushed.
//! What the engine does with each event, to the second, is held by
//! `tests/live_stream/`; what the adapter makes of each frame, by its own
//! tests. Here the two are one process, with its credentials.

use crate::harness::{
    CliOutput, FAKE_API_KEY, FAKE_API_SECRET, TestBed, offline_cmd, offline_cmd_with_log,
    on_each_backend,
};
use crate::mock_binance::{
    MockBinance, Push, Scenario, account_position, account_response, exchange_info_btcusdt,
    execution_reports, kline_row, order_full_response,
};
use crate::offline::{CLOSE_RUN_ID, anchor_ms, seed_open_live_run};
use crate::stand_in;
use assert_cmd::Command;
use hmac::{Hmac, Mac};
use quantforge::{
    AccountEvent, AccountEventKind, AccountFeed, AccountRecord, AssetBalance, RunJournalStore,
    TransitionSource, now_utc_ms,
};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use sha2::Sha256;
use std::time::{Duration, Instant};

const RUN: &str = "e2e-stream-1";

fn decimal(text: &str) -> Decimal {
    text.parse().expect("a decimal")
}

/// A live run of a strategy that buys on the first bar after its warm-up,
/// which polls every `poll_secs`, `loops` times.
fn trade_run(
    bed: &TestBed,
    mock: &MockBinance,
    log_level: &str,
    poll_secs: &str,
    loops: &str,
) -> Command {
    let mut cmd = offline_cmd_with_log(bed, mock, log_level);
    cmd.env("NO_COLOR", "1")
        .args(["trade", "run", "--symbol", "BTCUSDT", "--interval", "1m"])
        .args(["--mode", "live", "--yes", "--bootstrap-bars", "5"])
        .args(["--quote-order-qty", "100", "--run-id", RUN])
        .args(["--poll-secs", poll_secs, "--max-loops", loops])
        .args(stand_in::strategy(&[3], &[]));
    cmd
}

/// A market whose third bar the run buys on, for `answer`.
fn an_entry(answer: Value) -> Scenario {
    let anchor = anchor_ms();
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.klines_page(vec![
        kline_row(anchor, "10000.00000000"),
        kline_row(anchor + 60_000, "10000.00000000"),
    ]);
    scenario.klines_page(vec![kline_row(anchor + 120_000, "10000.00000000")]);
    scenario.order_response(answer);
    scenario
}

/// The entry filled at once: 0.01 BTC for 100 USDT, less a fee of 0.00001.
pub(crate) fn filled() -> Value {
    order_full_response(
        "BUY",
        1_001,
        "0.01000000",
        "100.00000000",
        "10000.00000000",
        "0.00001000",
    )
}

/// The same entry filled in two trades.
fn filled_in_two() -> Value {
    let mut answer = filled();
    let fill = |qty: &str, fee: &str, id: i64| {
        json!({
            "price": "10000.00000000",
            "qty": qty,
            "commission": fee,
            "commissionAsset": "BTC",
            "tradeId": id
        })
    };
    answer["fills"] = json!([
        fill("0.00400000", "0.00000400", 100_100),
        fill("0.00600000", "0.00000600", 100_101),
    ]);
    answer
}

/// The account's trades as `myTrades` lists the fills of `answer`, made
/// now.
pub(crate) fn trades_of(answer: &Value) -> Value {
    let fills = answer["fills"].as_array().expect("the fills");
    fills
        .iter()
        .map(|fill| {
            let quote = decimal(fill["price"].as_str().expect("a price"))
                * decimal(fill["qty"].as_str().expect("a quantity"));
            json!({
                "symbol": "BTCUSDT",
                "id": fill["tradeId"],
                "orderId": answer["orderId"],
                "orderListId": -1,
                "price": fill["price"],
                "qty": fill["qty"],
                "quoteQty": quote.to_string(),
                "commission": fill["commission"],
                "commissionAsset": fill["commissionAsset"],
                "time": now_utc_ms(),
                "isBuyer": answer["side"] == "BUY",
                "isMaker": false,
                "isBestMatch": true
            })
        })
        .collect()
}

/// A scenario whose entry fills at once and is pushed whole, the balances
/// it left after it.
fn pushed_whole() -> Scenario {
    let mut scenario = an_entry(filled());
    // What the run reads as its stream opens.
    scenario.my_trades(json!([]));
    scenario.account(account_response("BTC", "0.00000000"));
    scenario.ws_api(|request, answer| {
        let mut events = execution_reports(request, answer);
        events.push(account_position(&[
            ("BTC", "0.00999000"),
            ("BNB", "0.00000000"),
            ("USDT", "9900.00000000"),
        ]));
        events.into_iter().map(Push::Event).collect()
    });
    scenario
}

/// The run's rows of `kind` in its account log, the oldest first.
fn log(bed: &TestBed, kind: AccountEventKind) -> Vec<AccountRecord> {
    let mut rows = bed
        .store()
        .list_account_events(RUN, kind, 100)
        .expect("the account log");
    rows.reverse();
    rows
}

/// Each fill the log holds: what brought it, its trade and its quantity.
fn fills(bed: &TestBed) -> Vec<(TransitionSource, String, Decimal)> {
    let rows = log(bed, AccountEventKind::Fill).into_iter();
    rows.map(|row| match row.event {
        AccountEvent::Fill { source, trade } => (source, trade.trade_id.to_string(), trade.qty),
        event => panic!("a row of another kind: {}", event.kind()),
    })
    .collect()
}

fn feeds(bed: &TestBed) -> Vec<AccountFeed> {
    let rows = log(bed, AccountEventKind::Feed).into_iter();
    rows.map(|row| match row.event {
        AccountEvent::Feed(feed) => feed,
        event => panic!("a row of another kind: {}", event.kind()),
    })
    .collect()
}

/// Whether `request` subscribes to the account behind the fake key, signed
/// with its secret: worked out here from what Binance documents, the
/// parameters sorted by name.
fn subscribes(request: &Value) -> bool {
    let params = &request["params"];
    let payload = format!(
        "apiKey={}&recvWindow={}&timestamp={}",
        params["apiKey"].as_str().expect("a key"),
        params["recvWindow"],
        params["timestamp"]
    );
    let mut mac = Hmac::<Sha256>::new_from_slice(FAKE_API_SECRET.as_bytes()).expect("a mac");
    mac.update(payload.as_bytes());
    request["method"] == "userDataStream.subscribe.signature"
        && params["apiKey"] == FAKE_API_KEY
        && params["signature"] == hex::encode(mac.finalize().into_bytes())
}

/// How often the mock was asked for `path`.
fn times_asked(mock: &MockBinance, path: &str) -> usize {
    let requests = mock.requests().into_iter();
    requests.filter(|request| request.path == path).count()
}

fn a_live_run_logs_its_fill_and_balances_as_the_stream_brings_them(bed: &TestBed) {
    let mock = MockBinance::start(pushed_whole());
    let started = Instant::now();
    // A poll is ten minutes off.
    trade_run(bed, &mock, "error", "600", "1")
        .assert()
        .success();
    assert!(started.elapsed() < Duration::from_secs(300));

    assert_eq!(
        fills(bed),
        [(
            TransitionSource::Stream,
            "100100".to_string(),
            decimal("0.01")
        )]
    );
    let balances: Vec<AccountEvent> = log(bed, AccountEventKind::Balances)
        .into_iter()
        .map(|row| row.event)
        .collect();
    let holding = |source, btc: &str, usdt: &str| AccountEvent::Balances {
        source,
        balances: [("BTC", btc), ("USDT", usdt)]
            .map(|(asset, free)| AssetBalance {
                asset: asset.to_string(),
                free: decimal(free),
                locked: Decimal::ZERO,
            })
            .to_vec(),
    };
    assert_eq!(
        balances,
        [
            holding(TransitionSource::Query, "0", "10000"),
            holding(TransitionSource::Stream, "0.00999", "9900"),
        ]
    );
    assert_eq!(
        feeds(bed),
        [
            AccountFeed::Live {
                connection: 1,
                subscription: "0".to_string(),
                orders: 0,
                fills: 0,
                complete: true,
            },
            AccountFeed::Ended,
        ]
    );

    // Subscribed once, signed, and with no listen key: the calls Binance
    // retired are not made.
    let asked = mock.ws_requests();
    assert_eq!(asked.len(), 1);
    assert!(subscribes(&asked[0]), "{}", asked[0]["method"]);
    let retired = mock
        .requests()
        .into_iter()
        .filter(|request| request.path.contains("userDataStream"))
        .count();
    assert_eq!(retired, 0);
    // Read once, as the stream opened, and not for the fill.
    assert_eq!(times_asked(&mock, "/api/v3/myTrades"), 1);

    // The report of the run shows both beside the exchange's own answer.
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.account(account_response("BTC", "0.00999000"));
    scenario.open_orders(json!([]));
    scenario.my_trades(json!([]));
    let mock = MockBinance::start(scenario);
    let status = offline_cmd(bed, &mock)
        .args(["monitor", "status", "--symbol", "BTCUSDT", "--run-id", RUN])
        .assert()
        .success();
    let output = CliOutput::from_assert(&status);
    let fed = output.get("account_feed").expect("the feed");
    assert!(fed.starts_with("ended since="), "{fed}");
    let known = output.get("run_balances").expect("the balances");
    assert!(known.starts_with("since="), "{known}");
    assert!(known.ends_with(" source=stream"), "{known}");
    let text = String::from_utf8_lossy(&status.get_output().stdout).into_owned();
    assert!(
        text.contains("\n  BTC free=0.00999000 locked=0.00000000\n  USDT free=9900.00000000"),
        "{text}"
    );
}

fn a_fill_a_dropped_stream_did_not_bring_is_read_back_by_the_next_connection(bed: &TestBed) {
    let answer = filled_in_two();
    let mut scenario = an_entry(answer.clone());
    scenario.my_trades(json!([]));
    for _ in 0..4 {
        scenario.my_trades(trades_of(&answer));
        scenario.account(account_response("BTC", "0.00999000"));
    }
    // The network goes between the entry's two fills.
    scenario.ws_api(|request, answer| {
        let mut events = execution_reports(request, answer);
        assert_eq!(events.len(), 3);
        events.truncate(2);
        let events = events.into_iter().map(Push::Event);
        events.chain([Push::Cut]).collect()
    });
    let mock = MockBinance::start(scenario);
    // Long enough for the next connection to be up: it opens within a
    // second, and reads the trades two seconds after the entry.
    trade_run(bed, &mock, "error", "2", "4").assert().success();

    assert_eq!(
        fills(bed),
        [
            (
                TransitionSource::Stream,
                "100100".to_string(),
                decimal("0.004")
            ),
            (
                TransitionSource::Query,
                "100101".to_string(),
                decimal("0.006")
            ),
        ]
    );
    let feeds = feeds(bed);
    assert!(
        matches!(
            feeds.as_slice(),
            [
                AccountFeed::Live { connection: 1, .. },
                AccountFeed::Polling { .. },
                AccountFeed::Live {
                    connection: 2,
                    complete: true,
                    ..
                },
                AccountFeed::Ended,
            ]
        ),
        "{feeds:?}"
    );
    // Each connection's subscription is signed anew.
    let asked = mock.ws_requests();
    assert_eq!(asked.len(), 2);
    assert!(asked.iter().all(subscribes));
    assert_ne!(asked[0]["id"], asked[1]["id"]);
    // The entry went out once, and its position is whole.
    let orders = times_asked(&mock, "/api/v3/order");
    assert_eq!(orders, 1);
    let state = bed
        .store()
        .load_run_state(RUN)
        .expect("the run's state")
        .expect("a run");
    assert_eq!(state.position.qty, decimal("0.00999"));
}

fn credentials_the_stream_is_refused_leave_the_run_polling_and_are_never_logged(bed: &TestBed) {
    let mut scenario = an_entry(filled());
    for _ in 0..4 {
        scenario.my_trades(trades_of(&filled()));
    }
    scenario.ws_api_refusing(
        100,
        401,
        -2015,
        &format!("Invalid API-key {FAKE_API_KEY}, IP, or permissions for action."),
    );
    let mock = MockBinance::start(scenario);
    let run = trade_run(bed, &mock, "warn", "1", "1").assert().success();
    let stdout = String::from_utf8_lossy(&run.get_output().stdout).into_owned();
    let warned: Vec<&str> = stdout
        .lines()
        .filter(|line| line.contains("the exchange's stream of the account is down"))
        .collect();
    assert_eq!(warned.len(), 1, "{stdout}");
    assert!(warned[0].contains("WARN"), "{}", warned[0]);
    assert!(
        warned[0].contains("IP, or permissions for action."),
        "{}",
        warned[0]
    );
    assert!(!stdout.contains(FAKE_API_KEY), "the log names the key");

    // The trades are read in the stream's place.
    assert_eq!(
        fills(bed),
        [(
            TransitionSource::Query,
            "100100".to_string(),
            decimal("0.01")
        )]
    );
    let feeds = feeds(bed);
    let [
        AccountFeed::Polling { reason, kind, code },
        AccountFeed::Ended,
    ] = feeds.as_slice()
    else {
        panic!("another feed: {feeds:?}");
    };
    assert_eq!(kind.as_deref(), Some("unauthorized"));
    assert_eq!(*code, Some(-2015));
    assert!(
        reason.contains("IP, or permissions for action."),
        "{reason}"
    );
    assert!(!reason.contains(FAKE_API_KEY), "the store holds the key");
}

/// What one `monitor status` asks the exchange.
fn a_status_report(scenario: &mut Scenario) {
    scenario.exchange_info(exchange_info_btcusdt());
    scenario.account(account_response("BTC", "0.01000000"));
    scenario.open_orders(json!([]));
    scenario.my_trades(json!([]));
}

fn monitor_status_says_what_feeds_a_run_and_since_when_its_log_may_lack_fills(bed: &TestBed) {
    let live = |connection, complete| AccountFeed::Live {
        connection,
        subscription: "0".to_string(),
        orders: 0,
        fills: 0,
        complete,
    };
    let since = "since=2024-01-01T00:03:00Z";
    // Each row a minute after the one before it, the last two of them the
    // run's end and its next session, whose stream is up at once.
    let feeds = [
        (None, "none", "none"),
        (
            Some(live(1, true)),
            "stream since=2024-01-01T00:02:00Z connection=1",
            "none",
        ),
        (
            Some(live(2, false)),
            "stream since=2024-01-01T00:03:00Z connection=2",
            since,
        ),
        (
            Some(AccountFeed::Polling {
                reason: "the exchange said \"no\"\nposition_qty: 7".to_string(),
                kind: None,
                code: None,
            }),
            "polling since=2024-01-01T00:04:00Z reason=\"the exchange said \\\"no\\\"\\nposition_qty: \
             7\"",
            since,
        ),
        (
            Some(AccountFeed::Ended),
            "ended since=2024-01-01T00:05:00Z",
            since,
        ),
        (
            Some(live(1, true)),
            "stream since=2024-01-01T00:06:00Z connection=1",
            since,
        ),
    ];
    let mut scenario = Scenario::new();
    for _ in &feeds {
        a_status_report(&mut scenario);
    }
    let mock = MockBinance::start(scenario);
    let run = seed_open_live_run(bed);
    let mut recorded_at_ms = run.updated_at_ms;
    for (feed, shown, gap) in feeds {
        if let Some(feed) = feed {
            recorded_at_ms += 60_000;
            let row =
                AccountRecord::new(CLOSE_RUN_ID, AccountEvent::Feed(feed), None, recorded_at_ms);
            bed.store().append_account_event(&row).expect("a row");
        }
        let status = offline_cmd(bed, &mock)
            .args(["monitor", "status", "--symbol", "BTCUSDT"])
            .args(["--run-id", CLOSE_RUN_ID])
            .assert()
            .success();
        let output = CliOutput::from_assert(&status);
        assert_eq!(output.get("account_feed"), Some(shown));
        assert_eq!(output.get("fill_gap"), Some(gap));
        assert_eq!(output.get("run_balances"), Some("none"));
        assert_eq!(output.get_all("position_qty"), ["0.01"]);
        assert_eq!(output.get("hint"), None);
    }
}

// Its stored balances stand beside the ones the exchange answers, which may
// be another account's.
fn monitor_status_says_so_where_a_run_was_recorded_under_another_api_key(bed: &TestBed) {
    let mut scenario = Scenario::new();
    a_status_report(&mut scenario);
    let mock = MockBinance::start(scenario);
    seed_open_live_run(bed);
    let status = offline_cmd(bed, &mock)
        .env("QF_API_KEY", "another-key-of-the-tests")
        .args(["monitor", "status", "--symbol", "BTCUSDT"])
        .args(["--run-id", CLOSE_RUN_ID])
        .assert()
        .success();
    let output = CliOutput::from_assert(&status);
    let hint = output.get("hint").expect("a hint");
    assert!(
        hint.starts_with("the run was recorded under another API key than this command's"),
        "{hint}"
    );
    assert_eq!(output.get("position_qty"), Some("0.01"));
}

// The library logs each frame it sends whole at trace level, and the one
// that subscribes carries the key and its signature: no level an operator
// asks for prints either, nor what signs a REST request.
#[test]
fn a_trace_of_everything_shows_no_credential_and_no_signature() {
    let bed = TestBed::new();
    let mock = MockBinance::start(pushed_whole());
    let run = trade_run(&bed, &mock, "trace", "600", "1")
        .assert()
        .success();
    let output = run.get_output();
    let printed = [&output.stdout, &output.stderr]
        .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
        .join("\n");
    // The rest of the trace is there.
    assert!(printed.contains("TRACE"), "nothing was traced");
    assert!(printed.contains("Client handshake done."));

    let asked = mock.ws_requests();
    let subscribed = asked[0]["params"]["signature"].as_str().expect("signed");
    assert_eq!(subscribed.len(), 64);
    let signed = mock.requests().into_iter();
    let signatures: Vec<String> = signed
        .filter_map(|request| request.param("signature").map(str::to_string))
        .chain([subscribed.to_string()])
        .collect();
    assert!(signatures.len() >= 4, "{} signatures", signatures.len());
    for signature in &signatures {
        assert!(!printed.contains(signature), "a signature was printed");
    }
    for credential in [FAKE_API_KEY, FAKE_API_SECRET] {
        assert!(!printed.contains(credential), "a credential was printed");
        let hex = hex::encode(credential);
        assert!(!printed.contains(&hex), "a credential was printed in hex");
    }
}

on_each_backend!(
    a_live_run_logs_its_fill_and_balances_as_the_stream_brings_them,
    a_fill_a_dropped_stream_did_not_bring_is_read_back_by_the_next_connection,
    credentials_the_stream_is_refused_leave_the_run_polling_and_are_never_logged,
    monitor_status_says_what_feeds_a_run_and_since_when_its_log_may_lack_fills,
    monitor_status_says_so_where_a_run_was_recorded_under_another_api_key,
);
