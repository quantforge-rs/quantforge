//! How a session ends: a client that says nothing pinged and then closed as
//! idle, one that falls behind told what it lost and closed, one that
//! closes its own session answered, and every session closed when the
//! server stops.

use std::time::Instant;

use super::*;

/// The open time of the `1m` bar `minutes` after [`T`].
fn at(minutes: i64) -> TimestampMs {
    T + minutes * MINUTE
}

/// How long the sessions of the idle test may be silent.
const IDLE: Duration = Duration::from_millis(1_000);

/// Opens a session and answers each of its pings for half as long again as
/// a session may be silent. Answers the session, and when its client last
/// said something, or `None` where the server closed it meanwhile: which it
/// may only once it has heard nothing for [`IDLE`], as a test that was held
/// up for so long finds.
async fn answering(address: SocketAddr) -> Option<(Client, Instant)> {
    // Before the hello, which is the first the server hears.
    let mut last_said = Instant::now();
    let mut client = Client::open(address).await;
    let opened = Instant::now();
    let mut nonce = None;
    while opened.elapsed() < IDLE * 3 / 2 {
        let text = match client.next().await {
            Message::Text(text) => text,
            Message::Close(_) => {
                assert!(
                    last_said.elapsed() >= IDLE,
                    "closed {:?} after its client's last word",
                    last_said.elapsed()
                );
                return None;
            }
            other => panic!("neither a ping nor a close: {other:?}"),
        };
        let Ok(ServerFrame::Ping(ping)) = serde_json::from_str(&text) else {
            panic!("a session that follows nothing is sent pings alone: {text}");
        };
        // Each ping is the one after the last.
        assert!(nonce.is_none_or(|last| ping.nonce == last + 1));
        nonce = Some(ping.nonce);
        last_said = Instant::now();
        client
            .say(&format!(r#"{{"type":"pong","nonce":{}}}"#, ping.nonce))
            .await;
    }
    Some((client, last_said))
}

// Each wait here is real time, and a test that is not run for a second
// looks to its server like a client that has gone. So the one claim that
// holds whatever the machine does is asserted every time, that no session
// is closed sooner than a second after its client's last word, and a
// session that was held up for longer is opened again.
#[tokio::test]
async fn a_client_that_says_nothing_is_pinged_and_then_closed_as_idle() {
    let bed = Bed::new();
    let limits = LiveLimits {
        ping_interval_ms: 50,
        idle_timeout_ms: 1_000,
        ..LiveLimits::default()
    };
    let (address, live) = stream(&bed, limits).await;
    // One that never says its hello is closed, and never welcomed.
    let mute = tokio::spawn(async move {
        let mut mute = Client::connect(address).await;
        mute.closed().await.0
    });

    // One that answers each ping stays, though it says nothing else and is
    // sent nothing else, for longer than a session may be silent.
    let mut stayed = None;
    for _ in 0..5 {
        stayed = answering(address).await;
        if stayed.is_some() {
            break;
        }
    }
    let (mut answers, last_said) =
        stayed.expect("one session in five that the machine did not hold up for a second");

    // Once it says nothing more it is sent pings alone, and then closed.
    let (code, reason) = loop {
        match answers.next().await {
            Message::Text(text) => {
                assert!(text.starts_with(r#"{"type":"ping","nonce":"#), "{text}");
            }
            Message::Close(Some(close)) => {
                break (
                    CloseCode::from_u16(close.code.into()),
                    close.reason.to_string(),
                );
            }
            other => panic!("neither a ping nor the close: {other:?}"),
        }
    };
    assert_eq!(code, CloseCode::IdleTimeout);
    assert_eq!(code.as_u16(), Some(4003));
    assert_eq!(reason, "the server heard nothing from the client in time");
    // Not before it had been silent for as long as a session may be.
    assert!(last_said.elapsed() >= IDLE);

    let code = within("the close of a client that said nothing", mute)
        .await
        .expect("its task");
    assert_eq!(code, CloseCode::IdleTimeout);
    drop(answers);
    all_closed(&live).await;
}

// One thread: nothing of a session runs while the bars close, as nothing
// does of a client whose bars close faster than it reads them.
#[tokio::test]
async fn a_session_that_falls_behind_is_told_what_it_lost_and_closed_as_a_slow_consumer() {
    let bed = Bed::new();
    let btc = market(Category::Spot);
    let eth = market_of(VENUE, Category::Spot, "ETHUSDT", Interval::M1);
    for stored in [&btc, &eth] {
        bed.store
            .upsert_candles(stored, &[bar(0)])
            .expect("a stored bar");
    }
    let limits = LiveLimits {
        queue_frames: 4,
        ..LiveLimits::default()
    };
    let (address, live) = stream(&bed, limits).await;
    let mut client = Client::open(address).await;
    client.say(&subscribe(&btc, None)).await;
    client.say(&subscribe(&eth, None)).await;
    client.settled().await;

    // While it keeps up it is sent each bar.
    close(&bed, &live, &btc, 1..3);
    assert_eq!(client.bar().await.1.bar.open_time_ms, at(1));
    assert_eq!(client.bar().await.1.bar.open_time_ms, at(2));

    // Twelve bars close at once, of which its queue takes four: the server
    // keeps no more for it, and publishing does not wait.
    for minute in 3..9 {
        close(&bed, &live, &btc, [minute]);
        close(&bed, &live, &eth, [minute]);
    }
    let slow = |symbol: &str, first: i64, last: i64| GapNotice {
        exchange: VENUE.as_str().to_string(),
        category: "spot".to_string(),
        symbol: symbol.to_string(),
        interval: "1m".to_string(),
        first_open_ms: at(first),
        last_open_ms: at(last),
        reason: GapReason::SlowConsumer,
    };
    // No bar more: a notice for each market, from the bar after the last it
    // was sent, the ones that waited in its queue among them, then the
    // close.
    assert_eq!(client.gap().await, slow("BTCUSDT", 3, 8));
    assert_eq!(client.gap().await, slow("ETHUSDT", 3, 8));
    let (code, reason) = client.closed().await;
    assert_eq!(code, CloseCode::SlowConsumer);
    assert_eq!(code.as_u16(), Some(4002));
    assert_eq!(
        reason,
        "the session did not read as fast as its bars closed; resume in a new one"
    );
    all_closed(&live).await;

    // A new session takes the bars up from the notice's first.
    let mut again = Client::open(address).await;
    again.say(&subscribe(&btc, Some(at(3)))).await;
    for minute in 3..9 {
        assert_eq!(again.bar().await.1.bar.open_time_ms, at(minute));
    }
    // And the server goes on handing it bars.
    close(&bed, &live, &btc, [9]);
    assert_eq!(again.bar().await.1.bar.open_time_ms, at(9));
    again.settled().await;
}

// A market's replay has not gone out when another market's bars fill the
// queue: the store's read is held back until they have, so that every bar
// of the replay is still to send as the session ends.
#[tokio::test]
async fn a_replay_that_a_slow_consumer_was_not_sent_is_named_in_its_markets_notice() {
    let bed = Bed::new();
    let btc = market(Category::Spot);
    let eth = market_of(VENUE, Category::Spot, "ETHUSDT", Interval::M1);
    bed.store
        .upsert_candles(&btc, &(0..6).map(bar).collect::<Vec<_>>())
        .expect("stored bars");
    bed.store
        .upsert_candles(&eth, &[bar(0)])
        .expect("a stored bar");
    let (began, begun) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let held = Faulty::stalling(bed.store.within(Duration::from_secs(2)), began, released);
    let history = History::new(served(held), HistoryLimits::default());
    let limits = LiveLimits {
        queue_frames: 4,
        ..LiveLimits::default()
    };
    let live = LiveBars::new(history.store().clone(), limits);
    let address = start_live(history.clone(), idle(&history), live.clone()).await;
    // Waits, off the runtime's thread, until a read of the store has begun.
    let read_began = |begun: std::sync::mpsc::Receiver<()>| async move {
        tokio::task::spawn_blocking(move || {
            begun
                .recv_timeout(Duration::from_secs(10))
                .expect("the store's read began");
            begun
        })
        .await
        .expect("the wait")
    };

    let mut client = Client::open(address).await;
    // ETH from the next bar on: its one read is let go at once.
    client.say(&subscribe(&eth, None)).await;
    let begun = read_began(begun).await;
    release.send(()).expect("the read waits to be let go");
    client.settled().await;
    // BTC from its first bar: the read of its six stored bars is held.
    client.say(&subscribe(&btc, Some(at(0)))).await;
    let _begun = read_began(begun).await;

    // Six bars of ETH close meanwhile, of which the queue takes four.
    close(&bed, &live, &eth, 1..7);
    release.send(()).expect("the read waits to be let go");

    let slow = |symbol: &str, first: i64, last: i64| GapNotice {
        exchange: VENUE.as_str().to_string(),
        category: "spot".to_string(),
        symbol: symbol.to_string(),
        interval: "1m".to_string(),
        first_open_ms: at(first),
        last_open_ms: at(last),
        reason: GapReason::SlowConsumer,
    };
    // No bar of either: ETH's that closed, and every stored bar of BTC that
    // the session asked for and was never sent.
    assert_eq!(client.gap().await, slow("ETHUSDT", 1, 6));
    assert_eq!(client.gap().await, slow("BTCUSDT", 0, 5));
    assert_eq!(client.closed().await.0, CloseCode::SlowConsumer);
}

// A send that waits for its client is given thirty seconds, and a session's
// silence half a second here: the silence ends the session, though a frame
// is on its way. The client's connection holds little, and the replay is
// more than any connection holds, so that the server's sends soon wait.
#[tokio::test]
async fn a_client_that_reads_nothing_more_is_given_up_once_it_has_been_silent_too_long() {
    const BARS: i64 = 30_000;
    let bed = Bed::new();
    let btc = market(Category::Spot);
    bed.store
        .upsert_candles(&btc, &(0..BARS).map(bar).collect::<Vec<_>>())
        .expect("stored bars");
    let limits = LiveLimits {
        max_resume_bars: 30_000,
        idle_timeout_ms: 500,
        ..LiveLimits::default()
    };
    let (address, live) = stream(&bed, limits).await;
    let socket = tokio::net::TcpSocket::new_v4().expect("a socket");
    socket
        .set_recv_buffer_size(4 << 10)
        .expect("a small buffer");
    let connection = socket.connect(address).await.expect("a connection");
    let (mut client, _) =
        tokio_tungstenite::client_async(format!("ws://{address}/stream"), connection)
            .await
            .expect("a WebSocket");
    client
        .send(Message::Text(HELLO.into()))
        .await
        .expect("a hello sent");
    let welcome = within("welcome", client.next())
        .await
        .expect("an open session")
        .expect("a message");
    assert!(matches!(&welcome, Message::Text(text) if text.contains(r#""type":"welcome""#)));

    // Its last word: from here on it neither reads nor says anything.
    let asked = Instant::now();
    client
        .send(Message::Text(subscribe(&btc, Some(at(0))).into()))
        .await
        .expect("a subscribe sent");
    // The session ends after the half second of silence and the five its
    // last words are given, which no one reads: long before a send's
    // thirty seconds are over.
    tokio::time::timeout(Duration::from_secs(20), async {
        while live.sessions() > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the session ends with its client's silence, not with a send's patience");
    assert!(asked.elapsed() >= Duration::from_millis(500));
    drop(client);
}

#[tokio::test]
async fn a_client_that_closes_its_session_has_its_close_answered() {
    let bed = Bed::new();
    let (address, live) = stream(&bed, LiveLimits::default()).await;
    // One that was welcomed, and one that closes before its hello.
    for welcomed in [true, false] {
        let mut client = if welcomed {
            Client::open(address).await
        } else {
            Client::connect(address).await
        };
        client.socket.close(None).await.expect("a close sent");
        // The server's own close, and then the end: no connection cut off.
        let answer = within("answer", client.socket.next())
            .await
            .expect("an answer")
            .expect("a close, not a failure");
        assert!(matches!(answer, Message::Close(_)), "{answer:?}");
        assert!(within("end", client.socket.next()).await.is_none());
    }
    all_closed(&live).await;
}

#[tokio::test]
async fn a_server_that_stops_tells_every_session_that_it_is_going_away() {
    let bed = Bed::new();
    let (address, live) = stream(&bed, LiveLimits::default()).await;
    let mut welcomed = Client::open(address).await;
    // One that has not said its hello yet.
    let mut unopened = Client::connect(address).await;
    within("both sessions", async {
        while live.sessions() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;

    let stopping = {
        let live = live.clone();
        tokio::spawn(async move { live.stop().await })
    };
    for client in [&mut welcomed, &mut unopened] {
        let (code, reason) = client.closed().await;
        assert_eq!(code, CloseCode::GoingAway);
        assert_eq!(code.as_u16(), Some(1001));
        assert_eq!(
            reason,
            "the server is stopping; open a session again once it is back"
        );
    }
    // The stop returns once they have closed, not after its patience.
    let began = Instant::now();
    within("the stop", stopping).await.expect("the stop's task");
    assert!(began.elapsed() < Duration::from_secs(4));
    assert_eq!(live.sessions(), 0);

    // A session that comes in from then on is told the same.
    let mut late = Client::connect(address).await;
    assert_eq!(late.closed().await.0, CloseCode::GoingAway);
}
