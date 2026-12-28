use super::*;
use crate::{ExchangeErrorKind, Venue};
use std::collections::HashSet;

fn config(base_url: &str, with_credentials: bool) -> ConnectorConfig {
    ConnectorConfig {
        base_url: Url::parse(base_url).expect("url"),
        credentials: with_credentials.then(|| ApiCredentials {
            api_key: "key".to_string(),
            secret: "secret".to_string(),
        }),
    }
}

/// Every product line, built from its venue and category.
fn every_line() -> Vec<ExchangeId> {
    Venue::ALL
        .into_iter()
        .flat_map(|venue| Category::ALL.map(|category| ExchangeId::from_parts(venue, category)))
        .collect()
}

// `adapter()`'s exhaustive match decides each line; this checks that
// EXCHANGES and FUTURES list exactly the lines it registers.
#[test]
fn exactly_the_listed_lines_have_an_adapter() {
    let spot: HashSet<ExchangeId> = registered().iter().copied().collect();
    let of_futures: HashSet<ExchangeId> = registered_futures().iter().copied().collect();
    assert_eq!(
        spot.union(&of_futures).count(),
        registered().len() + registered_futures().len(),
        "an exchange is listed twice"
    );
    for exchange in every_line() {
        let is_spot = spot.contains(&exchange);
        assert_eq!(registration(exchange).is_some(), is_spot, "{exchange:?}");
        assert_eq!(
            default_base_url(exchange).is_some(),
            is_spot,
            "{exchange:?}"
        );
        assert_eq!(factory(exchange).is_some(), is_spot, "{exchange:?}");
        assert_eq!(
            matches!(adapter(exchange), Some(Adapter::Futures(_))),
            of_futures.contains(&exchange),
            "{exchange:?}"
        );
        assert_eq!(name(exchange), exchange.venue().as_str(), "{exchange:?}");
    }
    assert_eq!(spot, HashSet::from([ExchangeId::BinanceSpot]));
    assert_eq!(
        of_futures,
        HashSet::from([ExchangeId::BinanceLinear, ExchangeId::BinanceInverse])
    );
}

// A venue's futures lines are one adapter, so it has both or neither.
#[test]
fn a_venues_futures_adapter_is_found_from_either_of_its_lines() {
    for venue in Venue::ALL {
        let lines = [Category::Linear, Category::Inverse]
            .map(|category| ExchangeId::from_parts(venue, category));
        for line in lines {
            assert_eq!(
                registered_futures().contains(&line),
                futures(venue).is_some(),
                "{line:?}"
            );
        }
    }
}

// `--exchange` lists the names, so two registered lines of one venue
// would list it twice.
#[test]
fn registered_lines_are_spot_lines_of_distinct_venues() {
    let names: HashSet<&str> = registered()
        .iter()
        .map(|&exchange| name(exchange))
        .collect();
    assert_eq!(names.len(), registered().len());
    for exchange in registered() {
        assert_eq!(exchange.category(), Category::Spot, "{exchange:?}");
    }
}

#[test]
fn a_line_these_connectors_cannot_trade_is_refused_before_anything_is_built() {
    for exchange in every_line() {
        if registered().contains(&exchange) {
            continue;
        }
        let error = connect(exchange, config("https://example.invalid/", false))
            .expect_err("no spot adapter");
        assert_eq!(
            error.kind(),
            ExchangeErrorKind::InvalidRequest,
            "{exchange:?}"
        );
        let why = if registered_futures().contains(&exchange) {
            "is a futures line, which a FuturesGateway connects"
        } else {
            "has no adapter yet"
        };
        let expected = format!(
            "invalid request: {} {} {why}",
            exchange.venue(),
            exchange.category()
        );
        assert_eq!(error.to_string(), expected);
    }
}

// The venue's name alone is its Spot line: a futures line takes the
// category too, and is never guessed from anything else.
#[test]
fn a_line_is_looked_up_by_its_venue_and_its_category() {
    for exchange in every_line() {
        let registered =
            registered().contains(&exchange) || registered_futures().contains(&exchange);
        assert_eq!(
            lookup_line(name(exchange), exchange.category()),
            registered.then_some(exchange),
            "{exchange:?}"
        );
    }
    for category in Category::ALL {
        for unknown in ["", "Binance", "binance_linear", "binance.futures"] {
            assert_eq!(lookup_line(unknown, category), None, "{unknown:?}");
        }
    }
}

#[test]
fn lookup_finds_each_exchange_by_its_exact_name_only() {
    for &exchange in registered() {
        assert_eq!(lookup(name(exchange)), Some(exchange), "{exchange:?}");
    }
    for unknown in [
        "nosuch",
        "",
        "Binance",
        "BINANCE",
        " binance",
        "binance_spot",
        "bybit",
    ] {
        assert_eq!(lookup(unknown), None, "{unknown:?}");
    }
}

// clap parses `--exchange`'s default only when a command runs, so no
// definition check would catch a default that names no exchange.
#[test]
fn the_default_exchange_is_registered_under_its_name() {
    assert_eq!(lookup(name(DEFAULT_EXCHANGE)), Some(DEFAULT_EXCHANGE));
}

// An omitted base URL must reach the real exchange, never a testnet, and
// be recognized as production by the connectors built for it.
#[test]
fn every_default_base_url_is_its_exchanges_production_endpoint() {
    for &exchange in registered() {
        let base_url = default_base_url(exchange).expect("default base url");
        let connectors = connect(exchange, config(base_url, false)).expect("connectors");
        assert_eq!(
            connectors.market_data.exchange_id(),
            exchange,
            "{exchange:?}"
        );
        assert!(connectors.market_data.is_production(), "{exchange:?}");
    }
}

#[test]
fn binance_spot_is_registered_as_binance_at_its_production_api() {
    assert_eq!(DEFAULT_EXCHANGE, ExchangeId::BinanceSpot);
    assert_eq!(name(ExchangeId::BinanceSpot), "binance");
    assert_eq!(
        default_base_url(ExchangeId::BinanceSpot),
        Some("https://api.binance.com/")
    );
}

#[test]
fn without_credentials_only_market_data_is_built() {
    for &exchange in registered() {
        let base_url = default_base_url(exchange).expect("default base url");
        let connectors = connect(exchange, config(base_url, false)).expect("connectors");
        assert!(connectors.trading.is_none(), "{exchange:?}");
        assert!(connectors.account.is_none(), "{exchange:?}");
        assert!(connectors.signed().is_none(), "{exchange:?}");
    }
}

// Every connector reports the same exchange and endpoint, so a caller
// can ask whichever one it holds.
#[test]
fn with_credentials_every_connector_is_built_for_the_same_endpoint() {
    for (base_url, production) in [
        ("https://api.binance.com/", true),
        ("https://testnet.binance.vision/", false),
    ] {
        let connectors =
            connect(ExchangeId::BinanceSpot, config(base_url, true)).expect("connectors");
        let signed = connectors.signed().expect("signed connectors");
        for (name, exchange, is_production) in [
            (
                "market data",
                connectors.market_data.exchange_id(),
                connectors.market_data.is_production(),
            ),
            (
                "trading",
                signed.trading.exchange_id(),
                signed.trading.is_production(),
            ),
            (
                "account",
                signed.account.exchange_id(),
                signed.account.is_production(),
            ),
        ] {
            assert_eq!(exchange, ExchangeId::BinanceSpot, "{name}");
            assert_eq!(is_production, production, "{name} at {base_url}");
        }
    }
}
