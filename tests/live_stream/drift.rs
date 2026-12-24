//! A live run compared with its exchange (QUA-364): what its journal and
//! the exchange differ in as it starts, and once its stream is back, what of
//! it is mended and what halts the run. Each scenario says what the
//! comparison came to word for word, on a store of each backend, so that the
//! same exchange comes to the same decisions on both.
//!
//! A run that was killed is one that ended after its first bar, with what a
//! test writes of an order since: its request, dated as long ago as the test
//! says, and as much of what came after it as the process had time for.

mod gate;

use super::*;
use quantforge::{
    ClosedTrade, Drift, FillJournal, OrderTransition, Reconciler, VenueOrderId, ms_to_rfc3339,
};

/// How a run ended, and what its strategy was asked: nothing, where it
/// halted as it started.
struct Ran {
    ended: Result<LiveTradeSummary, EngineError>,
    asked: Vec<&'static str>,
}

impl Ran {
    /// The bars its strategy was handed and the orders it sent.
    fn went_on(self) -> (usize, usize) {
        let summary = self.ended.expect("the run");
        (summary.processed_bars, summary.submitted_orders)
    }

    /// Why it halted as it started, with its strategy asked nothing.
    fn halted(self) -> String {
        self.halted_after(&[])
    }

    /// Why it halted, once its strategy had been asked `asked`.
    fn halted_after(self, asked: &[&str]) -> String {
        assert_eq!(self.asked, asked, "what the strategy was asked");
        match self.ended {
            Err(error @ EngineError::Drifted(_)) => error.to_string(),
            other => panic!("the run did not halt over a drift: {other:?}"),
        }
    }
}

async fn start<S: CandleStore + RunJournalStore>(
    store: &S,
    exchange: &Exchange,
    cfg: &LiveTradeConfig,
    strategy: OnBars,
) -> Ran {
    start_on(store, store, exchange, cfg, strategy).await
}

async fn start_on(
    store: &impl CandleStore,
    journal: &impl RunJournalStore,
    exchange: &Exchange,
    cfg: &LiveTradeConfig,
    mut strategy: OnBars,
) -> Ran {
    let signed = SignedConnectors {
        trading: exchange,
        account: exchange,
    };
    let engine = LiveTradeEngine::new(exchange, store, journal, Some(signed));
    let ended = bounded(engine.run_with_strategy(cfg, &mut strategy)).await;
    Ran {
        ended,
        asked: strategy.asked,
    }
}

/// The page an operator reads of what a comparison comes to.
const PAGE: &str = "docs/reconciliation.md";

/// Whether the page's table of differences has a row of `drift`: its class,
/// its action and its words, with something in the place of each `<…>`.
fn is_on_the_page(drift: &Drift) -> bool {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(PAGE);
    let page = std::fs::read_to_string(path).expect("the page");
    let (_, table) = page.split_once("<!-- begin: drifts -->").expect("a table");
    let (table, _) = table.split_once("<!-- end: drifts -->").expect("its end");
    // After its header and its rule.
    table.trim().lines().skip(2).any(|row| {
        let cells: Vec<&str> = row.trim_matches('|').split('|').map(str::trim).collect();
        let [class, action, words] = cells[..] else {
            panic!("a row of three cells: {row}");
        };
        class == format!("`{}`", drift.class)
            && action == format!("`{}`", drift.action)
            && reads(words.trim_matches('`'), &drift.detail)
    })
}

/// Whether `said` is `words` with something in the place of each `<…>`.
fn reads(words: &str, said: &str) -> bool {
    let mut parts = words.split('<').map(|part| match part.split_once('>') {
        Some((_, after)) => after,
        None => part,
    });
    let Some(mut left) = parts.next().and_then(|first| said.strip_prefix(first)) else {
        return false;
    };
    let mut ended = false;
    for part in parts {
        ended = part.is_empty();
        let Some((filled, after)) = (match ended {
            true => Some((left, "")),
            false => left.split_once(part),
        }) else {
            return false;
        };
        if filled.is_empty() {
            return false;
        }
        left = after;
    }
    ended || left.is_empty()
}

#[test]
fn a_difference_reads_as_its_row_of_the_page_does() {
    for (words, said, expected) in [
        ("<order> executed <qty>", "BUY order a executed 1 BTC", true),
        ("<order> executed <qty>", " executed 1 BTC", false),
        ("<order> executed <qty>", "BUY order a executed ", false),
        (
            "<order> sold <qty>, unknown",
            "SELL order a sold 1 BTC, unknown",
            true,
        ),
        (
            "<order> sold <qty>, unknown",
            "SELL order a sold 1 BTC, known",
            false,
        ),
        (
            "<order> sold <qty>, unknown",
            "SELL order a sold 1 BTC, unknown to all",
            false,
        ),
        ("it was", "it was", true),
        ("it was", "it was not", false),
    ] {
        assert_eq!(reads(words, said), expected, "{words:?}: {said:?}");
    }
}

/// Each comparison the run's account log holds, the oldest first: what it
/// was made for, what the run held once it was, and each place where the two
/// differed, which is a row of the page's table.
fn compared(store: &impl RunJournalStore) -> Vec<String> {
    let rows = log(store, AccountEventKind::Reconciliation).into_iter();
    rows.map(|row| match row.event {
        AccountEvent::Reconciliation(made) => {
            let held = made.position_qty.normalize();
            for drift in &made.drifts {
                let (class, action) = (drift.class.as_str(), drift.action.as_str());
                assert!(
                    is_on_the_page(drift),
                    "{PAGE} lacks a row: {class} {action}"
                );
            }
            let mut lines = vec![format!("{}, holding {held}", made.trigger)];
            lines.extend(
                made.drifts
                    .iter()
                    .map(|drift| format!("{} {}: {}", drift.class, drift.action, drift.detail)),
            );
            lines.join("\n")
        }
        event => panic!("a row of another kind: {}", event.kind()),
    })
    .collect()
}

/// The last comparison the log holds.
fn last_compared(store: &impl RunJournalStore) -> String {
    compared(store).pop().expect("a comparison")
}

/// Records the run of `cfg` as one that decided on the second bar last, and
/// was killed holding nothing.
fn killed_flat(store: &impl RunJournalStore, cfg: &LiveTradeConfig, anchor: TimestampMs) {
    let state = BotRunState {
        status: RunStatus::Running,
        stopped_at_ms: None,
        last_error: None,
        ..stopped(cfg, &bar(anchor, 2))
    };
    store.create_run(&state, &cfg.identity).expect("the run");
}

/// Runs the run until it has entered on the third bar, 0.00999 BTC as order
/// 100, and leaves it as one that was killed there.
async fn killed_holding<S: CandleStore + RunJournalStore>(store: &S, exchange: &Exchange) {
    let ran = start(store, exchange, &config(SECOND, 1), enters()).await;
    assert_eq!(ran.went_on(), (1, 1));
    let state = BotRunState {
        status: RunStatus::Running,
        stopped_at_ms: None,
        ..state(store)
    };
    assert_eq!(state.position.qty, decimal("0.00999"));
    store.save_run_state(&state).expect("the run's state");
}

/// Has the run take up an entry of `qty` BTC at `price`, order 100, which the
/// process that sent it was killed before it recorded, and returns the run
/// then: it holds that, less a thousandth for the fee.
async fn taken_up<S: CandleStore + RunJournalStore>(
    store: &S,
    exchange: &Exchange,
    anchor: TimestampMs,
    qty: &str,
    price: &str,
) -> BotRunState {
    let entry = sent_as(SpotOrderLeg::Entry, &bar(anchor, 3));
    let cfg = config(SECOND, 1);
    killed_flat(store, &cfg, anchor);
    asked_for(store, Some(RUN), Side::Buy, &entry, seconds(60));
    let id = exchange.rests(&entry, qty);
    exchange.fills(&id, qty, price);
    let ran = start(store, exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    let held = state(store);
    assert_eq!(held.position.qty, decimal(qty) * decimal("0.999"));
    held
}

/// Has the run take up an entry of 1 BTC, order 100, whose trades the exchange
/// lists an hour late: the run has all of that recorded, though a thousandth
/// was its fee, and stopped over it.
async fn taken_up_unread<S: CandleStore + RunJournalStore>(
    store: &S,
    anchor: TimestampMs,
) -> Exchange {
    let entry = sent_as(SpotOrderLeg::Entry, &bar(anchor, 3));
    let cfg = config(SECOND, 1);
    killed_flat(store, &cfg, anchor);
    asked_for(store, Some(RUN), Side::Buy, &entry, seconds(60));
    let exchange = Exchange::new(Vec::new()).listing_trades_after(HOUR);
    let id = exchange.rests(&entry, "1.000");
    exchange.fills(&id, "1.000", "1000");
    let ran = start(store, &exchange, &cfg, holds()).await;
    ran.ended.expect_err("fills that could not be read");
    assert_eq!(state(store).position.qty, decimal("1.000"));
    exchange
}

fn order_id(id: &str) -> VenueOrderId {
    VenueOrderId::new(id).expect("an order id")
}

fn closed_trades(store: &impl RunJournalStore) -> Vec<ClosedTrade> {
    store.list_closed_trades(RUN, 10).expect("closed trades")
}

fn order_events(store: &impl RunJournalStore) -> Vec<ExchangeOrder> {
    store.list_order_events(RUN, 10).expect("order events")
}

/// The round trip that `sold` closed of what `held` held.
fn round_trip(held: &BotRunState, sold: &ExchangeOrder) -> ClosedTrade {
    let (entry_price, exit_price) = (
        held.position.entry_price.expect("the entry's price"),
        sold.average_price().expect("the exit's price"),
    );
    let qty = sold.executed_qty.expect("what it sold");
    ClosedTrade {
        symbol: held.market.symbol.clone(),
        entry_time_ms: held.position.entry_time_ms.expect("the entry's time"),
        exit_time_ms: now_utc_ms(),
        entry_price,
        exit_price,
        qty,
        gross_quote_pnl: (exit_price - entry_price) * qty,
        entry_order_id: held.position.entry_order_id.clone(),
        exit_order_id: sold.order_id.clone(),
    }
}

/// Records what `sold`, a sell of what the run holds, left: the position,
/// but for less than the market sells, the order event and the round trip, as
/// a run and `trade close` do and in their order. The answer's row comes after
/// them.
fn sale_recorded(store: &impl RunJournalStore, sold: &ExchangeOrder) {
    let held = state(store);
    let trade = round_trip(&held, sold);
    let rest = held.position.qty - trade.qty;
    let position = match rest < decimal("0.001") {
        true => PositionState::flat(),
        false => PositionState {
            qty: rest,
            ..held.position.clone()
        },
    };
    let left = BotRunState { position, ..held };
    store.save_run_state(&left).expect("the position");
    store.append_order_event(RUN, sold).expect("the event");
    store.append_closed_trade(RUN, &trade).expect("the trade");
}

/// The rows of `order`, which run `run_id`, or an operator, asked for, and
/// which has ended.
fn rows_of(run_id: Option<&str>, order: &ExchangeOrder) -> [OrderTransition; 2] {
    let id = order.client_order_id.as_deref().expect("a client ID");
    let asked = subject(run_id, order.side, &order.order_type, id);
    let (mut lifecycle, asked) = OrderLifecycle::requested(asked, now_utc_ms());
    let report = OrderReport::of(order);
    let ended = lifecycle
        .apply(&report, TransitionSource::Answer, now_utc_ms())
        .expect("a report the order can take")
        .expect("a move");
    [asked, ended]
}

/// Records that the run asked for `client_order_id`, on `side`, a moment ago,
/// and nothing since. It is dated a minute ahead of this machine's clock,
/// which runs on while the test's stands: the run then has its whole wait for
/// the order before it, however long the machine takes over the rest.
fn asked_for_just_now(store: &impl RunJournalStore, side: Side, client_order_id: &str) {
    let order = subject(Some(RUN), side, "MARKET", client_order_id);
    let (_, row) = OrderLifecycle::requested(order, now_utc_ms() + 60_000);
    assert!(store.append_order_transition(&row).expect("a row"));
}

/// When the first request the journal holds under `client_order_id` was
/// recorded.
fn requested_at(store: &impl RunJournalStore, client_order_id: &str) -> String {
    let rows = store
        .list_order_transitions(&order(client_order_id))
        .expect("the order journal");
    ms_to_rfc3339(rows[0].recorded_at_ms)
}

// ── An order the run never recorded ──────────────────────────────────

// The run was killed after its entry's request was recorded and before its
// position was, and the entry filled. Started again, it decides on that bar
// again, holding what the entry bought.
async fn a_run_killed_after_its_entrys_request_adopts_the_fill_and_sends_no_second_order<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let decided = bar(anchor, 3);
    let entry = sent_as(SpotOrderLeg::Entry, &decided);
    let cfg = config(SECOND, 1);
    killed_flat(store, &cfg, anchor);
    asked_for(store, Some(RUN), Side::Buy, &entry, seconds(60));
    let exchange = Exchange::new(vec![(Duration::ZERO, decided)]);
    exchange.takes(&entry, Side::Buy, "100");

    let ran = start(store, &exchange, &cfg, enters()).await;
    assert_eq!(ran.went_on(), (1, 0));
    assert_eq!(exchange.times_asked("order "), 0, "an order was sent");
    let held = state(store).position;
    assert_eq!(held.qty, decimal("0.00999"));
    assert_eq!(held.entry_price, Some(decimal("10000.6")));
    assert_eq!(held.entry_order_id, Some(order_id("100")));
    assert_eq!(
        moves(store, &entry),
        ["PENDING_NEW 0 request", "FILLED 0.01 query"]
    );
    let events = order_events(store);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].fills.as_ref().map(Vec::len), Some(2));
    assert_eq!(
        compared(store),
        [format!(
            "start, holding 0.00999\norder_missing adopt: BUY order {entry} (venue order 100) \
             executed 0.010 BTC, which the run's position lacked"
        )]
    );
}

