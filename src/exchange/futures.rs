//! The way to a venue's futures products (ADR 0002 §2): a
//! [`FuturesGateway`] is one venue in one environment, with the endpoints
//! its linear and inverse lines are bound to and the connectors built for
//! them. A caller names the venue, the environment and the category, and
//! brings the credentials: none of them is read from a URL, a symbol or an
//! alert.
//!
//! - [`FuturesGateway::connect`] asks whose account the credentials open,
//!   which is what a profile's identity is created from.
//! - [`FuturesGateway::open`] opens the [`FuturesRoute`] of a profile the
//!   store kept. It is refused, before anything could send an order, where
//!   the profile is of another venue or environment, or the credentials
//!   open another account than the profile's.
//!
//! Whatever is built from one gateway, or from its clones, shares what the
//! venue counts against this process, by IP and by account: a process keeps
//! one for each environment. A [`Lane`] says what a connector's requests are
//! for, which decides how much of that they may use.

use super::{ApiCredentials, registry};
use crate::model::futures::{ProfileId, ProfileIdentity};
use crate::model::{Category, Environment, Venue, VenueAccountId};
use crate::ports::ExchangeError;
use crate::ports::futures::AccountIdentityConnector;
use std::fmt;
use std::sync::Arc;
use thiserror::Error;
use url::{Host, Url};

/// What a futures connector's requests are for. The venue counts all of
/// them together, so what matters less stops sooner, and leaves the rest to
/// what cannot wait.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Lane {
    /// Watching an account: a status command's or a dashboard's reads. They
    /// wait once half of the venue's request limit is used, and those that
    /// ask the same thing at once are sent once.
    Monitoring,
    /// Entries, and whatever is read to decide one. A read waits once most
    /// of the request limit is used, and an entry is refused once most of
    /// the account's order limit is.
    #[default]
    Ordinary,
    /// Reconciling an account, repairing a stop and closing a position.
    /// Held back by the venue's own refusals alone.
    Protective,
}

/// Where one product line is served in one environment, as its venue
/// documents it. A stream's path is joined to its route's base.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FuturesEndpoints {
    /// The REST API: the one host the line's signed requests go to.
    pub rest: Url,
    /// The streams of quotes and order books.
    pub public_stream: Url,
    /// The streams of trades, candles and mark prices.
    pub market_stream: Url,
    /// The stream of an account's orders and positions.
    pub private_stream: Url,
    /// The WebSocket API that takes orders.
    pub order_api: Url,
}

impl FuturesEndpoints {
    /// The same paths at `stand_in`, an http server of this machine.
    fn played_by(&self, stand_in: &Url) -> Self {
        let rest = |endpoint: &Url| {
            let mut url = stand_in.clone();
            url.set_path(endpoint.path());
            url
        };
        let socket = |endpoint: &Url| {
            let mut url = rest(endpoint);
            // From one special scheme to another, which cannot fail.
            let _ = url.set_scheme("ws");
            url
        };
        Self {
            rest: rest(&self.rest),
            public_stream: socket(&self.public_stream),
            market_stream: socket(&self.market_stream),
            private_stream: socket(&self.private_stream),
            order_api: socket(&self.order_api),
        }
    }
}

/// One futures line of a venue in one environment, as its adapter gives it
/// to the gateway.
pub(crate) trait FuturesLine: Send + Sync {
    fn endpoints(&self) -> &FuturesEndpoints;

    /// The line, signing with `credentials`, whose account is not confirmed
    /// yet: until it is, it sends no order.
    fn signing_with(&self, credentials: ApiCredentials) -> Arc<dyn FuturesLine>;

    /// The line, once `account` is proved to be the account behind its
    /// credentials.
    fn confirmed(&self, account: &VenueAccountId) -> Arc<dyn FuturesLine>;

    /// The line's connector, whose requests go in `lane`.
    fn on(&self, lane: Lane) -> Arc<dyn AccountIdentityConnector>;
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

/// Why a profile's route was not opened.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum RouteError {
    #[error("profile {profile} trades on {trades}, and this gateway leads to {gateway}")]
    WrongGateway {
        profile: ProfileId,
        trades: String,
        gateway: String,
    },

    #[error(
        "the credentials open {}, and profile {profile} was created for {}: use the \
         credentials of that account",
        named(.found),
        named(.expected)
    )]
    WrongAccount {
        profile: ProfileId,
        expected: VenueAccountId,
        found: VenueAccountId,
    },

    #[error(transparent)]
    Exchange(#[from] ExchangeError),
}

fn named(account: &VenueAccountId) -> String {
    match account {
        VenueAccountId::Venue(id) => format!("account {id}"),
        VenueAccountId::KeyFingerprint(fingerprint) => {
            format!("the account of the api key with fingerprint {fingerprint}")
        }
    }
}

/// One venue's futures products in one environment.
#[derive(Clone)]
pub struct FuturesGateway {
    venue: Venue,
    environment: Environment,
    lines: ByLine<Arc<dyn FuturesLine>>,
}

impl fmt::Debug for FuturesGateway {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FuturesGateway")
            .field("venue", &self.venue)
            .field("environment", &self.environment)
            .finish_non_exhaustive()
    }
}

impl FuturesGateway {
    /// `venue`'s futures in `environment`, at the endpoints the venue
    /// documents for it. Refuses a venue whose adapter is still to come and
    /// an environment the venue does not have.
    pub fn new(venue: Venue, environment: Environment) -> Result<Self, ExchangeError> {
        Self::build(venue, environment, None)
    }

