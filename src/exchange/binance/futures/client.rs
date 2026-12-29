//! Binance's futures client: the type that is a line of either product
//! ([`super::products`]) to the [`crate::exchange::FuturesGateway`], with the
//! credentials, the lane and the clock of its requests, as [`super`] has it.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use super::super::transport::{Effect, Quota, Request, Transport};
use super::account;
use super::income::LEDGER_SETTLE_MS;
use super::lookup::{HISTORY_KEPT_MS, UNFILLED_ORDER_KEPT_MS};
use super::market::LineMarketData;
use super::private_stream::{LIMITS, LinePrivateStream};
use super::products::{ACCOUNT_INFO_PATH, INVERSE, LINEAR, Line, WALLET};
use crate::exchange::futures::{ByLine, FuturesEndpoints, FuturesLine, LinePorts};
use crate::exchange::{ApiCredentials, Lane};
use crate::model::futures::{AccountKind, OrderLookupGuarantee};
use crate::model::{
    AccountRef, Category, Environment, ExchangeId, InstrumentId, TimestampMs, VenueAccountId,
};
use crate::ports::futures::{
    AccountIdSource, AccountIdentityConnector, FuturesCapabilities, FuturesConnector,
};
use crate::ports::{Clock, ExchangeError, ExchangeErrorKind, SystemClock};

/// One line in one environment, with the credentials its clones share and
/// the lane its requests go in.
#[derive(Clone)]
pub(super) struct BinanceFuturesClient {
    pub(super) line: &'static Line,
    environment: Environment,
    pub(super) endpoints: FuturesEndpoints,
    pub(super) lane: Lane,
    pub(super) transport: Transport,
    /// The wallet API, where the environment has one.
    wallet: Option<Transport>,
    clock: Arc<dyn Clock>,
    /// The account the line was confirmed to trade for.
    pub(super) confirmed: Option<VenueAccountId>,
}

impl fmt::Debug for BinanceFuturesClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BinanceFuturesClient")
            .field("line", &self.line.exchange)
            .field("environment", &self.environment)
            .field("lane", &self.lane)
            .finish_non_exhaustive()
    }
}

/// Both lines at `endpoints`, whose requests Binance counts together, as it
/// does what both ask of the wallet API.
pub(super) fn lines(
    environment: Environment,
    endpoints: ByLine<FuturesEndpoints>,
) -> ByLine<Arc<dyn FuturesLine>> {
    let quota = Quota::of(&LINEAR.product);
    let asked_of_the_wallet = Quota::of(&WALLET);
    let line = |line: &'static Line, endpoints: FuturesEndpoints| -> Arc<dyn FuturesLine> {
        let rest = endpoints.rest.clone();
        let wallet = endpoints.account_info.clone();
        Arc::new(BinanceFuturesClient {
            line,
            environment,
            endpoints,
            lane: Lane::default(),
            transport: Transport::drawing_on(&line.product, rest, quota.clone()),
            wallet: wallet
                .map(|url| Transport::drawing_on(&WALLET, url, asked_of_the_wallet.clone())),
            clock: Arc::new(SystemClock),
            confirmed: None,
        })
    };
    ByLine {
        linear: line(&LINEAR, endpoints.linear),
        inverse: line(&INVERSE, endpoints.inverse),
    }
}

impl BinanceFuturesClient {
    /// This line, signing with `credentials`, and sent nothing but reads.
    fn signed_by(&self, credentials: ApiCredentials) -> Self {
        let mut line = self.clone();
        if let Some(wallet) = &mut line.wallet {
            wallet.set_credentials(credentials.clone());
        }
        line.transport.set_credentials(credentials);
        line.confirmed = None;
        line
    }

    /// This line, trading for `account`, which its credentials are proved
    /// to open.
    fn trading_for(&self, account: &VenueAccountId) -> Self {
        let mut line = self.clone();
        line.transport.confirm(account);
        line.confirmed = Some(account.clone());
        line
    }

    pub(super) fn category(&self) -> Category {
        self.line.exchange.category()
    }

    /// The clock what this line reads is timed by.
    pub(super) fn clock(&self) -> Arc<dyn Clock> {
        self.clock.clone()
    }

    /// Now, by the clock what this line reads is timed by.
    pub(super) fn now_ms(&self) -> TimestampMs {
        self.clock.now_ms()
    }

