//! The way to a venue's futures products (ADR 0002 §2): a
//! [`FuturesGateway`] is one venue in one environment, with the endpoints
//! its linear and inverse lines are bound to and the connectors built for
//! them. A caller names the venue, the environment and the category, and
//! brings the credentials: none of them is read from a URL, a symbol or an
//! alert.
//!
//! - [`FuturesGateway::instruments`] reads a line's instruments and prices,
//!   which are public and need no credentials.
//! - [`FuturesGateway::market_data`] reads a line's candles and follows
//!   their stream, public as well, each contract held to the line's own
//!   listing ([`FuturesMarketData`]).
//! - [`FuturesGateway::connect`] asks whose account the credentials open,
//!   which is what a profile's identity is created from.
//! - [`FuturesGateway::open`] opens the [`FuturesRoute`] of a profile the
//!   store kept. It is refused, before anything could send an order, where
//!   the profile is of another venue or environment, or the credentials
//!   open another account than the profile's. A route reads the account,
//!   its positions and its settings, and sets an instrument's leverage. It
//!   sends the profile's own orders, an entry in the lane entries go in and
//!   a close or a cancel in the protective one, reads an order, the open
//!   orders, the account's fills and its ledger back, and follows the
//!   account's events on a stream of its own.
//!
//! Whatever is built from one gateway, or from its clones, shares what the
//! venue counts against this process, by IP and by account: a process keeps
//! one for each environment. A [`Lane`] says what a connector's requests are
//! for, which decides how much of that they may use.

mod line;
mod market;
mod owned;

pub use self::line::FuturesEndpoints;
pub(crate) use self::line::{ByLine, FuturesLine, FuturesRegistration, LinePorts};
pub use self::market::FuturesMarketData;
use self::owned::Owned;
use super::{ApiCredentials, registry};
use crate::model::futures::{ProfileId, ProfileIdentity};
use crate::model::{Category, Environment, Venue, VenueAccountId};
use crate::ports::futures::{
    AccountIdentityConnector, AccountStateConnector, EntryConnector, InstrumentConnector,
    LeverageConnector, OrderQueryConnector, PrivateEventConnector, ProtectionConnector,
};
use crate::ports::{Clock, ExchangeError};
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

    /// The same gateway, whose connectors time what they read by `clock`
    /// and not by the system's: the clock its caller judges how fresh a
    /// snapshot is by.
    pub fn timed_by(mut self, clock: Arc<dyn Clock>) -> Self {
        self.lines = ByLine {
            linear: self.lines.linear.timed_by(clock.clone()),
            inverse: self.lines.inverse.timed_by(clock),
        };
        self
    }

    /// Where `category`'s line is served in this environment. Refuses Spot.
    pub fn endpoints(&self, category: Category) -> Result<&FuturesEndpoints, ExchangeError> {
        Ok(self.line(category)?.endpoints())
    }

    /// The instruments and prices of `category`'s line, read in `lane`:
    /// public data, asked for without credentials. Refuses Spot.
    pub fn instruments(
        &self,
        category: Category,
        lane: Lane,
    ) -> Result<Arc<dyn InstrumentConnector>, ExchangeError> {
        Ok(self.line(category)?.on(lane).instruments)
    }

    /// The candles of `category`'s line and their stream: public data,
    /// asked for without credentials, through the port data sync reads any
    /// exchange's candles by. A symbol is held to the line's own listing
    /// before anything is asked for it. Refuses Spot.
    ///
    /// They are read in [`Lane::Monitoring`], and a caller chooses no
    /// other: a history is read by the thousand pages, and the lane that
    /// stops soonest leaves the venue's request weight to whatever trades.
    /// The room kept for reconciling an account, repairing a stop and
    /// closing a position is never a backfill's to take.
    pub fn market_data(&self, category: Category) -> Result<FuturesMarketData, ExchangeError> {
        let ports = self.line(category)?.on(Lane::Monitoring);
        Ok(FuturesMarketData::new(ports.instruments, ports.candles))
    }

    /// The connector that says whose account `credentials` open on
    /// `category`'s line. Refuses Spot.
    pub fn connect(
        &self,
        category: Category,
        credentials: ApiCredentials,
    ) -> Result<Arc<dyn AccountIdentityConnector>, ExchangeError> {
        let line = self.line(category)?.signing_with(credentials);
        Ok(line.on(Lane::default()).identity)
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
            let asked = line.on(Lane::Protective).identity.account_ref().await?;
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
        self.line.on(lane).identity
    }

    /// The instruments and prices of the profile's line.
    pub fn instruments(&self, lane: Lane) -> Arc<dyn InstrumentConnector> {
        self.line.on(lane).instruments
    }

    /// The profile's account: its kind, wallets and margin, its positions,
    /// and each instrument's modes, leverage, brackets and fees. Signed, and
    /// reads alone.
    pub fn account(&self, lane: Lane) -> Arc<dyn AccountStateConnector> {
        self.line.on(lane).account
    }

    /// What sets an instrument's leverage on the profile's account: the one
    /// setting QuantForge changes, and only while the instrument's position
    /// is flat with no orders open. That is decided on what the venue says
    /// now, so the one of [`Lane::Monitoring`], whose reads may be answers
    /// another was given, sets none.
    pub fn leverage(&self, lane: Lane) -> Arc<dyn LeverageConnector> {
        self.line.on(lane).leverage
    }

    /// What sends the profile's entries: the only port that opens exposure
    /// on its account, and the one a profile that is not armed is not
    /// handed. An entry goes in [`Lane::Ordinary`], and a caller chooses no
    /// other: the room the venue's limits leave is kept for what protects a
    /// position. An order recorded for another profile is refused, unsent.
    pub fn entry(&self) -> Arc<dyn EntryConnector> {
        let port = self.line.on(Lane::Ordinary).entry;
        Arc::new(Owned::by(&self.profile, port))
    }

    /// What can only reduce on the profile's account: a reduce-only close,
    /// the cancel of an order the profile sent, and the position's stop.
    /// It works in [`Lane::Protective`], and a caller chooses no other:
    /// nothing of QuantForge's own holds back what closes a position. An
    /// order recorded for another profile is refused, unsent.
    pub fn protection(&self) -> Arc<dyn ProtectionConnector> {
        let port = self.line.on(Lane::Protective).protection;
        Arc::new(Owned::by(&self.profile, port))
    }

    /// What reads the account's orders and fills back: an order by the
    /// client ID it was sent under, an instrument's open orders, its fills,
    /// and what the venue booked against it. Signed, and reads alone.
    pub fn orders(&self, lane: Lane) -> Arc<dyn OrderQueryConnector> {
        self.line.on(lane).orders
    }

    /// The profile's account as it moves: its stream of events on the
    /// profile's line, which the connector keeps up and whoever holds it
    /// reads. No connection is opened before it is first read, and each
    /// call hands out a stream with a connection of its own: a caller
    /// keeps the one it reads. Nothing on it sends or cancels an order,
    /// and what `lane` holds back is the little it asks beside the stream:
    /// the line's listing, and the stream's own key.
    pub fn events(&self, lane: Lane) -> Arc<dyn PrivateEventConnector> {
        self.line.on(lane).events
    }
}

#[cfg(test)]
pub(crate) mod tests;
