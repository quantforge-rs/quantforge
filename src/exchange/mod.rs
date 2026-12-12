//! Exchange adapters and the registry that builds them. Callers select an
//! exchange by the name operators use, through [`lookup`] (the names come
//! from [`name`], for every exchange in [`registered`]); get its connectors
//! from [`connect`]; and use them through the [`crate::ports`] traits. Only
//! this module knows which adapter serves which [`crate::ExchangeId`].
//! Binance Spot is the only exchange today; each lives under its own
//! namespace ([`binance`]) so a second one can be added without
//! restructuring the tree. Whichever exchange it is, its market data keeps
//! the symbol rules it reads for [`RULES_TTL`] ([`RulesCache`]).
//! [`conformance`] is the contract every adapter meets, written down as
//! checks.

pub mod binance;
mod cache;
pub mod conformance;
mod credentials;
mod registry;

pub use cache::{RULES_TTL, RulesCache};
pub use credentials::ApiCredentials;
pub use registry::{
    ConnectorConfig, ConnectorFactory, DEFAULT_EXCHANGE, ExchangeConnectors, connect,
    default_base_url, factory, lookup, name, registered,
};
