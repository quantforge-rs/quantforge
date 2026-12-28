//! The account behind an API key, as Binance's futures say it. Each balance
//! a line reports carries the account's `accountAlias`, "a unique account
//! code", which stands for the account in a profile's identity; the same
//! rows are its wallets, and say what margin is free.
//!
//! - **A wallet** is one asset's `balance`, and its `availableBalance`.
//! - **The pools** are the venue's own (ADR 0002 §6). On COIN-M, and on
//!   USDⓈ-M in single-asset mode, each asset margins its own contracts, so
//!   each is a pool of its own, with its `availableBalance`. In USDⓈ-M's
//!   multi-assets mode the account has one pool in USD: the
//!   `availableBalance` of `GET /fapi/v3/account`, which Binance states in
//!   USD there. Never both: sizing does not choose between pools.
//! - **The kind** is asked of the wallet API where the environment has
//!   one: `isPortfolioMarginRetailEnabled` of `GET /sapi/v1/account/info`.
//!   An answer without it is no answer, and nothing is taken for standard
//!   on a guess.

use serde::Deserialize;
use serde_json::Value;

use super::wire::{self, Exact};
use crate::ExchangeError;
use crate::model::futures::{AccountKind, MarginPool, PoolScope, WalletBalance};
use crate::model::{Asset, KeyFingerprint, VenueAccountId};

/// The asset an account's USD pool is stated in.
const USD: &str = "USD";

/// One asset's balance, of which only the account is read here.
#[derive(Debug, Deserialize)]
struct Owned {
    #[serde(rename = "accountAlias")]
    account_alias: String,
}

/// One asset's balance on either line.
#[derive(Debug, Deserialize)]
struct Balance {
    asset: String,
    balance: Exact,
    #[serde(rename = "availableBalance")]
    available_balance: Exact,
}

/// What `GET /fapi/v3/account` says of the whole account.
#[derive(Debug, Deserialize)]
struct Totals {
    #[serde(rename = "availableBalance")]
    available_balance: Exact,
}

/// What the wallet API says of an account.
#[derive(Debug, Deserialize)]
struct AccountInfo {
    #[serde(rename = "isPortfolioMarginRetailEnabled")]
    portfolio_margin: bool,
}

/// The account that a line's `balances` belong to: the one alias they all
/// carry or, where they carry none, the fingerprint of the `key` they were
/// read with. Balances of several accounts name none of them.
pub(super) fn account_of(
    balances: &Value,
    key: &KeyFingerprint,
) -> Result<VenueAccountId, ExchangeError> {
    let balances: Vec<Owned> = wire::decode(balances.clone(), "futures balances")?;
    let mut aliases: Vec<String> = balances
        .into_iter()
        .map(|balance| balance.account_alias)
        .filter(|alias| !alias.is_empty())
        .collect();
    aliases.sort_unstable();
    aliases.dedup();
    match aliases.as_slice() {
        [] => Ok(VenueAccountId::KeyFingerprint(key.clone())),
        [alias] => Ok(VenueAccountId::issued(alias.as_str())?),
        several => Err(ExchangeError::InvalidResponse {
            message: format!(
                "binance reported balances of {} accounts for one api key: {}",
                several.len(),
                several.join(", ")
            ),
        }),
    }
}

/// Each asset's wallet, in the order `balances` list them, with the asset
/// it is of.
pub(super) fn wallets(balances: Value) -> Result<Vec<WalletBalance>, ExchangeError> {
    let balances: Vec<Balance> = wire::decode(balances, "futures balances")?;
    balances
        .into_iter()
        .map(|row| {
            let asset = wire::asset(&row.asset)?;
            Ok(WalletBalance {
                balance: row.balance.of(&asset),
                available: row.available_balance.of(&asset),
            })
        })
        .collect()
}

/// A pool for each wallet's own asset: what each has free margins its own
/// contracts, and nothing else.
pub(super) fn pool_per_asset(wallets: &[WalletBalance]) -> Vec<MarginPool> {
    wallets
        .iter()
        .map(|wallet| MarginPool {
            scope: PoolScope::Asset(wallet.available.asset().clone()),
            available: wallet.available.clone(),
        })
        .collect()
}

/// The account's one pool in USD, out of `GET /fapi/v3/account` of an
/// account in multi-assets mode.
pub(super) fn usd_pool(account: Value) -> Result<Vec<MarginPool>, ExchangeError> {
    let totals: Totals = wire::decode(account, "futures account")?;
    Ok(vec![MarginPool {
        scope: PoolScope::AccountUsd,
        available: totals.available_balance.of(&Asset::new(USD)?),
    }])
}

