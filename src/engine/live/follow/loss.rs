//! Why the stream of a live run's account was lost ([`Loss`]), in the words
//! a warning and the run's account log say it by. An exchange's own words
//! come through its adapter, which takes the API key and the signature out
//! of them.

use std::fmt;

use super::OVERDUE;
use crate::engine::backoff::chain;
use crate::{AccountFeed, ExchangeError, StorageError, StreamEnd, VenueOrderId};

/// Why nothing is pushed to the run any more.
#[derive(Debug)]
pub(super) enum Loss {
    /// The stream ended in the ordinary way.
    Ended(StreamEnd),
    /// It failed or did not open, or what it missed could not be read.
    Exchange(ExchangeError),
    /// The store did not take what it brought.
    Store(StorageError),
    /// It did not bring the fills of an order that executed.
    Silent(VenueOrderId),
}

impl fmt::Display for Loss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ended(end) => end.fmt(f),
            Self::Exchange(ExchangeError::Api { message, .. }) => f.write_str(message),
            Self::Exchange(error) => f.write_str(&chain(error)),
            Self::Store(error) => write!(f, "the store did not take what it brought: {error}"),
            Self::Silent(order_id) => write!(
                f,
                "it brought no fills of order {order_id} within {} s of its execution",
                OVERDUE.as_secs()
            ),
        }
    }
}

impl From<ExchangeError> for Loss {
    fn from(error: ExchangeError) -> Self {
        Self::Exchange(error)
    }
}

impl From<StorageError> for Loss {
    fn from(error: StorageError) -> Self {
        Self::Store(error)
    }
}

impl Loss {
    /// What feeds the run once the stream is lost: its own polls.
    pub(super) fn feed(&self) -> AccountFeed {
        let (kind, code) = match self {
            Self::Exchange(error) => (
                Some(error.kind().as_str().to_string()),
                match error {
                    ExchangeError::Api { code, .. } => *code,
                    _ => None,
                },
            ),
            Self::Ended(_) | Self::Store(_) | Self::Silent(_) => (None, None),
        };
        AccountFeed::Polling {
            reason: self.to_string(),
            kind,
            code,
        }
    }
}
