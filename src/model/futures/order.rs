//! Futures orders (ADR 0002 §7, §9): the market entry, the reduce-only
//! close, what a venue answers when it accepts one, and what queries and
//! streams report afterwards. An acknowledgement carries no status and no
//! fills, so it can never stand in for a fill; only an order or a fill read
//! back from the venue can.

use super::{ClientOrderId, FuturesInstrument, OrderLeg, TriggerBasis};
use crate::model::{
    InstrumentId, ModelError, Money, PositionSide, Price, Quantity, Side, TimestampMs,
    VenueOrderId, VenueTradeId,
};
use serde::{Deserialize, Serialize};

/// A stop sent with the entry order, where the venue supports attaching
/// one; otherwise the stop is placed after the first fill.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachedStop {
    pub trigger_price: Price,
    pub basis: TriggerBasis,
}

/// A market order that opens or adds to a position: the only order that
/// creates exposure.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryOrder {
    instrument: InstrumentId,
    side: PositionSide,
    quantity: Quantity,
    client_order_id: ClientOrderId,
    attached_stop: Option<AttachedStop>,
}

impl EntryOrder {
    /// Refuses an instrument outside the universe, a quantity in the wrong
    /// unit or of zero, one the instrument's market orders do not take, and
    /// a client ID that is not an entry's.
    ///
    /// The instrument is the venue's listing as its caller holds it now, so
    /// this is where an entry's quantity is held to the venue's rules one
    /// last time before it is sent: a whole number of market-order steps,
    /// within the market-order minimum and maximum. A quantity that sizing
    /// floored on an older listing's step is refused here, never rounded:
    /// the entry is sized again.
    pub fn new(
        instrument: &FuturesInstrument,
        side: PositionSide,
        quantity: Quantity,
        client_order_id: ClientOrderId,
        attached_stop: Option<AttachedStop>,
    ) -> Result<Self, ModelError> {
        instrument
            .universe()
            .map_err(|refusal| ModelError::UnsupportedInstrument {
                instrument: instrument.id().to_string(),
                reason: refusal.to_string(),
            })?;
        let quantity = positive(
            "order quantity",
            quantity.in_unit_of(instrument.category())?,
        )?;
        takes_at_market(instrument, quantity)?;
        expect_leg(&client_order_id, &[OrderLeg::Entry])?;
        Ok(Self {
            instrument: instrument.id().clone(),
            side,
            quantity,
            client_order_id,
            attached_stop,
        })
    }

    pub fn instrument(&self) -> &InstrumentId {
        &self.instrument
    }

    pub const fn side(&self) -> PositionSide {
        self.side
    }

    pub const fn quantity(&self) -> Quantity {
        self.quantity
    }

    pub fn client_order_id(&self) -> &ClientOrderId {
        &self.client_order_id
    }

    pub const fn attached_stop(&self) -> Option<AttachedStop> {
        self.attached_stop
    }
}

/// A reduce-only market order that closes some or all of a position. It
/// can never open or reverse one, so it needs no universe check: a
/// position on a delisting instrument must still close.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloseOrder {
    instrument: InstrumentId,
    closes: PositionSide,
    quantity: Quantity,
    client_order_id: ClientOrderId,
}

impl CloseOrder {
    /// `closes` is the side of the position being closed.
    pub fn new(
        instrument: InstrumentId,
        closes: PositionSide,
        quantity: Quantity,
        client_order_id: ClientOrderId,
    ) -> Result<Self, ModelError> {
        let quantity = positive(
            "order quantity",
            quantity.in_unit_of(instrument.category())?,
        )?;
        expect_leg(&client_order_id, &[OrderLeg::Close])?;
        Ok(Self {
            instrument,
            closes,
            quantity,
            client_order_id,
        })
    }

    pub fn instrument(&self) -> &InstrumentId {
        &self.instrument
    }

    pub const fn closes(&self) -> PositionSide {
        self.closes
    }

    pub const fn quantity(&self) -> Quantity {
        self.quantity
    }

    pub fn client_order_id(&self) -> &ClientOrderId {
        &self.client_order_id
    }
}

/// Refuses a quantity `instrument`'s market orders do not take: one off
/// their step, below their minimum or above their maximum.
fn takes_at_market(instrument: &FuturesInstrument, quantity: Quantity) -> Result<(), ModelError> {
    let spec = instrument.spec();
    let symbol = &spec.id.symbol;
    let (step, least, most) = (spec.market_step, spec.market_min_qty, spec.market_max_qty);
    let on_step = quantity
        .value()
        .checked_rem(step.value())
        .is_some_and(|rest| rest.is_zero());
    if !on_step {
        return Err(ModelError::InvalidAmount {
            what: "order quantity",
            value: format!("{quantity} of {symbol}, whose market orders step by {step}"),
            rule: "a whole number of steps",
        });
    }
    if quantity.value() < least.value() || quantity.value() > most.value() {
        return Err(ModelError::InvalidAmount {
            what: "order quantity",
            value: format!("{quantity} of {symbol}, whose market orders take {least} to {most}"),
            rule: "within the instrument's market-order limits",
        });
    }
    Ok(())
}

/// Refuses a zero quantity, naming it `what`.
pub(super) fn positive(what: &'static str, quantity: Quantity) -> Result<Quantity, ModelError> {
    if quantity.is_zero() {
        return Err(ModelError::InvalidAmount {
            what,
            value: quantity.to_string(),
            rule: "positive",
        });
    }
    Ok(quantity)
}

/// Refuses a client ID whose leg is not one of `legs`.
pub(super) fn expect_leg(id: &ClientOrderId, legs: &[OrderLeg]) -> Result<(), ModelError> {
    if !legs.contains(&id.leg()) {
        return Err(ModelError::InvalidIdentifier {
            what: "client order id",
            value: id.to_string(),
            rule: "its leg does not match the order",
        });
    }
    Ok(())
}

