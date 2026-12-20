//! Exchange order lifecycle: order side and status, individual fills, and
//! the exchange-reported order and account-trade records. The status is
//! the parity matrix's `spot_order` machine, and [`lifecycle`] moves an
//! order along it, report by report, leaving the journal's rows.

pub mod lifecycle;

use super::{ModelError, Symbol, TimestampMs, VenueOrderId, VenueTradeId};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Buy => "BUY",
            Self::Sell => "SELL",
        }
    }

    pub fn opposite(self) -> Self {
        match self {
            Self::Buy => Self::Sell,
            Self::Sell => Self::Buy,
        }
    }
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Side {
    type Err = ModelError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_uppercase().as_str() {
            "BUY" => Ok(Self::Buy),
            "SELL" => Ok(Self::Sell),
            other => Err(ModelError::InvalidSide(other.to_string())),
        }
    }
}

/// How long a limit order rests on the book: until it is cancelled
/// (`GTC`), for what fills at once and no longer (`IOC`, the rest
/// expires), or not at all unless it fills whole at once (`FOK`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TimeInForce {
    Gtc,
    Ioc,
    Fok,
}

impl TimeInForce {
    pub const ALL: [Self; 3] = [Self::Gtc, Self::Ioc, Self::Fok];

    /// The wire form: `GTC`, `IOC` or `FOK`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gtc => "GTC",
            Self::Ioc => "IOC",
            Self::Fok => "FOK",
        }
    }
}

impl fmt::Display for TimeInForce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TimeInForce {
    type Err = ModelError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_uppercase().as_str() {
            "GTC" => Ok(Self::Gtc),
            "IOC" => Ok(Self::Ioc),
            "FOK" => Ok(Self::Fok),
            _ => Err(ModelError::InvalidTimeInForce(value.to_string())),
        }
    }
}

/// Where an order stands, as the parity matrix's `spot_order` machine
/// names it: recorded and not yet answered (`PENDING_NEW`), resting
/// (`NEW`), filled in part, or final. `UNKNOWN` is none of its states: it
/// marks a status no mapping knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OrderStatus {
    New,
    PartiallyFilled,
    Filled,
    Canceled,
    Rejected,
    Expired,
    PendingNew,
    Unknown,
}

impl OrderStatus {
    /// Where every order starts: recorded before its request, which
    /// nothing has answered yet.
    pub const INITIAL: Self = Self::PendingNew;

    /// The machine's states; `UNKNOWN` is none of them.
    pub const ALL: [Self; 7] = [
        Self::PendingNew,
        Self::New,
        Self::PartiallyFilled,
        Self::Filled,
        Self::Canceled,
        Self::Rejected,
        Self::Expired,
    ];

    /// Every move the machine allows. An order refused is refused before
    /// it rests, and one that has filled in part never goes back.
    pub const TRANSITIONS: [(Self, Self); 13] = [
        (Self::PendingNew, Self::New),
        (Self::PendingNew, Self::PartiallyFilled),
        (Self::PendingNew, Self::Filled),
        (Self::PendingNew, Self::Canceled),
        (Self::PendingNew, Self::Rejected),
        (Self::PendingNew, Self::Expired),
        (Self::New, Self::PartiallyFilled),
        (Self::New, Self::Filled),
        (Self::New, Self::Canceled),
        (Self::New, Self::Expired),
        (Self::PartiallyFilled, Self::Filled),
        (Self::PartiallyFilled, Self::Canceled),
        (Self::PartiallyFilled, Self::Expired),
    ];

    /// A status as an exchange words it. An order that self-trade
    /// prevention ended, `EXPIRED_IN_MATCH`, can fill no more: it is
    /// expired.
    pub fn from_exchange(value: &str) -> Self {
        match value.trim().to_ascii_uppercase().as_str() {
            "NEW" => Self::New,
            "PARTIALLY_FILLED" => Self::PartiallyFilled,
            "FILLED" => Self::Filled,
            "CANCELED" => Self::Canceled,
            "REJECTED" => Self::Rejected,
            "EXPIRED" | "EXPIRED_IN_MATCH" => Self::Expired,
            "PENDING_NEW" => Self::PendingNew,
            _ => Self::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::New => "NEW",
            Self::PartiallyFilled => "PARTIALLY_FILLED",
            Self::Filled => "FILLED",
            Self::Canceled => "CANCELED",
            Self::Rejected => "REJECTED",
            Self::Expired => "EXPIRED",
            Self::PendingNew => "PENDING_NEW",
            Self::Unknown => "UNKNOWN",
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Filled | Self::Canceled | Self::Rejected | Self::Expired
        )
    }

    pub fn can_move_to(self, to: Self) -> bool {
        Self::TRANSITIONS.contains(&(self, to))
    }
}

impl fmt::Display for OrderStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A state as the journal's columns spell it, exactly: `UNKNOWN`, which
/// no row holds, and any other spelling are refused.
impl FromStr for OrderStatus {
    type Err = ModelError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == value)
            .ok_or_else(|| ModelError::InvalidIdentifier {
                what: "order state",
                value: value.to_string(),
                rule: "PENDING_NEW, NEW, PARTIALLY_FILLED, FILLED, CANCELED, REJECTED or EXPIRED",
            })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fill {
    pub price: Decimal,
    pub qty: Decimal,
    pub commission: Decimal,
    pub commission_asset: Option<String>,
    pub trade_id: Option<VenueTradeId>,
}

