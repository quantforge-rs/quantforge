//! An instrument's prices as Binance's futures give them: the mark and index
//! prices of `premiumIndex`, the best bid and ask of `ticker/bookTicker`,
//! and the index a USD margin pool is measured at.
//!
//! - **The mark and the index are dated by Binance**, with the `time` their
//!   row states: a mark price Binance has stopped computing grows old, and
//!   is then no longer trusted.
//! - **The book is dated by when it was read.** Its own `time` is when it
//!   last changed, which on a quiet market is long ago though the quote
//!   still stands.
//! - **A price of 0 is none:** an index Binance does not compute, or a side
//!   of the book with no order on it. A mark price of 0 is an error.
//! - **The USD index** of an asset is USDⓈ-M's asset index `<asset>USD`, the
//!   one its multi-assets mode values collateral at, and on COIN-M the
//!   index price of the pair `<asset>USD`.
//!
//! USDⓈ-M answers a symbol with one object and COIN-M with an array, whose
//! rows are told apart by their symbol.

use serde::Deserialize;
use serde_json::Value;

use super::wire::{self, Exact, unreadable};
use crate::ExchangeError;
use crate::model::futures::{PriceSnapshot, UsdIndex};
use crate::model::{Asset, InstrumentId, Price, TimestampMs};

#[derive(Debug, Deserialize)]
struct Mark {
    symbol: String,
    /// The pair it is a contract of, which COIN-M alone states.
    pair: Option<String>,
    #[serde(rename = "markPrice")]
    mark_price: Exact,
    #[serde(rename = "indexPrice")]
    index_price: Exact,
    time: TimestampMs,
}

#[derive(Debug, Deserialize)]
struct Book {
    symbol: String,
    #[serde(rename = "bidPrice")]
    bid_price: Exact,
    #[serde(rename = "askPrice")]
    ask_price: Exact,
}

#[derive(Debug, Deserialize)]
struct AssetIndex {
    symbol: String,
    index: Exact,
    time: TimestampMs,
}

/// The name of the index that says what `asset` is worth in USD.
pub(super) fn usd_index_name(asset: &Asset) -> String {
    format!("{asset}USD")
}

/// `instrument`'s prices: its row of `mark`, and its row of `book`, which
/// was read at `quoted_at_ms`.
pub(super) fn snapshot(
    instrument: &InstrumentId,
    mark: Value,
    book: Value,
    quoted_at_ms: TimestampMs,
) -> Result<PriceSnapshot, ExchangeError> {
    let symbol = instrument.symbol.as_str();
    let marks: Vec<Mark> = wire::decode(Value::Array(wire::rows(mark)), "mark price")?;
    let books: Vec<Book> = wire::decode(Value::Array(wire::rows(book)), "book ticker")?;
    let mark = marks
        .into_iter()
        .find(|row| row.symbol == symbol)
        .ok_or_else(|| unreadable(format!("binance gave no mark price of {symbol}")))?;
    let book = books
        .into_iter()
        .find(|row| row.symbol == symbol)
        .ok_or_else(|| unreadable(format!("binance gave no book ticker of {symbol}")))?;
    Ok(PriceSnapshot {
        instrument: instrument.clone(),
        mark: positive(mark.mark_price, "mark price", symbol)?,
        index: mark.index_price.price(),
        marked_at_ms: mark.time,
        bid: book.bid_price.price(),
        ask: book.ask_price.price(),
        quoted_at_ms: Some(quoted_at_ms),
    })
}

/// USDⓈ-M's asset index of `asset`, out of the answer to a request for it.
pub(super) fn asset_index(asset: &Asset, answer: Value) -> Result<UsdIndex, ExchangeError> {
    let name = usd_index_name(asset);
    let rows: Vec<AssetIndex> = wire::decode(Value::Array(wire::rows(answer)), "asset index")?;
    let row = rows
        .into_iter()
        .find(|row| row.symbol == name)
        .ok_or_else(|| unreadable(format!("binance gave no asset index {name}")))?;
    Ok(UsdIndex {
        asset: asset.clone(),
        price: positive(row.index, "asset index", &name)?,
        source: format!("{name} asset index"),
        observed_at_ms: row.time,
    })
}

/// COIN-M's index price of the pair `<asset>USD`, out of the answer to a
/// request for the pair: every contract of the pair states it, and the
/// newest statement is taken.
pub(super) fn pair_index(asset: &Asset, answer: Value) -> Result<UsdIndex, ExchangeError> {
    let name = usd_index_name(asset);
    let rows: Vec<Mark> = wire::decode(Value::Array(wire::rows(answer)), "index price")?;
    let newest = rows
        .into_iter()
        .filter(|row| row.pair.as_deref() == Some(name.as_str()))
        .reduce(|newest, row| if row.time > newest.time { row } else { newest })
        .ok_or_else(|| unreadable(format!("binance gave no index price of {name}")))?;
    Ok(UsdIndex {
        asset: asset.clone(),
        price: positive(newest.index_price, "index price", &name)?,
        source: format!("{name} index price"),
        observed_at_ms: newest.time,
    })
}