/// What a venue answers when it accepts an order: the IDs, and nothing
/// about status or fills.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderAck {
    pub client_order_id: ClientOrderId,
    pub venue_order_id: Option<VenueOrderId>,
    pub acknowledged_at_ms: TimestampMs,
}

/// One attempt of an operation: the ID it was sent with and when. ADR 0002
/// §9's bounds are timed from `sent_at_ms`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderAttempt {
    pub client_order_id: ClientOrderId,
    pub sent_at_ms: TimestampMs,
}

/// Who placed an order: an account holder (QuantForge or the operator), or
/// the venue itself when it liquidates or deleverages a position.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OrderOrigin {
    Client,
    Liquidation,
    Adl,
}

/// Who cancelled an order, where the venue says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CancelAttribution {
    /// The account's user, through any interface.
    ByUser,
    /// The venue, such as an expiry after the position closed.
    BySystem,
    /// The venue does not say.
    Unattributed,
}

/// An order's status, normalized across venues.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FuturesOrderStatus {
    New,
    PartiallyFilled,
    Filled,
    Canceled(CancelAttribution),
    Rejected,
    Expired,
}

impl FuturesOrderStatus {
    /// Whether the order can still fill.
    pub const fn is_final(self) -> bool {
        !matches!(self, Self::New | Self::PartiallyFilled)
    }
}

/// Where a record came from: a query answered, or a private stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RecordSource {
    Query,
    Stream,
}

/// An order as the venue reports it. Its client ID stays raw text: one
/// that QuantForge did not issue is someone else's order, never an error.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FuturesOrder {
    pub instrument: InstrumentId,
    pub venue_order_id: VenueOrderId,
    pub client_id: Option<String>,
    pub side: Side,
    pub reduce_only: bool,
    pub origin: OrderOrigin,
    pub status: FuturesOrderStatus,
    pub requested: Quantity,
    pub filled: Quantity,
    pub average_price: Option<Price>,
    pub source: RecordSource,
    pub updated_at_ms: TimestampMs,
}

impl FuturesOrder {
    /// The client ID read as QuantForge's, or `None` for anyone else's.
    pub fn client_order_id(&self) -> Option<ClientOrderId> {
        self.client_id
            .as_deref()
            .and_then(ClientOrderId::parse_ours)
    }
}

/// The answer to a query by client ID. "Not found" proves nothing until
/// ADR 0002 §9's propagation delay has passed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderLookup {
    Found(Box<FuturesOrder>),
    NotFound { queried_at_ms: TimestampMs },
}

/// What a venue guarantees about finding an order by its client ID: whether
/// the propagation delay is enough for an accepted order to show up
/// (verified per venue, family and environment), and how long an order
/// that ended unfilled stays findable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct OrderLookupGuarantee {
    pub visibility_verified: bool,
    pub unfilled_retention_ms: i64,
}

/// One fill, as the venue's trade records or private stream report it. A
/// funding payment is never a fill.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FuturesFill {
    pub trade_id: VenueTradeId,
    pub venue_order_id: VenueOrderId,
    /// Absent where the venue's trade records carry no client ID.
    pub client_id: Option<String>,
    pub instrument: InstrumentId,
    pub origin: OrderOrigin,
    pub side: Side,
    pub price: Price,
    pub quantity: Quantity,
    pub fee: Money,
    /// The venue's own realized PnL for the fill, where it reports one.
    pub realized_pnl: Option<Money>,
    pub time_ms: TimestampMs,
    pub source: RecordSource,
}

impl FuturesFill {
    /// The client ID read as QuantForge's, or `None`.
    pub fn client_order_id(&self) -> Option<ClientOrderId> {
        self.client_id
            .as_deref()
            .and_then(ClientOrderId::parse_ours)
    }

    /// The fill, told who placed its order by `orders` read back from the
    /// venue: where one of them is the fill's own, by its instrument and
    /// the venue's order ID, the fill takes that order's origin, and its
    /// client ID where the fill's own record carried none. A fill of none
    /// of them is unchanged.
    ///
    /// A venue whose trade records name an order by its ID alone reports
    /// every fill as an account holder's. Its own orders, a liquidation's
    /// and a deleveraging's, are read back apart, and say so of their fills
    /// here.
    #[must_use]
    pub fn told_by(mut self, orders: &[FuturesOrder]) -> Self {
        let own = orders.iter().find(|order| {
            order.instrument == self.instrument && order.venue_order_id == self.venue_order_id
        });
        if let Some(order) = own {
            self.origin = order.origin;
            self.client_id = self.client_id.or_else(|| order.client_id.clone());
        }
        self
    }
}

/// A venue's definitive refusal of one order: it answered, and nothing was
/// executed. It names the attempt it refused. Only the ports build one,
/// from an exchange error whose kind says so; a transport failure or an
/// unknown outcome never becomes one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejection {
    client_order_id: ClientOrderId,
    kind: &'static str,
    message: String,
}

impl Rejection {
    pub(crate) fn new(client_order_id: ClientOrderId, kind: &'static str, message: String) -> Self {
        Self {
            client_order_id,
            kind,
            message,
        }
    }

    /// The attempt the venue refused.
    pub fn client_order_id(&self) -> &ClientOrderId {
        &self.client_order_id
    }

    /// The exchange error kind, such as `insufficient_balance`.
    pub const fn kind(&self) -> &'static str {
        self.kind
    }

    pub fn message(&self) -> &str {
        &self.message
    }
}

#[cfg(test)]
mod tests;
