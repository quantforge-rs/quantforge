//! A client's end of a session of a server's `/stream`, as
//! [`protocol::stream`](crate::protocol::stream) specifies it: opened with
//! the hello that states the versions this build speaks, welcomed at one of
//! them or refused, and then read an event at a time ([`BarEvent`]): a bar
//! of a market the session follows, a notice of bars the server does not
//! send, a frame the server refused, or its close.
//!
//! The server's pings are answered on the way. It pings a client it has not
//! heard from for [`SessionLimits::ping_interval_ms`], so a session on which
//! nothing has come for that long and [`SILENCE_GRACE`] more is given up for
//! lost.
//!
//! The hello carries the client's token, and the WebSocket library,
//! `tungstenite`, logs each frame whole at trace level: a program that
//! opens a session keeps those records out of its logs, as the `quantforge`
//! binary does at every `--log-level`.
//!
//! [`SessionLimits::ping_interval_ms`]: crate::protocol::stream::SessionLimits::ping_interval_ms

use std::fmt;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use reqwest::header::AUTHORIZATION;
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout, timeout_at};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use super::{CONNECT_TIMEOUT, ClientError, RemoteClient};
use crate::protocol::stream::{
    AuthToken, BarClosed, ClientFrame, CloseCode, GapNotice, Hello, Ping, Pong, ServerFrame,
    Subscribe, Welcome,
};
use crate::protocol::{ErrorBody, ErrorCode, ErrorEnvelope, VersionRange};

/// How much longer than the server's ping interval a session may bring
/// nothing before it is given up: a ping that is late by a slow network
/// does not end one.
const SILENCE_GRACE: Duration = Duration::from_secs(10);

/// How long a frame is given to go out.
const SEND_TIMEOUT: Duration = Duration::from_secs(5);

/// The most bytes read of one message of the server's: a bar's frame fits
/// many times over.
const MOST_FROM_SERVER: usize = 1 << 20;

/// What a session says next.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum BarEvent {
    /// A closed bar of a market the session follows.
    Bar(BarClosed),
    /// Bars of a market the session follows that the server does not send.
    Gap(GapNotice),
    /// A frame the server refused, a `subscribe` among them. The session
    /// goes on.
    Refused(ErrorBody),
    /// The server ended the session: nothing more comes on it.
    Closed {
        /// Why, for a program to branch on.
        code: CloseCode,
        /// Why, in the server's words.
        reason: String,
    },
}

/// An open session of a server's `/stream`.
pub struct BarSession {
    wire: Wire,
    welcome: Welcome,
    /// How long the server may say nothing.
    silence: Duration,
    /// When something last came on the session: what its silence is
    /// counted from, whichever read was waiting then.
    heard_at: Instant,
    /// The nonce of a ping of the server's whose pong has yet to go out.
    owed: Option<u32>,
    /// The server's close, read and yet to be handed on.
    closing: Option<BarEvent>,
    ended: bool,
}

impl fmt::Debug for BarSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BarSession")
            .field("url", &self.wire.url)
            .field("session", &self.welcome.session_id)
            .field("ended", &self.ended)
            .finish_non_exhaustive()
    }
}

/// The connection of a session, and the server it goes to, as errors name
/// it.
struct Wire {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    url: String,
}

impl Wire {
    fn lost(&self, cause: impl Into<String>) -> ClientError {
        ClientError::Unreachable {
            url: self.url.clone(),
            cause: cause.into(),
        }
    }

    fn not_quantforge(&self, what: impl Into<String>) -> ClientError {
        ClientError::NotQuantForge {
            url: self.url.clone(),
            what: what.into(),
        }
    }

