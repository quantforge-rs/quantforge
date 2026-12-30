//! The engines on the source, as they are: a sync that starts with an empty
//! store, catches up days of bars over the server's history and then tails
//! its stream; one whose server goes away for bars on end, and which takes
//! the market up when it is back, with every bar stored once and none left
//! out; and a live run, whose bars are the server's and whose rules are
//! its exchange's.

use std::sync::Arc;

use super::*;
use crate::ports::RunJournalStore;
use crate::sdk::double::OnBars;
use crate::{
    DataSyncConfig, DataSyncEngine, ExecutionMode, LiveTradeConfig, LiveTradeEngine, RunIdentity,
    RunStrategy, SyncTransport, now_utc_ms, validate_candles,
};

/// A sync of the market by its stream, from [`T`] through the bar of
/// minute `last`.
fn following(last: i64) -> DataSyncConfig {
    DataSyncConfig {
        market: market(),
        start_time_ms: Some(T),
        end_time_ms: Some(T + last * MINUTE),
        batch_limit: 1_000,
        follow: true,
        // A sync by the stream reads the pages only to catch up.
        poll_interval: Duration::from_secs(3_600),
        max_loops: None,
        transport: SyncTransport::Stream,
    }
}

/// The minute of the newest bar `store` holds of the market.
fn newest(store: &SqliteStore) -> Option<i64> {
    let newest = store.max_open_time_ms(&market()).expect("the newest bar");
    newest.map(|open_time_ms| (open_time_ms - T) / MINUTE)
}

/// Holds `local` to `server`'s store: every bar the server holds, digit
/// for digit, none left out and none twice, each written once.
fn assert_the_same(local: &SqliteStore, server: &Server, written: usize) {
    let stored = held(local, &market());
    assert_eq!(texts(&stored), texts(&server.held()));
    let report = validate_candles(&market(), &stored);
    assert!(report.is_ok(), "{:?}", report.issues);
    assert_eq!(written, stored.len(), "each bar is written once");
}

#[tokio::test]
async fn a_sync_with_an_empty_store_catches_up_days_of_bars_over_the_history_and_then_tails_the_stream()
 {
    // Three days and a bit, of which a server packs three windows.
    const STORED: i64 = 3 * 1_440 + 37;
    const LAST: i64 = STORED + 5;
    let server = Server::start().await;
    server.hold(0..STORED);
    assert_eq!(server.pack(), 3);
    let source = server.source().await;
    let (_dir, local) = store();

    let cfg = following(LAST);
    let engine = DataSyncEngine::new(&source, &local);
    let closing = async {
        until("caught-up store", || newest(&local) == Some(STORED - 1)).await;
        until("session", || server.live.sessions() == 1).await;
        // From here on only the stream brings a bar: each is closed once
        // the store has the one before it.
        for minute in STORED..=LAST {
            server.close([minute]);
            until("bar from the stream", || newest(&local) == Some(minute)).await;
        }
    };
    let (summary, ()) = within("end of the sync", async {
        tokio::join!(engine.run(&cfg), closing)
    })
    .await;

    let summary = summary.expect("a sync");
    assert_eq!(
        (summary.first_synced_open_time_ms, summary.last_open_time_ms),
        (Some(T), Some(T + LAST * MINUTE))
    );
    assert_eq!(
        held(&local, &market()).len(),
        usize::try_from(LAST + 1).expect("a count")
    );
    assert_the_same(&local, &server, summary.written);
}

#[tokio::test]
async fn a_sync_takes_its_market_up_after_its_server_was_away_for_bars_on_end() {
    const LAST: i64 = 20;
    let mut server = Server::start().await;
    server.hold(0..=10);
    let source = server.source().await;
    let (_dir, local) = store();

    let cfg = following(LAST);
    let engine = DataSyncEngine::new(&source, &local);
    let outage = async {
        until("caught-up store", || newest(&local) == Some(10)).await;
        until("session", || server.live.sessions() == 1).await;
        server.close([11]);
        until("bar from the stream", || newest(&local) == Some(11)).await;

        // Three bars close while nothing answers at the server's address:
        // it stores them as it comes back, as its ingester catches up.
        server.stop().await;
        server.hold(12..=14);
        server.start_again().await;

        // The sync waits, reads what closed from the history, and follows
        // a new session.
        until("bars of the outage", || newest(&local) == Some(14)).await;
        until("session", || server.live.sessions() == 1).await;
        for minute in 15..=LAST {
            server.close([minute]);
            until("bar from the stream", || newest(&local) == Some(minute)).await;
        }
    };
    let (summary, ()) = within("end of the sync", async {
        tokio::join!(engine.run(&cfg), outage)
    })
    .await;

    let summary = summary.expect("a sync");
    assert_eq!(summary.last_open_time_ms, Some(T + LAST * MINUTE));
    assert_the_same(&local, &server, summary.written);
}

