//! Unit tests of what a run's position comes to beside its orders
//! ([`Record::judge`]), and of the round trips it lacks, kept beside the
//! reconciler for its line budget. What a comparison does for a run is in
//! `tests/live_stream/drift.rs`.

use super::*;
use crate::{
    ClosedTrade, ExchangeId, ExecutionMode, Fill, Interval, OrderLifecycle, OrderReport,
    OrderStatus, OrderSubject, OrderTransition, PositionState, RunStatus, Side, Symbol,
    TransitionSource, VenueOrderId, VenueTradeId,
};
use rust_decimal::Decimal;

const RUN: &str = "run-1";

/// A run's journal, and what the exchange has of the orders in it, built up
/// order by order: each order's client ID is `c` and the exchange's ID for
/// it.
#[derive(Default)]
struct Journal {
    rows: Vec<OrderTransition>,
    pending: Vec<Pending>,
    events: Vec<ExchangeOrder>,
    closed: Vec<ClosedTrade>,
    trades: Vec<AccountTrade>,
}

impl Journal {
    /// An order that executed `qty`, recorded in full but for a round trip:
    /// its request, its order event with a fee of `fee` BTC, and its end.
    fn sent(self, id: &str, side: Side, qty: &str, fee: &str) -> Self {
        self.event(id, side, qty, Some(fee)).streamed(id, side, qty)
    }

    /// The same of an order whose fills could not be read.
    fn unread(self, id: &str, side: Side, qty: &str) -> Self {
        self.event(id, side, qty, None).streamed(id, side, qty)
    }

    /// An order whose request and end the order journal has, and nothing
    /// else does: what the stream reported of one its sender never
    /// recorded.
    fn streamed(mut self, id: &str, side: Side, qty: &str) -> Self {
        let order = filled(id, side, qty, None);
        let mut lifecycle = self.asked(&order);
        let report = OrderReport::of(&order);
        let row = lifecycle.apply(&report, TransitionSource::Answer, 0);
        self.rows.push(row.expect("a report").expect("a move"));
        self
    }

    /// An order whose request alone the journal has, and which executed.
    fn unanswered(mut self, id: &str, side: Side, qty: &str) -> Self {
        let order = filled(id, side, qty, None);
        self.asked(&order);
        let row = self.rows.last().expect("a request").clone();
        self.pending.push(Pending {
            row,
            own: true,
            found: Some(order),
            due: true,
        });
        self
    }

    fn asked(&mut self, order: &ExchangeOrder) -> OrderLifecycle {
        let subject = OrderSubject {
            exchange: ExchangeId::BinanceSpot,
            environment: None,
            account: None,
            run_id: Some(RUN.to_string()),
            symbol: symbol(),
            side: order.side,
            order_type: "MARKET".to_string(),
            client_order_id: order.client_order_id.clone().expect("a client ID"),
        };
        let (lifecycle, row) = OrderLifecycle::requested(subject, 0);
        self.rows.push(row);
        lifecycle
    }

    /// The order event alone of an order, with a fee of `fee` BTC where its
    /// fills were read, as of one from before there was an order journal.
    fn event(mut self, id: &str, side: Side, qty: &str, fee: Option<&str>) -> Self {
        self.events.push(filled(id, side, qty, fee));
        self
    }

    fn round_trip(mut self, entry: &str, exit: &str) -> Self {
        self.closed.push(ClosedTrade {
            symbol: symbol(),
            entry_time_ms: 0,
            exit_time_ms: 0,
            entry_price: Decimal::from(10_000),
            exit_price: Decimal::from(10_000),
            qty: Decimal::ONE,
            gross_quote_pnl: Decimal::ZERO,
            entry_order_id: Some(order_id(entry)),
            exit_order_id: Some(order_id(exit)),
        });
        self
    }

    /// The account's trades list what order `id` bought, with its fee.
    fn traded(mut self, id: &str, qty: &str, fee: &str) -> Self {
        self.trades.push(AccountTrade {
            symbol: symbol(),
            trade_id: VenueTradeId::new("1").expect("a trade ID"),
            order_id: order_id(id),
            side: Side::Buy,
            price: Decimal::from(10_000),
            qty: decimal(qty),
            quote_qty: decimal(qty) * Decimal::from(10_000),
            commission: decimal(fee),
            commission_asset: Some("BTC".to_string()),
            time_ms: 0,
        });
        self
    }