/// Exchange-reported order state.
///
/// `executed_qty`, `cumulative_quote_qty`, and `fills` are `None` when the
/// exchange response did not report them (e.g. ACK-style responses, or the
/// open-orders endpoint which never includes fills). `None` means
/// "not reported" and is deliberately distinct from a reported zero. The
/// venue's IDs are opaque text (ADR 0002 §2): a number on one venue, a
/// string on another, never computed with.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExchangeOrder {
    pub symbol: Symbol,
    pub side: Side,
    pub order_type: String,
    pub status: OrderStatus,
    pub order_id: Option<VenueOrderId>,
    pub client_order_id: Option<String>,
    pub requested_qty: Option<Decimal>,
    pub requested_quote_qty: Option<Decimal>,
    pub executed_qty: Option<Decimal>,
    pub cumulative_quote_qty: Option<Decimal>,
    pub avg_price: Option<Decimal>,
    pub transact_time_ms: Option<TimestampMs>,
    pub fills: Option<Vec<Fill>>,
    pub raw: serde_json::Value,
}

impl ExchangeOrder {
    pub fn average_price(&self) -> Option<Decimal> {
        if let Some(price) = self.avg_price {
            return Some(price);
        }
        match (self.executed_qty, self.cumulative_quote_qty) {
            (Some(executed), Some(cumulative)) if executed > Decimal::ZERO => {
                Some(cumulative / executed)
            }
            _ => None,
        }
    }

    /// Executed quantity minus fees charged in the base asset.
    ///
    /// Returns `None` when the exchange did not report the executed quantity
    /// or the fills, so callers must decide explicitly instead of assuming a
    /// fee-free fill. Fills without a `commission_asset` are treated as not
    /// charged in the base asset (under-deduction is surfaced by the fill
    /// itself, never invented).
    pub fn net_base_qty_after_base_fees(&self, base_asset: &str) -> Option<Decimal> {
        let executed = self.executed_qty?;
        let fills = self.fills.as_ref()?;
        let mut qty = executed;
        for fill in fills {
            if fill
                .commission_asset
                .as_deref()
                .map(|asset| asset.eq_ignore_ascii_case(base_asset))
                .unwrap_or(false)
            {
                qty -= fill.commission;
            }
        }
        Some(qty.max(Decimal::ZERO))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AccountTrade {
    pub symbol: Symbol,
    pub trade_id: VenueTradeId,
    pub order_id: VenueOrderId,
    pub side: Side,
    pub price: Decimal,
    pub qty: Decimal,
    pub quote_qty: Decimal,
    pub commission: Decimal,
    pub commission_asset: Option<String>,
    pub time_ms: TimestampMs,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_in_force_reads_its_wire_form_in_any_case_and_refuses_anything_else() {
        for tif in TimeInForce::ALL {
            assert_eq!(tif.as_str().parse::<TimeInForce>().expect("parsed"), tif);
            let lower = format!(" {} ", tif.as_str().to_ascii_lowercase());
            assert_eq!(lower.parse::<TimeInForce>().expect("parsed"), tif);
            assert_eq!(tif.to_string(), tif.as_str());
        }
        let refused = "gtd".parse::<TimeInForce>().expect_err("refused");
        assert_eq!(
            refused.to_string(),
            "invalid time in force \"gtd\": expected gtc, ioc or fok"
        );
    }

    #[test]
    fn an_order_self_trade_prevention_ended_reads_as_expired_and_final() {
        let status = OrderStatus::from_exchange("EXPIRED_IN_MATCH");
        assert_eq!(status, OrderStatus::Expired);
        assert!(status.is_terminal());
        assert_eq!(OrderStatus::from_exchange("NEW"), OrderStatus::New);
        assert_eq!(
            OrderStatus::from_exchange("SOMETHING"),
            OrderStatus::Unknown
        );
    }

    #[test]
    fn order_average_price_falls_back_to_ratio() {
        let order = ExchangeOrder {
            symbol: Symbol::new("BTCUSDT").expect("symbol"),
            side: Side::Buy,
            order_type: "MARKET".to_string(),
            status: OrderStatus::Filled,
            order_id: Some(VenueOrderId::new("1").expect("order id")),
            client_order_id: Some("abc".to_string()),
            requested_qty: None,
            requested_quote_qty: Some(Decimal::from_str("100").expect("decimal")),
            executed_qty: Some(Decimal::from_str("0.01").expect("decimal")),
            cumulative_quote_qty: Some(Decimal::from_str("100").expect("decimal")),
            avg_price: None,
            transact_time_ms: Some(1),
            fills: Some(Vec::new()),
            raw: serde_json::json!({}),
        };

        assert_eq!(
            order.average_price(),
            Some(Decimal::from_str("10000").expect("decimal"))
        );
    }
}
