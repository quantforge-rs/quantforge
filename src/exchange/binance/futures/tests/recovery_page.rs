//! `docs/futures-venues.md` held to the cases of an account's stream and
//! its ledger (`recovery`): the requests of that section and their weights,
//! the events it lists, what a status of an algo order and a type of
//! income are read as, why a cycle closes, what its accounting can lack,
//! and the figures its prose states.

use std::collections::BTreeMap;

use serde_json::json;

use super::page::{grouped, page, table};
use super::recovery::fixture;
use crate::model::futures::{AccountingGap, CloseReason};

#[test]
fn the_page_lists_what_each_line_is_asked_of_an_accounts_stream_and_its_income() {
    let fixture = fixture();
    let asked = [
        ("The key of an account's stream", "listen_key"),
        ("The key, kept for an hour more", "keep_listen_key"),
        ("An account's income", "income"),
    ];
    let expected: Vec<Vec<String>> = asked
        .into_iter()
        .map(|(what, role)| {
            let mut cells = vec![what.to_string()];
            for line in ["linear", "inverse"] {
                let at = &fixture.requests[line][role];
                cells.extend([
                    format!("`{} /{}`", at.method, at.path),
                    at.weight.to_string(),
                ]);
            }
            cells
        })
        .collect();
    assert_eq!(table("account-history"), expected);
    // However the page's lines are wrapped and ended.
    let page = page();
    let words: Vec<&str> = page.split_whitespace().collect();
    let words = words.join(" ");
    let (stream, history) = (&fixture.stream, &fixture.history);
    let minutes = |ms: u128| ms / 60_000;
    let per_page = u32::try_from(history.income_per_page).expect("a count");
    for said in [
        format!("and both of income, were read on {}, with", fixture.read),
        format!(
            "holds it for {} minutes from when it was asked for or last kept: it is kept every \
             {},",
            minutes(stream.key_held_ms),
            minutes(stream.keep_every_ms)
        ),
        // The one request that would end the key for everyone who follows
        // the account.
        "`DELETE …/listenKey`, which ends it, is never sent".to_string(),
        format!("a limit of {}.", grouped(per_page)),
        format!(
            "A window that starts more than {} days back is refused, unasked,",
            history.kept_ms / 86_400_000
        ),
    ] {
        assert!(words.contains(&said), "the page does not say: {said}");
    }
    // A connection is ended half an hour before Binance would end it, and
    // given up after three of Binance's pings brought nothing.
    assert_eq!(minutes(stream.lifetime_ms), 24 * 60 - 30);
    assert_eq!(minutes(stream.quiet_ms), 3 * 3);
    assert_eq!(history.settle_ms, 60_000, "a minute, as the page says");
    for path in stream.paths.values() {
        assert!(words.contains(&format!("`/{path}<listenKey>`")), "{path}");
    }
}

#[test]
fn the_page_lists_every_event_of_an_accounts_stream_and_what_is_passed_over() {
    let events = fixture().stream.events;
    let rows = table("account-events");
    let listed: Vec<&str> = rows.iter().map(|row| row[0].as_str()).collect();
    let named: Vec<String> = events
        .read
        .iter()
        .chain(&events.passed_over)
        .map(|name| format!("`{name}`"))
        .collect();
    assert_eq!(listed, named);
    for row in &rows {
        let passed_over = events
            .passed_over
            .contains(&row[0].trim_matches('`').to_string());
        assert_eq!(row[1] == "passed over", passed_over, "{}", row[0]);
    }
}

#[test]
fn the_page_says_what_each_status_of_an_algo_order_and_each_type_of_income_is() {
    let fixture = fixture();
    let word = |status: &serde_json::Value| -> &'static str {
        match status {
            status if *status == json!("Active") => "active",
            status if *status == json!("Triggered") => "triggered",
            status if *status == json!("Finished") => "finished",
            status if *status == json!({ "Canceled": "ByUser" }) => {
                "cancelled, by the account's user"
            }
            status if *status == json!("Rejected") => "rejected",
            status if *status == json!("Expired") => "expired",
            other => panic!("no stop is {other}"),
        }
    };
    let listed: BTreeMap<String, String> = table("algo-statuses")
        .into_iter()
        .map(|row| (row[0].trim_matches('`').to_string(), row[1].clone()))
        .collect();
    let expected: BTreeMap<String, String> = fixture
        .stream
        .stop_statuses
        .iter()
        .map(|(status, stop)| (status.clone(), word(stop).to_string()))
        .collect();
    assert_eq!(listed, expected);

    let kinds = table("income-kinds");
    let (last, named) = kinds.split_last().expect("the kinds");
    assert_eq!(last[0], "any other");
    let listed: BTreeMap<String, &str> = named
        .iter()
        .map(|row| (row[0].trim_matches('`').to_string(), row[1].as_str()))
        .collect();
    let expected: BTreeMap<String, &str> = fixture
        .history
        .kinds
        .iter()
        .map(|(word, kind)| {
            let kind = match kind.as_str() {
                "Funding" => "funding",
                "Fee" => "a fee",
                "RealizedPnl" => "realized PnL",
                "Transfer" => "a transfer",
                other => panic!("no kind is {other}"),
            };
            (word.clone(), kind)
        })
        .collect();
    assert_eq!(listed, expected);
}

#[test]
fn the_page_says_why_a_cycle_closes_and_what_its_accounting_can_lack() {
    let fixture = fixture();
    // Each reason a read-back gives, under the name a report says it by.
    let reasons: Vec<String> = table("close-reasons")
        .into_iter()
        .map(|row| row[1].trim_matches('`').to_string())
        .collect();
    let given = [
        ("exit", CloseReason::ExitSignal),
        ("protective", CloseReason::Protective),
        ("stop", CloseReason::StopLoss),
        ("liquidation", CloseReason::Liquidation),
        ("adl", CloseReason::Adl),
        ("operator", CloseReason::Manual),
    ];
    let expected: Vec<&str> = given.iter().map(|(_, reason)| reason.as_str()).collect();
    assert_eq!(reasons, expected);
    for (role, reason) in given {
        let modelled = &fixture.accounting.close_reasons[role];
        assert_eq!(json!(modelled), json!(reason), "{role}");
    }
    let gaps: Vec<String> = table("accounting-gaps")
        .into_iter()
        .map(|row| row[0].trim_matches('`').to_string())
        .collect();
    let every: Vec<&str> = AccountingGap::ALL.map(AccountingGap::as_str).to_vec();
    assert_eq!(gaps, every);
    assert_eq!(fixture.accounting.gaps, every);
}