// The same of its exit: what it sold is off the position, and the round
// trip is a closed trade.
async fn a_run_killed_after_its_exits_request_adopts_the_sell_and_records_the_round_trip<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let decided = bar(anchor, 4);
    let exit = sent_as(SpotOrderLeg::Exit, &decided);
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3)), (SECOND, decided)]);
    killed_holding(store, &exchange).await;
    asked_for(store, Some(RUN), Side::Sell, &exit, seconds(60));
    exchange.sells(&exit, "0.009");
    sleep(SECOND).await;

    let ran = start(store, &exchange, &config(SECOND, 1), OnBars::new([3], [4])).await;
    let summary = ran.ended.expect("the run");
    assert_eq!((summary.processed_bars, summary.submitted_orders), (1, 0));
    assert_eq!(summary.closed_trades, 1);
    assert_eq!(exchange.times_asked("order "), 1, "the entry alone");
    // What is left, 0.00099, is less than the market sells.
    assert_eq!(state(store).position, PositionState::flat());
    let trades = closed_trades(store);
    assert_eq!(trades.len(), 1);
    assert_eq!(trades[0].qty, decimal("0.009"));
    assert_eq!(trades[0].entry_price, decimal("10000.6"));
    assert_eq!(trades[0].entry_order_id, Some(order_id("100")));
    assert_eq!(trades[0].exit_order_id, Some(order_id("101")));
    assert_eq!(order_events(store).len(), 2);
    assert_eq!(
        last_compared(store),
        format!(
            "start, holding 0\norder_missing adopt: SELL order {exit} (venue order 101) executed \
             0.009 BTC, which the run's position still held"
        )
    );
}

// An operator has looked the orders up since the kill, with `monitor
// order-history`: the order journal has the end of each, and the position
// alone lacks what it left. The next start takes it all the same.
async fn an_order_looked_up_by_hand_after_the_kill_is_adopted_all_the_same<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let decided = bar(anchor, 3);
    let (entry, exit) = (
        sent_as(SpotOrderLeg::Entry, &decided),
        sent_as(SpotOrderLeg::Exit, &bar(anchor, 4)),
    );
    let cfg = config(SECOND, 1);
    let exchange = Exchange::new(vec![(Duration::ZERO, decided)]);
    let orders = OrderJournal::new(store);
    killed_flat(store, &cfg, anchor);
    let mut asked = asked_for(store, Some(RUN), Side::Buy, &entry, seconds(60));
    let bought = exchange.order(&exchange.takes(&entry, Side::Buy, "100"));
    let looked_up = orders.report(&mut asked, &bought, TransitionSource::Query);
    looked_up.await.expect("the lookup recorded");

    let ran = start(store, &exchange, &cfg, enters()).await;
    assert_eq!(ran.went_on(), (1, 0));
    assert_eq!(exchange.times_asked("order "), 0, "an order was sent");
    assert_eq!(state(store).position.qty, decimal("0.00999"));
    let ended = ["PENDING_NEW 0 request", "FILLED 0.01 query"];
    assert_eq!(moves(store, &entry), ended);
    assert_eq!(
        last_compared(store),
        format!(
            "start, holding 0.00999\nposition_mismatch adopt: BUY order {entry} (venue order \
             100) executed 0.010 BTC, which the run's position lacked"
        )
    );

    let mut asked = asked_for(store, Some(RUN), Side::Sell, &exit, seconds(60));
    let sold = exchange.order(&exchange.sells(&exit, "0.009"));
    let looked_up = orders.report(&mut asked, &sold, TransitionSource::Query);
    looked_up.await.expect("the lookup recorded");
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(state(store).position, PositionState::flat());
    assert_eq!(closed_trades(store).len(), 1);
    assert_eq!(order_events(store).len(), 2);
    assert_eq!(
        last_compared(store),
        format!(
            "start, holding 0\nposition_mismatch adopt: SELL order {exit} (venue order 101) \
             executed 0.009 BTC, which the run's position still held"
        )
    );
}

// The request never reached the exchange: the run says so and sends the
// order it decides on again, under the same ID.
async fn an_order_the_exchange_never_got_is_noted_and_sent_by_the_run_that_resumes<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let decided = bar(anchor, 3);
    let entry = sent_as(SpotOrderLeg::Entry, &decided);
    let cfg = config(SECOND, 1);
    killed_flat(store, &cfg, anchor);
    asked_for(store, Some(RUN), Side::Buy, &entry, seconds(60));
    let exchange = Exchange::new(vec![(Duration::ZERO, decided)]);

    let started = Instant::now();
    let ran = start(store, &exchange, &cfg, enters()).await;
    assert_eq!(ran.went_on(), (1, 1));
    assert_eq!(started.elapsed(), Duration::ZERO, "it was waited for");
    assert_eq!(exchange.times_asked(&format!("order {entry}")), 1);
    assert_eq!(state(store).position.qty, decimal("0.00999"));
    assert_eq!(
        compared(store),
        [format!(
            "start, holding 0\norder_missing note: the exchange knows no BUY order {entry}, \
             requested at {}: it was never placed",
            requested_at(store, &entry)
        )]
    );
}

// The run is started again a moment after it was killed, and its request
// reaches the exchange's books 10 s later: until then a lookup that finds
// nothing proves nothing, and the strategy is asked nothing.
async fn an_order_sent_moments_before_the_kill_is_waited_for_and_adopted<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let decided = bar(anchor, 3);
    let entry = sent_as(SpotOrderLeg::Entry, &decided);
    let cfg = config(SECOND, 1);
    killed_flat(store, &cfg, anchor);
    asked_for(store, Some(RUN), Side::Buy, &entry, Duration::ZERO);
    let exchange = Exchange::new(vec![(Duration::ZERO, decided)]);
    let script = async {
        sleep(Duration::from_millis(9_999)).await;
        assert_eq!(exchange.times_asked("klines"), 0, "the run went on");
        exchange.takes(&entry, Side::Buy, "100");
    };
    let (ran, ()) = tokio::join!(start(store, &exchange, &cfg, enters()), script);
    assert_eq!(ran.went_on(), (1, 0));
    assert_eq!(exchange.times_asked("order "), 0, "an order was sent");
    // As the run started, and every two seconds until it was found.
    assert_eq!(exchange.times_asked(&format!("query {entry}")), 6);
    assert_eq!(state(store).position.qty, decimal("0.00999"));
}

// The run's lookup of the order comes within the 30 seconds an order may take
// to be listed, finds nothing, and is answered after them: only one that
// comes after them says that an order was never placed. The run looks again,
// and by then the order is there.
#[tokio::test(start_paused = true)]
async fn a_lookup_that_outlasts_an_orders_time_does_not_say_it_was_never_placed() {
    // How much of its time the order has left as it is recorded, by a clock
    // that runs on until the run looks: more of it, where that was not
    // enough for the machine.
    for left_ms in [100, 1_000, 10_000] {
        let (_tempdir, store, anchor) = sqlite();
        let decided = bar(anchor, 3);
        let entry = sent_as(SpotOrderLeg::Entry, &decided);
        let cfg = config(SECOND, 1);
        killed_flat(&store, &cfg, anchor);
        let ago = Duration::from_millis(30_000 - left_ms);
        asked_for(&store, Some(RUN), Side::Buy, &entry, ago);
        let rows = store.list_order_transitions(&order(&entry));
        let over_ms = rows.expect("the order journal")[0].recorded_at_ms + 30_000;
        let exchange =
            Exchange::new(vec![(Duration::ZERO, decided)]).holding_a_lookup_until(over_ms);
        let script = async {
            exchange.asked_times("query", 1).await;
            sleep(SECOND).await;
            exchange.takes(&entry, Side::Buy, "100");
        };
        let (ran, ()) = tokio::join!(start(&store, &exchange, &cfg, enters()), script);
        if exchange.held_up_since() >= over_ms {
            continue;
        }
        assert_eq!(ran.went_on(), (1, 0));
        assert_eq!(exchange.times_asked("order "), 0, "an order was sent");
        assert_eq!(exchange.times_asked("query"), 2);
        assert_eq!(state(&store).position.qty, decimal("0.00999"));
        return;
    }
    panic!("the run never looked in time");
}

// The order filled in part and was cancelled then: the run holds the part,
// less its fee.
async fn an_entry_cancelled_after_part_of_it_filled_leaves_the_run_that_part<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let entry = sent_as(SpotOrderLeg::Entry, &bar(anchor, 3));
    let cfg = config(SECOND, 1);
    killed_flat(store, &cfg, anchor);
    asked_for(store, Some(RUN), Side::Buy, &entry, seconds(60));
    let exchange = Exchange::new(Vec::new());
    let id = exchange.rests(&entry, "0.010");
    exchange.fills(&id, "0.004", "9000");
    exchange.cancels(&id);

    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(state(store).position.qty, decimal("0.003996"));
    assert_eq!(
        moves(store, &entry),
        ["PENDING_NEW 0 request", "CANCELED 0.004 query"]
    );
}

// The exchange lists the entry's trades an hour late: the run records all it
// executed, and stops rather than trade on that. So does each start before
// they are listed, and the next one takes the fee off.
async fn a_fee_that_cannot_be_read_halts_each_start_until_it_comes_off_the_position<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let entry = sent_as(SpotOrderLeg::Entry, &bar(anchor, 3));
    let cfg = config(SECOND, 1);
    killed_flat(store, &cfg, anchor);
    asked_for(store, Some(RUN), Side::Buy, &entry, seconds(60));
    let exchange = Exchange::new(Vec::new()).listing_trades_after(HOUR);
    exchange.takes(&entry, Side::Buy, "100");

    let ran = start(store, &exchange, &cfg, holds()).await;
    let failed = ran.ended.expect_err("fills that could not be read");
    assert!(
        failed
            .to_string()
            .contains("the fills of entry order 100, which executed 0.010 BTC, could not be read"),
        "{failed}"
    );
    assert_eq!(ran.asked, [""; 0], "the strategy was asked");
    assert_eq!(state(store).position.qty, decimal("0.010"));

    let unread = format!(
        "the run's position holds all that BUY order {entry} (venue order 100) executed, and what \
         fee came off it cannot be read"
    );
    for _ in 0..2 {
        let ran = start(store, &exchange, &cfg, holds()).await;
        assert_eq!(
            ran.halted(),
            format!(
                "the run's journal and its exchange differ, and the run sends nothing over that: \
                 {unread}: start the run again once `monitor trades --symbol BTCUSDT --limit \
                 1000` lists that order, by which it reads the fee; or sell what the account has \
                 of it with `trade close --symbol BTCUSDT --run-id run-live --yes`; the run can \
                 start again where that leaves it with nothing, and otherwise start a new run, \
                 under another --run-id"
            )
        );
        assert_eq!(
            last_compared(store),
            format!("start, holding 0.01\nposition_mismatch halt: {unread}")
        );
        assert_eq!(state(store).position.qty, decimal("0.010"));
    }

    sleep(HOUR).await;
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(state(store).position.qty, decimal("0.00999"));
    assert_eq!(state(store).position.entry_order_id, Some(order_id("100")));
    assert_eq!(
        last_compared(store),
        format!(
            "start, holding 0.00999\nposition_mismatch adopt: the run's position held all that \
             BUY order {entry} (venue order 100) executed, though a fee of 0.000010 BTC came off \
             it"
        )
    );
    // Its fills are kept, so a start after the exchange has dropped them
    // from its list knows them still.
    let events = order_events(store);
    assert_eq!(events[0].fills.as_ref().map(Vec::len), Some(2));
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(last_compared(store), "start, holding 0.00999");
}