    /// What a run comes to that holds `qty` BTC, bought by order `entry`.
    fn holding(self, qty: &str, entry: &str) -> String {
        self.judged(PositionState {
            qty: decimal(qty),
            entry_price: Some(Decimal::from(10_000)),
            entry_time_ms: Some(0),
            entry_order_id: Some(order_id(entry)),
        })
    }

    fn flat(self) -> String {
        self.judged(PositionState::flat())
    }

    fn record(&self) -> Record {
        let newest_first = self.events.iter().rev().cloned().collect();
        let closed = self.closed.clone();
        Record::of(RUN, &self.rows, &self.pending, newest_first, closed)
    }

    fn judged(self, position: PositionState) -> String {
        let market = MarketId::new(ExchangeId::BinanceSpot, symbol(), Interval::M1);
        let scope = scope_of(&market, &RunIdentity::recorded(None, None));
        let state = BotRunState {
            run_id: RUN.to_string(),
            market,
            strategy_name: "strategy.py:MyStrategy".to_string(),
            strategy_config: serde_json::json!({"kind": "python"}),
            execution_mode: ExecutionMode::Live,
            status: RunStatus::Running,
            last_processed_open_time_ms: None,
            started_at_ms: 0,
            updated_at_ms: 0,
            stopped_at_ms: None,
            last_error: None,
            position,
        };
        let run = Compared {
            state: &state,
            scope: &scope,
            rules: &rules(),
        };
        match self.record().judge(run, &self.trades).expect("a judgement") {
            Judged::InStep => "in step".to_string(),
            Judged::Overstates { fee, left, .. } => format!("{left} without a fee of {fee}"),
            Judged::Lacks(own) => format!("lacks {} {}", own.named(), own.executed),
            Judged::Differs {
                drifts,
                amount,
                kept,
            } => {
                assert!(drifts.iter().all(Drift::halts), "{drifts:?}");
                let details: Vec<_> = drifts.into_iter().map(|drift| drift.detail).collect();
                let by = if amount { "amount" } else { "order" };
                let open = kept
                    .iter()
                    .map(|own| format!("; {} stays open", own.named()));
                format!(
                    "differs by {by}: {}{}",
                    details.join("; "),
                    open.collect::<String>()
                )
            }
        }
    }
}

fn filled(id: &str, side: Side, qty: &str, fee: Option<&str>) -> ExchangeOrder {
    let fill = |fee| Fill {
        price: Decimal::from(10_000),
        qty: decimal(qty),
        commission: decimal(fee),
        commission_asset: Some("BTC".to_string()),
        trade_id: None,
    };
    ExchangeOrder {
        symbol: symbol(),
        side,
        order_type: "MARKET".to_string(),
        status: OrderStatus::Filled,
        order_id: Some(order_id(id)),
        client_order_id: Some(format!("c{id}")),
        requested_qty: Some(decimal(qty)),
        requested_quote_qty: None,
        executed_qty: Some(decimal(qty)),
        cumulative_quote_qty: Some(decimal(qty) * Decimal::from(10_000)),
        avg_price: None,
        transact_time_ms: Some(0),
        fills: fee.map(|fee| vec![fill(fee)]),
        raw: serde_json::Value::Null,
    }
}

fn rules() -> SymbolRules {
    let step = Some(decimal("0.001"));
    SymbolRules {
        symbol: symbol(),
        base_asset: "BTC".to_string(),
        quote_asset: "USDT".to_string(),
        min_qty: step,
        max_qty: None,
        step_size: step,
        market_min_qty: step,
        market_max_qty: None,
        market_step_size: step,
        min_notional: None,
        tick_size: None,
        min_price: None,
        max_price: None,
    }
}

pub(super) fn symbol() -> Symbol {
    Symbol::new("BTCUSDT").expect("a symbol")
}

pub(super) fn order_id(id: &str) -> VenueOrderId {
    VenueOrderId::new(id).expect("an order ID")
}

pub(super) fn decimal(text: &str) -> Decimal {
    text.parse().expect("a decimal")
}

