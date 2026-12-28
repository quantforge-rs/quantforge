//! The transport Binance's REST products share: the one choke point every
//! request of a product's connectors goes through, a signed call of the
//! WebSocket API ([`ws_api`]) among them. Behind every clone it holds a
//! [`Quota`]: Binance's clock, read before the first signed request, and what
//! Binance counts against the requests of one process, the request weight,
//! pauses and bans its answers report, and an account's new orders, kept for
//! the API key that signs them and for the account it is confirmed to be.
//! Products that Binance counts together are given one quota.
//!
//! For each request ([`send`]) it waits its turn ([`budget`]), times and
//! signs it by the exchange's clock when it is signed, or by the local one
//! where the exchange's could not be read ([`clock`], [`super::signing`]),
//! sends it, reads the answer, with the counts it reports and any pause or
//! ban ([`answer`]), and sends it again only where [`retry`] allows. What is
//! open while an answer is on its way is settled even where the caller gives
//! the request up ([`pending`]). A monitoring read is sent once for everyone
//! who asks at once ([`reads`]). It logs a request's method and path, never
//! its query, which carries the signature: a transport error loses its URL
//! for the same reason, and an answer that echoes the signature or the API
//! key has them taken out before its text reaches an error.
//!
//! A [`Product`] names what differs between Binance's REST products. Spot's
//! is `super::client::SPOT`, and the two futures products' are in
//! `super::futures::client`, each with its own time endpoint, limits and
//! error codes, from its own API's documentation.

mod answer;
mod budget;
mod clock;
mod pending;
mod reads;
mod request;
mod retry;
mod send;
mod ws_api;

#[cfg(test)]
pub(crate) mod tests;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::Notify;
use url::Url;

use self::budget::Budget;
use self::clock::{Now, Pause, ServerClock, SystemPause};
use self::reads::SharedReads;
use self::request::Turn;
pub(super) use self::request::{Effect, FuturesRules, OrderWindow, Product, Request, Signing};
pub(super) use self::ws_api::Frame;
use crate::ExchangeError;
use crate::exchange::{ApiCredentials, Lane};
use crate::model::{KeyFingerprint, VenueAccountId};

/// How long a request waits for its whole answer: one still unanswered
/// then fails as unanswered ([`answer::Failure::unanswered`]).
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
    quota: Quota,
    /// What the account behind the credentials is known by, under each of
    /// which the budget counts its new orders and keeps their pause: the
    /// fingerprint of the API key, and the venue's ID once it is confirmed.
    accounts: Vec<VenueAccountId>,
    /// Whether that account was confirmed, without which a futures product
    /// is sent no order.
    confirmed: bool,
}

/// What Binance counts against this process, whichever of the products that
/// share it a request goes to; the monitoring reads that one answer serves;
/// and the clocks both are timed by. Binance's is one of them, so that every
/// product takes a window to end at the same moment, whichever has read it.
/// Clones share it.
#[derive(Clone, Debug)]
pub(super) struct Quota {
    budget: Arc<Mutex<Budget>>,
    /// Told each time the body of an answer that announced a limit has come,
    /// or is no longer waited for.
    settled: Arc<Notify>,
    reads: Arc<SharedReads>,
    clock: Arc<Mutex<ServerClock>>,
    pause: Arc<dyn Pause>,
}

impl Quota {
    /// The quota of `product`, and of every product with the same limits
    /// that Binance counts with it.
    pub(super) fn of(product: &Product) -> Self {
        Self {
            budget: Arc::new(Mutex::new(Budget::of(product))),
            settled: Arc::default(),
            reads: Arc::default(),
            clock: Arc::default(),
            pause: Arc::new(SystemPause::new()),
        }
    }
}

impl Transport {
    /// A transport for `product` at `base_url`, with a quota of its own.
    pub(super) fn new(product: &'static Product, base_url: Url) -> Self {
        Self::drawing_on(product, base_url, Quota::of(product))
    }