    /// Sends one frame, within [`SEND_TIMEOUT`].
    async fn say(&mut self, frame: &ClientFrame) -> Result<(), ClientError> {
        // A frame's own error never shows what the frame holds.
        let text = serde_json::to_string(frame)
            .map_err(|_| self.lost("a frame for its stream could not be written"))?;
        match timeout(SEND_TIMEOUT, self.socket.send(Message::text(text))).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(self.lost(format!("its stream broke off: {error}"))),
            Err(_) => Err(self.lost(format!("its stream took no frame within {SEND_TIMEOUT:?}"))),
        }
    }

    /// The next message, or the failure of a connection on which none came
    /// by `deadline`, which is `silent` after the last.
    async fn read(&mut self, deadline: Instant, silent: Duration) -> Result<Message, ClientError> {
        match timeout_at(deadline, self.socket.next()).await {
            Err(_) => Err(self.lost(format!("nothing came on its stream for {silent:?}"))),
            Ok(None) => Err(self.lost("its stream ended without a close")),
            Ok(Some(Err(error))) => Err(self.lost(format!("its stream broke off: {error}"))),
            Ok(Some(Ok(message))) => Ok(message),
        }
    }

    /// Answers the server's close, if the answer can go in time: the
    /// connection ends either way.
    async fn close(&mut self) {
        let _ = timeout(SEND_TIMEOUT, SinkExt::close(&mut self.socket)).await;
    }
}

impl RemoteClient {
    /// Opens a session of the server's `/stream`: the WebSocket, this
    /// build's hello, with the client's token or an empty one where it has
    /// none, and the server's welcome. A server that speaks none of this
    /// build's versions fails it as [`ClientError::Incompatible`], and any
    /// other refusal of the session as [`ClientError::RefusedSession`].
    pub async fn bars(&self) -> Result<BarSession, ClientError> {
        let lost = |cause: String| ClientError::Unreachable {
            url: self.shown.clone(),
            cause,
        };
        let mut address = self.at("stream");
        let scheme = if address.scheme() == "https" {
            "wss"
        } else {
            "ws"
        };
        // Both are special schemes, as the two a server's URL has are, so
        // this cannot fail; nor can taking out a user name and a password.
        let _ = address.set_scheme(scheme);
        let _ = address.set_username("");
        let _ = address.set_password(None);
        let mut request = address
            .as_str()
            .into_client_request()
            .map_err(|error| lost(format!("its stream has no address: {error}")))?;
        if let Some(bearer) = &self.bearer {
            request.headers_mut().insert(AUTHORIZATION, bearer.clone());
        }
        let config = WebSocketConfig::default()
            .max_message_size(Some(MOST_FROM_SERVER))
            .max_frame_size(Some(MOST_FROM_SERVER));
        // Without the send delay: a pong goes out as it is written.
        let opening = tokio_tungstenite::connect_async_with_config(request, Some(config), true);
        let socket = match timeout(CONNECT_TIMEOUT, opening).await {
            Ok(Ok((socket, _))) => socket,
            Ok(Err(tungstenite::Error::Http(response))) => {
                let status = response.status();
                let envelope = response
                    .body()
                    .as_deref()
                    .and_then(|body| serde_json::from_slice::<ErrorEnvelope>(body).ok());
                return Err(match envelope {
                    Some(envelope) => ClientError::Refused {
                        status: status.as_u16(),
                        body: envelope.error,
                    },
                    None => ClientError::NotQuantForge {
                        url: self.shown.clone(),
                        what: format!("answered /stream with {status} and no WebSocket"),
                    },
                });
            }
            Ok(Err(error)) => return Err(lost(format!("its stream did not open: {error}"))),
            Err(_) => {
                return Err(lost(format!(
                    "its stream did not open within {CONNECT_TIMEOUT:?}"
                )));
            }
        };
        let mut wire = Wire {
            socket,
            url: self.shown.clone(),
        };
        let versions = VersionRange::SUPPORTED;
        let hello = ClientFrame::Hello(Hello {
            proto_version: versions.proto_version,
            min_supported: versions.min_supported,
            token: self.token.clone().unwrap_or_else(|| AuthToken::new("")),
            capabilities: Vec::new(),
        });
        wire.say(&hello).await?;
        let welcome = self.welcomed(&mut wire).await?;
        if !versions.supports(welcome.negotiated_version) {
            return Err(wire.not_quantforge(format!(
                "welcomed a session at protocol version {}, which this build did not offer",
                welcome.negotiated_version.0
            )));
        }
        let ping = Duration::from_millis(welcome.limits.ping_interval_ms.into());
        Ok(BarSession {
            wire,
            welcome,
            silence: ping.saturating_add(SILENCE_GRACE),
            heard_at: Instant::now(),
            owed: None,
            closing: None,
            ended: false,
        })
    }