// The exchange lists the entry's trades a moment after a start has looked for
// them: it looks again before it halts, and takes the fee off.
#[tokio::test(start_paused = true)]
async fn trades_listed_a_moment_after_a_start_looked_for_them_say_what_fee_came_off() {
    let (_tempdir, store, anchor) = sqlite();
    let entry = sent_as(SpotOrderLeg::Entry, &bar(anchor, 3));
    let cfg = config(SECOND, 1);
    killed_flat(&store, &cfg, anchor);
    asked_for(&store, Some(RUN), Side::Buy, &entry, seconds(60));
    let exchange = Exchange::new(Vec::new()).listing_trades_after(seconds(5));
    exchange.takes(&entry, Side::Buy, "100");
    let made = Instant::now();
    let ran = start(&store, &exchange, &cfg, holds()).await;
    ran.ended.expect_err("fills that could not be read");
    assert!(made.elapsed() < seconds(5), "listed too soon");

    let ran = start(&store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(state(&store).position.qty, decimal("0.00999"));
}

// The start that takes the fee off is killed between the fills that say what
// it was and the position, and the exchange lists the entry's trades no
// more by the next one: the fills are kept, so it takes the fee off by them.
async fn a_fee_a_killed_start_had_read_comes_off_though_the_trades_are_gone<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let entry = sent_as(SpotOrderLeg::Entry, &bar(anchor, 3));
    let cfg = config(SECOND, 1);
    killed_flat(store, &cfg, anchor);
    asked_for(store, Some(RUN), Side::Buy, &entry, seconds(60));
    let exchange = Exchange::new(Vec::new()).listing_trades_after(HOUR);
    exchange.takes(&entry, Side::Buy, "100");
    let ran = start(store, &exchange, &cfg, holds()).await;
    ran.ended.expect_err("fills that could not be read");

    sleep(HOUR).await;
    let killed = Faulty::killed_after(store, 1);
    let ran = start_on(store, &killed, &exchange, &cfg, holds()).await;
    ran.ended.expect_err("a store that takes nothing more");
    assert_eq!(state(store).position.qty, decimal("0.010"));
    exchange.lists_no_trades();

    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(state(store).position.qty, decimal("0.00999"));
    assert_eq!(
        last_compared(store),
        format!(
            "start, holding 0.00999\nposition_mismatch adopt: the run's position held all that \
             BUY order {entry} (venue order 100) executed, though a fee of 0.000010 BTC came off \
             it"
        )
    );
    // The one it was recorded with, and the one with its fills.
    let events = order_events(store);
    let fills: Vec<bool> = events.iter().map(|event| event.fills.is_some()).collect();
    assert_eq!(fills, [true, false]);
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(last_compared(store), "start, holding 0.00999");
}

// A `trade close` sold all that the account had of a position with the
// entry's fee on it: what the run's record holds since is that fee, over
// which each start halts until the exchange lists the entry's trades. Then
// the run holds nothing.
async fn what_a_close_leaves_of_a_position_is_nothing_where_it_is_the_entrys_fee<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let (entry, close) = (
        sent_as(SpotOrderLeg::Entry, &bar(anchor, 3)),
        sent_as(SpotOrderLeg::Close, &bar(anchor, 3)),
    );
    let cfg = config(SECOND, 1);
    let exchange = taken_up_unread(store, anchor).await;

    let mut lifecycle = asked_for(store, Some(RUN), Side::Sell, &close, seconds(60));
    let sold = exchange.order(&exchange.sells(&close, "0.999"));
    sale_recorded(store, &sold);
    answered(store, &mut lifecycle, &sold);
    let halted = start(store, &exchange, &cfg, holds()).await.halted();
    assert!(halted.contains("what fee came off it cannot be read"));
    assert_eq!(state(store).position.qty, decimal("0.001"));

    sleep(HOUR).await;
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(state(store).position, PositionState::flat());
    assert_eq!(
        last_compared(store),
        format!(
            "start, holding 0\nposition_mismatch adopt: the run's position held all that BUY \
             order {entry} (venue order 100) executed, though a fee of 0.001 BTC came off it"
        )
    );
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(last_compared(store), "start, holding 0");
}

// Two closes sold just as much as the entry's fee each, and neither has its
// closed trade. The entry was recorded without its fills, so what the position
// holds too much is its fee: it comes off though the start that had read it
// was killed between those fills and the position. The two are told of.
async fn a_fee_comes_off_beside_two_sells_of_as_much_though_a_start_was_killed_over_it<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let entry = sent_as(SpotOrderLeg::Entry, &bar(anchor, 3));
    let cfg = config(SECOND, 1);
    let exchange = taken_up_unread(store, anchor).await;
    let told = [(3, 101, "0.999"), (4, 102, "0.998")].map(|(n, id, left)| {
        let close = sent_as(SpotOrderLeg::Close, &bar(anchor, n));
        let mut lifecycle = asked_for(store, Some(RUN), Side::Sell, &close, seconds(60));
        let sold = exchange.order(&exchange.sells(&close, "0.001"));
        let mut held = state(store);
        held.position.qty = decimal(left);
        store.save_run_state(&held).expect("the position");
        store.append_order_event(RUN, &sold).expect("the event");
        answered(store, &mut lifecycle, &sold);
        format!(
            "order_missing note: the run's closed trades do not hold what SELL order {close} \
             (venue order {id}) closed"
        )
    });

    sleep(HOUR).await;
    let killed = Faulty::killed_after(store, 1);
    let ran = start_on(store, &killed, &exchange, &cfg, holds()).await;
    ran.ended.expect_err("a store that takes nothing more");
    assert_eq!(state(store).position.qty, decimal("0.998"));

    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(state(store).position.qty, decimal("0.997"));
    assert_eq!(closed_trades(store), []);
    let told = told.join("\n");
    assert_eq!(
        last_compared(store),
        format!(
            "start, holding 0.997\nposition_mismatch adopt: the run's position held all that BUY \
             order {entry} (venue order 100) executed, though a fee of 0.001000 BTC came off \
             it\n{told}"
        )
    );
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(
        last_compared(store),
        format!("start, holding 0.997\n{told}")
    );
}

// The account pays its fees in BNB, so that all the entry executed is what
// the run holds. That is known once a start has read its fills, and from
// there on, though the exchange lists them no more.
async fn the_fills_of_an_entry_are_kept_once_they_are_read_though_no_fee_came_off_it<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let entry = sent_as(SpotOrderLeg::Entry, &bar(anchor, 3));
    let cfg = config(SECOND, 1);
    killed_flat(store, &cfg, anchor);
    asked_for(store, Some(RUN), Side::Buy, &entry, seconds(60));
    let exchange = Exchange::new(Vec::new()).listing_trades_after(HOUR);
    let exchange = exchange.charging_bnb();
    exchange.takes(&entry, Side::Buy, "100");
    let ran = start(store, &exchange, &cfg, holds()).await;
    ran.ended.expect_err("fills that could not be read");
    start(store, &exchange, &cfg, holds()).await.halted();

    sleep(HOUR).await;
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(last_compared(store), "start, holding 0.01");
    exchange.lists_no_trades();
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(last_compared(store), "start, holding 0.01");
    assert_eq!(state(store).position.qty, decimal("0.010"));
    // The one it was recorded with, and the one with its fills, once.
    let events = order_events(store);
    let fills: Vec<bool> = events.iter().map(|event| event.fills.is_some()).collect();
    assert_eq!(fills, [true, false]);
}

// A start that can read the entry's fills halts over something else, here an
// order of the run's that has not ended. It keeps them all the same: the
// exchange lists them no more by the next start, which takes the fee off.
async fn the_fills_of_an_entry_are_kept_though_the_run_halts_over_something_else<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let later = sent_as(SpotOrderLeg::Entry, &bar(anchor, 4));
    let cfg = config(SECOND, 1);
    let exchange = taken_up_unread(store, anchor).await;
    sleep(HOUR).await;
    asked_for(store, Some(RUN), Side::Buy, &later, seconds(60));
    let id = exchange.rests(&later, "0.010");
    let halted = start(store, &exchange, &cfg, holds()).await.halted();
    assert!(
        halted.contains("is still NEW at the exchange, long after it was sent"),
        "{halted}"
    );
    assert!(!halted.contains("fee"), "{halted}");
    assert_eq!(state(store).position.qty, decimal("1.000"));

    exchange.cancels(&id);
    exchange.lists_no_trades();
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(state(store).position.qty, decimal("0.999"));
    let told = last_compared(store);
    assert!(
        told.ends_with("though a fee of 0.001000 BTC came off it"),
        "{told}"
    );
}

// A `trade close` sold just as much as the entry's fee, and was killed before
// it recorded that. The position holds all that the entry executed, less what
// was sold, as one does whose fee is on it still. But the run took the fee off
// as it recorded the entry: it is the sell that the position takes, and what
// that closed is recorded.
async fn a_sell_of_as_much_as_the_entrys_fee_is_not_taken_for_the_fee<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let close = sent_as(SpotOrderLeg::Close, &bar(anchor, 3));
    let cfg = config(SECOND, 1);
    let exchange = Exchange::new(Vec::new());
    let bought = taken_up(store, &exchange, anchor, "1.000", "1000").await;
    asked_for(store, Some(RUN), Side::Sell, &close, seconds(60));
    let sold = exchange.order(&exchange.sells(&close, "0.001"));
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(state(store).position.qty, decimal("0.998"));
    let closed = ClosedTrade {
        exit_time_ms: sold.transact_time_ms.expect("when it sold"),
        ..round_trip(&bought, &sold)
    };
    assert_eq!(closed_trades(store), [closed]);
    assert_eq!(
        last_compared(store),
        format!(
            "start, holding 0.998\norder_missing adopt: SELL order {close} (venue order 101) \
             executed 0.001 BTC, which the run's position still held"
        )
    );
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(last_compared(store), "start, holding 0.998");
}

// The same where the run was killed as well, between the position its entry
// left and the order event that says what fee came off that: the exchange's
// trades say it.
async fn a_sell_of_as_much_as_a_fee_that_no_event_has_is_booked<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    booked_without_the_entrys_event(store, anchor, false).await;
}

// The order journal has the entry's end by then, from the run's stream, so
// that no lookup says what the entry was.
async fn a_sell_of_as_much_as_a_fee_that_no_event_has_is_booked_though_the_entry_is_not_open<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    booked_without_the_entrys_event(store, anchor, true).await;
}

// The exchange lists the entry's trades an hour late, and a start before that
// halts, since it cannot read what fee came off the position. It records the
// entry all the same, without its fills, which is how one is recorded whose
// fee is on the position still. It was off this one, and what the position is
// to be is the same either way: the next start books the sell.
async fn a_sell_of_as_much_as_a_fee_is_booked_though_a_start_could_not_read_the_fee<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let cfg = config(SECOND, 1);
    let exchange = Exchange::new(Vec::new()).listing_trades_after(HOUR);
    let (bought, sold) = killed_before_the_entrys_event(store, &exchange, anchor, false);
    let halted = start(store, &exchange, &cfg, holds()).await.halted();
    assert!(
        halted.contains("what fee came off it cannot be read"),
        "{halted}"
    );
    assert_eq!(state(store).position, bought.position);
    let events = order_events(store);
    assert!(events.iter().all(|event| event.fills.is_none()));
    assert_eq!(events.len(), 2);

    sleep(HOUR).await;
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(state(store).position.qty, decimal("0.998"));
    let closed = ClosedTrade {
        exit_time_ms: sold.transact_time_ms.expect("when it sold"),
        ..round_trip(&bought, &sold)
    };
    assert_eq!(closed_trades(store), [closed]);
    let close = sent_as(SpotOrderLeg::Close, &bar(anchor, 3));
    assert_eq!(
        last_compared(store),
        format!(
            "start, holding 0.998\nposition_mismatch adopt: SELL order {close} (venue order 101) \
             executed 0.001 BTC, which the run's position still held"
        )
    );
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(last_compared(store), "start, holding 0.998");
}

/// Leaves the run as one that was killed between the position its entry of 1
/// BTC left, less its fee, and the order event of that, and that a close was
/// killed over which had sold as much as the fee. `ended` says whether the
/// order journal has the entry's end. It returns the run and the sell.
fn killed_before_the_entrys_event(
    store: &impl RunJournalStore,
    exchange: &Exchange,
    anchor: TimestampMs,
    ended: bool,
) -> (BotRunState, ExchangeOrder) {
    let (entry, close) = (
        sent_as(SpotOrderLeg::Entry, &bar(anchor, 3)),
        sent_as(SpotOrderLeg::Close, &bar(anchor, 3)),
    );
    killed_flat(store, &config(SECOND, 1), anchor);
    let mut lifecycle = asked_for(store, Some(RUN), Side::Buy, &entry, seconds(60));
    let id = exchange.rests(&entry, "1.000");
    for part in ["0.400", "0.600"] {
        exchange.fills(&id, part, "1000");
        if ended {
            answered(store, &mut lifecycle, &exchange.order(&id));
        }
    }
    let bought = BotRunState {
        position: PositionState {
            qty: decimal("0.999"),
            entry_price: Some(decimal("1000")),
            entry_time_ms: Some(now_utc_ms()),
            entry_order_id: Some(id.clone()),
        },
        ..state(store)
    };
    store.save_run_state(&bought).expect("the position");
    asked_for(store, Some(RUN), Side::Sell, &close, seconds(60));
    let sold = exchange.order(&exchange.sells(&close, "0.001"));
    (bought, sold)
}

/// `ended` says whether the order journal has the entry's end.
async fn booked_without_the_entrys_event<S: CandleStore + RunJournalStore>(
    store: &S,
    anchor: TimestampMs,
    ended: bool,
) {
    let (entry, close) = (
        sent_as(SpotOrderLeg::Entry, &bar(anchor, 3)),
        sent_as(SpotOrderLeg::Close, &bar(anchor, 3)),
    );
    let cfg = config(SECOND, 1);
    let exchange = Exchange::new(Vec::new());
    let (bought, sold) = killed_before_the_entrys_event(store, &exchange, anchor, ended);

    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(state(store).position.qty, decimal("0.998"));
    let closed = ClosedTrade {
        exit_time_ms: sold.transact_time_ms.expect("when it sold"),
        ..round_trip(&bought, &sold)
    };
    assert_eq!(closed_trades(store), [closed]);
    let recorded = format!(
        "order_missing record: BUY order {entry} (venue order 100) is FILLED at the exchange with \
         1.000 BTC executed, as the run's position has it, and the order journal had it \
         PENDING_NEW\n"
    );
    let recorded = if ended { "" } else { &recorded };
    assert_eq!(
        last_compared(store),
        format!(
            "start, holding 0.998\n{recorded}order_missing adopt: SELL order {close} (venue \
             order 101) executed 0.001 BTC, which the run's position still held"
        )
    );
    // What the fee was is kept, whatever the exchange lists from here on.
    exchange.lists_no_trades();
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(last_compared(store), "start, holding 0.998");
    let events = order_events(store);
    assert_eq!(events.len(), 2);
    let kept = events.iter().find(|event| event.side == Side::Buy);
    let kept = kept.expect("the entry's event");
    assert_eq!(kept.status, OrderStatus::Filled);
    let net = kept.net_base_qty_after_base_fees("BTC");
    assert_eq!(net, Some(decimal("0.999")));
}

