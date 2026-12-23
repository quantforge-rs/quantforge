//! Unit tests of the order placement and bookkeeping in `execution.rs`,
//! kept beside it so the module stays within its line budget.

use super::*;
use crate::{ExchangeId, Interval, MarketId, RunStatus, Symbol, VenueOrderId};
use std::str::FromStr;

fn market() -> MarketId {
    MarketId::new(
        ExchangeId::BinanceSpot,
        Symbol::new("BTCUSDT").expect("symbol"),
        Interval::M1,
    )
}

fn rules() -> SymbolRules {
    SymbolRules {
        symbol: Symbol::new("BTCUSDT").expect("symbol"),
        base_asset: "BTC".to_string(),
        quote_asset: "USDT".to_string(),
        min_qty: Some(Decimal::from_str("0.001").expect("decimal")),
        max_qty: None,
        step_size: Some(Decimal::from_str("0.001").expect("decimal")),
        market_min_qty: Some(Decimal::from_str("0.001").expect("decimal")),
        market_max_qty: None,
        market_step_size: Some(Decimal::from_str("0.001").expect("decimal")),
        min_notional: Some(Decimal::from(10)),
        tick_size: Some(Decimal::from_str("0.01").expect("decimal")),
        min_price: Some(Decimal::from_str("0.01").expect("decimal")),
        max_price: None,
    }
}

fn decimal(text: &str) -> Decimal {
    Decimal::from_str(text).expect("decimal")
}

fn reference_bar() -> Candle {
    Candle {
        open_time_ms: 0,
        close_time_ms: 59_999,
        open: Decimal::from(10_000),
        high: Decimal::from(10_000),
        low: Decimal::from(10_000),
        close: Decimal::from(10_000),
        volume: Decimal::ONE,
        trades: Some(1),
    }
}

fn run_state() -> BotRunState {
    BotRunState {
        run_id: "run-1".to_string(),
        market: market(),
        strategy_name: "strategy.py:MyStrategy".to_string(),
        strategy_config: serde_json::json!({"kind":"python"}),
        execution_mode: ExecutionMode::DryRun,
        status: RunStatus::Running,
        last_processed_open_time_ms: None,
        started_at_ms: 0,
        updated_at_ms: 0,
        stopped_at_ms: None,
        last_error: None,
        position: PositionState {
            qty: Decimal::from_str("0.0254").expect("decimal"),
            entry_price: Some(Decimal::from(9_900)),
            entry_time_ms: Some(0),
            entry_order_id: Some(VenueOrderId::new("7").expect("order id")),
        },
    }
}

#[test]
fn synthetic_buy_uses_quote_order_qty_and_rounds_down() {
    let order = synthetic_market_order(
        &rules(),
        &run_state(),
        TargetPosition::LongAllIn,
        Decimal::from(123),
        &reference_bar(),
    )
    .expect("order");

    assert_eq!(order.side, Side::Buy);
    assert_eq!(order.requested_quote_qty, Some(Decimal::from(123)));
    assert_eq!(
        order.executed_qty,
        Some(Decimal::from_str("0.012").expect("decimal"))
    );
}

#[test]
fn synthetic_sell_uses_position_qty_and_rounds_down() {
    let order = synthetic_market_order(
        &rules(),
        &run_state(),
        TargetPosition::Flat,
        Decimal::from(123),
        &reference_bar(),
    )
    .expect("order");

    assert_eq!(order.side, Side::Sell);
    assert_eq!(
        order.requested_qty,
        Some(Decimal::from_str("0.025").expect("decimal"))
    );
    assert_eq!(
        order.executed_qty,
        Some(Decimal::from_str("0.025").expect("decimal"))
    );
}

