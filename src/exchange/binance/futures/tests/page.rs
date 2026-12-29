//! `docs/futures-venues.md` held to what the adapter is held to: its
//! endpoints, its limits, its changes and the day they were read, to the
//! transcription; what each line is asked, and at what weight, to the cases;
//! what it sends and asks of an order, and at what weight, to the cases of
//! its orders; what it sends and asks of a position's stop, to the cases of
//! its stops; where it is asked for its candles, and what a page of them
//! weighs, to the cases of its market data; and its lanes, to the shares
//! the transport gives each. A table sits between `<!-- begin: name -->` and
//! `<!-- end: name -->`.

use std::path::Path;

use super::super::super::transport::tests::{
    ENTRY_SHARE_PERCENT, MONITORING_SHARE_PERCENT, READ_SHARE_PERCENT,
};
use super::super::lookup::TRADES_PER_PAGE;
use super::{Row, documented};
use crate::exchange::Lane;

/// Which of a row's endpoints a line of the page's table gives.
type Endpoint = fn(&Row) -> &str;

pub(super) fn page() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("docs")
        .join("futures-venues.md");
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The rows of the page's table `name`, cell by cell, without its header. The
/// page is read by lines, which a Windows checkout ends with a carriage
/// return as well.
pub(super) fn table(name: &str) -> Vec<Vec<String>> {
    let page = page();
    let lines: Vec<&str> = page.lines().collect();
    let at = |edge: &str| {
        let marker = format!("<!-- {edge}: {name} -->");
        lines
            .iter()
            .position(|line| *line == marker)
            .unwrap_or_else(|| panic!("docs/futures-venues.md has no {marker}"))
    };
    let rows = lines[at("begin") + 1..at("end")].iter().skip(2);
    rows.map(|row| {
        let cells = row
            .strip_prefix("| ")
            .and_then(|row| row.strip_suffix(" |"))
            .unwrap_or_else(|| panic!("no row of {name}: {row}"));
        cells.split(" | ").map(str::to_string).collect()
    })
    .collect()
}

#[test]
fn the_page_lists_each_documented_endpoint_under_its_line_and_environment() {
    let documented = documented();
    let routes: [(&str, Endpoint); 5] = [
        ("REST", |row| &row.rest),
        ("Public streams", |row| &row.public_stream),
        ("Market streams", |row| &row.market_stream),
        ("Private streams", |row| &row.private_stream),
        ("Order WebSocket API", |row| &row.order_api),
    ];
    let mut expected = Vec::new();
    for (what, url) in routes {
        for environment in ["mainnet", "demo"] {
            let mut cells = vec![format!("{what}, {environment}")];
            for line in ["linear", "inverse"] {
                let row = documented
                    .endpoints
                    .iter()
                    .find(|row| row.line == line && row.environment == environment)
                    .expect("a documented row");
                cells.push(format!("`{}`", url(row)));
            }
            expected.push(cells);
        }
    }
    assert_eq!(table("endpoints"), expected);
}

/// What `account_cases.py` transcribed of each line's reads.
const CASES: &str =
    include_str!("../../../../../tests/fixtures/binance_futures_account_cases.json");

#[test]
fn the_page_lists_what_each_line_is_asked_at_its_documented_path_and_weight() {
    let cases: serde_json::Value = serde_json::from_str(CASES).expect("the cases");
    let asked = [
        ("The instruments", "instruments"),
        ("The mark and index prices", "mark"),
        ("The best bid and ask", "book"),
        ("An asset's USD index", "usd_index"),
        ("The wallets, and whose they are", "balance"),
        ("The positions", "positions"),
        ("The whole account", "account"),
        ("The position mode", "modes"),
        ("A symbol's margin type and leverage", "symbol_config"),
        ("The leverage brackets", "brackets"),
        ("The fee rates", "fees"),
        ("A leverage, set", "leverage"),
        ("The open orders", "open_orders"),
        ("The open conditional orders", "open_stops"),
    ];
    let expected: Vec<Vec<String>> = asked
        .into_iter()
        .map(|(what, role)| {
            let method = if role == "leverage" { "POST" } else { "GET" };
            let mut cells = vec![what.to_string()];
            for line in ["linear", "inverse"] {
                let at = &cases["paths"][line][role];
                match at["path"].as_str() {
                    Some(path) => cells.extend([
                        format!("`{method} /{path}`"),
                        at["weight"].as_u64().expect("a weight").to_string(),
                    ]),
                    // COIN-M says them in each row of its positions.
                    None => cells.extend(["with its positions".to_string(), "—".to_string()]),
                }
            }
            cells
        })
        .collect();
    assert_eq!(table("reads"), expected);
    let roles = cases["paths"]["linear"].as_object().expect("the roles");
    assert_eq!(roles.len(), asked.len(), "a read the page leaves out");
    // However the page's lines are wrapped and ended.
    let day = cases["read"].as_str().expect("the day");
    let read = format!("with the account's kind, was read on {day}.");
    let page = page();
    let words: Vec<&str> = page.split_whitespace().collect();
    assert!(
        words.join(" ").contains(&read),
        "the page does not say: {read}"
    );
}

