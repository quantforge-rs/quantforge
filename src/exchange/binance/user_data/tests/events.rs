//! What the stream says of the account, each event read exactly: an order's
//! report as the order it is, with the trade that moved it, the balances a
//! change left, and funds moved outside trading; and what is another
//! subscription's, or of no use to a run, passed over.

use serde_json::json;

use super::stand_in::{StandIn, play};
use super::*;
use crate::Symbol;

/// An `executionReport` of order 4293153, as Binance documents one, with
/// `changes` made to it.
fn report(changes: &[(&str, Value)]) -> Value {
    let mut report = json!({
        "e": "executionReport", "E": 1_499_405_658_658_i64, "s": "ETHBTC",
        "c": "mUvoqJxFIILMdfAW5iGSOW", "S": "BUY", "o": "LIMIT", "f": "GTC",
        "q": "1.00000000", "p": "0.10264410", "P": "0.00000000", "F": "0.00000000",
        "g": -1, "C": "", "x": "NEW", "X": "NEW", "r": "NONE", "i": 4_293_153,
        "l": "0.00000000", "z": "0.00000000", "L": "0.00000000", "n": "0", "N": null,
        "T": 1_499_405_658_657_i64, "t": -1, "I": 8_641_984, "w": true, "m": false,
        "M": false, "O": 1_499_405_658_657_i64, "Z": "0.00000000", "Y": "0.00000000",
        "Q": "0.00000000", "W": 1_499_405_658_657_i64, "V": "NONE"
    });
    for (name, value) in changes {
        report[*name] = value.clone();
    }
    report
}

fn order(update: UserDataUpdate) -> OrderUpdate {
    match update {
        UserDataUpdate::Event(UserDataEvent::Order(update)) => *update,
        other => panic!("an order's update, not {other:?}"),
    }
}

#[tokio::test]
async fn each_report_is_the_order_as_it_stands_with_the_trade_that_moved_it_all_text_exact() {
    let trade = |last: &str, filled: &str, quote: &str, id: i64, status: &str| {
        report(&[
            ("x", json!("TRADE")),
            ("X", json!(status)),
            ("l", json!(last)),
            ("z", json!(filled)),
            ("L", json!("0.10264410")),
            ("Y", json!("0.04105764")),
            ("Z", json!(quote)),
            ("n", json!("0.00040000")),
            ("N", json!("ETH")),
            ("t", json!(id)),
        ])
    };
    let new = report(&[]);
    let partial = trade(
        "0.40000000",
        "0.40000000",
        "0.04105764",
        17,
        "PARTIALLY_FILLED",
    );
    let filled = trade("0.60000000", "1.00000000", "0.10264410", 18, "FILLED");
    let events = [new, partial, filled];
    let stand_in = StandIn::start(vec![play({
        let events = events.clone();
        |mut session| async move {
            session.subscribe(0).await;
            for event in events {
                session.event(0, event).await;
            }
            session.gone().await;
        }
    })])
    .await;
    let mut stream = opened(&stand_in, FAST).await;

    let new = order(next(&mut stream).await.expect("a report"));
    assert_eq!(new.order.status, OrderStatus::New);
    assert_eq!(new.order.symbol, Symbol::new("ETHBTC").expect("a symbol"));
    assert_eq!(new.order.side, Side::Buy);
    assert_eq!(new.order.order_type, "LIMIT");
    assert_eq!(
        new.order.order_id.as_ref().map(VenueOrderId::as_str),
        Some("4293153")
    );
    assert_eq!(
        new.order.client_order_id.as_deref(),
        Some("mUvoqJxFIILMdfAW5iGSOW")
    );
    assert_eq!(new.order.transact_time_ms, Some(1_499_405_658_657));
    assert_eq!(
        new.order.executed_qty.map(|qty| qty.to_string()).as_deref(),
        Some("0.00000000")
    );
    // Nothing executed, so there is no price to report; and a market order's
    // quote amount is reported as zero on every other.
    assert_eq!(new.order.avg_price, None);
    assert_eq!(new.order.requested_quote_qty, None);
    assert_eq!(new.trade, None);
    assert_eq!(new.order.raw, events[0]);

    let partial = order(next(&mut stream).await.expect("a report"));
    assert_eq!(partial.order.status, OrderStatus::PartiallyFilled);
    // Its fills are told one at a time, never as a list that looks whole.
    assert_eq!(partial.order.fills, None);
    let trade = partial.trade.expect("a trade");
    assert_eq!(trade.trade_id.as_str(), "17");
    assert_eq!(trade.order_id.as_str(), "4293153");
    assert_eq!(trade.side, Side::Buy);
    assert_eq!(
        [trade.price, trade.qty, trade.quote_qty, trade.commission]
            .map(|amount| amount.to_string()),
        ["0.10264410", "0.40000000", "0.04105764", "0.00040000"]
    );
    assert_eq!(trade.commission_asset.as_deref(), Some("ETH"));
    assert_eq!(trade.time_ms, 1_499_405_658_657);

    let filled = order(next(&mut stream).await.expect("a report"));
    assert_eq!(filled.order.status, OrderStatus::Filled);
    assert_eq!(
        filled
            .order
            .cumulative_quote_qty
            .map(|qty| qty.to_string())
            .as_deref(),
        Some("0.10264410")
    );
    assert_eq!(
        filled.order.avg_price,
        Some("0.1026441".parse().expect("a decimal"))
    );
    drop(stream);
    stand_in.played().await;
}

