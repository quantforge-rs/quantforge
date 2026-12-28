//! Signed calls of Binance's WebSocket API, on a connection to the host that
//! serves it beside the REST endpoint. A call is held to what a REST request
//! is: it waits its turn under the IP's weight, pauses and bans, which the
//! two APIs share; it is timed by Binance's clock, which is read before the
//! connection opens where no request has read it, and signed
//! ([`signing::call_signature`]); and its answer, an HTTP status and a body
//! in one frame, is classified as a REST answer is, with the weight it
//! reports and the pause or the ban it announces kept for every request
//! after it.
//!
//! A call carries the API key and a signature in its frame, so no frame is
//! logged here, and both are taken out of whatever Binance sends back before
//! any of it reaches an error.

use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::time::timeout;
use tracing::{debug, warn};
use url::Url;
use uuid::Uuid;

use super::super::signing;
use super::super::socket::{Limits, Read, Socket, Unopened, lost, served_from};
use super::super::types::{BinanceWsApiError, BinanceWsApiFrame};
use super::budget::Spent;
use super::{Effect, REQUEST_TIMEOUT, Transport, answer};
use crate::exchange::{ApiCredentials, Lane};
use crate::{ExchangeError, ExchangeErrorKind};

/// Where a host serves its WebSocket API.
const WS_API_PATH: &str = "ws-api/v3";

/// A frame of the WebSocket API, read.
#[derive(Debug)]
pub(in super::super) enum Frame {
    /// The answer to the call `id`; or, where it names none, an error
    /// Binance sends of its own accord, as it does of an API key it has
    /// stopped taking.
    Answer {
        id: Option<String>,
        result: Result<Value, ExchangeError>,
    },
    /// An event, under the subscription that brings it: one about the
    /// connection itself names none.
    Event {
        subscription: Option<i64>,
        event: Value,
    },
}

/// A call as it goes out, and what tells its answer from another's.
struct Call {
    id: String,
    frame: String,
    signature: String,
}

impl Transport {
    /// Opens a connection to the WebSocket API for `what`, which ends and
    /// fails within `limits`. The calls on it are signed by Binance's clock,
    /// so that is read first, where no request has read it yet; opening one
    /// costs request weight, so it waits its turn; and a refusal's pause or
    /// ban holds back every request.
    pub(in super::super) async fn connect(
        &self,
        what: &str,
        limits: Limits,
    ) -> Result<Socket, ExchangeError> {
        let url = self.ws_api_url(what)?;
        let clock_read = self.clock().is_read();
        if !clock_read && let Err(err) = self.read_clock().await {
            // A pause or a ban refuses the connection too.
            if err.kind() == ExchangeErrorKind::RateLimited {
                return Err(err);
            }
            warn!(
                product = self.product.name,
                "binance's clock could not be read, so the calls of its {what} are signed by the \
                 local clock: {err}"
            );
        }
        self.wait_turn(self.turn(Effect::Read, Lane::Ordinary))
            .await?;
        debug!(product = self.product.name, url = %url, "opening binance's {what}");
        let unopened = match Socket::open(&url, what.to_string(), limits).await {
            Ok(socket) => return Ok(socket),
            Err(unopened) => unopened,
        };
        if let Unopened::Refused {
            status,
            headers,
            body,
        } = &unopened
        {
            let classify = self.product.classify;
            let refusal = answer::read(*status, headers, body.clone(), self.now(), classify);
            self.keep_limit(refusal.limit, Spent::default());
        }
        Err(unopened.into_error(what))
    }

    /// Where the WebSocket API of the REST endpoint is served, for `what`:
    /// Binance's own host for each of its product's REST hosts
    /// ([`super::Product::ws_api_hosts`]), and for any other host that host
    /// itself. A product that names no hosts has its calls refused, so that
    /// its credentials never reach another product's.
    pub(super) fn ws_api_url(&self, what: &str) -> Result<Url, ExchangeError> {
        let hosts = self.product.ws_api_hosts;
        if hosts.is_empty() {
            return Err(ExchangeError::InvalidRequest {
                message: format!(
                    "no websocket api is called for binance's {}, so it serves no {what}",
                    self.product.name
                ),
            });
        }
        served_from(&self.base_url, hosts, what)?
            .join(WS_API_PATH)
            .map_err(|err| ExchangeError::InvalidRequest {
                message: format!("the path {WS_API_PATH} could not be joined to a URL: {err}"),
            })
    }

    /// Calls `method`, which takes no parameter but the signed ones, on
    /// `socket`, and returns its answer's result. A call whose timestamp
    /// Binance refuses goes once more, by its clock read again. What
    /// Binance pushes before it answers is kept for the socket's next read.
    pub(in super::super) async fn call(
        &self,
        socket: &mut Socket,
        method: &'static str,
    ) -> Result<Value, ExchangeError> {
        let credentials = self
            .credentials
            .as_ref()
            .ok_or(ExchangeError::MissingCredentials)?;
        let mut resynced = false;
        loop {
            self.wait_turn(self.turn(Effect::Read, Lane::Ordinary))
                .await?;
            let call = self.signed_call(credentials, method)?;
            debug!(
                product = self.product.name,
                method, "calling binance's websocket api"
            );
            socket.send(call.frame).await?;
            let answered = timeout(
                REQUEST_TIMEOUT,
                self.answer_to(socket, &call.id, &call.signature),
            );
            let refused = match answered.await {
                Ok(Ok(result)) => return Ok(result),
                Ok(Err(refused)) => refused,
                Err(_) => {
                    return Err(lost(format!(
                        "binance's {} did not answer {method} within {REQUEST_TIMEOUT:?}",
                        socket.what()
                    )));
                }
            };
            if refused.kind() != ExchangeErrorKind::ClockSkew || resynced {
                return Err(refused);
            }
            warn!(
                product = self.product.name,
                method,
                "binance refused the call's timestamp: reading its clock again and calling again"
            );
            resynced = true;
            if let Err(err) = self.read_clock().await {
                warn!(
                    product = self.product.name,
                    method,
                    "binance's clock could not be read again, so the call fails with binance's \
                     refusal of its timestamp: {err}"
                );
                return Err(refused);
            }
        }
    }

