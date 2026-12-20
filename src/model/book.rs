//! The top of a market's order book: its best bid and ask, as one read of
//! the exchange reported them.

use rust_decimal::Decimal;

use super::Symbol;

/// The best bid and the best ask of `symbol`'s order book, each with the
/// quantity resting at its price, in the base asset, as the exchange
/// reported them at one moment. A side the book holds nothing on is
/// reported as zero, price and quantity both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopOfBook {
    pub symbol: Symbol,
    pub bid_price: Decimal,
    pub bid_qty: Decimal,
    pub ask_price: Decimal,
    pub ask_qty: Decimal,
}
