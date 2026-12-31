//! The error every surface answers with.

use serde::{Deserialize, Serialize};

use super::VersionRange;

/// The body of every failed HTTP response: an [`ErrorBody`] under `error`.
///
/// ```
/// use quantforge::protocol::{ErrorCode, ErrorEnvelope};
///
/// let json = r#"{"error":{"code":"not_found","message":"no job j-1"}}"#;
/// let envelope: ErrorEnvelope = serde_json::from_str(json)?;
/// assert_eq!(envelope.error.code, ErrorCode::NotFound);
/// assert_eq!(envelope.error.code.http_status(), Some(404));
/// assert_eq!(serde_json::to_string(&envelope)?, json);
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorEnvelope {
    /// What went wrong.
    pub error: ErrorBody,
}

/// What went wrong: a code to branch on, a message for people, the versions
/// the server speaks when the version was the problem, and the limit the
/// request ran into when one was. The stream sends the same fields as its
/// `error` frame, and a job that failed holds them as its failure. Its shape
/// is the same in every version.
///
/// ```
/// use quantforge::protocol::{ErrorBody, ErrorCode, ProtoVersion, VersionRange};
///
/// let json = r#"{"code":"unsupported_version","message":"this server speaks protocol versions 1 to 1","supported":{"min_supported":1,"proto_version":1}}"#;
/// let body: ErrorBody = serde_json::from_str(json)?;
/// assert_eq!(body.code, ErrorCode::UnsupportedVersion);
/// assert_eq!(
///     body.supported,
///     Some(VersionRange { min_supported: ProtoVersion(1), proto_version: ProtoVersion(1) })
/// );
/// assert_eq!(serde_json::to_string(&body)?, json);
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    /// What went wrong, for a program to branch on.
    pub code: ErrorCode,
    /// What went wrong, for a person to read. The wording may change at any
    /// time, so a program matches on `code` instead.
    pub message: String,
    /// With [`ErrorCode::UnsupportedVersion`], the versions the server speaks,
    /// so that the client can try one of them. Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supported: Option<VersionRange>,
    /// The limit of the server that the request ran into, where one was the
    /// problem: with [`ErrorCode::LimitExceeded`] and
    /// [`ErrorCode::RateLimited`] always, and with any other code whose
    /// refusal is a limit's, such as the [`ErrorCode::InvalidRequest`] of a
    /// range longer than the server serves. Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<Limit>,
}

/// A limit of the server that a request ran into: which one, and the value
/// the server holds it to, so that a program reads the number and never the
/// message. Each server states its own values, and a client assumes none.
///
/// | Name | What its value is | Refused as |
/// | --- | --- | --- |
/// | `max_span_bars` | The most bars one `/v1/candles` range, or one job's range, may span | `invalid_request`; a rerun's, `conflict` |
/// | `max_queued_jobs` | The most jobs that wait to run at once | `limit_exceeded` |
/// | `max_submissions_per_min` | The most jobs asked for in a minute, by a submission or a rerun | `rate_limited` |
/// | `max_history_requests_per_min` | The most requests for markets, candles and segments in a minute | `rate_limited` |
/// | `max_subscriptions` | The most markets one session of the stream follows at once | `limit_exceeded`, in an `error` frame |
/// | `job_cpu_secs` | The seconds of CPU time one job may use | A job's failure, `invalid_request` |
/// | `job_memory_mib` | The MiB of memory one job may use | A job's failure, `invalid_request` |
/// | `job_wall_secs` | The seconds one job may run | A job's failure, `invalid_request` |
///
/// A name this table does not hold is one a later revision adds, or a
/// server's own: a client shows it, and branches on the code.
///
/// ```
/// use quantforge::protocol::{ErrorCode, ErrorEnvelope, Limit};
///
/// let json = r#"{"error":{"code":"limit_exceeded","message":"1000 jobs wait to run, as many as this server queues","limit":{"name":"max_queued_jobs","value":1000}}}"#;
/// let envelope: ErrorEnvelope = serde_json::from_str(json)?;
/// assert_eq!(envelope.error.code, ErrorCode::LimitExceeded);
/// assert_eq!(envelope.error.limit, Some(Limit::new(Limit::MAX_QUEUED_JOBS, 1000)));
/// assert_eq!(serde_json::to_string(&envelope)?, json);
/// # Ok::<(), serde_json::Error>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limit {
    /// Which limit, in `snake_case`.
    pub name: String,
    /// What the server holds the limit to, in the unit its name states:
    /// below 2^53, like every integer.
    pub value: u64,
}

impl Limit {
    /// The most bars one `/v1/candles` range, or one job's range, may span.
    pub const MAX_SPAN_BARS: &'static str = "max_span_bars";
    /// The most jobs that wait to run at once.
    pub const MAX_QUEUED_JOBS: &'static str = "max_queued_jobs";
    /// The most jobs asked for in a minute, by a submission or a rerun.
    pub const MAX_SUBMISSIONS_PER_MIN: &'static str = "max_submissions_per_min";
    /// The most requests for markets, candles and segments in a minute.
    pub const MAX_HISTORY_REQUESTS_PER_MIN: &'static str = "max_history_requests_per_min";
    /// The most markets one session of the stream follows at once.
    pub const MAX_SUBSCRIPTIONS: &'static str = "max_subscriptions";
    /// The seconds of CPU time one job may use.
    pub const JOB_CPU_SECS: &'static str = "job_cpu_secs";
    /// The MiB of memory one job may use.
    pub const JOB_MEMORY_MIB: &'static str = "job_memory_mib";
    /// The seconds one job may run.
    pub const JOB_WALL_SECS: &'static str = "job_wall_secs";

