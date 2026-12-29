//! A conditional order's event: the stop it is in each of its states, the
//! order it became, one that is no stop, and one Binance refused as it
//! triggered.

use super::*;

/// An algo order's event as Binance's schema gives one, of a stop that
/// closes all of a LONG on the mark price.
fn stop_event(status: &str) -> Value {
    json!({
        "e": "ALGO_UPDATE", "T": 1_800_000_050_297_i64, "E": 1_800_000_050_303_i64,
        "o": {
            "caid": "qf1-k3x9p2-1-8-s1", "aid": 2_148_719, "at": "CONDITIONAL",
            "o": "STOP_MARKET", "s": "SOLUSDT", "S": "SELL", "ps": "BOTH", "f": "GTC",
            "q": "0", "X": status, "ai": "", "ap": "0.00000", "aq": "0.00000", "act": "0",
            "tp": "200.0000", "p": "0", "V": "EXPIRE_MAKER", "wt": "MARK_PRICE", "pm": "NONE",
            "cp": true, "pP": false, "R": false, "tt": 0, "gtd": 0, "rm": "", "ia": false
        }
    })
}

#[test]
fn an_algo_orders_event_is_the_stop_it_is_in_each_of_its_states() {
    for (word, status) in [
        ("NEW", StopStatus::Active),
        ("TRIGGERING", StopStatus::Triggered),
        ("TRIGGERED", StopStatus::Triggered),
        ("FINISHED", StopStatus::Finished),
        ("REJECTED", StopStatus::Rejected),
        ("EXPIRED", StopStatus::Expired),
    ] {
        let events = events(&stop_event(word));
        let [PrivateEventKind::Stop(stop)] = events.as_slice() else {
            panic!("a stop: {:?}", kinds(&events));
        };
        assert_eq!(stop.status, status, "{word}");
        assert_eq!(stop.position_side, PositionSide::Long);
        assert_eq!(stop.trigger_price.to_string(), "200.0000");
        assert_eq!(stop.basis, Some(TriggerBasis::Mark));
        assert_eq!(stop.scope, StopScope::WholePosition);
        assert_eq!(stop.updated_at_ms, 1_800_000_050_297, "the event's T");
        let StopRef::Algo { algo_id, client_id } = &stop.stop else {
            panic!("an algo order's reference");
        };
        assert_eq!(algo_id.to_string(), "2148719");
        assert_eq!(client_id.as_deref(), Some("qf1-k3x9p2-1-8-s1"));
        assert_eq!(stop.triggered_order, None, "empty until it triggers");
    }
    let error = read(&stop_event("PAUSED").to_string(), &LINEAR, &listing(), None);
    assert!(error.is_err(), "a status no page lists");
}

// A stop that has triggered, or finished, names the order it became, and
// says nothing of what that order filled: `ap` and `aq` are not read.
#[test]
fn a_triggered_stop_names_its_order_and_is_no_fill() {
    let mut event = stop_event("FINISHED");
    event["o"]["ai"] = json!("8886999");
    event["o"]["ap"] = json!("199.8700");
    event["o"]["aq"] = json!("4.38");
    let events = events(&event);
    let [PrivateEventKind::Stop(stop)] = events.as_slice() else {
        panic!("a stop, and nothing else: {:?}", kinds(&events));
    };
    assert_eq!(stop.status, StopStatus::Finished);
    assert_eq!(
        stop.triggered_order.as_ref().expect("an order").to_string(),
        "8886999"
    );
}

#[test]
fn a_conditional_order_that_is_no_stop_is_passed_over_and_a_trigger_reject_is_handed_on() {
    // Binance's own example: a take-profit with a limit price.
    let mut take_profit = stop_event("CANCELED");
    take_profit["o"]["o"] = json!("TAKE_PROFIT");
    take_profit["o"]["cp"] = json!(false);
    assert!(events(&take_profit).is_empty());
    // A stop-market that may open exposure protects no position.
    let mut opens = stop_event("NEW");
    opens["o"]["cp"] = json!(false);
    opens["o"]["q"] = json!("4.38");
    assert!(events(&opens).is_empty());
    opens["o"]["R"] = json!(true);
    let bridge = events(&opens);
    let [PrivateEventKind::Stop(stop)] = bridge.as_slice() else {
        panic!("a bridge: {:?}", kinds(&bridge));
    };
    assert!(matches!(stop.scope, StopScope::Quantity(quantity) if quantity.to_string() == "4.38"));

    let reject = json!({
        "e": "CONDITIONAL_ORDER_TRIGGER_REJECT", "E": 1_685_517_224_945_i64,
        "T": 1_685_517_224_955_i64,
        "or": { "s": "SOLUSDT", "i": 155_618_472_834_i64, "r": "Due to the order could not be filled immediately, the FOK order has been rejected." }
    });
    let events = events(&reject);
    let [PrivateEventKind::TriggerRejected(rejected)] = events.as_slice() else {
        panic!("a rejection: {:?}", kinds(&events));
    };
    assert_eq!(rejected.venue_id, "155618472834");
    assert_eq!(rejected.instrument.symbol.as_str(), "SOLUSDT");
    assert!(rejected.reason.starts_with("Due to the order"));
}
