//! `docs/futures-monitor.md` held to the code: the holds, a reading's
//! differences and which of them hold entries back, the ownerships, what
//! the outbox is told, and the defaults. The tables sit between
//! `<!-- begin: name -->` and `<!-- end: name -->`.

use std::path::Path;

use quantforge::automation::{Difference, Hold, Ownership, READ_EVERY, READ_LEASE_MS, RETRY_AFTER};
use quantforge::model::execution::{EventKey, EventKind};
use quantforge::model::futures::{PositionCycleId, ProfileId};
use quantforge::model::{Asset, ExchangeId, InstrumentId, Symbol};

const PAGE: &str = "docs/futures-monitor.md";

/// The rows of a table between its markers, without its two header
/// lines, each as its cells.
fn rows(name: &str) -> Vec<Vec<String>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(PAGE);
    let doc = std::fs::read_to_string(&path).expect("the page");
    let lines: Vec<&str> = doc.lines().collect();
    let at = |edge: &str| {
        let marker = format!("<!-- {edge}: {name} -->");
        lines
            .iter()
            .position(|line| line.trim() == marker)
            .unwrap_or_else(|| panic!("{PAGE} has no {marker}"))
    };
    lines[at("begin") + 1..at("end")]
        .iter()
        .skip(2)
        .map(|line| {
            let cells = line.trim().trim_matches('|').split('|');
            cells.map(|cell| cell.trim().to_string()).collect()
        })
        .collect()
}

/// A cell that is one word in backticks, without them.
fn word(cell: &str) -> &str {
    cell.strip_prefix('`')
        .and_then(|rest| rest.strip_suffix('`'))
        .unwrap_or_else(|| panic!("a word in backticks, not {cell}"))
}

/// Every word in backticks of a cell.
fn words(cell: &str) -> Vec<&str> {
    cell.split('`').skip(1).step_by(2).collect()
}

fn first_column(name: &str) -> Vec<String> {
    rows(name)
        .iter()
        .map(|row| word(&row[0]).to_string())
        .collect()
}

#[test]
fn the_page_lists_every_hold_by_its_word() {
    let holds = [
        Hold::StreamDown,
        Hold::StreamStale,
        Hold::SettingsChanged,
        Hold::Unreconciled,
        Hold::Differs,
    ];
    assert_eq!(first_column("holds"), holds.map(Hold::as_str));
}

#[test]
fn the_page_says_of_every_difference_whether_it_holds_entries_back() {
    let differences = [
        Difference::UnsettledIntent,
        Difference::PositionMismatch,
        Difference::ManualIncrease,
        Difference::ManualReduction,
        Difference::UnownedPosition,
        Difference::StopLeftOpen,
    ];
    let listed: Vec<(String, String)> = rows("differences")
        .iter()
        .map(|row| (word(&row[0]).to_string(), row[1].clone()))
        .collect();
    let expected: Vec<(String, String)> = differences
        .iter()
        .map(|difference| {
            let holds = if difference.holds_entries() {
                "yes"
            } else {
                "no"
            };
            (difference.as_str().to_string(), holds.to_string())
        })
        .collect();
    assert_eq!(listed, expected);
}

#[test]
fn the_page_lists_every_ownership_and_which_are_read_only() {
    let cycle = PositionCycleId::new(1).expect("a cycle id");
    let profile = ProfileId::new("second").expect("a profile id");
    let ownerships = [
        Ownership::Flat,
        Ownership::Owned(cycle),
        Ownership::OtherProfile(profile),
        Ownership::Unowned,
    ];
    let words: Vec<&str> = ownerships.iter().map(Ownership::as_str).collect();
    assert_eq!(first_column("ownership"), words);
    let read_only: Vec<&str> = ownerships
        .iter()
        .filter(|ownership| ownership.is_read_only())
        .map(Ownership::as_str)
        .collect();
    assert_eq!(read_only, ["other_profile", "unowned"]);
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(PAGE);
    let doc = std::fs::read_to_string(&path).expect("the page");
    assert!(doc.contains("`other_profile` and `unowned` are **read-only**"));
}

#[test]
fn the_page_lists_what_the_outbox_is_told_as_the_kinds_the_monitor_brought() {
    // The kinds that came with the monitor follow the nine there were.
    let brought: Vec<&str> = EventKind::ALL[9..]
        .iter()
        .map(|kind| kind.as_str())
        .collect();
    assert_eq!(first_column("tells"), brought);
    for row in rows("tells") {
        let written = row[2].as_str();
        assert!(
            written == "by the monitor" || written.ends_with("in the reading's write"),
            "{row:?}"
        );
        assert!(
            !words(&row[3]).is_empty(),
            "every event states facts: {row:?}"
        );
    }
    // What the table of what is tracked says the outbox is told is a kind
    // there is, or a reason a cycle closes for.
    let kinds: Vec<&str> = EventKind::ALL.iter().map(|kind| kind.as_str()).collect();
    let reasons = ["stop_loss", "exit_signal", "manual", "liquidation", "adl"];
    for row in rows("tracked") {
        for told in words(&row[2]) {
            assert!(
                kinds.contains(&told) || reasons.contains(&told),
                "{told} is no event kind: {row:?}"
            );
        }
    }
}

#[test]
fn the_page_names_the_keys_the_events_are_told_under() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(PAGE);
    let doc = std::fs::read_to_string(&path).expect("the page");
    let cycle = PositionCycleId::new(7).expect("a cycle id");
    let profile = ProfileId::new("main").expect("a profile id");
    let sol = InstrumentId::new(
        ExchangeId::BinanceLinear,
        Symbol::new("SOLUSDT").expect("a symbol"),
        Asset::new("USDT").expect("an asset"),
    );
    let built = [
        (
            EventKey::of_cycle(cycle, "closed"),
            "cycle/7/closed",
            "`cycle/<cycle>/closed`",
        ),
        (
            EventKey::of_cycle(cycle, "accounting_final"),
            "cycle/7/accounting_final",
            "`cycle/<cycle>/accounting_final`",
        ),
        (
            EventKey::of_cycle(cycle, "protection/protected/1792454400000"),
            "cycle/7/protection/protected/1792454400000",
            "`cycle/<cycle>/protection/<state>/<time>`",
        ),
        (
            EventKey::of_trade(&sol, "1002", "manual_reduction"),
            "trade/SOLUSDT/1002/manual_reduction",
            "`trade/<symbol>/<trade ID>/<change>`",
        ),
        (
            EventKey::of_monitor(&profile, "stream_lost", "account", 1_792_454_400_000),
            "monitor/main/stream_lost/account/1792454400000",
            "`monitor/<profile>/<event>/<symbol>/<time>`",
        ),
    ];
    for (key, text, form) in built {
        assert_eq!(key.as_str(), text);
        assert!(doc.contains(form), "{PAGE} names no {form}");
    }
}

#[test]
fn the_page_states_the_defaults_the_code_has() {
    let defaults: Vec<(String, String)> = rows("defaults")
        .iter()
        .map(|row| (row[1].clone(), words(&row[2])[0].to_string()))
        .collect();
    let seconds = |count: u64| format!("{count} s");
    let lease_s = u64::try_from(READ_LEASE_MS / 1_000).expect("a lease's seconds");
    let expected = [
        (seconds(READ_EVERY.as_secs()), "READ_EVERY"),
        (seconds(RETRY_AFTER.as_secs()), "RETRY_AFTER"),
        (seconds(lease_s), "READ_LEASE_MS"),
    ]
    .map(|(value, name)| (value, name.to_string()));
    assert_eq!(defaults, expected);
}