#[test]
fn a_position_that_is_what_its_orders_left_is_in_step() {
    let entered = || Journal::default().sent("1", Side::Buy, "0.01", "0.00001");
    for (case, judged) in [
        ("nothing was sent", Journal::default().flat()),
        ("bought, less its fee", entered().holding("0.00999", "1")),
        (
            "bought, with no event of it, less the fee its trades say",
            Journal::default()
                .streamed("1", Side::Buy, "0.01")
                .traded("1", "0.01", "0.00001")
                .holding("0.00999", "1"),
        ),
        (
            "sold in part since",
            entered()
                .sent("2", Side::Sell, "0.004", "0")
                .holding("0.00599", "1"),
        ),
        (
            "sold, and what was left written off as dust",
            entered().sent("2", Side::Sell, "0.009", "0").flat(),
        ),
        (
            "bought, sold and bought again",
            entered()
                .sent("2", Side::Sell, "0.009", "0")
                .round_trip("1", "2")
                .sent("3", Side::Buy, "0.02", "0")
                .holding("0.02", "3"),
        ),
        (
            "bought too little to hold",
            Journal::default()
                .sent("1", Side::Buy, "0.0009", "0")
                .flat(),
        ),
        (
            "bought before there was an order journal",
            Journal::default()
                .event("1", Side::Buy, "0.01", Some("0"))
                .holding("0.01", "1"),
        ),
        (
            "an entry nothing has a record of stands, whatever was sold before",
            Journal::default()
                .sent("1", Side::Buy, "0.03", "0")
                .sent("2", Side::Sell, "0.03", "0")
                .round_trip("1", "2")
                .event("3", Side::Sell, "0.02", Some("0"))
                .holding("0.01", "9"),
        ),
        (
            "an order from before what it holds, which the journal has the end of",
            Journal::default()
                .streamed("1", Side::Buy, "0.02")
                .sent("2", Side::Buy, "0.01", "0")
                .holding("0.01", "2"),
        ),
    ] {
        assert_eq!(judged, "in step", "{case}");
    }
}

#[test]
fn an_order_that_alone_explains_a_difference_is_lacked_whatever_was_recorded_of_it() {
    let entered = || Journal::default().sent("1", Side::Buy, "0.01", "0.00001");
    for (judged, lacked) in [
        // The run was killed after the entry's request, or after the stream
        // had reported its end.
        (
            Journal::default().unanswered("1", Side::Buy, "0.01").flat(),
            "BUY order c1 (venue order 1) 0.01",
        ),
        (
            Journal::default().streamed("1", Side::Buy, "0.01").flat(),
            "BUY order c1 (venue order 1) 0.01",
        ),
        (
            entered()
                .sent("2", Side::Sell, "0.009", "0")
                .round_trip("1", "2")
                .unanswered("3", Side::Buy, "0.02")
                .flat(),
            "BUY order c3 (venue order 3) 0.02",
        ),
        // Of its exit, or of a part of it.
        (
            entered()
                .unanswered("2", Side::Sell, "0.009")
                .holding("0.00999", "1"),
            "SELL order c2 (venue order 2) 0.009",
        ),
        (
            entered()
                .sent("2", Side::Sell, "0.004", "0")
                .round_trip("1", "2")
                .streamed("3", Side::Sell, "0.005")
                .holding("0.00599", "1"),
            "SELL order c3 (venue order 3) 0.005",
        ),
        // Two sold as much: it is the one whose round trip is not recorded.
        (
            entered()
                .sent("2", Side::Sell, "0.004", "0")
                .round_trip("1", "2")
                .streamed("3", Side::Sell, "0.004")
                .holding("0.00599", "1"),
            "SELL order c3 (venue order 3) 0.004",
        ),
        // A close recorded in full, over which the run saved an older
        // position.
        (
            entered()
                .sent("2", Side::Sell, "0.009", "0")
                .round_trip("1", "2")
                .holding("0.00999", "1"),
            "SELL order c2 (venue order 2) 0.009",
        ),
        // The fee of the entry was never read either.
        (
            Journal::default()
                .unread("1", Side::Buy, "0.01")
                .traded("1", "0.01", "0.00001")
                .unanswered("2", Side::Sell, "0.004")
                .holding("0.01", "1"),
            "SELL order c2 (venue order 2) 0.004",
        ),
    ] {
        assert_eq!(judged, format!("lacks {lacked}"));
    }
}

// The run recorded all its entry executed, as its fills could not be read;
// they are listed by now. Where the rest was sold, or more than it, the
// position is nothing but the fee.
#[test]
fn a_position_that_holds_its_entrys_fee_too_is_overstated_by_it() {
    let listed = |entered: Journal| entered.traded("1", "0.01", "0.00001");
    let unread = || listed(Journal::default().unread("1", Side::Buy, "0.01"));
    let sold = |qty| unread().sent("2", Side::Sell, qty, "0");
    let unrecorded = listed(Journal::default().streamed("1", Side::Buy, "0.01"));
    for (judged, left) in [
        (unread().holding("0.01", "1"), "0.00999"),
        (unrecorded.holding("0.01", "1"), "0.00999"),
        (sold("0.004").holding("0.006", "1"), "0.00599"),
        (sold("0.00999").holding("0.00001", "1"), "0.00000"),
    ] {
        assert_eq!(judged, format!("{left} without a fee of 0.00001"));
    }
    let more = sold("0.009995").holding("0.000005", "1");
    assert_eq!(more, "0 without a fee of 0.000010");
}

