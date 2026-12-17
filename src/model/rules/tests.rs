use super::*;
use std::str::FromStr;

fn d(text: &str) -> Decimal {
    Decimal::from_str(text).expect("decimal")
}

/// No rules at all.
fn bare() -> SymbolRules {
    SymbolRules {
        symbol: Symbol::new("BTCUSDT").expect("symbol"),
        base_asset: "BTC".to_string(),
        quote_asset: "USDT".to_string(),
        min_qty: None,
        max_qty: None,
        step_size: None,
        market_min_qty: None,
        market_max_qty: None,
        market_step_size: None,
        min_notional: None,
        tick_size: None,
        min_price: None,
        max_price: None,
    }
}

/// BTCUSDT's rules as the Spot testnet reports them.
fn btcusdt() -> SymbolRules {
    SymbolRules {
        min_qty: Some(d("0.00001000")),
        max_qty: Some(d("9000.00000000")),
        step_size: Some(d("0.00001000")),
        market_max_qty: Some(d("133.97193096")),
        min_notional: Some(d("5.00000000")),
        tick_size: Some(d("0.01000000")),
        min_price: Some(d("0.01000000")),
        max_price: Some(d("1000000.00000000")),
        ..bare()
    }
}

fn stepped(step: &str) -> SymbolRules {
    SymbolRules {
        step_size: Some(d(step)),
        ..bare()
    }
}

fn ticked(tick: &str) -> SymbolRules {
    SymbolRules {
        tick_size: Some(d(tick)),
        ..bare()
    }
}

const AWKWARD_STEPS: [&str; 11] = [
    "0.00001000",
    "0.001",
    "0.1",
    "1",
    "10",
    "5",
    "0.25",
    "0.3",
    "0.07",
    "0.00000001",
    "0.003",
];

#[test]
fn a_market_quantity_is_floored_onto_awkward_steps() {
    for (step, asked, sent) in [
        ("0.00001000", "0.0099912345", "0.00999000"),
        ("0.001", "1.2345", "1.234"),
        ("0.1", "0.39", "0.3"),
        ("1", "7.99", "7"),
        ("10", "129", "120"),
        ("5", "24.999", "20"),
        ("0.25", "1.2", "1.00"),
        ("0.3", "1", "0.9"),
        ("0.07", "1", "0.98"),
        ("0.00000001", "0.123456789", "0.12345678"),
        ("0.003", "0.01", "0.009"),
        ("0.003", "0.009", "0.009"),
    ] {
        let rules = stepped(step);
        let quantity = rules.market_quantity(d(asked)).expect("quantity");
        // The text is what goes on the wire: in the step's own places.
        assert_eq!(quantity.to_string(), sent, "{asked} on {step}");
        assert_eq!(rules.round_market_quantity(d(asked)), quantity);
        assert_eq!(rules.limit_quantity(d(asked)), Ok(quantity));
    }
}

#[test]
fn rounding_never_goes_up_and_lands_on_the_step() {
    for step in AWKWARD_STEPS.map(d) {
        let rules = stepped(&step.to_string());
        for seed in 1..=400i64 {
            let asked = Decimal::new(seed * 7_919 % 1_000_003 + 1, (seed % 9) as u32);
            let sent = rules.round_market_quantity(asked);
            assert!(sent <= asked, "{asked} on {step} gave {sent}");
            assert!(asked - sent < step, "{asked} on {step} gave {sent}");
            assert!((sent % step).is_zero(), "{asked} on {step} gave {sent}");
            if !sent.is_zero() {
                assert_eq!(sent.scale(), step.scale(), "{asked} on {step} gave {sent}");
            }
        }
    }
}

#[test]
fn a_limit_price_moves_onto_awkward_ticks_toward_the_better_price() {
    for (tick, asked, buy, sell) in [
        ("0.01", "101.239", "101.23", "101.24"),
        ("0.05", "1.234", "1.20", "1.25"),
        ("0.05", "1.25", "1.25", "1.25"),
        ("0.5", "99.9", "99.5", "100.0"),
        ("0.00000001", "0.123456789", "0.12345678", "0.12345679"),
        ("0.3", "1", "0.9", "1.2"),
        ("25", "1010", "1000", "1025"),
    ] {
        let rules = ticked(tick);
        let bought_at = rules.limit_price(Side::Buy, d(asked)).expect("buy price");
        let sold_at = rules.limit_price(Side::Sell, d(asked)).expect("sell price");
        assert_eq!(bought_at.to_string(), buy, "buy at {asked} on {tick}");
        assert_eq!(sold_at.to_string(), sell, "sell at {asked} on {tick}");
    }
}

