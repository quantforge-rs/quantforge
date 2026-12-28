//! Binance Spot's client: the product the shared [`super::transport`]
//! sends for, and the type every Spot connector is implemented on
//! ([`super::venue`]). Public requests never carry the credentials, so one
//! client serves market data and the signed connectors alike.

use serde_json::Value;
use url::Url;

use super::errors;
use super::transport::{Effect, Product, Request, Signing, Transport};
use crate::exchange::ApiCredentials;
use crate::{ExchangeError, TimestampMs};

/// Binance Spot as the transport sees it: its clock at `GET /api/v3/time`,
/// the IP's request weight in `X-MBX-USED-WEIGHT-1M` against a limit of
/// 6000 a minute (the `REQUEST_WEIGHT` its `exchangeInfo` states), and the
/// percent-encoded signing sequence Spot requires since 2026-01-15. Its
/// WebSocket API is served beside each of its REST hosts: the testnet's and
/// the demo's by their names, and the production systems' by their domains.
pub(super) const SPOT: Product = Product {
    name: "spot",
    time_path: "api/v3/time",
    used_weight_header: "x-mbx-used-weight-1m",
    weight_per_minute: 6_000,
    signing: Signing::PercentEncodedQuery,
    classify: errors::classify,
    ws_api_hosts: &[
        (
            "testnet.binance.vision",
            "wss://ws-api.testnet.binance.vision/",
        ),
        ("demo-api.binance.com", "wss://demo-ws-api.binance.com/"),
        (".binance.com", "wss://ws-api.binance.com/"),
        (".binance.us", "wss://ws-api.binance.us/"),
    ],
    futures: None,
};

#[derive(Clone, Debug)]
pub struct BinanceSpotClient {
    transport: Transport,
}

impl BinanceSpotClient {
    pub fn new(base_url: Url) -> Self {
        Self {
            transport: Transport::new(&SPOT, base_url),
        }
    }

    pub fn with_credentials(mut self, credentials: ApiCredentials) -> Self {
        self.transport.set_credentials(credentials);
        self
    }

    /// Whether this client talks to Binance's production system rather than
    /// a testnet or a local stand-in.
    pub(super) fn production_endpoint(&self) -> bool {
        is_production_binance_url(self.transport.base_url())
    }

    /// The REST endpoint this client sends to, from which the stream of its
    /// market data is found ([`super::ws::stream_base`]).
    pub(super) fn base_url(&self) -> &Url {
        self.transport.base_url()
    }

    /// The transport every request of this client goes through, for the calls
    /// it makes on a connection of its own ([`super::user_data::open`]).
    pub(super) fn transport(&self) -> &Transport {
        &self.transport
    }

    /// Swaps in a caller-built HTTP client. One built with reqwest's
    /// `connection_verbose(true)` logs raw request bytes at trace level,
    /// including the `X-MBX-APIKEY` header. It keeps its own redirect
    /// policy, where the default client follows none: one that follows
    /// redirects carries that header to whatever host a redirect names.
    pub fn with_http(mut self, http: reqwest::Client) -> Self {
        self.transport.set_http(http);
        self
    }

    pub fn with_recv_window_ms(mut self, recv_window_ms: u64) -> Self {
        self.transport.set_recv_window_ms(recv_window_ms);
        self
    }

    /// An unsigned read of `path`.
    pub(super) async fn read_public(
        &self,
        path: &str,
        params: Vec<(&str, String)>,
    ) -> Result<Value, ExchangeError> {
        self.transport.send(Request::public(path, params)).await
    }

    /// A signed request that does `effect` at `path`.
    pub(super) async fn send_signed(
        &self,
        effect: Effect,
        path: &str,
        params: Vec<(&str, String)>,
    ) -> Result<Value, ExchangeError> {
        self.transport
            .send(Request::signed(effect, path, params))
            .await
    }

    /// A signed request that does `effect` at `path`, sent once: its first
    /// failure is final.
    pub(super) async fn send_signed_once(
        &self,
        effect: Effect,
        path: &str,
        params: Vec<(&str, String)>,
    ) -> Result<Value, ExchangeError> {
        self.transport
            .send(Request::signed(effect, path, params).once())
            .await
    }

    /// A cancel-replace with `params`, whose 400 or 409 that carries
    /// `data` answers for its halves. Sent again only where Binance proves it
    /// unprocessed, and never where `once`.
    pub(super) async fn send_cancel_replace(
        &self,
        params: Vec<(&str, String)>,
        once: bool,
    ) -> Result<Value, ExchangeError> {
        let request =
            Request::signed(Effect::Order, "api/v3/order/cancelReplace", params).answered_by_data();
        let request = if once { request.once() } else { request };
        self.transport.send(request).await
    }

    /// Binance's time, read from its clock, which also times every signed
    /// request after it.
    pub(super) async fn read_clock(&self) -> Result<TimestampMs, ExchangeError> {
        self.transport.read_clock().await
    }
}

const PRODUCTION_BINANCE_DOMAINS: [&str; 2] = ["binance.com", "binance.us"];

fn is_production_binance_url(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    PRODUCTION_BINANCE_DOMAINS.iter().any(|domain| {
        host == *domain
            || host
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_classifier_matches_production_hosts() {
        for raw in [
            "https://api.binance.com/",
            "https://api1.binance.com/",
            "https://api2.binance.com/",
            "https://api3.binance.com/",
            "https://api4.binance.com/",
            "https://api-gcp.binance.com/",
            "https://api5.binance.com/",
            "https://api.binance.us/",
            "https://binance.com/",
            "https://API.BINANCE.COM/",
            "https://api.binance.com:8443/",
            "https://api.binance.com./",
            "http://api1.binance.com/some/path",
        ] {
            let url = Url::parse(raw).expect("url");
            assert!(is_production_binance_url(&url), "for input {raw:?}");
        }
    }

    #[test]
    fn production_classifier_rejects_testnet_local_and_lookalike_hosts() {
        for raw in [
            "https://testnet.binance.vision/",
            "https://data-api.binance.vision/",
            "http://127.0.0.1:9/",
            "https://evil-binance.com/",
            "https://api.binance.com.evil.example/",
            "file:///tmp/no-host",
        ] {
            let url = Url::parse(raw).expect("url");
            assert!(!is_production_binance_url(&url), "for input {raw:?}");
        }
    }

    // The client's own base URL gains a trailing slash in `new`; the host,
    // and so the classification, is unaffected.
    #[test]
    fn the_client_classifies_its_own_base_url() {
        for (raw, production) in [
            ("https://api.binance.com", true),
            ("https://testnet.binance.vision", false),
        ] {
            let client = BinanceSpotClient::new(Url::parse(raw).expect("url"));
            assert_eq!(client.production_endpoint(), production, "for {raw}");
        }
    }
}
