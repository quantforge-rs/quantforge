//! What a line is asked and never changes: its instruments and prices,
//! which are public, and, signed, the account, its positions and each
//! instrument's settings, brackets and fees. Each read is the requests
//! Binance needs for it, in one fixed order, and the modules beside this
//! one turn their answers into the shared contract.
//!
//! A snapshot is dated by the clock the line is timed by, as the first of
//! its answers comes: a snapshot of several requests is as old as the
//! oldest of them.
//!
//! What each read costs of the IP's request weight, by each line's pages:
//!
//! | Read | USDⓈ-M | COIN-M |
//! | --- | --- | --- |
//! | instruments | 1 | 1 |
//! | prices | 1 + 2 | 10 + 2 |
//! | a USD index | 1 | 10 |
//! | the account | 5 + 5, and 5 more in multi-assets mode | 1 |
//! | one position | 5 + 5 | 1 + 5 |
//! | every open position | 5, and 5 more where one is open | 1, and 5 + 1 more where one is open |
//! | an instrument's settings | 5 + 5 | 1 + 30 |
//! | brackets | 1 | 1 |
//! | fee rates | 20 | 20 |
//!
//! The book ticker's answer states the weight of that read alone in the
//! header that elsewhere counts the minute, which Binance says to ignore
//! there. The budget keeps the highest count of a minute, so it changes
//! nothing.

use async_trait::async_trait;

use super::client::BinanceFuturesClient;
use super::settings::Mode;
use super::{account, instruments, positions, prices, settings, wire};
use crate::model::futures::{
    AccountSnapshot, FeeRates, FuturesInstrument, InstrumentSettings, LeverageBracket,
    PositionSnapshot, PriceSnapshot, UsdIndex,
};
use crate::model::{Asset, Category, InstrumentId, PositionSide, Quantity};
use crate::ports::futures::{AccountStateConnector, InstrumentConnector};
use crate::ports::{ExchangeError, ExchangeErrorKind};

/// The parameter that names one symbol.
pub(super) fn by_symbol(symbol: &str) -> Vec<(&'static str, String)> {
    vec![("symbol", symbol.to_string())]
}

/// The parameter that names the positions margined in an instrument's
/// settlement asset, which COIN-M's positions are asked by.
fn by_margin_asset(instrument: &InstrumentId) -> Vec<(&'static str, String)> {
    vec![("marginAsset", instrument.settle.to_string())]
}

fn unlisted(instrument: &InstrumentId) -> ExchangeError {
    ExchangeError::api(
        ExchangeErrorKind::UnknownSymbol,
        None,
        format!(
            "binance reports no position of {} among those margined in {}: it does not trade \
             there, or settles in another asset",
            instrument.symbol, instrument.settle
        ),
    )
}

#[async_trait]
impl InstrumentConnector for BinanceFuturesClient {
    async fn instruments(&self) -> Result<Vec<FuturesInstrument>, ExchangeError> {
        let answer = self.public(self.line.paths.instruments, Vec::new()).await?;
        instruments::listed(self.line.exchange, answer, self.now_ms())
    }

    async fn prices(&self, instrument: &InstrumentId) -> Result<PriceSnapshot, ExchangeError> {
        let symbol = self.symbol_of(instrument)?;
        let paths = &self.line.paths;
        let mark = self.public(paths.mark, by_symbol(symbol)).await?;
        let book = self.public(paths.book, by_symbol(symbol)).await?;
        prices::snapshot(instrument, mark, book, self.now_ms())
    }

    async fn usd_index(&self, asset: &Asset) -> Result<UsdIndex, ExchangeError> {
        let name = prices::usd_index_name(asset);
        let path = self.line.paths.usd_index;
        match self.category() {
            Category::Inverse => {
                let answer = self.public(path, vec![("pair", name)]).await?;
                prices::pair_index(asset, answer)
            }
            Category::Spot | Category::Linear => {
                let answer = self.public(path, vec![("symbol", name)]).await?;
                prices::asset_index(asset, answer)
            }
        }
    }
}

#[async_trait]
impl AccountStateConnector for BinanceFuturesClient {
    async fn account(&self) -> Result<AccountSnapshot, ExchangeError> {
        let balances = self.signed(self.line.balance_path, Vec::new()).await?;
        let observed_at_ms = self.now_ms();
        let owner = self.owner_of(&balances)?;
        let wallets = account::wallets(balances)?;
        let paths = &self.line.paths;
        let (multi_asset_margin, pools) = match self.category() {
            // COIN-M has no such mode: each coin margins its own contracts.
            Category::Inverse => (None, account::pool_per_asset(&wallets)),
            Category::Spot | Category::Linear => {
                let modes = self.signed(paths.modes, Vec::new()).await?;
                let (_, pooled) = settings::account_modes(modes)?;
                let pools = if pooled {
                    account::usd_pool(self.signed(paths.account, Vec::new()).await?)?
                } else {
                    account::pool_per_asset(&wallets)
                };
                (Some(pooled), pools)
            }
        };
        Ok(AccountSnapshot {
            account: owner,
            kind: self.kind().await?,
            multi_asset_margin,
            wallets,
            pools,
            observed_at_ms,
        })
    }