#[test]
fn a_quantity_below_the_minimum_names_the_rule_and_the_smallest_valid_one() {
    let breach = btcusdt()
        .market_quantity(d("0.000009"))
        .expect_err("below the minimum");
    assert!(!breach.is_too_large());
    assert_eq!(
        breach.worded("sell quantity"),
        "sell quantity 0.000009, rounded to 0, is below BTCUSDT's minimum quantity of 0.00001 \
         (min_qty); the nearest valid sell quantity is 0.00001"
    );
    // Nothing, or less, is refused by the minimum too.
    for asked in ["0.000009", "0", "-1"] {
        let breach = btcusdt().market_quantity(d(asked)).expect_err("below");
        let refused = (breach.rule, breach.rounded, breach.nearest);
        assert_eq!(
            refused,
            (SymbolRule::MinQty, Decimal::ZERO, Some(d("0.00001")))
        );
    }
}

#[test]
fn a_minimum_off_the_step_is_ceiled_onto_it_for_the_nearest_valid_quantity() {
    let rules = SymbolRules {
        step_size: Some(d("0.001")),
        min_qty: Some(d("0.0015")),
        ..bare()
    };
    let breach = rules.market_quantity(d("0.0019")).expect_err("below");
    assert_eq!(breach.rounded, d("0.001"));
    assert_eq!(breach.nearest, Some(d("0.002")));
    assert_eq!(rules.market_quantity(d("0.002")), Ok(d("0.002")));
}

#[test]
fn a_quantity_above_the_maximum_names_the_largest_valid_one() {
    let breach = btcusdt().market_quantity(d("200")).expect_err("too much");
    assert_eq!(breach.rule, SymbolRule::MarketMaxQty);
    assert!(breach.is_too_large());
    assert_eq!(breach.nearest, Some(d("133.97193")));
    assert_eq!(
        breach.worded("sell quantity"),
        "sell quantity 200 is above BTCUSDT's market-order maximum quantity of 133.97193096 \
         (market_max_qty); the nearest valid sell quantity is 133.97193"
    );
    // A limit order meets the lot size's own maximum instead.
    assert_eq!(btcusdt().limit_quantity(d("200")), Ok(d("200.00000000")));
}

#[test]
fn a_market_order_falls_back_on_the_plain_limits_and_names_the_one_it_used() {
    let plain = SymbolRules {
        step_size: Some(d("0.01")),
        min_qty: Some(d("0.05")),
        ..bare()
    };
    let breach = plain.market_quantity(d("0.049")).expect_err("below");
    assert_eq!(breach.rule, SymbolRule::MinQty);
    let breach = plain.market_quantity(d("0.009")).expect_err("below");
    assert_eq!(breach.rule, SymbolRule::MinQty);

    let apart = SymbolRules {
        market_step_size: Some(d("0.1")),
        market_min_qty: Some(d("0.2")),
        ..plain
    };
    assert_eq!(apart.market_quantity(d("0.37")), Ok(d("0.3")));
    let breach = apart.market_quantity(d("0.19")).expect_err("below");
    assert_eq!(breach.rule, SymbolRule::MarketMinQty);
    assert_eq!(breach.nearest, Some(d("0.2")));
    // A limit order keeps to the plain lot size.
    assert_eq!(apart.limit_quantity(d("0.37")), Ok(d("0.37")));
}

#[test]
fn a_step_without_a_minimum_refuses_what_rounds_to_nothing() {
    let breach = stepped("0.001")
        .market_quantity(d("0.0009"))
        .expect_err("nothing");
    assert_eq!(breach.rule, SymbolRule::StepSize);
    assert_eq!(breach.nearest, Some(d("0.001")));
    assert_eq!(
        breach.worded("sell quantity"),
        "sell quantity 0.0009, rounded to 0, is below BTCUSDT's quantity step of 0.001 \
         (step_size); the nearest valid sell quantity is 0.001"
    );
}

#[test]
fn the_minimum_notional_refuses_a_smaller_quote_and_names_the_nearest_valid_one() {
    let rules = btcusdt();
    let breach = rules.market_quote(d("4")).expect_err("below");
    assert_eq!(breach.rule, SymbolRule::MinNotional);
    assert_eq!(breach.nearest, Some(d("5")));
    assert_eq!(
        breach.worded("quote_order_qty"),
        "quote_order_qty 4 is below BTCUSDT's minimum notional of 5 (min_notional); the nearest \
         valid quote_order_qty is 5"
    );
    assert_eq!(
        breach.to_string(),
        "notional 4 is below BTCUSDT's minimum notional of 5 (min_notional); the nearest valid \
         notional is 5"
    );
    assert_eq!(rules.market_quote(d("5")), Ok(d("5")));
    assert_eq!(rules.market_quote(d("5.0000001")), Ok(d("5.0000001")));
}

