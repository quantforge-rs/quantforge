//! What an event says of the account itself: its wallets and positions as
//! they moved, a setting that changed, and the positions Binance warns of.

use serde_json::Value;

use super::super::order_wire::one_way;
use super::super::settings::{margin_mode, whole_leverage};
use super::super::wire::{self, Exact};
use super::Reading;
use super::frames::{Accounted, Called, Configured};
use crate::ExchangeError;
use crate::model::futures::{
    MarginCall, PositionUpdate, PrivateEventKind, SettingsUpdate, WalletCause, WalletUpdate,
};
use crate::model::{InstrumentId, PositionSide, Quantity};

impl Reading<'_> {
    pub(super) fn account(&mut self, event: Value) -> Result<Vec<PrivateEventKind>, ExchangeError> {
        let Accounted { a } = self.part(event)?;
        let cause = match a.m.as_str() {
            "ORDER" => WalletCause::Trade,
            "FUNDING_FEE" => {
                WalletCause::Funding(a.symbol.as_deref().and_then(|s| self.instrument(s)))
            }
            other => WalletCause::Other(other.to_string()),
        };
        let mut events = Vec::new();
        for balance in a.balances.unwrap_or_default() {
            let asset = wire::asset(&balance.a)?;
            events.push(PrivateEventKind::Wallet(Box::new(WalletUpdate {
                balance: balance.wb.of(&asset),
                available: None,
                change: balance.bc.map(|change| change.of(&asset)),
                cause: cause.clone(),
            })));
        }
        for held in a.positions.unwrap_or_default() {
            let Some(instrument) = self.instrument(&held.s) else {
                continue;
            };
            one_way(&held.ps, &format!("a position of {}", held.s))?;
            let size = Quantity::for_category(instrument.category(), held.pa.magnitude())?;
            let side = match held.pa.0 {
                amount if amount.is_zero() => None,
                amount if amount.is_sign_negative() => Some(PositionSide::Short),
                _ => Some(PositionSide::Long),
            };
            if let (true, Some(margin_type)) = (a.m == "MARGIN_TYPE_CHANGE", &held.mt) {
                events.push(PrivateEventKind::Config(Box::new(SettingsUpdate {
                    instrument: Some(instrument.clone()),
                    leverage: None,
                    margin_mode: Some(margin_mode(margin_type)?),
                    position_mode: None,
                    multi_asset_margin: None,
                })));
            }
            events.push(PrivateEventKind::Position(Box::new(PositionUpdate {
                side,
                size: Some(size),
                entry_price: held.ep.and_then(Exact::price),
                unrealized_pnl: held.up.map(|pnl| pnl.of(&instrument.settle)),
                instrument,
            })));
        }
        Ok(events)
    }

    pub(super) fn config(&mut self, event: Value) -> Result<Vec<PrivateEventKind>, ExchangeError> {
        let Configured { ac, ai } = self.part(event)?;
        let mut update = SettingsUpdate {
            instrument: None,
            leverage: None,
            margin_mode: None,
            position_mode: None,
            multi_asset_margin: ai.map(|modes| modes.j),
        };
        let mut events = Vec::new();
        if update.multi_asset_margin.is_some() {
            events.push(PrivateEventKind::Config(Box::new(update.clone())));
            update.multi_asset_margin = None;
        }
        if let Some(of) = ac
            && let Some(instrument) = self.instrument(&of.s)
        {
            update.instrument = Some(instrument);
            update.leverage = Some(whole_leverage(of.l)?);
            events.push(PrivateEventKind::Config(Box::new(update)));
        }
        Ok(events)
    }

    pub(super) fn margin_call(
        &mut self,
        event: Value,
    ) -> Result<Vec<PrivateEventKind>, ExchangeError> {
        let Called { p } = self.part(event)?;
        let mut instruments: Vec<InstrumentId> = Vec::new();
        for position in p {
            match self.instrument(&position.s) {
                Some(instrument) if !instruments.contains(&instrument) => {
                    instruments.push(instrument);
                }
                _ => {}
            }
        }
        if instruments.is_empty() {
            return Ok(Vec::new());
        }
        Ok(vec![PrivateEventKind::MarginCall(MarginCall {
            instruments,
        })])
    }
}