#[test]
fn the_page_lists_what_each_line_sends_and_asks_of_an_order_at_its_documented_path_and_weight() {
    let fixture = super::orders::fixture();
    let sent = [
        ("A market order, placed", "place"),
        ("An order, cancelled", "cancel"),
        ("An order, by its client ID", "order"),
        ("The account's trades", "trades"),
    ];
    let expected: Vec<Vec<String>> = sent
        .into_iter()
        .map(|(what, role)| {
            let mut cells = vec![what.to_string()];
            for line in ["linear", "inverse"] {
                let at = &fixture.requests[line][role];
                let weight = match at.orders {
                    0 => at.weight.to_string(),
                    1 => format!("{}, and one order", at.weight),
                    more => panic!("a request that counts as {more} orders"),
                };
                cells.extend([format!("`{} /{}`", at.method, at.path), weight]);
            }
            cells
        })
        .collect();
    assert_eq!(table("orders"), expected);
    // However the page's lines are wrapped and ended.
    let page = page();
    let words: Vec<&str> = page.split_whitespace().collect();
    let words = words.join(" ");
    for said in [
        format!(
            "its lookup and the account's trades, was read on {}.",
            fixture.read
        ),
        format!(
            "at most seven days, and at most {} of them, in one answer",
            grouped(u32::try_from(TRADES_PER_PAGE).expect("a page"))
        ),
    ] {
        assert!(words.contains(&said), "the page does not say: {said}");
    }
}

#[test]
fn the_page_lists_what_each_line_sends_and_asks_of_a_stop_at_its_documented_path_and_weight() {
    let fixture = super::stops::fixture();
    let sent = [
        ("A stop, placed", "place_stop"),
        ("A stop, cancelled", "cancel_stop"),
        ("A stop, by either of its names", "stop"),
        ("The orders Binance placed itself", "forced_orders"),
    ];
    let expected: Vec<Vec<String>> = sent
        .into_iter()
        .map(|(what, role)| {
            let mut cells = vec![what.to_string()];
            for line in ["linear", "inverse"] {
                let at = &fixture.requests[line][role];
                let weight = match at.orders {
                    0 => at.weight.to_string(),
                    1 => format!("{}, and one order", at.weight),
                    more => panic!("a request that counts as {more} orders"),
                };
                cells.extend([format!("`{} /{}`", at.method, at.path), weight]);
            }
            cells
        })
        .collect();
    assert_eq!(table("stops"), expected);
    // The open conditional orders are a read, and listed with the reads.
    let cases: serde_json::Value = serde_json::from_str(CASES).expect("the cases");
    for line in ["linear", "inverse"] {
        let at = &fixture.requests[line]["open_stops"];
        let read = &cases["paths"][line]["open_stops"];
        assert_eq!(Some(at.path.as_str()), read["path"].as_str(), "{line}");
        assert_eq!(
            Some(u64::from(at.weight)),
            read["weight"].as_u64(),
            "{line}"
        );
    }
    // However the page's lines are wrapped and ended.
    let page = page();
    let words: Vec<&str> = page.split_whitespace().collect();
    let words = words.join(" ");
    for said in [
        format!(
            "with the orders Binance places itself, was read on {}.",
            fixture.read
        ),
        format!(
            "Binance gives {} of them in one answer at most",
            fixture.forced_orders.per_page
        ),
        // The one request that would take an operator's stops as well.
        "`DELETE …/algoOpenOrders`, which cancels every conditional order of a symbol at once, \
         is never sent"
            .to_string(),
    ] {
        assert!(words.contains(&said), "the page does not say: {said}");
    }
    for never in fixture.never_sent.values() {
        assert!(never.ends_with("/algoOpenOrders"), "{never}");
    }
}

