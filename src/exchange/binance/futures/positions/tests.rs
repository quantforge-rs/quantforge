//! A position row read on each line: its side and size, its money, a flat
//! one, what COIN-M joins from its account, and the rows of a hedge-mode
//! account.

use super::*;
use crate::model::{Asset, ExchangeId, Leverage, Symbol};
use rust_decimal::Decimal;
use serde_json::json;

fn instrument(exchange: ExchangeId, symbol: &str, settle: &str) -> InstrumentId {
    let symbol = Symbol::new(symbol).expect("symbol");
    InstrumentId::new(exchange, symbol, Asset::new(settle).expect("asset"))
}

fn mode(leverage: u32, margin_mode: MarginMode) -> Mode {
    Mode {
        leverage: Leverage::new(Decimal::from(leverage)).expect("leverage"),
        margin_mode,
    }
}

fn linear_row(amount: &str, liquidation: &str) -> Value {
    json!({
        "symbol": "ADAUSDT", "positionSide": "BOTH", "positionAmt": amount,
        "entryPrice": "0.385", "breakEvenPrice": "0.385077", "markPrice": "0.41047590",
        "unRealizedProfit": "-0.76427700", "liquidationPrice": liquidation,
        "isolatedMargin": "0.61000000", "notional": "-12.31427700", "marginAsset": "USDT",
        "isolatedWallet": "0", "initialMargin": "0.61571385", "maintMargin": "0.08004280",
        "positionInitialMargin": "0.61571385", "openOrderInitialMargin": "0", "adl": 2,
        "bidNotional": "0", "askNotional": "0", "updateTime": 1_720_736_417_660_i64
    })
}

#[test]
fn a_negative_amount_is_a_short_of_its_magnitude_with_money_in_the_margin_asset() {
    let ada = instrument(ExchangeId::BinanceLinear, "ADAUSDT", "USDT");
    let rows = linear_rows(json!([linear_row("-30", "0.52210000")])).expect("rows");
    let figures = rows[0].figures(MarginMode::Isolated);
    let position =
        snapshot(ada, mode(5, MarginMode::Isolated), Some(figures), 9).expect("a position");
    let exposure = position.exposure.expect("exposure");
    assert_eq!(exposure.side, PositionSide::Short);
    assert_eq!(exposure.size.to_string(), "30");
    assert_eq!(exposure.entry_price.to_string(), "0.385");
    assert_eq!(
        position.notional.expect("notional").to_string(),
        "12.31427700 USDT"
    );
    assert_eq!(
        position.unrealized_pnl.expect("pnl").to_string(),
        "-0.76427700 USDT"
    );
    assert_eq!(
        position.margin.expect("margin").to_string(),
        "0.61000000 USDT"
    );
    assert_eq!(position.mark_price.expect("mark").to_string(), "0.41047590");
    assert_eq!(position.liquidation.to_string(), "0.52210000");
    assert_eq!(position.observed_at_ms, 9);
}

#[test]
fn cross_margin_is_the_positions_initial_margin_and_a_zero_liquidation_says_why() {
    let ada = instrument(ExchangeId::BinanceLinear, "ADAUSDT", "USDT");
    let rows = linear_rows(json!([linear_row("30", "0")])).expect("rows");
    let figures = rows[0].figures(MarginMode::Cross);
    let position = snapshot(ada, mode(20, MarginMode::Cross), Some(figures), 9).expect("one");
    assert_eq!(position.side(), Some(PositionSide::Long));
    assert_eq!(
        position.margin.expect("margin").to_string(),
        "0.61571385 USDT"
    );
    assert_eq!(
        position.liquidation,
        Liquidation::Unavailable(LiquidationGap::ReportedZero)
    );
}

#[test]
fn a_symbol_binance_lists_no_row_for_is_flat_at_its_configured_mode() {
    let ada = instrument(ExchangeId::BinanceLinear, "ADAUSDT", "USDT");
    let flat = snapshot(ada.clone(), mode(7, MarginMode::Cross), None, 9).expect("flat");
    assert!(flat.is_flat());
    assert_eq!(flat.leverage.to_string(), "7");
    assert_eq!(
        flat.liquidation,
        Liquidation::Unavailable(LiquidationGap::NoPosition)
    );
    assert_eq!(
        (flat.notional, flat.mark_price, flat.margin),
        (None, None, None)
    );
    // A row with nothing held, as one with an open order alone has.
    let rows = linear_rows(json!([linear_row("0.000", "0")])).expect("rows");
    let figures = rows[0].figures(MarginMode::Cross);
    assert!(!figures.is_open());
    let flat = snapshot(ada, mode(7, MarginMode::Cross), Some(figures), 9).expect("flat");
    assert!(flat.exposure.is_none());
    assert_eq!(
        flat.liquidation,
        Liquidation::Unavailable(LiquidationGap::NoPosition)
    );
}