// ── A record cut short ───────────────────────────────────────────────

// The run was killed between its position and what is written after it. The
// next start finishes the record, and takes nothing twice.
async fn a_record_cut_short_after_the_position_is_finished_and_nothing_taken_twice<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let (entry, exit) = (
        sent_as(SpotOrderLeg::Entry, &bar(anchor, 3)),
        sent_as(SpotOrderLeg::Exit, &bar(anchor, 4)),
    );
    let cfg = config(SECOND, 1);
    killed_flat(store, &cfg, anchor);
    asked_for(store, Some(RUN), Side::Buy, &entry, seconds(60));
    let exchange = Exchange::new(Vec::new());
    exchange.takes(&entry, Side::Buy, "100");
    let bought = BotRunState {
        position: PositionState {
            qty: decimal("0.00999"),
            entry_price: Some(decimal("10000.6")),
            entry_time_ms: Some(now_utc_ms()),
            entry_order_id: Some(order_id("100")),
        },
        ..state(store)
    };
    store.save_run_state(&bought).expect("the position");

    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(state(store).position, bought.position);
    assert_eq!(
        moves(store, &entry),
        ["PENDING_NEW 0 request", "FILLED 0.01 query"]
    );
    let events = order_events(store);
    assert_eq!(events.len(), 1);
    assert!(events[0].fills.is_some(), "an event without its fee");
    assert_eq!(
        last_compared(store),
        format!(
            "start, holding 0.00999\norder_missing record: BUY order {entry} (venue order 100) is \
             FILLED at the exchange with 0.010 BTC executed, as the run's position has it, and \
             the order journal had it PENDING_NEW"
        )
    );

    // Its exit the same: the position is flat, and nothing else was written.
    asked_for(store, Some(RUN), Side::Sell, &exit, seconds(60));
    exchange.sells(&exit, "0.009");
    let sold = BotRunState {
        position: PositionState::flat(),
        ..state(store)
    };
    store.save_run_state(&sold).expect("the position");
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(state(store).position, PositionState::flat());
    assert_eq!(
        moves(store, &exit),
        ["PENDING_NEW 0 request", "FILLED 0.009 query"]
    );
    assert_eq!(order_events(store).len(), 2);
    // The round trip's entry is gone with the position: it is said to be
    // missing, and not made up.
    assert_eq!(closed_trades(store), []);
    assert_eq!(
        last_compared(store),
        format!(
            "start, holding 0\norder_missing record: SELL order {exit} (venue order 101) is \
             FILLED at the exchange with 0.009 BTC executed, as the run's position has it, and \
             the order journal had it PENDING_NEW\norder_missing note: the run's closed trades do \
             not hold what SELL order {exit} (venue order 101) closed"
        )
    );
}

// The run was killed between its position and the round trip its exit
// closed, and the order journal has the exit's end by now, by an operator's
// `monitor order-history`: nothing else would say that a closed trade is
// missing. Each start does, until the run has entered again.
async fn a_sell_without_its_closed_trade_is_told_of_until_the_run_enters_again<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let exit = sent_as(SpotOrderLeg::Exit, &bar(anchor, 4));
    let exchange = Exchange::new(vec![
        (Duration::ZERO, bar(anchor, 3)),
        (HOUR, bar(anchor, 4)),
    ]);
    killed_holding(store, &exchange).await;
    let mut lifecycle = asked_for(store, Some(RUN), Side::Sell, &exit, seconds(60));
    let sold = exchange.order(&exchange.sells(&exit, "0.009"));
    let flat = BotRunState {
        position: PositionState::flat(),
        ..state(store)
    };
    store.save_run_state(&flat).expect("the position");
    answered(store, &mut lifecycle, &sold);

    let cfg = config(SECOND, 1);
    let told = format!(
        "start, holding 0\norder_missing note: the run's closed trades do not hold what SELL order \
         {exit} (venue order 101) closed"
    );
    for _ in 0..2 {
        let ran = start(store, &exchange, &cfg, holds()).await;
        assert_eq!(ran.went_on(), (0, 0));
        assert_eq!(last_compared(store), told);
    }
    // It is said to be missing, and not made up.
    assert_eq!(closed_trades(store), []);

    sleep(HOUR).await;
    let ran = start(store, &exchange, &cfg, OnBars::new([4], [])).await;
    assert_eq!(ran.went_on(), (1, 1));
    assert_eq!(last_compared(store), told);
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(last_compared(store), "start, holding 0.00999");
}

// The start that takes an order up is killed after any one of the writes it
// makes of it, and the next one finishes what it left: the run holds what
// its orders left of it, with each order event there, and says so where the
// kill cost it a closed trade.
#[tokio::test(start_paused = true)]
async fn an_adoption_killed_after_any_of_its_writes_is_finished_by_the_next_start() {
    let cfg = config(SECOND, 1);
    // An entry whose trades the exchange lists an hour late: its event, the
    // position with all it executed, its end, and the run's failure.
    for writes in 0..=4 {
        let (_tempdir, store, anchor) = sqlite();
        let entry = sent_as(SpotOrderLeg::Entry, &bar(anchor, 3));
        killed_flat(&store, &cfg, anchor);
        asked_for(&store, Some(RUN), Side::Buy, &entry, seconds(60));
        let exchange = Exchange::new(Vec::new()).listing_trades_after(HOUR);
        exchange.takes(&entry, Side::Buy, "100");
        let killed = Faulty::killed_after(&store, writes);
        let ran = start_on(&store, &killed, &exchange, &cfg, holds()).await;
        ran.ended.expect_err("fills that could not be read");
        assert_eq!(killed.writes_left(), 0, "after {writes} writes");

        sleep(HOUR).await;
        let ran = start(&store, &exchange, &cfg, holds()).await;
        assert_eq!(ran.went_on(), (0, 0), "after {writes} writes");
        assert_eq!(state(&store).position.qty, decimal("0.00999"));
        assert_eq!(moves(&store, &entry).len(), 2);
        // What the fee was is known from here on, whatever the exchange
        // still lists.
        exchange.lists_no_trades();
        let ran = start(&store, &exchange, &cfg, holds()).await;
        assert_eq!(ran.went_on(), (0, 0), "after {writes} writes");
        assert_eq!(last_compared(&store), "start, holding 0.00999");
    }
    // An exit: its event, the position, the closed trade, and its end.
    for writes in 0..=4 {
        let (_tempdir, store, anchor) = sqlite();
        let exit = sent_as(SpotOrderLeg::Exit, &bar(anchor, 4));
        let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]);
        killed_holding(&store, &exchange).await;
        asked_for(&store, Some(RUN), Side::Sell, &exit, seconds(60));
        exchange.sells(&exit, "0.009");
        let killed = Faulty::killed_after(&store, writes);
        let ran = start_on(&store, &killed, &exchange, &cfg, holds()).await;
        ran.ended.expect_err("a store that takes nothing more");
        assert_eq!(killed.writes_left(), 0, "after {writes} writes");

        let ran = start(&store, &exchange, &cfg, holds()).await;
        assert_eq!(ran.went_on(), (0, 0), "after {writes} writes");
        assert_eq!(state(&store).position, PositionState::flat());
        assert_eq!(order_events(&store).len(), 2, "after {writes} writes");
        assert_eq!(moves(&store, &exit).len(), 2);
        // The round trip's entry went with the position.
        let lost = writes == 2;
        assert_eq!(closed_trades(&store).len(), usize::from(!lost));
        let told = last_compared(&store);
        let missing = format!("closed trades do not hold what SELL order {exit}");
        assert_eq!(told.contains(&missing), lost, "{told}");
    }
    // A close of a part of a position with its entry's fee on it: the fills
    // that say what that was, what an exit leaves, and the position without
    // the fee. The exchange lists no trades any more by the next start, but
    // where the killed one kept none: the next one finds all of it again.
    for writes in 0..=6 {
        let (_tempdir, store, anchor) = sqlite();
        let close = sent_as(SpotOrderLeg::Close, &bar(anchor, 3));
        let exchange = taken_up_unread(&store, anchor).await;
        sleep(HOUR).await;
        asked_for(&store, Some(RUN), Side::Sell, &close, seconds(60));
        exchange.sells(&close, "0.400");
        let killed = Faulty::killed_after(&store, writes);
        let ran = start_on(&store, &killed, &exchange, &cfg, holds()).await;
        ran.ended.expect_err("a store that takes nothing more");
        assert_eq!(killed.writes_left(), 0, "after {writes} writes");

        if writes > 0 {
            exchange.lists_no_trades();
        }
        let ran = start(&store, &exchange, &cfg, holds()).await;
        assert_eq!(ran.went_on(), (0, 0), "after {writes} writes");
        assert_eq!(state(&store).position.qty, decimal("0.599"));
        // The entry's two, without its fills and with them, and the close's.
        assert_eq!(order_events(&store).len(), 3, "after {writes} writes");
        assert_eq!(moves(&store, &close).len(), 2);
        let lost = writes == 3;
        assert_eq!(closed_trades(&store).len(), usize::from(!lost));
    }
}

// The run was killed with everything its exit left written but the order
// journal's row, which comes last: the next start adds that row alone.
async fn a_record_that_lacks_its_last_row_alone_takes_that_and_nothing_twice<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let exit = sent_as(SpotOrderLeg::Exit, &bar(anchor, 4));
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]);
    killed_holding(store, &exchange).await;
    asked_for(store, Some(RUN), Side::Sell, &exit, seconds(60));
    let sold = exchange.sells(&exit, "0.009");
    sale_recorded(store, &exchange.order(&sold));
    let written = (closed_trades(store), order_events(store));
    assert_eq!((written.0.len(), written.1.len()), (1, 2));

    let ran = start(store, &exchange, &config(SECOND, 1), holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(state(store).position, PositionState::flat());
    assert_eq!((closed_trades(store), order_events(store)), written);
    assert_eq!(
        moves(store, &exit),
        ["PENDING_NEW 0 request", "FILLED 0.009 query"]
    );
    assert_eq!(
        last_compared(store),
        format!(
            "start, holding 0\norder_missing record: SELL order {exit} (venue order 101) is \
             FILLED at the exchange with 0.009 BTC executed, as the run's position has it, and \
             the order journal had it PENDING_NEW"
        )
    );
}

// The connection to the store breaks off as each write of the adopted exit
// is acknowledged: nothing tells whether it landed. Each is looked for, or
// made again where that changes nothing, and is there once.
async fn what_an_adoption_writes_lands_once_though_its_answers_are_lost<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let exit = sent_as(SpotOrderLeg::Exit, &bar(anchor, 4));
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]);
    killed_holding(store, &exchange).await;
    asked_for(store, Some(RUN), Side::Sell, &exit, seconds(60));
    exchange.sells(&exit, "0.009");

    let journal = Faulty::losing_answers(store);
    let cfg = config(SECOND, 1);
    let ran = start_on(store, &journal, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(journal.answers_to_lose(), 0, "a write was not made");
    assert_eq!(state(store).position, PositionState::flat());
    assert_eq!(order_events(store).len(), 2);
    assert_eq!(closed_trades(store).len(), 1);
    assert_eq!(
        moves(store, &exit),
        ["PENDING_NEW 0 request", "FILLED 0.009 query"]
    );
    assert_eq!(exchange.times_asked("order "), 1, "the entry alone");
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(last_compared(store), "start, holding 0");
}

// ── The orders of others ─────────────────────────────────────────────

// One order an operator placed was cancelled while the run was down, and
// another filled: both are recorded, and neither is the run's to hold.
async fn what_became_of_an_operators_orders_is_recorded_and_the_run_goes_on<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let cfg = config(SECOND, 1);
    killed_flat(store, &cfg, anchor);
    let exchange = Exchange::new(Vec::new());
    let cancelled = exchange.rests("cancelled", "1.0");
    placed(store, "cancelled", &exchange.order(&cancelled)).await;
    let filled = exchange.rests("filled", "0.5");
    placed(store, "filled", &exchange.order(&filled)).await;
    let resting = exchange.rests("resting", "0.2");
    placed(store, "resting", &exchange.order(&resting)).await;
    exchange.cancels(&cancelled);
    exchange.fills(&filled, "0.5", "9000");

    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(state(store).position, PositionState::flat());
    assert_eq!(
        moves(store, "cancelled").last().map(String::as_str),
        Some("CANCELED 0 query")
    );
    assert_eq!(
        moves(store, "filled").last().map(String::as_str),
        Some("FILLED 0.5 query")
    );
    assert_eq!(moves(store, "resting").len(), 2, "it rests as it did");
    assert_eq!(
        compared(store),
        ["start, holding 0\n\
             order_missing record: BUY order cancelled (venue order 100) is CANCELED at the \
             exchange with nothing executed, and the order journal had it NEW\n\
             order_missing record: BUY order filled (venue order 101) is FILLED at the exchange \
             with 0.5 BTC executed, and the order journal had it NEW"]
    );
}

