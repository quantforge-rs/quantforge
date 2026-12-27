//! Monitoring reads, each sent once for everyone who asks at once. Two
//! monitors of one account, or one that polls faster than the account
//! moves, would otherwise spend the weight that an order's reconciliation
//! is kept: a read in the monitoring lane takes the answer to the same
//! request that came while it waited, or at most [`FRESH_MS`] before it
//! asked. No other lane is answered from here, since an entry or a close is
//! decided on what Binance says now.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::Value;

use super::answer::chain;
use super::clock::Pause;
use crate::ExchangeError;
use crate::model::KeyFingerprint;

/// How old an answer may be, when a monitoring read asks, to answer it.
pub(super) const FRESH_MS: i64 = 1_000;

/// What makes two reads the same request: the product, the path and the
/// parameters, and the API key that signs, where one does.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Key {
    pub(super) product: &'static str,
    pub(super) path: String,
    pub(super) query: String,
    pub(super) signer: Option<KeyFingerprint>,
}

/// The latest answer to a read, and when it came, by the steady clock.
#[derive(Debug)]
struct Answered {
    at_ms: i64,
    result: Result<Value, ExchangeError>,
}

impl Answered {
    fn is_fresh(&self, steady_ms: i64) -> bool {
        steady_ms.saturating_sub(self.at_ms) <= FRESH_MS
    }
}

/// Locked while its read is out, so that whoever asks meanwhile waits for
/// the answer.
type Slot = Arc<tokio::sync::Mutex<Option<Answered>>>;

#[derive(Debug, Default)]
pub(super) struct SharedReads {
    slots: Mutex<HashMap<Key, Slot>>,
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
        let mut latest = slot.lock().await;
        if let Some(answered) = latest.as_ref() {
            let came_meanwhile = answered.at_ms > asked_ms;
            if came_meanwhile || (answered.result.is_ok() && answered.is_fresh(asked_ms)) {
                return retold(&answered.result);
            }
        }
        let result = send.await;
        *latest = Some(Answered {
            at_ms: pause.steady_ms(),
            result: retold(&result),
        });
        result
    }

    /// The slot of `key`. The others that nobody waits on, and whose answer
    /// is no longer fresh at `steady_ms`, are forgotten.
    fn slot(&self, key: Key, steady_ms: i64) -> Slot {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        slots.retain(|_, slot| {
            Arc::strong_count(slot) > 1
                || slot.try_lock().is_ok_and(|latest| {
                    latest
                        .as_ref()
                        .is_some_and(|answered| answered.is_fresh(steady_ms))
                })
        });
        slots.entry(key).or_default().clone()
    }

    /// How many hold each read that is kept, whether they wait for its
    /// answer or bring it.
    #[cfg(test)]
    pub(super) fn askers(&self) -> Vec<usize> {
        let slots = self.slots.lock().expect("the slots");
        slots
            .values()
            .map(|slot| Arc::strong_count(slot) - 1)
            .collect()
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
