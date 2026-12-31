//! A window read from a server's history: its segments and its tip, the
//! bars exactly as the server's store holds them; a page that holds the
//! first bars of its window, past any stretch the server holds none of;
//! and what a source by itself serves, and a paired one.

use std::sync::Arc;

use super::*;
use crate::ports::KlinePages;

/// Three days of bars and a hundred minutes more: three windows a server
/// packs, and a tip.
const STORED: i64 = 3 * 1_440 + 100;

/// A server that holds [`STORED`] bars from [`T`] on, its closed windows
/// packed.
async fn packed() -> Server {
    let server = Server::start().await;
    server.hold(0..STORED);
    assert_eq!(server.pack(), 3);
    server
}

#[tokio::test]
async fn a_window_is_read_from_its_segments_and_its_tip_exactly_as_the_server_stores_it() {
    let server = packed().await;
    let source = server.source().await;

    let read = fetch(&source, 10, 3 * 1_440 + 49, None).await;

    let stored = &server.held()[10..=3 * 1_440 + 49];
    assert_eq!(read.len(), 4_360);
    assert_eq!(texts(&read), texts(stored));
    assert_eq!(read[0].close.to_string(), "110.5000");
    assert_eq!(read[0].volume.to_string(), "0.50000000");

    // The window lies across all three segments and the tip.
    let [exchange, category, symbol, interval] =
        crate::net::source::history::names(&market()).map(str::to_string);
    let range = source
        .client()
        .candles(&crate::protocol::segments::CandleRangeQuery {
            exchange,
            category: Some(category),
            symbol,
            interval,
            start_open_ms: T + 10 * MINUTE,
            end_open_ms: T + (3 * 1_440 + 49) * MINUTE,
        })
        .await
        .expect("a range");
    assert_eq!((range.segments.len(), range.tip.len()), (3, 50));
}

#[tokio::test]
async fn a_page_holds_the_first_bars_of_its_window_and_paging_walks_the_window_once() {
    let server = packed().await;
    let source = server.source().await;

    let first = fetch(&source, 0, STORED - 1, Some(1_000)).await;
    assert_eq!(minutes(&first), (0..1_000).collect::<Vec<_>>());
    // A limit past what one call hands back is capped, not refused.
    let capped = fetch(&source, 0, STORED - 1, Some(u16::MAX)).await;
    assert_eq!(capped.len(), STORED as usize);
    assert!(fetch(&source, 0, STORED - 1, Some(0)).await.is_empty());

    let market = market();
    let mut pages = KlinePages::new(
        &source,
        market.symbol.clone(),
        market.interval,
        T,
        T + (STORED - 1) * MINUTE,
        1_000,
    );
    let mut walked = Vec::new();
    let mut sizes = Vec::new();
    while let Some(page) = pages.next_page().await.expect("a page") {
        sizes.push(page.len());
        walked.extend(page);
    }
    assert_eq!(sizes, [1_000, 1_000, 1_000, 1_000, 420]);
    assert_eq!(texts(&walked), texts(&server.held()));
}

/// A server that holds eleven bars from [`T`] on and eleven more five days
/// later, and nothing between them.
async fn with_a_stretch_of_nothing(history: HistoryLimits) -> Server {
    let server = Server::within(LiveLimits::default(), history).await;
    server.hold(0..=10);
    server.hold(5 * 1_440..=5 * 1_440 + 10);
    server
}

#[tokio::test]
async fn a_window_is_read_on_past_a_stretch_the_server_holds_no_bars_of() {
    let server = with_a_stretch_of_nothing(HistoryLimits::default()).await;
    let source = server.source().await;
    let later = 5 * 1_440;

    // From inside the stretch: the first bars after it.
    let after = fetch(&source, 11, 10 * 1_440, Some(5)).await;
    assert_eq!(minutes(&after), (later..later + 5).collect::<Vec<_>>());
    // From before the server's first bar: its oldest ones.
    let oldest = fetch(&source, -30 * 1_440, 10 * 1_440, Some(3)).await;
    assert_eq!(minutes(&oldest), [0, 1, 2]);
    // A window that ends inside the stretch, and one after the last bar,
    // are empty: nothing is left.
    assert!(fetch(&source, 11, 2 * 1_440, Some(5)).await.is_empty());
    assert!(
        fetch(&source, later + 11, 10 * 1_440, Some(5))
            .await
            .is_empty()
    );
    // Paging from the start walks both sides of the stretch, each bar once.
    let market = market();
    let mut pages = KlinePages::new(
        &source,
        market.symbol.clone(),
        market.interval,
        T,
        T + 10 * DAY,
        4,
    );
    let mut walked = Vec::new();
    while let Some(page) = pages.next_page().await.expect("a page") {
        walked.extend(page);
    }
    assert_eq!(texts(&walked), texts(&server.held()));
}

