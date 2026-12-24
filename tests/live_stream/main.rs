//! A live run that follows its account by the exchange's stream (ALG-691):
//! at an exchange in memory ([`exchange`]), on a paused clock, with its
//! journal on SQLite and, in the `postgres` module, on PostgreSQL, whose
//! server `QUANTFORGE_TEST_POSTGRES_URL` names; without it those skip.
//!
//! The clock moves only while the run waits, so a test says to the second
//! when an event came and what the journal held then: a poll is an hour
//! off wherever a test has to tell an event's work from a poll's.

mod exchange;
mod faults;

use exchange::{Answer, Exchange, Opening, decimal, symbol};
use faults::{Faulty, Since};
use quantforge::{
    AccountEvent, AccountEventKind, AccountFeed, AccountRecord, AssetBalance, BotRunState, Candle,
    CandleStore, EngineError, ExchangeError, ExchangeErrorKind, ExchangeId, ExchangeOrder,
    ExecutionMode, Interrupts, Interval, KeyFingerprint, LiveTradeConfig, LiveTradeEngine,
    LiveTradeSummary, MarketId, OrderIdentity, OrderJournal, OrderLifecycle, OrderReport,
    OrderStatus, OrderSubject, PositionState, RunIdentity, RunJournalStore, RunStatus, RunStrategy,
    Side, SignedConnectors, SpotClientOrderId, SpotOrderLeg, SqliteStore, StreamEnd, TimestampMs,
    TransitionSource, UserDataEvent, VenueAccountId, now_utc_ms,
};
use rust_decimal::Decimal;
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout};

#[path = "../../src/sdk/double.rs"]
mod double;

use double::OnBars;
// What the double imports through the crate root.
use quantforge::{Strategy, StrategyContext, StrategyError, TargetPosition};

const RUN: &str = "run-live";
const HOUR: Duration = Duration::from_secs(3_600);
const SECOND: Duration = Duration::from_secs(1);
/// Far longer than any scenario takes, the longest of which is an hour.
const DAY: Duration = Duration::from_secs(86_400);

fn seconds(count: u64) -> Duration {
    Duration::from_secs(count)
}

fn market() -> MarketId {
    MarketId::new(ExchangeId::BinanceSpot, symbol("BTCUSDT"), Interval::M1)
}

/// The open time of the first of a test's bars, far enough back that every
/// one of them has closed by the clock the engine reads.
fn anchor() -> TimestampMs {
    now_utc_ms() / 60_000 * 60_000 - 10 * 60_000
}

/// Bar number `number` of a test, counted from 1: the store holds the first
/// two, which a run warms up on, and the exchange the rest.
fn bar(anchor: TimestampMs, number: i64) -> Candle {
    let open_time_ms = anchor + (number - 1) * 60_000;
    let price = Decimal::from(10_000);
    Candle {
        open_time_ms,
        close_time_ms: open_time_ms + 59_999,
        open: price,
        high: price,
        low: price,
        close: price,
        volume: Decimal::ONE,
        trades: Some(1),
    }
}

fn account() -> VenueAccountId {
    VenueAccountId::KeyFingerprint(KeyFingerprint::of("test-key"))
}

/// A live run that polls every `poll`, `loops` times.
fn config(poll: Duration, loops: usize) -> LiveTradeConfig {
    LiveTradeConfig {
        market: market(),
        strategy: RunStrategy::python_bundle(
            "strategy.py:Strategy",
            &format!("sha256:{}", "ab".repeat(32)),
            serde_json::Map::new(),
        ),
        execution_mode: ExecutionMode::Live,
        identity: RunIdentity::recorded(None, Some(account())),
        quote_order_qty: Decimal::from(100),
        poll_interval: poll,
        bootstrap_bars: 10,
        bootstrap_enter: false,
        batch_limit: 1000,
        run_id: Some(RUN.to_string()),
        max_loops: Some(loops),
    }
}

/// A strategy that enters on the first bar the exchange has.
fn enters() -> OnBars {
    OnBars::new([3], [])
}

/// One that never trades.
fn holds() -> OnBars {
    OnBars::new([], [])
}

/// Runs `cfg` at `exchange`, with its bars in `store` and its journal in
/// `journal`.
async fn run_on(
    store: &impl CandleStore,
    journal: &impl RunJournalStore,
    exchange: &Exchange,
    cfg: &LiveTradeConfig,
    mut strategy: OnBars,
) -> Result<LiveTradeSummary, EngineError> {
    let signed = SignedConnectors {
        trading: exchange,
        account: exchange,
    };
    let engine = LiveTradeEngine::new(exchange, store, journal, Some(signed));
    bounded(movable(engine.run_with_strategy(cfg, &mut strategy))).await
}

/// `run`, which fails its test where it has not ended within a day of the
/// paused clock: one that waits for what never comes would hang it.
async fn bounded<T>(run: impl Future<Output = T>) -> T {
    match timeout(DAY, run).await {
        Ok(ended) => ended,
        Err(_) => panic!("the run had not ended after a day"),
    }
}

/// `run`, which a caller may move to another thread as it waits.
fn movable<F: Future + Send>(run: F) -> F {
    run
}

async fn run<S: CandleStore + RunJournalStore>(
    store: &S,
    exchange: &Exchange,
    cfg: &LiveTradeConfig,
    strategy: OnBars,
) -> Result<LiveTradeSummary, EngineError> {
    run_on(store, store, exchange, cfg, strategy).await
}

// What the journal holds, a line a row and the oldest first.

fn log(store: &impl RunJournalStore, kind: AccountEventKind) -> Vec<AccountRecord> {
    let mut rows = store
        .list_account_events(RUN, kind, 100)
        .expect("the account log");
    rows.reverse();
    rows
}

/// Each fill: what brought it, its quantity, price and fee.
fn fills(store: &impl RunJournalStore) -> Vec<String> {
    let rows = log(store, AccountEventKind::Fill).into_iter();
    rows.map(|row| match row.event {
        AccountEvent::Fill { source, trade } => {
            assert_eq!(row.venue_time_ms, Some(trade.time_ms));
            format!(
                "{source} {} {} at {} of {}",
                trade.side, trade.qty, trade.price, trade.order_id
            )
        }
        event => panic!("a row of another kind: {}", event.kind()),
    })
    .collect()
}

/// Each change of the balances: what brought it, and what was free.
fn balances(store: &impl RunJournalStore) -> Vec<String> {
    let rows = log(store, AccountEventKind::Balances).into_iter();
    rows.map(|row| match row.event {
        AccountEvent::Balances { source, balances } => {
            let free: Vec<String> = balances
                .iter()
                .map(|balance| format!("{} {}", balance.asset, balance.free.normalize()))
                .collect();
            format!("{source} {}", free.join(" "))
        }
        event => panic!("a row of another kind: {}", event.kind()),
    })
    .collect()
}

/// Each change of what fed the run.
fn feeds(store: &impl RunJournalStore) -> Vec<String> {
    let rows = log(store, AccountEventKind::Feed).into_iter();
    rows.map(|row| match row.event {
        AccountEvent::Feed(AccountFeed::Live {
            connection,
            subscription,
            orders,
            fills,
            complete,
        }) => format!(
            "live {connection} as {subscription}, orders {orders}, fills {fills}, {}",
            if complete { "complete" } else { "incomplete" }
        ),
        AccountEvent::Feed(AccountFeed::Polling { reason, kind, code }) => {
            format!("polling, {kind:?} {code:?}: {reason}")
        }
        AccountEvent::Feed(AccountFeed::Ended) => "ended".to_string(),
        event => panic!("a row of another kind: {}", event.kind()),
    })
    .collect()
}

fn order(client_order_id: &str) -> OrderIdentity {
    OrderIdentity {
        exchange: ExchangeId::BinanceSpot,
        environment: None,
        account: Some(account()),
        symbol: symbol("BTCUSDT"),
        client_order_id: client_order_id.to_string(),
    }
}

/// Each move of the order sent as `client_order_id`: the state, how much
/// had executed, and what said so.
fn moves(store: &impl RunJournalStore, client_order_id: &str) -> Vec<String> {
    let rows = store
        .list_order_transitions(&order(client_order_id))
        .expect("the order journal")
        .into_iter();
    rows.map(|row| format!("{} {} {}", row.to, row.executed_qty.normalize(), row.source))
        .collect()
}

