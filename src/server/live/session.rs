//! One session: the frames its client sends, each answered in turn, the
//! bars of the markets it follows taken from its queue, the pings of a
//! client that says nothing, and its last words, whichever way it ends.
//! `hello` opens it: the client's first frame, and the version agreed.

mod hello;

use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket};
use tokio::sync::mpsc::{self, Receiver, Sender};
use tokio::sync::watch;
use tokio::time::{Instant, MissedTickBehavior};
use tracing::error;

use super::LiveBars;
use super::hub::{BarFrame, Lag, Queued, widen};
use super::subscription::{self, Replay, Subscription, Turn};
use crate::protocol::ErrorBody;
use crate::protocol::stream::{
    ClientFrame, CloseCode, GapReason, Ping, Pong, ServerFrame, Subscribe,
};
use crate::server::refusal::Refusal;
use crate::server::selection::named;

/// How long a client may take to accept one frame before the session gives
/// it up.
const SEND_PATIENCE: Duration = Duration::from_secs(30);

/// How long a session that ends is given for its last words, and for its
/// client's close after them.
const LAST_WORDS: Duration = Duration::from_secs(5);

/// How a session ends.
#[derive(Debug)]
enum End {
    /// The client has gone, or takes no frame: nothing more is sent.
    Gone,
    /// The client closed the session: its close is answered, and nothing
    /// else is sent.
    Left,
    /// The session never opened: an `error` frame, then the close.
    Refused(ErrorBody, CloseCode),
    /// The client said nothing for too long.
    Idle,
    /// The client did not keep up: what it lost, then the close.
    Slow,
    /// The server is stopping.
    Away,
    /// The server failed.
    Failed,
}

/// A session the server holds open.
struct Session {
    socket: WebSocket,
    live: LiveBars,
    subscriptions: Vec<Subscription>,
    /// The bars on their way to the client, and the end the hub fills.
    queue: Receiver<Queued>,
    sender: Sender<Queued>,
    lag: Arc<Lag>,
    /// The nonce of the last ping sent.
    nonce: u32,
}

/// Holds a session on `socket` from its hello to its end.
pub(super) async fn run(socket: WebSocket, live: LiveBars) {
    let (sender, queue) = mpsc::channel(live.limits().queue_frames);
    let mut session = Session {
        socket,
        live,
        subscriptions: Vec::new(),
        queue,
        sender,
        lag: Arc::new(Lag::default()),
        nonce: 0,
    };
    let end = match session.open().await {
        Ok(()) => session.follow().await,
        Err(end) => end,
    };
    session.close(end).await;
}

impl Session {
    /// Answers the client and sends it its bars, until the session ends.
    async fn follow(&mut self) -> End {
        let limits = self.live.limits();
        let idle = Duration::from_millis(limits.idle_timeout_ms.into());
        let mut stopping = self.live.stopping();
        // Both count from when the client was last heard: a client that
        // answers its pings is never taken for gone, however much it is sent.
        let mut ping = tokio::time::interval(Duration::from_millis(limits.ping_interval_ms.into()));
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        ping.reset();
        let unheard = tokio::time::sleep(idle);
        tokio::pin!(unheard);
        loop {
            if self.lag.is_behind() {
                return End::Slow;
            }
            let step = tokio::select! {
                biased;
                () = stopped(&mut stopping) => Err(End::Away),
                () = self.lag.behind() => Err(End::Slow),
                message = self.socket.recv() => match message {
                    Some(Ok(message)) => {
                        let answered = self.hear(message).await;
                        // Heard just now: however long the answer took to
                        // send, a replay's bars among it, that time is not
                        // the client's silence.
                        unheard.as_mut().reset(Instant::now() + idle);
                        ping.reset();
                        answered
                    }
                    None | Some(Err(_)) => Err(End::Gone),
                },
                queued = self.queue.recv() => match queued {
                    Some(queued) => self.deliver(queued).await,
                    // The session holds an end of its own queue.
                    None => Err(End::Failed),
                },
                () = &mut unheard => Err(End::Idle),
                _ = ping.tick() => {
                    self.nonce = self.nonce.wrapping_add(1);
                    let ping = ServerFrame::Ping(Ping { nonce: self.nonce });
                    say(&mut self.socket, &ping).await
                }
            };
            if let Err(end) = step {
                return end;
            }
        }
    }