// The position is too large by the entry's fee, or by a sell of as much that
// no closed trade holds, and is the same without either: so one such sell is
// booked, however the entry is recorded. Of two, it is the fee where an event
// of the entry says that its fills were not read.
#[test]
fn a_sell_of_as_much_as_the_entrys_fee_is_lacked_unless_there_are_two() {
    let listed = || Journal::default().traded("1", "0.01", "0.00001");
    let read = || listed().sent("1", Side::Buy, "0.01", "0.00001");
    let streamed = || listed().streamed("1", Side::Buy, "0.01");
    let unread = || listed().unread("1", Side::Buy, "0.01");
    let read_since = || unread().event("1", Side::Buy, "0.01", Some("0.00001"));
    let unjournaled = || listed().event("1", Side::Buy, "0.01", None);
    let sold = |entered: Journal| entered.unanswered("2", Side::Sell, "0.00001");
    for entered in [read(), streamed(), unread(), read_since(), unjournaled()] {
        let judged = sold(entered).holding("0.00999", "1");
        assert_eq!(judged, "lacks SELL order c2 (venue order 2) 0.00001");
    }
    let twice = |entered| sold(entered).streamed("3", Side::Sell, "0.00001");
    for entered in [unread(), read_since(), unjournaled()] {
        let judged = twice(entered).holding("0.00998", "1");
        assert_eq!(judged, "0.00997 without a fee of 0.00001");
    }
    for entered in [read(), streamed()] {
        let judged = twice(entered).holding("0.00998", "1");
        let differs = "the run's position is 0.00998 BTC, but its orders left 0.00997 BTC";
        assert_eq!(judged, format!("differs by amount: {differs}"));
    }
}

#[test]
fn a_difference_that_can_mean_more_than_one_thing_is_an_operators() {
    let entered = || Journal::default().sent("1", Side::Buy, "0.01", "0.00001");
    for (judged, differs) in [
        (
            Journal::default()
                .streamed("1", Side::Buy, "0.01")
                .streamed("2", Side::Buy, "0.02")
                .flat(),
            "order: BUY order c1 (venue order 1) executed 0.01 BTC, which the run's position does \
             not hold; BUY order c2 (venue order 2) executed 0.02 BTC, which the run's position \
             does not hold",
        ),
        (
            entered()
                .unanswered("2", Side::Buy, "0.02")
                .holding("0.00999", "1"),
            "order: BUY order c2 (venue order 2) executed 0.02 BTC, which the run's position does \
             not hold",
        ),
        // Sold since, or not: it is not the last thing the run did. Once the
        // journal had its end nothing would say so, at the run's next start.
        (
            Journal::default()
                .unanswered("1", Side::Buy, "0.01")
                .streamed("2", Side::Sell, "0.01")
                .flat(),
            "order: BUY order c1 (venue order 1) executed 0.01 BTC, which the run's position does \
             not hold; BUY order c1 (venue order 1) stays open",
        ),
        (
            Journal::default()
                .unanswered("1", Side::Buy, "0.01")
                .sent("2", Side::Buy, "0.02", "0")
                .unanswered("3", Side::Buy, "0.03")
                .holding("0.02", "2"),
            "order: BUY order c1 (venue order 1) executed 0.01 BTC, which the run's position does \
             not hold; BUY order c3 (venue order 3) executed 0.03 BTC, which the run's position \
             does not hold; BUY order c1 (venue order 1) stays open",
        ),
        // The order journal has no row to adopt it by.
        (
            Journal::default()
                .event("1", Side::Buy, "0.01", Some("0"))
                .flat(),
            "order: BUY order c1 (venue order 1) executed 0.01 BTC, which the run's position does \
             not hold",
        ),
        (
            Journal::default()
                .event("1", Side::Buy, "0.01", Some("0"))
                .event("2", Side::Sell, "0.004", Some("0"))
                .holding("0.01", "1"),
            "amount: the run's position is 0.01 BTC, but its orders left 0.006 BTC",
        ),
        // A fee, or not: no fill of the entry says so.
        (
            Journal::default()
                .unread("1", Side::Buy, "0.01")
                .holding("0.00999", "1"),
            "amount: the run's position is 0.00999 BTC, but its orders left 0.01 BTC",
        ),
        (
            entered().holding("0.005", "1"),
            "amount: the run's position is 0.005 BTC, but its orders left 0.00999 BTC",
        ),
        // All that its entry executed, or what is left of that, whose fee
        // cannot be read.
        (
            Journal::default()
                .unread("1", Side::Buy, "0.01")
                .holding("0.01", "1"),
            "amount: the run's position holds all that BUY order c1 (venue order 1) executed, and \
             what fee came off it cannot be read",
        ),
        (
            Journal::default()
                .streamed("1", Side::Buy, "0.01")
                .sent("2", Side::Sell, "0.004", "0")
                .holding("0.006", "1"),
            "amount: the run's position holds all that BUY order c1 (venue order 1) executed, and \
             what fee came off it cannot be read",
        ),
        // Neither of two sells explains it alone.
        (
            entered()
                .streamed("2", Side::Sell, "0.004")
                .streamed("3", Side::Sell, "0.005")
                .holding("0.00999", "1"),
            "amount: the run's position is 0.00999 BTC, but its orders left 0.00099 BTC",
        ),
        // Each of two does, and neither's round trip is recorded.
        (
            entered()
                .sent("2", Side::Sell, "0.004", "0")
                .streamed("3", Side::Sell, "0.004")
                .holding("0.00599", "1"),
            "amount: the run's position is 0.00599 BTC, but its orders left 0.00199 BTC",
        ),
        // Whether the journal had its end by then or not.
        (
            Journal::default()
                .unanswered("2", Side::Sell, "0.004")
                .holding("0.01", "9"),
            "order: SELL order c2 (venue order 2) executed 0.004 BTC, and the run's journal does \
             not hold its entry, by which to tell whether its position still has that",
        ),
        (
            Journal::default()
                .streamed("2", Side::Sell, "0.004")
                .holding("0.01", "9"),
            "order: SELL order c2 (venue order 2) executed 0.004 BTC, and the run's journal does \
             not hold its entry, by which to tell whether its position still has that",
        ),
    ] {
        assert_eq!(judged, format!("differs by {differs}"));
    }
}

