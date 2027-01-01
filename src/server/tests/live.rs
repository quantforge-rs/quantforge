//! The stream route in process, and a client's end of a session: a session
//! opened by its hello and welcomed at the version both sides speak, or
//! refused and closed with the code that says why, in `hello`; the bars two
//! sessions are sent, a resume's replay and its notices in `bars`; a
//! subscribe or a frame refused in `sessions`; silence, a client that falls
//! behind and a server that stops in `endings`; a sync that stores bars
//! and hands them to the server's sessions in `publishing`; who a
//! session is, by its hello's token, and what it may follow in `access`;
//! and what the server counts of its sessions in `counted`.

mod access;
mod bars;
mod counted;
mod endings;
mod hello;
mod publishing;
mod sessions;

use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use super::*;
use crate::protocol::stream::{BarClosed, CloseCode, GapNotice, GapReason, ServerFrame};
use crate::protocol::{ErrorBody, ErrorCode, Limit};

/// A hello of a client that speaks version 1 alone.
const HELLO: &str = r#"{"type":"hello","proto_version":1,"min_supported":1,"token":"test-token","capabilities":[]}"#;

/// The stream of a server over `bed`, within `limits`.
async fn stream(bed: &Bed, limits: LiveLimits) -> (SocketAddr, LiveBars) {
    let history = bed.history();
    let live = LiveBars::new(bed.server_store(), limits);
    let address = start_live(history.clone(), idle(&history), live.clone()).await;
    (address, live)
}

/// The `1m` bar `minutes` after [`T`], whose prices say which it is.
fn bar(minutes: i64) -> Candle {
    candle(
        T + minutes * MINUTE,
        &format!("{}.50", 100 + minutes),
        Some(7),
    )
}

/// Stores `minutes`' bars of `market` and then publishes each, as whoever
/// takes bars in does.
fn close(bed: &Bed, live: &LiveBars, market: &MarketId, minutes: impl IntoIterator<Item = i64>) {
    for minute in minutes {
        let candle = bar(minute);
        bed.store
            .upsert_candles(market, std::slice::from_ref(&candle))
            .expect("a stored bar");
        assert!(live.took_in(market, &candle, candle.close_time_ms + 250));
    }
}

/// Returns once the server holds no session open.
async fn all_closed(live: &LiveBars) {
    within("end of every session", async {
        while live.sessions() > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

/// A `subscribe` for `market`, from `resume` on.
fn subscribe(market: &MarketId, resume: Option<TimestampMs>) -> String {
    let mut frame = serde_json::json!({
        "type": "subscribe",
        "exchange": market.exchange.venue().as_str(),
        "category": market.category().as_str(),
        "symbol": market.symbol.as_str(),
        "interval": market.interval.as_str(),
    });
    if let Some(resume) = resume {
        frame["resume_from_open_ms"] = resume.into();
    }
    frame.to_string()
}

/// A client's end of a session.
struct Client {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    /// The nonce of the last ping it sent.
    nonce: u32,
}

impl Client {
    /// Opens the WebSocket, and says nothing yet.
    async fn connect(address: SocketAddr) -> Self {
        let (socket, _) = tokio_tungstenite::connect_async(format!("ws://{address}/stream"))
            .await
            .expect("a WebSocket");
        Self { socket, nonce: 0 }
    }

    /// Opens a session with [`HELLO`], and reads its welcome.
    async fn open(address: SocketAddr) -> Self {
        let mut client = Self::connect(address).await;
        client.say(HELLO).await;
        match client.frame().await {
            ServerFrame::Welcome(_) => client,
            other => panic!("no welcome: {other:?}"),
        }
    }

    /// Sends one text message.
    async fn say(&mut self, text: &str) {
        self.socket
            .send(Message::Text(text.into()))
            .await
            .expect("a message sent");
    }

    /// What the server says next, within ten seconds.
    async fn next(&mut self) -> Message {
        within("message", self.socket.next())
            .await
            .expect("an open session")
            .expect("a message")
    }

    /// The next message, which is a frame, as its text.
    async fn text(&mut self) -> String {
        match self.next().await {
            Message::Text(text) => text.to_string(),
            other => panic!("no frame: {other:?}"),
        }
    }

    /// The next message, which is a frame.
    async fn frame(&mut self) -> ServerFrame {
        let text = self.text().await;
        serde_json::from_str(&text).unwrap_or_else(|why| panic!("{text}: {why}"))
    }

    /// The next frame, which is a bar: its text and what it says.
    async fn bar(&mut self) -> (String, BarClosed) {
        let text = self.text().await;
        match serde_json::from_str(&text) {
            Ok(ServerFrame::BarClosed(closed)) => (text, closed),
            other => panic!("no bar: {text}: {other:?}"),
        }
    }

    /// The next frame, which is a gap notice.
    async fn gap(&mut self) -> GapNotice {
        match self.frame().await {
            ServerFrame::GapNotice(notice) => notice,
            other => panic!("no gap notice: {other:?}"),
        }
    }

    /// The next frame, which refuses something.
    async fn refused(&mut self) -> ErrorBody {
        match self.frame().await {
            ServerFrame::Error(body) => body,
            other => panic!("no refusal: {other:?}"),
        }
    }

    /// Pings, and reads the answer: the server has then taken every frame
    /// sent before, in the order they were sent, and has no more to say of
    /// them.
    async fn settled(&mut self) {
        self.nonce += 1;
        self.say(&format!(r#"{{"type":"ping","nonce":{}}}"#, self.nonce))
            .await;
        let answer = self.text().await;
        assert_eq!(
            answer,
            format!(r#"{{"type":"pong","nonce":{}}}"#, self.nonce)
        );
    }

    /// The next message, which is the server's close: its code and its
    /// reason. Then the connection ends.
    async fn closed(&mut self) -> (CloseCode, String) {
        let close = match self.next().await {
            Message::Close(Some(close)) => close,
            other => panic!("no close: {other:?}"),
        };
        // Reading on sends the client's own close, which the server waits for.
        within("end of the connection", async {
            while self.socket.next().await.is_some() {}
        })
        .await;
        (
            CloseCode::from_u16(close.code.into()),
            close.reason.to_string(),
        )
    }
}
