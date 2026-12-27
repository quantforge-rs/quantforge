//! Binance's futures client: the two products the shared
//! [`super::super::transport`] sends for, and the type that is a line of
//! either to the [`crate::exchange::FuturesGateway`].

use std::sync::Arc;

use async_trait::async_trait;

use super::super::transport::{
    Effect, FuturesRules, OrderWindow, Product, Quota, Request, Signing, Transport,
};
use super::{account, errors};
use crate::exchange::futures::{ByLine, FuturesEndpoints, FuturesLine};
use crate::exchange::{ApiCredentials, Lane};
use crate::model::{AccountRef, Environment, ExchangeId, VenueAccountId};
use crate::ports::ExchangeError;
use crate::ports::futures::{
    AccountIdSource, AccountIdentityConnector, FuturesCapabilities, FuturesConnector,
};

/// What tells one of Binance's futures lines from the other.
#[derive(Debug)]
pub(in crate::exchange::binance) struct Line {
    exchange: ExchangeId,
    pub(in crate::exchange::binance) product: Product,
    /// The signed read whose balances name the account.
    pub(super) balance_path: &'static str,
}

/// The header of the request weight the IP has used on both lines.
const USED_WEIGHT_HEADER: &str = "x-mbx-used-weight-1m";

/// The IP's request weight a minute, on both lines together. It is
/// mainnet's; the demo system allows more, and is held to the same.
const WEIGHT_PER_MINUTE: u32 = 2_400;

/// The new orders Binance takes from an account, on both lines together.
const ORDER_WINDOWS: &[OrderWindow] = &[
    OrderWindow {
        length_ms: 10_000,
        limit: 300,
        count_header: "x-mbx-order-count-10s",
    },
    OrderWindow {
        length_ms: 60_000,
        limit: 1_200,
        count_header: "x-mbx-order-count-1m",
    },
];

/// USDⓈ-M futures as the transport sees them. Neither futures API says how a
/// parameter outside ASCII is encoded before it is signed, so both are
/// signed as Spot is, over exactly what is sent.
pub(in crate::exchange::binance) static LINEAR: Line = Line {
    exchange: ExchangeId::BinanceLinear,
    product: Product {
        name: "usd-m futures",
        time_path: "fapi/v1/time",
        used_weight_header: USED_WEIGHT_HEADER,
        weight_per_minute: WEIGHT_PER_MINUTE,
        signing: Signing::PercentEncodedQuery,
        classify: errors::classify_linear,
        ws_api_hosts: &[],
        futures: Some(FuturesRules {
            order_windows: ORDER_WINDOWS,
        }),
    },
    balance_path: "fapi/v3/balance",
};

/// COIN-M futures, counted together with [`LINEAR`].
pub(in crate::exchange::binance) static INVERSE: Line = Line {
    exchange: ExchangeId::BinanceInverse,
    product: Product {
        name: "coin-m futures",
        time_path: "dapi/v1/time",
        used_weight_header: USED_WEIGHT_HEADER,
        weight_per_minute: WEIGHT_PER_MINUTE,
        signing: Signing::PercentEncodedQuery,
        classify: errors::classify_inverse,
        ws_api_hosts: &[],
        futures: Some(FuturesRules {
            order_windows: ORDER_WINDOWS,
        }),
    },
    balance_path: "dapi/v1/balance",
};

/// One line in one environment, with the credentials its clones share and
/// the lane its requests go in.
#[derive(Clone, Debug)]
pub(super) struct BinanceFuturesClient {
    line: &'static Line,
    environment: Environment,
    endpoints: FuturesEndpoints,
    lane: Lane,
    transport: Transport,
}

/// Both lines at `endpoints`, whose requests Binance counts together.
pub(super) fn lines(
    environment: Environment,
    endpoints: ByLine<FuturesEndpoints>,
) -> ByLine<Arc<dyn FuturesLine>> {
    let quota = Quota::of(&LINEAR.product);
    let line = |line: &'static Line, endpoints: FuturesEndpoints| -> Arc<dyn FuturesLine> {
        let rest = endpoints.rest.clone();
        Arc::new(BinanceFuturesClient {
            line,
            environment,
            endpoints,
            lane: Lane::default(),
            transport: Transport::drawing_on(&line.product, rest, quota.clone()),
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
        line.transport.set_credentials(credentials);
        line
    }

    /// This line, trading for `account`, which its credentials are proved
    /// to open.
    fn trading_for(&self, account: &VenueAccountId) -> Self {
        let mut line = self.clone();
        line.transport.confirm(account);
        line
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

    fn on(&self, lane: Lane) -> Arc<dyn AccountIdentityConnector> {
        Arc::new(Self {
            lane,
            ..self.clone()
        })
    }
}

impl FuturesConnector for BinanceFuturesClient {
    fn exchange_id(&self) -> ExchangeId {
        self.line.exchange
    }

    fn environment(&self) -> Environment {
        self.environment
    }

    /// What this client carries so far: the stories that bring orders, stops
    /// and events state what Binance does of each.
    fn capabilities(&self) -> FuturesCapabilities {
        FuturesCapabilities {
            account_id: AccountIdSource::Venue,
            ..FuturesCapabilities::default()
        }
    }
}

#[async_trait]
impl AccountIdentityConnector for BinanceFuturesClient {
    async fn account_ref(&self) -> Result<AccountRef, ExchangeError> {
        let key = self
            .transport
            .key_fingerprint()
            .ok_or(ExchangeError::MissingCredentials)?;
        let request =
            Request::signed(Effect::Read, self.line.balance_path, Vec::new()).on(self.lane);
        let account = account::account_of(self.transport.send(request).await?, &key)?;
        let venue = self.line.exchange.venue();
        Ok(AccountRef::new(venue, self.environment, account)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exchange::binance::futures::endpoints::endpoints;
    use crate::exchange::futures::tests::{API_KEY, StandIn, credentials};

    // No connector sends an order yet, so only from here can it be seen
    // whether the line behind a profile's route may.
    #[tokio::test]
    async fn a_line_trades_for_the_account_it_is_confirmed_for_and_not_with_other_credentials() {
        let stand_in = StandIn::of(&[(API_KEY, "SgsR")]).await;
        let documented = endpoints(Environment::Demo).expect("the endpoints");
        let line = BinanceFuturesClient {
            line: &LINEAR,
            environment: Environment::Demo,
            endpoints: documented.linear,
            lane: Lane::default(),
            transport: Transport::new(&LINEAR.product, stand_in.url.clone()),
        };
        let account = VenueAccountId::issued("SgsR").expect("an account");
        let signed = line.signed_by(credentials(API_KEY));
        let trading = signed.trading_for(&account);
        let order = async |line: &BinanceFuturesClient| {
            let order = Request::signed(Effect::Order, "fapi/v1/order", Vec::new());
            line.transport.send(order).await
        };
        order(&trading).await.expect("an order");
        for unproved in [signed, trading.signed_by(credentials("other-key"))] {
            order(&unproved).await.expect_err("an unproved account");
        }
        assert_eq!(
            stand_in.paths(),
            ["GET /fapi/v1/time", "POST /fapi/v1/order"]
        );
    }
}
