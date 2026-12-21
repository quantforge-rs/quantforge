//! Order execution: the dry-run vs live branch, exchange interaction,
//! exchange-rule gates, and the journal/position writes that follow a
//! filled order. Every amount an order carries is fitted to the market's
//! rules ([`SymbolRules`]) before it is sent or simulated.
//!
//! An order's client ID comes from the run, what the order is, and the bar
//! the run decided on ([`SpotClientOrderId`]), so the same decision asks
//! for the same order. A request that ends with no answer is looked up by
//! that ID for as long as an order may take to reach the books, and never
//! sent again ([`submit_once`]); one still not found fails the run, which
//! names it. An entry whose answer carried no fills reads them from the
//! account's trades; where they never add up to what it executed, it
//! records the gross quantity and stops the run.
//!
//! Every order, a dry run's simulated one too, is recorded in the order
//! journal before it is sent ([`OrderJournal::request`]), and nothing is
//! sent until the store takes it; its answer's row follows what the fill
//! left in the run's journal, and a refusal is recorded with the
//! exchange's reason.

use super::orders::{OrderJournal, run_order};
use super::record::{FillJournal, together};
use super::{LiveTradeConfig, LiveTradeEngine, LiveTradeSummary};
use crate::EngineError;
use crate::{
    AccountConnector, BotRunState, Candle, ClosedTrade, ExchangeOrder, ExecutionMode, Fill, Lookup,
    MarketOrderRequest, OrderStatus, PositionState, RunStatus, Side, SpotClientOrderId,
    SpotOrderLeg, SymbolRules, TargetPosition, TransitionSource, VenueOrderId, now_utc_ms,
    submit_once_reported,
};
use rust_decimal::Decimal;
use std::time::Duration;
use tracing::{info, warn};

