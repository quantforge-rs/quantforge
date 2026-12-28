//! A new order on its way keeps its place: no entry takes it, whatever the
//! answers to others report, until its own answer comes or its caller gives
//! it up.

use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::*;

/// Binance as it counts one account's new orders of ten seconds: it takes an
/// order when it is let answer, and states the count in that answer.
struct Exchange {
    placed: Mutex<u32>,
    /// A permit for each order that arrived.
    arrived: Semaphore,
    /// A permit for each order to answer, on the USDⓈ-M line and on COIN-M's.
    answers: [Semaphore; 2],
}

impl Exchange {
    /// Serves both lines of the account, for which another process placed
    /// `placed`, and returns them with the clock they are timed by.
    async fn serve(placed: u32) -> (Arc<Self>, Transport, Transport, Arc<Paused>) {
        let exchange = Arc::new(Self {
            placed: Mutex::new(placed),
            arrived: Semaphore::new(0),
            answers: [Semaphore::new(0), Semaphore::new(0)],
        });
        let served = exchange.clone();
        let router = Router::new().fallback(move |request: Incoming| {
            let exchange = served.clone();
            async move { respond(exchange.answer(request.uri().path()).await) }
        });
        let (mut linear, mut inverse, paused) = both_at(&listen(router).await);
        linear.confirm(&account());
        inverse.confirm(&account());
        (exchange, linear, inverse, paused)
    }

    async fn answer(&self, path: &str) -> Answer {
        if path.ends_with("/time") {
            return Answer::json(json!({ "serverTime": SERVER_MS }));
        }
        self.arrived.add_permits(1);
        let line = &self.answers[usize::from(path.starts_with("/dapi"))];
        line.acquire().await.expect("a permit").forget();
        let mut placed = self.placed.lock().expect("the count");
        *placed += 1;
        ok().with(ORDERS_10S, &placed.to_string())
    }

    async fn arrival(&self) {
        timeout(Duration::from_secs(10), self.arrived.acquire())
            .await
            .expect("an order within ten seconds")
            .expect("its permit")
            .forget();
    }
}

/// Records that Binance reported `placed`, in ten seconds and in a minute.
fn state(transport: &Transport, placed: [Option<u32>; 2]) {
    transport.with_budget(|budget, now| {
        budget.record_placed(now, now.steady_ms, &transport.accounts, &placed);
    });
}

// Two places are left for entries when five go at once: none of them is
// answered before three were refused.
#[tokio::test]
async fn entries_sent_at_once_see_each_other_before_any_is_answered() {
    let (exchange, linear, inverse, _) = Exchange::serve(0).await;
    state(&linear, [None, Some(958)]);
    let mut sent = JoinSet::new();
    for transport in [&linear, &inverse, &linear, &inverse, &linear] {
        let transport = transport.clone();
        sent.spawn(async move { transport.send(entry("fapi/v1/order")).await });
    }
    for _ in 0..3 {
        let refused = timeout(Duration::from_secs(10), sent.join_next())
            .await
            .expect("a refusal while the others are out")
            .expect("an entry")
            .expect("its task")
            .expect_err("no place left");
        assert_eq!(refused.kind(), ExchangeErrorKind::RateLimited);
    }
    exchange.answers[0].add_permits(2);
    while let Some(answered) = sent.join_next().await {
        answered.expect("its task").expect("an entry");
    }
    assert_eq!(*exchange.placed.lock().expect("the count"), 2);
}

// Its turn may come before another takes the last place.
#[tokio::test]
async fn an_entry_that_is_not_let_go_as_it_is_counted_takes_no_place() {
    let (_, linear, _, _) = Exchange::serve(0).await;
    state(&linear, [Some(240), None]);
    let turn = linear.turn(Effect::Order, Lane::Ordinary);
    assert!(linear.count_order(turn).is_none());
    let one_more = linear.send(entry("fapi/v1/order")).await;
    let error = one_more.expect_err("no place left").to_string();
    assert!(error.contains("placed 240 of the 300"), "{error}");
}

// Another process placed 238. Whichever entry Binance takes first, its
// answer to that one shows one fewer than there are.
#[tokio::test]
async fn an_entry_on_its_way_keeps_its_place_as_an_answer_shows_another_process_orders() {
    for taken in [[0, 1], [1, 0]] {
        let (exchange, linear, inverse, _) = Exchange::serve(238).await;
        let mut sent = Vec::new();
        for (line, path) in [(&linear, "fapi/v1/order"), (&inverse, "dapi/v1/order")] {
            let line = line.clone();
            sent.push(tokio::spawn(async move { line.send(entry(path)).await }));
            exchange.arrival().await;
        }
        for line in taken {
            exchange.answers[line].add_permits(1);
            let answered = (&mut sent[line]).await.expect("its task");
            answered.expect("an entry");
            let one_more = linear.send(entry("fapi/v1/order")).await;
            let error = one_more.expect_err("no place left").to_string();
            assert!(error.contains("placed 240 of the 300"), "{error}");
        }
    }
}

// Binance may take it all the same, whatever it reports next.
#[tokio::test]
async fn an_entry_whose_caller_gives_up_counts_until_its_window_ends() {
    let (exchange, linear, inverse, paused) = Exchange::serve(0).await;
    let given_up = tokio::spawn({
        let linear = linear.clone();
        async move { linear.send(entry("fapi/v1/order")).await }
    });
    exchange.arrival().await;
    given_up.abort();
    assert!(given_up.await.expect_err("given up").is_cancelled());
    state(&linear, [Some(239), None]);
    let one_more = inverse.send(entry("dapi/v1/order")).await;
    let error = one_more.expect_err("no place left").to_string();
    assert!(error.contains("placed 240 of the 300"), "{error}");

    paused.sleep(10_000).await;
    state(&linear, [Some(239), None]);
    exchange.answers[1].add_permits(1);
    let one_more = inverse.send(entry("dapi/v1/order")).await;
    one_more.expect("the last place of the next ten seconds");
}