// Each sell since the run's last entry is to have a closed trade: one that
// has none is told of, wherever else it is recorded. Those before that entry
// were told of before it, and are not again.
#[test]
fn a_sell_since_the_last_entry_that_no_closed_trade_holds_is_told_of() {
    let entered = || Journal::default().sent("1", Side::Buy, "0.03", "0");
    let older = Journal::default().event("2", Side::Sell, "1", Some("0"));
    let sold = || {
        entered()
            .sent("2", Side::Sell, "0.01", "0")
            .sent("3", Side::Sell, "0.02", "0")
    };
    for (journal, missing) in [
        (entered(), vec![]),
        (sold(), vec!["2", "3"]),
        (sold().round_trip("1", "3"), vec!["2"]),
        (sold().round_trip("1", "2"), vec!["3"]),
        (sold().round_trip("1", "2").round_trip("1", "3"), vec![]),
        (sold().sent("4", Side::Buy, "0.01", "0"), vec![]),
        // Which the journal has as open, and which it had no rows of yet.
        (entered().unanswered("2", Side::Sell, "0.01"), vec!["2"]),
        (older, vec!["2"]),
    ] {
        let told: Vec<String> = journal.record().unclosed().map(|it| it.detail).collect();
        let missing = missing.into_iter().map(|id| {
            let sell = format!("SELL order c{id} (venue order {id})");
            format!("the run's closed trades do not hold what {sell} closed")
        });
        assert_eq!(told, missing.collect::<Vec<_>>());
    }
}

// An order asked for before any row that is read is older than all of them,
// and an order event with no row is older still.
#[test]
fn a_runs_orders_are_in_the_order_it_asked_for_them() {
    let mut journal = Journal::default()
        .unanswered("2", Side::Buy, "0.01")
        .sent("3", Side::Buy, "0.02", "0")
        .streamed("4", Side::Sell, "0.02")
        .event("1", Side::Buy, "0.03", Some("0"));
    // The first row, of order 2's request, is older than what is read.
    journal.rows.remove(0);
    journal.events.rotate_right(1);
    let own = journal.record().own.into_iter();
    let ids: Vec<_> = own.map(|own| own.venue_order_id).collect();
    assert_eq!(ids, ["1", "2", "3", "4"].map(|id| Some(order_id(id))));
}
