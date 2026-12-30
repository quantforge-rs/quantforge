//! Shared argument structs for `#[command(flatten)]`, the CLI
//! execution-mode enum, and helpers used across command modules.
//!
//! clap splices a flattened struct's args into the parent at the flatten
//! position, in declaration order — so a group is only flattened where its
//! fields were already adjacent and in this order, keeping every command's
//! `--help` byte-identical to the pre-split output.

use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, ValueEnum};
use quantforge::{
    Category, ExchangeId, ExecutionMode, Interval, MarketId, Symbol, SymbolRules, exchange,
};
use rust_decimal::Decimal;

/// `--symbol` for commands without an interval.
#[derive(Args, Debug)]
pub(crate) struct SymbolArgs {
    /// Trading pair, such as BTCUSDT; letter case does not matter
    #[arg(long)]
    pub(crate) symbol: String,
}

/// `--symbol` and `--interval` for market-scoped commands.
#[derive(Args, Debug)]
pub(crate) struct MarketArgs {
    /// Trading pair, such as BTCUSDT; letter case does not matter
    #[arg(long)]
    pub(crate) symbol: String,
    /// Candle interval: 1s, 1m, 3m, 5m, 15m, 30m, 1h, 2h, 4h, 6h, 8h, 12h, 1d,
    /// 3d or 1w
    #[arg(long, default_value = "1m")]
    pub(crate) interval: String,
}

/// `--category`'s values: the product families an exchange sells.
#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
pub(crate) enum CliCategory {
    #[value(name = "spot")]
    Spot,
    #[value(name = "linear")]
    Linear,
    #[value(name = "inverse")]
    Inverse,
}

impl From<CliCategory> for Category {
    fn from(value: CliCategory) -> Self {
        match value {
            CliCategory::Spot => Category::Spot,
            CliCategory::Linear => Category::Linear,
            CliCategory::Inverse => Category::Inverse,
        }
    }
}

/// `--yes` for commands that mutate exchange state or the store's record. A
/// live `trade run` may ask instead of previewing, so it declares its own.
#[derive(Args, Debug)]
pub(crate) struct ConfirmArgs {
    /// Confirm the action; without it the command only previews it
    #[arg(long, default_value_t = false)]
    pub(crate) yes: bool,
}

