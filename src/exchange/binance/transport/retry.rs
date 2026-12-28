//! Whether a request that failed is sent again. A request Binance proves it
//! did not process goes again, an order or a cancel included: after a
//! refused timestamp (-1021), once the clock was read again, or else it
//! fails with that refusal; and after a refusal that asks to be retried
//! (-1001, -1008, -1016). Each proves it on a 4xx alone, Binance's refusal:
//! on a 5xx it documents the outcome as unknown. After a 429, a read or a
//! cancel goes again once the pause it asks for has passed, counted from
//! the moment its headers arrived, but an order fails with that refusal, as
//! it did before this transport: a pause of up to a minute can leave stale
//! what its caller decided it on, such as a balance read before it. So does
//! a setting change, which is decided on a position read to be flat, and
//! which the backoff before a retry leaves stale as well: it goes again
//! for its timestamp alone, and after a refusal that asks to be retried its
//! caller reads the position again before it asks again. A read is also
//! sent again after a server error, an unknown-outcome code or a transport
//! failure, since it changes nothing. An order, a cancel or a setting
//! change whose outcome is unknown never is: it may have been carried out,
//! and only reading back can tell. Nor is a request its caller sends once
//! ([`super::Request::once`]): a cancel that names its order by client
//! order ID alone, since Binance lets that ID name a later order once this
//! one closes. No request goes more than [`MAX_SENDS`] times.
//!
//! On a futures product less goes again. Only a read waits out a 429, one
//! that names no pause included, since the budget then holds the read until
//! the window it spent ends ([`super::budget::Budget::hold_spent`]). And an
//! entry goes again only for its timestamp: after any other refusal the
//! prices and the age it was admitted on are its caller's to check again.

use reqwest::StatusCode;

use super::Effect;
use super::answer::Failure;
use super::budget::MAX_WAIT_MS;
use super::request::Turn;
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