fn state(store: &impl RunJournalStore) -> BotRunState {
    store
        .load_run_state(RUN)
        .expect("the run's state")
        .expect("a run")
}

/// The client ID of the run's order of `leg` decided on `bar`.
fn sent_as(leg: SpotOrderLeg, bar: &Candle) -> String {
    SpotClientOrderId::new(leg, RUN, bar.open_time_ms.unsigned_abs()).to_string()
}

/// The run of `cfg` as it was left when it stopped after `decided`, its last
/// bar, with nothing held.
fn stopped(cfg: &LiveTradeConfig, decided: &Candle) -> BotRunState {
    BotRunState {
        run_id: RUN.to_string(),
        market: market(),
        strategy_name: cfg.strategy.name.clone(),
        strategy_config: cfg.strategy.config.clone(),
        execution_mode: ExecutionMode::Live,
        status: RunStatus::Failed,
        last_processed_open_time_ms: Some(decided.open_time_ms),
        started_at_ms: now_utc_ms() - 60_000,
        updated_at_ms: now_utc_ms(),
        stopped_at_ms: Some(now_utc_ms()),
        last_error: Some("no answer came back".to_string()),
        position: PositionState::flat(),
    }
}

fn broke_off() -> ExchangeError {
    ExchangeError::transport(std::io::Error::other("the connection broke off"))
}

/// Records in `store` that a market order was asked for as
/// `client_order_id`, `ago`, for run `run_id`, or for an operator, and
/// nothing since: what a process killed before its answer came leaves.
fn asked_for(
    store: &impl RunJournalStore,
    run_id: Option<&str>,
    side: Side,
    client_order_id: &str,
    ago: Duration,
) -> OrderLifecycle {
    let ago_ms = TimestampMs::try_from(ago.as_millis()).expect("a time ago");
    let order = subject(run_id, side, "MARKET", client_order_id);
    let (lifecycle, row) = OrderLifecycle::requested(order, now_utc_ms() - ago_ms);
    assert!(store.append_order_transition(&row).expect("a row"));
    lifecycle
}

/// Records in `store` that `lifecycle` was answered with `order`, as the
/// process that sent it does.
fn answered(store: &impl RunJournalStore, lifecycle: &mut OrderLifecycle, order: &ExchangeOrder) {
    let report = OrderReport::of(order);
    let row = lifecycle
        .apply(&report, TransitionSource::Answer, now_utc_ms())
        .expect("a report the order can take")
        .expect("a move");
    assert!(store.append_order_transition(&row).expect("a row"));
}

/// Records the operator's limit order `client_order_id` in `store`, as
/// `monitor place-order` does: requested, then answered with `placed`.
async fn placed(store: &impl RunJournalStore, client_order_id: &str, placed: &ExchangeOrder) {
    let orders = OrderJournal::new(store);
    let mut lifecycle = orders
        .request(subject(None, Side::Buy, "LIMIT", client_order_id))
        .await
        .expect("the request recorded");
    orders
        .report(&mut lifecycle, placed, TransitionSource::Answer)
        .await
        .expect("the answer recorded");
}

fn subject(run_id: Option<&str>, side: Side, order_type: &str, id: &str) -> OrderSubject {
    OrderSubject {
        exchange: ExchangeId::BinanceSpot,
        environment: None,
        account: Some(account()),
        run_id: run_id.map(str::to_string),
        symbol: symbol("BTCUSDT"),
        side,
        order_type: order_type.to_string(),
        client_order_id: id.to_string(),
    }
}

const BOTH_FILLS: [&str; 2] = [
    "stream BUY 0.004 at 10000 of 100",
    "stream BUY 0.006 at 10001 of 100",
];

async fn a_fill_is_logged_as_the_stream_brings_it_and_not_at_the_next_poll<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let decided = bar(anchor, 3);
    let entry = sent_as(SpotOrderLeg::Entry, &decided);
    let exchange =
        Exchange::new(vec![(Duration::ZERO, decided)]).pushing_after(Duration::from_millis(200));
    let watching = async {
        exchange.asked_times("order", 1).await;
        let polled = exchange.times_asked("klines");
        sleep(Duration::from_millis(100)).await;
        // Answered, and recorded; the stream has said nothing yet.
        assert_eq!(
            moves(store, &entry),
            ["PENDING_NEW 0 request", "FILLED 0.01 answer"]
        );
        assert_eq!(state(store).position.qty, decimal("0.00999"));
        assert_eq!(fills(store), [""; 0]);
        sleep(Duration::from_millis(101)).await;
        assert_eq!(fills(store), BOTH_FILLS);
        assert_eq!(
            balances(store),
            [
                "query BTC 0 USDT 1000",
                "stream BTC 0.003996 USDT 960",
                "stream BTC 0.00999 USDT 899.994",
            ]
        );
        assert_eq!(exchange.times_asked("klines"), polled, "a poll came first");
    };
    let started = Instant::now();
    let cfg = config(HOUR, 2);
    let (ran, ()) = tokio::join!(run(store, &exchange, &cfg, enters()), watching);
    assert_eq!(ran.expect("the run").submitted_orders, 1);
    assert_eq!(started.elapsed().as_secs(), HOUR.as_secs());
    assert_eq!(
        feeds(store),
        ["live 1 as 0, orders 0, fills 0, complete", "ended"]
    );
    assert_eq!(fills(store), BOTH_FILLS);
    // Everything came by the stream: no trade was read but as it opened.
    assert_eq!(exchange.times_asked("trades"), 1);
    assert_eq!(exchange.times_asked("query"), 0);
}

async fn an_entry_whose_answer_never_comes_is_settled_by_the_streams_report<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let decided = bar(anchor, 3);
    let entry = sent_as(SpotOrderLeg::Entry, &decided);
    let exchange = Exchange::new(vec![(Duration::ZERO, decided)]).answering([Answer::None]);
    let started = Instant::now();
    let summary = run(store, &exchange, &config(SECOND, 1), enters())
        .await
        .expect("the run");
    assert_eq!(summary.submitted_orders, 1);
    assert_eq!(
        started.elapsed(),
        Duration::ZERO,
        "something was waited for"
    );
    assert_eq!(
        moves(store, &entry),
        [
            "PENDING_NEW 0 request",
            "NEW 0 stream",
            "PARTIALLY_FILLED 0.004 stream",
            "FILLED 0.01 stream",
        ]
    );
    // The fees came off the position, by the trades the reports carried.
    let held = state(store).position;
    assert_eq!(held.qty, decimal("0.00999"));
    assert_eq!(held.entry_price, Some(decimal("10000.6")));
    let events = store.list_order_events(RUN, 10).expect("order events");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].status, OrderStatus::Filled);
    let reported = events[0].fills.as_ref().expect("the order's fills");
    assert_eq!(
        reported.iter().map(|fill| fill.qty).collect::<Vec<_>>(),
        [decimal("0.004"), decimal("0.006")]
    );
    assert_eq!(fills(store), BOTH_FILLS);
    // Sent once, and neither looked up nor its trades read.
    assert_eq!(exchange.times_asked("order"), 1);
    assert_eq!(exchange.times_asked("query"), 0);
    assert_eq!(exchange.times_asked("trades"), 1);
}

async fn an_entry_whose_answer_is_lost_while_no_stream_is_up_is_looked_up<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let decided = bar(anchor, 3);
    let entry = sent_as(SpotOrderLeg::Entry, &decided);
    let exchange = Exchange::new(vec![(Duration::ZERO, decided)])
        .opening((0..100).map(|_| Opening::Fails(broke_off())))
        .answering([Answer::Lost(seconds(3))]);
    let summary = run(store, &exchange, &config(HOUR, 1), enters())
        .await
        .expect("the run");
    assert_eq!(summary.submitted_orders, 1);
    assert_eq!(
        moves(store, &entry),
        ["PENDING_NEW 0 request", "FILLED 0.01 query"]
    );
    // Sent once, and its fee taken off the position by the trades read.
    assert_eq!(exchange.times_asked("order"), 1);
    assert_eq!(state(store).position.qty, decimal("0.00999"));
    assert_eq!(
        fills(store),
        [
            "query BUY 0.004 at 10000 of 100",
            "query BUY 0.006 at 10001 of 100",
        ]
    );
}