#[tokio::test]
async fn a_sync_that_is_not_left_to_itself_ends_on_a_server_that_breaks_the_order_of_its_bars() {
    use crate::net::client::tests::{heard, say, streaming, welcomed};
    use axum::extract::ws::WebSocket;

    let market = market();
    let session = move |mut socket: WebSocket| {
        let market = market.clone();
        async move {
            welcomed(&mut socket).await;
            heard(&mut socket).await.expect("a subscribe");
            say(&mut socket, &bar_frame(&market, 1)).await;
            say(&mut socket, &bar_frame(&market, 0)).await;
            while heard(&mut socket).await.is_some() {}
        }
    };
    // A server that holds nothing in its history, and sends its bars the
    // wrong way round.
    let history = axum::Router::new()
        .route(
            "/v1/candles",
            axum::routing::get(
                |axum::extract::Query(query): axum::extract::Query<
                    crate::protocol::segments::CandleRangeQuery,
                >| async move { axum::Json(answer(&query, Vec::new(), &[])) },
            ),
        )
        .route(
            "/v1/markets",
            axum::routing::get(|| async {
                axum::Json(crate::protocol::segments::MarketIndex {
                    markets: Vec::new(),
                })
            }),
        );
    let (source, _) = source_at(streaming(history, session)).await;
    let (_dir, local) = store();

    let cfg = following(10);
    let ended = within(
        "end of the sync",
        DataSyncEngine::new(&source, &local).run(&cfg),
    )
    .await;

    let failure = ended.expect_err("a broken order");
    assert!(
        failure
            .to_string()
            .contains("a market's bars come in the order they opened, each once"),
        "{failure}"
    );
    // The bar that came in order is stored, and the one after it is not.
    assert_eq!(minutes(&held(&local, &cfg.market)), [1]);
}

#[tokio::test]
async fn a_live_run_reads_its_bars_from_a_server_and_its_rules_from_its_exchange() {
    let server = Server::start().await;
    server.hold(0..=29);
    let venue = Arc::new(Venue {
        line: EXCHANGE,
        production: false,
    });
    let source = server.source().await.beside(venue).expect("paired");
    let (_dir, local) = store();
    RunJournalStore::init(&local).expect("a journal");

    // A warm-up that reaches back to the bars the server holds.
    let minutes_since = usize::try_from((now_utc_ms() - T) / MINUTE).expect("a past start");
    let cfg = LiveTradeConfig {
        market: market(),
        strategy: RunStrategy::python_bundle(
            "strategy.py:Strategy",
            &format!("sha256:{}", "ab".repeat(32)),
            serde_json::Map::new(),
        ),
        execution_mode: ExecutionMode::DryRun,
        identity: RunIdentity::recorded(None, None),
        quote_order_qty: Decimal::from(100),
        poll_interval: Duration::from_millis(1),
        bootstrap_bars: minutes_since + 10,
        bootstrap_enter: true,
        batch_limit: 1_000,
        run_id: Some("run-remote".to_string()),
        max_loops: Some(1),
    };
    let engine = LiveTradeEngine::new(&source, &local, &local, None);

    // Long on the last of the thirty bars it is warmed up on: entered as
    // the run starts, at that bar's close, sized by the exchange's rules.
    let mut enters = OnBars::new([30], []);
    let started = within(
        "end of the run",
        engine.run_with_strategy(&cfg, &mut enters),
    )
    .await
    .expect("a run");
    assert_eq!(started.submitted_orders, 1);
    assert_eq!(started.last_processed_open_time_ms, Some(T + 29 * MINUTE));
    assert_eq!(texts(&held(&local, &market())), texts(&server.held()));
    let run = local
        .load_run_state("run-remote")
        .expect("a journal read")
        .expect("the run");
    assert!(run.position.is_open());
    // 100 of the quote asset at the bar's close of 129.5, down to the step.
    assert_eq!(run.position.qty, decimal("0.772"));

    // Three bars close: the run that takes it up decides on each, once.
    server.hold(30..=32);
    let mut holds = OnBars::new([], []);
    let resumed = within("end of the run", engine.run_with_strategy(&cfg, &mut holds))
        .await
        .expect("a resumed run");
    assert_eq!(resumed.processed_bars, 3);
    assert_eq!(resumed.submitted_orders, 0);
    assert_eq!(resumed.last_processed_open_time_ms, Some(T + 32 * MINUTE));
    assert_eq!(texts(&held(&local, &market())), texts(&server.held()));
}
