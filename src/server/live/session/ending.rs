//! How a session ends: its last words, the close that says why, and what
//! a session that fell behind is told it lost.

use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, Utf8Bytes};
use tokio::time::Instant;

use super::super::hub::widen;
use super::{End, Session, say, send};
use crate::protocol::stream::{CloseCode, ServerFrame};

/// How long a session that ends is given for its last words, and for its
/// client's close after them.
const LAST_WORDS: Duration = Duration::from_secs(5);

impl Session {
    /// Ends the session: its last words, the close that says why, and a
    /// wait for the client's own close.
    pub(super) async fn close(mut self, end: End) {
        // Nothing more is queued for the session, or counted as lost.
        self.live.hub().leave(&self.lag);
        let (last, code, reason) = match end {
            End::Gone => return,
            End::Left => {
                // The socket answers a close itself, as it is read on.
                let answered = async { while let Some(Ok(_)) = self.socket.recv().await {} };
                let _ = tokio::time::timeout(LAST_WORDS, answered).await;
                return;
            }
            End::Refused(body, code) => (
                vec![ServerFrame::Error(body)],
                code,
                "the session was refused",
            ),
            End::Idle => (
                Vec::new(),
                CloseCode::IdleTimeout,
                "the server heard nothing from the client in time",
            ),
            End::Slow => (
                self.lost(),
                CloseCode::SlowConsumer,
                "the session did not read as fast as its bars closed; resume in a new one",
            ),
            End::Away => (
                Vec::new(),
                CloseCode::GoingAway,
                "the server is stopping; open a session again once it is back",
            ),
            End::Failed => (Vec::new(), CloseCode::Internal, "the server failed"),
        };
        let Some(code) = code.as_u16() else {
            return;
        };
        // A client that was silent for too long is told so all the same.
        let until = Instant::now() + LAST_WORDS;
        let last_words = async {
            for frame in &last {
                say(&mut self.socket, until, frame).await?;
            }
            let close = CloseFrame {
                code,
                reason: Utf8Bytes::from_static(reason),
            };
            send(&mut self.socket, until, Message::Close(Some(close))).await?;
            // The client's own close says that it has every frame.
            while let Some(Ok(_)) = self.socket.recv().await {}
            Ok::<(), End>(())
        };
        let _ = tokio::time::timeout(LAST_WORDS, last_words).await;
    }

    /// What a session that fell behind did not get, a notice for each
    /// market: the bars its queue had no room for, the ones still in it,
    /// and the stored ones a replay had yet to send, none of which are
    /// sent.
    fn lost(&mut self) -> Vec<ServerFrame> {
        let mut lost = self.lag.take();
        while let Ok(queued) = self.queue.try_recv() {
            widen(&mut lost, queued.subscription, queued.open_time_ms);
        }
        for replaying in &self.replays {
            let unsent = replaying.candles.as_slice();
            for candle in unsent.first().into_iter().chain(unsent.last()) {
                widen(&mut lost, replaying.subscription, candle.open_time_ms);
            }
        }
        self.subscriptions
            .iter()
            .filter_map(|held| {
                let (first_open_ms, last_open_ms) = *lost.get(&held.id)?;
                held.slow_consumer(first_open_ms, last_open_ms)
            })
            .collect()
    }
}
