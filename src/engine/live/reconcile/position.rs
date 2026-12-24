//! What a run's position is to be, by the orders it sent: what its last
//! entry executed, less a fee paid in what it bought, less what has been
//! sold of it since ([`Record::judge`]).
//!
//! A position that is what they left is in step, however it came to be. One
//! order whose execution alone explains the difference, and no other's as
//! well, is what the run never recorded, and nothing else it can be.
//! Whatever else differs is for an operator, at this start and at each one
//! after it until it is settled: it is judged by what the journal still
//! holds once the comparison is recorded.

use rust_decimal::Decimal;

use super::orders::order_flag;
use super::sent::{Own, Record};
use super::{Compared, Reconciler};
use crate::EngineError;
use crate::{
    AccountTrade, Drift, DriftAction, DriftClass, DriftOrder, ExchangeOrder, PositionState, Side,
};

/// What a run's position comes to beside its orders.
pub(super) enum Judged {
    /// It is what they left.
    InStep,
    /// It lacks what this order executed.
    Lacks(Box<Own>),
    /// It holds all that its entry executed, of which a fee was paid that
    /// could not be read then: `left` is what it is without it, nothing
    /// where the rest was sold, and `entry` the order with its fills.
    Overstates {
        entry: Box<ExchangeOrder>,
        fee: Decimal,
        left: Decimal,
    },
    /// It is something else. `amount` says whether it is by how much it
    /// holds that they differ, and not by an order. `kept` are the orders
    /// among them that the journal is to have as open still, since nothing
    /// else would say at the next start that they are not settled.
    Differs {
        drifts: Vec<Drift>,
        amount: bool,
        kept: Vec<Own>,
    },
}

impl Record {
    /// What the position of `run` comes to beside its orders. `trades`, the
    /// account's latest, have the fills of an entry whose event has none.
    pub(super) fn judge(
        &self,
        run: Compared<'_>,
        trades: &[AccountTrade],
    ) -> Result<Judged, EngineError> {
        let position = &run.state.position;
        let entry = self.entry(position);
        // What the run bought and has not sold since, or never knew it had.
        let sold_last = || self.own.iter().rposition(|own| own.side == Side::Sell);
        let from = entry.or_else(sold_last);
        let unheld: Vec<usize> = (0..self.own.len())
            .filter(|&at| {
                let own = &self.own[at];
                let left = own.net(trades, run.rules).unwrap_or(own.executed);
                own.side == Side::Buy
                    && Some(at) != entry
                    && (from.is_none_or(|from| at > from) || own.report.is_some())
                    && !self.entered_by(own.venue_order_id.as_ref())
                    && left > Decimal::ZERO
                    && !run.rules.is_dust(left)
            })
            .collect();
        match unheld.as_slice() {
            [] if !position.is_open() => Ok(Judged::InStep),
            [] => self.judge_open(run, entry, trades),
            // The run's last order, which it never recorded: it sends none
            // while one is on its way, so nothing came after it.
            [at] if !position.is_open()
                && at + 1 == self.own.len()
                && self.own[*at].requested_at_ms.is_some() =>
            {
                Ok(Judged::Lacks(Box::new(self.own[*at].clone())))
            }
            unheld => {
                // From before what the run holds, or sold last: the journal
                // tells it from one the run knew of by its being open alone.
                let kept = |at: &&usize| from.is_some_and(|from| **at < from);
                Ok(Judged::Differs {
                    drifts: unheld
                        .iter()
                        .map(|at| unheld_drift(run, &self.own[*at], kept(&at)))
                        .collect(),
                    amount: false,
                    kept: unheld
                        .iter()
                        .filter(kept)
                        .map(|at| self.own[*at].clone())
                        .collect(),
                })
            }
        }
    }

