//! The HTTP transport Binance's REST products share: the one choke point
//! every request of a product's connectors goes through. Behind every clone
//! it holds what the requests of one process share: Binance's clock, read
//! before the first signed request, and the request weight, pauses and bans
//! its answers report. The clones that sign for one account also share the
//! pause Binance asks of that account's new orders.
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
mod request;
mod retry;

#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::Value;
use tracing::{debug, info, warn};
use url::Url;

use self::answer::{Failure, Limit};
use self::budget::{Cause, Gate, Scope, WeightBudget};
use self::clock::{Now, Pause, ServerClock, SystemPause};
pub(super) use self::request::{Effect, Product, Request, Signing};
use self::retry::Next;
use super::signing;
use super::types::BinanceServerTime;
use crate::exchange::ApiCredentials;
use crate::{ExchangeError, TimestampMs};

#[derive(Clone, Debug)]
pub(super) struct Transport {
    product: &'static Product,
    base_url: Url,
    http: reqwest::Client,
    credentials: Option<ApiCredentials>,
    recv_window_ms: u64,
    shared: Arc<Mutex<Shared>>,
    /// The end of the pause Binance asked of the account's new orders
    /// (-1015), by the steady clock. Binance counts orders per account, so
    /// the clones that sign with the same credentials share it.
    orders_held: Arc<Mutex<Option<i64>>>,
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
            orders_held: Arc::default(),
            pause: Arc::new(SystemPause::new()),
        }
    }

    pub(super) fn base_url(&self) -> &Url {
        &self.base_url
    }

    /// Signs with `credentials` from now on. A clone given other
    /// credentials keeps the IP's weight, pauses and bans, and starts its
    /// own pause of new orders.
    pub(super) fn set_credentials(&mut self, credentials: ApiCredentials) {
        self.credentials = Some(credentials);
        self.orders_held = Arc::default();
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
                        // Another request may have met a pause or a ban
                        // while the clock was read: this one waits its turn
                        // again before it is signed.
                        self.read_clock().await?;
                        continue;
                    }
                    self.signed_query(credentials, &request.params)?
                }
                None => signing::encode_query(&request.params),
            };
            sends += 1;
            let failure = match self
                .send_once(request.effect, &url, &query, credentials)
                .await
            {
                Ok(value) => return Ok(value),
                Err(failure) => failure,
            };
            let next = if request.resend {
                retry::decide(request.effect, &failure, sends, resynced)
            } else {
                Next::Fail
            };
            match next {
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
            .send_once(Effect::Read, &url, "", None)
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
            let orders_held_until_ms = *self.orders_held();
            let gate = {
                let shared = self.shared();
                let now = self.now_in(&shared);
                shared
                    .budget
                    .gate(now, effect, metered, orders_held_until_ms)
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

    /// One send of a request that does `effect`, and its answer read, as of
    /// the moment its headers arrive: the weight and any pause or ban it
    /// reports are recorded before a failure is returned, a ban that a
    /// 418's `Retry-After` dates as soon as those headers arrive, before its
    /// body is read, and a pause or a ban runs from then, however long the
    /// body takes.
    async fn send_once(
        &self,
        effect: Effect,
        url: &Url,
        query: &str,
        credentials: Option<&ApiCredentials>,
    ) -> Result<Value, Failure> {
        let method = effect.method();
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
        let mut builder = self.http.request(method, url);
        if let Some(credentials) = credentials {
            builder = builder.header("X-MBX-APIKEY", &credentials.api_key);
        }
        let response = builder
            .send()
            .await
            .map_err(|err| Failure::unanswered(err, effect))?;
        let status = response.status();
        let headers = response.headers().clone();
        let now = self.now();
        // No request goes out while the body of such a 418 is on its way.
        if let Some(until_ms) = answer::announced_ban(status, &headers, now) {
            self.shared().budget.ban(until_ms);
        }
        let api_key = credentials.map(|credentials| credentials.api_key.as_str());
        let body = match response.text().await {
            Ok(body) => answer::scrub(body, query, api_key),
            // A pause or a ban stands though the body that explains it is
            // lost; any other answer is as good as none.
            Err(err) if answer::announces_limit(status) => answer::lost_body(err),
            Err(err) => return Err(Failure::unanswered(err, effect)),
        };

        let answer = answer::read(status, &headers, body, self.product.used_weight_header, now);
        {
            let mut shared = self.shared();
            if let Some(weight) = answer.used_weight {
                shared.budget.record_used(now, weight);
            }
            match answer.limit {
                Some(Limit::Hold {
                    until_ms,
                    scope: Scope::All,
                }) => shared.budget.hold(until_ms),
                Some(Limit::Ban { until_ms }) => shared.budget.ban(until_ms),
                Some(Limit::Hold {
                    scope: Scope::Orders,
                    ..
                })
                | None => {}
            }
        }
        if let Some(Limit::Hold {
            until_ms,
            scope: Scope::Orders,
        }) = answer.limit
        {
            budget::extend(&mut self.orders_held(), until_ms);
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
        self.now_in(&self.shared())
    }

    fn now_in(&self, shared: &Shared) -> Now {
        shared
            .clock
            .now(self.pause.now_ms(), self.pause.steady_ms())
    }

    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn orders_held(&self) -> MutexGuard<'_, Option<i64>> {
        self.orders_held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn join(&self, path: &str) -> Result<Url, ExchangeError> {
        self.base_url
            .join(path)
            .map_err(|err| ExchangeError::InvalidResponse {
                message: format!("failed to join base URL and path `{path}`: {err}"),
            })
    }
}