/// What follows the `sends`-th send of a request of `turn`, which failed
/// with `failure`; `resynced` says whether a -1021 already had the clock
/// read again for it.
pub(super) fn decide(turn: Turn, failure: &Failure, sends: u32, resynced: bool) -> Next {
    if sends >= MAX_SENDS {
        return Next::Fail;
    }
    let effect = turn.effect;
    let backoff = usize::try_from(sends)
        .ok()
        .and_then(|sends| sends.checked_sub(1))
        .and_then(|index| BACKOFF_MS.get(index))
        .copied();
    match failure.error.kind() {
        ExchangeErrorKind::ClockSkew if !resynced => Next::Resync,
        ExchangeErrorKind::RateLimited
            if failure.status == Some(StatusCode::TOO_MANY_REQUESTS)
                && !matches!(effect, Effect::Order | Effect::Setting)
                && turn.may_wait() =>
        {
            match failure.retry_after_ms {
                Some(after_ms) if after_ms <= MAX_WAIT_MS.unsigned_abs() => {
                    Next::Resend { after_ms }
                }
                // Held by the budget until the window it spent ends.
                None if turn.futures => Next::Resend { after_ms: 0 },
                _ => Next::Fail,
            }
        }
        // What an entry or a setting change was decided on is its caller's
        // to read again before it asks again.
        ExchangeErrorKind::Unavailable if !turn.is_entry() && effect != Effect::Setting => {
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
    use crate::exchange::Lane;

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

    const ALL: [Effect; 4] = [Effect::Read, Effect::Order, Effect::Cancel, Effect::Setting];

    fn spot(effect: Effect) -> Turn {
        Turn {
            effect,
            lane: Lane::Ordinary,
            futures: false,
        }
    }

    fn futures(effect: Effect, lane: Lane) -> Turn {
        Turn {
            effect,
            lane,
            futures: true,
        }
    }

    #[test]
    fn a_refused_timestamp_reads_the_clock_again_once_for_any_request() {
        let skew = failure(ExchangeErrorKind::ClockSkew, 400, None);
        for effect in ALL {
            assert_eq!(
                decide(spot(effect), &skew, 1, false),
                Next::Resync,
                "{effect:?}"
            );
            assert_eq!(
                decide(spot(effect), &skew, 2, true),
                Next::Fail,
                "{effect:?}"
            );
        }
    }

    #[test]
    fn a_429_is_waited_out_and_sent_again_for_a_read_or_a_cancel_and_never_for_an_order() {
        let limited = failure(ExchangeErrorKind::RateLimited, 429, Some(3_000));
        for effect in [Effect::Read, Effect::Cancel] {
            assert_eq!(
                decide(spot(effect), &limited, 1, false),
                Next::Resend { after_ms: 3_000 },
                "{effect:?}"
            );
        }
        // Each was decided on what a pause leaves stale.
        for effect in [Effect::Order, Effect::Setting] {
            assert_eq!(
                decide(spot(effect), &limited, 1, false),
                Next::Fail,
                "{effect:?}"
            );
        }
    }

    #[test]
    fn a_429_without_a_pause_or_with_one_past_a_minute_fails() {
        for retry_after_ms in [None, Some(60_001)] {
            let limited = failure(ExchangeErrorKind::RateLimited, 429, retry_after_ms);
            assert_eq!(decide(spot(Effect::Read), &limited, 1, false), Next::Fail);
        }
        let limited = failure(ExchangeErrorKind::RateLimited, 429, Some(60_000));
        assert_eq!(
            decide(spot(Effect::Read), &limited, 1, false),
            Next::Resend { after_ms: 60_000 }
        );
    }

    #[test]
    fn a_ban_or_a_firewall_block_is_never_sent_again() {
        for status in [418, 403] {
            let limited = failure(ExchangeErrorKind::RateLimited, status, Some(1_000));
            for effect in ALL {
                assert_eq!(
                    decide(spot(effect), &limited, 1, false),
                    Next::Fail,
                    "{status}"
                );
            }
        }
    }

    #[test]
    fn a_refusal_binance_asks_to_retry_is_sent_again_after_a_backoff_orders_included() {
        let unavailable = failure(ExchangeErrorKind::Unavailable, 400, None);
        for effect in [Effect::Read, Effect::Order, Effect::Cancel] {
            assert_eq!(
                decide(spot(effect), &unavailable, 1, false),
                Next::Resend { after_ms: 500 }
            );
            assert_eq!(
                decide(spot(effect), &unavailable, 2, false),
                Next::Resend { after_ms: 1_000 }
            );
            assert_eq!(decide(spot(effect), &unavailable, 3, false), Next::Fail);
        }
    }

    // It was decided on a position read to be flat, which a backoff leaves
    // as stale as the pause of a 429 does.
    #[test]
    fn a_setting_change_goes_again_for_its_timestamp_alone_and_never_after_a_backoff() {
        let skew = failure(ExchangeErrorKind::ClockSkew, 400, None);
        for status in [400, 503] {
            let unavailable = failure(ExchangeErrorKind::Unavailable, status, None);
            for lane in [Lane::Monitoring, Lane::Ordinary, Lane::Protective] {
                for turn in [spot(Effect::Setting), futures(Effect::Setting, lane)] {
                    assert_eq!(decide(turn, &unavailable, 1, false), Next::Fail, "{turn:?}");
                    assert_eq!(decide(turn, &skew, 1, false), Next::Resync, "{turn:?}");
                    assert_eq!(decide(turn, &skew, 2, true), Next::Fail, "{turn:?}");
                }
            }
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
                decide(spot(Effect::Read), &unknown, 1, false),
                Next::Resend { after_ms: 500 }
            );
            assert_eq!(decide(spot(Effect::Read), &unknown, 3, false), Next::Fail);
            for effect in [Effect::Order, Effect::Cancel, Effect::Setting] {
                assert_eq!(
                    decide(spot(effect), &unknown, 1, false),
                    Next::Fail,
                    "{effect:?}"
                );
            }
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
                    decide(spot(effect), &failure(kind, 400, None), 1, false),
                    Next::Fail,
                    "{kind} {effect:?}"
                );
            }
        }
    }
    // An entry's prices and age were checked before its first send. An order
    // that protects a position and a cancel hold whenever they arrive.
    #[test]
    fn a_futures_entry_goes_again_for_its_timestamp_alone_and_a_protective_order_as_spots_does() {
        let unavailable = failure(ExchangeErrorKind::Unavailable, 503, None);
        let skew = failure(ExchangeErrorKind::ClockSkew, 400, None);
        for lane in [Lane::Ordinary, Lane::Monitoring] {
            let entry = futures(Effect::Order, lane);
            assert_eq!(decide(entry, &unavailable, 1, false), Next::Fail);
            assert_eq!(decide(entry, &skew, 1, false), Next::Resync);
        }
        for again in [
            futures(Effect::Order, Lane::Protective),
            futures(Effect::Cancel, Lane::Ordinary),
            futures(Effect::Read, Lane::Ordinary),
        ] {
            assert_eq!(
                decide(again, &unavailable, 1, false),
                Next::Resend { after_ms: 500 },
                "{again:?}"
            );
        }
    }

    #[test]
    fn on_futures_a_429_is_waited_out_by_a_read_alone_whether_or_not_it_names_a_pause() {
        let stated = failure(ExchangeErrorKind::RateLimited, 429, Some(3_000));
        let unstated = failure(ExchangeErrorKind::RateLimited, 429, None);
        for lane in [Lane::Monitoring, Lane::Ordinary, Lane::Protective] {
            let read = futures(Effect::Read, lane);
            assert_eq!(
                decide(read, &stated, 1, false),
                Next::Resend { after_ms: 3_000 }
            );
            // The budget holds it until the window it spent ends.
            assert_eq!(
                decide(read, &unstated, 1, false),
                Next::Resend { after_ms: 0 }
            );
            for effect in [Effect::Order, Effect::Cancel, Effect::Setting] {
                for limited in [&stated, &unstated] {
                    let turn = futures(effect, lane);
                    assert_eq!(decide(turn, limited, 1, false), Next::Fail, "{turn:?}");
                }
            }
        }
    }

    #[test]
    fn no_futures_order_cancel_or_setting_change_goes_again_after_an_unknown_outcome() {
        for unknown in [
            failure(ExchangeErrorKind::OutcomeUnknown, 503, None),
            transport(),
        ] {
            for lane in [Lane::Monitoring, Lane::Ordinary, Lane::Protective] {
                for effect in [Effect::Order, Effect::Cancel, Effect::Setting] {
                    let turn = futures(effect, lane);
                    assert_eq!(decide(turn, &unknown, 1, false), Next::Fail, "{turn:?}");
                }
            }
        }
    }
}