    /// The symbol of `instrument`, which must be one of this line's.
    pub(super) fn symbol_of<'a>(
        &self,
        instrument: &'a InstrumentId,
    ) -> Result<&'a str, ExchangeError> {
        if instrument.exchange == self.line.exchange {
            return Ok(instrument.symbol.as_str());
        }
        Err(ExchangeError::InvalidRequest {
            message: format!(
                "{instrument} is no instrument of binance's {}",
                self.line.product.name
            ),
        })
    }

    /// An unsigned read of `path`, in this line's lane.
    pub(super) async fn public(
        &self,
        path: &str,
        params: Vec<(&str, String)>,
    ) -> Result<Value, ExchangeError> {
        let request = Request::public(path, params).on(self.lane);
        self.transport.send(request).await
    }

    /// An unsigned read of `path`, in this line's lane, answered for this
    /// caller alone: never with what another read like it was told.
    pub(super) async fn public_alone(
        &self,
        path: &str,
        params: Vec<(&str, String)>,
    ) -> Result<Value, ExchangeError> {
        let request = Request::public(path, params).on(self.lane).alone();
        self.transport.send(request).await
    }

    /// A signed read of `path`, in this line's lane.
    pub(super) async fn signed(
        &self,
        path: &str,
        params: Vec<(&str, String)>,
    ) -> Result<Value, ExchangeError> {
        let request = Request::signed(Effect::Read, path, params).on(self.lane);
        self.transport.send(request).await
    }

    /// A signed read of `path`, in this line's lane, for this caller alone.
    pub(super) async fn signed_alone(
        &self,
        path: &str,
        params: Vec<(&str, String)>,
    ) -> Result<Value, ExchangeError> {
        let request = Request::signed(Effect::Read, path, params)
            .on(self.lane)
            .alone();
        self.transport.send(request).await
    }

    /// The account the line's balances name, which must still be the one
    /// the line was confirmed for.
    pub(super) fn owner_of(&self, balances: &Value) -> Result<AccountRef, ExchangeError> {
        let key = self
            .transport
            .key_fingerprint()
            .ok_or(ExchangeError::MissingCredentials)?;
        let found = account::account_of(balances, &key)?;
        if let Some(confirmed) = self
            .confirmed
            .as_ref()
            .filter(|confirmed| **confirmed != found)
        {
            return Err(ExchangeError::api(
                ExchangeErrorKind::Unauthorized,
                None,
                format!(
                    "the credentials now open {}, and this route was opened for {}: open the \
                     profile's route again",
                    named(&found),
                    named(confirmed)
                ),
            ));
        }
        let venue = self.line.exchange.venue();
        Ok(AccountRef::new(venue, self.environment, found)?)
    }

    /// What kind of account the credentials open: the wallet API's word
    /// where the environment has one. Binance's demo system has none, and no
    /// portfolio margin either, so an account there is a standard one.
    pub(super) async fn kind(&self) -> Result<AccountKind, ExchangeError> {
        let Some(wallet) = &self.wallet else {
            return Ok(AccountKind::Standard);
        };
        let request = Request::signed(Effect::Read, ACCOUNT_INFO_PATH, Vec::new()).on(self.lane);
        account::kind(wallet.send(request).await?)
    }
}

fn named(account: &VenueAccountId) -> String {
    match account {
        VenueAccountId::Venue(id) => format!("account {id}"),
        VenueAccountId::KeyFingerprint(fingerprint) => {
            format!("the account of the api key with fingerprint {fingerprint}")
        }
    }
}

impl FuturesLine for BinanceFuturesClient {
    fn endpoints(&self) -> &FuturesEndpoints {
        &self.endpoints
    }

    fn signing_with(&self, credentials: ApiCredentials) -> Arc<dyn FuturesLine> {
        Arc::new(self.signed_by(credentials))
    }

    fn confirmed(&self, account: &VenueAccountId) -> Arc<dyn FuturesLine> {
        Arc::new(self.trading_for(account))
    }

    fn timed_by(&self, clock: Arc<dyn Clock>) -> Arc<dyn FuturesLine> {
        Arc::new(Self {
            clock,
            ..self.clone()
        })
    }

    fn on(&self, lane: Lane) -> LinePorts {
        let client = Self {
            lane,
            ..self.clone()
        };
        let candles = Arc::new(LineMarketData::new(client.clone()));
        let events = Arc::new(LinePrivateStream::new(client.clone()));
        LinePorts::of(client, candles, events)
    }
}

impl FuturesConnector for BinanceFuturesClient {
    fn exchange_id(&self) -> ExchangeId {
        self.line.exchange
    }

    fn environment(&self) -> Environment {
        self.environment
    }

    /// How Binance's lines carry the contract. A stop is placed after the
    /// entry's first fill and replaced through a bridge, as the default
    /// says; it carries a client ID, and its status tells who cancelled it.
    /// An order that ended unfilled is found for three days, and how soon
    /// one just taken is found is not measured: "not found" proves nothing.
    /// What it relies on of an account's history, its income and its
    /// stream is each stated beside the constant it is.
    fn capabilities(&self) -> FuturesCapabilities {
        FuturesCapabilities {
            stop_client_ids: true,
            cancel_attribution: true,
            account_id: AccountIdSource::Venue,
            order_lookup: OrderLookupGuarantee {
                visibility_verified: false,
                unfilled_retention_ms: UNFILLED_ORDER_KEPT_MS,
            },
            history_kept_ms: HISTORY_KEPT_MS,
            ledger_settle_ms: LEDGER_SETTLE_MS,
            stream_quiet_ms: LIMITS.quiet_ms(),
            ..FuturesCapabilities::default()
        }
    }
}

#[async_trait]
impl AccountIdentityConnector for BinanceFuturesClient {
    async fn account_ref(&self) -> Result<AccountRef, ExchangeError> {
        let balances = self.signed(self.line.balance_path, Vec::new()).await?;
        self.owner_of(&balances)
    }
}

#[cfg(test)]
pub(crate) mod tests;