#[test]
fn a_cancels_report_is_the_orders_own_and_a_status_no_mapping_knows_stays_unknown() {
    let read = |changes: &[(&str, Value)]| match read_event(0, Some(0), report(changes)) {
        Ok(Event::Update(UserDataEvent::Order(update))) => *update,
        other => panic!("an order's update, not {other:?}"),
    };
    let canceled = read(&[
        ("x", json!("CANCELED")),
        ("X", json!("CANCELED")),
        ("c", json!("the-cancels-own")),
        ("C", json!("the-orders-own")),
    ]);
    assert_eq!(canceled.order.status, OrderStatus::Canceled);
    assert_eq!(
        canceled.order.client_order_id.as_deref(),
        Some("the-orders-own")
    );
    assert_eq!(canceled.trade, None);

    // Self-trade prevention ends an order: it can fill no more.
    let prevented = read(&[
        ("x", json!("TRADE_PREVENTION")),
        ("X", json!("EXPIRED_IN_MATCH")),
    ]);
    assert_eq!(prevented.order.status, OrderStatus::Expired);
    assert_eq!(prevented.trade, None);
    let unknown = read(&[("X", json!("SOMETHING_NEW"))]);
    assert_eq!(unknown.order.status, OrderStatus::Unknown);

    let market = read(&[("Q", json!("25.00000000")), ("o", json!("MARKET"))]);
    assert_eq!(
        market.order.requested_quote_qty,
        Some("25".parse().expect("a decimal"))
    );
}

#[tokio::test]
async fn balances_come_as_they_stand_and_funds_moved_outside_trading_by_their_asset() {
    let stand_in = StandIn::start(vec![play(|mut session| async move {
        session.subscribe(0).await;
        session
            .event(
                0,
                json!({
                    "e": "outboundAccountPosition", "E": 1_564_034_571_105_i64,
                    "u": 1_564_034_571_073_i64,
                    "B": [
                        { "a": "ETH", "f": "10000.000000", "l": "0.500000" },
                        { "a": "BTC", "f": "0.000000", "l": "0.000000" }
                    ]
                }),
            )
            .await;
        for kind in ["balanceUpdate", "externalLockUpdate"] {
            session
                .event(
                    0,
                    json!({
                        "e": kind, "E": 1_573_200_697_110_i64, "a": "NEO",
                        "d": "100.00000000", "T": 1_573_200_697_068_i64
                    }),
                )
                .await;
        }
        session.gone().await;
    })])
    .await;
    let mut stream = opened(&stand_in, FAST).await;
    let UserDataUpdate::Event(UserDataEvent::Balances { balances, time_ms }) =
        next(&mut stream).await.expect("balances")
    else {
        panic!("balances");
    };
    assert_eq!(time_ms, 1_564_034_571_073);
    let read: Vec<[String; 3]> = balances
        .into_iter()
        .map(|balance| {
            [
                balance.asset,
                balance.free.to_string(),
                balance.locked.to_string(),
            ]
        })
        .collect();
    assert_eq!(
        read,
        [
            ["ETH", "10000.000000", "0.500000"],
            ["BTC", "0.000000", "0.000000"]
        ]
    );
    for _ in 0..2 {
        assert_eq!(
            next(&mut stream).await.expect("funds moved"),
            UserDataUpdate::Event(UserDataEvent::Moved {
                asset: "NEO".to_string(),
                time_ms: 1_573_200_697_068,
            })
        );
    }
    drop(stream);
    stand_in.played().await;
}