#[test]
fn a_limit_price_outside_the_price_filter_names_it() {
    let rules = btcusdt();
    let breach = rules
        .limit_price(Side::Buy, d("0.001"))
        .expect_err("too low");
    assert_eq!(breach.rule, SymbolRule::MinPrice);
    assert_eq!(
        breach.worded("buy price"),
        "buy price 0.001, rounded to 0, is below BTCUSDT's minimum price of 0.01 (min_price); the \
         nearest valid buy price is 0.01"
    );
    let breach = rules
        .limit_price(Side::Sell, d("1000000.001"))
        .expect_err("too high");
    assert_eq!(breach.rule, SymbolRule::MaxPrice);
    assert_eq!(breach.rounded, d("1000000.01"));
    assert_eq!(breach.nearest, Some(d("1000000")));
    // A buy floors back within the maximum.
    assert_eq!(
        rules.limit_price(Side::Buy, d("1000000.001")),
        Ok(d("1000000.00"))
    );
}

#[test]
fn a_limit_order_is_fitted_toward_the_better_price_and_held_to_the_minimum_notional() {
    let rules = btcusdt();
    // A buy's price floors, a sell's ceils, and the quantity floors.
    assert_eq!(
        rules.limit_order(Side::Buy, d("50000.019"), d("0.001239")),
        Ok((d("50000.01"), d("0.00123")))
    );
    assert_eq!(
        rules.limit_order(Side::Sell, d("50000.011"), d("0.001239")),
        Ok((d("50000.02"), d("0.00123")))
    );
    // Fitted, 0.00009 at 50000 is worth 4.5: below the minimum of 5.
    let breach = rules
        .limit_order(Side::Buy, d("50000"), d("0.000099"))
        .expect_err("below the minimum notional");
    assert_eq!(breach.rule, SymbolRule::MinNotional);
    assert_eq!(breach.asked, d("4.50000"));
    assert_eq!(
        breach.worded("limit order's notional"),
        "limit order's notional 4.5 is below BTCUSDT's minimum notional of 5 (min_notional); the \
         nearest valid limit order's notional is 5"
    );
    // A breach of the price or the quantity comes first.
    let breach = rules
        .limit_order(Side::Buy, d("0.001"), d("1"))
        .expect_err("below the minimum price");
    assert_eq!(breach.rule, SymbolRule::MinPrice);
}

#[test]
fn limits_that_leave_no_amount_say_so() {
    let crossed = SymbolRules {
        min_qty: Some(d("10")),
        max_qty: Some(d("5")),
        ..bare()
    };
    let breach = crossed.market_quantity(d("1")).expect_err("below");
    assert_eq!(breach.nearest, None);
    assert!(
        breach
            .worded("sell quantity")
            .ends_with("; no sell quantity meets BTCUSDT's rules"),
        "{breach}"
    );
    // The minimum ceiled onto the step passes the maximum.
    let narrow = SymbolRules {
        step_size: Some(d("0.3")),
        min_qty: Some(d("0.5")),
        max_qty: Some(d("0.55")),
        ..bare()
    };
    for asked in ["0.4", "0.9"] {
        let breach = narrow.market_quantity(d(asked)).expect_err("nothing fits");
        assert_eq!(breach.nearest, None, "{asked}");
    }
}

#[test]
fn without_rules_an_amount_passes_as_it_is() {
    let rules = bare();
    assert_eq!(
        rules.market_quantity(d("0.123456789")),
        Ok(d("0.123456789"))
    );
    assert_eq!(rules.market_quote(d("0.5")), Ok(d("0.5")));
    assert_eq!(
        rules.limit_price(Side::Sell, d("101.239")),
        Ok(d("101.239"))
    );
    // Nothing is left to send, and no rule to refuse it by.
    assert_eq!(rules.market_quantity(Decimal::ZERO), Ok(Decimal::ZERO));
    assert_eq!(rules.market_quantity(d("-1")), Ok(Decimal::ZERO));
    assert!(!rules.is_dust(d("0.0000001")));
}

#[test]
fn dust_is_held_but_too_little_for_a_market_sell() {
    let rules = btcusdt();
    assert!(rules.is_dust(d("0.000009")));
    assert!(!rules.is_dust(d("0.00001")));
    assert!(!rules.is_dust(Decimal::ZERO));
    assert!(!rules.is_dust(d("200")), "too much is not dust");
}