/// `--poll-secs` and `--max-loops` for polling loops. `--poll-secs` keeps
/// its clap-level minimum of 1.
#[derive(Args, Debug)]
pub(crate) struct PollArgs {
    /// Seconds to wait between polls; at least 1
    #[arg(long, default_value_t = 5, value_parser = clap::value_parser!(u64).range(1..))]
    pub(crate) poll_secs: u64,
    /// Stop after this many loop iterations; omitted, no limit
    #[arg(long)]
    pub(crate) max_loops: Option<usize>,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
pub(crate) enum CliExecutionMode {
    #[value(name = "dry-run")]
    DryRun,
    #[value(name = "live")]
    Live,
}

impl From<CliExecutionMode> for ExecutionMode {
    fn from(value: CliExecutionMode) -> Self {
        match value {
            CliExecutionMode::DryRun => ExecutionMode::DryRun,
            CliExecutionMode::Live => ExecutionMode::Live,
        }
    }
}

/// The market `--symbol` and `--interval` name on `exchange`: the key its
/// candles and runs are stored under.
pub(crate) fn parse_market(
    exchange: ExchangeId,
    symbol: String,
    interval: String,
) -> Result<MarketId> {
    let symbol = Symbol::new(symbol)?;
    let interval = interval.parse::<Interval>()?;
    Ok(MarketId::new(exchange, symbol, interval))
}

/// The product line `--category` names on the venue of `exchange`, the line
/// `--exchange` selects: its Spot line itself, or one of its futures lines.
pub(crate) fn product_line(exchange: ExchangeId, category: Category) -> Result<ExchangeId> {
    let venue = exchange::name(exchange);
    exchange::lookup_line(venue, category)
        .with_context(|| format!("{venue} has no {category} line to read"))
}

pub(crate) fn parse_positive_decimal(flag: &str, raw: &str) -> Result<Decimal> {
    let value = raw
        .trim()
        .parse::<Decimal>()
        .with_context(|| format!("failed to parse {flag}: {raw}"))?;
    if value <= Decimal::ZERO {
        bail!("{flag} must be greater than 0, got {raw}");
    }
    Ok(value)
}

pub(crate) fn parse_non_negative_decimal(flag: &str, raw: &str) -> Result<Decimal> {
    let value = raw
        .trim()
        .parse::<Decimal>()
        .with_context(|| format!("failed to parse {flag}: {raw}"))?;
    if value < Decimal::ZERO {
        bail!("{flag} must be zero or greater, got {raw}");
    }
    Ok(value)
}

/// The quantity a market sell of `held` sends: floored onto the market's
/// step and held to its limits. One the rules refuse is refused here, before
/// anything is sent, naming the rule and the nearest quantity they take.
pub(crate) fn sell_quantity(held: Decimal, rules: &SymbolRules) -> Result<Decimal> {
    rules.market_quantity(held).map_err(|breach| {
        anyhow!(
            "the sell breaks the market's rules, so none was sent: {}",
            breach.worded("sell quantity")
        )
    })
}

/// What workers run bundles on, as a `job_runtime:` or a `runtime:` line
/// shows it: `python 3.12, engine 0.3.0, numpy 2.1.3, pandas 2.2.3`, each
/// package a bundle may import at every version offered.
pub(crate) fn describe_runtime(runtime: &quantforge::protocol::bundle::Runtime) -> String {
    let mut parts = vec![
        format!("python {}", runtime.python),
        format!("engine {}", runtime.engine),
    ];
    for (name, versions) in &runtime.packages {
        parts.extend(versions.iter().map(|version| format!("{name} {version}")));
    }
    parts.join(", ")
}

/// The venue's ID as text, or `n/a` where it reported none.
pub(crate) fn venue_id(id: Option<&quantforge::VenueOrderId>) -> &str {
    id.map_or("n/a", |id| id.as_str())
}

pub(crate) fn print_order(order: &quantforge::ExchangeOrder) {
    println!("order: {}", order_text(order));
}

/// An order as an `order:` line shows it, after its key.
pub(crate) fn order_text(order: &quantforge::ExchangeOrder) -> String {
    let display_decimal = |value: Option<Decimal>| {
        value
            .map(|value| value.to_string())
            .unwrap_or_else(|| "n/a".to_string())
    };
    format!(
        "id={} client_id={:?} symbol={} side={} status={} executed_qty={} cumulative_quote_qty={} avg_price={}",
        venue_id(order.order_id.as_ref()),
        order.client_order_id,
        order.symbol,
        order.side,
        order.status.as_str(),
        display_decimal(order.executed_qty),
        display_decimal(order.cumulative_quote_qty),
        display_decimal(order.average_price())
    )
}

/// A store's copy as a `transfer:` line shows it: `none`, `copying from
/// <store> since <time>`, or `copied from <store> at <time>`.
pub(crate) fn describe_transfer(record: Option<&quantforge::TransferRecord>) -> String {
    match record {
        None => "none".to_string(),
        Some(record) => match (record.state, record.copied_at_ms) {
            (quantforge::TransferState::Copied, Some(copied_at_ms)) => format!(
                "copied from {} at {}",
                record.source_store_id,
                quantforge::ms_to_rfc3339(copied_at_ms)
            ),
            (state, _) => format!(
                "{state} from {} since {}",
                record.source_store_id,
                quantforge::ms_to_rfc3339(record.started_at_ms)
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positive_decimal_parses_valid_values() {
        for (raw, expected) in [("100", "100"), ("0.001", "0.001"), (" 10 ", "10")] {
            let value = parse_positive_decimal("--cash", raw).expect("decimal");
            assert_eq!(value.to_string(), expected, "for input {raw:?}");
        }
    }

    #[test]
    fn positive_decimal_rejects_zero_and_negative_with_exact_message() {
        for raw in ["0", "-5"] {
            let error = parse_positive_decimal("--quote-order-qty", raw).expect_err("error");
            assert_eq!(
                error.to_string(),
                format!("--quote-order-qty must be greater than 0, got {raw}"),
                "for input {raw:?}"
            );
        }
    }

    #[test]
    fn non_negative_decimal_accepts_zero_and_rejects_negative() {
        let zero = parse_non_negative_decimal("--fee-bps", "0").expect("decimal");
        assert_eq!(zero, Decimal::ZERO);

        let error = parse_non_negative_decimal("--fee-bps", "-1").expect_err("error");
        assert_eq!(
            error.to_string(),
            "--fee-bps must be zero or greater, got -1"
        );
    }

    #[test]
    fn decimal_helpers_name_the_flag_on_parse_failure() {
        let error = parse_positive_decimal("--cash", "abc").expect_err("error");
        assert!(
            error.to_string().contains("failed to parse --cash: abc"),
            "got {error:#}"
        );
    }
}
