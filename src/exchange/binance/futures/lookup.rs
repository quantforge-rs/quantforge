//! What became of an order: the order read back by its client ID, an
//! instrument's open orders, the account's trades of an instrument, and the
//! orders Binance itself placed on it. Signed, and reads alone: nothing here
//! sends or cancels an order.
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
//! - **The orders Binance placed itself are listed apart.** Where it
//!   liquidates or deleverages a position it places the order, under a
//!   client ID of its own (`autoclose-…`, `adl_autoclose`), and lists it
//!   among the account's forced orders, a hundred to an answer at most. A
//!   window of them is read whole as a window of trades is. A trade says
//!   nothing of who placed its order, so a liquidation's trades are told
//!   from these orders, by Binance's ID for each
//!   ([`FuturesFill::told_by`]).
//! - **Nothing is read past what Binance keeps.** It keeps an account's
//!   trades and its income records for three months, and the orders it
//!   placed itself for 90 days, and answers for an older span with whatever
//!   it has left, without a word of what it dropped. So a window that starts
//!   earlier than [`HISTORY_KEPT_MS`] ago is refused, unasked: its caller
//!   asks for what can still be read whole, and knows what came before as
//!   history Binance no longer gives.
//!
//! The account's income records, the ledger of ADR 0002 §12, are listed the
//! same way, an answer at a time and each span whole: [`super::income`]
//! reads them.

use std::collections::{HashSet, VecDeque};

use async_trait::async_trait;
use serde_json::Value;

use super::client::BinanceFuturesClient;
use super::order_wire::{self, Trade};
use super::reads::by_symbol;
use super::wire::unreadable;
use crate::model::futures::{
    ClientOrderId, FuturesFill, FuturesOrder, LedgerRecord, OrderLookup, OrderOrigin, TimeWindow,
};
use crate::model::{InstrumentId, TimestampMs};
use crate::ports::futures::OrderQueryConnector;
use crate::ports::{ExchangeError, ExchangeErrorKind};

/// The most trades Binance gives in one answer.
pub(super) const TRADES_PER_PAGE: usize = 1_000;

/// The longest span of time one request for trades may name: seven days,
/// less a millisecond, since both ends are part of the span.
pub(super) const TRADES_SPAN_MS: i64 = 7 * 86_400_000 - 1;

/// The most forced orders Binance gives in one answer.
pub(super) const FORCED_ORDERS_PER_PAGE: usize = 100;

/// The most income records Binance gives in one answer.
pub(super) const INCOME_PER_PAGE: usize = 1_000;

/// How far back a line's own records of an account are relied on: its
/// trades, its income records and the orders it placed itself. Three months
/// are 89 days at the least, and a day less is relied on, so that nothing
/// at the edge of what Binance is dropping is taken for whole.
pub(super) const HISTORY_KEPT_MS: i64 = 88 * 86_400_000;

/// What a line lists by when it was made, an answer at a time.
#[derive(Clone, Copy, Debug)]
pub(super) enum Listed {
    Trades,
    ForcedOrders,
    Income,
}

impl Listed {
    /// The most of them Binance gives in one answer.
    const fn per_page(self) -> usize {
        match self {
            Self::Trades => TRADES_PER_PAGE,
            Self::ForcedOrders => FORCED_ORDERS_PER_PAGE,
            Self::Income => INCOME_PER_PAGE,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Trades => "trades",
            Self::ForcedOrders => "forced orders",
            Self::Income => "income records",
        }
    }
}

