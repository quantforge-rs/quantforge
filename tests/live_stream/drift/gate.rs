//! What keeps an order back: a run that comes to be due a comparison with
//! its exchange as it sizes an order, or while the store takes the order's
//! request, makes that comparison first, and then sizes the order again.
//!
//! Each run enters on the third bar and decides to sell on the fourth, which
//! closes thirty seconds on. From twelve seconds on the exchange takes three
//! to say what the account has free, so an exit is sized from second 30 to
//! second 33.

use super::*;

/// The bar the run enters on, and the one it decides to sell on.
fn two_bars(anchor: TimestampMs) -> Exchange {
    Exchange::new(vec![
        (Duration::ZERO, bar(anchor, 3)),
        (seconds(30), bar(anchor, 4)),
    ])
}

fn enters_and_leaves() -> OnBars {
    OnBars::new([3], [4])
}

/// When each order was sent, by its client ID.
fn sent(exchange: &Exchange) -> Vec<(Duration, String)> {
    let asked = exchange.asked().into_iter();
    asked
        .filter_map(|(at, asked)| Some((at, asked.strip_prefix("order ")?.to_string())))
        .collect()
}

// `trade close` sells what the run holds, a second into the run sizing its
// own exit. The stream says so before the balance comes back, and the exit
// is not sent: the account holds more than the run, so the exchange would
// have sold as much again.
async fn a_close_made_as_the_run_sizes_its_exit_keeps_the_exit_back_and_halts_it<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    closed_as_the_exit_is_sized(store, anchor, Duration::ZERO).await;
}

// The stream says so at the very moment the balance comes back.
async fn a_close_told_of_as_the_exit_is_about_to_go_keeps_it_back_too<
    S: CandleStore + RunJournalStore,
>(
    store: &S,
    anchor: TimestampMs,
) {
    closed_as_the_exit_is_sized(store, anchor, seconds(2)).await;
}