// Another run of the store has an order on its way. What becomes of it is that
// run's to settle: this one neither asks for it nor records it.
async fn an_order_of_another_run_is_left_to_that_run<S: CandleStore + RunJournalStore>(
    store: &S,
    anchor: TimestampMs,
) {
    let cfg = config(SECOND, 1);
    killed_flat(store, &cfg, anchor);
    let theirs = SpotClientOrderId::new(SpotOrderLeg::Entry, "run-beside", 7).to_string();
    asked_for(store, Some("run-beside"), Side::Buy, &theirs, seconds(60));
    let exchange = Exchange::new(Vec::new());
    exchange.takes(&theirs, Side::Buy, "100");
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(compared(store), ["start, holding 0"]);
    assert_eq!(exchange.times_asked(&format!("query {theirs}")), 0);
    assert_eq!(moves(store, &theirs), ["PENDING_NEW 0 request"]);
}

// The journal has the end of an operator's order from the start on, so nothing
// that follows the account would ask for it again: the account log is owed its
// fill, which the exchange lists 4 seconds after it was made.
#[tokio::test(start_paused = true)]
async fn the_fill_of_an_order_found_filled_at_the_start_is_logged_once_it_is_listed() {
    let (_tempdir, store, anchor) = sqlite();
    let cfg = config(SECOND, 8);
    killed_flat(&store, &cfg, anchor);
    let exchange = Exchange::new(Vec::new()).listing_trades_after(seconds(4));
    let filled = exchange.rests("filled", "0.5");
    placed(&store, "filled", &exchange.order(&filled)).await;
    exchange.fills(&filled, "0.5", "9000");
    let ran = start(&store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(
        moves(&store, "filled").last().map(String::as_str),
        Some("FILLED 0.5 query")
    );
    let logged: Vec<_> = log(&store, AccountEventKind::Fill)
        .into_iter()
        .map(|row| match row.event {
            AccountEvent::Fill { source, trade } => (source, trade.order_id, trade.qty),
            event => panic!("a row of another kind: {}", event.kind()),
        })
        .collect();
    assert_eq!(logged, [(TransitionSource::Query, filled, decimal("0.5"))]);
}

// An order nobody journaled rests at the exchange: the run halts before its
// strategy is asked anything, and goes on once the journal holds the order.
async fn an_open_order_the_journal_lacks_halts_the_run_until_the_journal_holds_it<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let cfg = config(SECOND, 1);
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]);
    let id = exchange.rests("web_1", "0.7");

    let ran = start(store, &exchange, &cfg, enters()).await;
    let halted = ran.halted();
    assert_eq!(
        halted,
        "the run's journal and its exchange differ, and the run sends nothing over that: BUY \
         order web_1 (venue order 100) is open at the exchange, and the order journal does not \
         hold it: cancel it with `monitor cancel-order --symbol BTCUSDT --order-id 100 --yes`, or \
         have the journal hold it, as one to leave alone, with `monitor order-history --symbol \
         BTCUSDT --order-id 100`"
    );
    // Nothing was asked for but the open orders: no bar, no order.
    assert_eq!(exchange.asked().len(), 1);
    let halt = state(store);
    assert_eq!(halt.status, RunStatus::Failed);
    assert_eq!(halt.last_error, Some(halted));
    assert_eq!(halt.last_processed_open_time_ms, None);

    // What `monitor order-history` records of an order the journal lacks.
    OrderJournal::new(store)
        .observe(
            subject(None, Side::Buy, "LIMIT", "web_1"),
            &exchange.order(&id),
            TransitionSource::Query,
        )
        .await
        .expect("the order recorded");
    let ran = start(store, &exchange, &cfg, enters()).await;
    assert_eq!(ran.went_on(), (1, 1));
    assert_eq!(
        compared(store),
        [
            "start, holding 0\norder_unknown halt: BUY order web_1 (venue order 100) is open at \
             the exchange, and the order journal does not hold it",
            "start, holding 0",
        ]
    );
}

// Somebody places an order while the run waits for its own, sent a moment
// before the kill: to reach the books, or to be recorded by whoever sent it.
// The open orders are read again after that wait, so the run takes its own
// and halts over the other, rather than trade beside it.
#[tokio::test(start_paused = true)]
async fn an_order_placed_while_the_run_waits_for_its_own_halts_it_all_the_same() {
    for arrived in [true, false] {
        let (_tempdir, store, anchor) = sqlite();
        let entry = sent_as(SpotOrderLeg::Entry, &bar(anchor, 3));
        let cfg = config(SECOND, 1);
        killed_flat(&store, &cfg, anchor);
        asked_for_just_now(&store, Side::Buy, &entry);
        let exchange = Exchange::new(Vec::new());
        if arrived {
            exchange.takes(&entry, Side::Buy, "100");
        }
        let script = async {
            sleep(seconds(3)).await;
            exchange.rests("web_1", "0.7");
            if !arrived {
                sleep(seconds(3)).await;
                exchange.takes(&entry, Side::Buy, "100");
            }
        };
        let (ran, ()) = tokio::join!(start(&store, &exchange, &cfg, holds()), script);
        let halted = ran.halted();
        assert!(halted.contains("BUY order web_1"), "{halted}");
        assert_eq!(state(&store).position.qty, decimal("0.00999"));
        assert_eq!(exchange.times_asked("open orders"), 2);
        let (own, web) = if arrived { (100, 101) } else { (101, 100) };
        assert_eq!(
            compared(&store),
            [format!(
                "start, holding 0.00999\norder_unknown halt: BUY order web_1 (venue order {web}) \
                 is open at the exchange, and the order journal does not hold it\norder_missing \
                 adopt: BUY order {entry} (venue order {own}) executed 0.010 BTC, which the run's \
                 position lacked"
            )],
            "arrived: {arrived}"
        );
    }
}

// An order of the run's own is open long after it was sent, which no market
// order is: what it leaves is not known, so the run halts. Once it has been
// cancelled, the run records that and goes on.
async fn an_order_of_the_runs_that_does_not_end_halts_it_until_it_has<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let entry = sent_as(SpotOrderLeg::Entry, &bar(anchor, 3));
    let cfg = config(SECOND, 1);
    killed_flat(store, &cfg, anchor);
    asked_for(store, Some(RUN), Side::Buy, &entry, seconds(60));
    let exchange = Exchange::new(Vec::new());
    let id = exchange.rests(&entry, "0.010");

    let ran = start(store, &exchange, &cfg, holds()).await;
    let halted = ran.halted();
    assert!(
        halted.ends_with(
            "is still NEW at the exchange, long after it was sent: wait until it has ended, or \
             cancel it with `monitor cancel-order --symbol BTCUSDT --order-id 100 --yes`, and \
             start the run again"
        ),
        "{halted}"
    );
    exchange.cancels(&id);
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(
        moves(store, &entry),
        ["PENDING_NEW 0 request", "NEW 0 query", "CANCELED 0 query"]
    );
    assert_eq!(
        last_compared(store),
        format!(
            "start, holding 0\norder_missing record: BUY order {entry} (venue order 100) is \
             CANCELED at the exchange with nothing executed, and the order journal had it NEW"
        )
    );
}

// The exchange has an order as refused, and as executed in part: what it left
// is not known. An operator's is told of and halts nothing. The run's own
// halts it, with nothing of the order taken, until the exchange says better.
async fn an_order_the_exchange_contradicts_itself_about_halts_the_run_where_it_is_its_own<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let cfg = config(SECOND, 1);
    killed_flat(store, &cfg, anchor);
    let exchange = Exchange::new(Vec::new());
    let theirs = exchange.rests("theirs", "0.5");
    placed(store, "theirs", &exchange.order(&theirs)).await;
    exchange.fills(&theirs, "0.2", "9000");
    exchange.says(&theirs, OrderStatus::Rejected);
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    let refused = |order: &str, executed: &str| {
        format!(
            "order {order} cannot take the exchange's report: the report has it REJECTED with \
             {executed} executed: an order with fills is partially filled or final"
        )
    };
    let noted = format!(
        "order_unsettled note: {}",
        refused("theirs (venue order 100)", "0.2")
    );
    assert_eq!(
        last_compared(store),
        format!("start, holding 0\n{noted}"),
        "an operator's"
    );

    let entry = sent_as(SpotOrderLeg::Entry, &bar(anchor, 3));
    asked_for(store, Some(RUN), Side::Buy, &entry, seconds(60));
    let ours = exchange.takes(&entry, Side::Buy, "100");
    exchange.says(&ours, OrderStatus::Rejected);
    let halted = start(store, &exchange, &cfg, holds()).await.halted();
    assert!(
        halted.ends_with(&format!(
            ": {}: compare the two with `monitor order-history --symbol BTCUSDT --order-id 101`, \
             and start the run again once they agree",
            refused(&entry, "0.010")
        )),
        "{halted}"
    );
    assert_eq!(state(store).position, PositionState::flat());
    assert_eq!(moves(store, &entry), ["PENDING_NEW 0 request"]);
    assert_eq!(
        last_compared(store),
        format!(
            "start, holding 0\n{noted}\norder_unsettled halt: {}",
            refused(&entry, "0.010")
        )
    );

    exchange.says(&ours, OrderStatus::Filled);
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(state(store).position.qty, decimal("0.00999"));
}

// ── The position ─────────────────────────────────────────────────────

// Part of what the run holds was sold or sent away while it was down. The
// balance is read once more two seconds later, since the exchange may be
// behind, and still falls short.
async fn an_account_that_holds_less_than_the_position_halts_the_run<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]);
    killed_holding(store, &exchange).await;
    exchange.holds_base("0.004");
    exchange.locks_base("0.001");

    let started = Instant::now();
    let asked = exchange.times_asked("balances");
    let ran = start(store, &exchange, &config(SECOND, 1), holds()).await;
    assert_eq!(
        ran.halted(),
        "the run's journal and its exchange differ, and the run sends nothing over that: the \
         run's position is 0.009990 BTC, but the account holds 0.004 BTC free and 0.001 locked: \
         see what moved it with `monitor trades --symbol BTCUSDT`; then put it back, or sell what \
         the account still has of it with `trade close --symbol BTCUSDT --run-id run-live --yes` \
         and start a new run, under another --run-id, since this one halts again over the rest"
    );
    assert_eq!(started.elapsed(), seconds(2));
    assert_eq!(exchange.times_asked("balances") - asked, 2);
    // Nothing was made of it: the record is as it was.
    assert_eq!(state(store).position.qty, decimal("0.00999"));
    assert_eq!(state(store).status, RunStatus::Failed);

    // Less than the market sells is no difference, and what is locked is
    // held.
    exchange.holds_base("0.0085");
    let ran = start(store, &exchange, &config(SECOND, 1), holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(last_compared(store), "start, holding 0.00999");
}

// The account holds far more than the run, so its balance says nothing of a
// sell made by hand since the entry. The run halts over the sell itself, and
// goes on once the journal has it as one that is not the run's.
async fn a_sell_the_journal_lacks_halts_the_run_though_the_account_covers_the_position<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]);
    exchange.holds_base("5");
    exchange.sells("web_before", "0.5");
    killed_holding(store, &exchange).await;
    let sold = exchange.sells("web_after", "0.005");

    let ran = start(store, &exchange, &config(SECOND, 1), holds()).await;
    let halted = ran.halted();
    let order = exchange.order(&sold);
    let at = ms_to_rfc3339(order.transact_time_ms.expect("a time"));
    assert_eq!(
        last_compared(store),
        format!(
            "start, holding 0.00999\norder_unknown halt: SELL order web_after (venue order 102) \
             sold 0.005 BTC at {at}, since the run's entry, and the order journal does not hold \
             it: what it sold may be the run's"
        )
    );
    assert!(
        halted.ends_with(
            "where it was not, have the journal hold it with `monitor order-history --symbol \
             BTCUSDT --order-id 102`, and start the run again; where it was, start a new run, \
             under another --run-id, with nothing held"
        ),
        "{halted}"
    );
    // The one from before the entry is not asked for.
    assert_eq!(exchange.times_asked("query 100"), 0);

    OrderJournal::new(store)
        .observe(
            subject(None, Side::Sell, "MARKET", "web_after"),
            &order,
            TransitionSource::Query,
        )
        .await
        .expect("the order recorded");
    let ran = start(store, &exchange, &config(SECOND, 1), holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(last_compared(store), "start, holding 0.00999");
}

// Two entries executed, and the position holds the second: nothing says what
// became of the first, which the journal still has as open, so it is recorded
// and nothing more is made of it.
async fn a_buy_beside_the_position_halts_the_run<S: CandleStore + RunJournalStore>(
    store: &S,
    anchor: TimestampMs,
) {
    let first = sent_as(SpotOrderLeg::Entry, &bar(anchor, 1));
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]);
    killed_holding(store, &exchange).await;
    asked_for(store, Some(RUN), Side::Buy, &first, seconds(60));
    exchange.takes(&first, Side::Buy, "100");

    let ran = start(store, &exchange, &config(SECOND, 1), holds()).await;
    let halted = ran.halted();
    assert!(
        halted.ends_with(
            "`trade close --symbol BTCUSDT --run-id run-live --yes` sells what the position \
             holds, after which the run can start again, and `monitor close-position --symbol \
             BTCUSDT --yes` sells all the BTC the account has free"
        ),
        "{halted}"
    );
    assert_eq!(
        last_compared(store),
        format!(
            "start, holding 0.00999\norder_missing record: BUY order {first} (venue order 101) is \
             FILLED at the exchange with 0.010 BTC executed, and the order journal had it \
             PENDING_NEW\nposition_mismatch halt: BUY order {first} (venue order 101) executed \
             0.010 BTC, which the run's position does not hold"
        )
    );
    assert_eq!(state(store).position.entry_order_id, Some(order_id("100")));

    // Recorded by now, it still halts the run.
    let ran = start(store, &exchange, &config(SECOND, 1), holds()).await;
    assert_eq!(ran.halted(), halted);
    assert_eq!(
        last_compared(store),
        format!(
            "start, holding 0.00999\nposition_mismatch halt: BUY order {first} (venue order 101) \
             executed 0.010 BTC, which the run's position does not hold"
        )
    );
}

