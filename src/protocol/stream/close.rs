//! Why the server ended a session: the code of the close that ends it.

/// Why the server ended a session: the status code of the WebSocket close
/// that ends it. A program branches on the code. The reason beside it is
/// for people, and its wording may change at any time.
///
/// The codes the protocol defines lie from 4000 to 4999, the range WebSocket
/// leaves to applications. Two more are WebSocket's own, with the meaning
/// it gives them.
///
/// ```
/// use quantforge::protocol::stream::CloseCode;
///
/// assert_eq!(CloseCode::UnsupportedVersion.as_u16(), Some(4001));
/// assert_eq!(CloseCode::from_u16(4002), CloseCode::SlowConsumer);
/// // A hello whose token the server does not know.
/// assert_eq!(CloseCode::from_u16(4004), CloseCode::Unauthorized);
/// // WebSocket's own code for a server that is going away.
/// assert_eq!(CloseCode::from_u16(1001), CloseCode::GoingAway);
/// // A code from a later revision of the protocol.
/// assert_eq!(CloseCode::from_u16(4999), CloseCode::Unrecognized);
/// assert_eq!(CloseCode::Unrecognized.as_u16(), None);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CloseCode {
    /// The server is stopping: open a session again once it is back. 1001,
    /// WebSocket's own.
    GoingAway,
    /// The server failed, and the session cannot go on. 1011, WebSocket's
    /// own.
    Internal,
    /// The session never opened: the client's first frame was no
    /// [`Hello`](super::Hello) the server can read. An `error` frame with
    /// `invalid_request` comes before the close. 4000.
    InvalidRequest,
    /// The server speaks none of the versions the hello offers. An `error`
    /// frame with `unsupported_version`, and the versions the server does
    /// speak, comes before the close. 4001.
    UnsupportedVersion,
    /// The client did not read as fast as its bars closed, and the server's
    /// queue for the session filled. A [`GapNotice`](super::GapNotice) with
    /// [`GapReason::SlowConsumer`](super::GapReason::SlowConsumer) comes
    /// before the close for each market the session lost bars of. 4002.
    SlowConsumer,
    /// The server heard nothing from the client for
    /// [`SessionLimits::idle_timeout_ms`](super::SessionLimits::idle_timeout_ms).
    /// 4003.
    IdleTimeout,
    /// The session never opened: the server takes a token, and the hello
    /// carries none, or one the server does not know. An `error` frame with
    /// `unauthorized` comes before the close. 4004.
    Unauthorized,
    /// The session never opened: the server knows the hello's token, and
    /// the token may not open a session. An `error` frame with `forbidden`
    /// comes before the close. 4005.
    Forbidden,
    /// A code this build does not know, from a later revision of the
    /// protocol, or one of WebSocket's own that the protocol gives no
    /// meaning. Never sent: it has no number.
    Unrecognized,
}

impl CloseCode {
    /// The status code the server closes with, or `None` for
    /// [`CloseCode::Unrecognized`], which no server sends.
    pub const fn as_u16(self) -> Option<u16> {
        match self {
            Self::GoingAway => Some(1001),
            Self::Internal => Some(1011),
            Self::InvalidRequest => Some(4000),
            Self::UnsupportedVersion => Some(4001),
            Self::SlowConsumer => Some(4002),
            Self::IdleTimeout => Some(4003),
            Self::Unauthorized => Some(4004),
            Self::Forbidden => Some(4005),
            Self::Unrecognized => None,
        }
    }

    /// Reads the status code of a close.
    pub const fn from_u16(code: u16) -> Self {
        match code {
            1001 => Self::GoingAway,
            1011 => Self::Internal,
            4000 => Self::InvalidRequest,
            4001 => Self::UnsupportedVersion,
            4002 => Self::SlowConsumer,
            4003 => Self::IdleTimeout,
            4004 => Self::Unauthorized,
            4005 => Self::Forbidden,
            _ => Self::Unrecognized,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// Every code a server closes with, and its number.
    const CODES: [(CloseCode, u16); 8] = [
        (CloseCode::GoingAway, 1001),
        (CloseCode::Internal, 1011),
        (CloseCode::InvalidRequest, 4000),
        (CloseCode::UnsupportedVersion, 4001),
        (CloseCode::SlowConsumer, 4002),
        (CloseCode::IdleTimeout, 4003),
        (CloseCode::Unauthorized, 4004),
        (CloseCode::Forbidden, 4005),
    ];

    #[test]
    fn every_code_has_one_number_and_reads_back_from_it() {
        for (code, number) in CODES {
            // Exhaustive on purpose: a new code stops this module from
            // compiling until it is added to CODES.
            match code {
                CloseCode::GoingAway
                | CloseCode::Internal
                | CloseCode::InvalidRequest
                | CloseCode::UnsupportedVersion
                | CloseCode::SlowConsumer
                | CloseCode::IdleTimeout
                | CloseCode::Unauthorized
                | CloseCode::Forbidden
                | CloseCode::Unrecognized => {}
            }
            assert_eq!(code.as_u16(), Some(number), "{code:?}");
            assert_eq!(CloseCode::from_u16(number), code, "{number}");
        }
        let numbers: HashSet<u16> = CODES.iter().map(|(_, number)| *number).collect();
        assert_eq!(numbers.len(), CODES.len());
    }

    // WebSocket keeps the codes below 4000 for itself and its extensions.
    #[test]
    fn the_protocols_own_codes_lie_in_the_range_left_to_applications() {
        for (code, number) in CODES {
            let websockets_own = matches!(code, CloseCode::GoingAway | CloseCode::Internal);
            assert_eq!(
                (4000..5000).contains(&number),
                !websockets_own,
                "{code:?} is {number}"
            );
        }
    }

    #[test]
    fn a_number_this_build_does_not_know_is_unrecognized_and_never_sent() {
        let known: HashSet<u16> = CODES.iter().map(|(_, number)| *number).collect();
        for number in (0..=u16::MAX).filter(|number| !known.contains(number)) {
            assert_eq!(CloseCode::from_u16(number), CloseCode::Unrecognized);
        }
        assert_eq!(CloseCode::Unrecognized.as_u16(), None);
    }
}
