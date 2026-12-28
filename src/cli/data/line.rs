//! The product line a `data` command names with `--category`, and a futures
//! line's candles. A futures line is told an environment, never a base URL:
//! the one the store is bound to selects the hosts its venue documents.

use crate::cli::context::AppContext;
use anyhow::{Context, Result, anyhow, bail};
use quantforge::exchange::{self, FuturesGateway, FuturesMarketData, Lane};
use quantforge::model::futures::{FuturesInstrument, TradingStatus};
use quantforge::{ExchangeId, ms_to_rfc3339};
use tracing::warn;

/// The candles of the futures line `line`, read from the hosts of the
/// environment the store is bound to. Refused, before any request, where
/// the store is bound to none or to one the venue's futures do not have,
/// and where `--base-url` names anything but a stand-in on this machine for
/// a test environment, which is how the tests play a venue.
///
/// They are read in the monitoring lane, which stops soonest: a sync leaves
/// the venue's request weight to whatever trades from the same address.
pub(crate) fn futures_market_data(ctx: &AppContext, line: ExchangeId) -> Result<FuturesMarketData> {
    let venue = line.venue();
    let (name, category) = (exchange::name(line), line.category());
    let Some(environment) = ctx.identity.environment else {
        bail!(
            "store {} is not bound to an environment, and {name}'s {category} line is read from \
             the hosts of one; bind it first with `quantforge store bind --environment \
             <mainnet|demo> --yes`",
            ctx.identity.store_id
        );
    };
    let gateway = if ctx.base_url_named {
        FuturesGateway::at_stand_in(venue, environment, &ctx.base_url).map_err(|refusal| {
            anyhow!(refusal).context(format!(
                "--base-url names a spot endpoint, and {name}'s {category} line is read from the \
                 hosts of the store's environment, {environment}: leave --base-url and \
                 QF_BASE_URL out"
            ))
        })?
    } else {
        FuturesGateway::new(venue, environment).with_context(|| {
            format!(
                "store {} is bound to {environment}, where {name}'s {category} line cannot be \
                 read; use {} bound to mainnet or demo",
                ctx.identity.store_id,
                ctx.another_store()
            )
        })?
    };
    gateway
        .market_data(category, Lane::Monitoring)
        .with_context(|| format!("failed to reach {name}'s {category} line"))
}

/// Prints what `instrument`'s candles are of and measured in, and warns
/// where the contract no longer trades.
pub(crate) fn describe(instrument: &FuturesInstrument) {
    let units = instrument.candle_units();
    let ends = instrument.candles_end_ms().map(ms_to_rfc3339);
    println!("instrument: {}", instrument.id());
    println!("settle: {}", instrument.id().settle);
    println!("price_unit: {}", units.price);
    println!("volume_unit: {}", units.volume);
    println!("candles_end: {}", ends.as_deref().unwrap_or("none"));
    if let TradingStatus::Other(status) = &instrument.spec().status {
        warn!(
            instrument = %instrument.id(),
            status = %status,
            candles_end = ends.as_deref().unwrap_or("none"),
            "the venue lists this contract as not trading: its candles are read up to where \
             its history ends, and none after"
        );
    }
}
