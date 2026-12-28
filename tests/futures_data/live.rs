//! Binance's own futures hosts asked for a contract's candles, through the
//! gateway a command uses: public data, unsigned, with no key and no order,
//! on mainnet and on the demo. It runs only where
//! `QUANTFORGE_TEST_FUTURES_MARKET_DATA=1` is set, which no job sets
//! (`docs/ci.md`), and takes a few minutes: it waits for a minute to close
//! on each line's stream.

use std::time::Duration;

use quantforge::exchange::{FuturesGateway, Lane};
use quantforge::{
    Candle, Category, Environment, ExchangeErrorKind, Interval, KlinePages, KlineRequest,
    MarketDataConnector, Symbol, Venue, now_utc_ms,
};
use tokio::task::JoinSet;

/// Set to `1`, it tells the test below to ask Binance.
const SWITCH: &str = "QUANTFORGE_TEST_FUTURES_MARKET_DATA";

const MINUTE_MS: i64 = 60_000;
/// 2000-01-01T00:00:00Z, before Binance listed anything.
const BEFORE_ANY_LISTING_MS: i64 = 946_684_800_000;

/// Each line with a contract of its own and one of the other line's, which
/// its hosts answer for all the same.
const LINES: [(Category, &str, &str, &str); 2] = [
    (Category::Linear, "BTCUSDT", "BTCUSD_PERP", "BTC"),
    (
        Category::Inverse,
        "BTCUSD_PERP",
        "BTCUSDT",
        "contracts of 100 USD",
    ),
];

fn symbol(text: &str) -> Symbol {
    Symbol::new(text).expect("a symbol")
}

fn window(name: &str, start_ms: i64, end_ms: i64, limit: Option<u16>) -> KlineRequest {
    KlineRequest {
        symbol: symbol(name),
        interval: Interval::M1,
        start_time_ms: Some(start_ms),
        end_time_ms: Some(end_ms),
        limit,
    }
}

/// Whole one-minute bars, ascending and unique, inside the window.
fn assert_well_formed(what: &str, candles: &[Candle], start_ms: i64, end_ms: i64) {
    for (index, candle) in candles.iter().enumerate() {
        let open = candle.open_time_ms;
        assert_eq!(candle.close_time_ms, open + MINUTE_MS - 1, "{what}");
        assert_eq!(open % MINUTE_MS, 0, "{what}");
        assert!((start_ms..=end_ms).contains(&open), "{what}: {open}");
        assert!(
            candle.low <= candle.open && candle.open <= candle.high,
            "{what}"
        );
        if index > 0 {
            assert!(open > candles[index - 1].open_time_ms, "{what}");
        }
    }
}

/// What one line of one environment answers, as its gateway reads it.
async fn asked(environment: Environment, line: (Category, &str, &str, &str)) -> String {
    let (category, own, theirs, volume_unit) = line;
    let what = format!("{environment} {category}");
    let gateway = FuturesGateway::new(Venue::Binance, environment).expect("a gateway");
    let market = gateway
        .market_data(category, Lane::Monitoring)
        .expect("the line's candles");

    // The listing says whose a contract is, and what its candles count.
    let instrument = market.instrument(&symbol(own)).await.expect("its listing");
    assert_eq!(
        instrument.candle_units().volume.to_string(),
        volume_unit,
        "{what}"
    );
    let refused = market.instrument(&symbol(theirs)).await;
    let refused = refused.expect_err("the other line's contract");
    assert_eq!(refused.kind(), ExchangeErrorKind::UnknownSymbol, "{what}");

    // Twelve minutes that closed an hour ago: one page, and the same walked.
    let end_ms = (now_utc_ms() - 60 * MINUTE_MS) / MINUTE_MS * MINUTE_MS;
    let start_ms = end_ms - 11 * MINUTE_MS;
    let whole = market
        .fetch_klines(&window(own, start_ms, end_ms, None))
        .await
        .expect("a page");
    assert_eq!(whole.len(), 12, "{what}");
    assert_well_formed(&what, &whole, start_ms, end_ms);
    let mut pages = KlinePages::new(&market, symbol(own), Interval::M1, start_ms, end_ms, 5);
    let mut walked = Vec::new();
    while let Some(page) = pages.next_page().await.expect("a page") {
        assert!(page.len() <= 5, "{what}");
        walked.extend(page);
    }
    assert_eq!(walked, whole, "{what}: the pages of five");

    // A start before the contract's first bar skips to it, on COIN-M across
    // every window of 200 days on the way.
    let oldest = market
        .fetch_klines(&window(own, BEFORE_ANY_LISTING_MS, end_ms, Some(3)))
        .await
        .expect("the oldest bars");
    assert_eq!(oldest.len(), 3, "{what}");
    assert_well_formed(&what, &oldest, BEFORE_ANY_LISTING_MS, end_ms);
    let ahead = now_utc_ms() + 400 * 86_400_000;
    let none = market
        .fetch_klines(&window(own, ahead, ahead + 10 * MINUTE_MS, None))
        .await
        .expect("an empty page");
    assert!(none.is_empty(), "{what}");

    // The stream closes a minute, and the pages come to hold the same row.
    let mut stream = market
        .stream_klines(&symbol(own), Interval::M1)
        .await
        .expect("a stream");
    let closed = tokio::time::timeout(Duration::from_secs(90), stream.next_closed())
        .await
        .unwrap_or_else(|_| panic!("{what}: the stream closed no candle in ninety seconds"))
        .expect("a candle")
        .expect("an open stream");
    drop(stream);
    assert_well_formed(&what, std::slice::from_ref(&closed), 0, i64::MAX);
    let heard_ms = now_utc_ms() - closed.close_time_ms;
    let open = closed.open_time_ms;
    let mut settled_ms = None;
    while settled_ms.is_none() && now_utc_ms() < closed.close_time_ms + 2 * MINUTE_MS {
        let page = market.fetch_klines(&window(own, open, open, Some(1))).await;
        if page.expect("its page") == [closed.clone()] {
            settled_ms = Some(now_utc_ms() - closed.close_time_ms);
        } else {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    let settled_ms = settled_ms.unwrap_or_else(|| {
        panic!("{what}: the pages did not hold the stream's candle two minutes after its close")
    });
    format!(
        "{what}: {own}'s volume is in {volume_unit}; its stream closed {open} {heard_ms} ms \
         after the close, and the pages held that row {settled_ms} ms after it"
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn on_binances_futures_each_line_reads_its_candles_and_the_pages_come_to_its_streams_candle()
{
    if !std::env::var(SWITCH).is_ok_and(|told| told == "1") {
        eprintln!("skipping: {SWITCH} is unset");
        return;
    }
    let mut lines = JoinSet::new();
    for environment in [Environment::Mainnet, Environment::Demo] {
        for line in LINES {
            lines.spawn(asked(environment, line));
        }
    }
    while let Some(read) = lines.join_next().await {
        eprintln!("{}", read.expect("a line"));
    }
}
