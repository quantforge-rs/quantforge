//! What an event says of an order, of the trade that moved it, and of a
//! conditional order: each handed to the reader of a query's row, so that
//! it is held to the same rules whichever way it came.

use serde_json::Value;

use super::super::order_wire::{self, OrderRow, TradeRow};
use super::super::stop_wire::{self, Kind, Stated};
use super::super::wire::unreadable;
use super::Reading;
use super::frames::{AlgoKind, AlgoStated, Ordered, Rejected, Timed};
use crate::ExchangeError;
use crate::model::futures::{PrivateEventKind, RecordSource, TriggerRejected};

impl Reading<'_> {
    pub(super) fn order(&mut self, event: Value) -> Result<Vec<PrivateEventKind>, ExchangeError> {
        let Ordered { o } = self.part(event)?;
        let Some(instrument) = self.instrument(&o.s) else {
            return Ok(Vec::new());
        };
        let traded = o.t.filter(|trade| *trade != 0).zip(o.l).zip(o.last_price);
        let traded = traded.filter(|((_, quantity), _)| !quantity.0.is_zero());
        if o.execution == "TRADE" && traded.is_none() {
            return Err(unreadable(format!(
                "binance reports a trade of the order {} of {}, and states none",
                o.i, o.s
            )));
        }
        let mut events = Vec::new();
        let fee = o.n.zip(o.commission_asset.clone());
        if let (Some(((id, qty), price)), Some((commission, commission_asset)), Some(realized)) =
            (traded, fee, o.rp)
        {
            let row = TradeRow {
                symbol: o.s.clone(),
                id,
                order_id: o.i,
                side: o.side.clone(),
                position_side: o.ps.clone(),
                price,
                qty,
                commission,
                commission_asset,
                realized_pnl: realized,
                margin_asset: o.ma.unwrap_or_else(|| instrument.settle.to_string()),
                time: o.time,
            };
            let trade = order_wire::trade_of(&instrument, row, Some(&o.c))?;
            events.push(PrivateEventKind::Fill(Box::new(trade.fill)));
        }
        let row = OrderRow {
            symbol: o.s,
            order_id: o.i,
            client_order_id: o.c,
            side: o.side,
            position_side: o.ps,
            status: o.status,
            orig_qty: o.q,
            executed_qty: o.z,
            avg_price: o.ap,
            reduce_only: o.reduce_only,
            update_time: o.time,
        };
        let order = order_wire::order_of(&instrument, row, RecordSource::Stream)?;
        events.push(PrivateEventKind::Order(Box::new(order)));
        Ok(events)
    }

    pub(super) fn algo(&mut self, event: Value) -> Result<Vec<PrivateEventKind>, ExchangeError> {
        let Timed { time, o } = self.part(event)?;
        let kind: AlgoKind = self.part(o.clone())?;
        let kind = Kind {
            symbol: kind.s,
            algo_id: kind.aid,
            client_algo_id: kind.caid,
            algo_type: kind.at,
            order_type: kind.o,
            close_position: kind.cp,
            reduce_only: kind.reduce_only,
        };
        let Some(instrument) = self.instrument(&kind.symbol) else {
            return Ok(Vec::new());
        };
        if !kind.is_stop() {
            return Ok(Vec::new());
        }
        let stated: AlgoStated = self.part(o)?;
        let stated = Stated {
            side: stated.side,
            position_side: stated.ps,
            algo_status: stated.status,
            quantity: stated.q,
            trigger_price: stated.tp,
            working_type: stated.wt,
            price_protect: stated.price_protect,
            actual_order_id: stated.ai,
            update_time: time,
        };
        let stop = stop_wire::stop_of(&instrument, kind, stated)?;
        Ok(vec![PrivateEventKind::Stop(Box::new(stop))])
    }

    pub(super) fn rejected(
        &mut self,
        event: Value,
    ) -> Result<Vec<PrivateEventKind>, ExchangeError> {
        let Rejected { or } = self.part(event)?;
        let venue_id = match &or.i {
            Value::String(id) if !id.is_empty() => id.clone(),
            Value::Number(id) if id.is_u64() => id.to_string(),
            other => {
                return Err(unreadable(format!(
                    "binance says it refused the conditional order {other} of {} as it \
                     triggered, which is no order id",
                    or.s
                )));
            }
        };
        let rejected = self.instrument(&or.s).map(|instrument| TriggerRejected {
            instrument,
            venue_id,
            reason: or.r,
        });
        let rejected = rejected.map(|told| PrivateEventKind::TriggerRejected(Box::new(told)));
        Ok(rejected.into_iter().collect())
    }
}
