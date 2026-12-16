//! Whether a request that failed is sent again. A request Binance proves it
//! did not process goes again, an order or a cancel included: after a
//! refused timestamp (-1021), once the clock was read again, or else it
//! fails with that refusal; and after a refusal that asks to be retried
//! (-1001, -1008, -1016). Each proves it on a 4xx alone, Binance's refusal:
//! on a 5xx it documents the outcome as unknown. After a 429, a read or a
//! cancel goes again once the pause it asks for has passed, counted from
//! the moment its headers arrived, but an order fails with that refusal, as
//! it did before this transport: a pause of up to a minute can leave stale
//! what its caller decided it on, such as a balance read before it. A read
//! is also sent again after a server error, an unknown-outcome code or a
//! transport failure, since it changes nothing. An order or a cancel whose
//! outcome is unknown never is: it may have been executed, and only looking
//! it up can tell. Nor is a request its caller sends once
//! ([`super::Request::once`]): a cancel that names its order by client
//! order ID alone, since Binance lets that ID name a later order once this
//! one closes. No request goes more than [`MAX_SENDS`] times.

use reqwest::StatusCode;

use super::Effect;
use super::answer::Failure;
use super::budget::MAX_WAIT_MS;
use crate::ExchangeErrorKind;

/// No request is sent more often than this.
pub(super) const MAX_SENDS: u32 = 3;

/// The pause before the second and before the third send of a request
/// that failed for a reason that may pass.
const BACKOFF_MS: [u64; 2] = [500, 1_000];

/// What follows a failed send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Next {
    /// The request fails with the send's error.
    Fail,
    /// The exchange's clock is read again, and the request sent again.
    Resync,
    /// The request is sent again after `after_ms`.
    Resend { after_ms: u64 },
}

