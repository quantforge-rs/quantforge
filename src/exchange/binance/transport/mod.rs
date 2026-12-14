//! The HTTP transport Binance's REST products share: the one choke point
//! every request of a product's connectors goes through. Behind every clone
//! it holds what the requests of one process share: Binance's clock, read
//! before the first signed request, and the request weight its answers
//! report.
//!
//! For each request it waits its turn ([`budget`]), times and signs it by
//! the exchange's clock when it is signed ([`clock`], [`super::signing`]),
//! sends it, reads the answer, with the weight it reports and any pause or
//! ban ([`answer`]), and sends it again only where [`retry`] allows. It
//! logs a request's method and path, never its query, which carries the
//! signature: a transport error loses its URL for the same reason, and an
//! answer that echoes the signature or the API key has them taken out
//! before its text reaches an error.
//!
//! A [`Product`] names what differs between Binance's REST products. Spot's
//! is `super::client::SPOT`; a futures product (ALG-759, QUA-192) names its
//! own time endpoint, weight header and limit, and signing sequence, each
//! from its own API's documentation.

mod answer;
mod budget;
mod clock;
mod retry;

#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use reqwest::Method;
use serde_json::Value;
use tracing::{debug, info, warn};
use url::Url;

use self::answer::{Failure, Limit};
use self::budget::{Cause, Gate, WeightBudget};
use self::clock::{Now, Pause, ServerClock, SystemPause};
use self::retry::Next;
use super::signing;
use super::types::BinanceServerTime;
use crate::exchange::ApiCredentials;
use crate::{ExchangeError, TimestampMs};

/// What tells one Binance REST product from another, as the transport sees
/// it.
#[derive(Debug)]
pub(super) struct Product {
    /// The product's name in the transport's logs, such as `spot`.
    pub(super) name: &'static str,
    /// The unsigned endpoint that answers `{"serverTime": …}`.
    pub(super) time_path: &'static str,
    /// The header that reports the request weight the IP used in the
    /// current minute.
    pub(super) used_weight_header: &'static str,
    /// The IP's request weight per minute.
    pub(super) weight_per_minute: u32,
    /// How the product signs a request.
    pub(super) signing: Signing,
}

/// How a product signs a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Signing {
    /// The parameters percent-encoded into the query, `recvWindow` and
    /// `timestamp` last, then `signature`, the HMAC-SHA256 of exactly that
    /// query: Spot's sequence since 2026-01-15 ([`super::signing`]).
    PercentEncodedQuery,
}

/// What a request does at the exchange, which decides what may hold it back
/// and what may send it again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Effect {
    /// Reads and changes nothing, sent with GET.
    Read,
    /// Places an order, sent with POST.
    Order,
    /// Cancels an order, sent with DELETE.
    Cancel,
}

impl Effect {
    fn method(self) -> Method {
        match self {
            Self::Read => Method::GET,
            Self::Order => Method::POST,
            Self::Cancel => Method::DELETE,
        }
    }
}

/// One request: what it does, its path under the base URL, its parameters
/// in the order they are sent, and whether it is signed.
#[derive(Debug)]
pub(super) struct Request<'a> {
    effect: Effect,
    path: &'a str,
    params: Vec<(&'a str, String)>,
    signed: bool,
}

