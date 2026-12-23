//! What an order of a run leaves in the run's record once it can fill no
//! more: the position, the order event, for an exit the closed trade, and
//! the order journal's last row of it. The order a run has just sent is
//! booked here, and so is one that a reconciliation finds executed where
//! the run that sent it ended before it recorded it ([`super::reconcile`]):
//! both leave the same record, whichever process wrote it.
//!
//! The position goes first: an order that executed has to be in the run's
//! state even where a journal write after it fails, since a run resumed
//! without it would enter again, or sell twice. Every write is made until
//! the store takes it ([`FillJournal`]), and the order is never sent again.

use super::orders::OrderJournal;
use super::reconcile::NEWEST;
use super::record::{FillJournal, together};
use super::{LiveTradeConfig, LiveTradeEngine, LiveTradeSummary};
use crate::EngineError;
use crate::{
    BotRunState, Candle, ClosedTrade, ExchangeOrder, OrderLifecycle, PositionState, RunStatus,
    Side, StorageError, SymbolRules, TimestampMs, TransitionSource, VenueOrderId, now_utc_ms,
};
use rust_decimal::Decimal;
use tracing::warn;

/// An order of a run that can fill no more.
pub(super) struct Settled<'o> {
    pub(super) order: &'o ExchangeOrder,
    /// What reported it.
    pub(super) source: TransitionSource,
    pub(super) lifecycle: &'o mut OrderLifecycle,
    pub(super) undated: Undated,
    /// Whether the run's record may hold some of what the order left
    /// already, by the hand of whoever sent it: it is then looked for
    /// before it is written.
    pub(super) found: bool,
}

/// The times that stand in for the ones the exchange did not report.
#[derive(Clone, Copy)]
pub(super) struct Undated {
    /// An entry's, where the position does not have it.
    pub(super) entry_ms: TimestampMs,
    /// The order's own.
    pub(super) order_ms: TimestampMs,
}

impl Undated {
    /// Those of `bar`, which the order was decided on.
    pub(super) fn by(bar: &Candle) -> Self {
        Self {
            entry_ms: bar.open_time_ms,
            order_ms: bar.close_time_ms,
        }
    }

    /// `requested_at_ms`, when the order's request was recorded: a market
    /// order fills within moments of it.
    pub(super) fn at(requested_at_ms: TimestampMs) -> Self {
        Self {
            entry_ms: requested_at_ms,
            order_ms: requested_at_ms,
        }
    }
}

/// What a booking goes by, and what the run's record held of the order
/// before it.
struct Booking<'b> {
    cfg: &'b LiveTradeConfig,
    rules: &'b SymbolRules,
    fills: FillJournal<'b>,
    orders: OrderJournal<'b>,
    holds_event: bool,
    holds_trade: bool,
}

