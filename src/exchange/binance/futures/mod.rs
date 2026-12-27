//! Binance's futures adapter: its USDⓈ-M and COIN-M lines, over the
//! transport Spot is sent through ([`super::transport`]). `client` names the
//! two products and says whose account an API key opens; `endpoints` binds
//! each line to its hosts, environment by environment; `errors` classifies
//! what each line refuses; and `account` reads the account out of a balance.
//! The registry reaches them through [`REGISTRATION`], and callers through a
//! [`crate::exchange::FuturesGateway`].
//!
//! The lines have an API each and one back end behind both since
//! 2026-06-30: Binance counts their request weight by IP and their orders by
//! account, on the two together. So both draw on one quota, and their
//! requests, hosts and error codes stay apart.
//!
//! # Sources
//!
//! Binance's futures documentation, read on 2026-12-27. Most pages say they
//! were last modified on 2026-12-25; the change log and the balance pages
//! state no day.
//!
//! - General Info of [USDⓈ-M](https://developers.binance.com/docs/derivatives/usds-margined-futures/general-info)
//!   and [COIN-M](https://developers.binance.com/docs/derivatives/coin-margined-futures/general-info):
//!   the REST hosts and the demo system's; the headers that count the weight
//!   and the orders; signing and the receive window; and what a 403, a 408,
//!   a 418, a 429 and each 503 mean. Neither page names a `Retry-After`, so a
//!   429 without one holds back what it limits until its window ends;
//! - the [integration notice](https://developers.binance.com/en/docs/products/derivatives-trading-coin-futures/Important-CM-UM-Integration-Notice):
//!   the limits, 2,400 of weight a minute for an IP, and 300 orders in ten
//!   seconds and 1,200 a minute for an account, on both lines together;
//! - the error codes of [USDⓈ-M](https://developers.binance.com/docs/derivatives/usds-margined-futures/error-code)
//!   and [COIN-M](https://developers.binance.com/docs/derivatives/coin-margined-futures/error-code);
//! - the stream pages of [USDⓈ-M](https://developers.binance.com/docs/derivatives/usds-margined-futures/websocket-market-streams/Connect)
//!   and [COIN-M](https://developers.binance.com/docs/derivatives/coin-margined-futures/websocket-market-streams/Connect),
//!   and the WebSocket API's general info of each line;
//! - `GET /fapi/v3/balance` and `GET /dapi/v1/balance`, whose `accountAlias`
//!   is the account's own code;
//! - the [change log](https://developers.binance.com/en/docs/products/derivatives-trading-usds-futures/change-log),
//!   whose newest entry is of 2026-12-03.
//!
//! What changed, when, and what each change means for an adapter is in
//! `docs/futures-venues.md`. `tests/fixtures/binance_futures_endpoints.json`
//! and `tests/fixtures/binance_futures_errors.json` hold the endpoints, the
//! limits and the error codes as `spikes/futures-contract/` transcribed them,
//! and this module's tests hold the code to both.

mod account;
mod client;
mod endpoints;
mod errors;

#[cfg(test)]
mod tests;

/// The two products, for the transport's tests.
#[cfg(test)]
pub(super) use self::client::{INVERSE, LINEAR};
use crate::exchange::futures::FuturesRegistration;

/// The registry's entry for both of Binance's futures lines.
pub(crate) const REGISTRATION: FuturesRegistration = FuturesRegistration {
    endpoints: endpoints::endpoints,
    factory: client::lines,
};
