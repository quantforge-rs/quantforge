//! A market's rules by name, and the refusal of an amount that breaks one.

use crate::model::Symbol;
use rust_decimal::Decimal;
use std::fmt;

/// One of a market's rules, named after the
/// [`SymbolRules`](super::SymbolRules) field that holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SymbolRule {
    /// The least quantity an order takes.
    MinQty,
    /// The most quantity an order takes.
    MaxQty,
    /// The step an order's quantity is a whole multiple of.
    StepSize,
    /// The least quantity a market order takes.
    MarketMinQty,
    /// The most quantity a market order takes.
    MarketMaxQty,
    /// The step a market order's quantity is a whole multiple of.
    MarketStepSize,
    /// The least an order is worth in the quote asset.
    MinNotional,
    /// The tick a limit price is a whole multiple of.
    TickSize,
    /// The least limit price an order takes.
    MinPrice,
    /// The most limit price an order takes.
    MaxPrice,
}

impl SymbolRule {
    /// The rule's name: the name of the field that holds it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MinQty => "min_qty",
            Self::MaxQty => "max_qty",
            Self::StepSize => "step_size",
            Self::MarketMinQty => "market_min_qty",
            Self::MarketMaxQty => "market_max_qty",
            Self::MarketStepSize => "market_step_size",
            Self::MinNotional => "min_notional",
            Self::TickSize => "tick_size",
            Self::MinPrice => "min_price",
            Self::MaxPrice => "max_price",
        }
    }

    /// The rule in words.
    pub fn describe(self) -> &'static str {
        match self {
            Self::MinQty => "minimum quantity",
            Self::MaxQty => "maximum quantity",
            Self::StepSize => "quantity step",
            Self::MarketMinQty => "market-order minimum quantity",
            Self::MarketMaxQty => "market-order maximum quantity",
            Self::MarketStepSize => "market-order quantity step",
            Self::MinNotional => "minimum notional",
            Self::TickSize => "price tick",
            Self::MinPrice => "minimum price",
            Self::MaxPrice => "maximum price",
        }
    }

    /// What the rule measures: a quantity, a notional or a price.
    pub fn measure(self) -> &'static str {
        match self {
            Self::MinQty
            | Self::MaxQty
            | Self::StepSize
            | Self::MarketMinQty
            | Self::MarketMaxQty
            | Self::MarketStepSize => "quantity",
            Self::MinNotional => "notional",
            Self::TickSize | Self::MinPrice | Self::MaxPrice => "price",
        }
    }

    /// Whether the rule sets a maximum.
    pub fn is_maximum(self) -> bool {
        matches!(self, Self::MaxQty | Self::MarketMaxQty | Self::MaxPrice)
    }

    /// Whether the rule sets a grid: a step or a tick.
    pub fn is_grid(self) -> bool {
        matches!(self, Self::StepSize | Self::MarketStepSize | Self::TickSize)
    }
}

impl fmt::Display for SymbolRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An amount a market's rules refuse: the rule it breaks, and the nearest
/// amount they take in its place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleBreach {
    pub symbol: Symbol,
    /// The rule the amount breaks.
    pub rule: SymbolRule,
    /// The amount asked for.
    pub asked: Decimal,
    /// The amount on the market's grid: what would have been sent. Zero
    /// where nothing is left of it; the amount asked for where no decimal
    /// holds it on the grid.
    pub rounded: Decimal,
    /// The rule's value.
    pub limit: Decimal,
    /// The nearest amount the market takes: the smallest for an amount too
    /// small, the largest for one too large. `None` where its rules leave
    /// none.
    pub nearest: Option<Decimal>,
}

impl RuleBreach {
    /// Whether the amount is refused for being too large rather than too
    /// small: above a maximum, or beyond what a decimal holds on the grid.
    pub fn is_too_large(&self) -> bool {
        self.rule.is_maximum() || self.beyond_grid()
    }

    /// The refusal as a sentence about `subject`, the name the amount goes
    /// by where it is refused, such as `quote_order_qty` or `sell quantity`:
    /// the amount, the rule it breaks by name, and the nearest amount the
    /// market takes.
    pub fn worded(&self, subject: &str) -> String {
        let Self {
            symbol,
            rule,
            asked,
            rounded,
            limit,
            nearest,
        } = self;
        let (asked, rounded) = (asked.normalize(), rounded.normalize());
        let broken = format!(
            "{symbol}'s {} of {} ({rule})",
            rule.describe(),
            limit.normalize()
        );
        let mut text = if self.beyond_grid() {
            format!("{subject} {asked} is too large to round onto {broken}")
        } else {
            let relation = if rule.is_maximum() { "above" } else { "below" };
            let rounded = if rounded == asked {
                String::new()
            } else {
                format!(", rounded to {rounded},")
            };
            format!("{subject} {asked}{rounded} is {relation} {broken}")
        };
        match nearest {
            Some(nearest) => text.push_str(&format!(
                "; the nearest valid {subject} is {}",
                nearest.normalize()
            )),
            None if !self.beyond_grid() => {
                text.push_str(&format!("; no {subject} meets {symbol}'s rules"));
            }
            None => {}
        }
        text
    }

    /// Whether the grid refuses the amount for being beyond what a decimal
    /// holds on it, rather than for rounding to nothing.
    fn beyond_grid(&self) -> bool {
        self.rule.is_grid() && !self.rounded.is_zero()
    }
}

impl fmt::Display for RuleBreach {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.worded(self.rule.measure()))
    }
}

impl std::error::Error for RuleBreach {}