impl<'a> LiveTradeEngine<'a> {
    pub(super) async fn execute_target(
        &self,
        cfg: &LiveTradeConfig,
        run_state: &mut BotRunState,
        target: TargetPosition,
        reference_bar: &Candle,
        summary: &mut LiveTradeSummary,
    ) -> Result<(), EngineError> {
        // The rules as they stand for this order: the connector keeps them
        // a while and reads them again once they are old, so a long run
        // meets a market's changed rules without a request per order. A
        // live exit that the copy kept finds too small to sell reads them
        // afresh, since the write-off that follows is never undone.
        let mut rules = self
            .market_data
            .fetch_symbol_rules(&cfg.market.symbol)
            .await?;
        if cfg.execution_mode == ExecutionMode::Live
            && target == TargetPosition::Flat
            && rules.is_dust(run_state.position.qty)
        {
            rules = self
                .market_data
                .refresh_symbol_rules(&cfg.market.symbol)
                .await?;
        }
        let rules = &rules;
        // The entry size is held to the minimum notional in BOTH execution
        // modes, so a clean dry run implies the same notional validation a
        // live entry performs. Exit-side quantity checks (balance, min/max
        // lot rules) depend on live balances and still run only in live
        // mode.
        let quote_order_qty = match target {
            TargetPosition::LongAllIn => entry_size(rules, cfg.quote_order_qty)?,
            TargetPosition::Flat => cfg.quote_order_qty,
        };

        let orders = OrderJournal::new(self.journal_store).with_interrupts(&self.interrupts);
        let run_id = run_state.run_id.clone();
        let (order, source, mut lifecycle) = match cfg.execution_mode {
            ExecutionMode::DryRun => {
                let order = synthetic_market_order(
                    rules,
                    run_state,
                    target,
                    quote_order_qty,
                    reference_bar,
                )?;
                let id = client_order_id(SpotOrderLeg::Dry, run_state, reference_bar);
                let lifecycle = orders
                    .request(run_order(cfg, &run_id, order.side, id.as_str()))
                    .await?;
                (order, TransitionSource::Simulation, lifecycle)
            }
            ExecutionMode::Live => {
                let venue = self.signed.ok_or_else(|| {
                    EngineError::InvalidConfig("live mode requires a trading venue".to_string())
                })?;
                match target {
                    TargetPosition::LongAllIn => {
                        let id = client_order_id(SpotOrderLeg::Entry, run_state, reference_bar);
                        let request = MarketOrderRequest {
                            symbol: cfg.market.symbol.clone(),
                            side: Side::Buy,
                            quantity: None,
                            quote_order_qty: Some(quote_order_qty),
                            new_client_order_id: Some(id.to_string()),
                        };
                        let mut lifecycle = orders
                            .request(run_order(cfg, &run_id, Side::Buy, id.as_str()))
                            .await?;
                        let (order, source) = match submit_once_reported(
                            venue.trading,
                            &cfg.market.symbol,
                            id.as_str(),
                            Lookup::PROPAGATION.until_final(),
                            venue.trading.submit_market_order(&request),
                        )
                        .await
                        {
                            Ok(answered) => answered,
                            Err(error) => return Err(orders.refused(&mut lifecycle, error).await),
                        };
                        (with_fills(venue.account, order).await, source, lifecycle)
                    }
                    TargetPosition::Flat => {
                        // A position too small to sell under the rules as
                        // they stand, a minimum risen since its entry among
                        // them, is dust: written off as the remnant of an
                        // exit is, so that the run does not wedge on it.
                        if rules.is_dust(run_state.position.qty) {
                            warn!(
                                written_off_qty = %run_state.position.qty,
                                "position is below the tradeable minimum, so no sell is sent; \
                                 writing it off so the run does not wedge on unsellable dust"
                            );
                            run_state.position = PositionState::flat();
                            return Ok(());
                        }
                        let balances = venue.account.account_balances().await?;
                        let free_base_qty = balances
                            .into_iter()
                            .find(|balance| balance.asset.eq_ignore_ascii_case(&rules.base_asset))
                            .map(|balance| balance.free)
                            .unwrap_or(Decimal::ZERO);

                        let held = free_base_qty.min(run_state.position.qty);
                        let Some(requested_qty) = exit_size(rules, held, run_state.position.qty)?
                        else {
                            return Ok(());
                        };

                        let id = client_order_id(SpotOrderLeg::Exit, run_state, reference_bar);
                        let request = MarketOrderRequest {
                            symbol: cfg.market.symbol.clone(),
                            side: Side::Sell,
                            quantity: Some(requested_qty),
                            quote_order_qty: None,
                            new_client_order_id: Some(id.to_string()),
                        };
                        let mut lifecycle = orders
                            .request(run_order(cfg, &run_id, Side::Sell, id.as_str()))
                            .await?;
                        match submit_once_reported(
                            venue.trading,
                            &cfg.market.symbol,
                            id.as_str(),
                            Lookup::PROPAGATION.until_final(),
                            venue.trading.submit_market_order(&request),
                        )
                        .await
                        {
                            Ok((order, source)) => (order, source, lifecycle),
                            Err(error) => return Err(orders.refused(&mut lifecycle, error).await),
                        }
                    }
                }
            }
        };

        info!(
            run_id = %run_state.run_id,
            side = %order.side,
            status = %order.status.as_str(),
            executed_qty = ?order.executed_qty,
            avg_price = ?order.average_price(),
            "order submitted"
        );

        // Journal the order event, but defer any journaling failure until the
        // position mutation below is persisted: an executed order must be
        // reflected in local state even when the journal write fails,
        // otherwise a restart sees a flat position and doubles the exposure.
        // Both are written until the store takes them, and the answer's row
        // in the order journal after them; the order is never sent again.
        let fills = FillJournal::new(self.journal_store).with_interrupts(&self.interrupts);
        let appended = self.journal_store.append_order_event(&run_id, &order);
        summary.submitted_orders += 1;

        match target {
            TargetPosition::LongAllIn => {
                let executed_qty = order.executed_qty.ok_or_else(|| {
                    EngineError::InvalidState(format!(
                        "exchange did not report an executed quantity for entry order {}; \
                         reconcile the position manually with `monitor status`",
                        id_text(&order.order_id)
                    ))
                })?;
                if executed_qty <= Decimal::ZERO {
                    warn!("entry order had zero executed quantity");
                    fills.append_order_event(&run_id, &order, appended).await?;
                    orders.report(&mut lifecycle, &order, source).await?;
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
                    fills.append_order_event(&run_id, &order, appended).await?;
                    orders.report(&mut lifecycle, &order, source).await?;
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
                    entry_time_ms: order.transact_time_ms.or(Some(reference_bar.close_time_ms)),
                    entry_order_id: order.order_id.clone(),
                };

                run_state.updated_at_ms = now_utc_ms();
                run_state.status = RunStatus::Running;
                run_state.last_error = None;
                fills.save_state(run_state, &order).await?;
                fills.append_order_event(&run_id, &order, appended).await?;
                // A row the order journal does not take never hides why the
                // run stops before it trades on the position.
                let reported = orders
                    .report(&mut lifecycle, &order, source)
                    .await
                    .map(drop);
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
            TargetPosition::Flat => {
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
                    fills.append_order_event(&run_id, &order, appended).await?;
                    orders.report(&mut lifecycle, &order, source).await?;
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
                fills.save_state(run_state, &order).await?;
                fills.append_order_event(&run_id, &order, appended).await?;
                // The closed trade is written before the order journal's
                // row, which never stands in its way, not even while the
                // store keeps it waiting; the row's failure is reported
                // after it.
                let closed = async {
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
                        entry_time_ms: position_before
                            .entry_time_ms
                            .unwrap_or(reference_bar.open_time_ms),
                        exit_time_ms: order
                            .transact_time_ms
                            .unwrap_or(reference_bar.close_time_ms),
                        entry_price,
                        exit_price,
                        qty: closed_qty,
                        gross_quote_pnl: (exit_price - entry_price) * closed_qty,
                        entry_order_id: position_before.entry_order_id.clone(),
                        exit_order_id: order.order_id.clone(),
                    };
                    fills
                        .append_closed_trade(&run_id, &order, &closed_trade)
                        .await?;
                    summary.closed_trades += 1;
                    Ok::<(), EngineError>(())
                }
                .await;
                let reported = orders
                    .report(&mut lifecycle, &order, source)
                    .await
                    .map(drop);
                together(closed, reported)
            }
        }
    }
}