// An event is an account's orders or balances, whatever the run trades.
#[test]
fn an_event_that_cannot_be_read_is_named_by_its_kind_and_shows_nothing_it_holds() {
    let balance = |free: Value| json!({ "a": "ETH", "f": free, "l": "0.500000" });
    let unreadable = [
        (
            json!({ "e": "outboundAccountPosition", "E": 1, "B": [balance(json!("10000.5"))] }),
            " (outboundAccountPosition): missing field `u`",
        ),
        (
            json!({ "e": "outboundAccountPosition", "E": 1, "u": 1, "B": [balance(json!(10000.5))] }),
            " (outboundAccountPosition): a value that is not a string",
        ),
        // Text serde would quote, and which reads like what it says itself.
        (
            report(&[("i", json!("order four, expected by nobody"))]),
            " (executionReport): a value that is not i64",
        ),
        (
            json!({ "e": "balanceUpdate", "E": 1, "a": "ETH", "d": "100.5", "T": "soon" }),
            " (balanceUpdate): a value that is not i64",
        ),
        (
            json!({ "E": 1, "u": 1, "B": [balance(json!("10000.5"))] }),
            ": missing field `e`",
        ),
        // Read, and then not what a report has to say.
        (
            report(&[("x", json!("TRADE")), ("t", json!(77)), ("n", Value::Null)]),
            " (executionReport): a trade without its commission, `n`",
        ),
        (
            report(&[("S", json!("HOLD"))]),
            " (executionReport): `S` is not a side",
        ),
        (
            report(&[("s", json!(""))]),
            " (executionReport): `s` is not a symbol",
        ),
    ];
    for (event, why) in unreadable {
        let failed = read_event(0, Some(0), event).expect_err("an unreadable event");
        assert_eq!(
            failed.to_string(),
            format!(
                "invalid response: an event of binance's user data stream could not be read{why}"
            )
        );
    }
}

#[tokio::test]
async fn another_subscriptions_events_and_kinds_no_run_follows_are_passed_over() {
    let stand_in = StandIn::start(vec![play(|mut session| async move {
        // Pushed before the answer that names the subscription: kept for it.
        let call = session.call().await;
        session.event(3, report(&[("i", json!(1))])).await;
        session
            .answer(&call, 200, json!({ "result": { "subscriptionId": 3 } }))
            .await;
        session.event(2, report(&[("i", json!(2))])).await;
        session
            .event(3, json!({ "e": "listStatus", "E": 1, "s": "ETHBTC" }))
            .await;
        // Another subscription's end is not this one's.
        session
            .event(2, json!({ "e": "eventStreamTerminated", "E": 1 }))
            .await;
        session
            .send(&json!({ "id": "an-old-call", "status": 200, "result": {} }))
            .await;
        session.event(3, report(&[("i", json!(4))])).await;
        session.gone().await;
    })])
    .await;
    let mut stream = opened(&stand_in, FAST).await;
    for id in ["1", "4"] {
        let update = order(next(&mut stream).await.expect("a report"));
        assert_eq!(
            update.order.order_id.as_ref().map(VenueOrderId::as_str),
            Some(id)
        );
    }
    drop(stream);
    stand_in.played().await;
}
