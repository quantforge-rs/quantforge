//! The strategy the tests open a session with, and run a `backtest` job
//! of, in place of a bundle's own: the bundle's parameters list what it
//! decides and where it stops answering, so that the tests can drive a
//! session through an engine and run into each way one ends. It has no rule
//! of its own, and reads no price.
//!
//! - `long` and `flat`: the bars it asks to be long on and the bars it asks
//!   to be flat on, each a list of their numbers, counted from 1 as it is
//!   handed them; on any other bar it decides nothing;
//! - `unbuilt`: it cannot be built, for the reason this gives, as a class
//!   whose `__init__` raises cannot;
//! - `say`: it writes what each callback was handed to its log, every
//!   decimal with its scale;
//! - `fail_at`: its `on_bar` fails at the bar of that number, with
//!   `message`;
//! - `hold_at`: its `on_bar` never answers at that bar;
//! - `exit_at`: the worker exits at that bar, with status `code`;
//! - `forge_at`: at that bar it writes an answer of its own to the worker's
//!   output, asking for the position, under the number of a callback that
//!   was never asked: what a bundle that means harm would try, to have a
//!   decision taken that no callback made;
//! - `hold_start`: its `on_start` never answers.

use std::io::Stdout;

use serde_json::{Map, Value};

use super::super::frames::{self, FromWorker};
use super::super::report::Reporter;
use super::super::runtime::{JobEnd, WorkerSession, run_session};
use super::sleep;
use crate::model::{Candle, TargetPosition};
use crate::protocol::ErrorCode;
use crate::protocol::jobs::LogLevel;
use crate::sdk::{Strategy, StrategyContext, StrategyError};

/// Opens the session with the strategy its bundle's parameters describe,
/// and answers its callbacks until its host stops the worker.
pub(in crate::server::workers) fn session(
    session: &mut WorkerSession<'_>,
    reporter: &mut Reporter<'_>,
) -> JobEnd {
    match Scripted::told(session.params()) {
        Ok(mut strategy) => run_session(session, &mut strategy, reporter),
        Err(unbuilt) => unbuilt,
    }
}

/// A strategy whose bundle's parameters say what it does.
pub(super) struct Scripted {
    long: Vec<u64>,
    flat: Vec<u64>,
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
    /// The strategy `params`, a bundle's, describe, or how a job or a
    /// session of one that cannot be built ends.
    pub(super) fn told(params: &Map<String, Value>) -> Result<Self, JobEnd> {
        if let Some(why) = params.get("unbuilt").and_then(Value::as_str) {
            return Err(JobEnd::failed(
                ErrorCode::InvalidRequest,
                format!("the strategy cannot be built: {why}"),
            ));
        }
        let number = |name: &str| params.get(name).and_then(Value::as_u64);
        let flag = |name: &str| params.get(name).and_then(Value::as_bool) == Some(true);
        let bars = |name: &str| {
            let listed = params.get(name).and_then(Value::as_array);
            listed.map_or_else(Vec::new, |bars| {
                bars.iter().filter_map(Value::as_u64).collect()
            })
        };
        Ok(Self {
            long: bars("long"),
            flat: bars("flat"),
            // The worker's own output, which this process alone writes: a
            // line is a frame of its own, whole, before the answer of the
            // callback that wrote it.
            says: flag("say").then(std::io::stdout),
            bars: 0,
            fail_at: number("fail_at"),
            message: params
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
        })
    }

    /// Writes what `callback` was handed to the worker's log.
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
        Ok(())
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
        if self.long.contains(&self.bars) {
            return Ok(Some(TargetPosition::LongAllIn));
        }
        if self.flat.contains(&self.bars) {
            return Ok(Some(TargetPosition::Flat));
        }
        Ok(None)
    }

    fn on_finish(&mut self, ctx: &StrategyContext) -> Result<(), StrategyError> {
        self.note("on_finish", ctx, None);
        Ok(())
    }
}