// The run passed an entry over that the exchange did not know, entered on a
// later bar, and the exchange took the first after all. What the run holds is
// right without it, so the journal's having it as open is all that says so:
// it is left open, and halts each start, until `monitor order-history` has
// recorded its end.
async fn an_entry_from_before_the_position_halts_each_start_until_its_end_is_recorded<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    taken_after_all(store, anchor, false).await;
}

// The same where the run has sold since what it held.
async fn an_entry_from_before_the_last_sell_halts_each_start_until_its_end_is_recorded<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    taken_after_all(store, anchor, true).await;
}

async fn taken_after_all<S: CandleStore + RunJournalStore>(
    store: &S,
    anchor: TimestampMs,
    sold: bool,
) {
    let first = sent_as(SpotOrderLeg::Entry, &bar(anchor, 1));
    asked_for(store, Some(RUN), Side::Buy, &first, seconds(60));
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]);
    killed_holding(store, &exchange).await;
    assert!(last_compared(store).ends_with("it was never placed"));
    if sold {
        let close = sent_as(SpotOrderLeg::Close, &bar(anchor, 3));
        let mut lifecycle = asked_for(store, Some(RUN), Side::Sell, &close, seconds(60));
        let sold = exchange.order(&exchange.sells(&close, "0.009"));
        sale_recorded(store, &sold);
        answered(store, &mut lifecycle, &sold);
    }
    let id = exchange.takes(&first, Side::Buy, "100");

    let cfg = config(SECOND, 1);
    let held = state(store).position;
    let told = format!("BUY order {first} (venue order {id}) executed 0.010 BTC, which the run's");
    let remedy = format!(
        "have the journal take that it has ended, as one to leave alone, with `monitor \
         order-history --symbol BTCUSDT --order-id {id}`, after which the run can start again; {}",
        if sold {
            "`monitor close-position --symbol BTCUSDT --yes` sells all the BTC the account has free"
        } else {
            "what it bought stays in the account, beside what the run holds"
        }
    );
    for _ in 0..2 {
        let halted = start(store, &exchange, &cfg, holds()).await.halted();
        assert!(
            halted.ends_with(&format!("{told} position does not hold: {remedy}")),
            "{halted}"
        );
        assert_eq!(
            last_compared(store),
            format!(
                "start, holding {}\nposition_mismatch halt: {told} position does not hold",
                held.qty.normalize()
            )
        );
        assert_eq!(moves(store, &first), ["PENDING_NEW 0 request"]);
        assert_eq!(state(store).position, held);
    }
    // As `monitor order-history` does.
    let orders = OrderJournal::new(store);
    let (by, found) = (
        subject(None, Side::Buy, "MARKET", &first),
        exchange.order(&id),
    );
    let looked_up = orders.observe(by, &found, TransitionSource::Query).await;
    looked_up.expect("the lookup recorded");
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(
        last_compared(store),
        format!("start, holding {}", held.qty.normalize())
    );
}

// The journal does not hold the entry of what the run holds, and a sell of
// the run executed. Whether that is off the position nothing says, so each
// start halts, though the first has recorded the sell and the account covers
// the position, until a `trade close` leaves the run with nothing.
async fn a_sell_of_a_position_whose_entry_is_not_known_halts_each_start_until_a_close<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let (exit, close) = (
        sent_as(SpotOrderLeg::Exit, &bar(anchor, 4)),
        sent_as(SpotOrderLeg::Close, &bar(anchor, 4)),
    );
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]);
    exchange.holds_base("5");
    killed_holding(store, &exchange).await;
    let mut changed = state(store);
    changed.position.entry_order_id = Some(order_id("9"));
    store.save_run_state(&changed).expect("the run's state");
    asked_for(store, Some(RUN), Side::Sell, &exit, seconds(60));
    exchange.sells(&exit, "0.004");

    let cfg = config(SECOND, 1);
    let told = format!(
        "position_mismatch halt: SELL order {exit} (venue order 101) executed 0.004 BTC, and the \
         run's journal does not hold its entry, by which to tell whether its position still has \
         that"
    );
    let halted = start(store, &exchange, &cfg, holds()).await.halted();
    assert_eq!(
        last_compared(store),
        format!(
            "start, holding 0.00999\norder_missing record: SELL order {exit} (venue order 101) is \
             FILLED at the exchange with 0.004 BTC executed, and the order journal had it \
             PENDING_NEW\n{told}"
        )
    );
    assert_eq!(
        moves(store, &exit),
        ["PENDING_NEW 0 request", "FILLED 0.004 query"]
    );
    let again = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(again.halted(), halted);
    assert_eq!(
        last_compared(store),
        format!("start, holding 0.00999\n{told}")
    );

    let mut lifecycle = asked_for(store, Some(RUN), Side::Sell, &close, seconds(60));
    let sold = exchange.order(&exchange.sells(&close, "0.009"));
    sale_recorded(store, &sold);
    answered(store, &mut lifecycle, &sold);
    let ran = start(store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(
        last_compared(store),
        format!(
            "start, holding 0\norder_missing note: the run's closed trades do not hold what SELL \
             order {exit} (venue order 101) closed"
        )
    );
}

// Two closes sold as much as each other: the first was killed once it had
// saved the position, and the second once it had asked for its order. Which
// of them the position still holds cannot be told, so neither is booked, at
// this start or at the next. A close then sells what the account still has,
// and the run halts over the rest: a new one goes on.
async fn two_sells_of_one_size_that_no_closed_trade_holds_halt_each_start<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]);
    killed_holding(store, &exchange).await;
    let mut held = state(store);
    held.position.qty = decimal("0.00599");
    store.save_run_state(&held).expect("the first close's save");
    let closes = [3, 4].map(|n| sent_as(SpotOrderLeg::Close, &bar(anchor, n)));
    for close in &closes {
        asked_for(store, Some(RUN), Side::Sell, close, seconds(60));
        exchange.sells(close, "0.004");
    }

    let differs = "the run's position is 0.00599 BTC, but its orders left 0.001990 BTC";
    for _ in 0..2 {
        let ran = start(store, &exchange, &config(SECOND, 1), holds()).await;
        let halted = ran.halted();
        assert!(halted.contains(differs), "{halted}");
        assert_eq!(state(store).position, held.position);
        assert_eq!(closed_trades(store).len(), 0);
    }
    let halt = format!("position_mismatch halt: {differs}");
    let recorded = closes.iter().zip([101, 102]).map(|(close, id)| {
        format!(
            "order_missing record: SELL order {close} (venue order {id}) is FILLED at the \
             exchange with 0.004 BTC executed, and the order journal had it PENDING_NEW"
        )
    });
    let recorded: Vec<String> = recorded.collect();
    assert_eq!(
        compared(store)[1..],
        [
            format!("start, holding 0.00599\n{}\n{halt}", recorded.join("\n")),
            format!("start, holding 0.00599\n{halt}"),
        ]
    );

    let last = sent_as(SpotOrderLeg::Close, &bar(anchor, 5));
    let mut lifecycle = asked_for(store, Some(RUN), Side::Sell, &last, seconds(60));
    let sold = exchange.order(&exchange.sells(&last, "0.001"));
    sale_recorded(store, &sold);
    answered(store, &mut lifecycle, &sold);
    let ran = start(store, &exchange, &config(SECOND, 1), holds()).await;
    assert_eq!(
        ran.halted(),
        "the run's journal and its exchange differ, and the run sends nothing over that: the \
         run's position is 0.00499 BTC, but its orders left 0.000990 BTC: see what moved it with \
         `monitor trades --symbol BTCUSDT`; then sell what the account still has of it with \
         `trade close --symbol BTCUSDT --run-id run-live --yes`; the run can start again where \
         that leaves it with nothing, and otherwise start a new run, under another --run-id, \
         since this one halts again over the rest"
    );
    let anew = LiveTradeConfig {
        run_id: Some("run-anew".to_string()),
        ..config(SECOND, 1)
    };
    let ran = start(store, &exchange, &anew, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
}

// The recorded quantity is no sum of what the run's orders did, and the
// account covers it: a close sells all of it, and the run goes on.
async fn a_position_its_orders_do_not_add_up_to_halts_the_run<S: CandleStore + RunJournalStore>(
    store: &S,
    anchor: TimestampMs,
) {
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]);
    killed_holding(store, &exchange).await;
    exchange.holds_base("5");
    let mut changed = state(store);
    changed.position.qty = decimal("0.02");
    store.save_run_state(&changed).expect("the run's state");

    let ran = start(store, &exchange, &config(SECOND, 1), holds()).await;
    ran.halted();
    assert_eq!(
        last_compared(store),
        "start, holding 0.02\nposition_mismatch halt: the run's position is 0.02 BTC, but its \
         orders left 0.009990 BTC"
    );
    assert_eq!(state(store).position.qty, decimal("0.02"));

    let close = sent_as(SpotOrderLeg::Close, &bar(anchor, 4));
    let mut lifecycle = asked_for(store, Some(RUN), Side::Sell, &close, seconds(60));
    let sold = exchange.order(&exchange.sells(&close, "0.02"));
    sale_recorded(store, &sold);
    answered(store, &mut lifecycle, &sold);
    let ran = start(store, &exchange, &config(SECOND, 1), holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(last_compared(store), "start, holding 0");
}

// Another run, whose store is another, trades on the account. What it sold
// is its own, as its client ID says; an order that names nobody is not, and
// of more than a few of those the first are named and the rest counted.
#[tokio::test(start_paused = true)]
async fn a_sell_another_run_sent_is_passed_over_and_the_rest_named_up_to_ten() {
    let (_tempdir, store, anchor) = sqlite();
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]);
    exchange.holds_base("50");
    killed_holding(&store, &exchange).await;
    let theirs = SpotClientOrderId::new(SpotOrderLeg::Exit, "run-elsewhere", 7).to_string();
    let id = exchange.sells(&theirs, "0.5");
    let cfg = config(SECOND, 1);
    let ran = start(&store, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(last_compared(&store), "start, holding 0.00999");
    assert_eq!(exchange.times_asked(&format!("query {id}")), 1);

    for sold in 1..=12 {
        exchange.sells(&format!("web_{sold}"), "0.5");
    }
    let halted = start(&store, &exchange, &cfg, holds()).await.halted();
    assert_eq!(halted.matches("SELL order web_").count(), 3, "{halted}");
    assert!(
        halted.ends_with("; and 7 more, which `monitor status --run-id` lists"),
        "{halted}"
    );
    let compared = last_compared(&store);
    let lines: Vec<&str> = compared.lines().collect();
    assert_eq!(lines.len(), 12, "{compared}");
    for named in &lines[1..11] {
        assert!(
            named.starts_with("order_unknown halt: SELL order web_"),
            "{named}"
        );
    }
    let counted = lines[11].split_once(" more orders sold BTC since the run's entry");
    let (counted, _) = counted.expect("the rest counted");
    // The other run's is looked up where it comes before the tenth.
    assert!(
        ["order_unknown note: 2", "order_unknown note: 3"].contains(&counted),
        "{compared}"
    );
}

