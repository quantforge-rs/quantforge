//! The access port: who may ask a server for what. A server asks its
//! [`AccessPolicy`] before it answers, with the token its caller sent and
//! an [`Access`] that says what is asked: the server at all, one market's
//! bars as they close, a range of its stored bars, or a job over one. The
//! policy answers yes, or why not ([`AccessDenied`]), and the server turns
//! the refusal into the protocol's `unauthorized` or `forbidden`.
//!
//! A server is handed one policy as it starts, and its routes and sessions
//! ask that one and name no other: [`AllowAll`], which lets everyone in,
//! [`StaticToken`], which lets in whoever sends the one token it was made
//! with, or a policy written elsewhere, such as one that reads from its own
//! records which markets, intervals, ranges and kinds of job each token
//! may have. `docs/server-access.md` is the page for whoever writes one.

use std::fmt;

use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::model::{MarketId, TimestampMs};

/// Decides who may ask a server for what.
///
/// A server asks on its request path, once for every request and again
/// where a request names a market, so a policy answers from what it holds
/// in memory and never waits: one that keeps its records elsewhere reads
/// them on a thread of its own. It is asked by many requests at once.
///
/// A policy that gives each token its own symbols, its own depth of history
/// and its own right to run jobs, which is the example of
/// `docs/server-access.md` too:
///
/// ```
/// use std::collections::HashMap;
/// use std::sync::Arc;
///
/// use quantforge::{Access, AccessDenied, AccessPolicy, JobKind};
///
/// /// What one token may have.
/// struct Plan {
///     symbols: Vec<String>,
///     /// The open time of the oldest bar it may read.
///     history_from_ms: i64,
///     jobs: bool,
/// }
///
/// struct Plans(HashMap<String, Plan>);
///
/// impl AccessPolicy for Plans {
///     fn check(&self, token: Option<&str>, access: &Access<'_>) -> Result<(), AccessDenied> {
///         let token = token.ok_or(AccessDenied::MissingToken)?;
///         let plan = self.0.get(token).ok_or(AccessDenied::UnknownToken)?;
///         if let Some(market) = access.market()
///             && !plan.symbols.iter().any(|symbol| symbol == market.symbol.as_str())
///         {
///             let reason = format!("this plan holds no bars of {}", market.symbol);
///             return Err(AccessDenied::forbidden(reason));
///         }
///         if let Some((start_open_ms, _)) = access.range()
///             && start_open_ms < plan.history_from_ms
///         {
///             return Err(AccessDenied::forbidden("this plan reads no bars that old"));
///         }
///         match access {
///             Access::Server | Access::Subscribe { .. } | Access::History { .. } => Ok(()),
///             Access::Job { kind: JobKind::Backtest, .. } if plan.jobs => Ok(()),
///             Access::Job { .. } => Err(AccessDenied::forbidden("this plan runs no such job")),
///             // An access a later release adds: refused until it has a rule.
///             _ => Err(AccessDenied::forbidden("this plan has no rule for that")),
///         }
///     }
/// }
///
/// let policy: Arc<dyn AccessPolicy> = Arc::new(Plans(HashMap::new()));
/// assert_eq!(policy.check(None, &Access::Server), Err(AccessDenied::MissingToken));
/// ```
pub trait AccessPolicy: Send + Sync {
    /// Whether whoever sent `token` may do `access`. `token` is `None`
    /// where the caller sent none, or an empty one.
    ///
    /// A policy refuses what it does not know: an [`Access`] added later is
    /// one it has no rule for. It never logs `token`, and compares it with
    /// what it holds in a way that takes as long whatever the token.
    fn check(&self, token: Option<&str>, access: &Access<'_>) -> Result<(), AccessDenied>;
}

/// What a caller asks of a server. Every market is the one the server would
/// read, its category resolved, and every range is of bar open times, both
/// ends included, and holds every bar the caller is given or can fetch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Access<'a> {
    /// The server at all. Asked for every HTTP request before anything of
    /// it is read, a path the server does not answer among them, but for
    /// one to `/healthz` and the one that opens `/stream`; and for the
    /// hello of a session of `/stream`. A policy says here whether it
    /// knows the token.
    Server,
    /// One market's bars as they close, and the stored ones a session
    /// resumes from: a session's `subscribe`. Asked once, as the session
    /// subscribes, and not again while it follows the market.
    Subscribe {
        /// The market the session asks to follow.
        market: &'a MarketId,
    },
    /// One market's stored bars in a range: `GET /v1/candles`, and
    /// `GET /v1/backtests/{job_id}/provenance`, which names the segments a
    /// job's bars came from. The range is the one the answer lets the
    /// caller read, which is the one asked for, or the job's, or wider: an
    /// answer names the segments that hold the range's bars, each is
    /// fetched whole, and the first and the last of them can hold bars
    /// outside it.
    History {
        /// The market whose bars are asked for.
        market: &'a MarketId,
        /// The open time of the first bar the answer lets the caller read:
        /// the first asked for, or the first of the segment that holds it.
        start_open_ms: TimestampMs,
        /// The open time of the last bar the answer lets the caller read:
        /// the last asked for, or the last of the segment that holds it.
        end_open_ms: TimestampMs,
    },
    /// A job over one market's stored bars in a range: `POST /v1/backtests`,
    /// and `POST /v1/backtests/{job_id}/rerun`, which runs a job again on
    /// the market and the range it ran on.
    Job {
        /// What kind of job it is.
        kind: JobKind,
        /// The market the job reads.
        market: &'a MarketId,
        /// The open time of the first bar the job reads.
        start_open_ms: TimestampMs,
        /// The open time of the last bar the job reads.
        end_open_ms: TimestampMs,
    },
}