/// The venue's order ID for a message, or `none` where it reported none.
fn id_text(id: &Option<VenueOrderId>) -> &str {
    id.as_ref().map_or("none", |id| id.as_str())
}

/// How many of the account's latest trades on the market are read for an
/// entry's fills: the most one request returns.
const RECENT_TRADES: usize = 1_000;

/// How often the account's trades are read for an entry's fills, and the
/// pause between two reads: a trade may be listed a moment after its order
/// reads as filled.
const TRADE_READS: u32 = 3;
const TRADE_PAUSE: Duration = Duration::from_secs(2);

/// `order` with its fills read back from the account's trades, where it
/// executed and its answer carried none, as an order found by its client
/// ID does: a fee in the base asset comes off the position only through
/// them. The trades are read up to [`TRADE_READS`] times, until they add up
/// to what the order executed; where they never do, the order is left as it
/// was, and the entry records the gross quantity and stops the run.
async fn with_fills(account: &dyn AccountConnector, order: ExchangeOrder) -> ExchangeOrder {
    let (Some(executed), Some(order_id), None) = (
        order.executed_qty,
        order.order_id.clone(),
        order.fills.as_ref(),
    ) else {
        return order;
    };
    if executed <= Decimal::ZERO {
        return order;
    }
    for read in 1..=TRADE_READS {
        if read > 1 {
            tokio::time::sleep(TRADE_PAUSE).await;
        }
        let trades = match account.recent_trades(&order.symbol, RECENT_TRADES).await {
            Ok(trades) => trades,
            Err(error) => {
                warn!(
                    order_id = order_id.as_str(),
                    read,
                    %error,
                    "the entry's trades could not be read"
                );
                continue;
            }
        };
        let fills: Vec<Fill> = trades
            .into_iter()
            .filter(|trade| trade.order_id == order_id)
            .map(|trade| Fill {
                price: trade.price,
                qty: trade.qty,
                commission: trade.commission,
                commission_asset: trade.commission_asset,
                trade_id: Some(trade.trade_id),
            })
            .collect();
        let traded = fills
            .iter()
            .try_fold(Decimal::ZERO, |sum, fill| sum.checked_add(fill.qty));
        if traded == Some(executed) {
            return ExchangeOrder {
                fills: Some(fills),
                ..order
            };
        }
        warn!(
            order_id = order_id.as_str(),
            read,
            %executed,
            traded = ?traded,
            "the entry's trades do not add up to what it executed"
        );
    }
    order
}

/// The quote amount an entry spends: `quote_order_qty`, refused where the
/// market's minimum notional is more. The refusal is the run's
/// configuration's, and names the rule and the smallest entry size the
/// market takes.
pub(super) fn entry_size(
    rules: &SymbolRules,
    quote_order_qty: Decimal,
) -> Result<Decimal, EngineError> {
    rules
        .market_quote(quote_order_qty)
        .map_err(|breach| EngineError::InvalidConfig(breach.worded("quote_order_qty")))
}

