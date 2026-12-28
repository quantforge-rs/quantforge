//! The one account setting QuantForge changes: an instrument's leverage
//! (ADR 0002 §4). It changes the margin a position needs, never its size,
//! and is set under three conditions, each checked here before Binance is
//! asked to change anything:
//!
//! 1. **The leverage is one the account may use.** Binance takes a whole
//!    number, up to the highest leverage of the brackets it gives this
//!    account for this symbol: never a maximum written down here.
//! 2. **The instrument is flat with no orders open,** ordinary or
//!    conditional. Binance itself would change the leverage of an open
//!    position, and so the margin and the liquidation price under it.
//! 3. **What Binance then holds is read back,** and is the answer. A change
//!    whose own answer was lost is settled by that reading alone, and never
//!    sent again on a guess. Where the reading fails as well, the change may
//!    stand, lost or answered, so the call fails as an unknown outcome and
//!    never with the reading's own kind, which would say nothing was done.
//!
//! The change goes at once or fails. It is never held back for a rate limit
//! to pass, nor sent again after a refusal that asks to be retried, since
//! what it was decided on would be stale by then: it goes a second time
//! only where Binance refused its timestamp, with the clock read again.
//!
//! **The second condition is checked, not enforced.** Binance has no request
//! that sets a leverage only while a symbol is flat, so the checks and the
//! change are separate requests. They hold against what QuantForge itself
//! sends, whose writers take turns by the position's lease (ADR 0002 §2),
//! which whoever sets a leverage holds. An order that reaches the account
//! from elsewhere between the two is not seen.

use async_trait::async_trait;
use serde_json::Value;
use tracing::warn;

use super::super::transport::{Effect, Request};
use super::client::BinanceFuturesClient;
use super::{settings, wire};
use crate::model::{InstrumentId, Leverage};
use crate::ports::futures::{AccountStateConnector, LeverageConnector};
use crate::ports::{ExchangeError, ExchangeErrorKind};

fn refused(message: String) -> ExchangeError {
    ExchangeError::InvalidRequest { message }
}

/// How many orders an answer to a request for the open ones lists.
fn open(answer: &Value, what: &str) -> Result<usize, ExchangeError> {
    answer
        .as_array()
        .map(Vec::len)
        .ok_or_else(|| wire::unreadable(format!("binance's open {what} are no list")))
}

#[async_trait]
impl LeverageConnector for BinanceFuturesClient {
    async fn set_leverage(
        &self,
        instrument: &InstrumentId,
        leverage: Leverage,
    ) -> Result<Leverage, ExchangeError> {
        let symbol = self.symbol_of(instrument)?;
        let paths = &self.line.paths;
        if !leverage.value().fract().is_zero() {
            return Err(refused(format!(
                "binance takes a whole leverage, and {leverage} is none"
            )));
        }
        let brackets = self.leverage_brackets(instrument).await?;
        let highest = brackets
            .iter()
            .map(|bracket| bracket.max_leverage)
            .max()
            .ok_or_else(|| {
                wire::unreadable(format!(
                    "binance gave the account no leverage bracket of {symbol}"
                ))
            })?;
        if leverage > highest {
            return Err(refused(format!(
                "the account's brackets allow {symbol} a leverage of at most {highest}, not \
                 {leverage}"
            )));
        }

        let only_flat = format!(
            "the leverage of {symbol} is set only while its position is flat with no orders open"
        );
        let position = self.position(instrument).await?;
        if let Some(held) = position.exposure.filter(|held| !held.size.is_zero()) {
            return Err(refused(format!(
                "{only_flat}: it holds a {} position of {}",
                held.side, held.size
            )));
        }
        for (path, what) in [
            (paths.open_orders, "orders"),
            (paths.open_stops, "conditional orders"),
        ] {
            let listed = self.signed(path, vec![("symbol", symbol.to_string())]);
            let count = open(&listed.await?, what)?;
            if count > 0 {
                return Err(refused(format!("{only_flat}: it has {count} open {what}")));
            }
        }

        let change = vec![
            ("symbol", symbol.to_string()),
            ("leverage", leverage.value().trunc().to_string()),
        ];
        let request = Request::signed(Effect::Setting, paths.leverage, change).on(self.lane);
        let lost = match self.transport.send(request).await {
            Ok(answer) => {
                let answered = settings::leverage_set(instrument, answer)?;
                if answered != leverage {
                    return Err(unset(symbol, leverage, answered));
                }
                None
            }
            Err(err) if err.kind() == ExchangeErrorKind::OutcomeUnknown => {
                warn!(
                    exchange = %self.line.exchange,
                    symbol,
                    "binance's answer to a leverage change was lost: reading the leverage back \
                     to see whether it was made: {err}"
                );
                Some(err)
            }
            Err(err) => return Err(err),
        };
        let held = match self.mode_of(instrument).await {
            Ok(mode) => mode.leverage,
            Err(unread) => {
                warn!(
                    exchange = %self.line.exchange,
                    symbol,
                    "the leverage could not be read back after a change that may stand, so its \
                     outcome is unknown: {unread}"
                );
                return Err(unsettled(symbol, leverage, lost, &unread));
            }
        };
        match lost {
            _ if held == leverage => Ok(held),
            Some(err) => Err(err),
            None => Err(unset(symbol, leverage, held)),
        }
    }
}

/// What a change that may stand fails with where the leverage could not be
/// read back: an unknown outcome, the lost answer's own where there is one,
/// and never the kind of the reading that failed.
fn unsettled(
    symbol: &str,
    asked: Leverage,
    lost: Option<ExchangeError>,
    unread: &ExchangeError,
) -> ExchangeError {
    lost.unwrap_or_else(|| {
        ExchangeError::api(
            ExchangeErrorKind::OutcomeUnknown,
            None,
            format!(
                "binance answered that the leverage of {symbol} is set to {asked}, and what it \
                 holds could not be read back: {unread}"
            ),
        )
    })
}

/// A leverage Binance holds in place of the one it was asked to set.
fn unset(symbol: &str, asked: Leverage, held: Leverage) -> ExchangeError {
    ExchangeError::api(
        ExchangeErrorKind::Rejected,
        None,
        format!(
            "binance holds a leverage of {held} for {symbol} after it was asked to set {asked}"
        ),
    )
}