    /// Answers one message of the client.
    async fn hear(&mut self, message: Message) -> Result<(), End> {
        let text = match message {
            Message::Text(text) => text,
            Message::Binary(_) => return self.refuse(not_text()).await,
            Message::Close(_) => return Err(End::Left),
            // WebSocket's own: the socket answers a ping itself.
            Message::Ping(_) | Message::Pong(_) => return Ok(()),
        };
        match serde_json::from_str::<ClientFrame>(&text) {
            Ok(ClientFrame::Subscribe(asked)) => self.subscribe(asked).await,
            Ok(ClientFrame::Ping(Ping { nonce })) => {
                say(&mut self.socket, &ServerFrame::Pong(Pong { nonce })).await
            }
            // A pong was heard, which is all it is for; a frame of a later
            // revision is ignored.
            Ok(ClientFrame::Pong(_) | ClientFrame::Unrecognized) => Ok(()),
            Ok(ClientFrame::Hello(_)) => {
                let why = "the session is open: a hello is a session's first frame alone";
                self.refuse(Refusal::invalid(why)).await
            }
            Err(why) => {
                let why = format!("the message is not a frame: {why}");
                self.refuse(Refusal::invalid(why)).await
            }
        }
    }

    /// Refuses one frame, after which the session goes on.
    async fn refuse(&mut self, refusal: Refusal) -> Result<(), End> {
        say(&mut self.socket, &ServerFrame::Error(body(refusal))).await
    }

    /// Follows the market a `subscribe` names, and replays what it asks of
    /// the stored bars, or refuses the frame.
    async fn subscribe(&mut self, asked: Subscribe) -> Result<(), End> {
        let limits = self.live.limits();
        let (market, resume) = match subscription::read(&asked) {
            Ok(read) => read,
            Err(refusal) => return self.refuse(refusal).await,
        };
        if self.subscriptions.iter().any(|held| held.market == market) {
            let why = format!("the session follows {} already", named(&market));
            return self.refuse(Refusal::conflict(why)).await;
        }
        let most = usize::try_from(limits.max_subscriptions).unwrap_or(usize::MAX);
        if self.subscriptions.len() >= most {
            let why = format!(
                "the session follows {} markets, as many as this server lets one follow; open \
                 another session for more",
                self.subscriptions.len()
            );
            return self.refuse(Refusal::limit_exceeded(why)).await;
        }
        // Followed before the store is read: a bar that closes meanwhile
        // waits in the queue, and one the store holds as well goes once.
        let hub = self.live.hub();
        let id = hub.follow(&market, self.sender.clone(), Arc::clone(&self.lag));
        let stored = {
            let market = market.clone();
            let max = limits.max_resume_bars;
            self.live
                .store()
                .call(move |store| subscription::replay(store, &market, resume, max))
                .await
        };
        let replay = match stored {
            Ok(replay) => replay,
            Err(refusal) => {
                hub.unfollow(&market, id);
                return self.refuse(refusal).await;
            }
        };
        self.subscriptions
            .push(Subscription::new(id, market, resume));
        self.replay(replay).await
    }

