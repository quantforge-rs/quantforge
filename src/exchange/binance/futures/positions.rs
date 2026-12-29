//! A position as Binance's futures report one, read into the shared
//! [`PositionSnapshot`]. No one endpoint says all of it, so fields are
//! joined, and a field one endpoint leaves out is looked for in the other
//! before it is called unreported.
//!
//! - **USDⓈ-M** lists a symbol in `GET /fapi/v3/positionRisk` only while it
//!   has a position or an open order, and says neither its leverage nor its
//!   margin type there: both come from `symbolConfig`. A symbol with no row
//!   is flat.
//! - **COIN-M** lists every trading symbol in `GET /dapi/v1/positionRisk`,
//!   flat or not, with its leverage and margin type. A position's notional
//!   and its margin under cross margin are in `GET /dapi/v1/account`.
//!
//! What a row says, on either line:
//!
//! - **The side** is the sign of `positionAmt`, and the size its magnitude:
//!   base asset on USDⓈ-M, whole contracts on COIN-M. `positionSide` is
//!   Binance's own field and stays here: `BOTH` is one-way mode, and a
//!   `LONG` or `SHORT` row is a hedge-mode account's, which is refused.
//! - **Money** is in the settlement asset: the margin asset on USDⓈ-M, the
//!   coin on COIN-M. A notional is stated without its sign, since the side
//!   says which way.
//! - **The margin** is `isolatedMargin` under isolated margin, and the
//!   position's initial margin under cross.
//! - **A liquidation price of 0** on an open position is Binance's way of
//!   saying there is none; a flat position has none to report.
//! - **A stop** is no part of a position here: the protection port reads it.

use serde::Deserialize;
use serde_json::Value;

use super::settings::{self, Mode};
use super::wire::{self, Exact, unreadable};
use crate::ExchangeError;
use crate::model::futures::{Exposure, Liquidation, LiquidationGap, MarginMode, PositionSnapshot};
use crate::model::{InstrumentId, PositionSide, Price, Quantity, TimestampMs};

/// The `positionSide` of a one-way position.
const ONE_WAY: &str = "BOTH";

/// A row of USDⓈ-M's `GET /fapi/v3/positionRisk`.
#[derive(Debug, Deserialize)]
pub(super) struct LinearRow {
    pub(super) symbol: String,
    #[serde(rename = "positionSide")]
    position_side: String,
    #[serde(rename = "positionAmt")]
    position_amt: Exact,
    #[serde(rename = "entryPrice")]
    entry_price: Exact,
    #[serde(rename = "markPrice")]
    mark_price: Exact,
    #[serde(rename = "unRealizedProfit")]
    unrealized_profit: Exact,
    #[serde(rename = "liquidationPrice")]
    liquidation_price: Exact,
    #[serde(rename = "isolatedMargin")]
    isolated_margin: Exact,
    notional: Exact,
    #[serde(rename = "marginAsset")]
    pub(super) margin_asset: String,
    #[serde(rename = "positionInitialMargin")]
    position_initial_margin: Exact,
}

/// A row of COIN-M's `GET /dapi/v1/positionRisk`.
#[derive(Debug, Deserialize)]
pub(super) struct InverseRow {
    pub(super) symbol: String,
    #[serde(rename = "positionSide")]
    position_side: String,
    #[serde(rename = "positionAmt")]
    position_amt: Exact,
    #[serde(rename = "entryPrice")]
    entry_price: Exact,
    #[serde(rename = "markPrice")]
    mark_price: Exact,
    #[serde(rename = "unRealizedProfit")]
    unrealized_profit: Exact,
    #[serde(rename = "liquidationPrice")]
    liquidation_price: Exact,
    leverage: Exact,
    #[serde(rename = "marginType")]
    margin_type: String,
    #[serde(rename = "isolatedMargin")]
    isolated_margin: Exact,
    /// Not among the fields its page documents; read where it is there.
    #[serde(rename = "notionalValue")]
    notional_value: Option<Exact>,
}

