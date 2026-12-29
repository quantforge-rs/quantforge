//! What Binance pushes on an account's stream, read into the shared
//! contract's events. A frame is one event, named by its `e`, and is read
//! for what it says and no more.
//!
//! - **`ORDER_TRADE_UPDATE`** is an order as it stands after the event, and
//!   the trade that moved it where the event states one. The order is read
//!   as a query's row is ([`super::order_wire`]), and so is the trade, which
//!   here names its order's client ID as well: an order Binance placed
//!   itself says so of its own fills. A trade is handed on only where the
//!   event states all a fill has, its commission with the asset and what it
//!   realized among it. One that leaves any of that out is read from the
//!   account's trades, and no fee or PnL of zero is made up for it. The
//!   fill comes before its order, so that whoever sees an order as filled
//!   holds its last fill already.
//! - **`ACCOUNT_UPDATE`** is the wallets and the positions that the event
//!   names, each an update: what it does not name has not been said to
//!   change. USDⓈ-M's page has "only symbols of changed positions", and
//!   COIN-M's "all symbols"; neither is taken for a list of what the
//!   account holds, and a position stated with nothing held is an update
//!   like any other, never the evidence that it is flat. Its reason, `m`,
//!   says why a wallet moved: `ORDER` a trade, `FUNDING_FEE` funding, on the
//!   symbol the event names since 2026-08-07, and anything else under
//!   Binance's own word. Where the reason is `MARGIN_TYPE_CHANGE`, each
//!   position named states its margin type as a change of its settings.
//! - **`ACCOUNT_CONFIG_UPDATE`** is a leverage that changed, of the symbol
//!   in `ac`, or the multi-assets mode in `ai`, which USDⓈ-M alone has.
//! - **`ALGO_UPDATE`** is a conditional order as it stands, read as a
//!   query's row is ([`super::stop_wire`]): the stop it is, or nothing where
//!   it is no stop of a position. A stop that has triggered, or finished,
//!   says nothing of a fill: `ap` and `aq`, what its order did in the
//!   matching engine, are not read, and the fill is the order's to tell.
//!   USDⓈ-M's page of user data streams documents the event. COIN-M's lists
//!   none, though its change log announced it for 2026-11-27 and its schema
//!   catalog holds it: it is read the same on either line.
//! - **`CONDITIONAL_ORDER_TRIGGER_REJECT`** says Binance refused a
//!   conditional order as it triggered. USDⓈ-M's change log retired it on
//!   2025-12-15, for the reason an algo order's own event carries, and
//!   COIN-M's announced it as new on 2026-11-27. It names an order by a
//!   number of which no page says whose it is, so it is handed on as what
//!   it is, for the stops to be read back.
//! - **`MARGIN_CALL`** names the positions near liquidation.
//! - **`listenKeyExpired`** says the key the connection was opened by has
//!   ended, after which nothing more comes on it.
//! - **`TRADE_LITE`** repeats a trade with fewer fields, and
//!   `STRATEGY_UPDATE` and `GRID_UPDATE` are of Binance's own strategies:
//!   each is passed over, as is an event of a name this build does not
//!   know.
//!
//! A symbol is held to the line's own listing, by which an instrument's
//! settlement asset is known, and what an event says of a symbol the
//! listing does not hold is passed over, and named to the caller, who reads
//! the listing again. COIN-M's events name the account, `i`, which is held
//! to the one the route was opened for. `positionSide` stays here: an event
//! of one side is a hedge-mode account's, and cannot be read. No amount is
//! a float, and an event that cannot be read fails whole, since what it
//! said is then not known.

mod account;
mod frames;
mod orders;

use std::collections::HashMap;

use serde_json::Value;

use self::frames::{Named, Owned};
use super::products::Line;
use super::wire::{self, unreadable};
use crate::model::futures::PrivateEventKind;
use crate::model::{InstrumentId, TimestampMs};
use crate::{ExchangeError, ExchangeErrorKind};

/// A line's instruments by their symbols, as its listing gave them.
pub(super) type Listing = HashMap<String, InstrumentId>;