/// One span of a window, both ends included, with the rows Binance listed
/// for it.
pub(super) type Span = (TimestampMs, TimestampMs, Vec<Value>);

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
        let mut trades: Vec<Trade> = Vec::new();
        let mut seen = HashSet::new();
        for (start, end, rows) in self.read_whole(Listed::Trades, symbol, window).await? {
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

    async fn forced_orders(
        &self,
        instrument: &InstrumentId,
        window: TimeWindow,
    ) -> Result<Vec<FuturesOrder>, ExchangeError> {
        let symbol = self.symbol_of(instrument)?;
        let mut forced: Vec<FuturesOrder> = Vec::new();
        let mut seen = HashSet::new();
        let spans = self.read_whole(Listed::ForcedOrders, symbol, window);
        for (_, _, rows) in spans.await? {
            for row in rows {
                let order = order_wire::order(instrument, row)?;
                let number = &order.venue_order_id;
                if order.origin == OrderOrigin::Client {
                    return Err(unreadable(format!(
                        "binance lists the order {number} of {symbol} among those it placed \
                         itself, under the client order id {}, which says an account holder \
                         placed it",
                        order.client_id.as_deref().unwrap_or_default()
                    )));
                }
                if !seen.insert(number.clone()) {
                    return Err(unreadable(format!(
                        "binance lists the forced order {number} of {symbol} twice"
                    )));
                }
                forced.push(order);
            }
        }
        // A whole number, as Binance writes an order's ID, counts as one.
        forced.sort_by_key(|order| {
            let number = order.venue_order_id.as_str();
            (order.updated_at_ms, number.len(), number.to_string())
        });
        Ok(forced)
    }

    async fn ledger(
        &self,
        instrument: &InstrumentId,
        window: TimeWindow,
    ) -> Result<Vec<LedgerRecord>, ExchangeError> {
        self.income(instrument, window).await
    }
}

impl BinanceFuturesClient {
    /// Every row Binance lists of `symbol` within `window`, read whole: a
    /// week at a time, and a span whose answer comes full read again as two
    /// halves, since nothing says which rows a full answer leaves out. The
    /// spans come oldest first, each with the rows of its own answer. A
    /// window that starts before what Binance still keeps is refused,
    /// unasked.
    pub(super) async fn read_whole(
        &self,
        listed: Listed,
        symbol: &str,
        window: TimeWindow,
    ) -> Result<Vec<Span>, ExchangeError> {
        let (per_page, name) = (listed.per_page(), listed.name());
        let kept_from_ms = self.now_ms().saturating_sub(HISTORY_KEPT_MS);
        if window.start_ms() < kept_from_ms {
            return Err(ExchangeError::InvalidRequest {
                message: format!(
                    "binance keeps an account's {name} for three months, and those of {symbol} \
                     from {} were asked for, before {kept_from_ms}, from when they can still be \
                     read whole: nothing was asked",
                    window.start_ms()
                ),
            });
        }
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
        let mut read = Vec::new();
        while let Some((start, end)) = spans.pop_front() {
            let rows = self.page_of(listed, symbol, start, end).await?;
            if rows.len() > per_page {
                return Err(unreadable(format!(
                    "binance answered with {} {name} of {symbol} where {per_page} were asked for",
                    rows.len()
                )));
            }
            if rows.len() == per_page {
                // A full answer may leave rows out, and nothing says which:
                // each half of its span is asked again.
                if start == end {
                    return Err(unreadable(format!(
                        "binance lists {per_page} {name} of {symbol} or more in one millisecond, \
                         {start}, which no answer holds whole"
                    )));
                }
                let middle = start + (end - start) / 2;
                spans.push_front((middle + 1, end));
                spans.push_front((start, middle));
                continue;
            }
            read.push((start, end, rows));
        }
        Ok(read)
    }

    /// What Binance lists of `symbol` from `start` to `end`, both included,
    /// as one answer gives it: all of it where the answer has room left.
    async fn page_of(
        &self,
        listed: Listed,
        symbol: &str,
        start: TimestampMs,
        end: TimestampMs,
    ) -> Result<Vec<Value>, ExchangeError> {
        let params = vec![
            ("symbol", symbol.to_string()),
            ("startTime", start.to_string()),
            ("endTime", end.to_string()),
            ("limit", listed.per_page().to_string()),
        ];
        let path = match listed {
            Listed::Trades => self.line.paths.trades,
            Listed::ForcedOrders => self.line.paths.forced_orders,
            Listed::Income => self.line.paths.income,
        };
        let answer = self.signed_alone(path, params).await?;
        self::listed(answer, listed.name())
    }
}