/// What follows the `sends`-th send of a request that does `effect`, which
/// failed with `failure`; `resynced` says whether a -1021 already had the
/// clock read again for it.
pub(super) fn decide(effect: Effect, failure: &Failure, sends: u32, resynced: bool) -> Next {
    if sends >= MAX_SENDS {
        return Next::Fail;
    }
    let backoff = usize::try_from(sends)
        .ok()
        .and_then(|sends| sends.checked_sub(1))
        .and_then(|index| BACKOFF_MS.get(index))
        .copied();
    match failure.error.kind() {
        ExchangeErrorKind::ClockSkew if !resynced => Next::Resync,
        ExchangeErrorKind::RateLimited
            if failure.status == Some(StatusCode::TOO_MANY_REQUESTS) && effect != Effect::Order =>
        {
            match failure.retry_after_ms {
                Some(after_ms) if after_ms <= MAX_WAIT_MS.unsigned_abs() => {
                    Next::Resend { after_ms }
                }
                _ => Next::Fail,
            }
        }
        ExchangeErrorKind::Unavailable => {
            backoff.map_or(Next::Fail, |after_ms| Next::Resend { after_ms })
        }
        ExchangeErrorKind::OutcomeUnknown | ExchangeErrorKind::Transport
            if effect == Effect::Read =>
        {
            backoff.map_or(Next::Fail, |after_ms| Next::Resend { after_ms })
        }
        _ => Next::Fail,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExchangeError;

    fn failure(kind: ExchangeErrorKind, status: u16, retry_after_ms: Option<u64>) -> Failure {
        Failure {
            error: ExchangeError::api(kind, None, "failed"),
            status: Some(StatusCode::from_u16(status).expect("status")),
            retry_after_ms,
            answered_ms: None,
        }
    }

    fn transport() -> Failure {
        Failure {
            error: ExchangeError::transport(std::io::Error::other("reset")),
            status: None,
            retry_after_ms: None,
            answered_ms: None,
        }
    }

    const ALL: [Effect; 3] = [Effect::Read, Effect::Order, Effect::Cancel];

    #[test]
    fn a_refused_timestamp_reads_the_clock_again_once_for_any_request() {
        let skew = failure(ExchangeErrorKind::ClockSkew, 400, None);
        for effect in ALL {
            assert_eq!(decide(effect, &skew, 1, false), Next::Resync, "{effect:?}");
            assert_eq!(decide(effect, &skew, 2, true), Next::Fail, "{effect:?}");
        }
    }

    #[test]
    fn a_429_is_waited_out_and_sent_again_for_a_read_or_a_cancel_and_never_for_an_order() {
        let limited = failure(ExchangeErrorKind::RateLimited, 429, Some(3_000));
        for effect in [Effect::Read, Effect::Cancel] {
            assert_eq!(
                decide(effect, &limited, 1, false),
                Next::Resend { after_ms: 3_000 },
                "{effect:?}"
            );
        }
        assert_eq!(decide(Effect::Order, &limited, 1, false), Next::Fail);
    }

    #[test]
    fn a_429_without_a_pause_or_with_one_past_a_minute_fails() {
        for retry_after_ms in [None, Some(60_001)] {
            let limited = failure(ExchangeErrorKind::RateLimited, 429, retry_after_ms);
            assert_eq!(decide(Effect::Read, &limited, 1, false), Next::Fail);
        }
        let limited = failure(ExchangeErrorKind::RateLimited, 429, Some(60_000));
        assert_eq!(
            decide(Effect::Read, &limited, 1, false),
            Next::Resend { after_ms: 60_000 }
        );
    }

    #[test]
    fn a_ban_or_a_firewall_block_is_never_sent_again() {
        for status in [418, 403] {
            let limited = failure(ExchangeErrorKind::RateLimited, status, Some(1_000));
            for effect in ALL {
                assert_eq!(decide(effect, &limited, 1, false), Next::Fail, "{status}");
            }
        }
    }

    #[test]
    fn a_refusal_binance_asks_to_retry_is_sent_again_after_a_backoff_orders_included() {
        let unavailable = failure(ExchangeErrorKind::Unavailable, 400, None);
        for effect in ALL {
            assert_eq!(
                decide(effect, &unavailable, 1, false),
                Next::Resend { after_ms: 500 }
            );
            assert_eq!(
                decide(effect, &unavailable, 2, false),
                Next::Resend { after_ms: 1_000 }
            );
            assert_eq!(decide(effect, &unavailable, 3, false), Next::Fail);
        }
    }

    #[test]
    fn a_read_with_an_unknown_outcome_is_sent_again_but_an_order_or_a_cancel_never_is() {
        for unknown in [
            failure(ExchangeErrorKind::OutcomeUnknown, 500, None),
            failure(ExchangeErrorKind::OutcomeUnknown, 400, None),
            transport(),
        ] {
            assert_eq!(
                decide(Effect::Read, &unknown, 1, false),
                Next::Resend { after_ms: 500 }
            );
            assert_eq!(decide(Effect::Read, &unknown, 3, false), Next::Fail);
            assert_eq!(decide(Effect::Order, &unknown, 1, false), Next::Fail);
            assert_eq!(decide(Effect::Cancel, &unknown, 1, false), Next::Fail);
        }
    }

    #[test]
    fn a_refusal_that_would_be_refused_again_fails_at_once() {
        for kind in [
            ExchangeErrorKind::Unauthorized,
            ExchangeErrorKind::InvalidRequest,
            ExchangeErrorKind::InvalidResponse,
            ExchangeErrorKind::UnknownSymbol,
            ExchangeErrorKind::UnknownOrder,
            ExchangeErrorKind::InsufficientBalance,
            ExchangeErrorKind::RuleViolation,
            ExchangeErrorKind::Rejected,
            ExchangeErrorKind::Other,
        ] {
            for effect in ALL {
                assert_eq!(
                    decide(effect, &failure(kind, 400, None), 1, false),
                    Next::Fail,
                    "{kind} {effect:?}"
                );
            }
        }
    }
}
