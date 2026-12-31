//! Who may ask: the server's [`AccessPolicy`], asked for every request
//! before anything of it is read, and again wherever a request names a
//! market. A route and a session hold a [`Caller`], the token that came and
//! the policy that judges it, and ask it [`Caller::may`]: none of them
//! names a policy, so a server handed another one answers by it with no
//! route changed.
//!
//! A request carries its token in `Authorization`, as `Bearer` and the
//! token, and a session of `/stream` in its hello. A refusal is the
//! protocol's `unauthorized` where the policy does not know the caller, in
//! the server's words, and `forbidden` where it does and says no, in the
//! policy's.

use std::convert::Infallible;
use std::fmt;
use std::sync::Arc;

use axum::extract::{FromRef, FromRequestParts, Request, State};
use axum::http::HeaderMap;
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use tracing::debug;

use super::refusal::Refusal;
use crate::ports::{Access, AccessDenied, AccessPolicy};
use crate::protocol::stream::AuthToken;

/// The server's policy, as its routes and its sessions reach it.
#[derive(Clone)]
pub(super) struct Gate(Arc<dyn AccessPolicy>);

impl Gate {
    pub(super) fn new(policy: Arc<dyn AccessPolicy>) -> Self {
        Self(policy)
    }

    /// Whoever sent a request with `headers`.
    fn of_request(&self, headers: &HeaderMap) -> Caller {
        Caller {
            policy: Arc::clone(&self.0),
            token: bearer(headers),
            carrier: "request",
        }
    }

    /// Whoever opens a session of the stream, which has yet to say its
    /// hello.
    pub(super) fn of_session(&self) -> Caller {
        Caller {
            policy: Arc::clone(&self.0),
            token: None,
            carrier: "session's hello",
        }
    }
}

impl fmt::Debug for Gate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Gate").finish_non_exhaustive()
    }
}

/// Who asks: the token they sent, where they sent one, and the policy that
/// judges it.
#[derive(Clone)]
pub(super) struct Caller {
    policy: Arc<dyn AccessPolicy>,
    token: Option<AuthToken>,
    /// What carried the token, as a refusal names it.
    carrier: &'static str,
}

impl Caller {
    /// Takes the token a session's hello carried: an empty one is none.
    pub(super) fn present(&mut self, token: AuthToken) {
        self.token = Some(token).filter(|token| !token.expose().is_empty());
    }

    /// Whether a token came with the request, or with the session's hello.
    pub(super) fn sent_a_token(&self) -> bool {
        self.token.is_some()
    }

    /// Asks the policy whether the caller may do `access`, and answers its
    /// refusal as the protocol's.
    pub(super) fn may(&self, access: Access<'_>) -> Result<(), Refusal> {
        let token = self.token.as_ref().map(AuthToken::expose);
        self.policy.check(token, &access).map_err(|denied| {
            debug!(?access, %denied, "a caller was refused");
            match denied {
                AccessDenied::MissingToken => Refusal::unauthorized(format!(
                    "this server takes a token, and the {} carries none",
                    self.carrier
                )),
                AccessDenied::UnknownToken => {
                    Refusal::unauthorized("the token is unknown to this server or has expired")
                }
                AccessDenied::Forbidden { reason } => Refusal::forbidden(reason),
            }
        })
    }
}

/// Shows only whether a token came.
impl fmt::Debug for Caller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Caller")
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

impl<S> FromRequestParts<S> for Caller
where
    Gate: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        Ok(Gate::from_ref(state).of_request(&parts.headers))
    }
}

/// The token of the first `Authorization` field that is a `Bearer` one: a
/// request through a proxy that takes a user and a password carries theirs
/// beside it. A scheme is read in any case, and an empty token is none.
fn bearer(headers: &HeaderMap) -> Option<AuthToken> {
    headers
        .get_all(AUTHORIZATION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|value| value.trim().split_once(' '))
        .find(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, token)| token.trim())
        .filter(|token| !token.is_empty())
        .map(AuthToken::new)
}

/// Lets a request through to its route once the policy lets its caller in,
/// and answers the refusal otherwise: before the path, the query or the
/// body is read, so a caller the policy does not know learns nothing of
/// what the server answers.
pub(super) async fn admit(State(gate): State<Gate>, request: Request, next: Next) -> Response {
    match gate.of_request(request.headers()).may(Access::Server) {
        Ok(()) => next.run(request).await,
        Err(refusal) => refusal.into_response(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::http::HeaderValue;

    impl Caller {
        /// A caller of a server that answers whoever asks, for a test that
        /// calls a route itself.
        pub(in crate::server) fn anyone() -> Self {
            Gate::new(Arc::new(crate::ports::AllowAll)).of_request(&HeaderMap::new())
        }
    }

    fn sent(fields: &[&str]) -> Option<String> {
        let mut headers = HeaderMap::new();
        for field in fields {
            let value = HeaderValue::from_str(field).expect("a header's value");
            headers.append(AUTHORIZATION, value);
        }
        bearer(&headers).map(|token| token.expose().to_string())
    }

    #[test]
    fn a_requests_token_is_what_follows_bearer_in_any_case() {
        for field in [
            "Bearer abc",
            "bearer abc",
            "BEARER abc",
            "Bearer   abc ",
            " Bearer abc",
        ] {
            assert_eq!(sent(&[field]).as_deref(), Some("abc"), "{field:?}");
        }
    }

    #[test]
    fn a_request_without_a_bearer_token_carries_none() {
        for fields in [
            &[][..],
            &["Bearer"],
            &["Bearer "],
            &["Bearer    "],
            &["Basic cmVhZGVyOmh1bnRlcg=="],
            &["abc"],
            &["Bearerabc"],
        ] {
            assert_eq!(sent(fields), None, "{fields:?}");
        }
    }

    #[test]
    fn a_bearer_token_is_found_beside_a_proxys_user_and_password() {
        let fields = ["Basic cmVhZGVyOmh1bnRlcg==", "Bearer abc"];
        assert_eq!(sent(&fields).as_deref(), Some("abc"));
        assert_eq!(
            sent(&["Bearer first", "Bearer second"]).as_deref(),
            Some("first")
        );
    }

    #[test]
    fn a_caller_never_shows_its_token() {
        let gate = Gate::new(Arc::new(crate::ports::AllowAll));
        let mut caller = gate.of_session();
        caller.present(AuthToken::new("kept-to-itself"));
        let shown = format!("{caller:?} {gate:?}");
        assert!(!shown.contains("kept-to-itself"), "{shown}");
        caller.present(AuthToken::new(""));
        assert!(format!("{caller:?}").contains("token: None"));
    }
}
