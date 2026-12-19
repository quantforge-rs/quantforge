//! Exchange-agnostic requests a connector serves: candle history, market
//! and limit orders, order cancels and lookups, and a resting order
//! cancelled and replaced. Each adapter maps them onto its own wire format;
//! nothing here names an exchange.

use super::{Interval, Side, Symbol, TimeInForce, TimestampMs, VenueOrderId};
use rust_decimal::Decimal;

#[derive(Clone, Debug)]
pub struct KlineRequest {
    pub symbol: Symbol,
    pub interval: Interval,
    pub start_time_ms: Option<TimestampMs>,
    pub end_time_ms: Option<TimestampMs>,
    pub limit: Option<u16>,
}

#[derive(Clone, Debug)]
pub struct MarketOrderRequest {
    pub symbol: Symbol,
    pub side: Side,
    pub quantity: Option<Decimal>,
    pub quote_order_qty: Option<Decimal>,
    pub new_client_order_id: Option<String>,
}

/// A limit order: `quantity` of the base asset at `price` or better,
/// resting as `time_in_force` says. Both amounts are sent as given, so a
/// caller fits them to the market's rules first
/// ([`super::SymbolRules::limit_order`]).
#[derive(Clone, Debug)]
pub struct LimitOrderRequest {
    pub symbol: Symbol,
    pub side: Side,
    pub quantity: Decimal,
    pub price: Decimal,
    pub time_in_force: TimeInForce,
    pub new_client_order_id: Option<String>,
}

#[derive(Clone, Debug)]
pub struct CancelOrderRequest {
    pub symbol: Symbol,
    pub order_id: Option<VenueOrderId>,
    pub client_order_id: Option<String>,
}

#[derive(Clone, Debug)]
pub struct OrderQueryRequest {
    pub symbol: Symbol,
    pub order_id: Option<VenueOrderId>,
    pub client_order_id: Option<String>,
}

/// A resting order cancelled and a limit order placed in its stead, in one
/// request: `cancel` names the order to cancel, and `replacement` the order
/// that takes its place, on the same symbol. The new order is placed only
/// once the cancel has taken effect, and only while the order cancelled had
/// filled nothing; each half is answered on its own
/// ([`crate::ports::CancelReplaceOutcome`]), and neither is assumed to
/// follow from the other.
#[derive(Clone, Debug)]
pub struct CancelReplaceRequest {
    pub cancel: CancelOrderRequest,
    pub replacement: LimitOrderRequest,
}
