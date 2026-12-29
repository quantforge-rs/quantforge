//! What a request that the budget refuses fails with: a rate limit, and the
//! end of what refuses it, by the exchange's clock.

use super::{ENTRY_SHARE_PERCENT, Effect, OrderWindow};
use crate::{ExchangeError, ExchangeErrorKind, TimestampMs, ms_to_rfc3339};

fn rate_limited(message: String) -> ExchangeError {
    ExchangeError::api(ExchangeErrorKind::RateLimited, None, message)
}

/// The refusal of a request while a ban lasts.
pub(super) fn banned(until_ms: TimestampMs) -> ExchangeError {
    rate_limited(format!(
        "binance has banned this ip until {} for exceeding its request limits, and no request \
         is sent to it before then",
        ms_to_rfc3339(until_ms)
    ))
}

pub(super) fn held_back(until_ms: TimestampMs) -> ExchangeError {
    rate_limited(format!(
        "binance asked for no requests until {}, more than a minute away: try again then",
        ms_to_rfc3339(until_ms)
    ))
}

/// The refusal of a futures request that does `effect`, and so never waits,
/// while a 429's pause lasts.
pub(super) fn never_held(until_ms: TimestampMs, effect: Effect) -> ExchangeError {
    let what = match effect {
        Effect::Setting => "setting change",
        Effect::Read
        | Effect::Order
        | Effect::Cancel
        | Effect::StreamKey
        | Effect::StreamKeyRenewal => "order or cancel",
    };
    rate_limited(format!(
        "binance's rate limit holds this back until {}, and a futures {what} never waits, so it \
         was not sent",
        ms_to_rfc3339(until_ms)
    ))
}

pub(super) fn kept_for_protection(
    window: &OrderWindow,
    placed: u32,
    until_ms: TimestampMs,
) -> ExchangeError {
    rate_limited(format!(
        "the account placed {placed} of the {} new orders binance takes in {} seconds: the last \
         {}% are kept for orders that protect a position, so this entry was not sent; the \
         window ends at {}",
        window.limit,
        window.length_ms / 1_000,
        100 - ENTRY_SHARE_PERCENT,
        ms_to_rfc3339(until_ms)
    ))
}
