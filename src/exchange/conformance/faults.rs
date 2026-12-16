//! The scripted faults: the refusals no live exchange can be made to
//! produce on demand, checked against transcripts alone. Each transcript
//! answers the requests below, in this order, with the fault the message
//! names, and the replay holds the connector to every request in between:
//! the clock it reads again, and each request it sends again or must not.

use rust_decimal::Decimal;

use super::errors::buy_for;
use super::support::{Ctx, Verdict};
use crate::ports::{ExchangeError, SignedConnectors};
use crate::{ExchangeErrorKind, ExchangeOrder, KlineRequest};

/// The quote amount of the orders the scripted faults answer, which no
/// exchange ever sees.
const SCRIPTED_QUOTE: Decimal = Decimal::TEN;

pub(super) async fn clock_skew(ctx: &Ctx<'_>) -> Verdict {
    let signed = ctx.signed()?;
    // Refused, sent again once the clock was read again, and refused again.
    for when in [
        "outside the exchange's receive window",
        "ahead of the exchange clock",
    ] {
        let result = signed.account.account_balances().await;
        ctx.expect_kind(
            &format!("a signed request timestamped {when}, twice"),
            result,
            ExchangeErrorKind::ClockSkew,
        )?;
    }
    // Refused once, then taken once the clock was read again.
    signed
        .account
        .account_balances()
        .await
        .map_err(|err| ctx.unexpected("reading the balances once the clock was read again", err))?;
    Ok(None)
}

pub(super) async fn rate_limited(ctx: &Ctx<'_>) -> Verdict {
    let signed = ctx.signed()?;
    expect_kinds(
        ctx,
        signed,
        &[
            (
                Request::Klines,
                "fetching klines over the request-weight limit",
            ),
            (Request::Klines, "fetching klines from a banned address"),
            (
                Request::Balances,
                "reading the balances past the firewall's limit",
            ),
            (Request::Order, "placing an order over the order-rate limit"),
        ],
        ExchangeErrorKind::RateLimited,
    )
    .await
}

pub(super) async fn rate_limit_backoff(ctx: &Ctx<'_>) -> Verdict {
    let signed = ctx.signed()?;
    // Answered with a pause first: waited out, sent again, and taken.
    fetch(ctx, Request::Klines, signed)
        .await
        .map_err(|err| ctx.unexpected("fetching klines once the pause asked for passed", err))?;
    // An order answered with a pause fails with it, never sent again, since
    // what it was decided on may not outlast the pause. Then banned: the
    // ban's answer, then refusals the exchange never sees.
    expect_kinds(
        ctx,
        signed,
        &[
            (Request::Order, "placing an order answered with a pause"),
            (Request::Klines, "fetching klines from a banned address"),
            (Request::Klines, "fetching klines while the ban lasts"),
            (Request::Order, "placing an order while the ban lasts"),
        ],
        ExchangeErrorKind::RateLimited,
    )
    .await
}

pub(super) async fn unavailable(ctx: &Ctx<'_>) -> Verdict {
    let signed = ctx.signed()?;
    expect_kinds(
        ctx,
        signed,
        &[(
            Request::Klines,
            "fetching klines the exchange refused each time it was sent",
        )],
        ExchangeErrorKind::Unavailable,
    )
    .await?;
    // Refused once, as overloaded: sent again, an order too, and taken.
    fetch(ctx, Request::Order, signed).await.map_err(|err| {
        ctx.unexpected("placing an order an overloaded exchange refused once", err)
    })?;
    Ok(None)
}

pub(super) async fn outcome_unknown(ctx: &Ctx<'_>) -> Verdict {
    let signed = ctx.signed()?;
    expect_kinds(
        ctx,
        signed,
        &[
            (
                Request::Klines,
                "fetching klines from an exchange failing mid-request each time",
            ),
            (Request::Order, "placing an order the exchange timed out on"),
            (
                Request::Order,
                "placing an order when a server error carries a code asking for a retry",
            ),
        ],
        ExchangeErrorKind::OutcomeUnknown,
    )
    .await
}

pub(super) async fn malformed_response(ctx: &Ctx<'_>) -> Verdict {
    let signed = ctx.signed()?;
    expect_kinds(
        ctx,
        signed,
        &[
            (Request::Klines, "reading klines of the wrong shape"),
            (Request::Balances, "reading balances that are not JSON"),
        ],
        ExchangeErrorKind::InvalidResponse,
    )
    .await
}

/// A request a scripted fault answers.
#[derive(Clone, Copy)]
enum Request {
    /// The latest candle.
    Klines,
    /// The account's balances.
    Balances,
    /// A market buy for [`SCRIPTED_QUOTE`].
    Order,
}

async fn fetch(
    ctx: &Ctx<'_>,
    request: Request,
    signed: SignedConnectors<'_>,
) -> Result<(), ExchangeError> {
    match request {
        Request::Klines => ctx
            .market_data
            .fetch_klines(&KlineRequest {
                symbol: ctx.target.symbol.clone(),
                interval: ctx.target.interval,
                start_time_ms: None,
                end_time_ms: None,
                limit: Some(1),
            })
            .await
            .map(drop),
        Request::Balances => signed.account.account_balances().await.map(drop),
        Request::Order => signed
            .trading
            .submit_market_order(&buy_for(ctx, SCRIPTED_QUOTE))
            .await
            .map(|_: ExchangeOrder| ()),
    }
}

/// Sends each request in turn, expecting each to fail as `kind`.
async fn expect_kinds(
    ctx: &Ctx<'_>,
    signed: SignedConnectors<'_>,
    requests: &[(Request, &str)],
    kind: ExchangeErrorKind,
) -> Verdict {
    for &(request, what) in requests {
        let result = fetch(ctx, request, signed).await;
        ctx.expect_kind(what, result, kind)?;
    }
    Ok(None)
}