fn coin_m_row(amount: &str, margin_type: &str) -> Value {
    json!({
        "symbol": "BTCUSD_PERP", "positionAmt": amount, "entryPrice": "48000.0",
        "breakEvenPrice": "48012.5", "markPrice": "48701.90000000",
        "unRealizedProfit": "0.00030012", "liquidationPrice": "39812.4", "leverage": "20",
        "maxQty": "50", "marginType": margin_type, "isolatedMargin": "0.00104000",
        "isAutoAddMargin": "false", "positionSide": "BOTH", "updateTime": 0
    })
}

#[test]
fn coin_m_counts_whole_contracts_and_joins_its_notional_from_the_account() {
    let perpetual = instrument(ExchangeId::BinanceInverse, "BTCUSD_PERP", "BTC");
    let rows = inverse_rows(json!([coin_m_row("-10", "cross")])).expect("rows");
    let row = inverse_row_of(&rows);
    let held = inverse_held(json!({ "assets": [], "positions": [
        { "symbol": "BTCUSD_PERP", "positionSide": "BOTH", "notionalValue": "-0.02053308", "positionInitialMargin": "0.00102665" },
        { "symbol": "ETHUSD_PERP", "positionSide": "BOTH", "notionalValue": "0", "positionInitialMargin": "0" },
    ] }))
    .expect("held");
    let mode = row.mode().expect("a mode");
    let figures = row.figures(mode.margin_mode, held_of(&held, "BTCUSD_PERP"));
    let position = snapshot(perpetual.clone(), mode, Some(figures), 3).expect("a position");
    let exposure = position.exposure.expect("exposure");
    assert_eq!(
        (exposure.side, exposure.size.to_string()),
        (PositionSide::Short, "10 contracts".into())
    );
    assert_eq!(
        position.notional.expect("notional").to_string(),
        "0.02053308 BTC"
    );
    assert_eq!(
        position.margin.expect("margin").to_string(),
        "0.00102665 BTC"
    );
    assert_eq!(
        position.unrealized_pnl.expect("pnl").to_string(),
        "0.00030012 BTC"
    );
    assert_eq!(position.leverage.to_string(), "20");

    // Without the account's row, what only it says stays unreported.
    let figures = row.figures(MarginMode::Cross, None);
    let alone = snapshot(perpetual.clone(), mode, Some(figures), 3).expect("a position");
    assert_eq!((alone.notional, alone.margin), (None, None));
    // Half a contract is no position on a line that counts whole ones.
    let rows = inverse_rows(json!([coin_m_row("0.5", "isolated")])).expect("rows");
    let figures = rows[0].figures(MarginMode::Isolated, None);
    assert!(snapshot(perpetual, mode, Some(figures), 3).is_err());
}

fn inverse_row_of(rows: &[InverseRow]) -> &InverseRow {
    inverse_row(rows, "BTCUSD_PERP").expect("the row")
}

#[test]
fn a_hedge_mode_row_is_refused_where_a_position_is_read_and_kept_for_the_settings() {
    let mut long = coin_m_row("3", "isolated");
    long["positionSide"] = json!("LONG");
    let rows = json!([coin_m_row("0", "isolated"), long]);
    let error = inverse_rows(rows.clone()).expect_err("hedge mode");
    assert_eq!(
        error.to_string(),
        "invalid response: binance reports a LONG position side of BTCUSD_PERP, which only \
         an account in hedge mode has: QuantForge trades one-way mode alone, and never \
         switches the mode itself"
    );
    let rows = inverse_rows_of_any_mode(rows).expect("rows");
    assert_eq!(
        inverse_row_of(&rows).mode().expect("mode").margin_mode,
        MarginMode::Isolated
    );
    let long_alone = &rows[1..];
    assert!(inverse_row(long_alone, "BTCUSD_PERP").is_none());
    let any = inverse_row_of_any_side(long_alone, "BTCUSD_PERP").expect("a row");
    assert!(any.holds());
    assert_eq!(any.mode().expect("mode").leverage.to_string(), "20");
    let mut short = linear_row("-30", "0");
    short["positionSide"] = json!("SHORT");
    assert!(linear_rows(json!([short])).is_err());
}

#[test]
fn an_open_position_without_an_entry_price_is_not_a_position() {
    let ada = instrument(ExchangeId::BinanceLinear, "ADAUSDT", "USDT");
    let mut row = linear_row("30", "0");
    row["entryPrice"] = json!("0.0");
    let rows = linear_rows(json!([row])).expect("rows");
    let figures = rows[0].figures(MarginMode::Cross);
    let error = snapshot(ada, mode(5, MarginMode::Cross), Some(figures), 9).expect_err("none");
    assert_eq!(
        error.to_string(),
        "invalid response: binance gave the open position of ADAUSDT an entry price of 0.0"
    );
}
