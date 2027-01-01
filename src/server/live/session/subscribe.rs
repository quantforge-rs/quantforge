//! A `subscribe` answered: the market read, the policy asked whether the
//! session's caller may follow it, the session's own limits, and then the
//! market followed and what it asks of the stored bars taken up to replay.
//! Any of them refuses the frame, and the session goes on.

use std::sync::Arc;

use tokio::time::Instant;
use tracing::info;

use super::{End, Replaying, SEND_PATIENCE, Session, say};
use crate::ports::Access;
use crate::protocol::Limit;
use crate::protocol::stream::Subscribe;
use crate::server::live::subscription::{self, Subscription};
use crate::server::refusal::Refusal;
use crate::server::selection::named;

impl Session {
    /// Follows the market a `subscribe` names, and takes up what it asks of
    /// the stored bars to replay, or refuses the frame.
    pub(super) async fn subscribe(&mut self, asked: Subscribe) -> Result<(), End> {
        let limits = self.live.limits();
        let (market, resume) = match subscription::read(&asked) {
            Ok(read) => read,
            Err(refusal) => return self.refuse(refusal).await,
        };
        // Before the session is told anything of the market, what the
        // server stores of it among it.
        if let Err(refusal) = self.caller.may(Access::Subscribe { market: &market }) {
            return self.refuse(refusal).await;
        }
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
            let most = limits.max_subscriptions.into();
            let refusal = Refusal::limit_exceeded(why, Limit::MAX_SUBSCRIPTIONS, most);
            return self.refuse(refusal).await;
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
        info!(%market, replayed = replay.candles.len(), "a session follows a market");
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
}
