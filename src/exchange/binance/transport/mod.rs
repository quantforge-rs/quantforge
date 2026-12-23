//! The transport Binance's REST products share: the one choke point every
//! request of a product's connectors goes through, a signed call of the
//! WebSocket API ([`ws_api`]) among them. Behind every clone it holds what
//! the requests of one process share: Binance's clock, read before the first
//! signed request, the request weight, pauses and bans its answers report,
//! and the pause Binance asks of an account's new orders, kept for the API
//! key that signs them.
//!
//! For each request it waits its turn ([`budget`]), times and signs it by
//! the exchange's clock when it is signed, or by the local one where the
//! exchange's could not be read ([`clock`], [`super::signing`]), sends it,
//! reads the answer, with the weight it reports and any pause or ban
//! ([`answer`]), and sends it again only where [`retry`] allows. It logs a
//! request's method and path, never its query, which carries the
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
mod ws_api;

#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::Value;
use tracing::{debug, info, warn};
use url::Url;

use self::answer::{Failure, Limit};
use self::budget::{Cause, Gate, Scope, WeightBudget};
use self::clock::{Now, Pause, ServerClock, SystemPause};
pub(super) use self::request::{Effect, Product, Request, Signing};
use self::retry::Next;
pub(super) use self::ws_api::Frame;
use super::signing;
use crate::exchange::ApiCredentials;
use crate::model::KeyFingerprint;
use crate::{ExchangeError, ExchangeErrorKind};

