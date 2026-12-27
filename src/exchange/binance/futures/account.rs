//! Whose account an API key opens, as Binance's futures say it: each balance
//! a line reports carries the account's `accountAlias`, "a unique account
//! code", which stands for the account in a profile's identity.

use serde::Deserialize;
use serde_json::Value;

use crate::ExchangeError;
use crate::model::{KeyFingerprint, VenueAccountId};

/// One asset's balance, of which only the account is read here.
#[derive(Debug, Deserialize)]
struct Balance {
    #[serde(rename = "accountAlias")]
    account_alias: String,
}

/// The account that a line's `balances` belong to: the one alias they all
/// carry or, where they carry none, the fingerprint of the `key` they were
/// read with. Balances of several accounts name none of them.
pub(super) fn account_of(
    balances: Value,
    key: &KeyFingerprint,
) -> Result<VenueAccountId, ExchangeError> {
    let balances: Vec<Balance> =
        serde_json::from_value(balances).map_err(|err| ExchangeError::InvalidResponse {
            message: format!("failed to decode the futures balances: {err}"),
        })?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn account(balances: Value) -> Result<VenueAccountId, ExchangeError> {
        account_of(balances, &KeyFingerprint::of("a-key"))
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
}
