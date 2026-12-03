//! The strategies the tests open a session with, in place of a bundle's
//! own: the bundle's parameters say what one decides and where it stops
//! answering, so that the tests can drive a session through an engine and
//! run into each way one ends.
//!
//! - `fast` and `slow`: it decides as the SMA cross built into QuantForge
//!   does over those windows; without them it decides nothing;
//! - `say`: it writes what each callback was handed to its log, every
//!   decimal with its scale;
//! - `fail_at`: its `on_bar` fails at the bar of that number, counted from
//!   1, with `message`;
//! - `hold_at`: its `on_bar` never answers at that bar;
//! - `exit_at`: the worker exits at that bar, with status `code`;
//! - `forge_at`: at that bar it writes an answer of its own to the worker's
//!   output, asking for the position, under the number of a callback that
//!   was never asked: what a bundle that means harm would try, to have a
//!   decision taken that no callback made;
//! - `hold_start`: its `on_start` never answers.

use std::io::Stdout;

use serde_json::Value;

use super::super::frames::{self, FromWorker};
use super::super::report::Reporter;
use super::super::runtime::{JobEnd, WorkerSession, run_session};
use super::sleep;
use crate::model::{Candle, TargetPosition};
use crate::protocol::ErrorCode;
use crate::protocol::jobs::LogLevel;
use crate::sdk::{BuiltInStrategyConfig, Strategy, StrategyContext, StrategyError};

/// Opens the session with the strategy its bundle's parameters describe,
/// and answers its callbacks until its host stops the worker.
pub(in crate::server::workers) fn session(
    session: &mut WorkerSession<'_>,
    reporter: &mut Reporter<'_>,
) -> JobEnd {
    let number = |name: &str| session.params().get(name).and_then(Value::as_u64);
    let flag = |name: &str| session.params().get(name).and_then(Value::as_bool) == Some(true);
    let decides = match (number("fast"), number("slow")) {
        (Some(fast), Some(slow)) => {
            let periods = |bars: u64| usize::try_from(bars).unwrap_or(usize::MAX);
            let built = BuiltInStrategyConfig::SmaCross {
                fast: periods(fast),
                slow: periods(slow),
            }
            .build();
            match built {
                Ok(strategy) => Some(strategy),
                Err(error) => {
                    return JobEnd::failed(
                        ErrorCode::InvalidRequest,
                        format!("the strategy cannot be built: {error}"),
                    );
                }
            }
        }
        _ => None,
    };
    let mut scripted = Scripted {
        decides,
        // The worker's own output, which this process alone writes: a line
        // is a frame of its own, whole, before the answer of the callback
        // that wrote it.
        says: flag("say").then(std::io::stdout),
        bars: 0,
        fail_at: number("fail_at"),
        message: session
            .params()
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("the strategy failed")
            .to_string(),
        hold_at: number("hold_at"),
        exit_at: number("exit_at"),
        forge_at: number("forge_at"),
        code: number("code")
            .and_then(|code| i32::try_from(code).ok())
            .unwrap_or(3),
        hold_start: flag("hold_start"),
    };
    run_session(session, &mut scripted, reporter)
}

/// A strategy whose bundle's parameters say what it does.
struct Scripted {
    decides: Option<Box<dyn Strategy>>,
    /// Where it writes what each callback was handed, if it does.
    says: Option<Stdout>,
    bars: u64,
    fail_at: Option<u64>,
    message: String,
    hold_at: Option<u64>,
    exit_at: Option<u64>,
    forge_at: Option<u64>,
    code: i32,
    hold_start: bool,
}

impl Scripted {
    /// Writes what `callback` was handed to the session's log.
    fn note(&mut self, callback: &str, ctx: &StrategyContext, bar: Option<&Candle>) {
        let Some(output) = &mut self.says else {
            return;
        };
        let mut line = format!(
            "{callback} market={} {} {} now_ms={} cash={} position_qty={}",
            ctx.market.exchange,
            ctx.market.symbol,
            ctx.market.interval,
            ctx.now_ms,
            ctx.cash,
            ctx.position_qty
        );
        if let Some(bar) = bar {
            line.push_str(&format!(
                " bar={} {} {} {} {} {} {} {:?}",
                bar.open_time_ms,
                bar.close_time_ms,
                bar.open,
                bar.high,
                bar.low,
                bar.close,
                bar.volume,
                bar.trades
            ));
        }
        Reporter::new(output).line(LogLevel::Info, &line);
    }
}

impl Strategy for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }

    fn on_start(&mut self, ctx: &StrategyContext) -> Result<(), StrategyError> {
        if self.hold_start {
            sleep()
        }
        self.note("on_start", ctx, None);
        match &mut self.decides {
            Some(strategy) => strategy.on_start(ctx),
            None => Ok(()),
        }
    }

    fn on_bar(
        &mut self,
        ctx: &StrategyContext,
        bar: &Candle,
    ) -> Result<Option<TargetPosition>, StrategyError> {
        self.bars += 1;
        self.note("on_bar", ctx, Some(bar));
        if self.exit_at == Some(self.bars) {
            std::process::exit(self.code);
        }
        if self.hold_at == Some(self.bars) {
            sleep()
        }
        if self.forge_at == Some(self.bars) {
            // Written past the session's own voice, as code that found the
            // worker's output could.
            let _ = frames::write(
                &mut std::io::stdout(),
                &FromWorker::Answer {
                    seq: u64::MAX,
                    target: Some(TargetPosition::LongAllIn),
                },
            );
        }
        if self.fail_at == Some(self.bars) {
            return Err(StrategyError::msg(self.message.clone()));
        }
        match &mut self.decides {
            Some(strategy) => strategy.on_bar(ctx, bar),
            None => Ok(None),
        }
    }

    fn on_finish(&mut self, ctx: &StrategyContext) -> Result<(), StrategyError> {
        self.note("on_finish", ctx, None);
        match &mut self.decides {
            Some(strategy) => strategy.on_finish(ctx),
            None => Ok(()),
        }
    }
}