// Exits that found few buyers sold what the run holds in more parts than the
// rows a comparison reads at the least, each recorded in full. The entry's
// order event, which says what fee came off the position, is behind all of
// theirs, and the exchange lists the entry's own trade no more. The run is
// compared as it holds the last part, and again once that is sold, an entry
// has found no seller and somebody has bought by hand: each time back to its
// own entry, and to the closed trade of the first part.
#[tokio::test(start_paused = true)]
async fn a_run_is_compared_back_to_its_entry_however_many_orders_came_after_it() {
    let (_tempdir, store, anchor) = sqlite();
    let exchange = Exchange::new(Vec::new()).without_streams();
    let held = taken_up(&store, &exchange, anchor, "2.000", "500").await;
    // By the clock that dates the trades, which a test does not move.
    std::thread::sleep(Duration::from_millis(2));
    let sells = |since: &mut Since, qty: &str| {
        let part = format!("part_{}", since.events.len());
        let sold = exchange.order(&exchange.sells(&part, qty));
        since.rows.extend(rows_of(Some(RUN), &sold));
        since.trades.push(round_trip(&held, &sold));
        since.events.push(sold);
    };
    let mut since = Since::default();
    for _ in 0..=Reconciler::TRADES {
        sells(&mut since, "0.001");
    }
    let left = BotRunState {
        position: PositionState {
            qty: decimal("0.997"),
            ..held.position.clone()
        },
        ..held.clone()
    };
    store.save_run_state(&left).expect("the position");
    let cfg = config(SECOND, 1);
    let journal = Faulty::going_on(&store, since.clone());
    let ran = start_on(&store, &journal, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(order_events(&store).len(), 1, "its entry's event, once");
    let entered_ms = held.position.entry_time_ms.expect("an entry");
    assert_eq!(
        last_compared(&store),
        format!(
            "start, holding 0.997\norder_unknown note: the account's latest 1000 trades on \
             BTCUSDT do not reach back to the run's entry at {}, so a sell between them that the \
             order journal does not hold is not known",
            ms_to_rfc3339(entered_ms)
        )
    );

    sells(&mut since, "0.997");
    let unfilled = exchange.rests("unfilled", "1.000");
    exchange.says(&unfilled, OrderStatus::Expired);
    let unfilled = exchange.order(&unfilled);
    since.rows.extend(rows_of(Some(RUN), &unfilled));
    since.events.push(unfilled);
    let by_hand = exchange.rests("by_hand", "0.001");
    exchange.fills(&by_hand, "0.001", "500");
    let by_hand = exchange.order(&by_hand);
    since.rows.extend(rows_of(None, &by_hand));
    let left = BotRunState {
        position: PositionState::flat(),
        ..held.clone()
    };
    store.save_run_state(&left).expect("the position");
    let journal = Faulty::going_on(&store, since);
    let ran = start_on(&store, &journal, &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(last_compared(&store), "start, holding 0");
}

// The account has made more trades since the run's entry than one request
// lists: a sell among those it does not list would not be known, and the run
// says so. No stream follows the account, which would log each of them.
#[tokio::test(start_paused = true)]
async fn trades_that_do_not_reach_back_to_the_entry_are_told_of_and_halt_nothing() {
    let (_tempdir, store, anchor) = sqlite();
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]).without_streams();
    killed_holding(&store, &exchange).await;
    // By the clock that dates the trades, which a test does not move.
    std::thread::sleep(Duration::from_millis(2));
    for bought in 0..Reconciler::TRADES {
        exchange.takes(&format!("web_{bought}"), Side::Buy, "10");
    }
    let ran = start(&store, &exchange, &config(SECOND, 1), holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    let entered_ms = state(&store).position.entry_time_ms.expect("an entry");
    assert_eq!(
        last_compared(&store),
        format!(
            "start, holding 0.00999\norder_unknown note: the account's latest 1000 trades on \
             BTCUSDT do not reach back to the run's entry at {}, so a sell between them that the \
             order journal does not hold is not known",
            ms_to_rfc3339(entered_ms)
        )
    );
}

#[tokio::test(start_paused = true)]
async fn open_orders_the_journal_lacks_are_named_up_to_ten_and_the_rest_counted() {
    let (_tempdir, store, _) = sqlite();
    let exchange = Exchange::new(Vec::new());
    for rests in 1..=13 {
        exchange.rests(&format!("web_{rests}"), "1.0");
    }
    let ran = start(&store, &exchange, &config(SECOND, 1), holds()).await;
    let halted = ran.halted();
    assert!(
        halted.ends_with("; and 8 more, which `monitor status --run-id` lists"),
        "{halted}"
    );
    let compared = last_compared(&store);
    let lines: Vec<&str> = compared.lines().collect();
    assert_eq!(lines.len(), 12, "{compared}");
    assert!(lines[10].starts_with("order_unknown halt: BUY order web_10 ("));
    assert_eq!(
        lines[11],
        "order_unknown halt: 3 more orders are open at the exchange that the order journal does \
         not hold"
    );
}

// ── While the run goes on ────────────────────────────────────────────

// The stream breaks off, and while it is down somebody else's order rests on
// the books. Back up, the run is compared again, and halts before the bar
// that closes next.
async fn an_order_that_came_while_the_stream_was_down_halts_the_run_once_it_is_back<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let exchange = Exchange::new(vec![
        (Duration::ZERO, bar(anchor, 3)),
        (seconds(30), bar(anchor, 4)),
    ])
    .opening([Opening::Opens(Duration::ZERO), Opening::Opens(SECOND)]);
    let script = async {
        sleep(seconds(12)).await;
        exchange.end_stream(StreamEnd::Shutdown);
        exchange.asked_times("stream", 2).await;
        exchange.rests("web_1", "0.7");
    };
    let cfg = config(seconds(30), 3);
    let strategy = OnBars::new([3], [4]);
    let (ran, ()) = tokio::join!(start(store, &exchange, &cfg, strategy), script);
    // Two bars of the warm-up, and the one it entered on.
    ran.halted_after(&["start", "bar", "bar", "bar"]);
    assert_eq!(exchange.times_asked("order "), 1, "the entry alone");
    assert_eq!(
        compared(store),
        [
            "start, holding 0",
            "reconnect, holding 0.00999\norder_unknown halt: BUY order web_1 (venue order 101) is \
             open at the exchange, and the order journal does not hold it",
        ]
    );
    // It stands at the bar it decided on last, holding what it held.
    let halt = state(store);
    assert_eq!(halt.status, RunStatus::Failed);
    assert_eq!(halt.position.qty, decimal("0.00999"));
    assert_eq!(
        halt.last_processed_open_time_ms,
        Some(bar(anchor, 3).open_time_ms)
    );
}

// The stream comes back with nothing amiss: the run is compared once, and
// goes on to the exit it decides on.
async fn a_run_compared_after_its_stream_is_back_goes_on_where_the_two_agree<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let exchange = Exchange::new(vec![
        (Duration::ZERO, bar(anchor, 3)),
        (seconds(30), bar(anchor, 4)),
    ])
    .opening([Opening::Opens(Duration::ZERO), Opening::Opens(SECOND)]);
    let script = async {
        sleep(seconds(12)).await;
        exchange.cut_stream(broke_off());
    };
    let cfg = config(seconds(30), 3);
    let strategy = OnBars::new([3], [4]);
    let (ran, ()) = tokio::join!(start(store, &exchange, &cfg, strategy), script);
    assert_eq!(ran.went_on(), (2, 2));
    assert_eq!(
        compared(store),
        ["start, holding 0", "reconnect, holding 0.00999"]
    );
    assert_eq!(state(store).position, PositionState::flat());
    assert_eq!(closed_trades(store).len(), 1);
}

// The same where no bar closes after the outage: the run is compared at its
// next poll, and does not wait for a bar to say how the two stand.
#[tokio::test(start_paused = true)]
async fn a_run_is_compared_at_its_next_poll_after_its_stream_is_back_though_no_bar_closed() {
    let (_tempdir, store, anchor) = sqlite();
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))])
        .opening([Opening::Opens(Duration::ZERO), Opening::Opens(SECOND)]);
    let script = async {
        sleep(seconds(12)).await;
        exchange.cut_stream(broke_off());
    };
    let cfg = config(seconds(30), 2);
    let strategy = OnBars::new([3], []);
    let (ran, ()) = tokio::join!(start(&store, &exchange, &cfg, strategy), script);
    assert_eq!(ran.asked, ["start", "bar", "bar", "bar", "finish"]);
    assert_eq!(ran.went_on(), (1, 1));
    assert_eq!(
        compared(&store),
        ["start, holding 0", "reconnect, holding 0.00999"]
    );
}

// `trade close` sells what the run holds while the run goes on, and has no
// answer to its request for a while. The run takes the sell off its position
// and halts: it would otherwise enter again on the next bar, against an
// operator who has just closed it. What the close then writes of the sell is
// there once.
async fn a_close_of_a_run_that_goes_on_is_recorded_once_and_halts_it<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    closed_while_it_goes_on(store, anchor, false).await;
}

// The same, where the close records all it left before the run looks: the
// run, which holds the position of before it, does not save that over the
// close's, and writes nothing of it again.
async fn a_close_recorded_while_the_run_goes_on_stands_and_halts_it<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    closed_while_it_goes_on(store, anchor, true).await;
}

/// Runs the run until it holds 0.00999 BTC, has a close sell 0.009 of it
/// and, where `recorded`, record that as `trade close` does.
async fn closed_while_it_goes_on<S: CandleStore + RunJournalStore>(
    store: &S,
    anchor: TimestampMs,
    recorded: bool,
) {
    let close = sent_as(SpotOrderLeg::Close, &bar(anchor, 3));
    let exchange = Exchange::new(vec![
        (Duration::ZERO, bar(anchor, 3)),
        (seconds(60), bar(anchor, 4)),
    ]);
    let script = async {
        sleep(seconds(12)).await;
        let mut lifecycle = asked_for(store, Some(RUN), Side::Sell, &close, Duration::ZERO);
        let id = exchange.sells(&close, "0.009");
        if recorded {
            let sold = exchange.order(&id);
            sale_recorded(store, &sold);
            answered(store, &mut lifecycle, &sold);
        }
    };
    let cfg = config(seconds(30), 4);
    let strategy = OnBars::new([3, 4], []);
    let (ran, ()) = tokio::join!(start(store, &exchange, &cfg, strategy), script);
    let halted = ran.halted_after(&["start", "bar", "bar", "bar"]);
    assert_eq!(
        halted,
        format!(
            "the run's journal and its exchange differ, and the run sends nothing over that: this \
             process did not send SELL order {close} (venue order 101): a `trade close`, or \
             another process that drives the run, sent it while the run went on: start the run \
             again once nothing else acts on it"
        )
    );
    assert_eq!(exchange.times_asked("order "), 1, "the entry alone");
    let halt = state(store);
    assert_eq!(halt.status, RunStatus::Failed);
    assert_eq!(halt.position, PositionState::flat());
    let written = (closed_trades(store), order_events(store));
    assert_eq!((written.0.len(), written.1.len()), (1, 2));
    if !recorded {
        // The close has its answer by now, and writes what the sell left as
        // it always does, by its own clock.
        let sold = exchange.order(&order_id("101"));
        let trade = ClosedTrade {
            exit_time_ms: written.0[0].exit_time_ms + 1,
            ..written.0[0].clone()
        };
        let fills = FillJournal::new(store);
        let first = fills.try_order_event(RUN, &sold);
        let event = fills.append_order_event(RUN, &sold, first).await;
        event.expect("the event");
        let trade = fills.append_closed_trade(RUN, &sold, &trade).await;
        trade.expect("the trade");
        assert_eq!((closed_trades(store), order_events(store)), written);
    }
    assert_eq!(
        last_compared(store),
        format!(
            "execution, holding 0\nposition_mismatch adopt: SELL order {close} (venue order 101) \
             executed 0.009 BTC, which the run's position still held\norder_unknown halt: this \
             process did not send SELL order {close} (venue order 101): a `trade close`, or \
             another process that drives the run, sent it while the run went on"
        )
    );
}

// The store takes what a close leaves of the run, and the answer is lost. At
// its second try the close finds it there and writes nothing again. Where
// the run has recorded something else by then, that stands. Either way the
// close records what its sell closed, but for a run that has sold since its
// entry by another order, or may have: that may be what moved it, whatever the
// run has recorded of it since. A sell from before the entry is no such order,
// nor is one that the exchange refused, or an operator's.
async fn a_close_whose_answer_is_lost_finds_its_sell_and_leaves_what_the_run_wrote_since<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let close = sent_as(SpotOrderLeg::Close, &bar(anchor, 3));
    let [earlier, refused, exit] = [1, 2, 4].map(|n| sent_as(SpotOrderLeg::Exit, &bar(anchor, n)));
    let asked = |id: &str| asked_for(store, Some(RUN), Side::Sell, id, Duration::ZERO);
    let elsewhere = Exchange::new(Vec::new());
    let sold_before = ExchangeOrder {
        order_id: Some(order_id("7")),
        ..elsewhere.order(&elsewhere.sells(&earlier, "0.009"))
    };
    answered(store, &mut asked(&earlier), &sold_before);
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]);
    killed_holding(store, &exchange).await;
    let refusal = ExchangeError::api(
        ExchangeErrorKind::InsufficientBalance,
        Some(-2010),
        "Account has insufficient balance for requested action.",
    );
    let orders = OrderJournal::new(store);
    orders.refused(&mut asked(&refused), refusal).await;
    asked_for(store, None, Side::Sell, "by_hand", Duration::ZERO);

    asked(&close);
    let sold = exchange.order(&exchange.sells(&close, "0.009"));
    let held = state(store);
    let of_the_run = BotRunState {
        status: RunStatus::Failed,
        last_error: Some("halted over the sell".to_string()),
        position: PositionState::flat(),
        ..held.clone()
    };
    let taken_off = async |went_on: bool, closed: Option<&ClosedTrade>| {
        store.save_run_state(&held).expect("the run's state");
        let journal = Faulty::losing_answers(store);
        let writes = std::sync::Mutex::new(0);
        let fills = FillJournal::new(&journal);
        let identity = order(&close);
        let taking = fills.take_off(RUN, &identity, &sold, |run| {
            if run.position != held.position {
                return false;
            }
            *writes.lock().expect("the writes") += 1;
            run.position = PositionState::flat();
            run.status = RunStatus::Stopped;
            true
        });
        let beside = async {
            sleep(Duration::from_millis(500)).await;
            if went_on {
                store.save_run_state(&of_the_run).expect("the run's state");
            }
            if let Some(trade) = closed {
                store.append_closed_trade(RUN, trade).expect("the trade");
            }
        };
        let (taken, ()) = tokio::join!(taking, beside);
        assert_eq!(*writes.lock().expect("the writes"), 1, "went on: {went_on}");
        let left = state(store);
        if went_on {
            assert_eq!(left, of_the_run);
        } else {
            assert_eq!(left.position, PositionState::flat());
            assert_eq!(left.status, RunStatus::Stopped);
        }
        taken.expect("an answer")
    };
    assert!(taken_off(false, None).await, "it is as the close saved it");
    assert!(taken_off(true, None).await, "no other sell moved it");
    let mut asked_too = asked(&exit);
    assert!(
        !taken_off(true, None).await,
        "its own exit may have moved it"
    );
    let sold_too = exchange.order(&exchange.sells(&exit, "0.009"));
    answered(store, &mut asked_too, &sold_too);
    assert!(!taken_off(true, None).await, "its own exit moved it");
    assert!(taken_off(false, None).await, "it is as the close saved it");
    let closed = round_trip(&held, &sold_too);
    assert!(!taken_off(true, Some(&closed)).await, "it moved it since");
}