async fn a_stream_killed_mid_session_is_polled_for_and_comes_back_with_no_fill_lost<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    _: TimestampMs,
) {
    // Down for five tries, whose waits add up to between 15.5 and 31 s.
    let fails = || Opening::Fails(broke_off());
    let exchange = Exchange::new(Vec::new()).opening([
        Opening::Opens(Duration::ZERO),
        fails(),
        fails(),
        fails(),
        fails(),
    ]);
    let id = exchange.rests("operators", "1.0");
    placed(store, "operators", &exchange.order(&id)).await;
    let script = async {
        sleep(seconds(12)).await;
        exchange.fills(&id, "0.3", "9000");
        sleep(Duration::from_millis(1)).await;
        assert_eq!(fills(store), ["stream BUY 0.3 at 9000 of 100"]);
        exchange.cut_stream(broke_off());

        // Nothing is pushed of this one. The poll five seconds on asks for
        // it, however many tries for a stream failed before, and its trade
        // is read two seconds later.
        sleep(Duration::from_millis(1)).await;
        exchange.fills(&id, "0.2", "8999");
        sleep(Duration::from_millis(7_200)).await;
        assert_eq!(
            exchange.times_asked("stream"),
            4,
            "the stream was back too soon"
        );
        assert_eq!(
            moves(store, "operators").last().map(String::as_str),
            Some("PARTIALLY_FILLED 0.5 query")
        );
        assert_eq!(
            fills(store),
            [
                "stream BUY 0.3 at 9000 of 100",
                "query BUY 0.2 at 8999 of 100"
            ]
        );

        // Back again, the stream brings the rest.
        exchange.asked_times("stream", 6).await;
        sleep(seconds(1)).await;
        exchange.fills(&id, "0.5", "8998");
        sleep(Duration::from_millis(1)).await;
        assert_eq!(fills(store).len(), 3);
    };
    let cfg = config(seconds(5), 20);
    let (ran, ()) = tokio::join!(run(store, &exchange, &cfg, holds()), script);
    ran.expect("the run");
    assert_eq!(
        moves(store, "operators"),
        [
            "PENDING_NEW 0 request",
            "NEW 0 answer",
            "PARTIALLY_FILLED 0.3 stream",
            "PARTIALLY_FILLED 0.5 query",
            "FILLED 1 stream",
        ]
    );
    assert_eq!(
        fills(store),
        [
            "stream BUY 0.3 at 9000 of 100",
            "query BUY 0.2 at 8999 of 100",
            "stream BUY 0.5 at 8998 of 100",
        ]
    );
    // One row for the whole outage, which ended each try alike.
    assert_eq!(
        feeds(store),
        [
            "live 1 as 0, orders 0, fills 0, complete",
            "polling, Some(\"transport\") None: transport error: the connection broke off",
            "live 2 as 1, orders 0, fills 0, complete",
            "ended",
        ]
    );
}

async fn what_moved_while_the_stream_was_down_is_reconciled_as_it_comes_back<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    _: TimestampMs,
) {
    // The next poll is an hour off: only the next connection can find it.
    let exchange =
        Exchange::new(Vec::new()).opening([Opening::Opens(Duration::ZERO), Opening::Opens(SECOND)]);
    let id = exchange.rests("operators", "1.0");
    placed(store, "operators", &exchange.order(&id)).await;
    let script = async {
        sleep(SECOND).await;
        exchange.fills(&id, "0.3", "9000");
        sleep(SECOND).await;
        exchange.end_stream(StreamEnd::Lifetime);
        exchange.asked_times("stream", 2).await;
        exchange.fills(&id, "0.2", "8999");
        exchange.fills(&id, "0.1", "8998");
        // An order nobody journaled here, on the same market.
        let elsewhere = exchange.rests("somebody-elses", "0.7");
        exchange.fills(&elsewhere, "0.7", "8997");
        sleep(seconds(10)).await;
        exchange.fills(&id, "0.4", "8996");
    };
    let started = Instant::now();
    let cfg = config(seconds(60), 2);
    let (ran, ()) = tokio::join!(run(store, &exchange, &cfg, holds()), script);
    ran.expect("the run");
    assert_eq!(started.elapsed(), seconds(60));
    assert_eq!(
        moves(store, "operators"),
        [
            "PENDING_NEW 0 request",
            "NEW 0 answer",
            "PARTIALLY_FILLED 0.3 stream",
            "PARTIALLY_FILLED 0.6 query",
            "FILLED 1 stream",
        ]
    );
    // Every fill of the account's on the market, once each; what became of
    // an order nobody journaled is not the journal's to say.
    assert_eq!(
        fills(store),
        [
            "stream BUY 0.3 at 9000 of 100",
            "query BUY 0.2 at 8999 of 100",
            "query BUY 0.1 at 8998 of 100",
            "query BUY 0.7 at 8997 of 101",
            "stream BUY 0.4 at 8996 of 100",
        ]
    );
    assert_eq!(moves(store, "somebody-elses"), [""; 0]);
    assert_eq!(
        feeds(store),
        [
            "live 1 as 0, orders 0, fills 0, complete",
            "polling, None None: the connection had been open as long as the exchange keeps one",
            "live 2 as 1, orders 1, fills 3, complete",
            "ended",
        ]
    );
}

async fn an_order_whose_answer_was_lost_is_found_by_the_run_that_resumes<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let decided = bar(anchor, 3);
    let entry = sent_as(SpotOrderLeg::Entry, &decided);
    let cfg = config(seconds(5), 1);
    store
        .create_run(&stopped(&cfg, &decided), &cfg.identity)
        .expect("the run");
    // What the run left as it stopped: its order requested, and no answer.
    asked_for(store, Some(RUN), Side::Buy, &entry, seconds(60));
    let exchange = Exchange::new(Vec::new());
    exchange.takes(&entry, Side::Buy, "100");

    run(store, &exchange, &cfg, holds()).await.expect("the run");
    assert_eq!(
        moves(store, &entry),
        ["PENDING_NEW 0 request", "FILLED 0.01 query"]
    );
    assert_eq!(
        fills(store),
        [
            "query BUY 0.004 at 10000 of 100",
            "query BUY 0.006 at 10001 of 100",
        ]
    );
    // The run settled the order before its stream was up, and left the
    // account log's fills to it.
    assert_eq!(
        feeds(store),
        ["live 1 as 0, orders 0, fills 2, complete", "ended"]
    );
    // Asked for by the ID it was sent as, and never sent again.
    assert_eq!(exchange.times_asked(&format!("query {entry}")), 1);
    assert_eq!(exchange.times_asked("order "), 0);
    // The run holds what it bought.
    assert_eq!(state(store).position.qty, decimal("0.00999"));
}

async fn credentials_the_stream_refuses_leave_the_run_polling_and_say_why<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let refused = || {
        Opening::Fails(ExchangeError::api(
            ExchangeErrorKind::Unauthorized,
            Some(-2015),
            "Invalid API-key, IP, or permissions for action.",
        ))
    };
    let decided = bar(anchor, 3);
    let entry = sent_as(SpotOrderLeg::Entry, &decided);
    let exchange =
        Exchange::new(vec![(Duration::ZERO, decided)]).opening((0..100).map(|_| refused()));
    let script = async {
        exchange.asked_times("order", 1).await;
        // Its trades are read once they are listed, well before a poll.
        sleep(seconds(3)).await;
        assert_eq!(fills(store).len(), 2);
        assert_eq!(exchange.times_asked("trades"), 1);
    };
    let cfg = config(seconds(300), 3);
    let (ran, ()) = tokio::join!(run(store, &exchange, &cfg, enters()), script);
    ran.expect("the run");
    assert_eq!(
        moves(store, &entry),
        ["PENDING_NEW 0 request", "FILLED 0.01 answer"]
    );
    assert_eq!(state(store).position.qty, decimal("0.00999"));
    assert_eq!(
        fills(store),
        [
            "query BUY 0.004 at 10000 of 100",
            "query BUY 0.006 at 10001 of 100",
        ]
    );
    assert_eq!(
        feeds(store),
        [
            "polling, Some(\"unauthorized\") Some(-2015): Invalid API-key, IP, or permissions for \
             action.",
            "ended",
        ]
    );
    // In ten minutes: a try and then one every half to whole minute, as
    // long as the waits get, from the first on.
    let tries = exchange.times_asked("stream");
    assert!((11..=21).contains(&tries), "{tries} tries");
}

