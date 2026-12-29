//! Each event of an account's stream read for what it says: here an order
//! with and without its trade, a margin call, and what is passed over,
//! refused, or of another account; in `account` a wallet and a position as
//! they moved, and a setting; and in `conditional` a conditional order that
//! is a stop and one that is none.

mod account;
mod conditional;

use serde_json::{Value, json};

use super::super::products::{INVERSE, LINEAR};
use super::*;
use crate::model::futures::{
    FuturesOrderStatus, MarginMode, OrderOrigin, PrivateEventKind, RecordSource, StopRef,
    StopScope, StopStatus, TriggerBasis, WalletCause,
};
use crate::model::{Asset, ExchangeId, PositionSide, Side, Symbol};

fn instrument(exchange: ExchangeId, symbol: &str, settle: &str) -> InstrumentId {
    let symbol = Symbol::new(symbol).expect("a symbol");
    InstrumentId::new(exchange, symbol, Asset::new(settle).expect("an asset"))
}

fn listing() -> Listing {
    [
        instrument(ExchangeId::BinanceLinear, "SOLUSDT", "USDT"),
        instrument(ExchangeId::BinanceLinear, "BTCUSDT", "USDT"),
        instrument(ExchangeId::BinanceInverse, "BTCUSD_PERP", "BTC"),
    ]
    .into_iter()
    .map(|instrument| (instrument.symbol.to_string(), instrument))
    .collect()
}

fn told(frame: &Value) -> Told {
    read(&frame.to_string(), &LINEAR, &listing(), None).expect("an event that is read")
}

fn events(frame: &Value) -> Vec<PrivateEventKind> {
    match told(frame).said {
        Said::Events(events) => events,
        Said::KeyExpired => panic!("the key's end, and no event"),
    }
}

/// Which events a frame was read as, by their kinds alone: what a test says
/// where it found others than it looked for. What an event holds is an
/// account's own, and no message prints it, a failed test's among them.
fn kinds(events: &[PrivateEventKind]) -> Vec<&'static str> {
    let kind = |event: &PrivateEventKind| match event {
        PrivateEventKind::Order(_) => "order",
        PrivateEventKind::Fill(_) => "fill",
        PrivateEventKind::Position(_) => "position",
        PrivateEventKind::Stop(_) => "stop",
        PrivateEventKind::Wallet(_) => "wallet",
        PrivateEventKind::Config(_) => "settings",
        PrivateEventKind::TriggerRejected(_) => "trigger rejected",
        PrivateEventKind::MarginCall(_) => "margin call",
        PrivateEventKind::Connection(_) => "connection",
    };
    events.iter().map(kind).collect()
}

/// An order's event as Binance's schema gives one, in one-way mode: the
/// order `i` of SOLUSDT as it was taken.
fn order_event() -> Value {
    json!({
        "e": "ORDER_TRADE_UPDATE", "E": 1_800_000_020_120_i64, "T": 1_800_000_020_118_i64,
        "o": {
            "s": "SOLUSDT", "c": "qf1-k3x9p2-1-7-e1", "S": "BUY", "o": "MARKET", "f": "GTC",
            "q": "4.38", "p": "0", "ap": "0", "sp": "0", "x": "NEW", "X": "NEW", "i": 8_886_774,
            "l": "0", "z": "0", "L": "0", "T": 1_800_000_020_118_i64, "t": 0, "b": "0", "a": "0",
            "m": false, "R": false, "wt": "CONTRACT_PRICE", "ot": "MARKET", "ps": "BOTH",
            "cp": false, "pP": false, "si": 0, "ss": 0, "rp": "0", "V": "EXPIRE_TAKER",
            "pm": "NONE", "gtd": 0, "er": "0"
        }
    })
}