    /// A transport for `product` at `base_url`, whose requests count with
    /// those of every other transport given `quota`.
    pub(super) fn drawing_on(product: &'static Product, mut base_url: Url, quota: Quota) -> Self {
        if !base_url.as_str().ends_with('/') {
            base_url.set_path(&format!("{}/", base_url.path()));
        }
        // reqwest honors the HTTP(S)_PROXY/ALL_PROXY/NO_PROXY convention;
        // nothing else in the environment reaches the client. It follows
        // no redirect, since reqwest would carry the API key's header to
        // another host: the key goes to the base URL's host or nowhere.
        // A request unanswered after REQUEST_TIMEOUT fails as unanswered,
        // so an order or a cancel it took is looked up, never resent.
        let mut http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(REQUEST_TIMEOUT);
        // Futures requests go over http to a stand-in on this machine alone.
        // A proxy would be a third host there, and one that reads the key.
        if product.futures.is_some() && base_url.scheme() != "https" {
            http = http.no_proxy();
        }
        Self {
            product,
            base_url,
            http: http.build().map_err(Arc::new),
            credentials: None,
            recv_window_ms: 5_000,
            quota,
            accounts: Vec::new(),
            confirmed: false,
        }
    }

    pub(super) fn base_url(&self) -> &Url {
        &self.base_url
    }

    /// The fingerprint of the API key it signs with, where it has one.
    pub(super) fn key_fingerprint(&self) -> Option<KeyFingerprint> {
        self.credentials
            .as_ref()
            .map(ApiCredentials::key_fingerprint)
    }

    /// Whether it holds the credentials a signed request needs.
    pub(super) fn is_signed(&self) -> bool {
        self.credentials.is_some()
    }

    /// Signs with `credentials` from now on. Every clone keeps the IP's
    /// weight, pauses and bans; an account's orders and their pause belong
    /// to the API key, so a clone given the key, again or anew, keeps them,
    /// and one given another key has its own. Whose account the credentials
    /// open is no longer confirmed.
    pub(super) fn set_credentials(&mut self, credentials: ApiCredentials) {
        self.accounts = vec![VenueAccountId::KeyFingerprint(
            credentials.key_fingerprint(),
        )];
        self.confirmed = false;
        self.credentials = Some(credentials);
    }

    /// Takes `account` for the account behind the credentials, which its
    /// caller has proved to be the one it means to trade. A futures product
    /// may be sent orders and cancels from now on, and its new orders are
    /// counted with every other key's of that account.
    pub(super) fn confirm(&mut self, account: &VenueAccountId) {
        if !self.accounts.contains(account) {
            self.accounts.push(account.clone());
        }
        self.confirmed = true;
    }

    pub(super) fn set_http(&mut self, http: reqwest::Client) {
        self.http = Ok(http);
    }

    pub(super) fn set_recv_window_ms(&mut self, recv_window_ms: u64) {
        self.recv_window_ms = recv_window_ms;
    }

    #[cfg(test)]
    fn set_pause(&mut self, pause: Arc<dyn Pause>) {
        self.quota.pause = pause;
    }

    /// What decides whether a request of this product that does `effect` in
    /// `lane` waits, is refused, or goes again.
    fn turn(&self, effect: Effect, lane: Lane) -> Turn {
        Turn {
            effect,
            lane,
            futures: self.product.futures.is_some(),
        }
    }

    fn now(&self) -> Now {
        self.now_by(&self.clock())
    }

    fn now_by(&self, clock: &ServerClock) -> Now {
        clock.now(self.quota.pause.now_ms(), self.quota.pause.steady_ms())
    }

    fn clock(&self) -> MutexGuard<'_, ServerClock> {
        self.quota
            .clock
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// What `asked` does to the budget, or reads from it, as of now by the
    /// latest reading of the clock, which another request may have taken
    /// since this one's answer came. The clock is always locked before the
    /// budget.
    fn with_budget<T>(&self, asked: impl FnOnce(&mut Budget, Now) -> T) -> T {
        let clock = self.clock();
        let now = self.now_by(&clock);
        let mut budget = self
            .quota
            .budget
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        asked(&mut budget, now)
    }

    fn join(&self, path: &str) -> Result<Url, ExchangeError> {
        self.base_url
            .join(path)
            .map_err(|err| ExchangeError::InvalidResponse {
                message: format!("failed to join base URL and path `{path}`: {err}"),
            })
    }
}