async fn a_refused_order_is_journaled_once_with_the_exchanges_reason<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    let decided = bar(anchor, 3);
    let entry = sent_as(SpotOrderLeg::Entry, &decided);
    let exchange = Exchange::new(vec![(Duration::ZERO, decided)]).answering([Answer::Refusal(
        ExchangeError::api(
            ExchangeErrorKind::InsufficientBalance,
            Some(-2010),
            "Account has insufficient balance for requested action.",
        ),
    )]);
    let failed = run(store, &exchange, &config(SECOND, 1), enters())
        .await
        .expect_err("a refusal");
    assert!(
        failed.to_string().contains("insufficient balance"),
        "{failed}"
    );
    // The stream reported the refusal first, and without its reason.
    let rows = store
        .list_order_transitions(&order(&entry))
        .expect("the order journal");
    assert_eq!(
        moves(store, &entry),
        ["PENDING_NEW 0 request", "REJECTED 0 answer"]
    );
    let why = rows[1].rejection.as_ref().expect("a reason");
    assert_eq!(why.code, Some(-2010));
    assert_eq!(fills(store), [""; 0]);
}

/// Every scenario, on a store of each backend.
macro_rules! on_each_store {
    ($($scenario:ident),+ $(,)?) => {
        mod sqlite {
            use super::*;

            $(
                #[tokio::test(start_paused = true)]
                async fn $scenario() {
                    let tempdir = tempfile::tempdir().expect("a tempdir");
                    let store = SqliteStore::new(tempdir.path().join("live.sqlite"));
                    let anchor = seeded(&store);
                    super::$scenario(&store, anchor).await;
                }
            )+
        }

        #[cfg(feature = "postgres")]
        mod postgres {
            use super::server::{IsolatedDatabase, VARIABLE, server_url, settings};
            use super::*;
            use quantforge::storage::postgres::PostgresStore;

            $(
                #[tokio::test(start_paused = true)]
                async fn $scenario() {
                    let Some(server) = server_url() else {
                        eprintln!("skipping: {VARIABLE} is unset");
                        return;
                    };
                    let database = IsolatedDatabase::create(&server);
                    let store = PostgresStore::connect(&settings(&database.url)).expect("a store");
                    let anchor = seeded(&store);
                    super::$scenario(&store, anchor).await;
                    drop(store);
                }
            )+
        }
    };
}

// What the run is compared with its exchange for, on a store of each.
mod drift;

/// Makes `store` a store that holds the first two of a test's bars.
fn seeded<S: CandleStore + RunJournalStore>(store: &S) -> TimestampMs {
    CandleStore::init(store).expect("a store");
    let anchor = anchor();
    store
        .upsert_candles(&market(), &[bar(anchor, 1), bar(anchor, 2)])
        .expect("the first bars");
    anchor
}

on_each_store!(
    a_fill_is_logged_as_the_stream_brings_it_and_not_at_the_next_poll,
    an_entry_whose_answer_never_comes_is_settled_by_the_streams_report,
    an_entry_whose_answer_is_lost_while_no_stream_is_up_is_looked_up,
    a_stream_killed_mid_session_is_polled_for_and_comes_back_with_no_fill_lost,
    what_moved_while_the_stream_was_down_is_reconciled_as_it_comes_back,
    an_order_whose_answer_was_lost_is_found_by_the_run_that_resumes,
    credentials_the_stream_refuses_leave_the_run_polling_and_say_why,
    a_refused_order_is_journaled_once_with_the_exchanges_reason,
);

#[cfg(feature = "postgres")]
#[allow(dead_code, reason = "the storage tests use the rest of it")]
#[path = "../storage/postgres/server.rs"]
mod server;

// What the stream changes of a run alone, on SQLite.

fn sqlite() -> (tempfile::TempDir, SqliteStore, TimestampMs) {
    let tempdir = tempfile::tempdir().expect("a tempdir");
    let store = SqliteStore::new(tempdir.path().join("live.sqlite"));
    let anchor = seeded(&store);
    (tempdir, store, anchor)
}

/// A run whose entry's answer is lost and which no lookup finds, the last
/// of them failing thirty seconds on, at the moment the stream reports the
/// order, or says nothing of it.
async fn an_entry_no_request_finds(
    reported: bool,
) -> (Result<LiveTradeSummary, EngineError>, Vec<String>, Decimal) {
    let (_tempdir, store, anchor) = sqlite();
    let decided = bar(anchor, 3);
    let entry = sent_as(SpotOrderLeg::Entry, &decided);
    let exchange = Exchange::new(vec![(Duration::ZERO, decided)])
        .answering([Answer::Lost(Duration::ZERO)])
        .pushing_after(seconds(30))
        .losing_lookups();
    exchange.mute(!reported);
    let ran = run(&store, &exchange, &config(SECOND, 1), enters()).await;
    let (last, _) = exchange
        .asked()
        .into_iter()
        .rfind(|(_, asked)| asked.starts_with("query"))
        .expect("a lookup");
    assert_eq!(last, seconds(30));
    assert_eq!(exchange.times_asked("order"), 1);
    (ran, moves(&store, &entry), state(&store).position.qty)
}

#[tokio::test(start_paused = true)]
async fn a_report_that_came_by_the_time_the_last_lookup_fails_settles_the_order() {
    let (ran, moves, held) = an_entry_no_request_finds(true).await;
    assert_eq!(ran.expect("the run").submitted_orders, 1);
    assert_eq!(
        moves,
        [
            "PENDING_NEW 0 request",
            "NEW 0 stream",
            "PARTIALLY_FILLED 0.004 stream",
            "FILLED 0.01 stream",
        ]
    );
    assert_eq!(held, decimal("0.00999"));
}

#[tokio::test(start_paused = true)]
async fn an_order_no_lookup_finds_and_no_report_settles_fails_the_run_by_its_client_id() {
    let (ran, moves, held) = an_entry_no_request_finds(false).await;
    let failed = ran.expect_err("an unknown outcome").to_string();
    assert!(
        failed.contains("look it up by that client order id"),
        "{failed}"
    );
    assert_eq!(moves, ["PENDING_NEW 0 request"]);
    assert_eq!(held, Decimal::ZERO);
}

/// A run whose entry the stream reports filled before its request is
/// answered as `answer` says, and without the report of the first of its two
/// fills: what the order journal holds of it once `recorded` has passed, how
/// long the run took to record it, and how often the trades were read by then.
async fn an_entry_reported_without_a_fill(answer: Answer) -> (Vec<String>, Duration, usize) {
    let (_tempdir, store, anchor) = sqlite();
    let decided = bar(anchor, 3);
    let entry = sent_as(SpotOrderLeg::Entry, &decided);
    let exchange = Exchange::new(vec![(Duration::ZERO, decided)])
        .answering([answer])
        .losing_reports_of(1);
    let watching = async {
        exchange.asked_times("order", 1).await;
        let sent = Instant::now();
        while state(&store).position.qty.is_zero() {
            sleep(Duration::from_millis(100)).await;
        }
        // The fee of each fill came off the position.
        assert_eq!(state(&store).position.qty, decimal("0.00999"));
        (sent.elapsed(), exchange.times_asked("trades"))
    };
    // A run that fails records no position: the watch ends all the same.
    let watching = timeout(seconds(60), watching);
    let cfg = config(SECOND, 1);
    let (ran, watched) = tokio::join!(run(&store, &exchange, &cfg, enters()), watching);
    assert_eq!(ran.expect("the run").submitted_orders, 1);
    let (took, read) = watched.expect("the entry recorded within a minute");
    assert_eq!(exchange.times_asked("order"), 1);
    (moves(&store, &entry), took, read)
}

// The answer carries every fill, so the trades are read but as the stream
// opened.
#[tokio::test(start_paused = true)]
async fn an_entry_reported_filled_without_all_its_fills_takes_them_from_its_answer() {
    let late = Answer::Late(Duration::from_millis(1_500));
    let (moves, took, read) = an_entry_reported_without_a_fill(late).await;
    assert_eq!(
        moves,
        [
            "PENDING_NEW 0 request",
            "NEW 0 stream",
            "FILLED 0.01 answer"
        ]
    );
    assert!(took < seconds(2), "{took:?}");
    assert_eq!(read, 1);
}