/// What one frame of an account's stream said.
#[derive(Debug, PartialEq)]
pub(super) struct Told {
    /// Binance's time for the event, `E`.
    pub(super) venue_time_ms: Option<TimestampMs>,
    pub(super) said: Said,
    /// The symbols it named that the listing does not hold: what it said
    /// of them was passed over.
    pub(super) unlisted: Vec<String>,
}

#[derive(Debug, PartialEq)]
pub(super) enum Said {
    /// The events it is, in the order they are handed on; none where it is
    /// an event that is passed over.
    Events(Vec<PrivateEventKind>),
    /// The key the connection was opened by has ended.
    KeyExpired,
}

/// One frame of an account's stream, being read.
struct Reading<'a> {
    line: &'a Line,
    listing: &'a Listing,
    /// The account the route was opened for, where Binance issued its ID.
    owner: Option<&'a str>,
    /// The event's name, as an error says it.
    kind: &'a str,
    unlisted: Vec<String>,
}

impl Reading<'_> {
    fn part<T: serde::de::DeserializeOwned>(&self, value: Value) -> Result<T, ExchangeError> {
        wire::decode(value, &format!("{} event", self.kind))
    }

    /// Refuses an event that names another account than the route's own.
    fn owned(&self, event: &Value) -> Result<(), ExchangeError> {
        let Owned { i } = self.part(event.clone())?;
        match (self.owner, i) {
            (Some(owner), Some(told)) if owner != told => Err(ExchangeError::api(
                ExchangeErrorKind::Unauthorized,
                None,
                format!(
                    "binance's {} account stream reports the account {told}, and this route was \
                     opened for account {owner}: open the profile's route again",
                    self.line.product.name
                ),
            )),
            _ => Ok(()),
        }
    }

    /// The instrument `symbol` names on this line, or `None`, with the
    /// symbol kept, where the listing does not hold it.
    fn instrument(&mut self, symbol: &str) -> Option<InstrumentId> {
        let listed = self.listing.get(symbol).cloned();
        if listed.is_none() && !self.unlisted.iter().any(|known| known == symbol) {
            self.unlisted.push(symbol.to_string());
        }
        listed
    }
}

/// Reads `text`, one frame of the stream of the account `owner` names, on
/// `line`, whose instruments are `listing`'s.
pub(super) fn read(
    text: &str,
    line: &Line,
    listing: &Listing,
    owner: Option<&str>,
) -> Result<Told, ExchangeError> {
    let stream = line.product.name;
    // What the frame held is an account's own, and stays out of the error.
    let unread = |what: &str| unreadable(format!("a frame of binance's {stream} {what}"));
    let event: Value = serde_json::from_str(text)
        .map_err(|_| unread("account stream is no JSON, so what it said is not known"))?;
    let named: Named = serde_json::from_value(event.clone())
        .map_err(|_| unread("account stream names no event, so what it said is not known"))?;
    let mut reading = Reading {
        line,
        listing,
        owner,
        kind: &named.e,
        unlisted: Vec::new(),
    };
    if matches!(
        named.e.as_str(),
        "ORDER_TRADE_UPDATE" | "ACCOUNT_UPDATE" | "MARGIN_CALL"
    ) {
        reading.owned(&event)?;
    }
    let said = match named.e.as_str() {
        "listenKeyExpired" => Said::KeyExpired,
        "ORDER_TRADE_UPDATE" => Said::Events(reading.order(event)?),
        "ACCOUNT_UPDATE" => Said::Events(reading.account(event)?),
        "ACCOUNT_CONFIG_UPDATE" => Said::Events(reading.config(event)?),
        "ALGO_UPDATE" => Said::Events(reading.algo(event)?),
        "CONDITIONAL_ORDER_TRIGGER_REJECT" => Said::Events(reading.rejected(event)?),
        "MARGIN_CALL" => Said::Events(reading.margin_call(event)?),
        // A trade's short form, and Binance's own strategies; and whatever
        // this build does not know by name.
        _ => Said::Events(Vec::new()),
    };
    Ok(Told {
        venue_time_ms: named.event_time,
        said,
        unlisted: reading.unlisted,
    })
}

#[cfg(test)]
mod tests;
