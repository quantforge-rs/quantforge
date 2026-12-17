//! What a limit order costs the account, and the balance check before it
//! is sent: a refusal names what the order needs and what the account
//! holds, so that an operator sees both.

use std::fmt;

use rust_decimal::Decimal;

use super::{AssetBalance, SymbolRules};
use crate::model::Side;

impl SymbolRules {
    /// The asset a limit order on `side` spends, and how much of it: a
    /// buy's worth at `price` in the quote asset, a sell's `quantity` in
    /// the base asset. `None` where no decimal holds a buy's worth.
    pub fn limit_order_cost(
        &self,
        side: Side,
        price: Decimal,
        quantity: Decimal,
    ) -> Option<(&str, Decimal)> {
        match side {
            Side::Buy => Some((&self.quote_asset, price.checked_mul(quantity)?)),
            Side::Sell => Some((&self.base_asset, quantity)),
        }
    }
}

/// What an account lacks for an order: the order needs more of an asset
/// than the account holds of it where it counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortfall {
    pub asset: String,
    pub required: Decimal,
    pub free: Decimal,
    /// What is locked, where it counted as available: a cancel the order
    /// follows may release it.
    pub locked: Option<Decimal>,
}

impl Shortfall {
    /// What `balances` lack of `required` of `asset`: what is free counts,
    /// and what is locked as well where `counting_locked`. `None` where
    /// they hold enough. An asset the account does not list is held at
    /// zero: the exchange lists what it holds.
    pub fn of(
        balances: &[AssetBalance],
        asset: &str,
        required: Decimal,
        counting_locked: bool,
    ) -> Option<Self> {
        let held = balances
            .iter()
            .find(|balance| balance.asset.eq_ignore_ascii_case(asset));
        let (free, locked) = held.map_or((Decimal::ZERO, Decimal::ZERO), |balance| {
            (balance.free, balance.locked)
        });
        let available = if counting_locked {
            // Two balances no decimal holds together hold any order.
            free.checked_add(locked)?
        } else {
            free
        };
        (required > available).then(|| Self {
            asset: asset.to_string(),
            required,
            free,
            locked: counting_locked.then_some(locked),
        })
    }
}

impl fmt::Display for Shortfall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "insufficient balance: the order needs {} {}, and the account holds {} free",
            self.required.normalize(),
            self.asset,
            self.free.normalize()
        )?;
        if let Some(locked) = self.locked {
            write!(
                f,
                " and {} locked, which a cancel may release",
                locked.normalize()
            )?;
        }
        Ok(())
    }
}
