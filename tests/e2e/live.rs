//! `serve run`'s stream as a process, on each backend: a session welcomed
//! at the version both sides speak, a resume replayed from the store digit
//! for digit with a notice of the bars the store does not hold, a market it
//! holds none of refused, and the route asked as no WebSocket. On
//! PostgreSQL the scenario also proves that nothing was created beside the
//! store. How a stopping server ends a session is in `serve`, with the
//! signals.

use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use quantforge::protocol::stream::{CloseCode, GapNotice, GapReason, ServerFrame};
use quantforge::protocol::{ErrorCode, MIN_SUPPORTED, PROTO_VERSION};
use quantforge::{Candle, CandleStore, Category, ExchangeId, Interval, MarketId, Symbol, Venue};
use rust_decimal::Decimal;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

use crate::harness::{TestBed, on_each_backend};
use crate::serve::{Served, get};

/// 2026-10-20T00:00:00Z.
const T: i64 = 1_792_454_400_000;
const MINUTE: i64 = 60_000;

/// A client's end of a session, each of its reads bounded.
pub(crate) struct Session(WebSocket<MaybeTlsStream<TcpStream>>);

impl Session {
    /// Opens a session with the server at `address`, and reads its welcome.
    pub(crate) fn open(address: SocketAddr) -> Self {
        Self::open_as(address, "test-token")
    }

    /// Opens the stream of the server at `address`, and says a hello that
    /// carries `token`: what the server answers is yet to be read.
    pub(crate) fn greeting(address: SocketAddr, token: &str) -> Self {
        let (mut socket, response) =
            tungstenite::connect(format!("ws://{address}/stream")).expect("a stream");
        assert_eq!(response.status(), 101);
        if let MaybeTlsStream::Plain(tcp) = socket.get_mut() {
            tcp.set_read_timeout(Some(Duration::from_secs(30)))
                .expect("a bound on each read");
        }
        let mut session = Self(socket);
        session.say(&format!(
            r#"{{"type":"hello","proto_version":{},"min_supported":{},"token":"{token}","capabilities":[]}}"#,
            PROTO_VERSION.0, MIN_SUPPORTED.0
        ));
        session
    }

    /// Opens a session whose hello carries `token`, and reads its welcome.
    pub(crate) fn open_as(address: SocketAddr, token: &str) -> Self {
        let mut session = Self::greeting(address, token);
        match session.frame() {
            ServerFrame::Welcome(welcome) => {
                assert_eq!(welcome.negotiated_version, PROTO_VERSION);
            }
            other => panic!("no welcome: {other:?}"),
        }
        session
    }

    /// Sends one frame.
    pub(crate) fn say(&mut self, text: &str) {
        self.0
            .send(Message::Text(text.into()))
            .expect("a frame sent");
    }

    /// The next frame.
    pub(crate) fn frame(&mut self) -> ServerFrame {
        match self.0.read().expect("a message") {
            Message::Text(text) => serde_json::from_str(text.as_str())
                .unwrap_or_else(|why| panic!("{}: {why}", text.as_str())),
            other => panic!("no frame: {other:?}"),
        }
    }

    /// The next frame that comes within `patience`, or none where nothing
    /// comes, or the connection has ended.
    pub(crate) fn frame_within(&mut self, patience: Duration) -> Option<ServerFrame> {
        if let MaybeTlsStream::Plain(tcp) = self.0.get_mut() {
            tcp.set_read_timeout(Some(patience))
                .expect("a bound on the read");
        }
        let read = self.0.read();
        if let MaybeTlsStream::Plain(tcp) = self.0.get_mut() {
            tcp.set_read_timeout(Some(Duration::from_secs(30)))
                .expect("a bound on each read");
        }
        match read {
            Ok(Message::Text(text)) => Some(
                serde_json::from_str(text.as_str())
                    .unwrap_or_else(|why| panic!("{}: {why}", text.as_str())),
            ),
            _ => None,
        }
    }

    /// The next message, which is the server's close: why it closed. The
    /// client's own close is sent back, and the connection read to its end.
    pub(crate) fn closed(&mut self) -> CloseCode {
        let close = match self.0.read().expect("the close") {
            Message::Close(Some(close)) => close,
            other => panic!("no close: {other:?}"),
        };
        while self.0.read().is_ok() {}
        CloseCode::from_u16(close.code.into())
    }
}

fn market(category: Category) -> MarketId {
    MarketId::new(
        ExchangeId::from_parts(Venue::Binance, category),
        Symbol::new("BTCUSDT").expect("a symbol"),
        Interval::M1,
    )
}