    async fn positions(&self) -> Result<Vec<PositionSnapshot>, ExchangeError> {
        match self.line.paths.symbol_config {
            Some(configured_at) => self.every_linear_position(configured_at).await,
            None => self.every_inverse_position().await,
        }
    }

    async fn position(&self, instrument: &InstrumentId) -> Result<PositionSnapshot, ExchangeError> {
        let symbol = self.symbol_of(instrument)?;
        let paths = &self.line.paths;
        let Some(configured_at) = paths.symbol_config else {
            let rows = self.signed(paths.positions, by_margin_asset(instrument));
            let rows = positions::inverse_rows(rows.await?)?;
            let observed_at_ms = self.now_ms();
            let row = positions::inverse_row(&rows, symbol).ok_or_else(|| unlisted(instrument))?;
            let held = positions::inverse_held(self.signed(paths.account, Vec::new()).await?)?;
            let mode = row.mode()?;
            let figures = row.figures(mode.margin_mode, positions::held_of(&held, symbol));
            return positions::snapshot(instrument.clone(), mode, Some(figures), observed_at_ms);
        };
        let rows = self.signed(paths.positions, by_symbol(symbol)).await?;
        let rows = positions::linear_rows(rows)?;
        let observed_at_ms = self.now_ms();
        let configs = self.signed(configured_at, by_symbol(symbol)).await?;
        let mode = settings::mode_of(&settings::symbol_configs(configs)?, symbol)?;
        let row = rows.iter().find(|row| row.symbol == symbol);
        if let Some(row) = row
            .filter(|row| wire::asset(&row.margin_asset).ok().as_ref() != Some(&instrument.settle))
        {
            return Err(ExchangeError::InvalidRequest {
                message: format!(
                    "binance margins {symbol} in {}, and the instrument is held as settled in {}",
                    row.margin_asset, instrument.settle
                ),
            });
        }
        let figures = row.map(|row| row.figures(mode.margin_mode));
        positions::snapshot(instrument.clone(), mode, figures, observed_at_ms)
    }

    async fn instrument_settings(
        &self,
        instrument: &InstrumentId,
    ) -> Result<InstrumentSettings, ExchangeError> {
        let mode = self.mode_of(instrument).await?;
        let modes = self.signed(self.line.paths.modes, Vec::new()).await?;
        let position_mode = match self.category() {
            Category::Inverse => settings::position_mode_of(modes)?,
            Category::Spot | Category::Linear => settings::account_modes(modes)?.0,
        };
        Ok(InstrumentSettings {
            instrument: instrument.clone(),
            position_mode,
            margin_mode: mode.margin_mode,
            leverage: mode.leverage,
        })
    }

    async fn leverage_brackets(
        &self,
        instrument: &InstrumentId,
    ) -> Result<Vec<LeverageBracket>, ExchangeError> {
        let symbol = self.symbol_of(instrument)?;
        let answer = self.signed(self.line.paths.brackets, by_symbol(symbol));
        settings::brackets(instrument, answer.await?)
    }

    async fn fee_rates(&self, instrument: &InstrumentId) -> Result<FeeRates, ExchangeError> {
        let symbol = self.symbol_of(instrument)?;
        let answer = self.signed(self.line.paths.fees, by_symbol(symbol));
        settings::fee_rates(instrument, answer.await?)
    }
}

impl BinanceFuturesClient {
    /// The leverage and the margin type the account has set for
    /// `instrument`, in whichever position mode it is: USDⓈ-M's symbol
    /// configuration, or any of COIN-M's rows of the symbol.
    pub(super) async fn mode_of(&self, instrument: &InstrumentId) -> Result<Mode, ExchangeError> {
        let symbol = self.symbol_of(instrument)?;
        let paths = &self.line.paths;
        match paths.symbol_config {
            Some(configured_at) => {
                let configs = self.signed(configured_at, by_symbol(symbol)).await?;
                settings::mode_of(&settings::symbol_configs(configs)?, symbol)
            }
            None => {
                let rows = self.signed(paths.positions, by_margin_asset(instrument));
                let rows = positions::inverse_rows_of_any_mode(rows.await?)?;
                positions::inverse_row_of_any_side(&rows, symbol)
                    .ok_or_else(|| unlisted(instrument))?
                    .mode()
            }
        }
    }