/// Has a close sell 0.009 BTC of the run's at second 31, which the stream
/// brings `pushed_after` it happened.
async fn closed_as_the_exit_is_sized<S: CandleStore + RunJournalStore>(
    store: &S,
    anchor: TimestampMs,
    pushed_after: Duration,
) {
    let entry = sent_as(SpotOrderLeg::Entry, &bar(anchor, 3));
    let close = sent_as(SpotOrderLeg::Close, &bar(anchor, 3));
    let exchange = two_bars(anchor).pushing_after(pushed_after);
    exchange.holds_base("5");
    let script = async {
        sleep(seconds(12)).await;
        exchange.answers_balances_after(seconds(3));
        sleep(seconds(19)).await;
        asked_for(store, Some(RUN), Side::Sell, &close, Duration::ZERO);
        exchange.sells(&close, "0.009");
    };
    let cfg = config(seconds(30), 4);
    let running = start(store, &exchange, &cfg, enters_and_leaves());
    let (ran, ()) = tokio::join!(running, script);
    let halted = ran.halted_after(&["start", "bar", "bar", "bar", "bar"]);
    assert!(
        halted.contains(&format!(
            "this process did not send SELL order {close} (venue order 101)"
        )),
        "{halted}"
    );
    assert_eq!(sent(&exchange), [(Duration::ZERO, entry)]);
    // The bar it decided on is not done with, and what the close sold is
    // recorded.
    let halt = state(store);
    assert_eq!(halt.position, PositionState::flat());
    let decided = Some(bar(anchor, 3).open_time_ms);
    assert_eq!(halt.last_processed_open_time_ms, decided);
    assert_eq!(closed_trades(store).len(), 1);
    assert_eq!(order_events(store).len(), 2);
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

// The stream is back a second into the run sizing its exit. The run is
// compared before the exit goes: it halts over an order somebody placed
// meanwhile, and otherwise sizes the exit again and sends it once.
#[tokio::test(start_paused = true)]
async fn a_stream_that_is_back_as_the_run_sizes_its_exit_has_it_compared_before_the_exit() {
    for amiss in [true, false] {
        let (_tempdir, store, anchor) = sqlite();
        let (entry, exit) = (
            sent_as(SpotOrderLeg::Entry, &bar(anchor, 3)),
            sent_as(SpotOrderLeg::Exit, &bar(anchor, 4)),
        );
        // Up at second 28, and caught up three later.
        let exchange =
            two_bars(anchor).opening([Opening::Opens(Duration::ZERO), Opening::Opens(seconds(16))]);
        let script = async {
            sleep(seconds(12)).await;
            exchange.answers_balances_after(seconds(3));
            exchange.end_stream(StreamEnd::Shutdown);
            exchange.asked_times("stream", 2).await;
            if amiss {
                exchange.rests("web_1", "0.7");
            }
        };
        let cfg = config(seconds(30), 2);
        let running = start(&store, &exchange, &cfg, enters_and_leaves());
        let (ran, ()) = tokio::join!(running, script);
        let entered = (Duration::ZERO, entry);
        if amiss {
            ran.halted_after(&["start", "bar", "bar", "bar", "bar"]);
            assert_eq!(sent(&exchange), [entered]);
            assert_eq!(state(&store).position.qty, decimal("0.00999"));
            assert_eq!(
                compared(&store),
                [
                    "start, holding 0",
                    "reconnect, holding 0.00999\norder_unknown halt: BUY order web_1 (venue order \
                     101) is open at the exchange, and the order journal does not hold it",
                ]
            );
        } else {
            assert_eq!(ran.went_on(), (2, 2));
            // Compared from second 33 to 36, and sized again after it.
            assert_eq!(sent(&exchange), [entered, (seconds(39), exit)]);
            assert_eq!(state(&store).position, PositionState::flat());
            assert_eq!(closed_trades(&store).len(), 1);
            assert_eq!(
                compared(&store),
                ["start, holding 0", "reconnect, holding 0.00999"]
            );
        }
    }
}

// The store takes the exit's request at its second try, and the stream is
// back by then. The row stands for an order that was never sent, as the
// comparison finds and says, and the exit goes after it, once.
#[tokio::test(start_paused = true)]
async fn an_exit_whose_request_the_store_took_late_waits_for_the_comparison_due_by_then() {
    let (_tempdir, store, anchor) = sqlite();
    let (entry, exit) = (
        sent_as(SpotOrderLeg::Entry, &bar(anchor, 3)),
        sent_as(SpotOrderLeg::Exit, &bar(anchor, 4)),
    );
    let back = Duration::from_millis(18_500);
    let exchange = two_bars(anchor).opening([Opening::Opens(Duration::ZERO), Opening::Opens(back)]);
    let script = async {
        sleep(seconds(12)).await;
        exchange.end_stream(StreamEnd::Shutdown);
    };
    // The entry's request and its answer, and then the exit's request.
    let journal = Faulty::refusing_a_move(&store, 2);
    let cfg = config(seconds(30), 2);
    let running = start_on(&store, &journal, &exchange, &cfg, enters_and_leaves());
    let (ran, ()) = tokio::join!(running, script);
    assert_eq!(ran.went_on(), (2, 2));
    assert_eq!(
        compared(&store),
        [
            "start, holding 0".to_string(),
            format!(
                "reconnect, holding 0.00999\norder_missing note: the exchange knows no SELL order \
                 {exit}, requested at {}: it was never placed",
                requested_at(&store, &exit)
            ),
        ]
    );
    // Sent once, and after the last thing the comparison asks for.
    let asked = exchange.asked();
    let last = |what: &str| asked.iter().rposition(|(_, asked)| asked.starts_with(what));
    assert!(
        last(&format!("order {exit}")) > last("open orders"),
        "{asked:?}"
    );
    // The run knows that it never sent the first one, and waits for no
    // exchange to list it.
    assert_eq!(
        sent(&exchange),
        [(Duration::ZERO, entry), (seconds(31), exit.clone())]
    );
    assert_eq!(
        moves(&store, &exit).last().map(String::as_str),
        Some("FILLED 0.009 answer")
    );
    assert_eq!(state(&store).position, PositionState::flat());
    assert_eq!(closed_trades(&store).len(), 1);
}

/// Runs `cfg` until it ends, with an operator's interrupt at `asked_at`
/// beside it, and answers what its strategy was asked.
async fn stopped_at(
    store: &SqliteStore,
    exchange: &Exchange,
    cfg: &LiveTradeConfig,
    mut strategy: OnBars,
    asked_at: Duration,
) -> Ran {
    let interrupts = Interrupts::new();
    let signed = SignedConnectors {
        trading: exchange,
        account: exchange,
    };
    let engine =
        LiveTradeEngine::new(exchange, store, store, Some(signed)).with_interrupts(&interrupts);
    let stopping = async {
        sleep(asked_at).await;
        interrupts.interrupt();
    };
    let running = bounded(engine.run_with_strategy(cfg, &mut strategy));
    let (ended, ()) = tokio::join!(running, stopping);
    Ran {
        ended,
        asked: strategy.asked,
    }
}

// The operator stops the run while its exit is held back: as it is sized,
// before the comparison, or as the comparison asks for the balance, which it
// does from second 33 to 36. Nothing is sent, so the bar it decided on is not
// done with, and the next start decides on it again.
#[tokio::test(start_paused = true)]
async fn a_run_stopped_as_its_exit_is_held_back_leaves_the_bar_to_the_next_start() {
    let before = vec!["start, holding 0"];
    let during = vec!["start, holding 0", "reconnect, holding 0.00999"];
    for (asked_at, ended_at, made) in [(32, 33, before), (34, 36, during)] {
        let (_tempdir, store, anchor) = sqlite();
        let exchange =
            two_bars(anchor).opening([Opening::Opens(Duration::ZERO), Opening::Opens(seconds(16))]);
        let script = async {
            sleep(seconds(12)).await;
            exchange.answers_balances_after(seconds(3));
            exchange.end_stream(StreamEnd::Shutdown);
        };
        let started = Instant::now();
        let cfg = config(seconds(30), 4);
        let asked_at = seconds(asked_at);
        let running = stopped_at(&store, &exchange, &cfg, enters_and_leaves(), asked_at);
        let (ran, ()) = tokio::join!(running, script);
        assert_eq!(started.elapsed(), seconds(ended_at));
        assert_eq!(
            ran.asked,
            ["start", "bar", "bar", "bar", "bar", "finish"],
            "the bar it decided on, and none after it"
        );
        assert_eq!(ran.went_on(), (1, 1));
        let left = state(&store);
        assert_eq!(left.status, RunStatus::Stopped);
        assert_eq!(left.position.qty, decimal("0.00999"));
        let decided = Some(bar(anchor, 3).open_time_ms);
        assert_eq!(left.last_processed_open_time_ms, decided);
        assert_eq!(compared(&store), made);

        let ran = start(&store, &exchange, &config(SECOND, 1), enters_and_leaves()).await;
        assert_eq!(ran.went_on(), (1, 1));
        assert_eq!(state(&store).position, PositionState::flat());
        assert_eq!(exchange.times_asked("order "), 2);
        assert_eq!(last_compared(&store), "start, holding 0.00999");
    }
}

// The stop comes as a run that starts asks what the account has free, once
// it has taken its entry: nothing cuts the request short. What the
// comparison came to is recorded, and the strategy is asked nothing.
#[tokio::test(start_paused = true)]
async fn a_run_stopped_as_it_is_compared_keeps_what_that_came_to_and_starts_no_strategy() {
    let (_tempdir, store, anchor) = sqlite();
    let entry = sent_as(SpotOrderLeg::Entry, &bar(anchor, 3));
    let cfg = config(SECOND, 1);
    killed_flat(&store, &cfg, anchor);
    asked_for(&store, Some(RUN), Side::Buy, &entry, seconds(60));
    let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))]);
    exchange.takes(&entry, Side::Buy, "100");
    exchange.answers_balances_after(seconds(3));
    let started = Instant::now();
    let ran = stopped_at(&store, &exchange, &cfg, enters(), SECOND).await;
    assert_eq!(started.elapsed(), seconds(3));
    assert_eq!(ran.asked, [""; 0]);
    assert_eq!(ran.went_on(), (0, 0));
    let left = state(&store);
    assert_eq!(left.status, RunStatus::Stopped);
    assert_eq!(left.position.qty, decimal("0.00999"));
    assert_eq!(
        compared(&store),
        [format!(
            "start, holding 0.00999\norder_missing adopt: BUY order {entry} (venue order 100) \
             executed 0.010 BTC, which the run's position lacked"
        )]
    );

    let ran = start(&store, &exchange, &cfg, enters()).await;
    assert_eq!(ran.went_on(), (1, 0));
    assert_eq!(last_compared(&store), "start, holding 0.00999");
    assert_eq!(exchange.times_asked("order "), 0, "an order was sent");
}