// No answer comes: the order is recorded as the stream reported it, and its
// fills read from the account's trades.
#[tokio::test(start_paused = true)]
async fn an_entry_reported_filled_without_all_its_fills_waits_two_seconds_for_its_answer() {
    let (moves, took, read) = an_entry_reported_without_a_fill(Answer::None).await;
    assert_eq!(
        moves,
        [
            "PENDING_NEW 0 request",
            "NEW 0 stream",
            "FILLED 0.01 stream"
        ]
    );
    assert!(seconds(2) <= took && took < seconds(3), "{took:?}");
    assert_eq!(read, 2);
}

// Of an entry's three fills the stream brings the first twice and the second
// never. Those two are of one size, so what it brought adds up to what the
// order executed, but is not its fills: they are read from the trades.
#[tokio::test(start_paused = true)]
async fn an_entrys_fill_reported_twice_does_not_stand_in_for_one_that_was_not() {
    let (_tempdir, store, anchor) = sqlite();
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))])
        .answering([Answer::None])
        .filling_in(&["0.002", "0.002"])
        .bringing([2, 0]);
    run(&store, &exchange, &config(SECOND, 1), enters())
        .await
        .expect("the run");
    let events = store.list_order_events(RUN, 10).expect("the order events");
    let [entry] = events.as_slice() else {
        panic!("one order: {events:?}");
    };
    let fills = entry.fills.as_ref().expect("the entry's fills");
    let trades: Vec<_> = fills
        .iter()
        .map(|fill| {
            let id = fill.trade_id.as_ref().expect("a trade id");
            format!("{} of trade {id}", fill.qty)
        })
        .collect();
    assert_eq!(
        trades,
        ["0.002 of trade 1", "0.002 of trade 2", "0.006 of trade 3"]
    );
    assert_eq!(state(&store).position.qty, decimal("0.00999"));
}

#[tokio::test(start_paused = true)]
async fn the_fills_of_a_runs_last_order_are_waited_for_once_it_has_ended() {
    let (_tempdir, store, anchor) = sqlite();
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]).pushing_after(SECOND);
    let started = Instant::now();
    run(&store, &exchange, &config(HOUR, 1), enters())
        .await
        .expect("the run");
    assert_eq!(started.elapsed(), SECOND);
    assert_eq!(fills(&store), BOTH_FILLS);
    assert_eq!(feeds(&store).last().map(String::as_str), Some("ended"));
}

#[tokio::test(start_paused = true)]
async fn a_stream_that_brings_no_fill_of_an_order_that_executed_is_given_up_for_lost() {
    let (_tempdir, store, anchor) = sqlite();
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]);
    exchange.mute(true);
    let script = async {
        exchange.asked_times("order", 1).await;
        sleep(Duration::from_millis(9_999)).await;
        assert_eq!(exchange.times_asked("stream"), 1);
        assert_eq!(fills(&store), [""; 0]);
        sleep(seconds(2)).await;
        assert_eq!(exchange.times_asked("stream"), 2);
    };
    let cfg = config(seconds(60), 2);
    let (ran, ()) = tokio::join!(run(&store, &exchange, &cfg, enters()), script);
    ran.expect("the run");
    assert_eq!(
        fills(&store),
        [
            "query BUY 0.004 at 10000 of 100",
            "query BUY 0.006 at 10001 of 100",
        ]
    );
    assert_eq!(
        feeds(&store),
        [
            "live 1 as 0, orders 0, fills 0, complete",
            "polling, None None: it brought no fills of order 100 within 10 s of its execution",
            // Its loss was enough to read them.
            "live 2 as 1, orders 0, fills 0, complete",
            "ended",
        ]
    );
}

// The entry's fills never come, and from its request on the stream has an
// event ready whenever it is asked for one: ten reports of funds moved, each
// of which has the balances read, which takes 3 s. The seventh is done 21 s
// after the entry, and the other three are left.
#[tokio::test(start_paused = true)]
async fn a_stream_that_never_runs_dry_is_given_up_as_well_for_the_fills_it_does_not_bring() {
    let (_tempdir, store, anchor) = sqlite();
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]);
    exchange.mute(true);
    let lost = "polling, None None: it brought no fills of order 100 within 10 s of its execution";
    let script = async {
        exchange.asked_times("order", 1).await;
        exchange.mute(false);
        exchange.answers_balances_after(seconds(3));
        for _ in 0..10 {
            exchange.push(moved("BTC"));
        }
        sleep(seconds(20)).await;
        assert_eq!(feeds(&store).len(), 1, "given up too soon");
        sleep(seconds(2)).await;
        assert_eq!(feeds(&store).last().map(String::as_str), Some(lost));
    };
    let cfg = config(seconds(60), 2);
    let (ran, ()) = tokio::join!(run(&store, &exchange, &cfg, enters()), script);
    ran.expect("the run");
    // As each connection opened, after seven of the ten reports, and as the
    // run was compared with the exchange once the second was up.
    assert_eq!(exchange.times_asked("balances"), 10);
    assert_eq!(
        fills(&store),
        [
            "query BUY 0.004 at 10000 of 100",
            "query BUY 0.006 at 10001 of 100",
        ]
    );
    assert_eq!(
        feeds(&store),
        [
            "live 1 as 0, orders 0, fills 0, complete",
            lost,
            "live 2 as 1, orders 0, fills 0, complete",
            "ended",
        ]
    );
}

/// A run that enters on one bar and exits on the next, which closes 30 s
/// later, with `meanwhile` done to the exchange from 20 s on: how often the
/// run asked for the balances after its stream opened, and what its exit
/// sold.
async fn an_exit(meanwhile: impl AsyncFnOnce(&Exchange)) -> (usize, Decimal) {
    let (_tempdir, store, anchor) = sqlite();
    let bars = vec![
        (Duration::ZERO, bar(anchor, 3)),
        (seconds(30), bar(anchor, 4)),
    ];
    let exchange = Exchange::new(bars);
    let script = async {
        sleep(seconds(20)).await;
        let asked = exchange.times_asked("balances");
        assert_eq!(asked, 1, "but as the stream opened");
        meanwhile(&exchange).await;
    };
    let cfg = config(seconds(30), 2);
    let strategy = OnBars::new([3], [4]);
    let (ran, ()) = tokio::join!(run(&store, &exchange, &cfg, strategy), script);
    assert_eq!(ran.expect("the run").submitted_orders, 2);
    let events = store.list_order_events(RUN, 1).expect("order events");
    let sold = events[0].executed_qty.expect("a quantity");
    (exchange.times_asked("balances") - 1, sold)
}

/// The stream's report, made now, that the account has `free` BTC.
fn base_free(free: &str) -> UserDataEvent {
    UserDataEvent::Balances {
        balances: vec![AssetBalance {
            asset: "BTC".to_string(),
            free: decimal(free),
            locked: Decimal::ZERO,
        }],
        time_ms: now_utc_ms(),
    }
}

// The stream reported the entry's fills, and after them the balances they
// left, which cover the position: the exit asks the exchange all the same,
// once, as it does whatever the stream reports next, and where it is down.
#[tokio::test(start_paused = true)]
async fn an_exit_asks_the_exchange_for_the_balance_whatever_the_stream_reported() {
    // The fee left 0.00999 BTC, of which the market sells 0.009.
    assert_eq!(an_exit(async |_| {}).await, (1, decimal("0.009")));
    let less = async |exchange: &Exchange| exchange.push(base_free("0.001"));
    assert_eq!(an_exit(less).await, (1, decimal("0.009")));
    let down = async |exchange: &Exchange| exchange.cut_stream(ExchangeError::MissingCredentials);
    assert_eq!(an_exit(down).await, (1, decimal("0.009")));
}

// Ten seconds before the exit the stream reports 0.5 BTC free, more than the
// position, and all but 0.004 BTC is then locked, of which no report has come
// by the exit: it sells what the exchange says is free.
#[tokio::test(start_paused = true)]
async fn an_exit_sells_what_the_exchange_has_free_where_the_stream_last_reported_more() {
    let locked = async |exchange: &Exchange| {
        exchange.push(base_free("0.5"));
        exchange.holds_base("0.004");
    };
    assert_eq!(an_exit(locked).await, (1, decimal("0.004")));
}