/// The same order's event once it traded all of it.
fn trade_event() -> Value {
    let mut event = order_event();
    let o = &mut event["o"];
    for (key, value) in [
        ("x", json!("TRADE")),
        ("X", json!("FILLED")),
        ("ap", json!("234.2300")),
        ("l", json!("4.38")),
        ("z", json!("4.38")),
        ("L", json!("234.2300")),
        ("t", json!(109_100_866)),
        ("n", json!("0.51296370")),
        ("N", json!("USDT")),
        ("rp", json!("0")),
    ] {
        o[key] = value;
    }
    event
}

#[test]
fn an_order_taken_is_an_order_and_no_fill() {
    let events = events(&order_event());
    let [PrivateEventKind::Order(order)] = events.as_slice() else {
        panic!("one order: {:?}", kinds(&events));
    };
    assert_eq!(order.venue_order_id.to_string(), "8886774");
    assert_eq!(order.client_id.as_deref(), Some("qf1-k3x9p2-1-7-e1"));
    assert_eq!(order.status, FuturesOrderStatus::New);
    assert_eq!(order.side, Side::Buy);
    assert_eq!(order.requested.to_string(), "4.38");
    assert_eq!(order.requested.unit(), "base quantity");
    assert!(order.filled.is_zero());
    assert_eq!(order.average_price, None, "a 0 is no price");
    assert_eq!(order.source, RecordSource::Stream);
    assert_eq!(order.updated_at_ms, 1_800_000_020_118);
    assert_eq!(
        told(&order_event()).venue_time_ms,
        Some(1_800_000_020_120),
        "the event's own time, E"
    );
}

#[test]
fn a_trade_is_a_fill_with_its_fee_and_its_orders_client_id_and_comes_before_its_order() {
    let events = events(&trade_event());
    let [PrivateEventKind::Fill(fill), PrivateEventKind::Order(order)] = events.as_slice() else {
        panic!("a fill, then its order: {:?}", kinds(&events));
    };
    assert_eq!(fill.trade_id.to_string(), "109100866");
    assert_eq!(fill.venue_order_id, order.venue_order_id);
    assert_eq!(fill.client_id.as_deref(), Some("qf1-k3x9p2-1-7-e1"));
    assert_eq!(fill.origin, OrderOrigin::Client);
    assert_eq!(fill.price.to_string(), "234.2300");
    assert_eq!(fill.quantity.to_string(), "4.38");
    assert_eq!(fill.fee.to_string(), "0.51296370 USDT");
    let realized = fill.realized_pnl.as_ref().expect("what it realized");
    assert_eq!(realized.to_string(), "0 USDT", "in the settlement asset");
    assert_eq!(fill.time_ms, 1_800_000_020_118);
    assert_eq!(fill.source, RecordSource::Stream);
    assert_eq!(order.status, FuturesOrderStatus::Filled);
    assert_eq!(
        order.average_price.expect("a price").to_string(),
        "234.2300"
    );
}

// A fee or a PnL of zero is never made up: the trade is then read from the
// account's trades, and the order's event stands alone.
#[test]
fn a_trade_that_leaves_out_its_fee_or_what_it_realized_is_no_fill_here() {
    for missing in ["n", "N", "rp"] {
        let mut event = trade_event();
        event["o"]
            .as_object_mut()
            .expect("the order")
            .remove(missing);
        let events = events(&event);
        assert!(
            matches!(events.as_slice(), [PrivateEventKind::Order(_)]),
            "without {missing}: {:?}",
            kinds(&events)
        );
    }
    // An execution that says it is a trade and states none cannot be read.
    for (key, nothing) in [("t", json!(0)), ("l", json!("0"))] {
        let mut event = trade_event();
        event["o"][key] = nothing;
        let error = read(&event.to_string(), &LINEAR, &listing(), None).expect_err("no trade");
        assert!(error.to_string().contains("and states none"), "{error}");
    }
}