    /// What the account still holds of `instrument`, as its line's rows of
    /// positions say alone: the side and the size, or `None` where it is
    /// flat. It is what a close is held to just before it is sent, so it
    /// asks for no more than that: neither a leverage nor a margin.
    pub(super) async fn exposure_of(
        &self,
        instrument: &InstrumentId,
    ) -> Result<Option<(PositionSide, Quantity)>, ExchangeError> {
        let symbol = self.symbol_of(instrument)?;
        let paths = &self.line.paths;
        let amount = match paths.symbol_config {
            None => {
                let rows = self.signed(paths.positions, by_margin_asset(instrument));
                let rows = positions::inverse_rows(rows.await?)?;
                let row = positions::inverse_row(&rows, symbol);
                row.ok_or_else(|| unlisted(instrument))?.amount()
            }
            Some(_) => {
                let rows = self.signed(paths.positions, by_symbol(symbol)).await?;
                let rows = positions::linear_rows(rows)?;
                let Some(row) = rows.iter().find(|row| row.symbol == symbol) else {
                    return Ok(None);
                };
                if wire::asset(&row.margin_asset).ok().as_ref() != Some(&instrument.settle) {
                    return Err(ExchangeError::InvalidRequest {
                        message: format!(
                            "binance margins {symbol} in {}, and the instrument is held as \
                             settled in {}",
                            row.margin_asset, instrument.settle
                        ),
                    });
                }
                row.amount()
            }
        };
        if amount.0.is_zero() {
            return Ok(None);
        }
        let side = if amount.0.is_sign_negative() {
            PositionSide::Short
        } else {
            PositionSide::Long
        };
        let size = Quantity::for_category(instrument.category(), amount.magnitude())?;
        Ok(Some((side, size)))
    }

    /// Every position USDⓈ-M lists that holds something. A row says its own
    /// margin asset; its leverage and margin type are asked for only where
    /// something is held.
    async fn every_linear_position(
        &self,
        configured_at: &str,
    ) -> Result<Vec<PositionSnapshot>, ExchangeError> {
        let rows = self.signed(self.line.paths.positions, Vec::new()).await?;
        let rows = positions::linear_rows(rows)?;
        let observed_at_ms = self.now_ms();
        if !rows.iter().any(positions::LinearRow::holds) {
            return Ok(Vec::new());
        }
        let configs = self.signed(configured_at, Vec::new()).await?;
        let configs = settings::symbol_configs(configs)?;
        rows.iter()
            .filter(|row| row.holds())
            .map(|row| {
                let instrument = InstrumentId::new(
                    self.line.exchange,
                    wire::symbol(&row.symbol)?,
                    wire::asset(&row.margin_asset)?,
                );
                let mode = settings::mode_of(&configs, &row.symbol)?;
                let figures = row.figures(mode.margin_mode);
                positions::snapshot(instrument, mode, Some(figures), observed_at_ms)
            })
            .collect()
    }

    /// Every position COIN-M lists that holds something. A row does not say
    /// what it settles in, so the instrument list is asked, and the
    /// account's own list for each notional, where something is held.
    async fn every_inverse_position(&self) -> Result<Vec<PositionSnapshot>, ExchangeError> {
        let paths = &self.line.paths;
        let rows = self.signed(paths.positions, Vec::new()).await?;
        let rows = positions::inverse_rows(rows)?;
        let observed_at_ms = self.now_ms();
        if !rows.iter().any(positions::InverseRow::holds) {
            return Ok(Vec::new());
        }
        let held = positions::inverse_held(self.signed(paths.account, Vec::new()).await?)?;
        let listed = self.public(paths.instruments, Vec::new()).await?;
        let listed = instruments::settlement_assets(listed)?;
        rows.iter()
            .filter(|row| row.holds())
            .map(|row| {
                let settle = listed
                    .iter()
                    .find(|(symbol, _)| *symbol == row.symbol)
                    .map(|(_, asset)| asset)
                    .ok_or_else(|| {
                        wire::unreadable(format!(
                            "binance reports a position of {}, which its instrument list does \
                             not hold",
                            row.symbol
                        ))
                    })?;
                let instrument = InstrumentId::new(
                    self.line.exchange,
                    wire::symbol(&row.symbol)?,
                    wire::asset(settle)?,
                );
                let mode = row.mode()?;
                let held = positions::held_of(&held, &row.symbol);
                let figures = row.figures(mode.margin_mode, held);
                positions::snapshot(instrument, mode, Some(figures), observed_at_ms)
            })
            .collect()
    }
}