// The same of the entry a new run makes on the last bar it is warmed up on:
// its first connection fails, and the next one is up while it reads the
// rules for that entry. Stopped there, it has decided on no bar yet.
#[tokio::test(start_paused = true)]
async fn an_entry_on_the_last_bar_of_the_warm_up_waits_for_the_comparison_as_any_order_does() {
    for stopped in [true, false] {
        let (_tempdir, store, anchor) = sqlite();
        let cfg = LiveTradeConfig {
            bootstrap_enter: true,
            ..config(SECOND, 1)
        };
        let exchange = Exchange::new(Vec::new()).opening([Opening::Fails(broke_off())]);
        // As the run starts, and again for its entry, from second 10 on.
        exchange.answers_rules_after(seconds(10));
        let enters = || OnBars::new([2], []);
        if stopped {
            let ran = stopped_at(&store, &exchange, &cfg, enters(), seconds(15)).await;
            assert_eq!(ran.asked, ["start", "bar", "bar", "finish"]);
            assert_eq!(ran.went_on(), (0, 0));
            assert_eq!(exchange.times_asked("order "), 0, "an order was sent");
            let left = state(&store);
            assert_eq!(left.status, RunStatus::Stopped);
            assert_eq!(left.last_processed_open_time_ms, None);
            assert_eq!(compared(&store), ["start, holding 0"]);
        }
        let ran = start(&store, &exchange, &cfg, enters()).await;
        assert_eq!(ran.went_on(), (0, 1));
        assert_eq!(exchange.times_asked("order "), 1);
        let held = state(&store);
        assert_eq!(held.position.qty, decimal("0.00999"));
        let decided = Some(bar(anchor, 2).open_time_ms);
        assert_eq!(held.last_processed_open_time_ms, decided);
        let trigger = if stopped { "start" } else { "reconnect" };
        assert_eq!(
            compared(&store),
            [
                "start, holding 0".to_string(),
                format!("{trigger}, holding 0")
            ],
            "stopped: {stopped}"
        );
    }
}