fn positive(value: Exact, what: &str, of: &str) -> Result<Price, ExchangeError> {
    value
        .price()
        .ok_or_else(|| unreadable(format!("binance gave {of} a {what} of {}", value.0)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ExchangeId, Symbol};
    use serde_json::json;

    fn instrument(exchange: ExchangeId, symbol: &str, settle: &str) -> InstrumentId {
        let symbol = Symbol::new(symbol).expect("symbol");
        InstrumentId::new(exchange, symbol, Asset::new(settle).expect("asset"))
    }

    fn mark(symbol: &str, mark: &str, index: &str, time: i64) -> Value {
        json!({ "symbol": symbol, "pair": "BTCUSD", "markPrice": mark, "indexPrice": index, "time": time })
    }

    fn book(symbol: &str, bid: &str, ask: &str) -> Value {
        json!({ "symbol": symbol, "bidPrice": bid, "askPrice": ask, "time": 5 })
    }

    #[test]
    fn the_mark_keeps_binances_time_and_the_book_the_time_it_was_read() {
        let perpetual = instrument(ExchangeId::BinanceInverse, "BTCUSD_PERP", "BTC");
        let marks = json!([
            mark("BTCUSD_270326", "49000.1", "48719.06472803", 1_000),
            mark("BTCUSD_PERP", "48701.90000000", "48719.06472803", 2_000),
        ]);
        let books = json!([book("BTCUSD_PERP", "48690.9", "48691.0")]);
        let prices = snapshot(&perpetual, marks, books, 2_300).expect("prices");
        assert_eq!(prices.mark.to_string(), "48701.90000000");
        assert_eq!(prices.index.expect("index").to_string(), "48719.06472803");
        assert_eq!(
            (prices.marked_at_ms, prices.quoted_at_ms),
            (2_000, Some(2_300))
        );
        assert_eq!(prices.bid.expect("bid").to_string(), "48690.9");
        assert_eq!(prices.ask.expect("ask").to_string(), "48691.0");
    }

    #[test]
    fn a_price_of_zero_is_none_but_for_the_mark_and_another_symbols_row_is_no_answer() {
        let linear = instrument(ExchangeId::BinanceLinear, "BTCUSDT", "USDT");
        let empty = snapshot(
            &linear,
            mark("BTCUSDT", "48733.1", "0", 9),
            book("BTCUSDT", "0", "48728.50"),
            10,
        )
        .expect("prices");
        assert_eq!((empty.index, empty.bid), (None, None));
        assert!(empty.ask.is_some());
        for (marks, books, said) in [
            (
                mark("BTCUSDT", "0.00000000", "1", 9),
                book("BTCUSDT", "1", "2"),
                "invalid response: binance gave BTCUSDT a mark price of 0.00000000",
            ),
            (
                mark("ETHUSDT", "1", "1", 9),
                book("BTCUSDT", "1", "2"),
                "invalid response: binance gave no mark price of BTCUSDT",
            ),
            (
                mark("BTCUSDT", "1", "1", 9),
                book("ETHUSDT", "1", "2"),
                "invalid response: binance gave no book ticker of BTCUSDT",
            ),
        ] {
            let error = snapshot(&linear, marks, books, 10).expect_err("no prices");
            assert_eq!(error.to_string(), said);
        }
    }

    #[test]
    fn a_usd_index_names_which_of_binances_indexes_it_is_and_when_binance_stated_it() {
        let usdt = Asset::new("USDT").expect("asset");
        let answer =
            json!({ "symbol": "USDTUSD", "time": 1_798_422_780_000_i64, "index": "0.99932567" });
        let index = asset_index(&usdt, answer).expect("an index");
        assert_eq!(index.asset, usdt);
        assert_eq!(index.price.to_string(), "0.99932567");
        assert_eq!(index.source, "USDTUSD asset index");
        assert_eq!(index.observed_at_ms, 1_798_422_780_000);

        let btc = Asset::new("BTC").expect("asset");
        let pair = json!([
            mark("BTCUSD_PERP", "48701.9", "48719.06472803", 2_000),
            mark("BTCUSD_270326", "49000.1", "48720.00000000", 3_000),
        ]);
        let index = pair_index(&btc, pair).expect("an index");
        assert_eq!(index.price.to_string(), "48720.00000000");
        assert_eq!(index.source, "BTCUSD index price");
        assert_eq!(index.observed_at_ms, 3_000);
    }

    #[test]
    fn an_index_of_another_name_or_of_zero_is_no_index() {
        let usdt = Asset::new("USDT").expect("asset");
        for answer in [
            json!({ "symbol": "USDCUSD", "time": 1, "index": "1.0001" }),
            json!({ "symbol": "USDTUSD", "time": 1, "index": "0" }),
            json!([]),
        ] {
            assert!(asset_index(&usdt, answer).is_err());
        }
        let eth = Asset::new("ETH").expect("asset");
        let another_pair = json!([mark("BTCUSD_PERP", "1", "1", 1)]);
        assert_eq!(
            pair_index(&eth, another_pair)
                .expect_err("no index")
                .to_string(),
            "invalid response: binance gave no index price of ETHUSD"
        );
    }
}
