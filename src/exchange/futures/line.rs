//! What a venue's adapter gives the gateway for each of its futures lines:
//! where the line is served ([`FuturesEndpoints`]), the line itself
//! ([`FuturesLine`]), and the ports its connector carries ([`LinePorts`]).

use std::fmt;
use std::sync::Arc;

use url::Url;

use super::Lane;
use crate::exchange::ApiCredentials;
use crate::model::{Environment, VenueAccountId};
use crate::ports::futures::{
    AccountIdentityConnector, AccountStateConnector, EntryConnector, InstrumentConnector,
    LeverageConnector, OrderQueryConnector, PrivateEventConnector, ProtectionConnector,
};
use crate::ports::{Clock, ExchangeError, MarketDataConnector};

/// Where one product line is served in one environment, as its venue
/// documents it. A stream's path is joined to its route's base.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FuturesEndpoints {
    /// The REST API: the one host the line's orders and its own signed
    /// reads go to.
    pub rest: Url,
    /// The streams of quotes and order books.
    pub public_stream: Url,
    /// The streams of trades, candles and mark prices.
    pub market_stream: Url,
    /// The stream of an account's orders and positions.
    pub private_stream: Url,
    /// The WebSocket API that takes orders.
    pub order_api: Url,
    /// The REST API that says what kind of account the credentials open,
    /// where the venue serves that apart from the line and the environment
    /// has it. It is sent one signed read, and nothing else.
    pub account_info: Option<Url>,
}

impl FuturesEndpoints {
    /// The same paths at `stand_in`, an http server of this machine.
    pub(crate) fn played_by(&self, stand_in: &Url) -> Self {
        let rest = |endpoint: &Url| {
            let mut url = stand_in.clone();
            url.set_path(endpoint.path());
            url
        };
        let socket = |endpoint: &Url| {
            let mut url = rest(endpoint);
            // From one special scheme to another, which cannot fail; nor
            // can taking the user and the password out of a URL with a
            // host, which a stream's URL, as logs show it, leaves behind.
            let _ = url.set_scheme("ws");
            let _ = url.set_username("");
            let _ = url.set_password(None);
            url
        };
        Self {
            rest: rest(&self.rest),
            public_stream: socket(&self.public_stream),
            market_stream: socket(&self.market_stream),
            private_stream: socket(&self.private_stream),
            order_api: socket(&self.order_api),
            account_info: self.account_info.as_ref().map(rest),
        }
    }
}

/// One futures line of a venue in one environment, as its adapter gives it
/// to the gateway.
pub(crate) trait FuturesLine: Send + Sync {
    fn endpoints(&self) -> &FuturesEndpoints;

    /// The line, signing with `credentials`, whose account is not confirmed
    /// yet: until it is, it sends nothing but reads.
    fn signing_with(&self, credentials: ApiCredentials) -> Arc<dyn FuturesLine>;

    /// The line, once `account` is proved to be the account behind its
    /// credentials.
    fn confirmed(&self, account: &VenueAccountId) -> Arc<dyn FuturesLine>;

    /// The line, timing what it reads by `clock`.
    fn timed_by(&self, clock: Arc<dyn Clock>) -> Arc<dyn FuturesLine>;

    /// The line's connector, whose requests go in `lane`.
    fn on(&self, lane: Lane) -> LinePorts;
}

/// The ports of one line's connector, each with the line's credentials and
/// in the same lane.
#[derive(Clone)]
pub(crate) struct LinePorts {
    pub(crate) identity: Arc<dyn AccountIdentityConnector>,
    pub(crate) instruments: Arc<dyn InstrumentConnector>,
    pub(crate) account: Arc<dyn AccountStateConnector>,
    pub(crate) leverage: Arc<dyn LeverageConnector>,
    /// What sends an entry: the only port that opens exposure.
    pub(crate) entry: Arc<dyn EntryConnector>,
    /// What sends a reduce-only close and cancels an order, and holds the
    /// position's stop.
    pub(crate) protection: Arc<dyn ProtectionConnector>,
    /// What reads an order, the open orders, the account's fills and its
    /// ledger back.
    pub(crate) orders: Arc<dyn OrderQueryConnector>,
    /// The account's stream of events: one connection of its own, which
    /// whoever holds these ports reads.
    pub(crate) events: Arc<dyn PrivateEventConnector>,
    /// The line's candles, their stream and its clock, for whatever symbol
    /// it is asked: [`super::FuturesMarketData`] holds a symbol to the
    /// line's listing before it asks here.
    pub(crate) candles: Arc<dyn MarketDataConnector>,
}

impl LinePorts {
    /// Every port `connector` carries, with the line's `candles` and the
    /// account's `events`.
    pub(crate) fn of<C>(
        connector: C,
        candles: Arc<dyn MarketDataConnector>,
        events: Arc<dyn PrivateEventConnector>,
    ) -> Self
    where
        C: AccountIdentityConnector
            + InstrumentConnector
            + AccountStateConnector
            + LeverageConnector
            + EntryConnector
            + ProtectionConnector
            + OrderQueryConnector
            + 'static,
    {
        let connector = Arc::new(connector);
        Self {
            identity: connector.clone(),
            instruments: connector.clone(),
            account: connector.clone(),
            leverage: connector.clone(),
            entry: connector.clone(),
            protection: connector.clone(),
            orders: connector,
            events,
            candles,
        }
    }
}

impl fmt::Debug for LinePorts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinePorts")
            .field("exchange", &self.identity.exchange_id())
            .field("environment", &self.identity.environment())
            .finish_non_exhaustive()
    }
}

/// One of something for each futures line of a venue.
#[derive(Clone, Debug)]
pub(crate) struct ByLine<T> {
    pub(crate) linear: T,
    pub(crate) inverse: T,
}

/// A venue's futures lines, as its adapter declares them to the registry.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FuturesRegistration {
    /// Where the venue documents both lines to be served in an environment,
    /// or why it serves neither there.
    pub(crate) endpoints: fn(Environment) -> Result<ByLine<FuturesEndpoints>, ExchangeError>,
    /// Builds both lines for an environment at its endpoints, without
    /// credentials and drawing on one quota. What they send over `http`,
    /// which is to a stand-in alone, goes through no proxy.
    pub(crate) factory: fn(Environment, ByLine<FuturesEndpoints>) -> ByLine<Arc<dyn FuturesLine>>,
}
