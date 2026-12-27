//! Monitoring reads, each sent once for everyone who asks at once. Two
//! monitors of one account, or one that polls faster than the account
//! moves, would otherwise spend the weight that an order's reconciliation
//! is kept: a read in the monitoring lane takes the answer to the same
//! request that came while it waited, or at most [`FRESH_MS`] before it
//! asked. No other lane is answered from here, since an entry or a close is
//! decided on what Binance says now.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::Value;

use super::answer::chain;
use super::clock::Pause;
use crate::ExchangeError;

/// How old an answer may be, when a monitoring read asks, to answer it.
pub(super) const FRESH_MS: i64 = 1_000;

/// What makes two reads the same request: the product, the path and the
/// parameters, and the credentials that sign, where any do. Their API key
/// signed with their secret stands for them: beside another secret the same
/// key is another signer, whom Binance refuses.
#[derive(PartialEq, Eq, Hash)]
pub(super) struct Key {
    pub(super) product: &'static str,
    pub(super) path: String,
    pub(super) query: String,
    pub(super) signer: Option<String>,
}

/// The latest answer to a read, and when it came, by the steady clock.
struct Answered {
    at_ms: i64,
    result: Result<Value, ExchangeError>,
}

impl Answered {
    fn is_fresh(&self, steady_ms: i64) -> bool {
        steady_ms.saturating_sub(self.at_ms) <= FRESH_MS
    }
}

/// One read that is kept.
#[derive(Default)]
struct Slot {
    /// Locked while the read is out, so that whoever asks meanwhile waits
    /// for the answer.
    latest: tokio::sync::Mutex<Option<Answered>>,
    /// How many answers came: whoever waited tells by it whether one came
    /// meanwhile, as a clock cannot of two moments in one millisecond.
    answers: AtomicU64,
}

#[derive(Default)]
pub(super) struct SharedReads {
    slots: Mutex<HashMap<Key, Arc<Slot>>>,
}

/// Prints none of the reads it keeps: their answers are an account's
/// balances, and their keys what its credentials signed.
impl fmt::Debug for SharedReads {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedReads").finish_non_exhaustive()
    }
}

impl SharedReads {
    /// The answer to the read `key` names: the one that came while this
    /// waited for it, a failure included, since asking again at once would
    /// meet the same one; else a success that is still fresh; else what
    /// `send` brings.
    pub(super) async fn read(
        &self,
        key: Key,
        pause: &dyn Pause,
        send: impl Future<Output = Result<Value, ExchangeError>>,
    ) -> Result<Value, ExchangeError> {
        let asked_ms = pause.steady_ms();
        let slot = self.slot(key, asked_ms);
        let answers = slot.answers.load(Ordering::Acquire);
        let mut latest = slot.latest.lock().await;
        if let Some(answered) = latest.as_ref() {
            let came_meanwhile = slot.answers.load(Ordering::Acquire) != answers;
            if came_meanwhile || (answered.result.is_ok() && answered.is_fresh(asked_ms)) {
                return retold(&answered.result);
            }
        }
        let result = send.await;
        *latest = Some(Answered {
            at_ms: pause.steady_ms(),
            result: retold(&result),
        });
        slot.answers.fetch_add(1, Ordering::Release);
        result
    }

    /// The slot of `key`. The others that nobody waits on, and whose answer
    /// is no longer fresh at `steady_ms`, are forgotten.
    fn slot(&self, key: Key, steady_ms: i64) -> Arc<Slot> {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        slots.retain(|_, slot| {
            Arc::strong_count(slot) > 1
                || slot.latest.try_lock().is_ok_and(|latest| {
                    latest
                        .as_ref()
                        .is_some_and(|answered| answered.is_fresh(steady_ms))
                })
        });
        slots.entry(key).or_default().clone()
    }
}

