//! Exchange adapters and the registry that builds them. Callers select an
//! exchange by the name operators use, through [`lookup`] (the names come
//! from [`name`], for every exchange in [`registered`]); get its connectors
//! from [`connect`]; and use them through the [`crate::ports`] traits. Only
//! this module knows which adapter serves which [`crate::ExchangeId`].
//! Binance is the only exchange today; each lives under its own namespace
//! ([`binance`]) so a second one can be added without restructuring the
//! tree. Whichever exchange it is, its market data keeps the symbol rules
//! it reads for [`RULES_TTL`] ([`RulesCache`]). [`conformance`] is the
//! contract every Spot adapter meets, written down as checks.
//!
//! [`lookup`] and [`connect`] are for a venue's Spot line. Its futures lines
//! ([`registered_futures`]) are found by the venue's name with a category
//! ([`lookup_line`]) and reached through a [`FuturesGateway`], for one
//! environment at a time, their candles among it ([`FuturesMarketData`]).

pub mod binance;
mod cache;
pub mod conformance;
mod credentials;
mod futures;
mod registry;

pub use cache::{RULES_TTL, RulesCache};
pub use credentials::ApiCredentials;
pub use futures::{
    FuturesEndpoints, FuturesGateway, FuturesMarketData, FuturesRoute, Lane, RouteError,
};
pub use registry::{
    ConnectorConfig, ConnectorFactory, DEFAULT_EXCHANGE, ExchangeConnectors, connect,
    default_base_url, factory, lookup, lookup_line, name, registered, registered_futures,
};