#[test]
fn an_order_binance_placed_itself_says_so_of_its_fills() {
    for (client_id, origin) in [
        ("autoclose-1783420892", OrderOrigin::Liquidation),
        ("adl_autoclose", OrderOrigin::Adl),
    ] {
        let mut event = trade_event();
        event["o"]["c"] = json!(client_id);
        event["o"]["x"] = json!("CALCULATED");
        event["o"]["S"] = json!("SELL");
        let events = events(&event);
        let [PrivateEventKind::Fill(fill), PrivateEventKind::Order(order)] = events.as_slice()
        else {
            panic!("a fill, then its order: {:?}", kinds(&events));
        };
        assert_eq!((fill.origin, order.origin), (origin, origin), "{client_id}");
        assert_eq!(fill.client_id.as_deref(), Some(client_id));
    }
}

#[test]
fn an_inverse_trade_counts_contracts_and_is_held_to_its_margin_asset_and_its_account() {
    let mut event = trade_event();
    event["i"] = json!("SfsR");
    let o = &mut event["o"];
    for (key, value) in [
        ("s", json!("BTCUSD_PERP")),
        ("q", json!("135")),
        ("l", json!("135")),
        ("z", json!("135")),
        ("L", json!("84123.4")),
        ("ap", json!("84123.4")),
        ("n", json!("0.00008024")),
        ("N", json!("BTC")),
        ("ma", json!("BTC")),
        ("rp", json!("-0.00012000")),
    ] {
        o[key] = value;
    }
    let read = |event: &Value, owner| read(&event.to_string(), &INVERSE, &listing(), owner);
    let own = read(&event, Some("SfsR")).expect("its own account's");
    let Said::Events(events) = own.said else {
        panic!("events");
    };
    let PrivateEventKind::Fill(fill) = &events[0] else {
        panic!("a fill first: {:?}", kinds(&events));
    };
    assert_eq!(fill.quantity.to_string(), "135 contracts");
    assert_eq!(fill.fee.to_string(), "0.00008024 BTC");
    assert_eq!(
        fill.realized_pnl.as_ref().expect("pnl").to_string(),
        "-0.00012000 BTC"
    );

    let error = read(&event, Some("FzFz")).expect_err("another account's");
    assert_eq!(error.kind(), ExchangeErrorKind::Unauthorized);
    assert!(
        error.to_string().contains(
            "reports the account SfsR, and this route was opened for account FzFz: open the \
             profile's route again"
        ),
        "{error}"
    );
    // A route kept by its key's fingerprint has no ID of Binance's to hold
    // an event to.
    read(&event, None).expect("read");

    event["o"]["ma"] = json!("ETH");
    let error = read(&event, Some("SfsR")).expect_err("another margin asset");
    assert!(
        error.to_string().contains("margins BTCUSD_PERP in ETH"),
        "{error}"
    );
}

#[test]
fn a_margin_call_names_each_position_once_and_the_keys_end_is_no_event() {
    let call = json!({
        "e": "MARGIN_CALL", "E": 1_587_727_187_525_i64, "cw": "3.16812045",
        "p": [
            { "s": "SOLUSDT", "ps": "BOTH", "pa": "1.327", "mt": "CROSSED", "iw": "0",
              "mp": "187.17127", "up": "-1.166074", "mm": "1.614445" },
            { "s": "SOLUSDT", "ps": "BOTH", "pa": "1.327", "mt": "CROSSED", "iw": "0",
              "mp": "187.17127", "up": "-1.166074", "mm": "1.614445" }
        ]
    });
    let events = events(&call);
    let [PrivateEventKind::MarginCall(call)] = events.as_slice() else {
        panic!("a margin call: {:?}", kinds(&events));
    };
    assert_eq!(call.instruments.len(), 1);

    let expired = json!({
        "e": "listenKeyExpired", "E": 1_736_996_475_556_i64,
        "listenKey": "pqiamnbvcxzlkjhgfdsapoiuytrewqmnbvcxzlkjhgfdsapoiuytrewqzxcvbnma"
    });
    let told = told(&expired);
    assert_eq!(told.said, Said::KeyExpired);
    assert_eq!(told.venue_time_ms, Some(1_736_996_475_556));
}