    /// Sends the newest subscription what it starts with.
    async fn replay(&mut self, replay: Replay) -> Result<(), End> {
        let Some(subscription) = self.subscriptions.last_mut() else {
            return Ok(());
        };
        let beyond = replay
            .beyond_open_ms
            .and_then(|last_open_ms| subscription.beyond_resume(last_open_ms));
        if let Some(notice) = beyond {
            say(&mut self.socket, &notice).await?;
        }
        let mut frame: Option<BarFrame> = None;
        for candle in &replay.candles {
            // A replay is long: what ends a session is looked for as it goes.
            if self.lag.is_behind() {
                return Err(End::Slow);
            }
            if self.live.is_stopping() {
                return Err(End::Away);
            }
            match subscription.turn(candle.open_time_ms) {
                Turn::Skip => continue,
                Turn::Send => {}
                Turn::SendAfterGap {
                    first_open_ms,
                    last_open_ms,
                } => {
                    let notice = subscription.gap(first_open_ms, last_open_ms, GapReason::NoData);
                    say(&mut self.socket, &notice).await?;
                }
            }
            // A stored bar's arrival is not kept: it carries no ingest time.
            let frame = match &mut frame {
                Some(frame) => {
                    frame.set(candle, None);
                    frame
                }
                none => none.insert(BarFrame::new(&subscription.market, candle, None)),
            };
            let text = frame.text().map_err(|failure| {
                error!(%failure, "a stored bar's frame cannot be written");
                End::Failed
            })?;
            send(&mut self.socket, Message::Text(text)).await?;
        }
        Ok(())
    }

    /// Sends a bar from the queue, unless the session has it already.
    async fn deliver(&mut self, queued: Queued) -> Result<(), End> {
        // A bar of a subscription the store then refused has no one to go to.
        let Some(subscription) = self
            .subscriptions
            .iter_mut()
            .find(|held| held.id == queued.subscription)
        else {
            return Ok(());
        };
        match subscription.turn(queued.open_time_ms) {
            Turn::Skip => return Ok(()),
            Turn::Send => {}
            Turn::SendAfterGap {
                first_open_ms,
                last_open_ms,
            } => {
                let notice = subscription.gap(first_open_ms, last_open_ms, GapReason::NoData);
                say(&mut self.socket, &notice).await?;
            }
        }
        send(&mut self.socket, Message::Text(queued.frame)).await
    }

    /// Ends the session: its last words, the close that says why, and a
    /// wait for the client's own close.
    async fn close(mut self, end: End) {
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
        let last_words = async {
            for frame in &last {
                say(&mut self.socket, frame).await?;
            }
            let close = CloseFrame {
                code,
                reason: Utf8Bytes::from_static(reason),
            };
            send(&mut self.socket, Message::Close(Some(close))).await?;
            // The client's own close says that it has every frame.
            while let Some(Ok(_)) = self.socket.recv().await {}
            Ok::<(), End>(())
        };
        let _ = tokio::time::timeout(LAST_WORDS, last_words).await;
    }

    /// What a session that fell behind did not get, a notice for each
    /// market: the bars its queue had no room for, and the ones still in
    /// it, which are not sent.
    fn lost(&mut self) -> Vec<ServerFrame> {
        let mut lost = self.lag.take();
        while let Ok(queued) = self.queue.try_recv() {
            widen(&mut lost, queued.subscription, queued.open_time_ms);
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

/// Returns once the server is stopping.
async fn stopped(stopping: &mut watch::Receiver<bool>) {
    // What the wait answers borrows the channel, and is dropped here.
    let _ = stopping.wait_for(|stopping| *stopping).await;
}

/// A message that is no text.
fn not_text() -> Refusal {
    Refusal::invalid("a frame is a text message holding a JSON object")
}

/// A refusal as an `error` frame's body.
fn body(refusal: Refusal) -> ErrorBody {
    ErrorBody {
        code: refusal.code,
        message: refusal.message,
        supported: None,
    }
}

/// Sends one frame.
async fn say(socket: &mut WebSocket, frame: &ServerFrame) -> Result<(), End> {
    let text = serde_json::to_string(frame).map_err(|failure| {
        error!(%failure, "a frame cannot be written");
        End::Failed
    })?;
    send(socket, Message::Text(text.into())).await
}

/// Sends one message, or gives the client up when it does not take it in
/// time.
async fn send(socket: &mut WebSocket, message: Message) -> Result<(), End> {
    match tokio::time::timeout(SEND_PATIENCE, socket.send(message)).await {
        Ok(Ok(())) => Ok(()),
        _ => Err(End::Gone),
    }
}