#[tokio::test]
async fn a_server_that_serves_shorter_ranges_is_read_on_at_the_widest_it_serves() {
    let narrow = HistoryLimits {
        max_span_bars: 1_500,
        ..HistoryLimits::default()
    };
    let server = with_a_stretch_of_nothing(narrow).await;
    let source = server.source().await;
    let later = 5 * 1_440;

    let after = fetch(&source, 11, 10 * 1_440, Some(5)).await;
    assert_eq!(minutes(&after), (later..later + 5).collect::<Vec<_>>());
    let market = market();
    let mut pages = KlinePages::new(
        &source,
        market.symbol.clone(),
        market.interval,
        T + 11 * MINUTE,
        T + 10 * DAY,
        5,
    );
    let mut walked = Vec::new();
    while let Some(page) = pages.next_page().await.expect("a page") {
        walked.extend(page);
    }
    assert_eq!(minutes(&walked), (later..=later + 10).collect::<Vec<_>>());

    // A page wider than the server serves is the server's refusal.
    let window = request(&market, Some(T), Some(T + 10 * DAY), Some(2_000));
    let refused = source.fetch_klines(&window).await.expect_err("refused");
    assert_eq!(refused.kind(), ExchangeErrorKind::InvalidRequest);
    assert!(
        refused.to_string().contains(
            "the range spans 2000 bars of 1m, more than the 1500 this server serves in one answer"
        ),
        "{refused}"
    );
}

#[tokio::test]
async fn a_market_the_server_stores_none_of_has_no_bars() {
    let server = packed().await;
    let source = server.source().await;
    let window = request(&unstored(), Some(T), Some(T + 10 * DAY), Some(100));
    assert!(source.fetch_klines(&window).await.expect("bars").is_empty());
    let newest = request(&unstored(), None, None, Some(100));
    assert!(source.fetch_klines(&newest).await.expect("bars").is_empty());
}

#[tokio::test]
async fn a_request_without_a_start_reads_the_bars_of_the_newest_intervals() {
    let server = Server::start().await;
    server.hold(0..=20);
    let source = server.source().await;

    let newest = request(&market(), None, None, Some(3));
    let read = source.fetch_klines(&newest).await.expect("bars");
    assert_eq!(minutes(&read), [18, 19, 20]);

    let up_to = request(&market(), None, Some(T + 10 * MINUTE), Some(2));
    let read = source.fetch_klines(&up_to).await.expect("bars");
    assert_eq!(minutes(&read), [9, 10]);

    // An end between two open times reads the bar that opens before it.
    for (end_ms, limit, newest) in [
        (T + 2 * MINUTE - 1, 1, vec![1]),
        (T + 10 * MINUTE + 1, 1, vec![10]),
        (T + 2 * MINUTE - 1, 3, vec![0, 1]),
        (T + 30 * MINUTE + 7, 2, vec![19, 20]),
    ] {
        let between = request(&market(), None, Some(end_ms), Some(limit));
        let read = source.fetch_klines(&between).await.expect("bars");
        assert_eq!(minutes(&read), newest, "{end_ms} {limit}");
    }

    let before = request(&market(), None, Some(T - MINUTE), Some(2));
    assert!(source.fetch_klines(&before).await.expect("bars").is_empty());
}

#[tokio::test]
async fn a_source_by_itself_serves_bars_alone_and_is_never_a_production_endpoint() {
    let server = Server::start().await;
    let source = server.source().await;

    assert_eq!(source.exchange_id(), EXCHANGE);
    assert!(!source.is_production());
    let serves = source.capabilities();
    assert_eq!(
        serves.market_data,
        MarketDataCapabilities {
            max_klines_per_request: 10_000,
            ..MarketDataCapabilities::default()
        }
    );
    assert!(serves.streams.klines && !serves.streams.user_data);
    assert_eq!(serves.orders, crate::ports::OrderCapabilities::default());

    let btc = symbol("BTCUSDT");
    let line = EXCHANGE.to_string();
    for (unserved, what) in [
        (
            source.fetch_symbol_rules(&btc).await.map(drop),
            "BTCUSDT's trading rules were",
        ),
        (
            source.refresh_symbol_rules(&btc).await.map(drop),
            "BTCUSDT's trading rules were",
        ),
        (
            source.server_time().await.map(drop),
            "the exchange's clock was",
        ),
        (
            source.top_of_book(&btc).await.map(drop),
            "BTCUSDT's best bid and ask were",
        ),
    ] {
        assert_eq!(
            unserved.expect_err("refused").to_string(),
            format!(
                "invalid request: a QuantForge server serves bars alone, so {what} not read: \
                 pair the source with {line}'s own market data"
            )
        );
    }
    assert!(!format!("{source:?}").is_empty());
}

