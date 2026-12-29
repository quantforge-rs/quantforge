//! One WebSocket connection to Binance, as its market streams ([`super::ws`])
//! and its WebSocket API ([`super::user_data`]) keep one: opened within
//! [`OPEN_TIMEOUT`], read a text frame at a time, closed before the end
//! Binance gives every connection, and given up for lost where nothing
//! comes on it.
//!
//! Binance ends a connection at the 24-hour mark, so one that has been open
//! for [`LIFETIME`] is closed first. It pings every 20 seconds and drops a
//! connection whose pong takes a minute; tungstenite answers each ping as
//! the next frame is read, and a connection on which nothing has come for
//! [`SILENCE`] fails.
//!
//! tungstenite logs each frame it sends and reads, whole, at trace level,
//! and a signed request of the WebSocket API carries the API key: the
//! binary never lets those records through (`init_tracing`), and a program
//! built on the library that lets them through prints the key.

use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use reqwest::StatusCode;
use reqwest::header::HeaderMap;
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout};
use tokio_tungstenite::tungstenite::{self, Message, Utf8Bytes};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use tracing::debug;
use url::Url;

use super::errors;
use super::types::BinanceApiError;
use crate::ExchangeError;

/// How long a connection is kept: half an hour short of the 24 hours after
/// which Binance ends one, so that it is opened again when its reader asks
/// for the next frame rather than wherever Binance cuts it.
pub(super) const LIFETIME: Duration = Duration::from_secs(23 * 3_600 + 30 * 60);

/// How long a connection may bring nothing before it is given up for lost:
/// three of Binance's pings.
pub(super) const SILENCE: Duration = Duration::from_secs(60);

/// How long opening a connection may take: TCP, TLS and the upgrade.
pub(super) const OPEN_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a frame, a close among them, is given to go out.
const SEND_TIMEOUT: Duration = Duration::from_secs(2);

/// How much of an unreadable frame, or of a refusal's body, an error shows.
pub(super) const SHOWN: usize = 200;

/// How long a connection lasts, and how long it may stay quiet: Binance's
/// [`Limits::BINANCE`], or a test's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Limits {
    pub(super) lifetime: Duration,
    pub(super) silence: Duration,
}

impl Limits {
    pub(super) const BINANCE: Self = Self {
        lifetime: LIFETIME,
        silence: SILENCE,
    };
}

/// Where Binance serves `what` for the REST endpoint at `base_url`: the URL
/// `hosts` names beside its host, or, for a host none of them names, such
/// as a stand-in on this machine, the same host, port and path, `ws` where
/// the endpoint is `http` and `wss` where it is `https`. A user name and a
/// password stay behind. A host is named by itself, or by its domain,
/// written with a leading dot, which also stands for every host under it.
pub(super) fn served_from(
    base_url: &Url,
    hosts: &[(&str, &str)],
    what: &str,
) -> Result<Url, ExchangeError> {
    let host = base_url
        .host_str()
        .unwrap_or_default()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if let Some((_, served)) = hosts.iter().find(|(rest, _)| is_rest_host(rest, &host)) {
        return Url::parse(served).map_err(|err| ExchangeError::InvalidRequest {
            message: format!("binance's stream host {served} is no URL: {err}"),
        });
    }
    let scheme = match base_url.scheme() {
        "http" => "ws",
        "https" => "wss",
        other => {
            return Err(ExchangeError::InvalidRequest {
                message: format!("a {other} base URL serves no {what}: give an http or https one"),
            });
        }
    };
    let mut served = base_url.clone();
    // Both schemes are special, so this cannot fail; nor can taking out the
    // user and password of a URL with a host.
    let _ = served.set_scheme(scheme);
    let _ = served.set_username("");
    let _ = served.set_password(None);
    served.set_query(None);
    served.set_fragment(None);
    Ok(served)
}

/// Whether `host` is the REST host a table names as `rest`.
fn is_rest_host(rest: &str, host: &str) -> bool {
    match rest.strip_prefix('.') {
        Some(domain) => host == domain || host.ends_with(rest),
        None => host == rest,
    }
}