/// `result` once more, for another who waited for it. What a transport
/// failure was caused by cannot be copied, so its text stands for it.
fn retold(result: &Result<Value, ExchangeError>) -> Result<Value, ExchangeError> {
    let err = match result {
        Ok(value) => return Ok(value.clone()),
        Err(err) => err,
    };
    Err(match err {
        ExchangeError::Transport(cause) => {
            ExchangeError::transport(std::io::Error::other(chain(cause.as_ref())))
        }
        ExchangeError::Api {
            kind,
            code,
            message,
        } => ExchangeError::api(*kind, *code, message.clone()),
        ExchangeError::MissingCredentials => ExchangeError::MissingCredentials,
        ExchangeError::InvalidResponse { message } => ExchangeError::InvalidResponse {
            message: message.clone(),
        },
        ExchangeError::InvalidRequest { message } => ExchangeError::InvalidRequest {
            message: message.clone(),
        },
    })
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::pin::{Pin, pin};
    use std::task::Poll;

    use tokio::sync::oneshot;

    use super::super::tests::{LOCAL_MS, Paused};
    use super::*;
    use crate::ExchangeErrorKind;

    type Answer = Result<Value, ExchangeError>;

    impl SharedReads {
        /// How many hold each read that is kept, whether they wait for its
        /// answer or bring it.
        pub(in super::super) fn askers(&self) -> Vec<usize> {
            let slots = self.slots.lock().expect("the slots");
            slots
                .values()
                .map(|slot| Arc::strong_count(slot) - 1)
                .collect()
        }
    }

    /// Asks `reads` for the one read of these tests, whose clock stands
    /// still. Where it is sent for this asker, `brought` is its answer.
    async fn ask(reads: &SharedReads, brought: oneshot::Receiver<Answer>) -> Answer {
        let key = Key {
            product: "usd-m futures",
            path: "fapi/v3/balance".to_string(),
            query: String::new(),
            signer: None,
        };
        let clock = Paused::at(LOCAL_MS);
        let send = async { brought.await.expect("an answer") };
        reads.read(key, clock.as_ref(), send).await
    }

    /// `answer`, brought at once.
    fn at_once(answer: Answer) -> oneshot::Receiver<Answer> {
        let (bring, brought) = oneshot::channel();
        bring.send(answer).expect("who asks");
        brought
    }

    fn refused(why: &str) -> Answer {
        Err(ExchangeError::api(ExchangeErrorKind::Rejected, None, why))
    }

    /// Runs `asked` as far as it gets, which is not to an answer.
    async fn under_way(mut asked: Pin<&mut impl Future>) {
        poll_fn(|cx| {
            assert!(asked.as_mut().poll(cx).is_pending(), "it is answered");
            Poll::Ready(())
        })
        .await;
    }

    #[tokio::test]
    async fn a_failure_is_shared_by_who_asked_before_it_came_and_not_after_in_one_millisecond() {
        let reads = SharedReads::default();
        let (bring, brought) = oneshot::channel();
        let mut first = pin!(ask(&reads, brought));
        under_way(first.as_mut()).await;
        let mut waiting = pin!(ask(&reads, at_once(refused("the second"))));
        under_way(waiting.as_mut()).await;
        bring.send(refused("the first")).expect("who asked first");
        let failure = first.await.expect_err("a failure").to_string();

        // This one asks while another is still to be told of the failure.
        let mut after = pin!(ask(&reads, at_once(Ok("asked again".into()))));
        under_way(after.as_mut()).await;
        let shared = waiting.await.expect_err("the same failure");
        assert_eq!(shared.to_string(), failure);
        assert_eq!(after.await.expect("its own answer"), "asked again");
    }

    // What is kept is the failure of the read before the one given up.
    #[tokio::test]
    async fn a_read_its_asker_gives_up_is_sent_by_the_next_who_is_told_of_no_older_failure() {
        let reads = SharedReads::default();
        ask(&reads, at_once(refused("an older read")))
            .await
            .expect_err("a failure");
        let (_bring, brought) = oneshot::channel();
        let mut given_up = Box::pin(ask(&reads, brought));
        under_way(given_up.as_mut()).await;
        let mut next = pin!(ask(&reads, at_once(Ok("sent again".into()))));
        under_way(next.as_mut()).await;
        drop(given_up);
        assert_eq!(next.await.expect("its own answer"), "sent again");
    }
}
