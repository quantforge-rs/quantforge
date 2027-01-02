//! Every failed answer, as the protocol's error envelope: what a request
//! got wrong, what the server does not answer, which of its limits a
//! request ran into, and what a storage failure may tell a client. A client
//! learns whether to retry, never the store's own words, which can name its
//! host and database; the operator reads those in the log.

use std::error::Error;

use axum::Json;
use axum::http::header::{CACHE_CONTROL, RETRY_AFTER, WWW_AUTHENTICATE};
use axum::http::{HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use tracing::{error, warn};

use crate::ports::{StorageError, StorageErrorKind};
use crate::protocol::{ErrorBody, ErrorCode, ErrorEnvelope, Limit, ProtoVersion, VersionRange};

/// How many seconds a client waits before it asks a store again that could
/// not answer in time.
const RETRY_AFTER_SECONDS: u64 = 1;

/// A failed answer: a code to branch on and a message for people.
#[derive(Debug)]
pub(super) struct Refusal {
    pub(super) code: ErrorCode,
    pub(super) message: String,
    supported: Option<VersionRange>,
    /// The server's limit the request ran into, where one was the problem.
    limit: Option<Limit>,
    /// How many seconds to wait before the same request can pass, where a
    /// clock says: sent as `Retry-After`.
    retry_after_secs: Option<u64>,
    /// Whether a write's outcome is unknown: it may have landed.
    outcome_unknown: bool,
}

impl Refusal {
    fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            supported: None,
            limit: None,
            retry_after_secs: None,
            outcome_unknown: false,
        }
    }

    /// The same refusal, naming the limit `name` that the server holds to
    /// `value`: a program reads the number there, and not in the message.
    pub(super) fn naming(self, name: &str, value: u64) -> Self {
        Self {
            limit: Some(Limit::new(name, value)),
            ..self
        }
    }

    /// The refusal as an `error` frame's body, or a job's failure.
    pub(super) fn into_body(self) -> ErrorBody {
        ErrorBody {
            code: self.code,
            message: self.message,
            supported: self.supported,
            limit: self.limit,
        }
    }

    /// Whether the same call made again can answer otherwise: the store
    /// could not answer in time and changed nothing, or a write's outcome
    /// is unknown, which asking again finds out wherever the write lands
    /// once however often it is made.
    pub(super) fn worth_asking_again(&self) -> bool {
        self.code == ErrorCode::Unavailable || self.outcome_unknown
    }

    /// The request is malformed or names something invalid.
    pub(super) fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidRequest, message)
    }

    /// The server takes a token, and the caller sent none it knows.
    pub(super) fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Unauthorized, message)
    }

    /// The caller's token may not do what was asked.
    pub(super) fn forbidden(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Forbidden, message)
    }

    /// What the request names does not exist.
    pub(super) fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::NotFound, message)
    }

    /// The request contradicts the state of what it names.
    pub(super) fn conflict(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Conflict, message)
    }

    /// The request would take the server or a session past the limit
    /// `name` on what it holds at once, which is `value`. No clock says
    /// when there is room again.
    pub(super) fn limit_exceeded(message: impl Into<String>, name: &str, value: u64) -> Self {
        Self::new(ErrorCode::LimitExceeded, message).naming(name, value)
    }

    /// One request more than the rate `name` lets through, which is `value`
    /// a minute: the same request can pass in `retry_after_secs`.
    pub(super) fn rate_limited(
        message: impl Into<String>,
        name: &str,
        value: u64,
        retry_after_secs: u64,
    ) -> Self {
        Self {
            retry_after_secs: Some(retry_after_secs),
            ..Self::new(ErrorCode::RateLimited, message).naming(name, value)
        }
    }

    /// The server cannot answer now, and a retry can succeed.
    pub(super) fn unavailable(message: impl Into<String>) -> Self {
        Self {
            retry_after_secs: Some(RETRY_AFTER_SECONDS),
            ..Self::new(ErrorCode::Unavailable, message)
        }
    }

    /// The path does not take the request's method.
    pub(super) fn method_not_allowed(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::MethodNotAllowed, message)
    }

    /// The server failed.
    pub(super) fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }

    /// What a storage failure while `doing` something tells a client: to
    /// retry when nothing was changed and time ran out, and otherwise that
    /// the server failed.
    pub(super) fn storage(doing: &str, failure: StorageError) -> Self {
        let kind = failure.kind();
        let causes = causes(&failure);
        match kind {
            StorageErrorKind::Unavailable
            | StorageErrorKind::Contention
            | StorageErrorKind::Conflict => {
                warn!(%kind, error = %causes, "the store could not answer in time while {doing}");
                Self::unavailable("the server's store could not answer in time; retry later")
            }
            _ => {
                error!(%kind, error = %causes, "the store failed while {doing}");
                Self {
                    outcome_unknown: kind == StorageErrorKind::OutcomeUnknown,
                    ..Self::internal("the server's store failed to answer")
                }
            }
        }
    }
}

/// An error and every cause under it, as one line.
fn causes(failure: &dyn Error) -> String {
    let mut line = failure.to_string();
    let mut cause = failure.source();
    while let Some(next) = cause {
        line.push_str(": ");
        line.push_str(&next.to_string());
        cause = next.source();
    }
    line
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let status = self
            .code
            .http_status()
            .and_then(|status| StatusCode::from_u16(status).ok())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let retry_after_secs = self.retry_after_secs;
        let challenge = self.code == ErrorCode::Unauthorized;
        let envelope = ErrorEnvelope {
            error: self.into_body(),
        };
        // A refusal says how things stood at the time: no cache keeps it.
        let mut response = (
            status,
            [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
            Json(envelope),
        )
            .into_response();
        if let Some(seconds) = retry_after_secs {
            response
                .headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from(seconds));
        }
        if challenge {
            // How a caller is to say who it is, which a 401 always states.
            response
                .headers_mut()
                .insert(WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        response
    }
}

/// A path no route answers: under a version the server does not speak,
/// the versions it does; otherwise not found.
pub(super) async fn no_route(method: Method, uri: Uri) -> Refusal {
    let first = uri.path().trim_start_matches('/').split('/').next();
    if let Some(Ok(version)) = first.map(ProtoVersion::from_path_segment) {
        let supported = VersionRange::SUPPORTED;
        if !supported.supports(version) {
            return Refusal {
                supported: Some(supported),
                ..Refusal::new(
                    ErrorCode::UnsupportedVersion,
                    format!(
                        "this server speaks protocol versions {} to {}, not {}",
                        supported.min_supported.0, supported.proto_version.0, version.0
                    ),
                )
            };
        }
    }
    Refusal::not_found(format!("this server answers no {method} {}", uri.path()))
}

/// A known path asked with a method it does not take. The router adds the
/// `Allow` header that lists the ones it does.
pub(super) async fn wrong_method(method: Method, uri: Uri) -> Refusal {
    Refusal::method_not_allowed(format!(
        "{} does not take {method}; the Allow header lists what it takes",
        uri.path()
    ))
}