// A trade's short form uses the letter `i` for an order's number, where
// COIN-M's events name the account by it: it is passed over whole.
#[test]
fn a_trades_short_form_binances_strategies_and_an_unknown_event_are_passed_over() {
    let lite = json!({
        "e": "TRADE_LITE", "E": 1_721_895_408_092_i64, "T": 1_721_895_408_214_i64,
        "s": "BTCUSDT", "q": "0.001", "p": "0", "m": false, "c": "z8hcUoOsqEdKMeKPSABslD",
        "S": "BUY", "L": "64089.20", "l": "0.040", "t": 109_100_866, "i": 8_886_774
    });
    for frame in [
        lite,
        json!({ "e": "STRATEGY_UPDATE", "E": 1, "T": 1, "su": { "si": 1 } }),
        json!({ "e": "GRID_UPDATE", "E": 1, "T": 1, "gu": { "si": 1 } }),
        json!({ "e": "SOMETHING_NEW", "E": 1, "whatever": [1, 2, 3] }),
        json!({ "e": "SOMETHING_WITHOUT_A_TIME" }),
    ] {
        let told = read(&frame.to_string(), &LINEAR, &listing(), Some("SfsR"));
        let told = told.expect("passed over");
        assert_eq!(told.said, Said::Events(Vec::new()), "{frame}");
        assert!(told.unlisted.is_empty());
    }
}

#[test]
fn what_is_said_of_a_symbol_the_listing_does_not_hold_is_passed_over_and_named() {
    let mut order = trade_event();
    order["o"]["s"] = json!("NEWUSDT");
    let told = told(&order);
    assert_eq!(told.said, Said::Events(Vec::new()));
    assert_eq!(told.unlisted, ["NEWUSDT"]);

    // The rest of an event that names several symbols is read.
    let account = json!({
        "e": "ACCOUNT_UPDATE", "E": 2, "T": 1,
        "a": { "m": "ORDER", "B": [], "P": [
            { "s": "NEWUSDT", "pa": "1", "ep": "1", "up": "0", "mt": "cross", "ps": "BOTH" },
            { "s": "SOLUSDT", "pa": "1", "ep": "1", "up": "0", "mt": "cross", "ps": "BOTH" },
            { "s": "NEWUSDT", "pa": "1", "ep": "1", "up": "0", "mt": "cross", "ps": "BOTH" }
        ] }
    });
    let told = self::told(&account);
    assert_eq!(told.unlisted, ["NEWUSDT"], "named once");
    assert!(matches!(&told.said, Said::Events(events) if events.len() == 1));
}

#[test]
fn a_hedge_mode_row_an_amount_that_is_a_number_and_what_is_no_event_cannot_be_read() {
    let mut hedge = order_event();
    hedge["o"]["ps"] = json!("LONG");
    let error = read(&hedge.to_string(), &LINEAR, &listing(), None).expect_err("hedge mode");
    assert!(error.to_string().contains("hedge mode"), "{error}");

    let mut float = trade_event();
    float["o"]["L"] = json!(234.23);
    assert!(read(&float.to_string(), &LINEAR, &listing(), None).is_err());

    // What the frame held is the account's own, and no error repeats it.
    for text in [
        "",
        "not json",
        "[]",
        r#"{"result":null,"id":1}"#,
        r#"{"e":7}"#,
    ] {
        let error = read(text, &LINEAR, &listing(), None).expect_err("no event");
        assert_eq!(error.kind(), ExchangeErrorKind::InvalidResponse, "{text}");
        let said = error.to_string();
        assert!(said.contains("so what it said is not known"), "{said}");
        assert!(!said.contains("result"), "{said}");
    }
}
