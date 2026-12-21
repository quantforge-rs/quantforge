//! Binance Spot's user data stream: an account's orders and balances, pushed
//! on a connection of the WebSocket API once it is subscribed
//! ([`UserDataStream`]).
//!
//! The subscription is `userDataStream.subscribe.signature`, one signed call
//! that any type of API key may make, an HMAC key among them, and that
//! leaves the connection itself unauthenticated. The answer names the
//! subscription, and every event comes under that name: one of another
//! subscription is not this stream's. Binance retired the listen keys that
//! came before it on 2026-02-20 for Spot, the REST endpoints that made and
//! kept them and the WebSocket API's own calls for them alike, so nothing
//! here makes one, extends one or closes one. That is a decision about Spot
//! alone: a futures stream is another API, with its own audit (QUA-188).
//!
//! The stream ends where the connection does, which Binance closes at the
//! 24-hour mark and [`super::socket`] closes before; where Binance announces
//! with `serverShutdown` that it soon will; and where it ends the
//! subscription, `eventStreamTerminated`. It fails where the connection
//! breaks off or falls silent, on an event it cannot read, and on an error
//! Binance sends of its own accord, as it ends a session whose API key is
//! revoked. None is taken up again on the same connection: the caller opens
//! another, whose subscription is signed anew.

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tracing::{debug, info};

use super::convert::{average_price, parse_decimal};
use super::socket::{Limits, Read, Socket};
use super::transport::{Frame, Transport};
use super::types::{
    BinanceAccountPosition, BinanceExecutionReport, BinanceFundsMoved, BinanceStreamEvent,
    BinanceSubscribed,
};
use crate::ports::{StreamEnd, UserDataStream, UserDataUpdate};
use crate::{
    AccountTrade, AssetBalance, ExchangeError, ExchangeOrder, OrderStatus, OrderUpdate, Side,
    Symbol, UserDataEvent, VenueOrderId, VenueTradeId,
};
use rust_decimal::Decimal;

/// What the connection carries, as an error names it.
const WHAT: &str = "user data stream";

/// The call that subscribes a connection to the account behind an API key.
const SUBSCRIBE: &str = "userDataStream.subscribe.signature";

/// A connection to the WebSocket API of `transport`'s endpoint, opened and
/// subscribed now to the account behind its credentials, which ends and
/// fails within `limits`.
pub(super) async fn open(
    transport: &Transport,
    limits: Limits,
) -> Result<BinanceUserDataStream, ExchangeError> {
    if !transport.is_signed() {
        return Err(ExchangeError::MissingCredentials);
    }
    let mut socket = transport.connect(WHAT, limits).await?;
    let answered = transport.call(&mut socket, SUBSCRIBE).await?;
    let subscribed: BinanceSubscribed =
        serde_json::from_value(answered).map_err(|err| ExchangeError::InvalidResponse {
            message: format!("binance's answer to {SUBSCRIBE} could not be read: {err}"),
        })?;
    info!(
        subscription = subscribed.subscription_id,
        "subscribed to binance's user data stream"
    );
    Ok(BinanceUserDataStream {
        transport: transport.clone(),
        socket,
        id: subscribed.subscription_id,
        name: subscribed.subscription_id.to_string(),
        ended: None,
    })
}

/// A connection subscribed to one account's user data.
#[derive(Debug)]
pub(super) struct BinanceUserDataStream {
    transport: Transport,
    socket: Socket,
    id: i64,
    /// `id` as text.
    name: String,
    /// How Binance ended the stream, kept from the event that says so on: a
    /// call dropped as it closes the connection leaves it to the next one.
    ended: Option<StreamEnd>,
}

#[async_trait]
impl UserDataStream for BinanceUserDataStream {
    fn subscription(&self) -> &str {
        &self.name
    }

