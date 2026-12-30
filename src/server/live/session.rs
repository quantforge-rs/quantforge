//! One session: the frames its client sends, each answered in turn, the
//! bars of the markets it follows taken from its queue, the pings of a
//! client that says nothing, and its last words, whichever way it ends.
//! `hello` opens it, the client's first frame and the version agreed, and
//! `ending` closes it.
//!
//! A session does one thing at a time, and looks at its client between any
//! two: a replay goes out a bar at a time, so that however long it is the
//! client is heard, pinged when it says nothing, and given up in time. The
//! one wait that is not the client's, for the store to answer a subscribe,
//! pings the client as well.

mod ending;
mod hello;

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;
use std::vec::IntoIter;

use axum::extract::ws::{Message, WebSocket};
use tokio::sync::mpsc::{self, Receiver, Sender};
use tokio::sync::watch;
use tokio::time::{Instant, Interval, MissedTickBehavior};
use tracing::error;

use super::LiveBars;
use super::hub::{BarFrame, Lag, Queued};
use super::subscription::{self, Subscription, Turn};
use crate::model::Candle;
use crate::protocol::ErrorBody;
use crate::protocol::stream::{
    ClientFrame, CloseCode, GapReason, Ping, Pong, ServerFrame, Subscribe,
};
use crate::server::refusal::Refusal;
use crate::server::selection::named;

/// How long a client may take to accept one frame before the session gives
/// it up.
const SEND_PATIENCE: Duration = Duration::from_secs(30);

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

/// The stored bars a subscription starts with, on their way to the client.
struct Replaying {
    subscription: u64,
    candles: IntoIter<Candle>,
    /// The market's frame, from the first of the bars on.
    frame: Option<BarFrame>,
}

/// A session the server holds open.
struct Session {
    socket: WebSocket,
    live: LiveBars,
    subscriptions: Vec<Subscription>,
    /// The replays still to send, the first asked for first. Nothing is
    /// taken from the queue meanwhile: a market's stored bars go before the
    /// ones that close after them.
    replays: VecDeque<Replaying>,
    /// The bars on their way to the client, and the end the hub fills.
    queue: Receiver<Queued>,
    sender: Sender<Queued>,
    lag: Arc<Lag>,
    /// When the client will have been silent for as long as a session may
    /// be: the session then ends, whatever it is doing.
    silent_at: Instant,
    /// Ticks once the client has not been heard for as long as a ping
    /// waits, and at that pace from then on.
    ping: Interval,
    /// The nonce of the last ping sent.
    nonce: u32,
}

