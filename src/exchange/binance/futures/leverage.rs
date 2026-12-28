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
//!    position, and so the margin and the liquidation price under it. The
//!    conditional orders are read first, then the orders, then the position:
//!    each can only become the next, so one that triggers or fills between
//!    two reads is met by the later read, and the three describe one moment,
//!    the last read's, unless an order was placed after the first.
//! 3. **What Binance then holds is read back,** and is the answer. A change
//!    whose own answer was lost, or cannot be read, is settled by that
//!    reading alone, and never sent again on a guess. Where the reading
//!    fails as well, the change may stand, so the call fails as an unknown
//!    outcome and never with the reading's own kind, which would say
//!    nothing was done.
//!
//! The change goes at once or fails. It is never held back for a rate limit
//! to pass, nor sent again after a refusal that asks to be retried, since
//! what it was decided on would be stale by then: it goes a second time
//! only where Binance refused its timestamp, with the clock read again.
//!
//! **It is decided, and read back, on what Binance says now,** so it is
//! refused in the monitoring lane, before anything is asked. A read there
//! may be answered with what another was told up to a second ago
//! ([`super::super::transport`]): the check could miss a position opened
//! since, and the reading back could be the very answer the check was
//! given, from before the change.
//!
//! **The second condition is checked, not enforced.** Binance has no request
//! that sets a leverage only while a symbol is flat, so the checks and the
//! change are separate requests. They hold against what QuantForge itself
//! sends, whose writers take turns by the position's lease (ADR 0002 §2),
//! which whoever sets a leverage holds: with no order placed since the
//! first read, the symbol is flat and free of orders when the change goes.
//! An order that reaches the account from elsewhere after that read is not
//! seen.

use async_trait::async_trait;
use serde_json::Value;
use tracing::warn;

use super::super::transport::{Effect, Request};
use super::client::BinanceFuturesClient;
use super::{settings, wire};
use crate::exchange::Lane;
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
        if self.lane == Lane::Monitoring {
            return Err(refused(format!(
                "the leverage of {symbol} is set on what binance says now, and a read in the \
                 monitoring lane may be an answer of a second ago: set it in another lane"
            )));
        }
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
        // What may yet become a position is read before the position.
        for (path, what) in [
            (paths.open_stops, "conditional orders"),
            (paths.open_orders, "orders"),
        ] {
            let listed = self.signed(path, vec![("symbol", symbol.to_string())]);
            let count = open(&listed.await?, what)?;
            if count > 0 {
                return Err(refused(format!("{only_flat}: it has {count} open {what}")));
            }
        }
        let position = self.position(instrument).await?;
        if let Some(held) = position.exposure.filter(|held| !held.size.is_zero()) {
            return Err(refused(format!(
                "{only_flat}: it holds a {} position of {}",
                held.side, held.size
            )));
        }

        let change = vec![
            ("symbol", symbol.to_string()),
            ("leverage", leverage.value().trunc().to_string()),
        ];
        let request = Request::signed(Effect::Setting, paths.leverage, change).on(self.lane);
        let answered = match self.transport.send(request).await {
            Ok(answer) => settings::leverage_set(instrument, answer),
            Err(err) => Err(err),
        };
        // What the call fails with unless the leverage is read back as asked:
        // an answer that was lost, or one that cannot be read, leaves open
        // whether the change was made.
        let unknown = match answered {
            Ok(answered) if answered == leverage => None,
            Ok(answered) => return Err(unset(symbol, leverage, answered)),
            Err(err) => match err.kind() {
                ExchangeErrorKind::OutcomeUnknown => Some(err),
                ExchangeErrorKind::InvalidResponse => Some(unread(symbol, leverage, &err)),
                _ => return Err(err),
            },
        };
        if let Some(err) = &unknown {
            warn!(
                exchange = %self.line.exchange,
                symbol,
                "whether binance made a leverage change is unknown: reading the leverage back \
                 to see: {err}"
            );
        }
        let held = match self.mode_of(instrument).await {
            Ok(mode) => mode.leverage,
            Err(failed) => {
                warn!(
                    exchange = %self.line.exchange,
                    symbol,
                    "the leverage could not be read back after a change that may stand, so its \
                     outcome is unknown: {failed}"
                );
                return Err(unsettled(symbol, leverage, unknown, &failed));
            }
        };
        match unknown {
            _ if held == leverage => Ok(held),
            Some(err) => Err(err),
            None => Err(unset(symbol, leverage, held)),
        }
    }
}

/// What a change fails with, unless it is read back as made, where Binance
/// answered it with what cannot be read: an unknown outcome, since an
/// unreadable answer is no refusal.
fn unread(symbol: &str, asked: Leverage, answer: &ExchangeError) -> ExchangeError {
    ExchangeError::api(
        ExchangeErrorKind::OutcomeUnknown,
        None,
        format!(
            "binance's answer to a change of the leverage of {symbol} to {asked} cannot be \
             read, so whether it was made is unknown: read the leverage back before setting it \
             again: {answer}"
        ),
    )
}

/// What a change that may stand fails with where the leverage could not be
/// read back: an unknown outcome, the one its own answer left where there is
/// one, and never the kind of the reading that failed.
fn unsettled(
    symbol: &str,
    asked: Leverage,
    unknown: Option<ExchangeError>,
    failed: &ExchangeError,
) -> ExchangeError {
    unknown.unwrap_or_else(|| {
        ExchangeError::api(
            ExchangeErrorKind::OutcomeUnknown,
            None,
            format!(
                "binance answered that the leverage of {symbol} is set to {asked}, and what it \
                 holds could not be read back: {failed}"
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