    async fn next_update(&mut self) -> Result<UserDataUpdate, ExchangeError> {
        loop {
            if let Some(end) = self.ended {
                self.socket.close().await;
                return Ok(UserDataUpdate::Ended(end));
            }
            let text = match self.socket.next().await? {
                Read::Text(text) => text,
                Read::Lifetime => return Ok(UserDataUpdate::Ended(StreamEnd::Lifetime)),
                Read::Closed => return Ok(UserDataUpdate::Ended(StreamEnd::Closed)),
            };
            let (subscription, event) =
                match self.transport.read_frame(WHAT, text.as_str(), None)? {
                    Frame::Event {
                        subscription,
                        event,
                    } => (subscription, event),
                    Frame::Answer { result, .. } => {
                        // An error nobody asked for ends the stream; no call
                        // is waited for here, so any other answer is old.
                        result?;
                        continue;
                    }
                };
            match read_event(self.id, subscription, event)? {
                Event::Update(update) => return Ok(UserDataUpdate::Event(update)),
                Event::Ended(end) => {
                    debug!(subscription = self.id, %end, "binance's user data stream ended");
                    self.ended = Some(end);
                }
                Event::Other => {}
            }
        }
    }
}

/// What an event says to the stream that reads it.
#[derive(Debug, PartialEq)]
enum Event {
    Update(UserDataEvent),
    Ended(StreamEnd),
    /// Another subscription's, or a kind no reader of the stream follows,
    /// such as an order list's.
    Other,
}

/// Reads `event`, which came under `subscription`, for the stream whose
/// subscription is `ours`.
fn read_event(ours: i64, subscription: Option<i64>, event: Value) -> Result<Event, ExchangeError> {
    let kind: BinanceStreamEvent = read(&event, None)?;
    let kind = kind.event_type.as_str();
    // About the connection, which carries every subscription on it.
    if kind == "serverShutdown" {
        return Ok(Event::Ended(StreamEnd::Shutdown));
    }
    if subscription != Some(ours) {
        debug!(
            ?subscription,
            ours, kind, "an event of another subscription: passed over"
        );
        return Ok(Event::Other);
    }
    Ok(match kind {
        "executionReport" => {
            let report: BinanceExecutionReport = read(&event, Some(kind))?;
            let update = order_update(report, event)?;
            Event::Update(UserDataEvent::Order(Box::new(update)))
        }
        "outboundAccountPosition" => {
            let position: BinanceAccountPosition = read(&event, Some(kind))?;
            let balances = position
                .balances
                .into_iter()
                .map(|balance| {
                    Ok(AssetBalance {
                        asset: balance.asset,
                        free: parse_decimal(&balance.free, "B.f")?,
                        locked: parse_decimal(&balance.locked, "B.l")?,
                    })
                })
                .collect::<Result<_, ExchangeError>>()?;
            Event::Update(UserDataEvent::Balances {
                balances,
                time_ms: position.updated,
            })
        }
        "balanceUpdate" | "externalLockUpdate" => {
            let moved: BinanceFundsMoved = read(&event, Some(kind))?;
            Event::Update(UserDataEvent::Moved {
                asset: moved.asset,
                time_ms: moved.time,
            })
        }
        "eventStreamTerminated" => Event::Ended(StreamEnd::Terminated),
        _ => {
            debug!(kind, "an event no run follows: passed over");
            Event::Other
        }
    })
}

/// `event` as a `T`; `kind` is the event's, once it is known. The error says
/// the kind and what of the event's form is not as expected, and nothing
/// the event holds: it is an account's orders or balances, on any market
/// and in any asset, and the error is warned of and kept in the account log
/// of a run that trades two of them.
fn read<T: DeserializeOwned>(event: &Value, kind: Option<&str>) -> Result<T, ExchangeError> {
    T::deserialize(event).map_err(|err| ExchangeError::InvalidResponse {
        message: match kind {
            Some(kind) => format!(
                "an event of binance's {WHAT} could not be read ({kind}): {}",
                unexpected(&err)
            ),
            None => format!(
                "an event of binance's {WHAT} could not be read: {}",
                unexpected(&err)
            ),
        },
    })
}

