//! What of an account's ledger no case can say: a window with more income
//! records than an answer holds, whichever of them a full answer gives,
//! read whole by its times alone, with no page asked for.

use serde_json::{Value, json};

use super::super::lookup::{INCOME_PER_PAGE, TRADES_SPAN_MS};
use super::order_guards::{confirmed, param, sol};
use crate::exchange::Lane;
use crate::exchange::futures::tests::StandIn;
use crate::model::futures::{LedgerRecord, TimeWindow};

/// The `index`th record of the account's income of SOLUSDT: three to every
/// seventh millisecond from `first`, a commission and a funding payment
/// under one transaction ID among them, as an ID is unique within a type
/// alone.
fn record(first: i64, index: u64) -> (i64, Value) {
    let time = first + i64::try_from(index / 3).expect("a time") * 7;
    let (kind, id) = match index % 3 {
        0 => ("COMMISSION", 50_000 + index),
        1 => ("FUNDING_FEE", 50_000 + index - 1),
        _ => ("REALIZED_PNL", 50_000 + index),
    };
    let row = json!({
        "symbol": "SOLUSDT", "incomeType": kind, "income": "-0.00117115", "asset": "USDT",
        "info": kind, "time": time, "tranId": id, "tradeId": "",
    });
    (time, row)
}

/// A venue that holds `count` records, and gives at most a page of those a
/// request's window holds: the oldest of them, or the newest where
/// `newest` says so. A request that names a page fails its test.
async fn booked(first: i64, count: u64, newest: bool) -> StandIn {
    StandIn::answering(move |taken| {
        if taken.path.ends_with("/time") {
            return (
                200,
                Vec::new(),
                json!({ "serverTime": 1_800_000_020_000_i64 }),
            );
        }
        assert!(taken.path.ends_with("/fapi/v1/income"), "{}", taken.path);
        // Binance took the page away on both lines: a window is all that
        // locates a record.
        assert_eq!(param(taken, "page"), None, "{}", taken.query);
        assert_eq!(param(taken, "limit"), Some("1000"), "{}", taken.query);
        let bound = |name: &str| -> i64 {
            let text = param(taken, name).expect("a bound");
            text.parse().expect("a time")
        };
        let (start, end) = (bound("startTime"), bound("endTime"));
        assert!(end - start <= TRADES_SPAN_MS, "a span of more than a week");
        let inside: Vec<Value> = (0..count)
            .map(|index| record(first, index))
            .filter(|(time, _)| (start..=end).contains(time))
            .map(|(_, row)| row)
            .collect();
        let page = if newest {
            inside[inside.len().saturating_sub(INCOME_PER_PAGE)..].to_vec()
        } else {
            inside.into_iter().take(INCOME_PER_PAGE).collect()
        };
        (200, Vec::new(), Value::Array(page))
    })
    .await
}

// Neither line's page says in which order an answer lists its records, nor
// which of them a full answer gives. So a full answer is never taken for
// the whole of its window, whichever end of it Binance gives, and every
// record is one entry, told from another by its type and its ID together.
#[tokio::test]
async fn a_window_with_more_income_than_an_answer_holds_is_read_whole_whichever_it_gives() {
    let first = 1_800_000_020_000 - 86_400_000;
    let window = TimeWindow::new(first, 1_800_000_020_000).expect("a window");
    let count = 2_600;
    for newest in [false, true] {
        let venue = booked(first, count, newest).await;
        let ports = confirmed(&venue, Lane::Ordinary);
        let ledger = ports.orders.ledger(&sol(), window).await;
        let ledger = ledger.expect("the ledger");
        let found: Vec<(i64, &str, String)> = ledger
            .iter()
            .map(|record| match record {
                LedgerRecord::Entry(entry) => {
                    (entry.time_ms, entry.kind.as_str(), entry.id.clone())
                }
                LedgerRecord::ClosedPnl(_) => panic!("binance has no summary of a close"),
            })
            .collect();
        // Oldest first, and within one moment by kind and then by ID.
        let mut every: Vec<(i64, &str, String)> = (0..count)
            .map(|index| {
                let (time, row) = record(first, index);
                let kind = match row["incomeType"].as_str() {
                    Some("COMMISSION") => "fee",
                    Some("FUNDING_FEE") => "funding",
                    _ => "realized_pnl",
                };
                (time, kind, row["tranId"].to_string())
            })
            .collect();
        every.sort();
        assert_eq!(found.len(), every.len(), "newest first: {newest}");
        assert_eq!(found, every, "newest first: {newest}");
        let asked = venue.paths().len();
        assert!(asked < 64, "{asked} requests for {count} records");
    }
}
