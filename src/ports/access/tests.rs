//! The two policies the crate has, what an access names, and the page of
//! the port held to it: its example is the port's own, which the doctests
//! compile, and its table names every access there is.

use std::path::Path;

use super::*;
use crate::model::{ExchangeId, Interval, Symbol};

const PAGE: &str = "docs/server-access.md";

fn market(symbol: &str) -> MarketId {
    MarketId::new(
        ExchangeId::BinanceSpot,
        Symbol::new(symbol).expect("a symbol"),
        Interval::M1,
    )
}

/// One access of every kind, over `market`.
fn every(market: &MarketId) -> [Access<'_>; 4] {
    [
        Access::Server,
        Access::Subscribe { market },
        Access::History {
            market,
            start_open_ms: 0,
            end_open_ms: 59_999,
        },
        Access::Job {
            kind: JobKind::Backtest,
            market,
            start_open_ms: 60_000,
            end_open_ms: 119_999,
        },
    ]
}

#[test]
fn allow_all_lets_every_caller_do_everything_with_a_token_or_without() {
    let market = market("BTCUSDT");
    for access in every(&market) {
        for token in [None, Some(""), Some("anything")] {
            assert_eq!(AllowAll.check(token, &access), Ok(()), "{access:?}");
        }
    }
}

#[test]
fn a_static_token_lets_only_its_own_token_do_anything() {
    let policy = StaticToken::new("the-servers-own").expect("a token");
    let market = market("BTCUSDT");
    for access in every(&market) {
        assert_eq!(policy.check(Some("the-servers-own"), &access), Ok(()));
        for missing in [None, Some("")] {
            assert_eq!(
                policy.check(missing, &access),
                Err(AccessDenied::MissingToken),
                "{access:?}"
            );
        }
        for unknown in [
            "the-servers-ow",
            "the-servers-own ",
            "the-servers-owns",
            "THE-SERVERS-OWN",
            "another",
        ] {
            assert_eq!(
                policy.check(Some(unknown), &access),
                Err(AccessDenied::UnknownToken),
                "{unknown:?} for {access:?}"
            );
        }
    }
}

// A comparison that stopped early, or read a part of a digest, would let
// in a token whose digest shares that part.
#[test]
fn two_digests_are_the_same_only_where_every_bit_of_them_is() {
    let held: [u8; 32] = Sha256::digest("the-servers-own").into();
    assert!(same(&held, &held));
    for byte in 0..held.len() {
        for bit in 0..8 {
            let mut sent = held;
            sent[byte] ^= 1 << bit;
            assert!(!same(&sent, &held), "byte {byte}, bit {bit}");
            assert!(!same(&held, &sent), "byte {byte}, bit {bit}");
        }
    }
}

#[test]
fn a_static_token_is_one_a_client_can_send_in_a_header() {
    for refused in [
        "",
        " ",
        "two words",
        "tab\there",
        "line\n",
        "nön-ascii",
        " led",
    ] {
        assert_eq!(
            StaticToken::new(refused).err(),
            Some(InvalidAccessToken),
            "{refused:?}"
        );
    }
    for taken in [
        "a",
        "the-servers-own",
        "!#$%&'*+-.^_`|~:/=",
        "0123456789abcdef",
    ] {
        assert!(StaticToken::new(taken).is_ok(), "{taken:?}");
    }
}

#[test]
fn neither_a_static_token_nor_its_refusal_shows_the_token() {
    let policy = StaticToken::new("the-servers-own").expect("a token");
    assert_eq!(format!("{policy:?}"), "StaticToken(<redacted>)");
    let refusal = StaticToken::new("two words").expect_err("no token");
    let said = format!("{refusal} {refusal:?}");
    assert!(!said.contains("two words"), "{said}");
}

#[test]
fn an_access_names_its_market_and_its_range_where_it_has_them() {
    let market = market("ETHUSDT");
    let [server, subscribe, history, job] = every(&market);
    assert_eq!((server.market(), server.range()), (None, None));
    assert_eq!(
        (subscribe.market(), subscribe.range()),
        (Some(&market), None)
    );
    assert_eq!(
        (history.market(), history.range()),
        (Some(&market), Some((0, 59_999)))
    );
    assert_eq!(
        (job.market(), job.range()),
        (Some(&market), Some((60_000, 119_999)))
    );
    assert_eq!(JobKind::Backtest.to_string(), "backtest");
}

#[test]
fn a_refusal_says_why_in_the_policys_own_words() {
    let denied = AccessDenied::forbidden("this token may not read ETHUSDT");
    assert_eq!(denied.to_string(), "this token may not read ETHUSDT");
    assert_eq!(
        AccessDenied::MissingToken.to_string(),
        "the caller sent no token"
    );
    assert_eq!(
        AccessDenied::UnknownToken.to_string(),
        "the caller's token is not known"
    );
}

/// A file of the repository, by its path from the root.
fn read(path: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The lines of the first fence of `text` that opens with `opening`.
fn fence<'a>(text: &'a str, opening: &str) -> Vec<&'a str> {
    text.lines()
        .skip_while(|line| line.trim_end() != opening)
        .skip(1)
        .take_while(|line| !line.trim_end().ends_with("```"))
        .collect()
}

#[test]
fn the_pages_example_of_a_policy_is_the_ports_own_which_the_doctests_compile() {
    let page = read(PAGE);
    let source = read("src/ports/access.rs");
    let documented: Vec<&str> = fence(&source, "/// ```")
        .into_iter()
        .map(|line| line.strip_prefix("/// ").unwrap_or(""))
        .collect();
    assert!(documented.len() > 30, "{documented:?}");
    assert_eq!(fence(&page, "```rust"), documented);
}

#[test]
fn the_page_names_every_access_a_policy_is_asked() {
    let page = read(PAGE);
    let named: Vec<&str> = page
        .lines()
        .skip_while(|line| line.trim() != "<!-- begin: accesses -->")
        .skip(3)
        .take_while(|line| line.trim() != "<!-- end: accesses -->")
        .filter_map(|row| row.trim().trim_matches('|').split('|').next())
        .map(|cell| cell.trim().trim_matches('`'))
        .collect();
    let market = market("BTCUSDT");
    let names = every(&market).map(|access| match access {
        // Exhaustive on purpose: a new access stops this module from
        // compiling until `every` and the page have it.
        Access::Server => "Server",
        Access::Subscribe { .. } => "Subscribe",
        Access::History { .. } => "History",
        Access::Job { .. } => "Job",
    });
    assert_eq!(named, names);
}
