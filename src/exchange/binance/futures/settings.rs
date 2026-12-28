//! What an account has set for an instrument, and what Binance allows it:
//! the position mode, the margin mode and the leverage; the account's own
//! leverage brackets; and its fee rates.
//!
//! - **The position mode** is one setting for the whole account, and since
//!   2026-06-30 for both lines: `dualSidePosition`.
//! - **The margin mode and the leverage** are kept per symbol. USDⓈ-M says
//!   them in `symbolConfig` (`CROSSED` or `ISOLATED`, and a whole number),
//!   COIN-M in each row of `positionRisk` (`cross` or `isolated`, and a
//!   string).
//! - **A bracket** is the largest position its leverage allows: USDⓈ-M caps
//!   the notional, in the quote asset, and COIN-M the quantity, in the base
//!   coin, which are each line's settlement asset. Both come as whole JSON
//!   numbers. `notionalCoef`, the multiplier Binance lists for an account
//!   whose brackets it adjusted, is not applied: no page says whether the
//!   caps already include it, and Binance's own refusal stays the last word.
//! - **A fee rate** is a fraction: `0.0004` is 0.04 %.

use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;

use super::wire::{self, Exact, unreadable};
use crate::ExchangeError;
use crate::model::futures::{FeeRates, LeverageBracket, MarginMode, PositionMode};
use crate::model::{Category, InstrumentId, Leverage, Money};

/// How an account holds one instrument: at what leverage, on which margin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Mode {
    pub(super) leverage: Leverage,
    pub(super) margin_mode: MarginMode,
}

#[derive(Debug, Deserialize)]
struct SymbolConfig {
    symbol: String,
    #[serde(rename = "marginType")]
    margin_type: String,
    leverage: u64,
}

#[derive(Debug, Deserialize)]
struct Dual {
    #[serde(rename = "dualSidePosition")]
    dual_side_position: bool,
}

#[derive(Debug, Deserialize)]
struct AccountConfig {
    #[serde(rename = "dualSidePosition")]
    dual_side_position: bool,
    #[serde(rename = "multiAssetsMargin")]
    multi_assets_margin: bool,
}

#[derive(Debug, Deserialize)]
struct Brackets {
    symbol: String,
    brackets: Vec<Bracket>,
}