/// The stream's report, made now, that `asset` was moved in or out of the
/// account.
fn moved(asset: &str) -> UserDataEvent {
    UserDataEvent::Moved {
        asset: asset.to_string(),
        time_ms: now_utc_ms(),
    }
}

#[tokio::test(start_paused = true)]
async fn funds_moved_outside_trading_are_read_again_where_they_are_the_runs() {
    let (_tempdir, store, _) = sqlite();
    let exchange = Exchange::new(Vec::new());
    let script = async {
        sleep(SECOND).await;
        exchange.push(moved("ETH"));
        sleep(SECOND).await;
        assert_eq!(exchange.times_asked("balances"), 1);
        exchange.holds_base("2.5");
        exchange.push(moved("BTC"));
        sleep(SECOND).await;
    };
    let cfg = config(HOUR, 2);
    let (ran, ()) = tokio::join!(run(&store, &exchange, &cfg, holds()), script);
    ran.expect("the run");
    assert_eq!(
        balances(&store),
        ["query BTC 0 USDT 1000", "query BTC 2.5 USDT 1000"]
    );
}

// The fill is of an operator's order, which the run has not on its way, and
// the exchange lists a trade 5 s after it was made: the account's trades, as
// the next connection reads them, do not have the fill the store refused.
#[tokio::test(start_paused = true)]
async fn a_pushed_fill_the_store_does_not_take_is_kept_for_the_next_connection_to_log() {
    let (_tempdir, store, _) = sqlite();
    let journal = Faulty::refusing(&store, AccountEventKind::Fill, 0);
    let exchange = Exchange::new(Vec::new()).listing_trades_after(seconds(5));
    let id = exchange.rests("operators", "1.0");
    placed(&journal, "operators", &exchange.order(&id)).await;
    let script = async {
        sleep(SECOND).await;
        exchange.fills(&id, "1.0", "9000");
    };
    let cfg = config(seconds(60), 2);
    let (ran, ()) = tokio::join!(run_on(&store, &journal, &exchange, &cfg, holds()), script);
    ran.expect("the run");
    assert_eq!(fills(&store), ["stream BUY 1.0 at 9000 of 100"]);
    assert_eq!(
        feeds(&store),
        [
            "live 1 as 0, orders 0, fills 0, complete",
            "polling, None None: the store did not take what it brought: storage unavailable: \
             the store is away",
            "live 2 as 1, orders 0, fills 0, complete",
            "ended",
        ]
    );
}

// The fill is of an operator's order again, and what the store refuses is the
// order's move, which is written before the fill: the fill is kept all the
// same. The exchange lists a trade 2 s after it was made, so the next
// connection logs the fill before the account's trades have it, and moves the
// order by asking for it.
#[tokio::test(start_paused = true)]
async fn a_pushed_fill_is_kept_where_the_store_does_not_take_the_move_of_its_order() {
    let (_tempdir, store, _) = sqlite();
    // The order's request and its answer are taken.
    let journal = Faulty::refusing_a_move(&store, 2);
    let exchange = Exchange::new(Vec::new()).listing_trades_after(seconds(2));
    let id = exchange.rests("operators", "1.0");
    placed(&journal, "operators", &exchange.order(&id)).await;
    let script = async {
        sleep(SECOND).await;
        exchange.fills(&id, "1.0", "9000");
        // The next connection opens within a second of the loss.
        sleep(Duration::from_millis(1_500)).await;
        assert_eq!(fills(&store), ["stream BUY 1.0 at 9000 of 100"]);
        assert_eq!(exchange.times_asked("trades"), 1, "but as the first opened");
    };
    let cfg = config(seconds(60), 2);
    let (ran, ()) = tokio::join!(run_on(&store, &journal, &exchange, &cfg, holds()), script);
    ran.expect("the run");
    assert_eq!(fills(&store), ["stream BUY 1.0 at 9000 of 100"]);
    assert_eq!(
        moves(&store, "operators"),
        ["PENDING_NEW 0 request", "NEW 0 answer", "FILLED 1 query"]
    );
    assert_eq!(
        feeds(&store),
        [
            "live 1 as 0, orders 0, fills 0, complete",
            "polling, None None: the store did not take what it brought: storage unavailable: \
             the store is away",
            "live 2 as 1, orders 1, fills 0, complete",
            "ended",
        ]
    );
}

// The entry's answer never comes, so both of its fills wait for the run to
// record it by the stream's report. The store does not take the first, and
// neither is read from the exchange again.
#[tokio::test(start_paused = true)]
async fn fills_kept_for_an_order_stay_kept_where_the_store_does_not_take_one() {
    let (_tempdir, store, anchor) = sqlite();
    let journal = Faulty::refusing(&store, AccountEventKind::Fill, 0);
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]).answering([Answer::None]);
    run_on(
        &store,
        &journal,
        &exchange,
        &config(seconds(60), 2),
        enters(),
    )
    .await
    .expect("the run");
    assert_eq!(fills(&store), BOTH_FILLS);
    assert_eq!(
        feeds(&store),
        [
            "live 1 as 0, orders 0, fills 0, complete",
            "polling, None None: the store did not take what it brought: storage unavailable: \
             the store is away",
            "live 2 as 1, orders 0, fills 0, complete",
            "ended",
        ]
    );
}

// The trades are read for the fill of an order known to have executed. The
// store takes that one, and not the next, of an order the journal lacks.
#[tokio::test(start_paused = true)]
async fn a_fill_the_store_does_not_take_from_a_poll_is_read_again_by_the_next_one() {
    let (_tempdir, store, _) = sqlite();
    let journal = Faulty::refusing(&store, AccountEventKind::Fill, 1);
    let exchange = Exchange::new(Vec::new()).opening([Opening::Hangs]);
    let id = exchange.rests("operators", "1.0");
    placed(&journal, "operators", &exchange.order(&id)).await;
    let script = async {
        exchange.asked_times("trades", 1).await;
        exchange.fills(&id, "1.0", "9000");
        exchange.takes("elsewhere", Side::Buy, "100");
    };
    let cfg = config(seconds(5), 6);
    let (ran, ()) = tokio::join!(run_on(&store, &journal, &exchange, &cfg, holds()), script);
    ran.expect("the run");
    let read: Vec<Duration> = exchange
        .asked()
        .into_iter()
        .filter(|(_, asked)| asked == "trades")
        .map(|(at, _)| at)
        .collect();
    assert_eq!(read, [seconds(5), seconds(12), seconds(17)]);
    assert_eq!(
        fills(&store),
        [
            "query BUY 1.0 at 9000 of 100",
            "query BUY 0.004 at 10000 of 101",
            "query BUY 0.006 at 10001 of 101",
        ]
    );
}

/// A run that polls every five seconds, whose stream opens after half a
/// minute, beside an operator's order that fills as the first poll has read
/// the account's trades, which list a trade `listed_after` it was made: when
/// the trades were read, the fills the log holds, and what fed the run.
async fn a_fill_listed(listed_after: Duration) -> (Vec<Duration>, Vec<String>, Vec<String>) {
    let (_tempdir, store, _) = sqlite();
    let exchange = Exchange::new(Vec::new())
        .opening([Opening::Opens(seconds(30))])
        .listing_trades_after(listed_after);
    let id = exchange.rests("operators", "1.0");
    placed(&store, "operators", &exchange.order(&id)).await;
    let script = async {
        exchange.asked_times("trades", 1).await;
        exchange.fills(&id, "1.0", "9000");
    };
    let cfg = config(seconds(5), 8);
    let (ran, ()) = tokio::join!(run(&store, &exchange, &cfg, holds()), script);
    ran.expect("the run");
    let asked = exchange.asked().into_iter();
    let read = asked.filter(|(_, asked)| asked == "trades");
    (
        read.map(|(at, _)| at).collect(),
        fills(&store),
        feeds(&store),
    )
}

// The poll at 10 s finds the order filled, and the trades are read 2 s on,
// which list its trade from 13 s: they are read once more 2 s later, and the
// connection that comes up at 30 s has no fill to add.
#[tokio::test(start_paused = true)]
async fn a_fill_the_exchange_lists_late_is_read_once_more_two_seconds_later() {
    let (read, fills, feeds) = a_fill_listed(seconds(8)).await;
    assert_eq!(read, [5, 12, 14, 30].map(seconds));
    assert_eq!(fills, ["query BUY 1.0 at 9000 of 100"]);
    assert_eq!(feeds, ["live 1 as 0, orders 0, fills 0, complete", "ended"]);
}

