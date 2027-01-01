//! What the live plane counts of its sessions while the server runs: how
//! many opened, and how many ended, by why. A session is counted as opened
//! once its WebSocket is, before its hello, so one that is refused counts
//! as opened and as ended, `refused`.

use std::sync::atomic::{AtomicU64, Ordering};

/// Why a session ended, as a count names it, in the order they are shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::server) enum Ending {
    /// The client closed the session.
    Left,
    /// The client went away without closing it, or took no more frames.
    Gone,
    /// The session never opened: its hello was refused.
    Refused,
    /// The client said nothing for as long as a session may be silent.
    Idle,
    /// The client did not read as fast as its bars closed.
    SlowConsumer,
    /// The server stopped.
    GoingAway,
    /// The server failed.
    Failed,
}

impl Ending {
    /// Every way a session ends.
    pub(in crate::server) const ALL: [Self; 7] = [
        Self::Left,
        Self::Gone,
        Self::Refused,
        Self::Idle,
        Self::SlowConsumer,
        Self::GoingAway,
        Self::Failed,
    ];

    /// The ending as a metric's label and a log line name it.
    pub(in crate::server) const fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Gone => "gone",
            Self::Refused => "refused",
            Self::Idle => "idle",
            Self::SlowConsumer => "slow_consumer",
            Self::GoingAway => "going_away",
            Self::Failed => "failed",
        }
    }
}

/// The sessions a server saw open and end.
#[derive(Debug, Default)]
pub(in crate::server) struct SessionCounts {
    opened: AtomicU64,
    ended: [AtomicU64; Ending::ALL.len()],
}

impl SessionCounts {
    /// Counts a session whose WebSocket has opened.
    pub(super) fn open(&self) {
        self.opened.fetch_add(1, Ordering::Relaxed);
    }

    /// Counts a session that ended as `ending`.
    pub(super) fn end(&self, ending: Ending) {
        self.ended[ending as usize].fetch_add(1, Ordering::Relaxed);
    }

    /// How many sessions opened since the server started.
    pub(in crate::server) fn opened(&self) -> u64 {
        self.opened.load(Ordering::Relaxed)
    }

    /// How many sessions ended as `ending` since the server started.
    pub(in crate::server) fn ended(&self, ending: Ending) -> u64 {
        self.ended[ending as usize].load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_is_counted_as_it_opens_and_under_why_it_ended() {
        let counts = SessionCounts::default();
        for _ in 0..3 {
            counts.open();
        }
        counts.end(Ending::Left);
        counts.end(Ending::SlowConsumer);
        counts.end(Ending::SlowConsumer);
        assert_eq!(counts.opened(), 3);
        assert_eq!(counts.ended(Ending::Left), 1);
        assert_eq!(counts.ended(Ending::SlowConsumer), 2);
        assert_eq!(counts.ended(Ending::Idle), 0);
    }

    #[test]
    fn every_ending_has_a_name_of_its_own_and_its_own_count() {
        let names: Vec<&str> = Ending::ALL.iter().map(|ending| ending.as_str()).collect();
        assert_eq!(
            names,
            [
                "left",
                "gone",
                "refused",
                "idle",
                "slow_consumer",
                "going_away",
                "failed"
            ]
        );
        // Each is counted where the list has it.
        for (at, ending) in Ending::ALL.into_iter().enumerate() {
            assert_eq!(ending as usize, at);
        }
    }
}