#[derive(Debug, Deserialize)]
struct Bracket {
    #[serde(rename = "initialLeverage")]
    initial_leverage: u64,
    /// USDⓈ-M's cap, on the notional.
    #[serde(rename = "notionalCap")]
    notional_cap: Option<u64>,
    /// COIN-M's, on the quantity of the base coin.
    #[serde(rename = "qtyCap")]
    qty_cap: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct Commission {
    symbol: String,
    #[serde(rename = "makerCommissionRate")]
    maker: Exact,
    #[serde(rename = "takerCommissionRate")]
    taker: Exact,
}

#[derive(Debug, Deserialize)]
struct LeverageSet {
    symbol: String,
    leverage: u64,
}

/// The margin mode Binance spells `text`: `CROSSED` and `ISOLATED` on
/// USDⓈ-M, `cross` and `isolated` on COIN-M.
pub(super) fn margin_mode(text: &str) -> Result<MarginMode, ExchangeError> {
    match text.to_ascii_uppercase().as_str() {
        "CROSSED" | "CROSS" => Ok(MarginMode::Cross),
        "ISOLATED" => Ok(MarginMode::Isolated),
        _ => Err(unreadable(format!(
            "binance names a margin type {text:?}, which is neither cross nor isolated"
        ))),
    }
}

/// A whole leverage, as Binance writes one.
pub(super) fn whole_leverage(leverage: u64) -> Result<Leverage, ExchangeError> {
    Ok(Leverage::new(Decimal::from(leverage))?)
}

fn position_mode(dual_side_position: bool) -> PositionMode {
    if dual_side_position {
        PositionMode::Hedge
    } else {
        PositionMode::OneWay
    }
}

/// The account's position mode, out of `GET …/positionSide/dual`.
pub(super) fn position_mode_of(answer: Value) -> Result<PositionMode, ExchangeError> {
    let dual: Dual = wire::decode(answer, "position mode")?;
    Ok(position_mode(dual.dual_side_position))
}

/// The account's position mode, and whether it pools its collateral in USD,
/// out of USDⓈ-M's `GET /fapi/v1/accountConfig`.
pub(super) fn account_modes(answer: Value) -> Result<(PositionMode, bool), ExchangeError> {
    let config: AccountConfig = wire::decode(answer, "account configuration")?;
    Ok((
        position_mode(config.dual_side_position),
        config.multi_assets_margin,
    ))
}

/// Each symbol's mode, out of USDⓈ-M's `GET /fapi/v1/symbolConfig`.
pub(super) fn symbol_configs(answer: Value) -> Result<Vec<(String, Mode)>, ExchangeError> {
    let configs: Vec<SymbolConfig> = wire::decode(answer, "symbol configuration")?;
    configs
        .into_iter()
        .map(|config| {
            let mode = Mode {
                leverage: whole_leverage(config.leverage)?,
                margin_mode: margin_mode(&config.margin_type)?,
            };
            Ok((config.symbol, mode))
        })
        .collect()
}

/// The mode `configs` give `symbol`, which Binance configures for every
/// symbol it lists.
pub(super) fn mode_of(configs: &[(String, Mode)], symbol: &str) -> Result<Mode, ExchangeError> {
    configs
        .iter()
        .find(|(configured, _)| configured == symbol)
        .map(|(_, mode)| *mode)
        .ok_or_else(|| {
            ExchangeError::api(
                crate::ExchangeErrorKind::UnknownSymbol,
                None,
                format!("binance gave no configuration of {symbol}"),
            )
        })
}

/// The account's leverage brackets for `instrument`, in Binance's order:
/// the highest leverage first, with the smallest position.
pub(super) fn brackets(
    instrument: &InstrumentId,
    answer: Value,
) -> Result<Vec<LeverageBracket>, ExchangeError> {
    let symbol = instrument.symbol.as_str();
    let listed: Vec<Brackets> =
        wire::decode(Value::Array(wire::rows(answer)), "leverage brackets")?;
    let listed = listed
        .into_iter()
        .find(|listed| listed.symbol == symbol)
        .ok_or_else(|| unreadable(format!("binance gave no leverage brackets of {symbol}")))?;
    listed
        .brackets
        .into_iter()
        .map(|bracket| {
            let (cap, field) = match instrument.category() {
                Category::Inverse => (bracket.qty_cap, "qtyCap"),
                Category::Spot | Category::Linear => (bracket.notional_cap, "notionalCap"),
            };
            let cap = cap.ok_or_else(|| {
                unreadable(format!("a leverage bracket of {symbol} states no {field}"))
            })?;
            Ok(LeverageBracket {
                max_leverage: whole_leverage(bracket.initial_leverage)?,
                cap: Money::new(Decimal::from(cap), instrument.settle.clone()),
            })
        })
        .collect()
}

/// The account's fee rates on `instrument`.
pub(super) fn fee_rates(
    instrument: &InstrumentId,
    answer: Value,
) -> Result<FeeRates, ExchangeError> {
    let commission: Commission = wire::decode(answer, "commission rate")?;
    named(instrument, &commission.symbol, "commission rate")?;
    Ok(FeeRates {
        maker: commission.maker.0,
        taker: commission.taker.0,
    })
}

/// The leverage Binance answers a change of `instrument`'s with.
pub(super) fn leverage_set(
    instrument: &InstrumentId,
    answer: Value,
) -> Result<Leverage, ExchangeError> {
    let set: LeverageSet = wire::decode(answer, "leverage")?;
    named(instrument, &set.symbol, "leverage")?;
    whole_leverage(set.leverage)
}

/// Refuses an answer that is another symbol's than `instrument`'s.
fn named(instrument: &InstrumentId, symbol: &str, what: &str) -> Result<(), ExchangeError> {
    if symbol == instrument.symbol.as_str() {
        return Ok(());
    }
    Err(unreadable(format!(
        "binance answered with the {what} of {symbol}, not of {}",
        instrument.symbol
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Asset, ExchangeId, Symbol};
    use serde_json::json;

    fn instrument(exchange: ExchangeId, symbol: &str, settle: &str) -> InstrumentId {
        let symbol = Symbol::new(symbol).expect("symbol");
        InstrumentId::new(exchange, symbol, Asset::new(settle).expect("asset"))
    }

    #[test]
    fn each_line_spells_its_margin_types_its_own_way_and_nothing_else_is_one() {
        for (text, mode) in [
            ("CROSSED", MarginMode::Cross),
            ("ISOLATED", MarginMode::Isolated),
            ("cross", MarginMode::Cross),
            ("isolated", MarginMode::Isolated),
        ] {
            assert_eq!(margin_mode(text).expect("a mode"), mode);
        }
        for text in ["", "PORTFOLIO", "crossed-ish"] {
            assert!(margin_mode(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn the_position_mode_is_read_from_either_endpoint_and_never_assumed() {
        let dual = |dual: bool| json!({ "dualSidePosition": dual });
        assert_eq!(
            position_mode_of(dual(false)).expect("mode"),
            PositionMode::OneWay
        );
        assert_eq!(
            position_mode_of(dual(true)).expect("mode"),
            PositionMode::Hedge
        );
        assert!(position_mode_of(json!({})).is_err());
        let config = json!({ "feeTier": 0, "dualSidePosition": true, "multiAssetsMargin": false });
        assert_eq!(
            account_modes(config).expect("modes"),
            (PositionMode::Hedge, false)
        );
        assert!(account_modes(json!({ "dualSidePosition": false })).is_err());
    }

    #[test]
    fn a_symbols_mode_is_its_own_configuration_or_an_unknown_symbol() {
        let configs = symbol_configs(json!([
            { "symbol": "BTCUSDT", "marginType": "CROSSED", "isAutoAddMargin": false, "leverage": 21, "maxNotionalValue": "1000000" },
            { "symbol": "SOLUSDT", "marginType": "ISOLATED", "isAutoAddMargin": false, "leverage": 5, "maxNotionalValue": "250000" },
        ]))
        .expect("configurations");
        let mode = mode_of(&configs, "SOLUSDT").expect("a mode");
        assert_eq!(mode.leverage.to_string(), "5");
        assert_eq!(mode.margin_mode, MarginMode::Isolated);
        let error = mode_of(&configs, "ETHUSDT").expect_err("no configuration");
        assert_eq!(error.kind(), crate::ExchangeErrorKind::UnknownSymbol);
        // A leverage with a fraction, or below 1, is not one Binance sets.
        for leverage in [json!(2.5), json!(0), json!("20")] {
            let row =
                json!([{ "symbol": "BTCUSDT", "marginType": "CROSSED", "leverage": leverage }]);
            assert!(symbol_configs(row.clone()).is_err(), "{row}");
        }
    }

    #[test]
    fn a_bracket_caps_the_notional_on_one_line_and_the_coin_quantity_on_the_other() {
        let linear = instrument(ExchangeId::BinanceLinear, "ETHUSDT", "USDT");
        let listed = json!([{ "symbol": "ETHUSDT", "notionalCoef": 1.5, "brackets": [
            { "bracket": 1, "initialLeverage": 75, "notionalCap": 10000, "notionalFloor": 0, "maintMarginRatio": 0.0065, "cum": 0 },
            { "bracket": 2, "initialLeverage": 50, "notionalCap": 50000, "notionalFloor": 10000, "maintMarginRatio": 0.01, "cum": 35 },
        ] }]);
        let tiers = brackets(&linear, listed).expect("brackets");
        let said: Vec<String> = tiers
            .iter()
            .map(|tier| format!("{}x {}", tier.max_leverage, tier.cap))
            .collect();
        assert_eq!(said, ["75x 10000 USDT", "50x 50000 USDT"]);

        let inverse = instrument(ExchangeId::BinanceInverse, "BTCUSD_PERP", "BTC");
        // One symbol's brackets come as an object too.
        let listed = json!({ "symbol": "BTCUSD_PERP", "brackets": [
            { "bracket": 1, "initialLeverage": 125, "qtyCap": 50, "qtylFloor": 0, "maintMarginRatio": 0.004, "cum": 0 },
        ] });
        let tiers = brackets(&inverse, listed.clone()).expect("brackets");
        assert_eq!(
            format!("{}x {}", tiers[0].max_leverage, tiers[0].cap),
            "125x 50 BTC"
        );
        // A cap in the other line's unit is not this line's cap.
        assert!(brackets(&linear, listed).is_err());
        let fractional = json!([{ "symbol": "ETHUSDT", "brackets": [{ "initialLeverage": 75, "notionalCap": 10000.5 }] }]);
        assert!(brackets(&linear, fractional).is_err());
    }

    #[test]
    fn fees_and_a_leverage_answer_are_read_for_the_instrument_asked_alone() {
        let linear = instrument(ExchangeId::BinanceLinear, "BTCUSDT", "USDT");
        let commission = json!({ "symbol": "BTCUSDT", "makerCommissionRate": "0.0002", "takerCommissionRate": "0.0004", "rpiCommissionRate": "0.00005" });
        let fees = fee_rates(&linear, commission).expect("fees");
        assert_eq!(
            (fees.maker.to_string(), fees.taker.to_string()),
            ("0.0002".into(), "0.0004".into())
        );
        let set = json!({ "leverage": 21, "maxNotionalValue": "1000000", "symbol": "BTCUSDT" });
        assert_eq!(
            leverage_set(&linear, set).expect("a leverage").to_string(),
            "21"
        );
        let other = json!({ "leverage": 21, "maxNotionalValue": "1000000", "symbol": "ETHUSDT" });
        assert_eq!(
            leverage_set(&linear, other)
                .expect_err("another symbol")
                .to_string(),
            "invalid response: binance answered with the leverage of ETHUSDT, not of BTCUSDT"
        );
    }
}
