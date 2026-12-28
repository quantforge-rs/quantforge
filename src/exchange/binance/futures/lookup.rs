//! What became of an order: the order read back by its client ID, an
//! instrument's open orders, and the account's trades of an instrument.
//! Signed, and reads alone: nothing here sends or cancels an order.
//!
//! - **An order is asked for by the client ID it was sent under,** which
//!   was recorded before its request. Binance answers −2013 where it knows
//!   no such order: that is "not found", stamped with the time the answer
//!   came, and proves nothing by itself (ADR 0002 §9). An order that ended
//!   without a fill is found for three days and any other for ninety, so a
//!   lookup past those proves nothing either. Each lookup is answered for
//!   its caller alone, in whichever lane: what is decided on it is decided
//!   on what Binance says now.
//! - **The trades of a window are read whole.** Binance gives the trades of
//!   at most seven days, and at most 1,000 of them, in one answer, and no
//!   page says which it gives where a window holds more. So a window is
//!   read a week at a time, and a part whose answer comes full is read
//!   again as two halves: only an answer with room left is taken for all
//!   of its span. A millisecond that still fills an answer cannot be read
//!   whole, and fails the call. The fills come out oldest first, by time
//!   and then by Binance's own number for the trade.
//!
//! The account's income records, the ledger of ADR 0002 §12, are read by
//! the story that builds a cycle's PnL from them (ALG-764): until then the
//! port refuses them.

use std::collections::{HashSet, VecDeque};

use async_trait::async_trait;
use serde_json::Value;

use super::client::BinanceFuturesClient;
use super::order_wire::{self, Trade};
use super::reads::by_symbol;
use super::wire::unreadable;
use crate::model::futures::{
    ClientOrderId, FuturesFill, FuturesOrder, LedgerRecord, OrderLookup, TimeWindow,
};
use crate::model::{InstrumentId, TimestampMs};
use crate::ports::futures::OrderQueryConnector;
use crate::ports::{ExchangeError, ExchangeErrorKind};

/// The most trades Binance gives in one answer.
pub(super) const TRADES_PER_PAGE: usize = 1_000;

/// The longest span of time one request for trades may name: seven days,
/// less a millisecond, since both ends are part of the span.
pub(super) const TRADES_SPAN_MS: i64 = 7 * 86_400_000 - 1;

/// How long Binance goes on finding an order that ended without a fill:
/// three days from when it was created.
pub(super) const UNFILLED_ORDER_KEPT_MS: i64 = 3 * 86_400_000;

/// The rows of an answer that is a list.
fn listed(answer: Value, what: &str) -> Result<Vec<Value>, ExchangeError> {
    match answer {
        Value::Array(rows) => Ok(rows),
        _ => Err(unreadable(format!("binance's {what} are no list"))),
    }
}

#[async_trait]
impl OrderQueryConnector for BinanceFuturesClient {
    async fn order(
        &self,
        instrument: &InstrumentId,
        client_order_id: &ClientOrderId,
    ) -> Result<OrderLookup, ExchangeError> {
        let symbol = self.symbol_of(instrument)?;
        let asked = client_order_id.to_string();
        let params = vec![
            ("symbol", symbol.to_string()),
            ("origClientOrderId", asked.clone()),
        ];
        let answer = match self.signed_alone(self.line.paths.order, params).await {
            Ok(answer) => answer,
            Err(err) if err.kind() == ExchangeErrorKind::UnknownOrder => {
                return Ok(OrderLookup::NotFound {
                    queried_at_ms: self.now_ms(),
                });
            }
            Err(err) => return Err(err),
        };
        let order = order_wire::order(instrument, answer)?;
        if order.client_id.as_deref() != Some(asked.as_str()) {
            return Err(unreadable(format!(
                "binance answered with the order {}, and {asked} was asked for",
                order
                    .client_id
                    .as_deref()
                    .unwrap_or("of no client order id")
            )));
        }
        Ok(OrderLookup::Found(Box::new(order)))
    }

    async fn open_orders(
        &self,
        instrument: &InstrumentId,
    ) -> Result<Vec<FuturesOrder>, ExchangeError> {
        let symbol = self.symbol_of(instrument)?;
        let answer = self.signed(self.line.paths.open_orders, by_symbol(symbol));
        listed(answer.await?, "open orders")?
            .into_iter()
            .map(|row| order_wire::order(instrument, row))
            .collect()
    }

    async fn fills(
        &self,
        instrument: &InstrumentId,
        window: TimeWindow,
    ) -> Result<Vec<FuturesFill>, ExchangeError> {
        let symbol = self.symbol_of(instrument)?;
        // The spans still to be read, oldest first: a week at a time.
        let mut spans = VecDeque::new();
        let mut start = window.start_ms();
        loop {
            let end = start.saturating_add(TRADES_SPAN_MS).min(window.end_ms());
            spans.push_back((start, end));
            if end >= window.end_ms() {
                break;
            }
            start = end + 1;
        }
        let mut trades: Vec<Trade> = Vec::new();
        let mut seen = HashSet::new();
        while let Some((start, end)) = spans.pop_front() {
            let rows = self.trades_of(symbol, start, end).await?;
            if rows.len() > TRADES_PER_PAGE {
                return Err(unreadable(format!(
                    "binance answered with {} trades of {symbol} where {TRADES_PER_PAGE} were \
                     asked for",
                    rows.len()
                )));
            }
            if rows.len() == TRADES_PER_PAGE {
                // A full answer may leave trades out, and nothing says
                // which: each half of its span is asked again.
                if start == end {
                    return Err(unreadable(format!(
                        "binance lists {TRADES_PER_PAGE} trades of {symbol} or more in one \
                         millisecond, {start}, which no answer holds whole"
                    )));
                }
                let middle = start + (end - start) / 2;
                spans.push_front((middle + 1, end));
                spans.push_front((start, middle));
                continue;
            }
            for row in rows {
                let trade = order_wire::trade(instrument, row)?;
                if !(start..=end).contains(&trade.time_ms) {
                    return Err(unreadable(format!(
                        "binance answered with the trade {} of {symbol}, made at {}, where those \
                         from {start} to {end} were asked for",
                        trade.id, trade.time_ms
                    )));
                }
                if !seen.insert(trade.id) {
                    return Err(unreadable(format!(
                        "binance lists the trade {} of {symbol} twice",
                        trade.id
                    )));
                }
                trades.push(trade);
            }
        }
        trades.sort_by_key(|trade| (trade.time_ms, trade.id));
        Ok(trades.into_iter().map(|trade| trade.fill).collect())
    }

    async fn ledger(&self, _window: TimeWindow) -> Result<Vec<LedgerRecord>, ExchangeError> {
        Err(ExchangeError::InvalidRequest {
            message: "binance's futures income records are not read by this build yet: nothing \
                      was asked"
                .to_string(),
        })
    }
}

impl BinanceFuturesClient {
    /// The account's trades of `symbol` made from `start` to `end`, both
    /// included, as one answer gives them: all of them where it has room
    /// left.
    async fn trades_of(
        &self,
        symbol: &str,
        start: TimestampMs,
        end: TimestampMs,
    ) -> Result<Vec<Value>, ExchangeError> {
        let params = vec![
            ("symbol", symbol.to_string()),
            ("startTime", start.to_string()),
            ("endTime", end.to_string()),
            ("limit", TRADES_PER_PAGE.to_string()),
        ];
        let answer = self.signed_alone(self.line.paths.trades, params).await?;
        listed(answer, "trades")
    }
}