/// How long a request waits for its whole answer: one still unanswered
/// then fails as unanswered ([`Failure::unanswered`]).
pub(super) const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug)]
pub(super) struct Transport {
    product: &'static Product,
    base_url: Url,
    /// The HTTP client, or why it could not be built, which fails every
    /// request unsent.
    http: Result<reqwest::Client, Arc<reqwest::Error>>,
    credentials: Option<ApiCredentials>,
    recv_window_ms: u64,
    shared: Arc<Mutex<Shared>>,
    /// The fingerprint of the API key it signs with, under which the budget
    /// keeps its account's pause of new orders.
    account: Option<KeyFingerprint>,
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
            // nothing else in the environment reaches the client. It follows
            // no redirect, since reqwest would carry the API key's header to
            // another host: the key goes to the base URL's host or nowhere.
            // A request unanswered after REQUEST_TIMEOUT fails as unanswered,
            // so an order or a cancel it took is looked up, never resent.
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(REQUEST_TIMEOUT)
                .build()
                .map_err(Arc::new),
            credentials: None,
            recv_window_ms: 5_000,
            shared: Arc::new(Mutex::new(Shared {
                clock: ServerClock::default(),
                budget: WeightBudget::new(product.weight_per_minute),
            })),
            account: None,
            pause: Arc::new(SystemPause::new()),
        }
    }

    pub(super) fn base_url(&self) -> &Url {
        &self.base_url
    }

    /// Whether it holds the credentials a signed request needs.
    pub(super) fn is_signed(&self) -> bool {
        self.credentials.is_some()
    }

    /// Signs with `credentials` from now on. Every clone keeps the IP's
    /// weight, pauses and bans; a pause of new orders belongs to the API
    /// key, so a clone given the key, again or anew, keeps it, and one given
    /// another key has its own.
    pub(super) fn set_credentials(&mut self, credentials: ApiCredentials) {
        self.account = Some(credentials.key_fingerprint());
        self.credentials = Some(credentials);
    }

    pub(super) fn set_http(&mut self, http: reqwest::Client) {
        self.http = Ok(http);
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
        // Whether Binance's clock could not be read for this request, which
        // is then signed by the local clock.
        let mut unread = false;
        loop {
            self.wait_turn(request.effect, request.effect == Effect::Read)
                .await?;
            let query = match credentials {
                Some(credentials) => {
                    let clock_read = self.shared().clock.is_read();
                    if !clock_read && !unread {
                        // Another request may have met a pause or a ban
                        // while the clock was read: this one waits its turn
                        // again before it is signed.
                        if let Err(err) = self.read_clock().await {
                            // A pause or a ban refuses this request too.
                            if err.kind() == ExchangeErrorKind::RateLimited {
                                return Err(err);
                            }
                            warn!(
                                product = self.product.name,
                                method = %method,
                                path = request.path,
                                "binance's clock could not be read, so this request is signed by \
                                 the local clock: {err}"
                            );
                            unread = true;
                        }
                        continue;
                    }
                    self.signed_query(credentials, &request.params)?
                }
                None => signing::encode_query(&request.params),
            };
            sends += 1;
            let failure = match self
                .send_once(
                    request.effect,
                    &url,
                    &query,
                    credentials,
                    request.data_answers,
                )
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
                    // Binance's refusal proves the request unprocessed, so it
                    // stands where the clock cannot be read again.
                    if let Err(err) = self.read_clock().await {
                        warn!(
                            product = self.product.name,
                            method = %method,
                            path = request.path,
                            "binance's clock could not be read again, so the request fails \
                             with binance's refusal of its timestamp: {err}"
                        );
                        return Err(failure.error);
                    }
                }
                Next::Resend { after_ms } => {
                    let after_ms = failure.wait_left(after_ms, self.pause.steady_ms());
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

    /// Waits until the budget lets a request that does `effect` go, or
    /// fails with its refusal.
    async fn wait_turn(&self, effect: Effect, metered: bool) -> Result<(), ExchangeError> {
        loop {
            let gate = {
                let shared = self.shared();
                let now = self.now_in(&shared);
                shared
                    .budget
                    .gate(now, effect, metered, self.account.as_ref())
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
    /// reports are recorded before a failure is returned, the weight and a
    /// ban that a 418's `Retry-After` dates as soon as those headers arrive,
    /// before its body is read, and a pause or a ban runs from then, however
    /// long the body takes. Where `data_answers`, a 400 or a 409 whose body
    /// carries `data` is the answer, its weight recorded all the same.
    async fn send_once(
        &self,
        effect: Effect,
        url: &Url,
        query: &str,
        credentials: Option<&ApiCredentials>,
        data_answers: bool,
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
        let http = self.http.as_ref().map_err(|err| Failure {
            error: ExchangeError::transport(Arc::clone(err)),
            status: None,
            retry_after_ms: None,
            answered_ms: None,
        })?;
        let mut builder = http.request(method, url);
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
        // No request goes out while the body of such a 418 is on its way,
        // and the weight its headers state counts though the body is lost.
        if let Some(until_ms) = answer::announced_ban(status, &headers, now) {
            self.shared().budget.ban(until_ms);
        }
        if let Some(weight) = answer::used_weight(&headers, self.product.used_weight_header) {
            let mut shared = self.shared();
            // Dated by the latest reading of the clock, which another
            // request may have taken since the headers came.
            let latest = self.now_in(&shared);
            shared.budget.record_used(latest, now.steady_ms, weight);
        }
        let api_key = credentials.map(|credentials| credentials.api_key.as_str());
        let body = match response.text().await {
            Ok(body) => answer::scrub(body, answer::signature_of(query), api_key),
            // A pause or a ban stands though the body that explains it is
            // lost; any other answer is as good as none.
            Err(err) if answer::announces_limit(status) => answer::lost_body(err),
            Err(err) => return Err(Failure::unanswered(err, effect)),
        };

        let data = (data_answers
            && matches!(
                status,
                reqwest::StatusCode::BAD_REQUEST | reqwest::StatusCode::CONFLICT
            ))
        .then(|| answer::refusal_data(&body))
        .flatten();
        let mut answer = answer::read(status, &headers, body, now);
        if let Some(value) = data {
            answer.result = Ok(value);
        }
        self.keep_limit(answer.limit);
        answer.result
    }

    /// Keeps the pause or the ban an answer announced, which holds back what
    /// every clone sends from now on.
    fn keep_limit(&self, limit: Option<Limit>) {
        let mut shared = self.shared();
        match limit {
            Some(Limit::Hold {
                until_ms,
                scope: Scope::All,
            }) => shared.budget.hold(until_ms),
            Some(Limit::Hold {
                until_ms,
                scope: Scope::Orders,
            }) => {
                if let Some(account) = &self.account {
                    shared.budget.hold_orders(account, until_ms);
                }
            }
            Some(Limit::Ban { until_ms }) => shared.budget.ban(until_ms),
            None => {}
        }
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

    fn join(&self, path: &str) -> Result<Url, ExchangeError> {
        self.base_url
            .join(path)
            .map_err(|err| ExchangeError::InvalidResponse {
                message: format!("failed to join base URL and path `{path}`: {err}"),
            })
    }
}