    /// The server's answer to a hello: its welcome, or the refusal it sent
    /// in its place.
    async fn welcomed(&self, wire: &mut Wire) -> Result<Welcome, ClientError> {
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        loop {
            let text = match wire.read(deadline, CONNECT_TIMEOUT).await? {
                Message::Text(text) => text,
                Message::Close(_) => {
                    wire.close().await;
                    return Err(
                        wire.not_quantforge("closed its stream before it welcomed the session")
                    );
                }
                _ => continue,
            };
            match serde_json::from_str::<ServerFrame>(text.as_str()) {
                Ok(ServerFrame::Welcome(welcome)) => return Ok(welcome),
                Ok(ServerFrame::Error(body)) => {
                    wire.close().await;
                    return Err(match (body.code, body.supported) {
                        (ErrorCode::UnsupportedVersion, Some(server)) => {
                            ClientError::Incompatible {
                                url: self.shown.clone(),
                                release: self.release.clone(),
                                server,
                                ours: VersionRange::SUPPORTED,
                            }
                        }
                        _ => ClientError::RefusedSession { body },
                    });
                }
                Ok(_) => {}
                Err(error) => {
                    return Err(wire.not_quantforge(format!(
                        "answered a hello with a frame the protocol does not read: {error}"
                    )));
                }
            }
        }
    }
}

impl BarSession {
    /// The server's welcome: the version the session runs at, its id, the
    /// server's clock as it sent the frame, and the session's limits.
    pub fn welcome(&self) -> &Welcome {
        &self.welcome
    }

    /// Asks for a market's bars. The server sends no word that it took the
    /// frame: one it refuses comes back as [`BarEvent::Refused`], and the
    /// market's bars and notices follow otherwise.
    pub async fn subscribe(&mut self, subscribe: &Subscribe) -> Result<(), ClientError> {
        self.wire
            .say(&ClientFrame::Subscribe(subscribe.clone()))
            .await
    }

    /// What the session says next, the server's pings answered on the way,
    /// or the failure of a connection that broke off or fell silent. After
    /// a close or a failure the session is over. Dropped before it answers,
    /// it loses nothing: a pong it had yet to send goes out with the next
    /// call, and a close it had read is what the next call answers.
    pub async fn next(&mut self) -> Result<BarEvent, ClientError> {
        loop {
            // Kept until a call hands it on: one dropped while the answer
            // to the close went out would have lost it.
            if let Some(closed) = self.closing.take() {
                return Ok(closed);
            }
            if self.ended {
                return Err(self.wire.lost("its stream's session has ended"));
            }
            if let Some(nonce) = self.owed {
                self.wire
                    .say(&ClientFrame::Pong(Pong { nonce }))
                    .await
                    .inspect_err(|_| self.ended = true)?;
                self.owed = None;
            }
            let deadline = self.heard_at + self.silence;
            let message = self
                .wire
                .read(deadline, self.silence)
                .await
                .inspect_err(|_| self.ended = true)?;
            self.heard_at = Instant::now();
            let text = match message {
                Message::Text(text) => text,
                Message::Close(frame) => {
                    self.ended = true;
                    let (code, reason) = frame.map_or_else(
                        || (CloseCode::Unrecognized, String::new()),
                        |frame| {
                            (
                                CloseCode::from_u16(frame.code.into()),
                                frame.reason.to_string(),
                            )
                        },
                    );
                    self.closing = Some(BarEvent::Closed { code, reason });
                    self.wire.close().await;
                    continue;
                }
                // WebSocket's own ping is answered as the next frame is read.
                _ => continue,
            };
            match serde_json::from_str::<ServerFrame>(text.as_str()) {
                Ok(ServerFrame::BarClosed(bar)) => return Ok(BarEvent::Bar(bar)),
                Ok(ServerFrame::GapNotice(gap)) => return Ok(BarEvent::Gap(gap)),
                Ok(ServerFrame::Error(body)) => return Ok(BarEvent::Refused(body)),
                Ok(ServerFrame::Ping(Ping { nonce })) => self.owed = Some(nonce),
                // A pong was heard, which is all it is for; a frame of a
                // later revision is ignored, and so is a second welcome.
                Ok(ServerFrame::Pong(_) | ServerFrame::Welcome(_) | ServerFrame::Unrecognized) => {}
                Err(error) => {
                    self.ended = true;
                    return Err(self.wire.not_quantforge(format!(
                        "sent a frame the protocol does not read on its stream: {error}"
                    )));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
