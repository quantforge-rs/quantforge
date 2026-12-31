//! The client of a QuantForge server's routes: what `backtest --remote`
//! speaks, and what a server's bars are read through. It agrees on a
//! protocol version first, through `GET /version`, and then asks under that
//! version's paths, as [`protocol`](crate::protocol) specifies them: the
//! runtime the server's workers run bundles on, the markets it stores, a
//! bundle uploaded under its code hash, a job submitted, where it stands,
//! its log followed to its end, and its result, every downloaded file
//! checked against the size and hash the server listed before it is
//! decoded.
//!
//! A market's stored bars are asked for as a range ([`RemoteClient::candles`])
//! and the segments it lists downloaded, each held to the size listed
//! ([`RemoteClient::segment`]); the bars that close are followed over a
//! session of `/stream` ([`RemoteClient::bars`], a [`BarSession`]), whose
//! hello states the versions this build speaks.
//!
//! A refusal is the server's [`ErrorBody`](crate::protocol::ErrorBody), its
//! message word for word. A request that changes nothing is sent again
//! while the server answers `503` or `429` with `Retry-After`, a few times,
//! as a rate asks of it; a submission never is, since one the server took
//! but could not answer for would run twice.
//!
//! A token is sent with every request, as `Authorization: Bearer`, and in a
//! session's hello, and never shown: a server started with one answers no
//! one else. It goes only over `https`, or over `http` to this machine, and
//! the client refuses to start otherwise.

mod address;
mod bars;
mod error;
mod history;
mod logs;
mod result;
#[cfg(test)]
pub(crate) mod tests;

use std::fmt;
use std::time::Duration;

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue, RETRY_AFTER};
use reqwest::{RequestBuilder, Response, StatusCode};
use serde::de::DeserializeOwned;
use url::Url;

use crate::protocol::bundle::{BUNDLE_MEDIA_TYPE, Bundle, Runtime};
use crate::protocol::jobs::{BundleReceipt, JobId, JobRuntime, JobStatus, JobSubmission, LogPage};
use crate::protocol::segments::MarketIndex;
use crate::protocol::stream::AuthToken;
use crate::protocol::{ErrorCode, ErrorEnvelope, ProtoVersion, ServerVersion, VersionRange};

use address::{credentialed, shown};
pub use address::{credentials_in_clear, server_url, token_goes};
pub use bars::{BarEvent, BarSession};
pub use error::ClientError;
pub use logs::LogEvent;
pub use result::RemoteResult;

/// How long opening a connection to the server may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the server may stay silent while it answers.
const READ_TIMEOUT: Duration = Duration::from_secs(60);

/// How many times a request that changes nothing is sent while the server
/// answers `503` or `429` with the seconds to wait.
const ATTEMPTS: u32 = 5;

/// The longest a `Retry-After` is waited for.
const MOST_RETRY_WAIT: Duration = Duration::from_secs(5);

/// A connection to one QuantForge server, at the newest protocol version
/// both sides speak.
pub struct RemoteClient {
    http: reqwest::Client,
    base: Url,
    shown: String,
    release: String,
    version: ProtoVersion,
    bearer: Option<HeaderValue>,
    /// The token as a session's hello states it.
    token: Option<AuthToken>,
}

impl fmt::Debug for RemoteClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteClient")
            .field("url", &self.shown)
            .field("release", &self.release)
            .field("version", &self.version)
            .field("token", &self.bearer.as_ref().map(|_| "<redacted>"))
            .finish_non_exhaustive()
    }
}

/// What an upload came to: the server's receipt, and whether it stored the
/// bundle now or held it already.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Uploaded {
    /// The bundle the server holds, under the client's code hash.
    pub receipt: BundleReceipt,
    /// `true` when the server stored it now, `false` when it held it.
    pub stored: bool,
}