/// A position of COIN-M's `GET /dapi/v1/account`.
#[derive(Debug, Deserialize)]
pub(super) struct InverseHeld {
    symbol: String,
    #[serde(rename = "positionSide")]
    position_side: String,
    #[serde(rename = "notionalValue")]
    notional_value: Exact,
    #[serde(rename = "positionInitialMargin")]
    position_initial_margin: Exact,
}

#[derive(Debug, Deserialize)]
struct InverseAccount {
    positions: Vec<InverseHeld>,
}

/// What Binance says of one position in one-way mode, whichever endpoints
/// said it.
#[derive(Debug)]
pub(super) struct Figures {
    amount: Exact,
    entry_price: Exact,
    mark_price: Exact,
    liquidation_price: Exact,
    unrealized_profit: Exact,
    notional: Option<Exact>,
    margin: Option<Exact>,
}

impl Figures {
    /// Whether they are of a position that holds something.
    pub(super) fn is_open(&self) -> bool {
        !self.amount.0.is_zero()
    }
}

impl LinearRow {
    /// Whether the row is of a position that holds something: one with an
    /// open order alone is listed too.
    pub(super) fn holds(&self) -> bool {
        !self.position_amt.0.is_zero()
    }

    /// What the row holds: below zero for a short.
    pub(super) fn amount(&self) -> Exact {
        self.position_amt
    }

    pub(super) fn figures(&self, margin_mode: MarginMode) -> Figures {
        Figures {
            amount: self.position_amt,
            entry_price: self.entry_price,
            mark_price: self.mark_price,
            liquidation_price: self.liquidation_price,
            unrealized_profit: self.unrealized_profit,
            notional: Some(self.notional),
            margin: Some(match margin_mode {
                MarginMode::Isolated => self.isolated_margin,
                MarginMode::Cross => self.position_initial_margin,
            }),
        }
    }
}

impl InverseRow {
    /// Whether the row is of a position that holds something: COIN-M lists
    /// every trading symbol, flat or not.
    pub(super) fn holds(&self) -> bool {
        !self.position_amt.0.is_zero()
    }

    /// What the row holds: below zero for a short.
    pub(super) fn amount(&self) -> Exact {
        self.position_amt
    }

    /// The leverage and the margin type the row states.
    pub(super) fn mode(&self) -> Result<Mode, ExchangeError> {
        Ok(Mode {
            leverage: crate::model::Leverage::new(self.leverage.0)?,
            margin_mode: settings::margin_mode(&self.margin_type)?,
        })
    }

    /// The row's figures, with what the account's own list of positions
    /// adds for the same symbol.
    pub(super) fn figures(&self, margin_mode: MarginMode, held: Option<&InverseHeld>) -> Figures {
        Figures {
            amount: self.position_amt,
            entry_price: self.entry_price,
            mark_price: self.mark_price,
            liquidation_price: self.liquidation_price,
            unrealized_profit: self.unrealized_profit,
            notional: self.notional_value.or(held.map(|held| held.notional_value)),
            margin: match margin_mode {
                MarginMode::Isolated => Some(self.isolated_margin),
                MarginMode::Cross => held.map(|held| held.position_initial_margin),
            },
        }
    }
}

/// The rows of USDⓈ-M's `positionRisk`, which must all be one-way.
pub(super) fn linear_rows(answer: Value) -> Result<Vec<LinearRow>, ExchangeError> {
    let rows: Vec<LinearRow> = wire::decode(answer, "positions")?;
    one_way(rows.iter().map(|row| (&row.symbol, &row.position_side)))?;
    Ok(rows)
}

/// The rows of COIN-M's `positionRisk`, which must all be one-way.
pub(super) fn inverse_rows(answer: Value) -> Result<Vec<InverseRow>, ExchangeError> {
    let rows: Vec<InverseRow> = wire::decode(answer, "positions")?;
    one_way(rows.iter().map(|row| (&row.symbol, &row.position_side)))?;
    Ok(rows)
}

/// The rows of COIN-M's `positionRisk` as an account in either position
/// mode has them: for reading an instrument's settings, which a hedge-mode
/// account has too.
pub(super) fn inverse_rows_of_any_mode(answer: Value) -> Result<Vec<InverseRow>, ExchangeError> {
    wire::decode(answer, "positions")
}