/// What reading a connection came to.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Read {
    /// A text frame.
    Text(Utf8Bytes),
    /// It has been open its lifetime, and was closed.
    Lifetime,
    /// Binance closed it.
    Closed,
}

/// Why a connection was not opened.
#[derive(Debug)]
pub(super) enum Unopened {
    /// Binance answered the upgrade with something other than its
    /// acceptance.
    Refused {
        status: StatusCode,
        headers: HeaderMap,
        body: String,
    },
    /// No connection was made: why, in an error's words.
    Lost(String),
}

impl Unopened {
    /// The error a connection for `what` that was not opened fails with:
    /// Binance's refusal, classified as a refused REST request is, or a
    /// connection that was never made.
    pub(super) fn into_error(self, what: &str) -> ExchangeError {
        let (status, body) = match self {
            Self::Lost(why) => return lost(why),
            Self::Refused { status, body, .. } => (status, body),
        };
        let (kind, code, said) = match serde_json::from_str::<BinanceApiError>(&body) {
            Ok(api_error) => (
                errors::classify(status, Some(api_error.code), &api_error.msg),
                Some(api_error.code),
                api_error.msg,
            ),
            Err(_) => (
                errors::classify(status, None, &body),
                Some(i64::from(status.as_u16())),
                shown(&body),
            ),
        };
        let said = if said.is_empty() {
            String::new()
        } else {
            format!(": {said}")
        };
        ExchangeError::api(
            kind,
            code,
            format!("binance refused to open its {what} with http {status}{said}"),
        )
    }
}

/// An open connection.
pub(super) struct Socket {
    inner: WebSocketStream<MaybeTlsStream<TcpStream>>,
    /// What the connection carries, as its errors name it, such as `kline
    /// stream btcusdt@kline_1m`.
    what: String,
    opened: Instant,
    /// When something last came on it, a ping as much as a frame, or a
    /// request last went out on it: what its silence is counted from.
    heard_at: Instant,
    limits: Limits,
    /// Frames read while an answer was awaited, which the next reads
    /// return first.
    kept: VecDeque<Utf8Bytes>,
    /// Told of everything that comes on the connection, Binance's pings
    /// among it, where its reader asked to be.
    heard: Option<Box<dyn Fn() + Send + Sync>>,
}

