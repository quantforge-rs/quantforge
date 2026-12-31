//! `serve run`'s `--server-token`: the token a caller of the server sends
//! with every request, and in the hello of a session of its stream. With
//! one, the server answers nobody else, but a probe of `/healthz`; without,
//! it answers whoever reaches the address it listens on, which a server
//! that listens beyond this machine is told.
//!
//! A token that is set and empty is refused, and never read as none: a
//! variable a deployment left empty must not open the server it was meant
//! to close. Nothing here shows the token, nor repeats one it refuses.

use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Result, bail};
use clap::Args;
use quantforge::{AccessPolicy, AllowAll, StaticToken};
use tracing::warn;

/// `--server-token`.
#[derive(Args)]
pub(crate) struct AccessArgs {
    /// Token a caller must send: with every request, as `Authorization:
    /// Bearer`, and in the hello of a /stream session; only /healthz is
    /// answered without it. Omitted, the server answers whoever reaches it.
    /// Prefer QF_SERVER_TOKEN: command-line values can land in shell
    /// history and process listings
    #[arg(
        long,
        env = "QF_SERVER_TOKEN",
        hide_env_values = true,
        value_name = "TOKEN"
    )]
    server_token: Option<String>,
}

/// Shows only whether the token is set.
impl fmt::Debug for AccessArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccessArgs")
            .field(
                "server_token",
                &self.server_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

/// Who a server answers, as its `access:` line says it.
pub(crate) struct ServerAccess {
    policy: Arc<dyn AccessPolicy>,
    open: bool,
}

impl AccessArgs {
    /// Whom the server answers: whoever sends the token, where one is
    /// given, and everyone otherwise. The space around a token is not part
    /// of it, as no client sends it. A token that is empty, or that no
    /// client can send in a header, is refused without being repeated.
    pub(crate) fn access(&self) -> Result<ServerAccess> {
        let Some(token) = self.server_token.as_deref().map(str::trim) else {
            return Ok(ServerAccess {
                policy: Arc::new(AllowAll),
                open: true,
            });
        };
        if token.is_empty() {
            bail!(
                "--server-token is empty, and a server given a token never starts without one: \
                 set it, or QF_SERVER_TOKEN, to the token its clients send, or leave both out \
                 for a server that answers whoever reaches it"
            );
        }
        let Ok(policy) = StaticToken::new(token) else {
            bail!(
                "--server-token holds a character other than printable ASCII, or a space \
                 inside it: a client sends the token in a header"
            );
        };
        Ok(ServerAccess {
            policy: Arc::new(policy),
            open: false,
        })
    }
}

impl ServerAccess {
    /// The policy the server asks.
    pub(crate) fn policy(&self) -> Arc<dyn AccessPolicy> {
        Arc::clone(&self.policy)
    }

    /// Says, of a server that takes no token and listens at `address`
    /// beyond this machine, that it answers whoever reaches it.
    pub(crate) fn warn_if_exposed(&self, address: SocketAddr) {
        if self.open && !address.ip().is_loopback() {
            warn!(
                listen = %address,
                "the server takes no token and listens beyond this machine: whoever reaches \
                 {address} reads its bars and runs jobs on it; set --server-token or \
                 QF_SERVER_TOKEN, or keep it behind a proxy that checks who asks"
            );
        }
    }
}

/// `open`, or `token`.
impl fmt::Display for ServerAccess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.open { "open" } else { "token" })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quantforge::{Access, AccessDenied};

    fn given(token: Option<&str>) -> AccessArgs {
        AccessArgs {
            server_token: token.map(str::to_string),
        }
    }

    #[test]
    fn a_server_without_a_token_answers_everyone_and_one_with_a_token_its_sender() {
        let open = given(None).access().expect("no token");
        assert_eq!(open.to_string(), "open");
        assert_eq!(open.policy().check(None, &Access::Server), Ok(()));

        // The space around a token is not part of it.
        let closed = given(Some("  the-servers-own\n"))
            .access()
            .expect("a token");
        assert_eq!(closed.to_string(), "token");
        let policy = closed.policy();
        assert_eq!(
            policy.check(Some("the-servers-own"), &Access::Server),
            Ok(())
        );
        assert_eq!(
            policy.check(None, &Access::Server),
            Err(AccessDenied::MissingToken)
        );
        assert_eq!(
            policy.check(Some("another"), &Access::Server),
            Err(AccessDenied::UnknownToken)
        );
    }

    #[test]
    fn an_empty_token_is_refused_and_never_read_as_none() {
        for empty in ["", "   ", "\t\n"] {
            let refusal = given(Some(empty)).access().err().expect("refused");
            assert_eq!(
                refusal.to_string(),
                "--server-token is empty, and a server given a token never starts without one: \
                 set it, or QF_SERVER_TOKEN, to the token its clients send, or leave both out \
                 for a server that answers whoever reaches it",
                "{empty:?}"
            );
        }
    }

    #[test]
    fn a_token_no_client_can_send_is_refused_without_being_repeated() {
        for token in ["two words", "tab\there", "nön-ascii"] {
            let args = given(Some(token));
            let refusal = args.access().err().expect("refused");
            assert_eq!(
                refusal.to_string(),
                "--server-token holds a character other than printable ASCII, or a space \
                 inside it: a client sends the token in a header"
            );
            assert_eq!(
                format!("{args:?}"),
                r#"AccessArgs { server_token: Some("<redacted>") }"#
            );
        }
    }
}