// Two reads, two seconds apart, list nothing of what the order executed.
#[tokio::test(start_paused = true)]
async fn a_fill_the_exchange_does_not_list_in_two_reads_leaves_the_log_incomplete() {
    let (read, fills, feeds) = a_fill_listed(HOUR).await;
    assert_eq!(read, [5, 12, 14, 30].map(seconds));
    assert_eq!(fills, [""; 0]);
    assert_eq!(
        feeds,
        ["live 1 as 0, orders 0, fills 0, incomplete", "ended"]
    );
}

// No stream comes up, the run enters after 15 s and has no more to do, and
// the exchange lists a trade 3 s after it was made: the read at 17 s lists
// nothing of the entry, and the run ends once the one at 19 s has.
#[tokio::test(start_paused = true)]
async fn a_run_ends_only_once_the_trades_of_its_last_order_were_read_once_more() {
    let (_tempdir, store, anchor) = sqlite();
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))])
        .opening([Opening::Hangs])
        .listing_trades_after(seconds(3));
    let started = Instant::now();
    run(&store, &exchange, &config(HOUR, 1), enters())
        .await
        .expect("the run");
    assert_eq!(started.elapsed(), seconds(19));
    let asked = exchange.asked().into_iter();
    let read: Vec<Duration> = asked
        .filter(|(_, asked)| asked == "trades")
        .map(|(at, _)| at)
        .collect();
    assert_eq!(read, [17, 19].map(seconds));
    assert_eq!(
        fills(&store),
        [
            "query BUY 0.004 at 10000 of 100",
            "query BUY 0.006 at 10001 of 100",
        ]
    );
}

/// A run beside an operator's order that filled before the run's stream
/// came up, at 2 s, on an exchange that lists a trade `listed_after` it was
/// made: when the trades were read in the first 20 s, the fills the log
/// holds, and what fed the run.
async fn a_fill_from_before_the_stream_listed(
    listed_after: Duration,
) -> (Vec<Duration>, Vec<String>, Vec<String>) {
    let (_tempdir, store, _) = sqlite();
    let exchange = Exchange::new(Vec::new())
        .opening([Opening::Opens(seconds(2))])
        .listing_trades_after(listed_after);
    let id = exchange.rests("operators", "1.0");
    placed(&store, "operators", &exchange.order(&id)).await;
    exchange.fills(&id, "1.0", "9000");
    let cfg = config(seconds(30), 2);
    run(&store, &exchange, &cfg, holds())
        .await
        .expect("the run");
    let asked = exchange.asked().into_iter();
    let read = asked.filter(|(at, asked)| asked == "trades" && *at < seconds(20));
    (
        read.map(|(at, _)| at).collect(),
        fills(&store),
        feeds(&store),
    )
}

// The run finds the order filled as it starts, and its connection reads the
// trades as it comes up, at 2 s, which list the order's from 8 s. No stream
// brings a fill made before it, so the connection is given up 10 s later,
// and the trades read once more.
#[tokio::test(start_paused = true)]
async fn a_connection_that_read_less_than_an_order_executed_is_given_up_for_the_trades_to_be_read()
{
    let (read, fills, feeds) = a_fill_from_before_the_stream_listed(seconds(8)).await;
    assert_eq!(read[..2], [2, 12].map(seconds));
    assert_eq!(fills, ["query BUY 1.0 at 9000 of 100"]);
    assert_eq!(
        feeds,
        [
            "live 1 as 0, orders 0, fills 0, complete",
            "polling, None None: it brought no fills of order 100 within 10 s of its execution",
            "live 2 as 1, orders 0, fills 0, complete",
            "ended",
        ]
    );
}

// The second read lists nothing of it either, and the next connection's row
// says that the log may lack fills.
#[tokio::test(start_paused = true)]
async fn a_connection_after_two_reads_that_list_less_than_an_order_executed_says_so() {
    let (read, fills, feeds) = a_fill_from_before_the_stream_listed(HOUR).await;
    assert_eq!(read[..2], [2, 12].map(seconds));
    assert_eq!(fills, [""; 0]);
    assert_eq!(
        feeds,
        [
            "live 1 as 0, orders 0, fills 0, complete",
            "polling, None None: it brought no fills of order 100 within 10 s of its execution",
            "live 2 as 1, orders 0, fills 0, incomplete",
            "ended",
        ]
    );
}

// The entry's fills were made while no stream was up, and are read before
// its answer is known to be lost: by the next connection as it comes up, or
// by a poll while none does.
#[tokio::test(start_paused = true)]
async fn fills_read_while_an_order_is_on_its_way_are_logged_once_the_run_has_recorded_it() {
    for (next, poll) in [
        (Opening::Opens(SECOND), seconds(60)),
        (Opening::Hangs, seconds(5)),
    ] {
        let hangs = matches!(next, Opening::Hangs);
        let (_tempdir, store, anchor) = sqlite();
        let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))])
            .opening([Opening::Opens(Duration::ZERO), next])
            .answering([Answer::Lost(seconds(10))]);
        exchange.mute(true);
        let script = async {
            exchange.asked_times("order", 1).await;
            exchange.cut_stream(broke_off());
            exchange.asked_times("trades", 2).await;
            sleep(SECOND).await;
            assert_eq!(state(&store).position, PositionState::flat());
            assert_eq!(fills(&store), [""; 0]);
        };
        let cfg = config(poll, 4);
        let (ran, ()) = tokio::join!(run(&store, &exchange, &cfg, enters()), script);
        ran.expect("the run");
        assert_eq!(state(&store).position.qty, decimal("0.00999"));
        assert_eq!(
            fills(&store),
            [
                "query BUY 0.004 at 10000 of 100",
                "query BUY 0.006 at 10001 of 100",
            ]
        );
        let mut fed = vec![
            "live 1 as 0, orders 0, fills 0, complete",
            "polling, Some(\"transport\") None: transport error: the connection broke off",
        ];
        // The stream that came back is not given up for lost over fills it
        // was not up to bring.
        if !hangs {
            fed.push("live 2 as 1, orders 0, fills 2, complete");
        }
        fed.push("ended");
        assert_eq!(feeds(&store), fed);
    }
}

#[tokio::test(start_paused = true)]
async fn a_read_that_does_not_reach_back_to_the_log_is_said_to_be_incomplete() {
    let (_tempdir, store, _) = sqlite();
    let journal = Faulty::in_memory(&store);
    let exchange =
        Exchange::new(Vec::new()).opening([Opening::Opens(Duration::ZERO), Opening::Opens(SECOND)]);
    let script = async {
        sleep(SECOND).await;
        exchange.end_stream(StreamEnd::Shutdown);
        exchange.asked_times("stream", 2).await;
        // One more than a read returns, of an order that ends with them.
        let id = exchange.rests("somebody-elses", "1.001");
        for _ in 0..1_001 {
            exchange.fills(&id, "0.001", "9000");
        }
    };
    let cfg = config(seconds(60), 2);
    let (ran, ()) = tokio::join!(run_on(&store, &journal, &exchange, &cfg, holds()), script);
    ran.expect("the run");
    assert_eq!(
        feeds(&journal),
        [
            "live 1 as 0, orders 0, fills 0, complete",
            "polling, None None: the exchange announced that it ends the connection",
            "live 2 as 1, orders 0, fills 1000, incomplete",
            "ended",
        ]
    );
}