/// Holds a session on `socket` from its hello to its end.
pub(super) async fn run(socket: WebSocket, live: LiveBars) {
    let limits = live.limits();
    let (sender, queue) = mpsc::channel(limits.queue_frames);
    let mut ping = tokio::time::interval(Duration::from_millis(limits.ping_interval_ms.into()));
    ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut session = Session {
        socket,
        live,
        subscriptions: Vec::new(),
        replays: VecDeque::new(),
        queue,
        sender,
        lag: Arc::new(Lag::default()),
        silent_at: Instant::now() + Duration::from_millis(limits.idle_timeout_ms.into()),
        ping,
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
        // Both clocks count from when the client was last heard: a client
        // that answers its pings is never taken for gone, however much it
        // is sent.
        self.ping.reset();
        self.silent_at = Instant::now() + idle;
        loop {
            if self.lag.is_behind() {
                return End::Slow;
            }
            let replaying = !self.replays.is_empty();
            // In this order: what ends the session, then the client, then
            // the two clocks, and only then a bar, so that no number of
            // bars keeps the client from being heard or pinged.
            let step = tokio::select! {
                biased;
                () = stopped(&mut stopping) => Err(End::Away),
                () = self.lag.behind() => Err(End::Slow),
                message = self.socket.recv() => match message {
                    Some(Ok(message)) => {
                        // Heard now, whatever the answer takes.
                        self.silent_at = Instant::now() + idle;
                        self.ping.reset();
                        self.hear(message).await
                    }
                    None | Some(Err(_)) => Err(End::Gone),
                },
                () = tokio::time::sleep_until(self.silent_at) => Err(End::Idle),
                _ = self.ping.tick() => self.ping(self.silent_at).await,
                () = std::future::ready(()), if replaying => self.replay().await,
                queued = self.queue.recv(), if !replaying => match queued {
                    Some(queued) => self.deliver(queued).await,
                    // The session holds an end of its own queue.
                    None => Err(End::Failed),
                },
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
                say(
                    &mut self.socket,
                    self.silent_at,
                    &ServerFrame::Pong(Pong { nonce }),
                )
                .await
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

    /// Pings the client, with the nonce after the last, as [`send`] sends
    /// a message.
    async fn ping(&mut self, silent_at: Instant) -> Result<(), End> {
        self.nonce = self.nonce.wrapping_add(1);
        let ping = ServerFrame::Ping(Ping { nonce: self.nonce });
        say(&mut self.socket, silent_at, &ping).await
    }

    /// Refuses one frame, after which the session goes on.
    async fn refuse(&mut self, refusal: Refusal) -> Result<(), End> {
        say(
            &mut self.socket,
            self.silent_at,
            &ServerFrame::Error(body(refusal)),
        )
        .await
    }

    /// Follows the market a `subscribe` names, and takes up what it asks of
    /// the stored bars to replay, or refuses the frame.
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
        let (queue, lag) = (self.sender.clone(), Arc::clone(&self.lag));
        let id = self.live.hub().follow(&market, queue, lag);
        let read = {
            let (store, market) = (self.live.store().clone(), market.clone());
            let max = limits.max_resume_bars;
            async move {
                store
                    .call(move |store| subscription::replay(store, &market, resume, max))
                    .await
            }
        };
        tokio::pin!(read);
        // The store takes the time its calls are given, which is not the
        // client's: the client is pinged meanwhile as it would be, and what
        // it answers is read before it is taken for gone. Its silence is
        // not counted through a wait in which it cannot be heard.
        let stored = loop {
            tokio::select! {
                biased;
                stored = &mut read => break stored,
                _ = self.ping.tick() => self.ping(Instant::now() + SEND_PATIENCE).await?,
            }
        };
        let replay = match stored {
            Ok(replay) => replay,
            Err(refusal) => {
                self.live.hub().unfollow(&market, id);
                return self.refuse(refusal).await;
            }
        };
        let mut subscription = Subscription::new(id, market, resume);
        let beyond = replay
            .beyond_open_ms
            .and_then(|last_open_ms| subscription.beyond_resume(last_open_ms));
        self.subscriptions.push(subscription);
        if !replay.candles.is_empty() {
            self.replays.push_back(Replaying {
                subscription: id,
                candles: replay.candles.into_iter(),
                frame: None,
            });
        }
        match beyond {
            Some(notice) => say(&mut self.socket, self.silent_at, &notice).await,
            None => Ok(()),
        }
    }

    /// Sends the next stored bar of the replay that is under way.
    async fn replay(&mut self) -> Result<(), End> {
        let Some(replaying) = self.replays.front_mut() else {
            return Ok(());
        };
        let subscription = self
            .subscriptions
            .iter_mut()
            .find(|held| held.id == replaying.subscription);
        let (Some(subscription), Some(candle)) = (subscription, replaying.candles.next()) else {
            self.replays.pop_front();
            return Ok(());
        };
        match subscription.turn(candle.open_time_ms) {
            Turn::Skip => return Ok(()),
            Turn::Send => {}
            Turn::SendAfterGap {
                first_open_ms,
                last_open_ms,
            } => {
                let notice = subscription.gap(first_open_ms, last_open_ms, GapReason::NoData);
                say(&mut self.socket, self.silent_at, &notice).await?;
            }
        }
        // A stored bar's arrival is not kept: it carries no ingest time.
        let frame = match &mut replaying.frame {
            Some(frame) => {
                frame.set(&candle, None);
                frame
            }
            none => none.insert(BarFrame::new(&subscription.market, &candle, None)),
        };
        let text = frame.text().map_err(|failure| {
            error!(%failure, "a stored bar's frame cannot be written");
            End::Failed
        })?;
        send(&mut self.socket, self.silent_at, Message::Text(text)).await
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
                say(&mut self.socket, self.silent_at, &notice).await?;
            }
        }
        send(
            &mut self.socket,
            self.silent_at,
            Message::Text(queued.frame),
        )
        .await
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

/// Sends one frame, as [`send`] sends a message.
async fn say(socket: &mut WebSocket, silent_at: Instant, frame: &ServerFrame) -> Result<(), End> {
    let text = serde_json::to_string(frame).map_err(|failure| {
        error!(%failure, "a frame cannot be written");
        End::Failed
    })?;
    send(socket, silent_at, Message::Text(text.into())).await
}

/// Sends one message, or gives the client up: when it does not take the
/// message in time, and at `silent_at`, when it has said nothing for as
/// long as a session may be silent, though a message is on its way to it.
async fn send(socket: &mut WebSocket, silent_at: Instant, message: Message) -> Result<(), End> {
    let patience = Instant::now() + SEND_PATIENCE;
    match tokio::time::timeout_at(patience.min(silent_at), socket.send(message)).await {
        Ok(Ok(())) => Ok(()),
        Err(_) if silent_at <= patience => Err(End::Idle),
        _ => Err(End::Gone),
    }
}