impl<'a> Access<'a> {
    /// The market that is asked for, or `None` for [`Access::Server`].
    pub const fn market(&self) -> Option<&'a MarketId> {
        match self {
            Self::Server => None,
            Self::Subscribe { market }
            | Self::History { market, .. }
            | Self::Job { market, .. } => Some(market),
        }
    }

    /// The open times of the first and the last bar asked for, or `None`
    /// where no range is: for [`Access::Server`], and for
    /// [`Access::Subscribe`], whose bars have no end.
    pub const fn range(&self) -> Option<(TimestampMs, TimestampMs)> {
        match self {
            Self::Server | Self::Subscribe { .. } => None,
            Self::History {
                start_open_ms,
                end_open_ms,
                ..
            }
            | Self::Job {
                start_open_ms,
                end_open_ms,
                ..
            } => Some((*start_open_ms, *end_open_ms)),
        }
    }
}

/// The kinds of job a server runs: one so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum JobKind {
    /// A backtest of an uploaded strategy bundle on stored candles.
    Backtest,
}

impl JobKind {
    /// The kind's name, such as `backtest`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Backtest => "backtest",
        }
    }
}

impl fmt::Display for JobKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why a policy does not let a caller do what it asked. The first two are
/// answered as the protocol's `unauthorized`, in the server's words, and the
/// third as `forbidden`, in the policy's.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum AccessDenied {
    /// The policy takes a token, and the caller sent none.
    #[error("the caller sent no token")]
    MissingToken,
    /// The caller's token is none the policy knows: mistyped, expired or
    /// revoked.
    #[error("the caller's token is not known")]
    UnknownToken,
    /// The policy knows the token, which may not do what was asked.
    #[error("{reason}")]
    Forbidden {
        /// Why not, for the caller to read: the server sends it word for
        /// word. It is lowercase, without a trailing period, and says
        /// nothing of another caller.
        reason: String,
    },
}

impl AccessDenied {
    /// A token that may not do what was asked, and why.
    pub fn forbidden(reason: impl Into<String>) -> Self {
        Self::Forbidden {
            reason: reason.into(),
        }
    }
}

/// Lets every caller do everything, with a token or without: the policy of
/// a server that was given no token, which answers whoever reaches it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AllowAll;

impl AccessPolicy for AllowAll {
    fn check(&self, _token: Option<&str>, _access: &Access<'_>) -> Result<(), AccessDenied> {
        Ok(())
    }
}

/// A token no client can send, which [`StaticToken::new`] refuses. It never
/// holds the token.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[error(
    "a server's token is 1 or more printable ASCII characters, none of them a space: a client \
     sends it in a header"
)]
pub struct InvalidAccessToken;

/// Lets whoever sends its one token do everything, and no one else
/// anything: the policy of a server that was given a token.
///
/// It keeps the token's SHA-256 and never the token, and compares digests,
/// each byte of them, so that how long a check takes says nothing of how
/// much of a token was right.
#[derive(Clone)]
pub struct StaticToken {
    digest: [u8; 32],
}

impl StaticToken {
    /// The policy of `token`. Refuses one no client can send: an empty one,
    /// or one that holds anything but printable ASCII without spaces.
    pub fn new(token: &str) -> Result<Self, InvalidAccessToken> {
        if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(InvalidAccessToken);
        }
        Ok(Self {
            digest: Sha256::digest(token).into(),
        })
    }
}

impl AccessPolicy for StaticToken {
    fn check(&self, token: Option<&str>, _access: &Access<'_>) -> Result<(), AccessDenied> {
        let sent = token.filter(|token| !token.is_empty());
        let Some(sent) = sent else {
            return Err(AccessDenied::MissingToken);
        };
        if same(&Sha256::digest(sent).into(), &self.digest) {
            Ok(())
        } else {
            Err(AccessDenied::UnknownToken)
        }
    }
}

/// Whether two digests are the same: every byte of both is read, whichever
/// of them differ, so the time it takes says nothing of where they do.
fn same(sent: &[u8; 32], held: &[u8; 32]) -> bool {
    let differing = sent
        .iter()
        .zip(held)
        .fold(0_u8, |differing, (sent, held)| differing | (sent ^ held));
    differing == 0
}

/// Never shows the token, nor its digest.
impl fmt::Debug for StaticToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StaticToken(<redacted>)")
    }
}

#[cfg(test)]
mod tests;