#[test]
fn synthetic_buy_floors_the_exact_quotient_onto_an_awkward_step() {
    let mut rules = rules();
    rules.market_step_size = Some(decimal("0.00001000"));
    let mut reference = reference_bar();
    reference.close = decimal("30000.03");

    let order = synthetic_market_order(
        &rules,
        &run_state(),
        TargetPosition::LongAllIn,
        Decimal::from(100),
        &reference,
    )
    .expect("order");

    // 100 / 30000.03 = 0.0033333300..., floored onto the step.
    assert_eq!(
        order.executed_qty.map(|qty| qty.to_string()),
        Some("0.00333000".to_string())
    );
    assert_eq!(
        order.cumulative_quote_qty,
        Some(decimal("0.00333") * decimal("30000.03"))
    );
}

#[test]
fn an_entry_size_below_the_minimum_notional_names_the_rule_and_the_smallest_size() {
    let error = entry_size(&rules(), Decimal::from(9)).expect_err("notional error");
    assert!(matches!(error, EngineError::InvalidConfig(_)));
    assert_eq!(
        error.to_string(),
        "invalid configuration: quote_order_qty 9 is below BTCUSDT's minimum notional of 10 \
         (min_notional); the nearest valid quote_order_qty is 10"
    );
}

#[test]
fn an_entry_size_at_or_above_the_minimum_notional_is_sent_as_it_is() {
    assert_eq!(
        entry_size(&rules(), Decimal::from(10)).expect("at minimum"),
        Decimal::from(10)
    );
    assert_eq!(
        entry_size(&rules(), decimal("100.5")).expect("above minimum"),
        decimal("100.5")
    );
}

#[test]
fn an_exit_sells_what_is_held_floored_onto_the_step() {
    let qty = exit_size(&rules(), decimal("0.0254"), decimal("0.03")).expect("exit");
    assert_eq!(qty.map(|qty| qty.to_string()), Some("0.025".to_string()));
}

#[test]
fn an_exit_of_nothing_or_dust_sends_nothing() {
    for held in ["0", "0.0004"] {
        assert_eq!(
            exit_size(&rules(), decimal(held), decimal("0.01")).expect("exit"),
            None,
            "{held}"
        );
    }
    let mut rules = rules();
    rules.market_min_qty = Some(decimal("0.005"));
    assert_eq!(
        exit_size(&rules, decimal("0.0049"), decimal("0.01")).expect("exit"),
        None
    );
}

#[test]
fn an_exit_above_the_market_maximum_fails_naming_the_largest_valid_quantity() {
    let mut rules = rules();
    rules.market_max_qty = Some(Decimal::from(1));
    let error = exit_size(&rules, decimal("2.0004"), decimal("2.0004")).expect_err("too much");
    assert!(matches!(error, EngineError::InvalidState(_)));
    assert_eq!(
        error.to_string(),
        "invalid state: the exit breaks the market's rules: sell quantity 2.0004, rounded to 2, \
         is above BTCUSDT's market-order maximum quantity of 1 (market_max_qty); the nearest \
         valid sell quantity is 1"
    );
}

#[test]
fn without_rules_an_exit_sells_what_is_held() {
    let mut rules = rules();
    rules.min_qty = None;
    rules.max_qty = None;
    rules.step_size = None;
    rules.market_min_qty = None;
    rules.market_max_qty = None;
    rules.market_step_size = None;

    let held = decimal("0.0000001");
    assert_eq!(exit_size(&rules, held, held).expect("exit"), Some(held));
    let much = Decimal::from(1_000_000);
    assert_eq!(exit_size(&rules, much, much).expect("exit"), Some(much));
}

#[test]
fn synthetic_market_order_rejects_non_positive_reference_price() {
    let mut reference = reference_bar();
    reference.close = Decimal::ZERO;

    let error = synthetic_market_order(
        &rules(),
        &run_state(),
        TargetPosition::LongAllIn,
        Decimal::from(100),
        &reference,
    )
    .expect_err("non-positive price");

    assert!(matches!(error, EngineError::InvalidState(_)));
    assert!(
        error.to_string().contains("non-positive reference price"),
        "got {error}"
    );
}