    /// What the run has sold since its last entry that none of its closed
    /// trades holds: whoever sent the order ended between the position it
    /// left and that. The order journal may have the order's end by then, so
    /// nothing else says so. Told until the run enters again, which none does
    /// before it was compared.
    pub(super) fn unclosed(&self) -> impl Iterator<Item = Drift> {
        let entered = self.own.iter().rposition(|own| own.side == Side::Buy);
        let since = &self.own[entered.map_or(0, |at| at + 1)..];
        let unclosed = since.iter().filter(|own| {
            own.venue_order_id.is_some() && !self.exited_by(own.venue_order_id.as_ref())
        });
        unclosed.map(|own| {
            let named = own.named();
            Drift {
                class: DriftClass::OrderMissing,
                action: DriftAction::Note,
                detail: format!("the run's closed trades do not hold what {named} closed"),
                order: Some(named),
                remedy: None,
            }
        })
    }

    /// The entry of `position` with its fills, where no order event has them
    /// and `trades`, the account's latest, list them, as the exchange does
    /// for so long only.
    pub(super) fn newly_read(
        &self,
        position: &PositionState,
        trades: &[AccountTrade],
    ) -> Option<ExchangeOrder> {
        let entry = &self.own[self.entry(position)?];
        let event = entry.event.as_ref();
        let recorded = event.is_some_and(|event| event.fills.is_some());
        entry.with_fills(trades).filter(|_| !recorded)
    }

    /// The place of the order that entered `position`: the one it names, or
    /// the last buy where it names none. `None` where the position is flat,
    /// or its entry is not among the orders.
    fn entry(&self, position: &PositionState) -> Option<usize> {
        if !position.is_open() {
            return None;
        }
        self.own.iter().rposition(|own| {
            own.side == Side::Buy
                && (position.entry_order_id.is_none()
                    || own.venue_order_id == position.entry_order_id)
        })
    }

    /// What an open position comes to, whose entry is at `entry` and which
    /// no other buy adds to.
    fn judge_open(
        &self,
        run: Compared<'_>,
        entry: Option<usize>,
        trades: &[AccountTrade],
    ) -> Result<Judged, EngineError> {
        let qty = run.state.position.qty;
        let later = &self.own[entry.map_or(0, |at| at + 1)..];
        let sells: Vec<&Own> = later.iter().filter(|own| own.side == Side::Sell).collect();
        let Some(entry) = entry.map(|at| &self.own[at]) else {
            // Nothing says what the position began as: it stands, unless the
            // order journal has a sell that no closed trade does.
            let sold = sells.iter().find(|own| {
                own.requested_at_ms.is_some() && !self.exited_by(own.venue_order_id.as_ref())
            });
            return Ok(match sold {
                None => Judged::InStep,
                Some(own) => Judged::Differs {
                    drifts: vec![unplaced_drift(run, own)],
                    amount: false,
                    kept: Vec::new(),
                },
            });
        };
        let sold = sells
            .iter()
            .try_fold(Decimal::ZERO, |sum, own| sum.checked_add(own.executed))
            .ok_or(EngineError::Overflow("what the run has sold of its entry"))?;
        let net = entry.net(trades, run.rules);
        let gross = entry.executed;
        let is_left_of = |bought: Decimal, sold: Decimal| bought.checked_sub(sold) == Some(qty);

        if net.is_some_and(|net| is_left_of(net, sold)) {
            return Ok(Judged::InStep);
        }
        // One sell the position still holds, and all the others off it. Where
        // several of them sold as much, it is the one whose round trip is not
        // recorded. One whose is was off the position before that, and a run
        // that went on with an older one has it still. Which of two it is
        // that have none cannot be told.
        let explaining = sells.into_iter().filter(|own| {
            let others = sold.checked_sub(own.executed);
            let explains = |bought| others.is_some_and(|others| is_left_of(bought, others));
            own.requested_at_ms.is_some() && (net.is_some_and(explains) || explains(gross))
        });
        let (closed, unclosed): (Vec<&Own>, Vec<&Own>) =
            explaining.partition(|own| self.exited_by(own.venue_order_id.as_ref()));
        // Or every sell is off it, and what it holds too much is the fee of
        // its entry, which could not be read then. A sell of just as much as
        // that fee explains it as well, and what is left is the same either
        // way: one whose round trip is not recorded is booked, which records
        // that too. Of several none can be: it is the fee then, where an
        // event of the entry says that its fills were not read.
        let is_fee = unclosed.is_empty() || (unclosed.len() > 1 && entry.unread);
        if is_left_of(gross, sold) && is_fee {
            let left = net.and_then(|net| net.checked_sub(sold));
            return Ok(match (left, entry.with_fills(trades)) {
                (Some(left), Some(order)) => Judged::Overstates {
                    entry: Box::new(order),
                    fee: qty - left,
                    left: left.max(Decimal::ZERO),
                },
                // Nor can it be read now: the run may hold less than that.
                _ => Judged::Differs {
                    drifts: vec![unread_drift(run, entry)],
                    amount: true,
                    kept: Vec::new(),
                },
            });
        }
        let lacked = match unclosed.as_slice() {
            [] => closed.first(),
            [own] => Some(own),
            _ => None,
        };
        if let Some(own) = lacked {
            return Ok(Judged::Lacks(Box::new(Own::clone(own))));
        }
        let left = net.unwrap_or(gross).checked_sub(sold);
        Ok(Judged::Differs {
            drifts: vec![amount_drift(run, left)],
            amount: true,
            kept: Vec::new(),
        })
    }
}