/// The one-way row of `symbol` among `rows`.
pub(super) fn inverse_row<'a>(rows: &'a [InverseRow], symbol: &str) -> Option<&'a InverseRow> {
    rows.iter()
        .find(|row| row.symbol == symbol && row.position_side == ONE_WAY)
}

/// A row of `symbol` on any side: every side of a symbol states the one
/// leverage and margin type the symbol has.
pub(super) fn inverse_row_of_any_side<'a>(
    rows: &'a [InverseRow],
    symbol: &str,
) -> Option<&'a InverseRow> {
    rows.iter().find(|row| row.symbol == symbol)
}

/// The positions COIN-M's `GET /dapi/v1/account` lists.
pub(super) fn inverse_held(account: Value) -> Result<Vec<InverseHeld>, ExchangeError> {
    let account: InverseAccount = wire::decode(account, "futures account")?;
    Ok(account.positions)
}

/// What the account's list says of `symbol`'s one-way position.
pub(super) fn held_of<'a>(held: &'a [InverseHeld], symbol: &str) -> Option<&'a InverseHeld> {
    held.iter()
        .find(|held| held.symbol == symbol && held.position_side == ONE_WAY)
}

/// Refuses rows of an account in hedge mode, which holds a long and a short
/// position of one symbol: one-way mode has neither side to put them in.
fn one_way<'a>(
    mut sides: impl Iterator<Item = (&'a String, &'a String)>,
) -> Result<(), ExchangeError> {
    match sides.find(|(_, side)| *side != ONE_WAY) {
        None => Ok(()),
        Some((symbol, side)) => Err(unreadable(format!(
            "binance reports a {side} position side of {symbol}, which only an account in hedge \
             mode has: QuantForge trades one-way mode alone, and never switches the mode itself"
        ))),
    }
}

/// `instrument`'s position at `mode`, read at `observed_at_ms`: what
/// `figures` say of it, or a flat one where Binance listed none.
pub(super) fn snapshot(
    instrument: InstrumentId,
    mode: Mode,
    figures: Option<Figures>,
    observed_at_ms: TimestampMs,
) -> Result<PositionSnapshot, ExchangeError> {
    let symbol = instrument.symbol.clone();
    let settle = instrument.settle.clone();
    let exposure = match &figures {
        Some(figures) if figures.is_open() => Some(Exposure {
            side: if figures.amount.0.is_sign_negative() {
                PositionSide::Short
            } else {
                PositionSide::Long
            },
            size: Quantity::for_category(instrument.category(), figures.amount.magnitude())?,
            entry_price: Price::new(figures.entry_price.0).map_err(|_| {
                unreadable(format!(
                    "binance gave the open position of {symbol} an entry price of {}",
                    figures.entry_price.0
                ))
            })?,
        }),
        _ => None,
    };
    let liquidation = match (&exposure, &figures) {
        (Some(_), Some(figures)) => match figures.liquidation_price.price() {
            Some(price) => Liquidation::Price(price),
            None => Liquidation::Unavailable(LiquidationGap::ReportedZero),
        },
        _ => Liquidation::Unavailable(LiquidationGap::NoPosition),
    };
    let stated = |amount: Option<Exact>| amount.map(|amount| amount.of(&settle));
    Ok(PositionSnapshot {
        instrument,
        exposure,
        notional: figures
            .as_ref()
            .and_then(|figures| figures.notional)
            .map(|notional| Exact(notional.magnitude()).of(&settle)),
        leverage: mode.leverage,
        margin_mode: mode.margin_mode,
        mark_price: figures
            .as_ref()
            .and_then(|figures| figures.mark_price.price()),
        liquidation,
        unrealized_pnl: stated(figures.as_ref().map(|figures| figures.unrealized_profit)),
        margin: stated(figures.as_ref().and_then(|figures| figures.margin)),
        observed_at_ms,
    })
}

#[cfg(test)]
mod tests;
