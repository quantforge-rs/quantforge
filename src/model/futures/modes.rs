//! Which accounts may arm (ADR 0002 §4): an account its venue reports as
//! standard, holding its instruments in one-way mode. Isolated and cross
//! margin both pass, and so does an account whose collateral is pooled in
//! USD. Everything else is refused in the parity matrix's words, with what
//! the operator has to change: QuantForge reads these modes and never sets
//! one.

use super::{AccountKind, AccountSnapshot, InstrumentSettings, PositionMode};
use crate::model::Refusal;
use std::fmt;

/// Why an account, as its venue reports it, may not arm.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModeRefusal {
    /// `portfolio_margin`, `unsupported_account` or `hedge_mode`.
    pub refusal: Refusal,
    pub message: String,
}

impl fmt::Display for ModeRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.refusal, self.message)
    }
}

impl std::error::Error for ModeRefusal {}

impl AccountSnapshot {
    /// Why this account may not arm, if its kind is one v0.3 refuses.
    pub fn arming_refusal(&self) -> Option<ModeRefusal> {
        let (refusal, message) = match &self.kind {
            AccountKind::Standard => return None,
            AccountKind::PortfolioMargin => (
                Refusal::PortfolioMargin,
                "the account uses portfolio margin, which QuantForge 0.3 does not trade: use an \
                 account without it"
                    .to_string(),
            ),
            AccountKind::BybitUnifiedV1 => (
                Refusal::UnsupportedAccount,
                "the account is a unified account 1.0, which keeps inverse contracts apart: \
                 upgrade it to a unified account 2.0 at the venue"
                    .to_string(),
            ),
            AccountKind::Other(word) => (
                Refusal::UnsupportedAccount,
                format!(
                    "the venue reports the account as {word}, a kind QuantForge 0.3 does not \
                     trade"
                ),
            ),
        };
        Some(ModeRefusal { refusal, message })
    }
}

impl InstrumentSettings {
    /// Why the account may not arm for this instrument, if it holds it in
    /// hedge mode. Either margin mode passes, at any leverage: a leverage
    /// is held to the venue's brackets when an entry is sized.
    pub fn arming_refusal(&self) -> Option<ModeRefusal> {
        match self.position_mode {
            PositionMode::OneWay => None,
            PositionMode::Hedge => Some(ModeRefusal {
                refusal: Refusal::HedgeMode,
                message: format!(
                    "the account holds {} in hedge mode, and QuantForge trades one-way mode \
                     alone: close its positions and orders, then switch the position mode to \
                     one-way at the venue, which QuantForge never changes",
                    self.instrument
                ),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::futures::MarginMode;
    use crate::model::{
        AccountRef, Asset, Environment, ExchangeId, InstrumentId, Leverage, Symbol, Venue,
        VenueAccountId,
    };
    use rust_decimal::Decimal;

    fn account(kind: AccountKind) -> AccountSnapshot {
        let id = VenueAccountId::issued("SgsR").expect("account id");
        AccountSnapshot {
            account: AccountRef::new(Venue::Binance, Environment::Demo, id).expect("account"),
            kind,
            multi_asset_margin: Some(true),
            wallets: Vec::new(),
            pools: Vec::new(),
            observed_at_ms: 1,
        }
    }

    fn settings(position_mode: PositionMode, margin_mode: MarginMode) -> InstrumentSettings {
        InstrumentSettings {
            instrument: InstrumentId::new(
                ExchangeId::BinanceInverse,
                Symbol::new("BTCUSD_PERP").expect("symbol"),
                Asset::new("BTC").expect("asset"),
            ),
            position_mode,
            margin_mode,
            leverage: Leverage::new(Decimal::from(20)).expect("leverage"),
        }
    }

    #[test]
    fn a_standard_account_in_one_way_mode_may_arm_on_either_margin_mode() {
        assert_eq!(account(AccountKind::Standard).arming_refusal(), None);
        for margin_mode in MarginMode::ALL {
            let settings = settings(PositionMode::OneWay, margin_mode);
            assert_eq!(settings.arming_refusal(), None, "{margin_mode:?}");
        }
    }

    #[test]
    fn portfolio_margin_and_unsupported_kinds_are_refused_by_name() {
        let cases = [
            (
                AccountKind::PortfolioMargin,
                "portfolio_margin: the account uses portfolio margin, which QuantForge 0.3 does \
                 not trade: use an account without it",
            ),
            (
                AccountKind::BybitUnifiedV1,
                "unsupported_account: the account is a unified account 1.0, which keeps inverse \
                 contracts apart: upgrade it to a unified account 2.0 at the venue",
            ),
            (
                AccountKind::Other("CLASSIC".to_string()),
                "unsupported_account: the venue reports the account as CLASSIC, a kind \
                 QuantForge 0.3 does not trade",
            ),
        ];
        for (kind, said) in cases {
            let refusal = account(kind).arming_refusal().expect("a refusal");
            assert_eq!(refusal.to_string(), said);
        }
    }

    #[test]
    fn hedge_mode_is_refused_with_what_to_change() {
        for margin_mode in MarginMode::ALL {
            let refusal = settings(PositionMode::Hedge, margin_mode)
                .arming_refusal()
                .expect("a refusal");
            assert_eq!(refusal.refusal, Refusal::HedgeMode);
            assert_eq!(
                refusal.to_string(),
                "hedge_mode: the account holds binance_inverse BTCUSD_PERP in hedge mode, and \
                 QuantForge trades one-way mode alone: close its positions and orders, then \
                 switch the position mode to one-way at the venue, which QuantForge never \
                 changes"
            );
        }
    }
}