impl fmt::Debug for Socket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Socket")
            .field("what", &self.what)
            .field("opened", &self.opened)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl Socket {
    /// Opens a connection to `url` for `what`, which ends and fails within
    /// `limits`.
    pub(super) async fn open(url: &Url, what: String, limits: Limits) -> Result<Self, Unopened> {
        let opening = tokio_tungstenite::connect_async(url.as_str());
        let inner = match timeout(OPEN_TIMEOUT, opening).await {
            Ok(Ok((inner, _))) => inner,
            Ok(Err(tungstenite::Error::Http(response))) => {
                let body = response
                    .body()
                    .as_deref()
                    .map(String::from_utf8_lossy)
                    .unwrap_or_default()
                    .into_owned();
                return Err(Unopened::Refused {
                    status: response.status(),
                    headers: response.headers().clone(),
                    body,
                });
            }
            Ok(Err(err)) => {
                return Err(Unopened::Lost(format!(
                    "binance's {what} could not be opened: {err}"
                )));
            }
            Err(_) => {
                return Err(Unopened::Lost(format!(
                    "binance's {what} did not open within {OPEN_TIMEOUT:?}"
                )));
            }
        };
        Ok(Self {
            inner,
            what,
            opened: Instant::now(),
            heard_at: Instant::now(),
            limits,
            kept: VecDeque::new(),
            heard: None,
        })
    }

    /// Has `heard` told of whatever comes on the connection from now on, a
    /// ping as much as a frame: what says that the connection lives where
    /// its account does nothing.
    pub(super) fn on_heard(&mut self, heard: impl Fn() + Send + Sync + 'static) {
        self.heard = Some(Box::new(heard));
    }

    /// What the connection carries, as its errors name it.
    pub(super) fn what(&self) -> &str {
        &self.what
    }

    /// Keeps `text`, a frame read while another was awaited, for the next
    /// read, after the ones kept before it.
    pub(super) fn keep(&mut self, text: Utf8Bytes) {
        self.kept.push_back(text);
    }

    /// The next text frame, one kept first; the end of the connection; or
    /// the error it failed with. Dropped before it answers, it loses no
    /// frame.
    pub(super) async fn next(&mut self) -> Result<Read, ExchangeError> {
        if let Some(text) = self.kept.pop_front() {
            return Ok(Read::Text(text));
        }
        self.fresh().await
    }

    /// The next text frame to arrive, past the ones kept.
    pub(super) async fn fresh(&mut self) -> Result<Read, ExchangeError> {
        loop {
            let left = self.limits.lifetime.saturating_sub(self.opened.elapsed());
            if left.is_zero() {
                debug!(
                    stream = %self.what,
                    "a connection to binance has been open its lifetime: closing it"
                );
                self.close().await;
                return Ok(Read::Lifetime);
            }
            // Silence is counted from when something last came, whichever
            // call was waiting then: a read given up and begun again does
            // not start it anew. Where it is already over, what has come
            // meanwhile is still taken, since the connection is asked once
            // before the time is.
            let unheard = self.limits.silence.saturating_sub(self.heard_at.elapsed());
            let quiet = left.min(unheard);
            let message = match timeout(quiet, self.inner.next()).await {
                // Where the lifetime ends first, the next turn closes it.
                Err(_) if quiet == left => continue,
                Err(_) => {
                    return Err(lost(format!(
                        "nothing came on binance's {} for {:?}",
                        self.what, self.limits.silence
                    )));
                }
                Ok(None) => {
                    debug!(stream = %self.what, "a connection to binance ended");
                    return Ok(Read::Closed);
                }
                Ok(Some(Err(err))) => {
                    return Err(lost(format!("binance's {} broke off: {err}", self.what)));
                }
                Ok(Some(Ok(message))) => message,
            };
            self.heard_at = Instant::now();
            if let Some(heard) = &self.heard {
                heard();
            }
            match message {
                Message::Text(text) => return Ok(Read::Text(text)),
                Message::Close(frame) => {
                    debug!(stream = %self.what, ?frame, "binance closed a connection");
                    self.close().await;
                    return Ok(Read::Closed);
                }
                // A ping is answered as the next frame is read.
                Message::Ping(_) | Message::Pong(_) | Message::Binary(_) | Message::Frame(_) => {}
            }
        }
    }

    /// Sends `text` as one frame, within [`SEND_TIMEOUT`]. What it asks
    /// for is given the connection's whole silence to come: a request may
    /// go out long after the connection was opened, or last heard, where
    /// its caller waited for its turn under a limit first.
    pub(super) async fn send(&mut self, text: String) -> Result<(), ExchangeError> {
        match timeout(SEND_TIMEOUT, self.inner.send(Message::text(text))).await {
            Ok(Ok(())) => {
                self.heard_at = Instant::now();
                Ok(())
            }
            Ok(Err(err)) => Err(lost(format!("binance's {} broke off: {err}", self.what))),
            Err(_) => Err(lost(format!(
                "binance's {} took no request within {SEND_TIMEOUT:?}",
                self.what
            ))),
        }
    }

    /// Sends a close frame, or the reply to Binance's, if it can go within
    /// [`SEND_TIMEOUT`]: the connection ends either way.
    pub(super) async fn close(&mut self) {
        if let Ok(Err(err)) = timeout(SEND_TIMEOUT, SinkExt::close(&mut self.inner)).await {
            debug!(stream = %self.what, %err, "a connection to binance did not take its close");
        }
    }
}

/// The start of `text`, as an error shows it.
pub(super) fn shown(text: &str) -> String {
    let mut shown: String = text.chars().take(SHOWN).collect();
    if shown.len() < text.len() {
        shown.push('…');
    }
    shown
}

/// Why a connection failed, as its error's source says.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct Lost(String);

/// A connection that failed, or was never made, because of `why`.
pub(super) fn lost(why: String) -> ExchangeError {
    ExchangeError::transport(Lost(why))
}