impl RemoteClient {
    /// Connects to the server at `url` (see [`server_url`]): asks it which
    /// protocol versions it speaks, and agrees on the newest both sides do.
    /// `token`, when given, goes with every request.
    /// A token goes only where no one between can read it: over `https`,
    /// or over `http` to this machine, never through a proxy then; anywhere
    /// else it is refused before any request is sent. With a token, a
    /// redirect is never followed.
    ///
    /// A user name and a password in `url` go with every request too, as
    /// HTTP Basic authentication, and are kept on their way as a token is:
    /// with either, no redirect is followed, and over `http` no proxy is
    /// used. Whether a URL that would send them in clear text is taken at
    /// all is its caller's to say ([`credentials_in_clear`]): this refuses
    /// none.
    pub async fn connect(url: Url, token: Option<AuthToken>) -> Result<Self, ClientError> {
        let bearer = match &token {
            Some(token) => Some(token_goes(&url, token).and_then(|()| bearer(token))?),
            None => None,
        };
        let mut builder = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .user_agent(concat!("quantforge/", env!("CARGO_PKG_VERSION")));
        if bearer.is_some() || credentialed(&url) {
            // A QuantForge server never redirects, and a redirect that only
            // drops `https` keeps the header, as a proxy over `http` would
            // see it: a token goes to the URL given, directly, or nowhere,
            // and so do the user and the password a URL carries.
            builder = builder.redirect(reqwest::redirect::Policy::none());
            if url.scheme() != "https" {
                builder = builder.no_proxy();
            }
        }
        let http = builder.build().map_err(|error| ClientError::Unreachable {
            url: shown(&url),
            cause: causes(&error.without_url()),
        })?;
        let mut client = Self {
            http,
            shown: shown(&url),
            base: url,
            release: String::new(),
            version: ProtoVersion(0),
            bearer,
            token,
        };
        let address = client.at("version");
        let server: ServerVersion = client
            .patiently(|| client.http.get(address.clone()))
            .await
            .map_err(|error| match error {
                // A server that does not let the client in says so itself.
                ClientError::Refused { ref body, .. }
                    if matches!(body.code, ErrorCode::Unauthorized | ErrorCode::Forbidden) =>
                {
                    error
                }
                ClientError::Refused { status, .. } => ClientError::NotQuantForge {
                    url: client.shown.clone(),
                    what: format!("answered GET /version with {status}"),
                },
                other => other,
            })?;
        client.version = VersionRange::SUPPORTED
            .negotiate(server.versions())
            .map_err(|_| ClientError::Incompatible {
                url: client.shown.clone(),
                release: server.version.clone(),
                server: server.versions(),
                ours: VersionRange::SUPPORTED,
            })?;
        client.release = server.version;
        Ok(client)
    }

    /// The server's URL, without credentials.
    pub fn url(&self) -> &str {
        &self.shown
    }

    /// The server's release, as it names it.
    pub fn release(&self) -> &str {
        &self.release
    }

    /// The protocol version the client speaks to it.
    pub fn version(&self) -> ProtoVersion {
        self.version
    }

    /// What the server's workers run bundles on, or `None` when they run
    /// none.
    pub async fn runtime(&self) -> Result<Option<Runtime>, ClientError> {
        let address = self.route("runtime");
        let answer: JobRuntime = self.patiently(|| self.http.get(address.clone())).await?;
        Ok(answer.runtime)
    }

    /// The markets the server stores bars of, and the open times each
    /// spans.
    pub async fn markets(&self) -> Result<MarketIndex, ClientError> {
        let address = self.route("markets");
        self.patiently(|| self.http.get(address.clone())).await
    }

    /// Uploads `bundle`'s canonical tar under its code hash, which the
    /// server takes the SHA-256 of the bytes to check before it reads them.
    pub async fn upload(&self, bundle: &Bundle) -> Result<Uploaded, ClientError> {
        let hash = bundle.code_hash();
        let address = self.route(&format!("bundles/{hash}"));
        let tar = bundle.canonical_tar();
        let response = self
            .send_patiently(|| {
                self.http
                    .put(address.clone())
                    .header(CONTENT_TYPE, BUNDLE_MEDIA_TYPE)
                    .body(tar.clone())
            })
            .await?;
        let stored = response.status() == StatusCode::CREATED;
        let receipt: BundleReceipt = self.read(response).await?;
        if receipt.code_hash != hash {
            return Err(ClientError::NotQuantForge {
                url: self.shown.clone(),
                what: format!(
                    "answered the upload of {hash} with a receipt for {}",
                    receipt.code_hash
                ),
            });
        }
        Ok(Uploaded { receipt, stored })
    }

    /// Submits a job, once: a submission is never sent again, since one the
    /// server took but could not answer for would run twice.
    pub async fn submit(&self, submission: &JobSubmission) -> Result<JobStatus, ClientError> {
        let address = self.route("backtests");
        let response = self.send(self.http.post(address).json(submission)).await?;
        self.read(response).await
    }

    /// Where `job` stands.
    pub async fn status(&self, job: &JobId) -> Result<JobStatus, ClientError> {
        let address = self.route(&format!("backtests/{job}"));
        self.patiently(|| self.http.get(address.clone())).await
    }

