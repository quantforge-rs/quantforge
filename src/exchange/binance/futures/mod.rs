//! Binance's futures adapter: its USDⓈ-M and COIN-M lines, over the
//! transport Spot is sent through ([`super::transport`]). `products` names
//! the two products and the paths each is asked at; `client` is a line of
//! either, and says whose account an API key opens; `endpoints` binds each
//! line to its hosts, environment by environment; and `errors` classifies
//! what each line refuses. The
//! registry reaches them through [`REGISTRATION`], and callers through a
//! [`crate::exchange::FuturesGateway`].
//!
//! What a line reads is the shared contract of [`crate::model::futures`],
//! and nothing of Binance's own leaves here. `reads` asks: `instruments`
//! reads the listing, `prices` the mark, the index and the book, `account`
//! the wallets, the margin pools and the account's kind, `positions` each
//! position, and `settings` an instrument's modes, brackets and fees.
//! `leverage` changes the one setting QuantForge sets, and `wire` reads
//! every amount exactly.
//!
//! What a line sends is one kind of order, a market order of one-way mode.
//! `orders` places it, as an entry or as a reduce-only close held to what
//! the account still holds, and cancels what is still open of one; `lookup`
//! reads an order back by its client ID, the open orders, and the account's
//! trades; and `order_wire` reads what Binance answers each with, an
//! acknowledgement for the order's name alone.
//!
//! What protects a position is an order of another API, the algo orders'.
//! `stops` places a position's stop there, lists the open ones and reads one
//! back by either of its names; `stop_replace` replaces one through a
//! bridge, and `stop_cancel` cancels one only where that takes no protection
//! from what is still held; `stop_wire` reads what Binance answers each
//! with. `lookup` lists the orders Binance placed itself, to liquidate a
//! position or to deleverage it.
//!
//! What an account is followed and accounted by is its own: `listen_key`
//! asks for the key of its stream and keeps it, `private_stream` holds the
//! connection up behind the port its caller reads, and `event_wire` reads
//! each frame into the shared contract's events; `income` reads what
//! Binance booked against an instrument, the ledger a position cycle's PnL
//! is derived from, a window at a time and whole, as `lookup` reads the
//! trades.
//!
//! A line's candles are public too: `klines` reads the bars of a contract's
//! trades a page at a time, `stream` each one as it closes, and `market`
//! puts both behind the port data sync reads any exchange's candles by.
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
//! - the market data, account and trade pages of each line, and the wallet
//!   API's account page, read on 2026-12-28 for what `reads` asks: the
//!   paths, the weights, and the fields of each answer. None of them states
//!   a day it was last modified;
//! - the trade page of each line again, read on 2026-12-28 for what
//!   `orders` sends and `lookup` asks: a new order, a cancel, an order's
//!   query, the open orders and the account's trades; the two pages of
//!   definitions, last modified on 2026-12-28, for an order's statuses; and
//!   the integration notice's C.1, by which the immediate answer to an
//!   order, a change or a cancel carries no `avgPrice` and no cumulative
//!   value on either line;
//! - the trade page of each line once more, read on 2026-12-29 for what
//!   `stops` sends and asks and for the forced orders `lookup` lists: the
//!   six requests of the algo order API, which COIN-M's page has as USDⓈ-M's
//!   does, and each line's page of user data streams, last modified on
//!   2026-12-28, for an algo order's statuses and for how an order Binance
//!   places itself is named;
//! - each line's page of user data streams again, read on 2026-12-29 for
//!   what `listen_key`, `private_stream` and `event_wire` do: the key's
//!   three requests, how long a key and a connection last, and every event
//!   with its fields, beside the schemas of each line's catalog, which
//!   alone list COIN-M's events of an algo order; and each line's income
//!   history, which has no `page` since 2026-10-16, for what `income`
//!   reads;
//! - the [change log](https://developers.binance.com/en/docs/products/derivatives-trading-usds-futures/change-log),
//!   whose newest entry is of 2026-12-03.
//!
//! What changed, when, and what each change means for an adapter is in
//! `docs/futures-venues.md`. `tests/fixtures/binance_futures_endpoints.json`
//! and `tests/fixtures/binance_futures_errors.json` hold the endpoints, the
//! limits and the error codes as `spikes/futures-contract/` transcribed them,
//! `tests/fixtures/binance_futures_account_cases.json` what Binance answers
//! each read with beside what an independent model makes of it,
//! `tests/fixtures/binance_futures_order_cases.json` the same of an order,
//! its cancel and its lookup,
//! `tests/fixtures/binance_futures_stop_cases.json` the same of a position's
//! stop, and `tests/fixtures/binance_futures_recovery_cases.json` the same
//! of an account's income and of each frame of its stream. This module's
//! tests hold the code to all six.

mod account;
mod client;
mod endpoints;
mod errors;
mod event_wire;
mod income;
mod instruments;
mod klines;
mod leverage;
mod listen_key;
mod lookup;
mod market;
mod order_wire;
mod orders;
mod positions;
mod prices;
mod private_stream;
mod products;
mod reads;
mod settings;
mod stop_cancel;
mod stop_replace;
mod stop_wire;
mod stops;
mod stream;
mod wire;

#[cfg(test)]
pub(crate) mod tests;

use crate::exchange::futures::FuturesRegistration;

/// The registry's entry for both of Binance's futures lines.
pub(crate) const REGISTRATION: FuturesRegistration = FuturesRegistration {
    endpoints: endpoints::endpoints,
    factory: client::lines,
};