impl Judged {
    /// The orders of which it leaves nothing for the comparison to record:
    /// the one the position takes, which is booked, and those the journal is
    /// to have as open still.
    pub(super) fn settles(&self) -> Vec<Own> {
        match self {
            Self::Lacks(own) => vec![Own::clone(own)],
            Self::Differs { kept, .. } => kept.clone(),
            Self::InStep | Self::Overstates { .. } => Vec::new(),
        }
    }

    /// What is told of a position that is mended; `None` for one that is not.
    pub(super) fn drift(&self, run: Compared<'_>) -> Option<Drift> {
        let base = &run.rules.base_asset;
        let (class, order, detail) = match self {
            Self::InStep | Self::Differs { .. } => return None,
            Self::Lacks(own) => {
                let class = match own.report {
                    Some(_) => DriftClass::OrderMissing,
                    None => DriftClass::PositionMismatch,
                };
                let lacks = match own.side {
                    Side::Buy => "which the run's position lacked",
                    Side::Sell => "which the run's position still held",
                };
                let order = own.named();
                let detail = format!("{order} executed {} {base}, {lacks}", own.executed);
                (class, order, detail)
            }
            Self::Overstates { entry, fee, .. } => {
                let order = DriftOrder::reported(entry);
                let detail = format!(
                    "the run's position held all that {order} executed, though a fee of {fee} \
                     {base} came off it"
                );
                (DriftClass::PositionMismatch, order, detail)
            }
        };
        Some(Drift {
            class,
            action: DriftAction::Adopt,
            order: Some(order),
            detail,
            remedy: None,
        })
    }
}

/// `own` bought what no position of the run holds, and it cannot be told
/// why. `kept` says that the journal is to have it as open still.
fn unheld_drift(run: Compared<'_>, own: &Own, kept: bool) -> Drift {
    let (symbol, run_id) = (&run.scope.symbol, &run.state.run_id);
    let base = &run.rules.base_asset;
    let named = own.named();
    let sell_all = format!(
        "`monitor close-position --symbol {symbol} --yes` sells all the {base} the account has free"
    );
    let open = run.state.position.is_open();
    let remedy = match (own.report.as_ref().filter(|_| kept), open) {
        // What the run holds, or that it holds nothing, is right without it.
        (Some(order), _) => {
            let bought = match open {
                true => "what it bought stays in the account, beside what the run holds",
                false => &sell_all,
            };
            format!(
                "have the journal take that it has ended, as one to leave alone, with `monitor \
                 order-history --symbol {symbol} {}`, after which the run can start again; \
                 {bought}",
                order_flag(order)
            )
        }
        // Once the run has sold what it does hold, its orders add up again.
        (None, true) => format!(
            "`trade close --symbol {symbol} --run-id {run_id} --yes` sells what the position \
             holds, after which the run can start again, and {sell_all}"
        ),
        (None, false) => {
            format!("{sell_all}, and a new run, under another --run-id, starts with nothing held")
        }
    };
    Drift {
        class: DriftClass::PositionMismatch,
        action: DriftAction::Halt,
        detail: format!(
            "{named} executed {} {base}, which the run's position does not hold",
            own.executed
        ),
        order: Some(named),
        remedy: Some(remedy),
    }
}