#[test]
fn the_quantity_bought_is_the_exact_quotient_floored_onto_the_step() {
    let rules = btcusdt();
    assert_eq!(
        rules
            .quantity_bought(d("123"), d("10000"))
            .map(|qty| qty.to_string()),
        Some("0.01230000".to_string())
    );
    assert_eq!(
        rules.quantity_bought(d("100"), d("30000.03")),
        Some(d("0.00333"))
    );
    assert_eq!(rules.quantity_bought(d("0"), d("10")), Some(Decimal::ZERO));
    assert_eq!(rules.quantity_bought(d("10"), Decimal::ZERO), None);
    assert_eq!(
        bare().quantity_bought(d("1"), d("4")),
        Some(d("0.25")),
        "without a step the quotient is kept"
    );

    // A decimal division rounds this quotient, just below one, up to one.
    let rules = stepped("0.00000001");
    let quote = d("7.9228162514264337593543950334");
    let price = d("7.9228162514264337593543950335");
    assert_eq!(rules.quantity_bought(quote, price), Some(d("0.99999999")));
}

#[test]
fn an_amount_no_decimal_holds_on_the_grid_is_refused_as_too_large() {
    // The largest decimal floored onto 1.1 takes more digits than a
    // decimal holds.
    let rules = stepped("1.1");
    let breach = rules.market_quantity(Decimal::MAX).expect_err("too large");
    assert_eq!(breach.rule, SymbolRule::StepSize);
    assert!(breach.is_too_large());
    assert_eq!(breach.rounded, Decimal::MAX);
    assert_eq!(breach.nearest, None);
    assert_eq!(
        breach.worded("sell quantity"),
        format!(
            "sell quantity {} is too large to round onto BTCUSDT's quantity step of 1.1 \
             (step_size)",
            Decimal::MAX
        )
    );
    assert_eq!(rules.round_market_quantity(Decimal::MAX), Decimal::ZERO);
    assert!(!rules.is_dust(Decimal::MAX));

    let capped = SymbolRules {
        max_qty: Some(d("9000")),
        ..rules
    };
    let breach = capped.market_quantity(Decimal::MAX).expect_err("too large");
    assert_eq!(breach.rule, SymbolRule::MaxQty);
    assert_eq!(breach.nearest, Some(d("8999.1")));
}

#[test]
fn each_rule_is_named_after_its_field() {
    let rules = [
        (SymbolRule::MinQty, "min_qty"),
        (SymbolRule::MaxQty, "max_qty"),
        (SymbolRule::StepSize, "step_size"),
        (SymbolRule::MarketMinQty, "market_min_qty"),
        (SymbolRule::MarketMaxQty, "market_max_qty"),
        (SymbolRule::MarketStepSize, "market_step_size"),
        (SymbolRule::MinNotional, "min_notional"),
        (SymbolRule::TickSize, "tick_size"),
        (SymbolRule::MinPrice, "min_price"),
        (SymbolRule::MaxPrice, "max_price"),
    ];
    let fields = serde_json::to_value(btcusdt()).expect("json");
    let mut described = std::collections::HashSet::new();
    for (rule, name) in rules {
        assert_eq!(rule.as_str(), name);
        assert_eq!(rule.to_string(), name);
        assert!(fields.get(name).is_some(), "{name} is no field");
        assert!(described.insert(rule.describe()), "{name}");
    }
}

#[test]
fn a_shortfall_names_what_the_order_needs_and_what_the_account_holds() {
    let rules = btcusdt();
    let balances = [
        AssetBalance {
            asset: "USDT".to_string(),
            free: d("100.50"),
            locked: d("20.00"),
        },
        AssetBalance {
            asset: "BTC".to_string(),
            free: d("0.5"),
            locked: d("0"),
        },
    ];
    let (asset, required) = rules
        .limit_order_cost(Side::Buy, d("50000"), d("0.0025"))
        .expect("a cost");
    assert_eq!((asset, required), ("USDT", d("125.0000")));
    let short = Shortfall::of(&balances, asset, required, false).expect("short");
    assert_eq!(
        short.to_string(),
        "insufficient balance: the order needs 125 USDT, and the account holds 100.5 free"
    );
    let counting_locked = Shortfall::of(&balances, asset, required, true).expect("short");
    assert_eq!(
        counting_locked.to_string(),
        "insufficient balance: the order needs 125 USDT, and the account holds 100.5 free and \
         20 locked, which a cancel may release"
    );
    assert_eq!(
        Shortfall::of(&balances, asset, d("120.50"), true),
        None,
        "free and locked together fund it"
    );

    let (asset, required) = rules
        .limit_order_cost(Side::Sell, d("50000"), d("0.5"))
        .expect("a cost");
    assert_eq!((asset, required), ("BTC", d("0.5")));
    assert_eq!(Shortfall::of(&balances, asset, required, false), None);
    let unlisted = Shortfall::of(&[], "ETH", d("1"), false).expect("short");
    assert_eq!(unlisted.free, Decimal::ZERO);
}
