//! How a session opens: the client's first frame read as a hello of any
//! version, the version both sides speak agreed, the policy asked whether
//! whoever sent the hello's token may open a session, and the welcome; or
//! the refusal that ends a session before it opens.

use std::time::Duration;

use axum::extract::ws::Message;
use serde::Deserialize;
use tokio::time::Instant;
use tracing::error;
use uuid::Uuid;

use super::{End, Session, body, not_text, say, stopped};
use crate::model::now_utc_ms;
use crate::ports::Access;
use crate::protocol::stream::{
    ClientFrame, CloseCode, HelloVersions, ServerFrame, SessionId, SessionLimits, Welcome,
};
use crate::protocol::{ErrorBody, ErrorCode, ProtocolError, VersionRange};
use crate::server::refusal::Refusal;

/// A frame's name alone, which a hello of any version spells alike.
#[derive(Deserialize)]
struct Named {
    r#type: String,
}

impl Session {
    /// Waits for the hello, agrees on a version, and welcomes the client.
    /// Answers the ID the session was welcomed under.
    pub(super) async fn open(&mut self) -> Result<SessionId, End> {
        let limits = self.live.limits();
        let mut stopping = self.live.stopping();
        let late = Instant::now() + Duration::from_millis(limits.idle_timeout_ms.into());
        self.silent_at = late;
        let first = loop {
            let message = tokio::select! {
                biased;
                () = stopped(&mut stopping) => return Err(End::Away),
                message = tokio::time::timeout_at(late, self.socket.recv()) => message,
            };
            match message {
                Err(_) => return Err(End::Idle),
                Ok(Some(Ok(Message::Text(text)))) => break text,
                Ok(Some(Ok(Message::Binary(_)))) => return Err(refused(not_text())),
                // WebSocket's own, which say nothing of a session.
                Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => {}
                Ok(Some(Ok(Message::Close(_)))) => return Err(End::Left),
                Ok(None | Some(Err(_))) => return Err(End::Gone),
            }
        };
        let no_hello = |why: serde_json::Error| {
            Refusal::invalid(format!("the first frame is not a hello: {why}"))
        };
        // Its name first, then its versions: a hello of any version states
        // both alike, and no other frame is refused for its versions.
        let named = serde_json::from_str::<Named>(&first).map_err(|why| refused(no_hello(why)))?;
        if named.r#type != "hello" {
            return Err(refused(not_a_hello()));
        }
        let offered = serde_json::from_str::<HelloVersions>(&first)
            .map_err(|why| refused(no_hello(why)))?
            .versions();
        let speaking = self.live.versions();
        let negotiated_version = speaking.negotiate(offered).map_err(|why| match why {
            ProtocolError::PeerTooOld { .. } | ProtocolError::PeerTooNew { .. } => {
                unsupported(speaking, offered)
            }
            other => refused(Refusal::invalid(other.to_string())),
        })?;
        match serde_json::from_str::<ClientFrame>(&first) {
            Ok(ClientFrame::Hello(hello)) => self.caller.present(hello.token),
            Ok(_) => return Err(refused(not_a_hello())),
            Err(why) => return Err(refused(no_hello(why))),
        }
        // After the versions: a token is read as the version agreed on
        // writes it.
        self.caller.may(Access::Server).map_err(kept_out)?;
        let session_id = SessionId::new(Uuid::new_v4().to_string()).map_err(|failure| {
            error!(%failure, "a session's id cannot be made");
            End::Failed
        })?;
        let welcome = ServerFrame::Welcome(Welcome {
            negotiated_version,
            session_id: session_id.clone(),
            server_time_ms: now_utc_ms(),
            limits: SessionLimits {
                max_subscriptions: limits.max_subscriptions,
                max_resume_bars: limits.max_resume_bars,
                ping_interval_ms: limits.ping_interval_ms,
                idle_timeout_ms: limits.idle_timeout_ms,
            },
        });
        say(&mut self.socket, self.silent_at, &welcome).await?;
        Ok(session_id)
    }
}

/// A first frame that names itself something else.
fn not_a_hello() -> Refusal {
    Refusal::invalid("the first frame is not a hello: its type is another")
}

/// A session that never opens, since its first frame was no hello.
fn refused(refusal: Refusal) -> End {
    End::Refused(body(refusal), CloseCode::InvalidRequest)
}

/// A session that never opens, since the policy does not let its caller
/// in: one it does not know, or one it knows and refuses.
fn kept_out(refusal: Refusal) -> End {
    let code = match refusal.code {
        ErrorCode::Forbidden => CloseCode::Forbidden,
        _ => CloseCode::Unauthorized,
    };
    End::Refused(body(refusal), code)
}

/// A session that never opens, since the server speaks none of the versions
/// its hello offers.
fn unsupported(speaking: VersionRange, offered: VersionRange) -> End {
    let message = format!(
        "this server speaks protocol versions {} to {}, and the hello offers {} to {}",
        speaking.min_supported.0,
        speaking.proto_version.0,
        offered.min_supported.0,
        offered.proto_version.0
    );
    let body = ErrorBody {
        code: ErrorCode::UnsupportedVersion,
        message,
        supported: Some(speaking),
        limit: None,
    };
    End::Refused(body, CloseCode::UnsupportedVersion)
}