// The run is compared, and then waits for its stream, up five seconds later.
// `trade close` sells what it holds meanwhile, which the stream's first read
// back finds: the run is compared again before its strategy is told what it
// holds. Asked to stop while it leaves the close the time to record its
// sell, it has asked its strategy nothing either, and the next start takes
// the sell.
#[tokio::test(start_paused = true)]
async fn a_close_made_as_the_run_waits_for_its_stream_is_taken_before_its_strategy_starts() {
    for stopped in [false, true] {
        let (_tempdir, store, anchor) = sqlite();
        let close = sent_as(SpotOrderLeg::Close, &bar(anchor, 3));
        let exchange = Exchange::new(vec![(Duration::ZERO, bar(anchor, 3))])
            .opening([Opening::Opens(Duration::ZERO), Opening::Opens(seconds(5))]);
        killed_holding(&store, &exchange).await;
        let script = async {
            sleep(SECOND).await;
            asked_for_just_now(&store, Side::Sell, &close);
            exchange.sells(&close, "0.009");
        };
        let cfg = config(SECOND, 1);
        let started = Instant::now();
        if stopped {
            let running = stopped_at(&store, &exchange, &cfg, holds(), seconds(7));
            let (ran, ()) = tokio::join!(running, script);
            assert_eq!(started.elapsed(), seconds(7));
            assert_eq!(ran.asked, [""; 0]);
            assert_eq!(ran.went_on(), (0, 0));
            let left = state(&store);
            assert_eq!(left.status, RunStatus::Stopped);
            assert_eq!(left.position.qty, decimal("0.00999"));
            assert_eq!(last_compared(&store), "start, holding 0.00999");
            let ran = start(&store, &exchange, &cfg, holds()).await;
            assert_eq!(ran.went_on(), (0, 0));
        } else {
            let running = start(&store, &exchange, &cfg, holds());
            let (ran, ()) = tokio::join!(running, script);
            let halted = ran.halted();
            assert!(
                halted.contains(&format!(
                    "this process did not send SELL order {close} (venue order 101)"
                )),
                "{halted}"
            );
            assert!(last_compared(&store).starts_with("execution, holding 0\n"));
        }
        assert_eq!(state(&store).position, PositionState::flat());
        assert_eq!(closed_trades(&store).len(), 1, "stopped: {stopped}");
        assert_eq!(exchange.times_asked("order "), 1, "the entry alone");
    }
}

on_each_store!(
    a_close_made_as_the_run_sizes_its_exit_keeps_the_exit_back_and_halts_it,
    a_close_told_of_as_the_exit_is_about_to_go_keeps_it_back_too,
);