/// A `subscribe` for `market`, from `resume` on.
pub(crate) fn subscribe(market: &MarketId, resume: i64) -> String {
    serde_json::json!({
        "type": "subscribe",
        "exchange": market.exchange.venue().as_str(),
        "category": market.category().as_str(),
        "symbol": market.symbol.as_str(),
        "interval": market.interval.as_str(),
        "resume_from_open_ms": resume,
    })
    .to_string()
}

/// The `1m` bar `minutes` after [`T`], each of its numbers at a scale of
/// its own, which a store and a frame must both keep.
fn bar(minutes: i64) -> Candle {
    let decimal = |text: &str| Decimal::from_str_exact(text).expect("a decimal");
    let open_time_ms = T + minutes * MINUTE;
    Candle {
        open_time_ms,
        close_time_ms: open_time_ms + MINUTE - 1,
        open: decimal(&format!("{}.10", 67_000 + minutes)),
        high: decimal(&format!("{}.5", 67_100 + minutes)),
        low: decimal("66990.00000000"),
        close: decimal(&format!("{}.123456780", 67_050 + minutes)),
        volume: decimal("0.00100000"),
        trades: (minutes % 2 == 0).then_some(7),
    }
}

fn serve_run_replays_a_sessions_resume_from_its_store_digit_for_digit(bed: &TestBed) {
    let perpetual = market(Category::Linear);
    let held = [0, 1, 2, 5, 6].map(bar);
    bed.store()
        .upsert_candles(&perpetual, &held)
        .expect("stored bars");
    let served = Served::start(bed);
    let mut session = Session::open(served.address);

    // From bar 1 on: the bars the store holds, and a notice of the two it
    // does not.
    session.say(&subscribe(&perpetual, T + MINUTE));
    for stored in &held[1..] {
        if stored.open_time_ms == T + 5 * MINUTE {
            assert_eq!(
                session.frame(),
                ServerFrame::GapNotice(GapNotice {
                    exchange: "binance".to_string(),
                    category: "linear".to_string(),
                    symbol: "BTCUSDT".to_string(),
                    interval: "1m".to_string(),
                    first_open_ms: T + 3 * MINUTE,
                    last_open_ms: T + 4 * MINUTE,
                    reason: GapReason::NoData,
                })
            );
        }
        let ServerFrame::BarClosed(closed) = session.frame() else {
            panic!("no bar where the store holds one");
        };
        assert_eq!(
            (closed.exchange.as_str(), closed.category.as_str()),
            ("binance", "linear")
        );
        assert_eq!(
            (closed.symbol.as_str(), closed.interval.as_str()),
            ("BTCUSDT", "1m")
        );
        assert_eq!(closed.bar.open_time_ms, stored.open_time_ms);
        assert_eq!(closed.bar.close_time_ms, stored.close_time_ms);
        // By text: a decimal's `==` passes over its scale.
        for (sent, kept) in [
            (closed.bar.open, stored.open),
            (closed.bar.high, stored.high),
            (closed.bar.low, stored.low),
            (closed.bar.close, stored.close),
            (closed.bar.volume, stored.volume),
        ] {
            assert_eq!(sent.to_string(), kept.to_string());
        }
        assert_eq!(closed.bar.trades, stored.trades);
        assert_eq!(closed.ingest_ms, None, "a stored bar's arrival is not kept");
    }

    // The same symbol in another family is another market, which the store
    // holds none of; the session goes on, and answers a ping.
    session.say(&subscribe(&market(Category::Spot), T));
    match session.frame() {
        ServerFrame::Error(body) => {
            assert_eq!(body.code, ErrorCode::NotFound);
            assert_eq!(
                body.message,
                "the server stores no bars of binance spot BTCUSDT 1m"
            );
        }
        other => panic!("no refusal: {other:?}"),
    }
    session.say(r#"{"type":"ping","nonce":7}"#);
    assert!(matches!(session.frame(), ServerFrame::Pong(pong) if pong.nonce == 7));

    // Asked as anything but a WebSocket, the route says what it is.
    let (status, body) = get(served.address, "/stream");
    assert_eq!(status, 400);
    assert!(
        body.contains(r#""code":"invalid_request""#) && body.contains("/stream is a WebSocket"),
        "{body}"
    );
}

on_each_backend!(serve_run_replays_a_sessions_resume_from_its_store_digit_for_digit);
