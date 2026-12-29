//! Sending: a request waits its turn, is signed at the exchange's time, goes
//! out, has its answer read and what that answer limits kept, and goes again
//! where [`retry::decide`] says so.

use std::sync::Arc;

use serde_json::Value;
use tracing::{debug, info, warn};
use url::Url;

use super::super::signing;
use super::answer::{self, Failure, Limit};
use super::budget::{Cause, Gate, Scope, Spent};
use super::pending::{Announced, OnItsWay};
use super::reads::Key;
use super::request::Turn;
use super::retry::{self, Next};
use super::{Effect, Request, Signing, Transport};
use crate::exchange::{ApiCredentials, Lane};
use crate::{ExchangeError, ExchangeErrorKind};

impl Transport {
    /// Sends `request` and returns its answer's JSON. A read in the
    /// monitoring lane is answered with every other one like it
    /// ([`super::reads`]), unless it asks alone.
    pub(in super::super) async fn send(
        &self,
        request: Request<'_>,
    ) -> Result<Value, ExchangeError> {
        let shared = request.effect == Effect::Read && request.lane == Lane::Monitoring;
        if !shared || request.alone {
            return self.send_alone(request).await;
        }
        let signer = match &self.credentials {
            Some(credentials) if request.signed => {
                Some(signing::sign(&credentials.secret, &credentials.api_key)?)
            }
            _ => None,
        };
        let key = Key {
            product: self.product.name,
            path: request.path.to_string(),
            query: signing::encode_query(&request.params),
            signer,
        };
        self.quota
            .reads
            .read(key, self.quota.pause.as_ref(), self.send_alone(request))
            .await
    }

    /// Sends `request` for its caller alone: it waits its turn, is signed at
    /// the exchange's time when it is signed, and goes again where
    /// [`retry::decide`] says so.
    async fn send_alone(&self, request: Request<'_>) -> Result<Value, ExchangeError> {
        // The API key goes with a signed request and with one that carries
        // the key alone; only the first is timed and signed.
        let credentials = if request.signed || request.keyed {
            Some(
                self.credentials
                    .as_ref()
                    .ok_or(ExchangeError::MissingCredentials)?,
            )
        } else {
            None
        };
        let signer = credentials.filter(|_| request.signed);
        let turn = self.turn(request.effect, request.lane);
        if turn.futures && request.effect != Effect::Read && !self.confirmed {
            return Err(ExchangeError::InvalidRequest {
                message: format!(
                    "no {} goes to binance's {} before the account behind the credentials is \
                     confirmed to be the profile's",
                    match request.effect {
                        Effect::Setting => "setting change",
                        Effect::StreamKey | Effect::StreamKeyRenewal =>
                            "request for a stream's key",
                        Effect::Read | Effect::Order | Effect::Cancel => "order or cancel",
                    },
                    self.product.name
                ),
            });
        }
        let url = self.join(request.path)?;
        let method = request.effect.method();
        let mut sends = 0;
        let mut resynced = false;
        // Whether Binance's clock could not be read for this request, which
        // is then signed by the local clock.
        let mut unread = false;
        loop {
            self.wait_turn(turn).await?;
            if signer.is_some() && !unread && !self.clock().is_read() {
                // Another request may have met a pause or a ban while the
                // clock was read: this one waits its turn again before it is
                // signed.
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
            let order = if turn.futures && request.effect == Effect::Order {
                let Some(order) = self.count_order(turn) else {
                    continue;
                };
                Some(order)
            } else {
                None
            };
            let query = match signer {
                Some(credentials) => self.signed_query(credentials, &request.params)?,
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
                    order,
                )
                .await
            {
                Ok(value) => return Ok(value),
                Err(failure) => failure,
            };
            let next = if request.resend {
                retry::decide(turn, &failure, sends, resynced)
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
                    let after_ms = failure.wait_left(after_ms, self.quota.pause.steady_ms());
                    warn!(
                        product = self.product.name,
                        method = %method,
                        path = request.path,
                        kind = %failure.error.kind(),
                        wait_ms = after_ms,
                        "sending a binance request again after it failed: {}",
                        failure.error
                    );
                    self.quota.pause.sleep(after_ms).await;
                }
            }
        }
    }

