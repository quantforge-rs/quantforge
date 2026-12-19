//! Exchange-reported trading rules and account balances, and the one place
//! a price or a quantity is fitted to a market's rules before it is sent.
//!
//! Every exchange reports its rules into [`SymbolRules`], and every amount
//! an order carries goes through its methods: a quantity is floored onto
//! the quantity step, and a limit price moved onto the price tick toward
//! the better price, so that neither is ever worse than what was asked.
//! Whatever still breaks a limit is refused as a [`RuleBreach`] naming the
//! rule it breaks and the nearest amount the market takes. A step or a
//! tick counts from zero, as the exchanges count them: an amount is on it
//! when it is a whole multiple of it.

use super::exact::Exact;
use super::{Side, Symbol};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

mod breach;
mod funding;

pub use breach::{RuleBreach, SymbolRule};
pub use funding::Shortfall;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AssetBalance {
    pub asset: String,
    pub free: Decimal,
    pub locked: Decimal,
}

impl AssetBalance {
    pub fn total(&self) -> Decimal {
        self.free + self.locked
    }
}

/// A market's trading rules, as its exchange reports them. Each limit is
/// `None` where the exchange reports none, never zero; the `market_*`
/// limits are the ones a market order meets where the exchange sets them
/// apart, and a market order falls back on the plain limit where it does
/// not.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SymbolRules {
    pub symbol: Symbol,
    pub base_asset: String,
    pub quote_asset: String,
    pub min_qty: Option<Decimal>,
    pub max_qty: Option<Decimal>,
    pub step_size: Option<Decimal>,
    pub market_min_qty: Option<Decimal>,
    pub market_max_qty: Option<Decimal>,
    pub market_step_size: Option<Decimal>,
    pub min_notional: Option<Decimal>,
    pub tick_size: Option<Decimal>,
    pub min_price: Option<Decimal>,
    pub max_price: Option<Decimal>,
}

/// One limit of a market, with the rule that sets it.
#[derive(Clone, Copy, Debug)]
struct Limit {
    rule: SymbolRule,
    value: Decimal,
}

/// The limit a rule sets, where the exchange reports a positive one.
fn limit(rule: SymbolRule, value: Option<Decimal>) -> Option<Limit> {
    value
        .filter(|value| *value > Decimal::ZERO)
        .map(|value| Limit { rule, value })
}

/// The limits an amount is fitted to: a grid it is rounded onto, and the
/// least and the most the market takes.
#[derive(Clone, Copy, Debug)]
struct Limits {
    grid: Option<Limit>,
    least: Option<Limit>,
    most: Option<Limit>,
}

impl SymbolRules {
    pub fn effective_market_step_size(&self) -> Option<Decimal> {
        self.market_limits().grid.map(|grid| grid.value)
    }

    pub fn effective_market_min_qty(&self) -> Option<Decimal> {
        self.market_limits().least.map(|least| least.value)
    }

    pub fn effective_market_max_qty(&self) -> Option<Decimal> {
        self.market_limits().most.map(|most| most.value)
    }

    /// `quantity` floored onto the market-order step: what a market order
    /// for it would send, before the market's minimum and maximum are held
    /// to it. Zero where nothing is left, where `quantity` is not above
    /// zero, or where no decimal holds it on the step. Without a step the
    /// quantity is kept as it is.
    pub fn round_market_quantity(&self, quantity: Decimal) -> Decimal {
        floored(quantity, self.market_limits().grid).unwrap_or(Decimal::ZERO)
    }

    /// The quantity a market order for `quantity` sends: floored onto the
    /// market-order step, and within its minimum and maximum. A quantity is
    /// never rounded up, so one that rounds below the minimum is refused.
    pub fn market_quantity(&self, quantity: Decimal) -> Result<Decimal, RuleBreach> {
        self.fit(quantity, false, self.market_limits())
    }

    /// The quote amount a market order spending `quote` sends: refused
    /// below the market's minimum notional.
    pub fn market_quote(&self, quote: Decimal) -> Result<Decimal, RuleBreach> {
        let least = limit(SymbolRule::MinNotional, self.min_notional);
        let limits = Limits {
            grid: None,
            least,
            most: None,
        };
        self.fit(quote, false, limits)
    }

    /// The quantity a limit order for `quantity` sends: floored onto the
    /// quantity step, and within the market's minimum and maximum.
    pub fn limit_quantity(&self, quantity: Decimal) -> Result<Decimal, RuleBreach> {
        let limits = Limits {
            grid: limit(SymbolRule::StepSize, self.step_size),
            least: limit(SymbolRule::MinQty, self.min_qty),
            most: limit(SymbolRule::MaxQty, self.max_qty),
        };
        self.fit(quantity, false, limits)
    }

    /// The price a limit order on `side` at `price` sends: onto the price
    /// tick, down for a buy and up for a sell, so that the order never
    /// trades at a worse price than the one asked; and within the market's
    /// minimum and maximum price.
    pub fn limit_price(&self, side: Side, price: Decimal) -> Result<Decimal, RuleBreach> {
        let limits = Limits {
            grid: limit(SymbolRule::TickSize, self.tick_size),
            least: limit(SymbolRule::MinPrice, self.min_price),
            most: limit(SymbolRule::MaxPrice, self.max_price),
        };
        self.fit(price, side == Side::Sell, limits)
    }