impl<'a> Request<'a> {
    /// An unsigned read of `path`.
    pub(super) fn public(path: &'a str, params: Vec<(&'a str, String)>) -> Self {
        Self {
            effect: Effect::Read,
            path,
            params,
            signed: false,
        }
    }

    /// A signed request that does `effect` at `path`.
    pub(super) fn signed(effect: Effect, path: &'a str, params: Vec<(&'a str, String)>) -> Self {
        Self {
            effect,
            path,
            params,
            signed: true,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Transport {
    product: &'static Product,
    base_url: Url,
    http: reqwest::Client,
    credentials: Option<ApiCredentials>,
    recv_window_ms: u64,
    shared: Arc<Mutex<Shared>>,
    pause: Arc<dyn Pause>,
}

/// What every clone of a transport shares.
#[derive(Debug)]
struct Shared {
    clock: ServerClock,
    budget: WeightBudget,
}

impl Transport {
    pub(super) fn new(product: &'static Product, mut base_url: Url) -> Self {
        if !base_url.as_str().ends_with('/') {
            base_url.set_path(&format!("{}/", base_url.path()));
        }
        Self {
            product,
            base_url,
            // reqwest honors the HTTP(S)_PROXY/ALL_PROXY/NO_PROXY convention;
            // nothing else in the environment reaches the client.
            http: reqwest::Client::new(),
            credentials: None,
            recv_window_ms: 5_000,
            shared: Arc::new(Mutex::new(Shared {
                clock: ServerClock::default(),
                budget: WeightBudget::new(product.weight_per_minute),
            })),
            pause: Arc::new(SystemPause),
        }
    }

    pub(super) fn base_url(&self) -> &Url {
        &self.base_url
    }

    pub(super) fn set_credentials(&mut self, credentials: ApiCredentials) {
        self.credentials = Some(credentials);
    }

    pub(super) fn set_http(&mut self, http: reqwest::Client) {
        self.http = http;
    }

    pub(super) fn set_recv_window_ms(&mut self, recv_window_ms: u64) {
        self.recv_window_ms = recv_window_ms;
    }

    #[cfg(test)]
    fn set_pause(&mut self, pause: Arc<dyn Pause>) {
        self.pause = pause;
    }

    /// Sends `request` and returns its answer's JSON: it waits its turn, is
    /// signed at the exchange's time when it is signed, and goes again where
    /// [`retry::decide`] says so.
    pub(super) async fn send(&self, request: Request<'_>) -> Result<Value, ExchangeError> {
        let credentials = if request.signed {
            Some(
                self.credentials
                    .as_ref()
                    .ok_or(ExchangeError::MissingCredentials)?,
            )
        } else {
            None
        };
        let url = self.join(request.path)?;
        let method = request.effect.method();
        let mut sends = 0;
        let mut resynced = false;
        loop {
            self.wait_turn(request.effect, request.effect == Effect::Read)
                .await?;
            let query = match credentials {
                Some(credentials) => {
                    let clock_read = self.shared().clock.is_read();
                    if !clock_read {
                        self.read_clock().await?;
                    }
                    self.signed_query(credentials, &request.params)?
                }
                None => signing::encode_query(&request.params),
            };
            sends += 1;
            let failure = match self.send_once(&method, &url, &query, credentials).await {
                Ok(value) => return Ok(value),
                Err(failure) => failure,
            };
            match retry::decide(request.effect, &failure, sends, resynced) {
                Next::Fail => return Err(failure.error),
                Next::Resync => {
                    warn!(
                        product = self.product.name,
                        method = %method,
                        path = request.path,
                        "binance refused the request's timestamp: reading its clock again \
                         and sending the request again"
                    );
                    resynced = true;
                    self.read_clock().await?;
                }
                Next::Resend { after_ms } => {
                    warn!(
                        product = self.product.name,
                        method = %method,
                        path = request.path,
                        kind = %failure.error.kind(),
                        wait_ms = after_ms,
                        "sending a binance request again after it failed: {}",
                        failure.error
                    );
                    self.pause.sleep(after_ms).await;
                }
            }
        }
    }

    /// Reads the exchange's clock, records the offset every signed request
    /// is then timed by, and returns the exchange's time. A clock read is
    /// held back by a pause or a ban, never by the weight budget: an order
    /// may be waiting on it.
    pub(super) async fn read_clock(&self) -> Result<TimestampMs, ExchangeError> {
        self.wait_turn(Effect::Read, false).await?;
        let url = self.join(self.product.time_path)?;
        let sent_ms = self.pause.now_ms();
        let raw = self
            .send_once(&Method::GET, &url, "", None)
            .await
            .map_err(|failure| failure.error)?;
        let received_ms = self.pause.now_ms();
        let time: BinanceServerTime =
            serde_json::from_value(raw).map_err(|err| ExchangeError::InvalidResponse {
                message: format!("failed to decode time response: {err}"),
            })?;
        self.shared()
            .clock
            .record(time.server_time, sent_ms, received_ms);
        Ok(time.server_time)
    }

    /// Waits until the budget lets a request that does `effect` go, or
    /// fails with its refusal.
    async fn wait_turn(&self, effect: Effect, metered: bool) -> Result<(), ExchangeError> {
        loop {
            let gate = {
                let shared = self.shared();
                shared
                    .budget
                    .gate(shared.clock.now(self.pause.now_ms()), effect, metered)
            };
            match gate {
                Gate::Go => return Ok(()),
                Gate::Refuse(error) => return Err(error),
                Gate::Wait { ms, cause } => {
                    match cause {
                        Cause::Held => warn!(
                            product = self.product.name,
                            wait_ms = ms,
                            "waiting out the pause binance asked for in a 429 before sending"
                        ),
                        Cause::Spent { used, limit } => info!(
                            product = self.product.name,
                            wait_ms = ms,
                            used_weight = used,
                            weight_limit = limit,
                            "this minute used {}% of binance's request weight: reads wait for \
                             the next minute, and orders keep the rest",
                            budget::READ_SHARE_PERCENT
                        ),
                    }
                    self.pause.sleep(ms).await;
                }
            }
        }
    }

    /// One send, and its answer read: the weight and any pause or ban it
    /// reports are recorded before a failure is returned.
    async fn send_once(
        &self,
        method: &Method,
        url: &Url,
        query: &str,
        credentials: Option<&ApiCredentials>,
    ) -> Result<Value, Failure> {
        let mut url = url.clone();
        if !query.is_empty() {
            url.set_query(Some(query));
        }
        debug!(
            product = self.product.name,
            method = %method,
            path = url.path(),
            "sending a binance request"
        );
        let mut builder = self.http.request(method.clone(), url);
        if let Some(credentials) = credentials {
            builder = builder.header("X-MBX-APIKEY", &credentials.api_key);
        }
        let response = builder.send().await.map_err(Failure::transport)?;
        let status = response.status();
        let headers = response.headers().clone();
        let body = response.text().await.map_err(Failure::transport)?;
        let api_key = credentials.map(|credentials| credentials.api_key.as_str());
        let body = answer::scrub(body, query, api_key);

        let now = self.now();
        let answer = answer::read(status, &headers, body, self.product.used_weight_header, now);
        let mut shared = self.shared();
        if let Some(weight) = answer.used_weight {
            shared.budget.record_used(now, weight);
        }
        match answer.limit {
            Some(Limit::Hold { until_ms, scope }) => shared.budget.hold(until_ms, scope),
            Some(Limit::Ban { until_ms }) => shared.budget.ban(until_ms),
            None => {}
        }
        answer.result
    }

    fn signed_query(
        &self,
        credentials: &ApiCredentials,
        params: &[(&str, String)],
    ) -> Result<String, ExchangeError> {
        let timestamp_ms = self.now().exchange_ms;
        match self.product.signing {
            Signing::PercentEncodedQuery => signing::signed_query(
                &credentials.secret,
                params,
                self.recv_window_ms,
                timestamp_ms,
            ),
        }
    }

    fn now(&self) -> Now {
        let local_ms = self.pause.now_ms();
        self.shared().clock.now(local_ms)
    }

    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn join(&self, path: &str) -> Result<Url, ExchangeError> {
        self.base_url
            .join(path)
            .map_err(|err| ExchangeError::InvalidResponse {
                message: format!("failed to join base URL and path `{path}`: {err}"),
            })
    }
}