#[test]
fn the_page_states_the_documented_limits() {
    let limits = documented().limits;
    let weight = std::iter::once(("Request weight", &limits.weight));
    let orders = limits.orders.iter().map(|window| ("New orders", window));
    let expected: Vec<Vec<String>> = weight
        .chain(orders)
        .map(|(what, limit)| {
            let counted_for = match limit.scope.as_str() {
                "ip" => "an IP",
                "account" => "an account",
                other => panic!("a limit counted for {other}"),
            };
            vec![
                what.to_string(),
                counted_for.to_string(),
                format!("{} s", limit.seconds),
                limit.limit.to_string(),
                format!("`{}`", limit.header),
            ]
        })
        .collect();
    assert_eq!(table("limits"), expected);
}

#[test]
fn the_page_states_the_share_each_lane_may_see_used() {
    let read = |share: u64| format!("{share} % of the weight is used");
    let entry = format!("{ENTRY_SHARE_PERCENT} % of either window is");
    let unheld = "Binance itself refuses it".to_string();
    let expected = [
        (
            Lane::Monitoring,
            read(MONITORING_SHARE_PERCENT),
            entry.clone(),
        ),
        (Lane::Ordinary, read(READ_SHARE_PERCENT), entry),
        (Lane::Protective, unheld.clone(), unheld),
    ];
    let listed = table("lanes");
    assert_eq!(listed.len(), expected.len());
    for (row, (lane, read, order)) in listed.iter().zip(expected) {
        assert_eq!(row[0], format!("`{lane:?}`"));
        assert_eq!(row[2..], [read, order], "{lane:?}");
    }
}

#[test]
fn the_page_lists_each_documented_change_by_its_day_and_line_and_says_when_it_was_read() {
    let documented = documented();
    let expected: Vec<(String, &str)> = documented
        .changes
        .iter()
        .map(|change| {
            let lines: Vec<&str> = change.lines.iter().map(String::as_str).collect();
            let line = match lines.as_slice() {
                ["linear"] => "USDⓈ-M",
                ["inverse"] => "COIN-M",
                ["linear", "inverse"] => "both",
                other => panic!("a change to {other:?}"),
            };
            (change.effective.clone(), line)
        })
        .collect();
    let listed = table("changes");
    let listed: Vec<(String, &str)> = listed
        .iter()
        .map(|row| (row[0].clone(), row[1].as_str()))
        .collect();
    assert_eq!(listed, expected);
    let read = format!("were read again on {}.", documented.read);
    assert!(page().contains(&read), "the page does not say: {read}");
}

#[test]
fn the_page_says_where_each_line_is_asked_for_its_candles_and_what_a_page_weighs() {
    let fixture = super::market::fixture();
    let asked = |what: &str, path: fn(&super::market::Paths) -> &str| {
        let mut cells = vec![what.to_string()];
        for line in ["linear", "inverse"] {
            cells.push(format!("`GET /{}`", path(&fixture.paths[line])));
        }
        cells
    };
    assert_eq!(
        table("candles"),
        [
            asked("The candles of a contract's trades", |paths| &paths.klines),
            asked("The line's clock", |paths| &paths.time),
            asked("The contract's listing", |paths| &paths.instruments),
        ]
    );
    let weights: Vec<Vec<String>> = fixture
        .klines
        .weights
        .iter()
        .map(|(from, to, weight)| vec![format!("{from} to {to}"), weight.to_string()])
        .collect();
    assert_eq!(table("kline weights"), weights);
    // What the page says in words of a page, a window and a settled row.
    let page = page();
    for said in [
        format!("at most {} come", grouped(fixture.klines.max_limit.into())),
        format!(
            "COIN-M's page allows a window of {} days",
            fixture.klines.window_days["inverse"].expect("a window")
        ),
        format!(
            "may still change a row for {}",
            minutes(fixture.klines.settle_ms / 60_000)
        ),
    ] {
        assert!(page.contains(&said), "the page does not say: {said}");
    }
}

/// A count as the page writes one: `1,500`.
pub(super) fn grouped(count: u32) -> String {
    format!("{},{:03}", count / 1_000, count % 1_000)
}

/// A small count of minutes as the page writes one, in words.
fn minutes(count: u32) -> &'static str {
    match count {
        1 => "a minute",
        2 => "two minutes",
        3 => "three minutes",
        other => panic!("the page has no words for {other} minutes"),
    }
}
