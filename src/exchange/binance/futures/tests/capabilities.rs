//! What each of Binance's futures lines says of itself: how a stop is
//! replaced and its end attributed, what a lookup that finds nothing
//! proves, how far back an account's history is read, how long its ledger
//! is given to list a close, and how long its stream may stay quiet.

use url::Url;

use super::{LINES, line_of, played};
use crate::exchange::Lane;
use crate::model::Environment;
use crate::model::futures::OrderLookupGuarantee;
use crate::ports::futures::{AccountIdSource, EventOrder, FuturesCapabilities, StopReplacement};

// What a line says of itself, every capability named: one added later
// does not compile here until what a line says of it is decided. Of a
// lookup, the least it can: how soon Binance finds an order is not
// measured, so "not found" proves nothing. Of a stop, ADR 0002 §7: after
// the first fill, bridged, its end attributed.
#[test]
fn each_line_names_its_account_by_binances_id_and_takes_no_lookup_that_finds_nothing_for_proof() {
    let lines = played(
        Environment::Demo,
        &Url::parse("http://127.0.0.1:9/").expect("a url"),
    );
    for (name, _) in LINES {
        let capabilities = line_of(&lines, name)
            .on(Lane::Ordinary)
            .orders
            .capabilities();
        let expected = FuturesCapabilities {
            stop_replacement: StopReplacement::Bridge,
            stop_at_entry: false,
            stop_client_ids: true,
            cancel_attribution: true,
            account_id: AccountIdSource::Venue,
            // Binance numbers no event of an account's stream.
            event_order: EventOrder::EventTime,
            order_lookup: OrderLookupGuarantee {
                visibility_verified: false,
                unfilled_retention_ms: 3 * 86_400_000,
            },
            // What is relied on of an account's history, short of the three
            // months Binance keeps; how long its ledger is given to list a
            // close; and how long its stream may stay quiet.
            history_kept_ms: 88 * 86_400_000,
            ledger_settle_ms: 60_000,
            stream_quiet_ms: 9 * 60_000,
        };
        assert_eq!(capabilities, expected, "{name}");
        assert!(
            !capabilities.stop_at_entry,
            "{name}: binance attaches no stop to an entry"
        );
    }
}