    /// Reads one frame of `what`, its text without `signature`, which the
    /// call that is waited for carried, or the API key. An answer's weight
    /// is recorded, and so is the pause or the ban it announces.
    pub(in super::super) fn read_frame(
        &self,
        what: &str,
        text: &str,
        signature: Option<&str>,
    ) -> Result<Frame, ExchangeError> {
        let api_key = self
            .credentials
            .as_ref()
            .map(|credentials| credentials.api_key.as_str());
        let text = answer::scrub(text.to_string(), signature, api_key);
        // Said without the frame: one of an account's stream holds its
        // orders or balances.
        let unreadable = |why: String| ExchangeError::InvalidResponse {
            message: format!("a frame of binance's {what} could not be read: {why}"),
        };
        let frame: BinanceWsApiFrame =
            serde_json::from_str(&text).map_err(|err| unreadable(err.to_string()))?;
        if let Some(event) = frame.event {
            return Ok(Frame::Event {
                subscription: frame.subscription_id,
                event,
            });
        }
        let status = frame
            .status
            .and_then(|status| StatusCode::from_u16(status).ok())
            .ok_or_else(|| unreadable("it is neither an answer nor an event".to_string()))?;
        let weight = frame.rate_limits.iter().flatten().find(|limit| {
            limit.limit_type == "REQUEST_WEIGHT"
                && limit.interval == "MINUTE"
                && limit.interval_num == 1
        });
        if let Some(weight) = weight {
            self.with_budget(|budget, now| budget.record_used(now, now.steady_ms, weight.count));
        }
        let result = if status.is_success() {
            Ok(frame.result.unwrap_or(Value::Null))
        } else {
            Err(self.refused_call(status, frame.error))
        };
        let id = frame.id.and_then(|id| id.as_str().map(ToString::to_string));
        Ok(Frame::Answer { id, result })
    }

    /// The error an answer of `status` and `error` is, its pause or its ban
    /// kept. Binance dates the end of either by its own clock, beside that
    /// clock's time as it answered, so neither is measured by the local one.
    fn refused_call(&self, status: StatusCode, error: Option<BinanceWsApiError>) -> ExchangeError {
        let Some(error) = error else {
            let message = format!("http {status}, with no error to say why");
            let kind = (self.product.classify)(status, None, &message);
            return ExchangeError::api(kind, None, message);
        };
        let now = self.now();
        let pause_ms = error.data.and_then(|data| {
            let answered_ms = data.server_time.unwrap_or(now.exchange_ms);
            Some(data.retry_after?.saturating_sub(answered_ms).max(0))
        });
        let kind = (self.product.classify)(status, Some(error.code), &error.msg);
        let (limit, message) =
            answer::announced_limit(status, Some(error.code), error.msg, pause_ms, now);
        self.keep_limit(limit, Spent::default());
        ExchangeError::api(kind, Some(error.code), message)
    }

    /// The answer to the call `id`, which `signature` signed. Every event
    /// read before it is kept; an error that names no call is its answer
    /// too.
    async fn answer_to(
        &self,
        socket: &mut Socket,
        id: &str,
        signature: &str,
    ) -> Result<Value, ExchangeError> {
        loop {
            let text = match socket.fresh().await? {
                Read::Text(text) => text,
                Read::Lifetime | Read::Closed => {
                    return Err(lost(format!(
                        "binance closed its {} before it answered",
                        socket.what()
                    )));
                }
            };
            match self.read_frame(socket.what(), text.as_str(), Some(signature))? {
                Frame::Answer {
                    id: answered,
                    result,
                } if answered.as_deref().is_none_or(|answered| answered == id) => return result,
                Frame::Answer { .. } => debug!("binance answered another call: passed over"),
                Frame::Event { .. } => socket.keep(text),
            }
        }
    }

    /// `method`, signed at Binance's time as of now.
    fn signed_call(
        &self,
        credentials: &ApiCredentials,
        method: &str,
    ) -> Result<Call, ExchangeError> {
        let timestamp_ms = self.now().exchange_ms;
        let signature = signing::call_signature(
            &credentials.secret,
            &[
                ("apiKey", credentials.api_key.clone()),
                ("recvWindow", self.recv_window_ms.to_string()),
                ("timestamp", timestamp_ms.to_string()),
            ],
        )?;
        let id = Uuid::new_v4().to_string();
        let frame = json!({
            "id": id,
            "method": method,
            "params": {
                "apiKey": credentials.api_key,
                "recvWindow": self.recv_window_ms,
                "timestamp": timestamp_ms,
                "signature": signature,
            },
        })
        .to_string();
        Ok(Call {
            id,
            frame,
            signature,
        })
    }
}