    /// Waits until the budget lets a request of `turn` go, or fails with its
    /// refusal.
    pub(super) async fn wait_turn(&self, turn: Turn) -> Result<(), ExchangeError> {
        loop {
            // Listened for from before the budget is asked, so that a body
            // that comes right after is not missed.
            let settled = self.quota.settled.notified();
            match self.with_budget(|budget, now| budget.gate(now, turn, &self.accounts)) {
                Gate::Go => return Ok(()),
                Gate::Refuse(error) => return Err(error),
                Gate::AwaitBody { ms } => {
                    debug!(
                        product = self.product.name,
                        "waiting for the body of an answer that announces a rate limit, to know \
                         whether it holds this request back"
                    );
                    tokio::select! {
                        biased;
                        () = settled => {}
                        () = self.quota.pause.sleep(ms) => {}
                    }
                }
                Gate::Wait { ms, cause } => {
                    match cause {
                        Cause::Held => warn!(
                            product = self.product.name,
                            wait_ms = ms,
                            "waiting out the pause binance's 429 calls for before sending"
                        ),
                        Cause::Spent { used, limit, share } => info!(
                            product = self.product.name,
                            wait_ms = ms,
                            used_weight = used,
                            weight_limit = limit,
                            "this minute used {share}% of binance's request weight: this read \
                             waits for the next minute, and leaves the rest to what cannot wait"
                        ),
                    }
                    self.quota.pause.sleep(ms).await;
                }
            }
        }
    }

    /// One send of a request that does `effect`, and its answer read, as of
    /// the moment its headers arrive: the counts and any pause or ban it
    /// reports are recorded before a failure is returned, the counts and a
    /// ban that a 418's `Retry-After` dates as soon as those headers arrive,
    /// before its body is read, and a pause or a ban runs from then, however
    /// long the body takes. Until the body says what it limits it holds back
    /// every request, and one whose caller gives the request up meanwhile is
    /// kept as one whose body is lost. Where `data_answers`, a 400 or a 409
    /// whose body carries `data` is the answer, its weight recorded all the
    /// same. A futures `order` is on its way until those headers arrive.
    pub(super) async fn send_once(
        &self,
        effect: Effect,
        url: &Url,
        query: &str,
        credentials: Option<&ApiCredentials>,
        data_answers: bool,
        order: Option<OnItsWay<'_>>,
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
        // and what its headers count stands though the body is lost.
        let ban = answer::announced_ban(status, &headers, now);
        let limit = answer::limit_without_body(status, &headers, now)
            .filter(|limit| self.holds_back(*limit));
        let weight = answer::stated_count(&headers, self.product.used_weight_header);
        let placed: Vec<Option<u32>> = self
            .product
            .futures
            .iter()
            .flat_map(|rules| rules.order_windows)
            .map(|window| answer::stated_count(&headers, window.count_header))
            .collect();
        let (held_until_ms, spent) = self.with_budget(|budget, latest| {
            if let Some(until_ms) = ban {
                budget.ban(until_ms);
            }
            if let Some(weight) = weight {
                budget.record_used(latest, now.steady_ms, weight);
            }
            budget.record_placed(latest, now.steady_ms, &self.accounts, &placed);
            let answered = latest.at(now.steady_ms);
            if let Some(order) = order {
                order.land(budget, answered, &placed);
            }
            (
                limit.map(|limit| budget.announce(latest, limit)),
                budget.spent(answered, &self.accounts, &placed),
            )
        });
        let mut announced = Announced {
            transport: self,
            limit,
            held_until_ms,
            spent,
        };
        let api_key = credentials.map(|credentials| credentials.api_key.as_str());
        let body = match response.text().await {
            Ok(body) => answer::scrub(body, answer::signature_of(query), api_key),
            // A pause or a ban stands though the body that explains it is
            // lost, and a 429 whose limit is not told holds back every
            // request: sending past the IP's limit ends in a ban. Any other
            // answer is as good as none.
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
        let mut answer = answer::read(status, &headers, body, now, self.product.classify);
        if let Some(value) = data {
            answer.result = Ok(value);
        }
        announced.limit = answer.limit;
        answer.result
    }

    /// Whether `limit` holds anything back: a 429 that names no pause does
    /// not on Spot, as Binance's Spot answers always name one.
    fn holds_back(&self, limit: Limit) -> bool {
        self.product.futures.is_some() || !matches!(limit, Limit::Unstated { .. })
    }

    /// Keeps the pause or the ban an answer announced, which holds back what
    /// every clone sends from now on. `spent` is what the counts of new
    /// orders said as its headers arrived.
    pub(super) fn keep_limit(&self, limit: Option<Limit>, spent: Spent) {
        let Some(limit) = limit.filter(|limit| self.holds_back(*limit)) else {
            return;
        };
        self.with_budget(|budget, now| match limit {
            Limit::Hold {
                until_ms,
                scope: Scope::All,
            } => budget.hold(until_ms),
            Limit::Hold {
                until_ms,
                scope: Scope::Orders,
            } => budget.hold_orders(&self.accounts, until_ms),
            Limit::Unstated {
                answered_ms,
                scope,
                named,
            } => budget.hold_spent(now, answered_ms, scope, named, spent, &self.accounts),
            Limit::Ban { until_ms } => budget.ban(until_ms),
        });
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
}