    /// The lines of `job`'s log after line `after`, and its progress.
    pub async fn log_page(&self, job: &JobId, after: u64) -> Result<LogPage, ClientError> {
        let address = self.route(&format!("backtests/{job}/logs?after={after}"));
        self.patiently(|| self.http.get(address.clone())).await
    }

    /// `path` below the server's URL.
    fn at(&self, path: &str) -> Url {
        // Every path here is relative and well formed.
        self.base.join(path).unwrap_or_else(|_| self.base.clone())
    }

    /// The route `rest` under the agreed version.
    fn route(&self, rest: &str) -> Url {
        self.at(&format!("{}/{rest}", self.version.path_segment()))
    }

    fn damaged(&self, what: String) -> ClientError {
        ClientError::Damaged {
            url: self.shown.clone(),
            what,
        }
    }

    /// Sends a request once, with the token.
    async fn send(&self, request: RequestBuilder) -> Result<Response, ClientError> {
        let request = match &self.bearer {
            Some(bearer) => request.header(AUTHORIZATION, bearer.clone()),
            None => request,
        };
        request
            .send()
            .await
            .map_err(|error| self.unreachable(error))
    }

    /// Sends the request `build` makes, again while the server answers
    /// `503` or `429` with `Retry-After`, a few times: only for a request
    /// that changes nothing, or nothing more the second time.
    async fn send_patiently(
        &self,
        build: impl Fn() -> RequestBuilder,
    ) -> Result<Response, ClientError> {
        let mut attempt = 1;
        loop {
            let response = self.send(build()).await?;
            let asked_to_wait = matches!(response.status().as_u16(), 429 | 503);
            if !asked_to_wait || attempt >= ATTEMPTS {
                return Ok(response);
            }
            let Some(wait) = retry_after(&response) else {
                return Ok(response);
            };
            tokio::time::sleep(wait).await;
            attempt += 1;
        }
    }

    /// [`Self::send_patiently`], then the answer read as `T`.
    async fn patiently<T: DeserializeOwned>(
        &self,
        build: impl Fn() -> RequestBuilder,
    ) -> Result<T, ClientError> {
        let response = self.send_patiently(build).await?;
        self.read(response).await
    }

    /// A successful answer's body, or the refusal it is.
    async fn bytes(&self, response: Response) -> Result<Vec<u8>, ClientError> {
        let status = response.status();
        let body = response
            .bytes()
            .await
            .map_err(|error| self.unreachable(error))?;
        if status.is_success() {
            return Ok(body.to_vec());
        }
        match serde_json::from_slice::<ErrorEnvelope>(&body) {
            Ok(envelope) => Err(ClientError::Refused {
                status: status.as_u16(),
                body: envelope.error,
            }),
            Err(_) => Err(ClientError::NotQuantForge {
                url: self.shown.clone(),
                what: format!("answered {status} without QuantForge's error envelope"),
            }),
        }
    }

    /// A successful answer read as `T`, or the refusal it is.
    async fn read<T: DeserializeOwned>(&self, response: Response) -> Result<T, ClientError> {
        let path = response.url().path().to_string();
        let body = self.bytes(response).await?;
        serde_json::from_slice(&body).map_err(|error| ClientError::NotQuantForge {
            url: self.shown.clone(),
            what: format!("answered {path} with a body the protocol does not read: {error}"),
        })
    }

    /// A transport's failure, without the URL it names, which can carry
    /// credentials.
    fn unreachable(&self, error: reqwest::Error) -> ClientError {
        ClientError::Unreachable {
            url: self.shown.clone(),
            cause: causes(&error.without_url()),
        }
    }
}

/// The header a token is sent in. A token that cannot be a header's value
/// is refused, without being shown.
fn bearer(token: &AuthToken) -> Result<HeaderValue, ClientError> {
    let mut value = HeaderValue::from_str(&format!("Bearer {}", token.expose()))
        .map_err(|_| ClientError::InvalidToken)?;
    value.set_sensitive(true);
    Ok(value)
}

/// How long an answer's `Retry-After` asks to wait, at most
/// [`MOST_RETRY_WAIT`]; `None` without one, which says not to ask again.
fn retry_after(response: &Response) -> Option<Duration> {
    let seconds: u64 = response
        .headers()
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(Duration::from_secs(seconds).min(MOST_RETRY_WAIT))
}

/// An error and every cause under it, as one line: a transport's own
/// message stops at "error sending request".
fn causes(error: &(dyn std::error::Error + 'static)) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let next = cause.to_string();
        if !text.contains(&next) {
            text = format!("{text}: {next}");
        }
        source = cause.source();
    }
    text
}
