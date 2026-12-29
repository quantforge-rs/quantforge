//! The port of an account's private stream (ADR 0002 §11): what a venue
//! pushes of an account as it moves, over a connection its connector keeps
//! up.

use async_trait::async_trait;

use super::FuturesConnector;
use crate::model::futures::{PrivateEvent, StreamHealth};
use crate::ports::ExchangeError;

/// The account's private stream: one connection at a time, kept up by the
/// connector, which one caller reads.
#[async_trait]
pub trait PrivateEventConnector: FuturesConnector {
    /// The next private event, waiting until one arrives. Losing and
    /// restoring the connection are events too; after a restore the caller
    /// reconciles from snapshots before entries resume.
    ///
    /// The connector keeps the stream up itself: it subscribes, renews the
    /// subscription while the venue asks for that, ends a connection
    /// before the venue would and opens the next. Each of those is a loss
    /// and a restoration to its caller, like any other, since whatever
    /// moved between two connections came on neither.
    ///
    /// An event says what the venue said, and nothing is evidence that a
    /// position is flat. Events come as the venue sent them, a duplicate
    /// or a late one among them: a caller tells an order, a fill and a
    /// stop by the venue's own IDs, and an older word from a newer one by
    /// the venue's times.
    ///
    /// An error is of one attempt: a connection that could not be opened,
    /// or something on it that could not be read, which loses the
    /// connection. The next call tries again, no sooner than the connector
    /// lets it, so a caller that asks in a loop never floods its venue.
    /// Dropped before it answers, a call loses no event.
    async fn next_event(&self) -> Result<PrivateEvent, ExchangeError>;

    /// How the stream stands now, without asking the venue anything: its
    /// connection, when something last came on it, and until when its
    /// subscription holds.
    fn health(&self) -> StreamHealth;
}
