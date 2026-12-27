//! Where Binance serves its two futures lines, as its documentation had it
//! on the day [`super`] names. Every host is written out whole for its line
//! and its environment, so that none is derived from another: a signed
//! request goes to one of these or nowhere.
//!
//! The USDⓈ-M streams are routed. Since 2026-04-23 each is served under
//! `/public`, `/market` or `/private` alone, and a subscription on another
//! route opens and stays silent. The demo system serves the same routes
//! without holding a stream to its own, so a wrong one shows on mainnet
//! only. COIN-M's documentation names no route: its streams are under the
//! host itself, on both systems.

use url::Url;

use crate::ExchangeError;
use crate::exchange::futures::{ByLine, FuturesEndpoints};
use crate::model::Environment;

/// One line's endpoints in one environment, as documented.
#[derive(Debug)]
struct Documented {
    rest: &'static str,
    public_stream: &'static str,
    market_stream: &'static str,
    private_stream: &'static str,
    order_api: &'static str,
}

const MAINNET: ByLine<Documented> = ByLine {
    linear: Documented {
        rest: "https://fapi.binance.com/",
        public_stream: "wss://fstream.binance.com/public/",
        market_stream: "wss://fstream.binance.com/market/",
        private_stream: "wss://fstream.binance.com/private/",
        order_api: "wss://ws-fapi.binance.com/ws-fapi/v1",
    },
    inverse: Documented {
        rest: "https://dapi.binance.com/",
        public_stream: "wss://dstream.binance.com/",
        market_stream: "wss://dstream.binance.com/",
        private_stream: "wss://dstream.binance.com/",
        order_api: "wss://ws-dapi.binance.com/ws-dapi/v1",
    },
};

/// The demo system's order APIs are documented on the host it had as the
/// futures testnet, which serves the same system.
const DEMO: ByLine<Documented> = ByLine {
    linear: Documented {
        rest: "https://demo-fapi.binance.com/",
        public_stream: "wss://demo-fstream.binance.com/public/",
        market_stream: "wss://demo-fstream.binance.com/market/",
        private_stream: "wss://demo-fstream.binance.com/private/",
        order_api: "wss://testnet.binancefuture.com/ws-fapi/v1",
    },
    inverse: Documented {
        rest: "https://demo-dapi.binance.com/",
        public_stream: "wss://demo-dstream.binance.com/",
        market_stream: "wss://demo-dstream.binance.com/",
        private_stream: "wss://demo-dstream.binance.com/",
        order_api: "wss://testnet.binancefuture.com/ws-dapi/v1",
    },
};

/// Where both lines are served in `environment`. Binance's futures have one
/// test system, its demo trading, so a testnet is refused rather than taken
/// for it.
pub(super) fn endpoints(
    environment: Environment,
) -> Result<ByLine<FuturesEndpoints>, ExchangeError> {
    let documented = match environment {
        Environment::Mainnet => MAINNET,
        Environment::Demo => DEMO,
        Environment::Testnet => {
            return Err(ExchangeError::InvalidRequest {
                message: "binance's futures have no testnet beside their demo trading: name the \
                          demo environment"
                    .to_string(),
            });
        }
    };
    Ok(ByLine {
        linear: documented.linear.parsed()?,
        inverse: documented.inverse.parsed()?,
    })
}

impl Documented {
    fn parsed(&self) -> Result<FuturesEndpoints, ExchangeError> {
        let url = |text: &str| {
            Url::parse(text).map_err(|err| ExchangeError::InvalidRequest {
                message: format!("the documented endpoint {text} is no URL: {err}"),
            })
        };
        Ok(FuturesEndpoints {
            rest: url(self.rest)?,
            public_stream: url(self.public_stream)?,
            market_stream: url(self.market_stream)?,
            private_stream: url(self.private_stream)?,
            order_api: url(self.order_api)?,
        })
    }
}