// The run is started again before the close tries once more: from what the
// close saved, and halts at once over an order somebody placed by hand. That
// stands. The run says that no closed trade holds what the sell closed, and
// writes none: that is still the close's to do. The run had sold parts of what
// it entered before, more of them than an append is looked for among, and its
// record of each was whole by then.
async fn a_close_whose_answer_is_lost_records_its_sell_though_the_run_was_started_again<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let exchange = Exchange::new(Vec::new());
    taken_up(store, &exchange, anchor, "1.000", "1000").await;
    let closed_by = |n: i64| sent_as(SpotOrderLeg::Close, &bar(anchor, n));
    for part in (3..=23).map(closed_by) {
        let mut lifecycle = asked_for(store, Some(RUN), Side::Sell, &part, seconds(120));
        let sold = exchange.order(&exchange.sells(&part, "0.004"));
        sale_recorded(store, &sold);
        answered(store, &mut lifecycle, &sold);
    }
    let close = closed_by(24);
    asked_for(store, Some(RUN), Side::Sell, &close, seconds(60));
    let sold = exchange.order(&exchange.sells(&close, "0.915"));
    exchange.rests("web_1", "1.0");
    let held = state(store);
    assert_eq!(held.position.qty, decimal("0.915"));

    let journal = Faulty::losing_answers(store);
    let fills = FillJournal::new(&journal);
    let identity = order(&close);
    let taking = fills.take_off(RUN, &identity, &sold, |run| {
        let as_read = run.position == held.position;
        if as_read {
            run.position = PositionState::flat();
        }
        as_read
    });
    let started_again = async {
        sleep(Duration::from_millis(500)).await;
        let ran = start(store, &exchange, &config(SECOND, 1), holds()).await;
        (ran, state(store))
    };
    let started = Instant::now();
    let (taken, (ran, left)) = tokio::join!(taking, started_again);
    assert!(taken.expect("an answer"), "nobody records what it closed");
    assert_eq!(started.elapsed(), SECOND, "when the close tried once more");
    assert!(ran.halted().contains("BUY order web_1 (venue order 123)"));
    assert_eq!(left.status, RunStatus::Failed);
    assert_eq!(left.position, PositionState::flat());
    assert_eq!(state(store), left);
    assert_eq!(
        last_compared(store),
        format!(
            "start, holding 0\norder_unknown halt: BUY order web_1 (venue order 123) is open at \
             the exchange, and the order journal does not hold it\norder_missing record: SELL \
             order {close} (venue order 122) is FILLED at the exchange with 0.915 BTC executed, \
             as the run's position has it, and the order journal had it PENDING_NEW\n\
             order_missing note: the run's closed trades do not hold what SELL order {close} \
             (venue order 122) closed"
        )
    );
}

// The run's closed trades say which of its sells were off the position before
// the close's, and nothing waits for them: where the store cannot read them,
// what the sell left is saved all the same, and what it closed fails after it.
#[tokio::test(start_paused = true)]
async fn a_close_saves_what_its_sell_left_though_the_closed_trades_cannot_be_read() {
    let (_tempdir, store, anchor) = sqlite();
    let close = sent_as(SpotOrderLeg::Close, &bar(anchor, 3));
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]);
    killed_holding(&store, &exchange).await;
    asked_for(&store, Some(RUN), Side::Sell, &close, Duration::ZERO);
    let sold = exchange.order(&exchange.sells(&close, "0.009"));
    let trade = round_trip(&state(&store), &sold);

    let journal = Faulty::losing_its_closed_trades(&store);
    let fills = FillJournal::new(&journal);
    let identity = order(&close);
    let taking = fills.take_off(RUN, &identity, &sold, |run| {
        run.position = PositionState::flat();
        true
    });
    assert!(taking.await.expect("the position"));
    assert_eq!(state(&store).position, PositionState::flat());
    let written = fills.append_closed_trade(RUN, &sold, &trade).await;
    let failure = written.expect_err("trades that cannot be read").to_string();
    assert!(
        failure.contains("the run's position is recorded, but journaling the closed trade failed"),
        "{failure}"
    );
}

// ── What cuts a comparison short ─────────────────────────────────────

// The account log is a record beside the run: a store that does not take the
// comparison's row neither keeps a run in step from going on nor one that
// halts from halting.
#[tokio::test(start_paused = true)]
async fn a_comparison_the_store_does_not_take_changes_nothing_of_what_it_came_to() {
    let (_tempdir, store, _) = sqlite();
    let exchange = Exchange::new(Vec::new());
    let cfg = config(SECOND, 1);
    let refusing = || Faulty::refusing(&store, AccountEventKind::Reconciliation, 0);
    let ran = start_on(&store, &refusing(), &exchange, &cfg, holds()).await;
    assert_eq!(ran.went_on(), (0, 0));
    exchange.rests("web_1", "1.0");
    let ran = start_on(&store, &refusing(), &exchange, &cfg, holds()).await;
    assert!(ran.halted().contains("BUY order web_1 (venue order 100)"));
    assert_eq!(compared(&store), [""; 0]);
}

// The operator stops the run while it waits for an order sent a moment
// before the last one was killed: whether the exchange has it by then or
// not, nothing is made of it, and the next start does.
#[tokio::test(start_paused = true)]
async fn a_run_stopped_while_it_waits_for_an_order_leaves_it_to_the_next_start() {
    for arrived in [false, true] {
        let (_tempdir, store, anchor) = sqlite();
        let entry = sent_as(SpotOrderLeg::Entry, &bar(anchor, 3));
        let cfg = config(SECOND, 1);
        killed_flat(&store, &cfg, anchor);
        asked_for_just_now(&store, Side::Buy, &entry);
        let exchange = Exchange::new(Vec::new());
        if arrived {
            exchange.takes(&entry, Side::Buy, "100");
        }
        let interrupts = Interrupts::new();
        let signed = SignedConnectors {
            trading: &exchange,
            account: &exchange,
        };
        let engine = LiveTradeEngine::new(&exchange, &store, &store, Some(signed))
            .with_interrupts(&interrupts);
        let mut strategy = holds();
        let stopping = async {
            sleep(seconds(3)).await;
            interrupts.interrupt();
        };
        let started = Instant::now();
        let running = bounded(engine.run_with_strategy(&cfg, &mut strategy));
        let (ran, ()) = tokio::join!(running, stopping);
        ran.expect("the run");
        assert_eq!(strategy.asked, [""; 0], "it was never compared");
        assert_eq!(started.elapsed(), seconds(3), "arrived: {arrived}");
        assert_eq!(state(&store).status, RunStatus::Stopped);
        assert_eq!(state(&store).position, PositionState::flat());
        assert_eq!(moves(&store, &entry), ["PENDING_NEW 0 request"]);
        assert_eq!(compared(&store), [""; 0]);

        if !arrived {
            exchange.takes(&entry, Side::Buy, "100");
        }
        let ran = start(&store, &exchange, &cfg, holds()).await;
        assert_eq!(ran.went_on(), (0, 0));
        assert_eq!(state(&store).position.qty, decimal("0.00999"));
    }
}

// ── An exchange that does not answer ─────────────────────────────────

// The open orders cannot be read as the run starts: it fails with what the
// exchange said, having asked its strategy nothing, and says nothing of a
// comparison it did not make. The next start makes it.
async fn a_start_that_cannot_be_compared_fails_before_the_strategy_and_the_next_one_is<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let decided = bar(anchor, 3);
    let entry = sent_as(SpotOrderLeg::Entry, &decided);
    let cfg = config(SECOND, 1);
    killed_flat(store, &cfg, anchor);
    asked_for(store, Some(RUN), Side::Buy, &entry, seconds(60));
    let exchange = Exchange::new(vec![(Duration::ZERO, decided)]).losing_open_orders(1);
    exchange.takes(&entry, Side::Buy, "100");

    let ran = start(store, &exchange, &cfg, enters()).await;
    assert_eq!(ran.asked, [""; 0], "the strategy was asked");
    let failed = ran.ended.expect_err("no answer");
    assert!(matches!(failed, EngineError::Exchange(_)), "{failed}");
    assert_eq!(compared(store), [""; 0]);
    assert_eq!(state(store).position, PositionState::flat());
    assert_eq!(exchange.times_asked("order "), 0);

    let ran = start(store, &exchange, &cfg, enters()).await;
    assert_eq!(ran.went_on(), (1, 0));
    assert_eq!(exchange.times_asked("order "), 0);
    assert_eq!(state(store).position.qty, decimal("0.00999"));
}

// The account's balance is a second behind the entry's fill: the second look
// finds it, and the run goes on.
async fn a_balance_the_exchange_is_behind_on_is_read_again_before_it_halts_the_run<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]);
    killed_holding(store, &exchange).await;
    exchange.holds_base("0");
    let script = async {
        sleep(SECOND).await;
        exchange.holds_base("0.00999");
    };
    let cfg = config(SECOND, 1);
    let (ran, ()) = tokio::join!(start(store, &exchange, &cfg, holds()), script);
    assert_eq!(ran.went_on(), (0, 0));
    assert_eq!(last_compared(store), "start, holding 0.00999");
}

on_each_store!(
    a_run_killed_after_its_entrys_request_adopts_the_fill_and_sends_no_second_order,
    a_run_killed_after_its_exits_request_adopts_the_sell_and_records_the_round_trip,
    an_order_looked_up_by_hand_after_the_kill_is_adopted_all_the_same,
    an_order_the_exchange_never_got_is_noted_and_sent_by_the_run_that_resumes,
    an_order_sent_moments_before_the_kill_is_waited_for_and_adopted,
    an_entry_cancelled_after_part_of_it_filled_leaves_the_run_that_part,
    a_fee_that_cannot_be_read_halts_each_start_until_it_comes_off_the_position,
    a_fee_a_killed_start_had_read_comes_off_though_the_trades_are_gone,
    what_a_close_leaves_of_a_position_is_nothing_where_it_is_the_entrys_fee,
    a_fee_comes_off_beside_two_sells_of_as_much_though_a_start_was_killed_over_it,
    the_fills_of_an_entry_are_kept_once_they_are_read_though_no_fee_came_off_it,
    the_fills_of_an_entry_are_kept_though_the_run_halts_over_something_else,
    a_sell_of_as_much_as_the_entrys_fee_is_not_taken_for_the_fee,
    a_sell_of_as_much_as_a_fee_that_no_event_has_is_booked,
    a_sell_of_as_much_as_a_fee_that_no_event_has_is_booked_though_the_entry_is_not_open,
    a_sell_of_as_much_as_a_fee_is_booked_though_a_start_could_not_read_the_fee,
    a_record_cut_short_after_the_position_is_finished_and_nothing_taken_twice,
    a_sell_without_its_closed_trade_is_told_of_until_the_run_enters_again,
    a_record_that_lacks_its_last_row_alone_takes_that_and_nothing_twice,
    what_an_adoption_writes_lands_once_though_its_answers_are_lost,
    what_became_of_an_operators_orders_is_recorded_and_the_run_goes_on,
    an_order_of_another_run_is_left_to_that_run,
    an_open_order_the_journal_lacks_halts_the_run_until_the_journal_holds_it,
    an_order_of_the_runs_that_does_not_end_halts_it_until_it_has,
    an_order_the_exchange_contradicts_itself_about_halts_the_run_where_it_is_its_own,
    an_account_that_holds_less_than_the_position_halts_the_run,
    a_sell_the_journal_lacks_halts_the_run_though_the_account_covers_the_position,
    a_buy_beside_the_position_halts_the_run,
    an_entry_from_before_the_position_halts_each_start_until_its_end_is_recorded,
    an_entry_from_before_the_last_sell_halts_each_start_until_its_end_is_recorded,
    a_sell_of_a_position_whose_entry_is_not_known_halts_each_start_until_a_close,
    two_sells_of_one_size_that_no_closed_trade_holds_halt_each_start,
    a_position_its_orders_do_not_add_up_to_halts_the_run,
    an_order_that_came_while_the_stream_was_down_halts_the_run_once_it_is_back,
    a_run_compared_after_its_stream_is_back_goes_on_where_the_two_agree,
    a_close_of_a_run_that_goes_on_is_recorded_once_and_halts_it,
    a_close_recorded_while_the_run_goes_on_stands_and_halts_it,
    a_close_whose_answer_is_lost_finds_its_sell_and_leaves_what_the_run_wrote_since,
    a_close_whose_answer_is_lost_records_its_sell_though_the_run_was_started_again,
    a_start_that_cannot_be_compared_fails_before_the_strategy_and_the_next_one_is,
    a_balance_the_exchange_is_behind_on_is_read_again_before_it_halts_the_run,
);