    /// `venue`'s futures in a test `environment`, played by a server of this
    /// machine at `stand_in`: every endpoint keeps its documented path
    /// there. Refuses mainnet, and any address but a loopback one, and
    /// sends through no proxy that the environment names, so that
    /// credentials meant for a venue never go to a third host.
    pub fn at_stand_in(
        venue: Venue,
        environment: Environment,
        stand_in: &Url,
    ) -> Result<Self, ExchangeError> {
        let is_local = match stand_in.host() {
            Some(Host::Ipv4(address)) => address.is_loopback(),
            Some(Host::Ipv6(address)) => address.is_loopback(),
            Some(Host::Domain(_)) | None => false,
        };
        if environment.is_production() || !is_local || stand_in.scheme() != "http" {
            return Err(ExchangeError::InvalidRequest {
                message: format!(
                    "a stand-in for {venue} plays a test environment at a loopback address, such \
                     as http://127.0.0.1:8080/, never {environment} at {}",
                    stand_in.host_str().unwrap_or("no host")
                ),
            });
        }
        Self::build(venue, environment, Some(stand_in))
    }

    fn build(
        venue: Venue,
        environment: Environment,
        stand_in: Option<&Url>,
    ) -> Result<Self, ExchangeError> {
        let adapter = registry::futures(venue).ok_or_else(|| ExchangeError::InvalidRequest {
            message: format!("{venue} futures have no adapter yet"),
        })?;
        let mut endpoints = (adapter.endpoints)(environment)?;
        if let Some(stand_in) = stand_in {
            endpoints = ByLine {
                linear: endpoints.linear.played_by(stand_in),
                inverse: endpoints.inverse.played_by(stand_in),
            };
        }
        Ok(Self {
            venue,
            environment,
            lines: (adapter.factory)(environment, endpoints),
        })
    }

    pub const fn venue(&self) -> Venue {
        self.venue
    }

    pub const fn environment(&self) -> Environment {
        self.environment
    }

    /// Where `category`'s line is served in this environment. Refuses Spot.
    pub fn endpoints(&self, category: Category) -> Result<&FuturesEndpoints, ExchangeError> {
        Ok(self.line(category)?.endpoints())
    }

    /// The connector that says whose account `credentials` open on
    /// `category`'s line. Refuses Spot.
    pub fn connect(
        &self,
        category: Category,
        credentials: ApiCredentials,
    ) -> Result<Arc<dyn AccountIdentityConnector>, ExchangeError> {
        let line = self.line(category)?.signing_with(credentials);
        Ok(line.on(Lane::default()))
    }

    /// Opens `profile`'s route with `credentials`, once they are proved to
    /// open the profile's own account. Where the profile holds the ID its
    /// venue issued, the venue is asked for it again; where it holds the
    /// fingerprint of an API key, the key's own is compared, and nothing is
    /// sent.
    pub async fn open(
        &self,
        profile: &ProfileIdentity,
        credentials: ApiCredentials,
    ) -> Result<FuturesRoute, RouteError> {
        let account = profile.account_ref();
        if (account.venue(), account.environment()) != (self.venue, self.environment) {
            return Err(RouteError::WrongGateway {
                profile: profile.id().clone(),
                trades: format!("{} {}", account.venue(), account.environment()),
                gateway: format!("{} {}", self.venue, self.environment),
            });
        }
        let line = self.line(profile.category())?;
        let expected = account.venue_account_id();
        let of_the_key = VenueAccountId::KeyFingerprint(credentials.key_fingerprint());
        let line = line.signing_with(credentials);
        let found = if expected.is_venue_issued() {
            let asked = line.on(Lane::Protective).account_ref().await?;
            asked.venue_account_id().clone()
        } else {
            of_the_key
        };
        if found != *expected {
            return Err(RouteError::WrongAccount {
                profile: profile.id().clone(),
                expected: expected.clone(),
                found,
            });
        }
        Ok(FuturesRoute {
            profile: profile.clone(),
            line: line.confirmed(expected),
        })
    }

    fn line(&self, category: Category) -> Result<&dyn FuturesLine, ExchangeError> {
        match category {
            Category::Linear => Ok(self.lines.linear.as_ref()),
            Category::Inverse => Ok(self.lines.inverse.as_ref()),
            Category::Spot => Err(ExchangeError::InvalidRequest {
                message: format!("{} spot is not a futures line", self.venue),
            }),
        }
    }
}

/// One profile's way to its account, opened by [`FuturesGateway::open`]: the
/// product line, the environment and the credentials are the profile's own,
/// and so is the account they open.
#[derive(Clone)]
pub struct FuturesRoute {
    profile: ProfileIdentity,
    line: Arc<dyn FuturesLine>,
}

impl fmt::Debug for FuturesRoute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FuturesRoute")
            .field("profile", &self.profile)
            .finish_non_exhaustive()
    }
}

impl FuturesRoute {
    pub fn profile(&self) -> &ProfileIdentity {
        &self.profile
    }

    /// Where the profile's line is served in its environment.
    pub fn endpoints(&self) -> &FuturesEndpoints {
        self.line.endpoints()
    }

    /// The profile's connector, whose requests are for what `lane` says.
    pub fn on(&self, lane: Lane) -> Arc<dyn AccountIdentityConnector> {
        self.line.on(lane)
    }
}

#[cfg(test)]
pub(crate) mod tests;
