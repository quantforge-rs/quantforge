//! A range's answers played by hand: a segment read once however many
//! pages lie in it, and every answer no server of this crate gives refused
//! before a bar of it is handed on: a tip's bar outside the range or out of
//! order, a segment of another market, of another format, damaged, or
//! listed as what it does not hold; and a segment the server no longer
//! holds, which asking again mends.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::Query;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};

use super::*;
use crate::net::client::tests::{refusal, speaking};
use crate::protocol::ContentHash;
use crate::protocol::segments::{CandleRangeQuery, SEGMENT_FORMAT, SegmentEntry, SegmentRange};
use crate::storage::segments;

/// A segment of `market` that packs `candles`: how a range lists it, and
/// the bytes a server stores of it.
fn segment(market: &MarketId, candles: &[Candle]) -> (SegmentEntry, Vec<u8>) {
    let payload = segments::encode(candles).expect("a payload");
    let bytes = segments::compress(&payload).expect("a frame");
    let entry = SegmentEntry {
        hash: ContentHash::sha256(*segments::hash(&payload).digest()),
        format: SEGMENT_FORMAT,
        exchange: market.exchange.venue().as_str().to_string(),
        category: market.category().as_str().to_string(),
        symbol: market.symbol.as_str().to_string(),
        interval: market.interval.as_str().to_string(),
        range: SegmentRange {
            first_open_ms: candles.first().expect("a candle").open_time_ms,
            last_open_ms: candles.last().expect("a candle").open_time_ms,
            bar_count: u32::try_from(candles.len()).expect("a count"),
        },
        size_bytes: u64::try_from(bytes.len()).expect("a size"),
    };
    (entry, bytes)
}

/// A server that answers every range with `listed` and `tip`, whichever
/// bars were asked for, and sends `sent` for any segment, or says it holds
/// none where there is nothing to send. The count is of the segments it
/// was asked for.
fn answering(
    listed: Vec<SegmentEntry>,
    tip: Vec<Candle>,
    sent: Option<Vec<u8>>,
) -> (Router, Arc<AtomicUsize>) {
    let downloads = Arc::new(AtomicUsize::new(0));
    let counted = downloads.clone();
    let router = Router::new()
        .route(
            "/v1/candles",
            get(move |Query(query): Query<CandleRangeQuery>| {
                let (listed, tip) = (listed.clone(), tip.clone());
                async move { Json(answer(&query, listed, &tip)) }
            }),
        )
        .route(
            "/v1/segments/{hash}",
            get(move || {
                counted.fetch_add(1, Ordering::SeqCst);
                let sent = sent.clone();
                async move {
                    match sent {
                        Some(bytes) => Ok(bytes),
                        None => Err(refusal(
                            StatusCode::NOT_FOUND,
                            "not_found",
                            "the server holds no such segment",
                        )),
                    }
                }
            }),
        );
    (speaking(router), downloads)
}

/// What a source at a server played by `router` answers for the market's
/// bars of the minutes from `from` to `to`, and the server's URL.
async fn read(
    router: Router,
    from: i64,
    to: i64,
) -> (Result<Vec<Candle>, ExchangeError>, url::Url) {
    let (source, url) = source_at(router).await;
    let window = request(
        &market(),
        Some(T + from * MINUTE),
        Some(T + to * MINUTE),
        None,
    );
    (source.fetch_klines(&window).await, url)
}

/// The refusal of an answer played by `router`: an answer that cannot be
/// read, in the words after the server's URL.
async fn refused(router: Router, from: i64, to: i64) -> String {
    let (answer, url) = read(router, from, to).await;
    let refused = answer.expect_err("refused");
    assert_eq!(
        refused.kind(),
        ExchangeErrorKind::InvalidResponse,
        "{refused}"
    );
    let text = refused.to_string();
    let prefix = format!("invalid response: the server at {url} ");
    text.strip_prefix(&prefix)
        .unwrap_or_else(|| panic!("{text}"))
        .to_string()
}