    /// Every limit the protocol names, in the order of its table.
    pub const NAMES: [&'static str; 8] = [
        Self::MAX_SPAN_BARS,
        Self::MAX_QUEUED_JOBS,
        Self::MAX_SUBMISSIONS_PER_MIN,
        Self::MAX_HISTORY_REQUESTS_PER_MIN,
        Self::MAX_SUBSCRIPTIONS,
        Self::JOB_CPU_SECS,
        Self::JOB_MEMORY_MIB,
        Self::JOB_WALL_SECS,
    ];

    /// The most a value is written as: the protocol carries no integer of
    /// 2^53 or more.
    const MOST: u64 = (1 << 53) - 1;

    /// The limit `name`, held to `value`. A value the protocol cannot carry
    /// is written as the most it can, which no request reaches either.
    pub fn new(name: impl Into<String>, value: u64) -> Self {
        Self {
            name: name.into(),
            value: value.min(Self::MOST),
        }
    }
}

/// What went wrong, as a program branches on it.
///
/// The codes describe requests to a QuantForge server. They are not an
/// exchange's error kinds, even where the names match: a failure the
/// exchange reported to the server is described in the message, under the
/// code that fits the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ErrorCode {
    /// The request is malformed or names something invalid, such as a market
    /// not in its canonical form, or a bundle that cannot run. Sending it
    /// again unchanged fails again. HTTP 400.
    InvalidRequest,
    /// The server takes a token, and the request carries none, or one the
    /// server does not know: mistyped, expired, or revoked. Another token
    /// may pass. HTTP 401.
    Unauthorized,
    /// The server knows the token, and the token may not do what the request
    /// asks, such as read that market or run that job. The same token fails
    /// again; asking for something else may pass. HTTP 403.
    Forbidden,
    /// The job, segment, bundle, or market the request names does not exist,
    /// or the server answers no such path. HTTP 404.
    NotFound,
    /// The path exists, but not for the request's method; the `Allow` header
    /// lists the methods it takes. HTTP 405.
    MethodNotAllowed,
    /// The request conflicts with the current state, such as cancelling a job
    /// that has finished. HTTP 409.
    Conflict,
    /// The server speaks none of the versions the request offers;
    /// [`ErrorBody::supported`] lists the ones it does. HTTP 400.
    UnsupportedVersion,
    /// The request would take the server or a session past a limit on what
    /// it holds at once, such as its number of queued jobs or of
    /// subscriptions; [`ErrorBody::limit`] names it. It can succeed once
    /// usage drops, which no clock says, so the answer carries no
    /// `Retry-After`. HTTP 429.
    LimitExceeded,
    /// Too many requests in a minute; [`ErrorBody::limit`] names the rate,
    /// and `Retry-After` says how many seconds to wait before the same
    /// request can pass. HTTP 429.
    RateLimited,
    /// The server cannot serve the request right now; retry later. HTTP 503.
    Unavailable,
    /// The server failed while handling the request. HTTP 500.
    Internal,
    /// A code this build does not know, from a later revision of the
    /// protocol. Never sent: serializing it fails.
    #[serde(other, skip_serializing)]
    Unrecognized,
}