#[tokio::test]
async fn a_paired_source_reads_the_rules_and_the_clock_from_its_exchange_and_the_bars_from_its_server()
 {
    let server = Server::start().await;
    server.hold(0..=2);
    let venue = Arc::new(Venue {
        line: EXCHANGE,
        production: true,
    });
    let source = server.source().await.beside(venue).expect("paired");

    let btc = symbol("BTCUSDT");
    let rules = source.fetch_symbol_rules(&btc).await.expect("rules");
    assert_eq!(rules.min_notional, Some(Decimal::from(10)));
    assert!(source.refresh_symbol_rules(&btc).await.is_ok());
    assert_eq!(source.server_time().await.expect("a clock"), 42);
    // What the exchange itself does not serve stays refused, in its words.
    assert!(source.top_of_book(&btc).await.is_err());
    assert!(source.is_production());
    let serves = source.capabilities().market_data;
    assert!(serves.symbol_rules && serves.server_time && !serves.top_of_book);
    // The bars are the server's: a request's limit and a bar's settling are
    // its own, whatever the exchange's are.
    assert_eq!(
        (serves.max_klines_per_request, serves.klines_settle_ms),
        (10_000, 0)
    );
    assert_eq!(minutes(&fetch(&source, 0, 10, None).await), [0, 1, 2]);

    let other = Arc::new(Venue {
        line: OTHER_LINE,
        production: false,
    });
    let refused = server
        .source()
        .await
        .beside(other)
        .expect_err("another line");
    assert_eq!(
        refused.to_string(),
        format!(
            "invalid request: a server's {EXCHANGE} markets cannot be read beside {OTHER_LINE}: \
             a source and the exchange it is paired with are of one product line"
        )
    );
}

#[test]
fn a_clients_failure_is_read_in_the_kinds_the_engines_wait_out_or_end_on() {
    use crate::protocol::{ErrorBody, ErrorCode};

    for (code, kind) in [
        (ErrorCode::Unauthorized, ExchangeErrorKind::Unauthorized),
        (ErrorCode::NotFound, ExchangeErrorKind::UnknownSymbol),
        (ErrorCode::RateLimited, ExchangeErrorKind::RateLimited),
        (ErrorCode::Unavailable, ExchangeErrorKind::Unavailable),
        (ErrorCode::Internal, ExchangeErrorKind::OutcomeUnknown),
        (ErrorCode::InvalidRequest, ExchangeErrorKind::InvalidRequest),
        (ErrorCode::Conflict, ExchangeErrorKind::InvalidRequest),
        (ErrorCode::LimitExceeded, ExchangeErrorKind::InvalidRequest),
        (ErrorCode::Unrecognized, ExchangeErrorKind::Other),
    ] {
        let body = ErrorBody {
            code,
            message: "the server's own words".to_string(),
            supported: None,
            limit: None,
        };
        // The same over HTTP and in a session's frame.
        for refusal in [
            ClientError::Refused {
                status: 400,
                body: body.clone(),
            },
            ClientError::RefusedSession { body: body.clone() },
        ] {
            let read = exchange_error(refusal);
            assert_eq!(read.kind(), kind, "{code:?}");
            assert!(
                read.to_string().ends_with("the server's own words"),
                "{read}"
            );
        }
    }

    let url = "http://127.0.0.1:9/".to_string();
    let unreachable = exchange_error(ClientError::Unreachable {
        url: url.clone(),
        cause: "connection refused".to_string(),
    });
    assert_eq!(unreachable.kind(), ExchangeErrorKind::Transport);
    for unreadable in [
        ClientError::NotQuantForge {
            url: url.clone(),
            what: "answered in another tongue".to_string(),
        },
        ClientError::Damaged {
            url,
            what: "half a segment".to_string(),
        },
    ] {
        assert_eq!(
            exchange_error(unreadable).kind(),
            ExchangeErrorKind::InvalidResponse
        );
    }
    assert_eq!(
        exchange_error(ClientError::InvalidToken).kind(),
        ExchangeErrorKind::InvalidRequest
    );
}