/// What `err` says is not as expected of an event's form. A field it lacks
/// is named in serde's words. A value it could not take is not: serde
/// quotes it, so only what was expected in its place is said.
fn unexpected(err: &serde_json::Error) -> String {
    let said = err.to_string();
    if said.starts_with("missing field ") {
        return said;
    }
    match said.rsplit_once(", expected ") {
        Some((_, expected)) => format!("a value that is not {expected}"),
        None => "its form is not the expected one".to_string(),
    }
}

/// An `executionReport` that says `what` in place of what it has to: by the
/// field's name, and never by its value or the order's IDs, as [`read`]
/// does.
fn misreported(what: &str) -> ExchangeError {
    ExchangeError::InvalidResponse {
        message: format!(
            "an event of binance's {WHAT} could not be read (executionReport): {what}"
        ),
    }
}

/// The order `report` is of, as it stands after it, and the trade that
/// moved it where it reports one. `event` is the report as it came.
fn order_update(
    report: BinanceExecutionReport,
    event: Value,
) -> Result<OrderUpdate, ExchangeError> {
    let symbol = Symbol::new(report.symbol).map_err(|_| misreported("`s` is not a symbol"))?;
    let side = report
        .side
        .parse::<Side>()
        .map_err(|_| misreported("`S` is not a side"))?;
    let order_id = VenueOrderId::new(report.order_id.to_string())
        .map_err(|_| misreported("`i` is not an order's ID"))?;
    let executed_qty = parse_decimal(&report.executed_qty, "z")?;
    let cumulative_quote_qty = parse_decimal(&report.cumulative_quote_qty, "Z")?;
    let requested_quote_qty = report
        .quote_order_qty
        .as_deref()
        .map(|value| parse_decimal(value, "Q"))
        .transpose()?
        .filter(|value| *value > Decimal::ZERO);

    let trade = (report.execution_type == "TRADE")
        .then(|| {
            Ok::<_, ExchangeError>(AccountTrade {
                symbol: symbol.clone(),
                trade_id: VenueTradeId::new(report.trade_id.to_string())
                    .map_err(|_| misreported("`t` is not a trade's ID"))?,
                order_id: order_id.clone(),
                side,
                price: parse_decimal(&report.last_price, "L")?,
                qty: parse_decimal(&report.last_qty, "l")?,
                quote_qty: parse_decimal(&report.last_quote_qty, "Y")?,
                commission: report
                    .commission
                    .as_deref()
                    .map(|value| parse_decimal(value, "n"))
                    .transpose()?
                    .ok_or_else(|| misreported("a trade without its commission, `n`"))?,
                commission_asset: report.commission_asset.clone(),
                time_ms: report.transact_time,
            })
        })
        .transpose()?;

    // A cancel's report has the cancel's client ID in `c` and the order's in
    // `C`, which is empty on every other.
    let client_order_id = report
        .orig_client_order_id
        .filter(|id| !id.is_empty())
        .unwrap_or(report.client_order_id);
    Ok(OrderUpdate {
        order: ExchangeOrder {
            symbol,
            side,
            order_type: report.order_type,
            status: OrderStatus::from_exchange(&report.status),
            order_id: Some(order_id),
            client_order_id: Some(client_order_id),
            requested_qty: Some(parse_decimal(&report.qty, "q")?),
            requested_quote_qty,
            executed_qty: Some(executed_qty),
            cumulative_quote_qty: Some(cumulative_quote_qty),
            avg_price: average_price(Some(executed_qty), Some(cumulative_quote_qty)),
            transact_time_ms: Some(report.transact_time),
            fills: None,
            raw: event,
        },
        trade,
    })
}

#[cfg(test)]
pub(crate) mod tests;
