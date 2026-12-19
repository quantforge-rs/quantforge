//! Binance Spot adapter, over its REST API and its market streams. The work
//! is split across private sibling modules — `transport` sends every
//! request, by Binance's clock, within its request weight, and again only
//! where that is safe; `client` names the Spot product it sends for;
//! `venue` implements the [`crate::ports`] connector traits on top of it,
//! and `orders` the trading connector, a cancel-replace among its orders;
//! `ws` reads a market's candles from its kline stream; `signing`
//! percent-encodes a query and signs it with HMAC-SHA256; `errors`
//! classifies Binance's error codes; and `types` and `convert` hold the
//! wire DTOs and their mapping onto domain types. Only [`BinanceSpotClient`] leaves this namespace; the
//! registry reaches the rest through its `REGISTRATION` entry.
//!
//! # Sources
//!
//! Binance's Spot API documentation, read on 2026-12-14:
//!
//! - the [changelog](https://developers.binance.com/en/docs/products/spot/CHANGELOG),
//!   last updated 2026-12-03, whose entry of 2025-12-17 percent-encodes a
//!   signed request's payload before it is signed from 2026-01-15 on;
//! - [General REST API Information](https://developers.binance.com/docs/binance-spot-api-docs/rest-api/request-security),
//!   last modified 2026-12-11: signing and its worked examples; the timing
//!   rules behind -1021; the `X-MBX-USED-WEIGHT-1M` header, the
//!   `Retry-After` in seconds that comes with a 429 or a 418, and bans of 2
//!   minutes to 3 days; and a 5xx, whose execution status is unknown;
//! - the [error codes](https://developers.binance.com/docs/binance-spot-api-docs/errors),
//!   last modified 2026-12-11.
//!
//! And, read on 2026-12-16, [WebSocket Streams](https://developers.binance.com/docs/binance-spot-api-docs/web-socket-streams),
//! last modified 2026-12-16: the stream hosts, the testnet's at
//! `wss://stream.testnet.binance.vision`; the combined stream's
//! `{"stream":…,"data":…}` frame; a connection that lasts 24 hours at most;
//! a ping every 20 seconds, and a disconnection where no pong comes within
//! a minute; the `serverShutdown` event that comes before a connection is
//! ended; 300 connections every 5 minutes for each IP; and the kline
//! stream's payload, whose `x` says whether its candle has closed.

mod client;
mod convert;
mod errors;
mod orders;
mod signing;
mod transport;
mod types;
mod venue;
mod ws;

pub use client::BinanceSpotClient;

use super::registry::Registration;
use super::{ConnectorConfig, ExchangeConnectors};
use crate::ports::ExchangeError;
use std::sync::Arc;

/// Binance Spot's registry entry: served by the production REST API unless
/// the caller names another base URL, such as the Spot testnet at
/// `https://testnet.binance.vision/`. Operators select it by its venue's
/// name, `binance`.
pub(crate) const REGISTRATION: Registration = Registration {
    default_base_url: "https://api.binance.com/",
    factory: connect,
};

/// The registry's factory for Binance Spot. One client backs every
/// connector: public requests never carry the credentials (see `client`), so
/// serving market data from the client that also signs sends exactly what a
/// separate unsigned client would.
fn connect(config: ConnectorConfig) -> Result<ExchangeConnectors, ExchangeError> {
    let signed = config.credentials.is_some();
    let mut client = BinanceSpotClient::new(config.base_url);
    if let Some(credentials) = config.credentials {
        client = client.with_credentials(credentials);
    }
    let client = Arc::new(client);
    let mut connectors = ExchangeConnectors {
        market_data: client.clone(),
        trading: None,
        account: None,
    };
    if signed {
        connectors.trading = Some(client.clone());
        connectors.account = Some(client);
    }
    Ok(connectors)
}