/// The account's kind, out of the wallet API's `GET /sapi/v1/account/info`.
pub(super) fn kind(info: Value) -> Result<AccountKind, ExchangeError> {
    let info: AccountInfo = wire::decode(info, "account info")?;
    Ok(if info.portfolio_margin {
        AccountKind::PortfolioMargin
    } else {
        AccountKind::Standard
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn account(balances: Value) -> Result<VenueAccountId, ExchangeError> {
        account_of(&balances, &KeyFingerprint::of("a-key"))
    }

    #[test]
    fn the_alias_every_balance_carries_is_the_account() {
        let balances = json!([
            { "accountAlias": "SgsR", "asset": "USDT", "balance": "122607.35137903" },
            { "accountAlias": "SgsR", "asset": "BNB", "balance": "0" }
        ]);
        assert_eq!(
            account(balances).expect("an account"),
            VenueAccountId::issued("SgsR").expect("an id")
        );
    }

    #[test]
    fn balances_that_name_no_account_leave_the_fingerprint_of_the_key() {
        for balances in [json!([]), json!([{ "accountAlias": "", "asset": "USDT" }])] {
            assert_eq!(
                account(balances).expect("an account"),
                VenueAccountId::fingerprint("a-key")
            );
        }
    }

    #[test]
    fn balances_of_two_accounts_or_of_no_readable_one_are_an_error() {
        let two = json!([{ "accountAlias": "SgsR" }, { "accountAlias": "FzFz" }]);
        let error = account(two).expect_err("two accounts");
        assert!(
            error
                .to_string()
                .contains("2 accounts for one api key: FzFz, SgsR"),
            "{error}"
        );
        for unreadable in [
            json!([{ "asset": "USDT" }]),
            json!({ "accountAlias": "SgsR" }),
            json!([{ "accountAlias": "has space" }]),
        ] {
            let error = account(unreadable).expect_err("no account");
            assert_eq!(
                error.kind(),
                crate::ExchangeErrorKind::InvalidResponse,
                "{error}"
            );
        }
    }

    fn balance(asset: &str, balance: &str, available: &str) -> Value {
        json!({ "accountAlias": "SgsR", "asset": asset, "balance": balance, "availableBalance": available })
    }

    #[test]
    fn each_asset_is_a_wallet_and_a_pool_of_its_own_with_every_digit_binance_wrote() {
        let balances = json!([
            balance("USDT", "122607.35137903", "23.72469206"),
            balance("BNB", "0.00000000", "0.00000000"),
        ]);
        let wallets = wallets(balances).expect("wallets");
        let said: Vec<String> = wallets
            .iter()
            .map(|wallet| format!("{} / {}", wallet.balance, wallet.available))
            .collect();
        assert_eq!(
            said,
            [
                "122607.35137903 USDT / 23.72469206 USDT",
                "0.00000000 BNB / 0.00000000 BNB"
            ]
        );
        let pools = pool_per_asset(&wallets);
        assert_eq!(pools.len(), 2);
        for (pool, wallet) in pools.iter().zip(&wallets) {
            assert_eq!(pool.scope, PoolScope::Asset(wallet.balance.asset().clone()));
            assert_eq!(pool.available, wallet.available);
        }
    }

    #[test]
    fn a_multi_assets_account_has_one_pool_stated_in_usd() {
        let pools =
            usd_pool(json!({ "availableBalance": "126.72469206", "assets": [] })).expect("a pool");
        assert_eq!(pools.len(), 1);
        assert_eq!(pools[0].scope, PoolScope::AccountUsd);
        assert_eq!(pools[0].available.to_string(), "126.72469206 USD");
        assert!(usd_pool(json!({ "assets": [] })).is_err());
    }

    #[test]
    fn a_wallet_without_an_amount_or_with_a_number_for_one_is_not_read() {
        for row in [
            json!({ "asset": "USDT", "balance": "1" }),
            json!({ "asset": "USDT", "balance": 1.5, "availableBalance": "1" }),
            json!({ "asset": "has space", "balance": "1", "availableBalance": "1" }),
        ] {
            assert!(wallets(json!([row.clone()])).is_err(), "{row}");
        }
    }

    #[test]
    fn the_wallet_api_says_whether_the_account_uses_portfolio_margin_or_nothing_is_said() {
        let info = |enabled: bool| json!({ "vipLevel": 0, "isFutureEnabled": true, "isPortfolioMarginRetailEnabled": enabled });
        assert_eq!(kind(info(false)).expect("a kind"), AccountKind::Standard);
        assert_eq!(
            kind(info(true)).expect("a kind"),
            AccountKind::PortfolioMargin
        );
        for silent in [
            json!({ "vipLevel": 0 }),
            json!({ "isPortfolioMarginRetailEnabled": "false" }),
        ] {
            assert!(kind(silent.clone()).is_err(), "{silent}");
        }
    }
}