    /// The price and quantity a limit order on `side` for `quantity` at
    /// `price` sends: the price fitted as [`Self::limit_price`] fits it, the
    /// quantity as [`Self::limit_quantity`] does, and what the two are worth
    /// together held to the minimum notional.
    pub fn limit_order(
        &self,
        side: Side,
        price: Decimal,
        quantity: Decimal,
    ) -> Result<(Decimal, Decimal), RuleBreach> {
        let price = self.limit_price(side, price)?;
        let quantity = self.limit_quantity(quantity)?;
        // A worth no decimal holds is above any minimum.
        if let Some(notional) = price.checked_mul(quantity) {
            self.market_quote(notional)?;
        }
        Ok((price, quantity))
    }

    /// Whether `quantity` is dust: something is held, but too little for a
    /// market order to sell.
    pub fn is_dust(&self, quantity: Decimal) -> bool {
        quantity > Decimal::ZERO
            && matches!(self.market_quantity(quantity), Err(breach) if !breach.is_too_large())
    }

    /// The quantity spending `quote` at `price` buys, floored onto the
    /// market-order step as the exchange floors a fill. The quotient is
    /// exact, so a decimal division that rounds up onto the next step never
    /// decides it. `None` where `price` is not above zero, or where no
    /// decimal holds the quantity.
    pub fn quantity_bought(&self, quote: Decimal, price: Decimal) -> Option<Decimal> {
        if price <= Decimal::ZERO {
            return None;
        }
        if quote <= Decimal::ZERO {
            return Some(Decimal::ZERO);
        }
        match self.market_limits().grid {
            Some(step) => Exact::magnitude(quote)
                .over(&Exact::magnitude(price))
                .and_then(|bought| bought.floor_on(step.value)),
            None => quote.checked_div(price),
        }
    }

    /// The limits a market order meets: its own where the exchange sets
    /// them apart, and the plain ones where it does not.
    fn market_limits(&self) -> Limits {
        Limits {
            grid: limit(SymbolRule::MarketStepSize, self.market_step_size)
                .or_else(|| limit(SymbolRule::StepSize, self.step_size)),
            least: limit(SymbolRule::MarketMinQty, self.market_min_qty)
                .or_else(|| limit(SymbolRule::MinQty, self.min_qty)),
            most: limit(SymbolRule::MarketMaxQty, self.market_max_qty)
                .or_else(|| limit(SymbolRule::MaxQty, self.max_qty)),
        }
    }

    /// `asked` rounded onto the grid, down or `up`, and held to the least
    /// and the most the market takes. An amount that comes to nothing is
    /// refused by the market's minimum, or by its grid where it sets no
    /// minimum, and comes back as zero where it sets neither: there is
    /// nothing to send.
    fn fit(&self, asked: Decimal, up: bool, limits: Limits) -> Result<Decimal, RuleBreach> {
        let breach = |refused: Limit, rounded: Decimal, too_large: bool| RuleBreach {
            symbol: self.symbol.clone(),
            rule: refused.rule,
            asked,
            rounded,
            limit: refused.value,
            nearest: if too_large {
                largest(limits)
            } else {
                smallest(limits)
            },
        };
        let rounded = match limits.grid {
            _ if asked <= Decimal::ZERO => Decimal::ZERO,
            None => asked,
            Some(grid) => {
                let exact = Exact::magnitude(asked);
                let on_grid = if up {
                    exact.ceil_on(grid.value)
                } else {
                    exact.floor_on(grid.value)
                };
                match on_grid {
                    Some(on_grid) => on_grid,
                    // No decimal holds the amount on the grid: it is too
                    // large for any limit the market sets.
                    None => return Err(breach(limits.most.unwrap_or(grid), asked, true)),
                }
            }
        };
        if rounded <= Decimal::ZERO {
            return match limits.least.or(limits.grid) {
                Some(refused) => Err(breach(refused, rounded, false)),
                None => Ok(Decimal::ZERO),
            };
        }
        if let Some(least) = limits.least.filter(|least| rounded < least.value) {
            return Err(breach(least, rounded, false));
        }
        if let Some(most) = limits.most.filter(|most| rounded > most.value) {
            return Err(breach(most, rounded, true));
        }
        Ok(rounded)
    }
}

/// `value` floored onto `grid`, in the grid's scale; `value` itself where
/// there is no grid; zero where it is not above zero. `None` where no
/// decimal holds the result.
fn floored(value: Decimal, grid: Option<Limit>) -> Option<Decimal> {
    if value <= Decimal::ZERO {
        return Some(Decimal::ZERO);
    }
    match grid {
        Some(grid) => Exact::magnitude(value).floor_on(grid.value),
        None => Some(value),
    }
}

/// The smallest amount the limits take: the minimum ceiled onto the grid,
/// or one step of the grid where there is no minimum. `None` where that is
/// above the maximum, or where the limits set no smallest amount.
fn smallest(limits: Limits) -> Option<Decimal> {
    let smallest = match (limits.least, limits.grid) {
        (Some(least), Some(grid)) => Exact::magnitude(least.value).ceil_on(grid.value)?,
        (Some(least), None) => least.value,
        (None, Some(grid)) => grid.value,
        (None, None) => return None,
    };
    limits
        .most
        .is_none_or(|most| smallest <= most.value)
        .then_some(smallest)
}

/// The largest amount the limits take: the maximum floored onto the grid.
/// `None` where there is no maximum, or where it leaves no amount the
/// minimum takes.
fn largest(limits: Limits) -> Option<Decimal> {
    let most = limits.most?;
    let largest = match limits.grid {
        Some(grid) => Exact::magnitude(most.value).floor_on(grid.value)?,
        None => most.value,
    };
    let takes_any = limits.least.is_none() && limits.grid.is_none();
    let taken = largest > Decimal::ZERO
        && (takes_any || smallest(limits).is_some_and(|smallest| largest >= smallest));
    taken.then_some(largest)
}

#[cfg(test)]
mod tests;