impl ErrorCode {
    /// The HTTP status a server answers with alongside this code, or `None`
    /// for [`ErrorCode::Unrecognized`], which no server sends.
    pub fn http_status(self) -> Option<u16> {
        match self {
            Self::InvalidRequest | Self::UnsupportedVersion => Some(400),
            Self::Unauthorized => Some(401),
            Self::Forbidden => Some(403),
            Self::NotFound => Some(404),
            Self::MethodNotAllowed => Some(405),
            Self::Conflict => Some(409),
            Self::LimitExceeded | Self::RateLimited => Some(429),
            Self::Internal => Some(500),
            Self::Unavailable => Some(503),
            Self::Unrecognized => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// Every code a server sends, with its wire name and HTTP status.
    const CODES: [(ErrorCode, &str, u16); 11] = [
        (ErrorCode::InvalidRequest, "invalid_request", 400),
        (ErrorCode::Unauthorized, "unauthorized", 401),
        (ErrorCode::Forbidden, "forbidden", 403),
        (ErrorCode::NotFound, "not_found", 404),
        (ErrorCode::MethodNotAllowed, "method_not_allowed", 405),
        (ErrorCode::Conflict, "conflict", 409),
        (ErrorCode::UnsupportedVersion, "unsupported_version", 400),
        (ErrorCode::LimitExceeded, "limit_exceeded", 429),
        (ErrorCode::RateLimited, "rate_limited", 429),
        (ErrorCode::Unavailable, "unavailable", 503),
        (ErrorCode::Internal, "internal", 500),
    ];

    #[test]
    fn codes_cover_every_variant() {
        for (code, ..) in CODES {
            // Exhaustive on purpose: a new code stops this module from
            // compiling until it is added to CODES.
            match code {
                ErrorCode::InvalidRequest
                | ErrorCode::Unauthorized
                | ErrorCode::Forbidden
                | ErrorCode::NotFound
                | ErrorCode::MethodNotAllowed
                | ErrorCode::Conflict
                | ErrorCode::UnsupportedVersion
                | ErrorCode::LimitExceeded
                | ErrorCode::RateLimited
                | ErrorCode::Unavailable
                | ErrorCode::Internal
                | ErrorCode::Unrecognized => {}
            }
        }
        let names: HashSet<&str> = CODES.iter().map(|(_, name, _)| *name).collect();
        assert_eq!(names.len(), CODES.len());
    }

    #[test]
    fn every_code_has_one_wire_name_and_one_http_status() {
        for (code, name, status) in CODES {
            let json = format!("\"{name}\"");
            assert_eq!(serde_json::to_string(&code).expect("serialize"), json);
            assert_eq!(
                serde_json::from_str::<ErrorCode>(&json).expect("code"),
                code
            );
            assert_eq!(code.http_status(), Some(status), "{name}");
        }
        assert_eq!(ErrorCode::Unrecognized.http_status(), None);
    }

    #[test]
    fn a_code_this_build_does_not_know_is_unrecognized_and_keeps_the_message() {
        let body: ErrorBody =
            serde_json::from_str(r#"{"code":"quota_exhausted","message":"too many bundles"}"#)
                .expect("error body");
        assert_eq!(
            body,
            ErrorBody {
                code: ErrorCode::Unrecognized,
                message: "too many bundles".to_string(),
                supported: None,
                limit: None,
            }
        );
    }

    #[test]
    fn an_unrecognized_code_is_never_sent() {
        assert!(serde_json::to_string(&ErrorCode::Unrecognized).is_err());
        let body = ErrorBody {
            code: ErrorCode::Unrecognized,
            message: "m".to_string(),
            supported: None,
            limit: None,
        };
        assert!(serde_json::to_string(&ErrorEnvelope { error: body }).is_err());
    }

    #[test]
    fn a_limit_is_left_out_unless_the_request_ran_into_one() {
        let body = ErrorBody {
            code: ErrorCode::RateLimited,
            message: "too many".to_string(),
            supported: None,
            limit: Some(Limit::new(Limit::MAX_SUBMISSIONS_PER_MIN, 60)),
        };
        let json = r#"{"code":"rate_limited","message":"too many","limit":{"name":"max_submissions_per_min","value":60}}"#;
        assert_eq!(serde_json::to_string(&body).expect("serialize"), json);
        assert_eq!(serde_json::from_str::<ErrorBody>(json).expect("body"), body);
        let without = r#"{"code":"rate_limited","message":"too many","limit":null}"#;
        assert_eq!(
            serde_json::from_str::<ErrorBody>(without)
                .expect("body")
                .limit,
            None
        );
    }

    // A client shows a limit it does not know, and loses nothing of it.
    #[test]
    fn a_limit_this_build_does_not_know_keeps_its_name_and_value() {
        let json = r#"{"code":"limit_exceeded","message":"m","limit":{"name":"max_bots","value":3,"plan":"free"}}"#;
        let body: ErrorBody = serde_json::from_str(json).expect("body");
        assert_eq!(body.limit, Some(Limit::new("max_bots", 3)));
    }

    #[test]
    fn every_named_limit_is_written_in_snake_case_and_once() {
        let distinct: HashSet<&str> = Limit::NAMES.into_iter().collect();
        assert_eq!(distinct.len(), Limit::NAMES.len());
        for name in Limit::NAMES {
            let snake = |byte: u8| byte.is_ascii_lowercase() || byte == b'_';
            assert!(name.bytes().all(snake), "{name}");
        }
    }

    #[test]
    fn a_limits_value_stays_below_what_the_protocol_carries() {
        assert_eq!(Limit::new("n", 7).value, 7);
        assert_eq!(Limit::new("n", (1 << 53) - 1).value, (1 << 53) - 1);
        assert_eq!(Limit::new("n", 1 << 53).value, (1 << 53) - 1);
        assert_eq!(Limit::new("n", u64::MAX).value, (1 << 53) - 1);
    }

    #[test]
    fn the_supported_versions_are_left_out_unless_there_are_some() {
        let body = ErrorBody {
            code: ErrorCode::NotFound,
            message: "no such job".to_string(),
            supported: None,
            limit: None,
        };
        let json = r#"{"code":"not_found","message":"no such job"}"#;
        assert_eq!(serde_json::to_string(&body).expect("serialize"), json);
        let with_null = r#"{"code":"not_found","message":"no such job","supported":null}"#;
        assert_eq!(
            serde_json::from_str::<ErrorBody>(with_null).expect("body"),
            body
        );
    }
}
