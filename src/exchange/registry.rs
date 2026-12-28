//! The connector registry: from an [`ExchangeId`] to the name operators
//! select it by, the endpoint it defaults to, and the factory that builds
//! its connectors. This is the only place an exchange id meets an adapter.
//! A futures line is registered here too, and its connectors come from a
//! [`super::FuturesGateway`], which is told an environment rather than a
//! base URL. A product line whose adapter is still to come is named, and
//! refused.

use super::ApiCredentials;
use super::binance;
use super::cache::{RULES_TTL, RulesCache};
use super::futures::FuturesRegistration;
use crate::ports::{
    AccountConnector, ExchangeError, MarketDataConnector, SignedConnectors, TradingConnector,
};
use crate::{Category, ExchangeId, Venue};
use std::fmt;
use std::sync::Arc;
use url::Url;

/// What a connector factory is given: where the exchange is, and the
/// credentials its signed connectors use, if any.
#[derive(Clone, Debug)]
pub struct ConnectorConfig {
    pub base_url: Url,
    pub credentials: Option<ApiCredentials>,
}

/// One exchange's connectors. Market data needs no credentials and is
/// always present; the signed connectors exist only when credentials were
/// supplied.
#[derive(Clone)]
pub struct ExchangeConnectors {
    pub market_data: Arc<dyn MarketDataConnector>,
    pub trading: Option<Arc<dyn TradingConnector>>,
    pub account: Option<Arc<dyn AccountConnector>>,
}

impl ExchangeConnectors {
    /// The signed half, or `None` without credentials.
    pub fn signed(&self) -> Option<SignedConnectors<'_>> {
        Some(SignedConnectors {
            trading: self.trading.as_deref()?,
            account: self.account.as_deref()?,
        })
    }
}

/// Names the exchange and whether it is signed; the connectors themselves
/// may hold credentials.
impl fmt::Debug for ExchangeConnectors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExchangeConnectors")
            .field("exchange", &self.market_data.exchange_id())
            .field("signed", &self.signed().is_some())
            .finish_non_exhaustive()
    }
}

/// Builds one Spot line's connectors.
pub type ConnectorFactory = fn(ConnectorConfig) -> Result<ExchangeConnectors, ExchangeError>;

/// One Spot line's registry entry, declared by its adapter. Its name is its
/// venue's.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Registration {
    /// The production endpoint, used when the caller names no base URL.
    pub(crate) default_base_url: &'static str,
    pub(crate) factory: ConnectorFactory,
}

/// The exchange selected when a caller names none.
pub const DEFAULT_EXCHANGE: ExchangeId = ExchangeId::BinanceSpot;

/// Every registered Spot line, in the order operators see them listed.
const EXCHANGES: [ExchangeId; 1] = [ExchangeId::BinanceSpot];

/// Every registered futures line.
const FUTURES: [ExchangeId; 2] = [ExchangeId::BinanceLinear, ExchangeId::BinanceInverse];

/// The adapter behind a product line. A venue registers its two futures
/// lines as one, since it counts their requests together.
#[derive(Clone, Copy, Debug)]
enum Adapter {
    Spot(Registration),
    Futures(FuturesRegistration),
}

/// The [`Adapter`] of `exchange`, or `None` while it is still to come. The
/// match is exhaustive, so a new [`ExchangeId`] does not compile until it is
/// registered here or listed as waiting.
const fn adapter(exchange: ExchangeId) -> Option<Adapter> {
    match exchange {
        ExchangeId::BinanceSpot => Some(Adapter::Spot(binance::REGISTRATION)),
        ExchangeId::BinanceLinear | ExchangeId::BinanceInverse => {
            Some(Adapter::Futures(binance::FUTURES_REGISTRATION))
        }
        // The second venue's lines are names reserved for a release after
        // 0.3 (SC-3 in `docs/parity/matrix.toml`), and register with its
        // adapter.
        ExchangeId::BybitSpot | ExchangeId::BybitLinear | ExchangeId::BybitInverse => None,
    }
}

const fn registration(exchange: ExchangeId) -> Option<Registration> {
    match adapter(exchange) {
        Some(Adapter::Spot(registration)) => Some(registration),
        Some(Adapter::Futures(_)) | None => None,
    }
}

/// The adapter of `venue`'s futures lines, or `None` while it is still to
/// come.
pub(super) fn futures(venue: Venue) -> Option<FuturesRegistration> {
    match adapter(ExchangeId::from_parts(venue, Category::Linear)) {
        Some(Adapter::Futures(registration)) => Some(registration),
        Some(Adapter::Spot(_)) | None => None,
    }
}

/// Every exchange [`connect`] can build, in the order operators see them
/// listed: each a venue's Spot line, since `--exchange` names the venue.
pub fn registered() -> &'static [ExchangeId] {
    &EXCHANGES
}

/// Every futures line a [`super::FuturesGateway`] reaches.
pub fn registered_futures() -> &'static [ExchangeId] {
    &FUTURES
}

/// The name operators select `exchange` by: its venue's, such as `binance`
/// in `--exchange binance`. It is not the storage name that
/// [`ExchangeId::as_str`] returns.
pub const fn name(exchange: ExchangeId) -> &'static str {
    exchange.venue().as_str()
}

/// The registered Spot line of the venue called `name`, matched exactly: no
/// other case or spelling, and not the storage name. A venue's name alone
/// never selects a futures line: that takes [`lookup_line`].
pub fn lookup(name: &str) -> Option<ExchangeId> {
    lookup_line(name, Category::Spot)
}

/// The registered `category` line of the venue called `name`, matched as
/// [`lookup`] matches it.
pub fn lookup_line(name: &str, category: Category) -> Option<ExchangeId> {
    EXCHANGES
        .into_iter()
        .chain(FUTURES)
        .find(|exchange| exchange.category() == category && exchange.venue().as_str() == name)
}

/// The production endpoint of `exchange`, which its connectors use when
/// the caller names no base URL; `None` for a line without an adapter, and
/// for a futures line, whose endpoints are its environment's
/// ([`super::FuturesGateway::endpoints`]).
pub fn default_base_url(exchange: ExchangeId) -> Option<&'static str> {
    registration(exchange).map(|registration| registration.default_base_url)
}

/// The factory for `exchange`, or `None` for a line without an adapter and
/// for a futures line.
pub fn factory(exchange: ExchangeId) -> Option<ConnectorFactory> {
    registration(exchange).map(|registration| registration.factory)
}

/// Builds `exchange`'s connectors from `config`, or refuses a line whose
/// adapter is still to come and a futures line, which these connectors
/// cannot trade. Its market data keeps the symbol rules it reads for
/// [`RULES_TTL`], whichever exchange it is.
pub fn connect(
    exchange: ExchangeId,
    config: ConnectorConfig,
) -> Result<ExchangeConnectors, ExchangeError> {
    let factory = factory(exchange).ok_or_else(|| {
        let why = match adapter(exchange) {
            Some(_) => "is a futures line, which a FuturesGateway connects",
            None => "has no adapter yet",
        };
        ExchangeError::InvalidRequest {
            message: format!("{} {} {why}", exchange.venue(), exchange.category()),
        }
    })?;
    let mut connectors = factory(config)?;
    connectors.market_data = Arc::new(RulesCache::new(connectors.market_data, RULES_TTL));
    Ok(connectors)
}

#[cfg(test)]
mod tests;