#[tokio::test]
async fn a_segment_is_downloaded_once_however_many_pages_lie_in_it() {
    let market = market();
    let (entry, bytes) = segment(&market, &bars(0..=9));
    let (router, downloads) = answering(vec![entry], Vec::new(), Some(bytes));
    let (source, _) = source_at(router).await;

    let first = fetch(&source, 0, 4, None).await;
    assert_eq!(texts(&first), texts(&bars(0..=4)));
    let second = fetch(&source, 5, 11, None).await;
    assert_eq!(texts(&second), texts(&bars(5..=9)));
    assert_eq!(minutes(&fetch(&source, 0, 11, Some(3)).await), [0, 1, 2]);
    assert_eq!(downloads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_page_the_segments_fill_downloads_none_after_them_and_a_tip_follows_its_segments() {
    let market = market();
    let (entry, bytes) = segment(&market, &bars(0..=9));
    let (router, downloads) = answering(vec![entry.clone(), entry], bars(10..=11), Some(bytes));
    let (source, _) = source_at(router).await;
    // The second segment listed would bring the first one's bars again,
    // and is never asked for: the page is full.
    assert_eq!(
        minutes(&fetch(&source, 0, 11, Some(10)).await),
        (0..=9).collect::<Vec<_>>()
    );
    assert_eq!(downloads.load(Ordering::SeqCst), 1);

    let (entry, bytes) = segment(&market, &bars(0..=9));
    let (router, _) = answering(vec![entry], bars(10..=11), Some(bytes));
    let (source, _) = source_at(router).await;
    let whole = fetch(&source, 3, 11, None).await;
    assert_eq!(texts(&whole), texts(&bars(3..=11)));
}

#[tokio::test]
async fn a_tips_bar_outside_the_range_or_out_of_order_is_refused() {
    let named = named(&market());
    let (outside, _) = answering(Vec::new(), bars([50]), None);
    assert_eq!(
        refused(outside, 0, 10).await,
        format!(
            "answered a query for the bars of {named} that open from {} to {} with one that \
             opens at {}",
            T,
            T + 10 * MINUTE,
            T + 50 * MINUTE
        )
    );

    for second in [2, 1] {
        let (disordered, _) = answering(Vec::new(), bars([2, second]), None);
        assert_eq!(
            refused(disordered, 0, 10).await,
            format!(
                "listed the bar of {named} that opens at {} after the one that opens at {}: a \
                 range's bars come in the order they opened, each once",
                T + second * MINUTE,
                T + 2 * MINUTE
            )
        );
    }

    // A tip's bar that opens before the last of a segment's is out of
    // order too.
    let (entry, bytes) = segment(&market(), &bars(0..=5));
    let (overlapping, _) = answering(vec![entry], bars([5]), Some(bytes));
    assert!(
        refused(overlapping, 0, 10)
            .await
            .starts_with("listed the bar of")
    );
}

#[tokio::test]
async fn a_ranges_bar_that_is_none_of_its_markets_interval_is_refused() {
    let named = named(&market());
    let mut long = bar(3);
    long.close_time_ms += 1;
    let (lasting, _) = answering(Vec::new(), vec![bar(2), long], None);
    assert_eq!(
        refused(lasting, 0, 10).await,
        format!(
            "listed the bar of {named} that opens at {} with {} as its last millisecond, which \
             is not its open time plus its interval, less one",
            T + 3 * MINUTE,
            T + 4 * MINUTE
        )
    );

    let mut late = bar(3);
    late.open_time_ms += 1;
    late.close_time_ms += 1;
    let (off_grid, _) = answering(Vec::new(), vec![bar(2), late], None);
    assert_eq!(
        refused(off_grid, 0, 10).await,
        format!(
            "listed the bar of {named} that opens at {}, off the grid of the one that opens \
             at {}",
            T + 3 * MINUTE + 1,
            T + 2 * MINUTE
        )
    );

    // An answer's first bar is held to the grid of the newest bar the
    // source handed on, which a stream is held to in turn.
    let mut first_late = bar(3);
    first_late.open_time_ms += 1;
    first_late.close_time_ms += 1;
    let later = speaking(Router::new().route(
        "/v1/candles",
        get(move |Query(query): Query<CandleRangeQuery>| {
            let tip = match query.start_open_ms {
                T => bars(0..=2),
                _ => vec![first_late.clone()],
            };
            async move { Json(answer(&query, Vec::new(), &tip)) }
        }),
    ));
    let (source, url) = source_at(later).await;
    assert_eq!(minutes(&fetch(&source, 0, 2, None).await), [0, 1, 2]);
    let window = request(&market(), Some(T + 3 * MINUTE), Some(T + 10 * MINUTE), None);
    let off_grid = source
        .fetch_klines(&window)
        .await
        .expect_err("off the grid");
    assert_eq!(
        off_grid.to_string(),
        format!(
            "invalid response: the server at {url} listed the bar of {named} that opens at {}, \
             off the grid of the one that opens at {}",
            T + 3 * MINUTE + 1,
            T + 2 * MINUTE
        )
    );

    // A segment's bars are held to it as a tip's are.
    let mut packed = bars(0..=5);
    packed[4].close_time_ms -= 1;
    let (entry, bytes) = segment(&market(), &packed);
    let (in_a_segment, _) = answering(vec![entry], Vec::new(), Some(bytes));
    assert!(
        refused(in_a_segment, 0, 10)
            .await
            .ends_with("which is not its open time plus its interval, less one")
    );
}

#[tokio::test]
async fn a_segment_of_another_market_or_another_format_is_refused_before_it_is_downloaded() {
    let market = market();
    let (mut foreign, bytes) = segment(&market, &bars(0..=5));
    foreign.symbol = unstored().symbol.as_str().to_string();
    let hash = foreign.hash;
    let (router, downloads) = answering(vec![foreign], Vec::new(), Some(bytes.clone()));
    assert_eq!(
        refused(router, 0, 10).await,
        format!(
            "listed segment {hash} of {} among the bars of {}",
            named(&unstored()),
            named(&market)
        )
    );
    assert_eq!(downloads.load(Ordering::SeqCst), 0);

    let (mut later, _) = segment(&market, &bars(0..=5));
    later.format = 2;
    let (router, downloads) = answering(vec![later], Vec::new(), Some(bytes));
    assert_eq!(
        refused(router, 0, 10).await,
        format!("listed segment {hash} in format 2, and this build reads format 1")
    );
    assert_eq!(downloads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_segment_that_is_not_what_the_range_listed_is_refused() {
    let market = market();
    let (listed, bytes) = segment(&market, &bars(0..=5));
    let hash = listed.hash;

    // Bytes of another size than the one listed.
    let mut longer = bytes.clone();
    longer.push(0);
    let (router, _) = answering(vec![listed.clone()], Vec::new(), Some(longer));
    assert_eq!(
        refused(router, 0, 10).await,
        format!(
            "sent segment {hash} as {} bytes, where the range lists {} bytes",
            bytes.len() + 1,
            bytes.len()
        )
    );

    // Another segment's bytes, under this one's name and its own size.
    let (other, others) = segment(&market, &bars(20..=25));
    let mut renamed = listed.clone();
    renamed.size_bytes = other.size_bytes;
    let (router, _) = answering(vec![renamed], Vec::new(), Some(others));
    assert_eq!(
        refused(router, 0, 10).await,
        format!(
            "sent segment {hash} damaged: the payload hashes to {}, not to {hash}",
            other.hash
        )
    );

    // The segment itself, listed as holding a bar more than it does.
    let mut miscounted = listed;
    miscounted.range.bar_count = 7;
    let (router, _) = answering(vec![miscounted], Vec::new(), Some(bytes));
    assert_eq!(
        refused(router, 0, 10).await,
        format!(
            "listed segment {hash} as 7 bars that open from {} to {}, which is not what it holds",
            T,
            T + 5 * MINUTE
        )
    );
}

#[tokio::test]
async fn a_segment_the_server_no_longer_holds_is_a_failure_that_asking_again_mends() {
    let (listed, _) = segment(&market(), &bars(0..=5));
    let (router, downloads) = answering(vec![listed], Vec::new(), None);
    let (answer, _) = read(router, 0, 10).await;
    let gone = answer.expect_err("no segment");
    assert_eq!(gone.kind(), ExchangeErrorKind::Unavailable);
    assert!(
        gone.to_string()
            .contains("the server holds no such segment"),
        "{gone}"
    );
    assert_eq!(downloads.load(Ordering::SeqCst), 1);
}
