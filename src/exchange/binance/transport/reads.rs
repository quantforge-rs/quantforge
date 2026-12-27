//! Monitoring reads, each sent once for everyone who asks at once. Two
//! monitors of one account, or one that polls faster than the account
//! moves, would otherwise spend the weight that an order's reconciliation
//! is kept: a read in the monitoring lane takes the answer to the same
//! request that came while it waited, or at most [`FRESH_MS`] before it
//! asked. No other lane is answered from here, since an entry or a close is
//! decided on what Binance says now.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::Value;
use tokio::sync::OnceCell;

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

/// The answer to a read, and when it came, by the steady clock.
struct Answered {
    at_ms: i64,
    result: Result<Value, ExchangeError>,
}

impl Answered {
    /// Whether it answers who asks at steady time `asked_ms`, after it came:
    /// a success does while it is fresh, and a failure never does.
    fn still_answers(&self, asked_ms: i64) -> bool {
        self.result.is_ok() && asked_ms.saturating_sub(self.at_ms) <= FRESH_MS
    }
}

/// One read: sent by the first who asks for it, or by the next who waits
/// where that one gives up, and answered once for all of them.
type Shared = Arc<OnceCell<Answered>>;

#[derive(Default)]
pub(super) struct SharedReads {
    reads: Mutex<HashMap<Key, Shared>>,
}

/// Prints none of the reads it keeps: their answers are an account's
/// balances, and their keys what its credentials signed.
impl fmt::Debug for SharedReads {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedReads").finish_non_exhaustive()
    }
}

impl SharedReads {
    /// The answer to the read `key` names: the one that others wait for, a
    /// failure included, since asking again at once would meet the same one;
    /// else a success that is still fresh; else what `send` brings.
    pub(super) async fn read(
        &self,
        key: Key,
        pause: &dyn Pause,
        send: impl Future<Output = Result<Value, ExchangeError>>,
    ) -> Result<Value, ExchangeError> {
        let shared = self.join(key, pause.steady_ms());
        let answered = shared
            .get_or_init(|| async {
                let result = send.await;
                Answered {
                    at_ms: pause.steady_ms(),
                    result,
                }
            })
            .await;
        retold(&answered.result)
    }

    /// The read of `key` that whoever asks at steady time `asked_ms` takes
    /// part in, whose answer is then theirs, however soon it comes: the one
    /// that waits for its answer, or whose answer still stands, or else a new
    /// one. The others that nobody waits for, and whose answer stands no
    /// longer, are forgotten.
    fn join(&self, key: Key, asked_ms: i64) -> Shared {
        let mut reads = self.reads.lock().unwrap_or_else(PoisonError::into_inner);
        reads.retain(|_, shared| match shared.get() {
            Some(answered) => answered.still_answers(asked_ms),
            None => Arc::strong_count(shared) > 1,
        });
        reads.entry(key).or_default().clone()
    }
}

/// `result` once more, for each who asked for it. What a transport failure
/// was caused by cannot be copied, so its text stands for it.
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
        /// How many take part in each read that is kept, whether they wait
        /// for its answer or bring it.
        pub(in super::super) fn askers(&self) -> Vec<usize> {
            let reads = self.reads.lock().expect("the reads");
            reads
                .values()
                .map(|shared| Arc::strong_count(shared) - 1)
                .collect()
        }
    }

    fn key(path: &str) -> Key {
        Key {
            product: "usd-m futures",
            path: path.to_string(),
            query: String::new(),
            signer: None,
        }
    }

    /// Asks `reads` for one read, by a clock that stands still. Where it is
    /// sent for this asker, `brought` is its answer.
    async fn ask(reads: &SharedReads, brought: oneshot::Receiver<Answer>) -> Answer {
        let clock = Paused::at(LOCAL_MS);
        let send = async { brought.await.expect("an answer") };
        reads.read(key("balance"), clock.as_ref(), send).await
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
    async fn a_failure_answers_who_asked_before_it_came_and_nobody_after_in_one_millisecond() {
        let reads = SharedReads::default();
        let (bring, brought) = oneshot::channel();
        let mut first = pin!(ask(&reads, brought));
        under_way(first.as_mut()).await;
        let mut waiting = pin!(ask(&reads, at_once(refused("the second"))));
        under_way(waiting.as_mut()).await;
        // This one has joined, and does not wait yet as the answer comes.
        let joined = reads.join(key("balance"), 0);
        bring.send(refused("the first")).expect("who asked first");
        let failure = first.await.expect_err("a failure").to_string();

        // This one asks while two are still to be told of the failure.
        let after = ask(&reads, at_once(Ok("asked again".into()))).await;
        assert_eq!(after.expect("its own answer"), "asked again");
        let shared = waiting.await.expect_err("the same failure");
        assert_eq!(shared.to_string(), failure);
        let told = joined.get().expect("the answer it joined for");
        let shared = retold(&told.result).expect_err("the same failure");
        assert_eq!(shared.to_string(), failure);
    }

    // What came before is the failure of the read before the one given up.
    #[tokio::test]
    async fn a_read_its_asker_gives_up_is_sent_by_the_next_and_forgotten_where_there_is_none() {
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

        let (_bring, brought) = oneshot::channel();
        let clock = Paused::at(LOCAL_MS);
        let send = async { brought.await.expect("an answer") };
        let mut alone = Box::pin(reads.read(key("positions"), clock.as_ref(), send));
        under_way(alone.as_mut()).await;
        assert_eq!(reads.askers().len(), 2);
        drop(alone);
        reads.join(key("balance"), 0);
        assert_eq!(reads.askers(), [0], "a read nobody waits for is kept");
    }
}