/// The quantity an exit sells of the `held` base asset: floored onto the
/// market-order step and held to its limits. `None`, with a warning, where
/// nothing is left to sell or only dust the exchange would refuse; an
/// error where it is more than one market order may sell.
fn exit_size(
    rules: &SymbolRules,
    held: Decimal,
    position_qty: Decimal,
) -> Result<Option<Decimal>, EngineError> {
    match rules.market_quantity(held) {
        Ok(qty) if qty > Decimal::ZERO => Ok(Some(qty)),
        Err(breach) if breach.is_too_large() => Err(EngineError::InvalidState(format!(
            "the exit breaks the market's rules: {}",
            breach.worded("sell quantity")
        ))),
        Err(breach) if !breach.rounded.is_zero() => {
            warn!(
                requested_qty = %breach.rounded,
                rule = %breach.rule,
                min_qty = %breach.limit,
                "ignoring flat target: quantity is below the exchange minimum (dust); the \
                 exchange would reject the sell"
            );
            Ok(None)
        }
        _ => {
            warn!(
                requested_qty = %Decimal::ZERO,
                run_position_qty = %position_qty,
                "ignoring flat target because no sellable quantity remained"
            );
            Ok(None)
        }
    }
}

fn synthetic_market_order(
    rules: &SymbolRules,
    run_state: &BotRunState,
    target: TargetPosition,
    quote_order_qty: Decimal,
    reference_bar: &Candle,
) -> Result<ExchangeOrder, EngineError> {
    let side = match target {
        TargetPosition::LongAllIn => Side::Buy,
        TargetPosition::Flat => Side::Sell,
    };

    // A simulated fill is sized as the exchange sizes one: what the quote
    // buys at the reference close, or what is held, floored onto the
    // market-order step.
    let (requested_qty, requested_quote_qty, executed_qty) = match target {
        TargetPosition::LongAllIn => {
            if reference_bar.close <= Decimal::ZERO {
                return Err(EngineError::InvalidState(
                    "cannot simulate market buy with non-positive reference price".to_string(),
                ));
            }
            let qty = rules
                .quantity_bought(quote_order_qty, reference_bar.close)
                .ok_or(EngineError::Overflow("a dry-run fill's quantity"))?;
            (None, Some(quote_order_qty), qty)
        }
        TargetPosition::Flat => {
            let qty = rules.round_market_quantity(run_state.position.qty);
            (Some(qty), None, qty)
        }
    };
    let cumulative_quote_qty = executed_qty
        .checked_mul(reference_bar.close)
        .ok_or(EngineError::Overflow("a dry-run fill's notional"))?;

    Ok(ExchangeOrder {
        symbol: run_state.market.symbol.clone(),
        side,
        order_type: "MARKET".to_string(),
        // A market order that fills nothing expires, as the exchange's do.
        status: if executed_qty.is_zero() {
            OrderStatus::Expired
        } else {
            OrderStatus::Filled
        },
        order_id: None,
        client_order_id: Some(
            client_order_id(SpotOrderLeg::Dry, run_state, reference_bar).into_string(),
        ),
        requested_qty,
        requested_quote_qty,
        executed_qty: Some(executed_qty),
        cumulative_quote_qty: Some(cumulative_quote_qty),
        avg_price: Some(reference_bar.close),
        transact_time_ms: Some(reference_bar.close_time_ms),
        // Synthetic fills model no fees: dry-run reports the gross quantity
        // as net, which is optimistic relative to a real fill.
        fills: Some(Vec::new()),
        raw: serde_json::json!({
            "execution_mode": "dry_run",
            "reference_open_time_ms": reference_bar.open_time_ms,
            "reference_close_time_ms": reference_bar.close_time_ms
        }),
    })
}

/// The client ID of the run's `leg` decided on `reference_bar`: the same
/// run deciding on the same bar asks for the same order.
fn client_order_id(
    leg: SpotOrderLeg,
    run_state: &BotRunState,
    reference_bar: &Candle,
) -> SpotClientOrderId {
    SpotClientOrderId::new(
        leg,
        &run_state.run_id,
        reference_bar.open_time_ms.unsigned_abs(),
    )
}

#[cfg(test)]
mod tests;
