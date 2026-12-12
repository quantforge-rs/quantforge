//! The dated universe list: what rule 1 selected on its date, recorded once.
//! It is a record, never an allowlist, and its counts are never pinned. It
//! also records venues a reduction has since taken off the venue axis
//! (Bybit, SC-3): only the axis's venues are held to the matrix.

use std::collections::{BTreeMap, BTreeSet};

use crate::model::{self, Listing, Matrix, Source};

/// The list's sources on the matrix's venue axis.
fn required<'a>(matrix: &Matrix, listing: &'a Listing) -> Vec<&'a Source> {
    listing
        .sources
        .iter()
        .filter(|source| matrix.axes.venue.contains(&source.venue))
        .collect()
}

#[test]
fn the_universe_list_was_selected_by_the_frozen_rule() {
    let matrix = model::load_matrix();
    let listing = model::load_listing(&matrix);
    let universe = &matrix.universe;
    let mut problems = Vec::new();
    if listing.rule_version != universe.rule_version {
        problems.push(format!(
            "the list was selected by rule {}, the matrix freezes rule {}",
            listing.rule_version, universe.rule_version
        ));
    }
    let date = listing.fetched_at.get(..10).unwrap_or_default();
    let named = format!("universe-v{}-{date}.json", universe.rule_version);
    if universe.list != named
        || !listing.fetched_at.ends_with('Z')
        || listing.fetched_at.len() != 20
    {
        problems.push(format!(
            "{} was fetched at {}, so it is named {named}",
            universe.list, listing.fetched_at
        ));
    }
    let rules: BTreeMap<String, String> = universe
        .rule
        .iter()
        .map(|rule| {
            (
                format!("{} {}", rule.venue, rule.family),
                rule.selects.clone(),
            )
        })
        .collect();
    if rules.len() != universe.rule.len() {
        problems.push("a venue and family has two rules".to_string());
    }
    let recorded: BTreeMap<String, String> = listing
        .rule
        .iter()
        .filter(|(key, _)| {
            key.split(' ')
                .next()
                .is_some_and(|venue| matrix.axes.venue.iter().any(|axis| axis == venue))
        })
        .map(|(key, selects)| (key.clone(), selects.clone()))
        .collect();
    if rules != recorded {
        problems.push(format!(
            "the list's rule {recorded:?} is not the matrix's {rules:?}"
        ));
    }
    for venue in &matrix.axes.venue {
        for family in ["linear", "inverse"] {
            if !rules.contains_key(&format!("{venue} {family}")) {
                problems.push(format!(
                    "rule {} has no {venue} {family} predicate",
                    universe.rule_version
                ));
            }
        }
    }
    if universe.reference.trim().is_empty() {
        problems.push("the universe cites no decision".to_string());
    }
    assert!(
        problems.is_empty(),
        "the universe list:\n{}",
        problems.join("\n")
    );
}

#[test]
fn every_required_family_has_trading_perpetuals_in_every_environment() {
    let matrix = model::load_matrix();
    let listing = model::load_listing(&matrix);
    let mut expected = BTreeSet::new();
    for (venue, environments) in &matrix.universe.environments {
        for family in ["linear", "inverse"] {
            for environment in environments {
                expected.insert((venue.as_str(), family, environment.as_str()));
            }
        }
    }
    let required = required(&matrix, &listing);
    let listed: BTreeSet<(&str, &str, &str)> = required
        .iter()
        .map(|source| {
            (
                source.venue.as_str(),
                source.category.as_str(),
                source.environment.as_str(),
            )
        })
        .collect();
    assert_eq!(
        listed, expected,
        "the list covers exactly the required venue, family and environment"
    );
    for source in required {
        assert!(
            !source.symbols.is_empty(),
            "{} {} {}: a required family without trading perpetuals blocks the release",
            source.venue,
            source.category,
            source.environment
        );
        assert!(
            source.url.starts_with("https://"),
            "{} is not an HTTPS source",
            source.url
        );
    }
}

#[test]
fn universe_symbols_are_trimmed_unique_and_in_code_point_order() {
    let matrix = model::load_matrix();
    let listing = model::load_listing(&matrix);
    for source in &listing.sources {
        for symbol in &source.symbols {
            assert!(
                !symbol.is_empty() && symbol.trim() == symbol,
                "{} {} {}: symbol {symbol:?}",
                source.venue,
                source.category,
                source.environment
            );
        }
        // UTF-8 byte order is code-point order, which is Python's sort order.
        for pair in source.symbols.windows(2) {
            assert!(
                pair[0] < pair[1],
                "{} {}: {:?} before {:?}",
                source.venue,
                source.environment,
                pair[0],
                pair[1]
            );
        }
    }
}