impl LiveTradeEngine<'_> {
    /// Books `settled`, an order of the run of `run_state`: its position,
    /// and then what else the order left. An error after the position is
    /// recorded says so.
    pub(super) async fn book(
        &self,
        cfg: &LiveTradeConfig,
        run_state: &mut BotRunState,
        rules: &SymbolRules,
        settled: Settled<'_>,
        summary: &mut LiveTradeSummary,
    ) -> Result<(), EngineError> {
        let fills = FillJournal::new(self.journal_store).with_interrupts(&self.interrupts);
        let run_id = &run_state.run_id;
        let booking = Booking {
            cfg,
            rules,
            holds_event: settled.found && fills.holds_event(run_id, settled.order, NEWEST)?,
            holds_trade: settled.found && fills.holds_exit(run_id, settled.order, NEWEST)?,
            fills,
            orders: OrderJournal::new(self.journal_store).with_interrupts(&self.interrupts),
        };
        match settled.lifecycle.subject().side {
            Side::Buy => self.book_entry(&booking, run_state, settled).await,
            Side::Sell => self.book_exit(&booking, run_state, settled, summary).await,
        }
    }

    /// The first attempt at the order's event, whose failure is deferred
    /// until the position is persisted: an executed order must be reflected
    /// in local state even when the journal write fails, otherwise a
    /// restart sees a flat position and doubles the exposure. Both are then
    /// written until the store takes them, and the answer's row in the
    /// order journal after them.
    fn first_event(
        &self,
        booking: &Booking<'_>,
        run_id: &str,
        order: &ExchangeOrder,
    ) -> Result<(), StorageError> {
        match booking.holds_event {
            true => Ok(()),
            false => self.journal_store.append_order_event(run_id, order),
        }
    }

    async fn book_entry(
        &self,
        booking: &Booking<'_>,
        run_state: &mut BotRunState,
        settled: Settled<'_>,
    ) -> Result<(), EngineError> {
        let Settled {
            order,
            source,
            lifecycle,
            undated,
            ..
        } = settled;
        let Booking {
            cfg,
            rules,
            fills,
            orders,
            ..
        } = booking;
        let run_id = run_state.run_id.clone();
        let appended = self.first_event(booking, &run_id, order);
        let executed_qty = order.executed_qty.ok_or_else(|| {
            EngineError::InvalidState(format!(
                "exchange did not report an executed quantity for entry order {}; \
                 reconcile the position manually with `monitor status`",
                id_text(&order.order_id)
            ))
        })?;
        if executed_qty <= Decimal::ZERO {
            warn!("entry order had zero executed quantity");
            fills.append_order_event(&run_id, order, appended).await?;
            orders.report(lifecycle, order, source).await?;
            return Ok(());
        }

        // The buy has executed: the position must be recorded even
        // when parts of the response are missing. Fills neither
        // answered nor read from the account's trades mean the gross
        // quantity is recorded, since no fee deduction can be
        // computed, and the run then stops (below) rather than trade
        // on a quantity a fee may not have come off. A missing price
        // is recorded as None and will fail the exit explicitly
        // instead of fabricating PnL.
        let net = order.net_base_qty_after_base_fees(&rules.base_asset);
        let qty = match net {
            Some(net) => net,
            None => executed_qty,
        };
        if qty <= Decimal::ZERO {
            warn!("entry order netted zero quantity after fees");
            fills.append_order_event(&run_id, order, appended).await?;
            orders.report(lifecycle, order, source).await?;
            return Ok(());
        }
        if order.average_price().is_none() {
            warn!(
                order_id = id_text(&order.order_id),
                "exchange did not report a fill price for the entry; closing \
                 this position will not produce a trade record"
            );
        }

        run_state.position = PositionState {
            qty,
            entry_price: order.average_price(),
            entry_time_ms: order.transact_time_ms.or(Some(undated.order_ms)),
            entry_order_id: order.order_id.clone(),
        };

        run_state.updated_at_ms = now_utc_ms();
        run_state.status = RunStatus::Running;
        run_state.last_error = None;
        fills.save_state(run_state, order).await?;
        fills.append_order_event(&run_id, order, appended).await?;
        // A row the order journal does not take never hides why the
        // run stops before it trades on the position.
        let reported = orders.report(lifecycle, order, source).await.map(drop);
        let netted = match net {
            Some(_) => Ok(()),
            None => Err(EngineError::InvalidState(format!(
                "the fills of entry order {}, which executed {executed_qty} {base}, \
                 could not be read, so the position records all {executed_qty}, though \
                 a fee paid in {base} would have come off it: the run stops before it \
                 trades on that; see what the order paid with `monitor trades --symbol \
                 {symbol}`",
                id_text(&order.order_id),
                base = rules.base_asset,
                symbol = cfg.market.symbol,
            ))),
        };
        together(netted, reported)
    }

    async fn book_exit(
        &self,
        booking: &Booking<'_>,
        run_state: &mut BotRunState,
        settled: Settled<'_>,
        summary: &mut LiveTradeSummary,
    ) -> Result<(), EngineError> {
        let Settled {
            order,
            source,
            lifecycle,
            undated,
            ..
        } = settled;
        let Booking {
            cfg,
            rules,
            fills,
            orders,
            ..
        } = booking;
        let run_id = run_state.run_id.clone();
        let appended = self.first_event(booking, &run_id, order);
        let executed_qty = order.executed_qty.ok_or_else(|| {
            EngineError::InvalidState(format!(
                "exchange did not report an executed quantity for exit order {}; \
                 run state left unchanged — reconcile manually with `monitor status`",
                id_text(&order.order_id)
            ))
        })?;
        let closed_qty = executed_qty.min(run_state.position.qty);
        if closed_qty <= Decimal::ZERO {
            warn!("exit order had zero executed quantity");
            fills.append_order_event(&run_id, order, appended).await?;
            orders.report(lifecycle, order, source).await?;
            return Ok(());
        }

        // The sell has executed on the exchange, so the local
        // position is updated and persisted before anything below
        // can fail. A missing price then aborts with a clear error
        // instead of writing a closed-trade row with fabricated PnL.
        let position_before = run_state.position.clone();
        let remaining_qty = (position_before.qty - closed_qty).max(Decimal::ZERO);
        // A remnant too small to sell is dust: kept as an open
        // position it would wedge the run, whose exits skip it as
        // unsellable while its entries are no-ops on a position
        // that reads as open.
        if remaining_qty > Decimal::ZERO && !rules.is_dust(remaining_qty) {
            run_state.position.qty = remaining_qty;
        } else {
            if remaining_qty > Decimal::ZERO {
                warn!(
                    written_off_qty = %remaining_qty,
                    "position remnant after exit is below the tradeable minimum; \
                     writing it off so the run does not wedge on unsellable dust"
                );
            }
            run_state.position = PositionState::flat();
        }
        run_state.updated_at_ms = now_utc_ms();
        run_state.status = RunStatus::Running;
        run_state.last_error = None;
        fills.save_state(run_state, order).await?;
        fills.append_order_event(&run_id, order, appended).await?;
        // The closed trade is written before the order journal's
        // row, which never stands in its way, not even while the
        // store keeps it waiting; the row's failure is reported
        // after it.
        let closed = async {
            if booking.holds_trade {
                return Ok(());
            }
            let entry_price = position_before.entry_price.ok_or_else(|| {
                EngineError::InvalidState(
                    "position had no recorded entry price; the exit was executed and \
                     position state updated, but no closed-trade row was written \
                     because its PnL would be fabricated"
                        .to_string(),
                )
            })?;
            let exit_price = order.average_price().ok_or_else(|| {
                EngineError::InvalidState(format!(
                    "exchange did not report a fill price for exit order {}; the exit \
                     was executed and position state updated, but no closed-trade row \
                     was written because its PnL would be fabricated",
                    id_text(&order.order_id)
                ))
            })?;

            let closed_trade = ClosedTrade {
                symbol: cfg.market.symbol.clone(),
                entry_time_ms: position_before.entry_time_ms.unwrap_or(undated.entry_ms),
                exit_time_ms: order.transact_time_ms.unwrap_or(undated.order_ms),
                entry_price,
                exit_price,
                qty: closed_qty,
                gross_quote_pnl: (exit_price - entry_price) * closed_qty,
                entry_order_id: position_before.entry_order_id.clone(),
                exit_order_id: order.order_id.clone(),
            };
            fills
                .append_closed_trade(&run_id, order, &closed_trade)
                .await?;
            summary.closed_trades += 1;
            Ok::<(), EngineError>(())
        }
        .await;
        let reported = orders.report(lifecycle, order, source).await.map(drop);
        together(closed, reported)
    }
}

/// The venue's order ID for a message, or `none` where it reported none.
fn id_text(id: &Option<VenueOrderId>) -> &str {
    id.as_ref().map_or("none", |id| id.as_str())
}