/// `own` has sold, and whether the position still holds that cannot be told.
fn unplaced_drift(run: Compared<'_>, own: &Own) -> Drift {
    let named = own.named();
    Drift {
        class: DriftClass::PositionMismatch,
        action: DriftAction::Halt,
        detail: format!(
            "{named} executed {} {}, and the run's journal does not hold its entry, by which to \
             tell whether its position still has that",
            own.executed, run.rules.base_asset
        ),
        order: Some(named),
        remedy: Some(sell_or_start_anew(run)),
    }
}

/// The position is all that `own`, its entry, executed, and nothing says what
/// fee came off that.
fn unread_drift(run: Compared<'_>, own: &Own) -> Drift {
    let (symbol, run_id) = (&run.scope.symbol, &run.state.run_id);
    let named = own.named();
    Drift {
        class: DriftClass::PositionMismatch,
        action: DriftAction::Halt,
        detail: format!(
            "the run's position holds all that {named} executed, and what fee came off it cannot \
             be read"
        ),
        order: Some(named),
        remedy: Some(format!(
            "start the run again once `monitor trades --symbol {symbol} --limit {}` lists that \
             order, by which it reads the fee; or sell what the account has of it with `trade \
             close --symbol {symbol} --run-id {run_id} --yes`; the run can start again where that \
             leaves it with nothing, and otherwise start a new run, under another --run-id",
            Reconciler::TRADES
        )),
    }
}

/// The position is not what its orders left, which is `left`.
fn amount_drift(run: Compared<'_>, left: Option<Decimal>) -> Drift {
    let base = &run.rules.base_asset;
    let left = left.map_or("another amount".to_string(), |left| {
        format!("{left} {base}")
    });
    Drift {
        class: DriftClass::PositionMismatch,
        action: DriftAction::Halt,
        order: None,
        detail: format!(
            "the run's position is {} {base}, but its orders left {left}",
            run.state.position.qty
        ),
        remedy: Some(sell_or_start_anew(run)),
    }
}

/// `own` was sent under the run while it went on, and not by it.
pub(super) fn sent_elsewhere(own: &Own) -> Drift {
    let named = own.named();
    Drift {
        class: DriftClass::OrderUnknown,
        action: DriftAction::Halt,
        detail: format!(
            "this process did not send {named}: a `trade close`, or another process that drives \
             the run, sent it while the run went on"
        ),
        order: Some(named),
        remedy: Some("start the run again once nothing else acts on it".to_string()),
    }
}

/// What an operator can do about a position that is not what its orders left.
/// A close sells what the account has free of it, and what it lacks stays in
/// the run's record, over which the run halts again.
fn sell_or_start_anew(run: Compared<'_>) -> String {
    let (symbol, run_id) = (&run.scope.symbol, &run.state.run_id);
    format!(
        "see what moved it with `monitor trades --symbol {symbol}`; then sell what the account \
         still has of it with `trade close --symbol {symbol} --run-id {run_id} --yes`; the run \
         can start again where that leaves it with nothing, and otherwise start a new run, under \
         another --run-id, since this one halts again over the rest"
    )
}