// A poll may be what reads past the end of a page, and the connection after
// it then finds every trade it reads in the log.
#[tokio::test(start_paused = true)]
async fn a_poll_that_does_not_reach_back_to_the_log_leaves_it_incomplete_for_good() {
    let (_tempdir, store, _) = sqlite();
    let journal = Faulty::in_memory(&store);
    let exchange = Exchange::new(Vec::new()).opening([
        Opening::Opens(Duration::ZERO),
        Opening::Opens(seconds(20)),
        Opening::Opens(SECOND),
    ]);
    let id = exchange.rests("operators", "2.0");
    placed(&journal, "operators", &exchange.order(&id)).await;
    let script = async {
        sleep(SECOND).await;
        exchange.end_stream(StreamEnd::Shutdown);
        exchange.asked_times("stream", 2).await;
        for _ in 0..1_001 {
            exchange.fills(&id, "0.001", "9000");
        }
        sleep(seconds(18)).await;
        let logged = journal.list_account_events(RUN, AccountEventKind::Fill, 2_000);
        assert_eq!(logged.expect("the account log").len(), 1_000);
        sleep(seconds(5)).await;
        exchange.end_stream(StreamEnd::Shutdown);
    };
    let cfg = config(seconds(5), 10);
    let (ran, ()) = tokio::join!(run_on(&store, &journal, &exchange, &cfg, holds()), script);
    ran.expect("the run");
    assert_eq!(
        feeds(&journal),
        [
            "live 1 as 0, orders 0, fills 0, complete",
            "polling, None None: the exchange announced that it ends the connection",
            "live 2 as 1, orders 0, fills 0, incomplete",
            "polling, None None: the exchange announced that it ends the connection",
            "live 3 as 2, orders 0, fills 0, incomplete",
            "ended",
        ]
    );
}

// The store takes three fills of a page that does not reach back to the log,
// and refuses the next. The read after it finds those three in the log, which
// says nothing of what the log held before that page.
#[tokio::test(start_paused = true)]
async fn a_gap_stays_where_the_store_refuses_a_fill_of_the_page_that_showed_it() {
    let (_tempdir, store, _) = sqlite();
    let journal = Faulty::refusing(&store, AccountEventKind::Fill, 3).kept_in_memory();
    let exchange =
        Exchange::new(Vec::new()).opening([Opening::Opens(Duration::ZERO), Opening::Opens(SECOND)]);
    let script = async {
        sleep(SECOND).await;
        exchange.end_stream(StreamEnd::Shutdown);
        exchange.asked_times("stream", 2).await;
        let id = exchange.rests("somebody-elses", "1.001");
        for _ in 0..1_001 {
            exchange.fills(&id, "0.001", "9000");
        }
    };
    let cfg = config(seconds(60), 2);
    let (ran, ()) = tokio::join!(run_on(&store, &journal, &exchange, &cfg, holds()), script);
    ran.expect("the run");
    assert_eq!(
        feeds(&journal),
        [
            "live 1 as 0, orders 0, fills 0, complete",
            "polling, None None: the exchange announced that it ends the connection",
            "polling, None None: the store did not take what it brought: storage unavailable: \
             the store is away",
            "live 2 as 2, orders 0, fills 997, incomplete",
            "ended",
        ]
    );
}

// The order journal holds the end of the entry, so that no poll asks for it,
// and the account log was still to take its fills as the run was killed.
#[tokio::test(start_paused = true)]
async fn the_first_poll_of_a_resumed_run_reads_the_fills_its_log_lacks() {
    let (_tempdir, store, anchor) = sqlite();
    let decided = bar(anchor, 3);
    let entry = sent_as(SpotOrderLeg::Entry, &decided);
    let cfg = config(seconds(5), 4);
    store
        .create_run(&stopped(&cfg, &decided), &cfg.identity)
        .expect("the run");
    let exchange = Exchange::new(Vec::new()).opening((0..100).map(|_| Opening::Fails(broke_off())));
    let id = exchange.takes(&entry, Side::Buy, "100");
    let mut sent = asked_for(&store, Some(RUN), Side::Buy, &entry, seconds(60));
    answered(&store, &mut sent, &exchange.order(&id));

    run(&store, &exchange, &cfg, holds())
        .await
        .expect("the run");
    assert_eq!(
        fills(&store),
        [
            "query BUY 0.004 at 10000 of 100",
            "query BUY 0.006 at 10001 of 100",
        ]
    );
    // Read as the run started, for the fees of the entry its position
    // lacked and then beside that position; and once more by the first poll,
    // since nothing was made after it.
    let read: Vec<Duration> = exchange
        .asked()
        .into_iter()
        .filter(|(_, asked)| asked == "trades")
        .map(|(at, _)| at)
        .collect();
    assert_eq!(read, [0, 0, 5].map(seconds));
}

#[tokio::test(start_paused = true)]
async fn a_run_waits_so_long_for_a_stream_that_does_not_open_and_then_trades_without() {
    let (_tempdir, store, anchor) = sqlite();
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]).opening([Opening::Hangs]);
    run(&store, &exchange, &config(SECOND, 1), enters())
        .await
        .expect("the run");
    let (at, _) = exchange
        .asked()
        .into_iter()
        .find(|(_, asked)| asked.starts_with("order"))
        .expect("an order");
    assert_eq!(at, seconds(15));
    // Nothing was ever up, and nothing was lost.
    assert_eq!(feeds(&store), [""; 0]);
    assert_eq!(fills(&store).len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_run_asked_to_stop_as_its_stream_opens_stops_at_once() {
    let (_tempdir, store, anchor) = sqlite();
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]).opening([Opening::Hangs]);
    let interrupts = Interrupts::new();
    let signed = SignedConnectors {
        trading: &exchange,
        account: &exchange,
    };
    let engine =
        LiveTradeEngine::new(&exchange, &store, &store, Some(signed)).with_interrupts(&interrupts);
    let cfg = config(SECOND, 1);
    let mut strategy = enters();
    let stopping = async {
        sleep(SECOND).await;
        interrupts.interrupt();
    };
    let started = Instant::now();
    let running = bounded(engine.run_with_strategy(&cfg, &mut strategy));
    let (ran, ()) = tokio::join!(running, stopping);
    assert_eq!(ran.expect("the run").submitted_orders, 0);
    assert_eq!(started.elapsed(), SECOND);
    assert_eq!(state(&store).status, RunStatus::Stopped);
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "the run had not ended after a day")]
async fn a_run_that_never_ends_fails_its_test_and_does_not_hang_it() {
    bounded(std::future::pending::<()>()).await;
}

#[tokio::test(start_paused = true)]
async fn an_order_of_another_run_or_one_the_exchange_does_not_know_is_not_asked_for_again() {
    let (_tempdir, store, _) = sqlite();
    let exchange = Exchange::new(Vec::new()).opening((0..100).map(|_| Opening::Fails(broke_off())));
    let id = exchange.rests("another-runs", "1.0");
    let orders = OrderJournal::new(&store);
    let mut theirs = orders
        .request(subject(Some("run-2"), Side::Buy, "LIMIT", "another-runs"))
        .await
        .expect("a request");
    orders
        .report(&mut theirs, &exchange.order(&id), TransitionSource::Answer)
        .await
        .expect("an answer");
    exchange.fills(&id, "1.0", "9000");
    // Requested an hour ago, and never taken.
    let (_, mut never) = quantforge::OrderLifecycle::requested(
        subject(None, Side::Buy, "LIMIT", "never-taken"),
        now_utc_ms() - 3_600_000,
    );
    never.recorded_at_ms = now_utc_ms() - 3_600_000;
    store.append_order_transition(&never).expect("a row");

    run(&store, &exchange, &config(seconds(5), 10), holds())
        .await
        .expect("the run");
    assert_eq!(
        moves(&store, "another-runs"),
        ["PENDING_NEW 0 request", "NEW 0 answer"]
    );
    // Asked for as the run was compared with the exchange, and by the first
    // of the ten looks of what follows its account.
    assert_eq!(exchange.times_asked("query"), 2);
    assert_eq!(exchange.times_asked("query never-taken"), 2);
    assert_eq!(exchange.times_asked("open orders"), 2);
}

#[tokio::test(start_paused = true)]
async fn a_run_on_an_exchange_that_pushes_nothing_asks_for_its_open_orders_once_and_logs_no_fill() {
    let (_tempdir, store, anchor) = sqlite();
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]).without_streams();
    run(&store, &exchange, &config(SECOND, 3), enters())
        .await
        .expect("the run");
    let asked: Vec<String> = exchange
        .asked()
        .into_iter()
        .map(|(_, asked)| asked)
        .collect();
    // Compared as it started, before its bars were asked for, and by nothing
    // since: no stream of its account can break off.
    let (first, rest) = asked.split_first().expect("a request");
    assert_eq!(first, "open orders");
    assert!(
        rest.iter()
            .all(|asked| asked == "klines" || asked.starts_with("order")),
        "{asked:?}"
    );
    assert_eq!(fills(&store), [""; 0]);
    assert_eq!(balances(&store), [""; 0]);
    assert_eq!(feeds(&store), [""; 0]);
}
