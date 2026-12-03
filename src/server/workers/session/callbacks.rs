//! A session as an engine's strategy: each callback is written to the
//! worker as a `call` frame and waited for, the lines the strategy writes
//! meanwhile handed on as they come, and the answer handed back. Whatever
//! else comes ends the session, with why, and so does a worker that stops
//! and an operator's interrupt while a callback has not answered: the
//! worker is retired there and then, and every callback after fails with
//! the same words.
//!
//! The worker is read only while a callback waits. What its strategy writes
//! between two callbacks, from a thread of its own, is handed on with the
//! next one, ahead of that callback's own lines: a worker that writes more
//! meanwhile than its pipe holds waits in its write until then.

use std::fmt;
use std::io;
use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

use tracing::warn;

use super::super::frames::{self, CallFrame, Callback, Finished, FromWorker, ToWorker};
use super::super::process::{self, Process, Stop};
use super::{Interrupts, Root, SessionLine, SessionLines};
use crate::model::{Candle, MarketId, TargetPosition};
use crate::protocol::jobs::LogLevel;
use crate::protocol::{ErrorBody, ErrorCode, ExactDecimal};
use crate::sdk::{Strategy, StrategyContext, StrategyError};
use crate::server::history::bar;
use crate::server::jobs::start_of;

/// How often a callback that waits for its answer looks for an interrupt.
const POLL: Duration = Duration::from_millis(50);

/// How long a worker whose output has ended may take to stop by itself.
const GRACE: Duration = Duration::from_secs(1);

/// How long the end of a stopped worker's standard error may take to come.
const LAST_WORDS: Duration = Duration::from_millis(500);

/// The most bytes a session's failure keeps of the words its strategy's
/// own code chose.
const FAILURE_BYTES: usize = 8 << 10;

/// What a session waits for from its worker.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Awaited {
    /// That the strategy is built.
    Opened,
    /// The answer to the callback of this number.
    Answer(u64),
}

/// A strategy in a worker, as an engine drives it: each callback is handed
/// to the worker and waited for, and what the strategy decided is what the
/// callback returns. Its name is the bundle's entry, the name its run is
/// recorded under. Dropped, its worker is killed and its scratch directory
/// removed.
pub struct StrategySession {
    // Dropped in this order: the worker goes before the directory around
    // its own.
    process: Process,
    _root: Root,
    name: String,
    market: MarketId,
    lines: SessionLines,
    interrupts: Interrupts,
    /// How many callbacks have been asked.
    calls: u64,
    /// Why the session is over, once it is: no callback is asked after.
    ended: Option<String>,
}

impl StrategySession {
    /// A session over the worker `process`, which was handed its bundle,
    /// before its strategy is built.
    pub(super) fn over(
        process: Process,
        root: Root,
        name: String,
        market: MarketId,
        lines: SessionLines,
        interrupts: Interrupts,
    ) -> Self {
        Self {
            process,
            _root: root,
            name,
            market,
            lines,
            interrupts,
            calls: 0,
            ended: None,
        }
    }

    /// The worker's process.
    pub fn pid(&self) -> u32 {
        self.process.pid
    }

    /// Asks the worker for one callback, and waits for its answer.
    fn call(
        &mut self,
        ctx: &StrategyContext,
        callback: Callback,
        during: &str,
    ) -> Result<Option<TargetPosition>, StrategyError> {
        if let Some(why) = &self.ended {
            return Err(StrategyError::msg(why.clone()));
        }
        if ctx.market != self.market {
            let why = format!(
                "the strategy's session was opened for {} {} {}, and was asked about {} {} {}",
                self.market.exchange,
                self.market.symbol,
                self.market.interval,
                ctx.market.exchange,
                ctx.market.symbol,
                ctx.market.interval
            );
            return Err(StrategyError::msg(self.end(why)));
        }
        self.calls += 1;
        let frame = ToWorker::Call(CallFrame {
            seq: self.calls,
            now_ms: ctx.now_ms,
            cash: ExactDecimal::new(ctx.cash),
            position_qty: ExactDecimal::new(ctx.position_qty),
            callback,
        });
        // Counted before the callback is asked: an interrupt that comes
        // once its frame is on its way is this callback's to end on.
        let interrupts = self.interrupts.count();
        let asked = match self.process.stdin.as_mut() {
            Some(stdin) => frames::write(stdin, &frame),
            None => Err(io::Error::other("the worker has no input open")),
        };
        // A worker that has stopped no longer takes a frame: how it
        // stopped says more than the write that found out.
        let answered = match asked {
            Ok(()) => self.wait(Awaited::Answer(self.calls), during, interrupts),
            Err(_) => Err(self.stopped(during)),
        };
        answered.map_err(StrategyError::msg)
    }

    /// Takes the worker's frames until the one awaited comes: the lines
    /// the strategy writes meanwhile go to the session's log, and anything
    /// else ends the session, with why. `interrupts` is how many times the
    /// operator had asked the run to stop before what is awaited was asked
    /// of the worker: once more ends the wait.
    pub(super) fn wait(
        &mut self,
        awaited: Awaited,
        during: &str,
        interrupts: u64,
    ) -> Result<Option<TargetPosition>, String> {
        loop {
            match self.process.frames.recv_timeout(POLL) {
                Ok(Ok(frame)) => match frame {
                    // A level with no name could never be shown.
                    FromWorker::Log {
                        level: LogLevel::Unrecognized,
                        ..
                    } => {
                        return Err(
                            self.garbled("it wrote a line at a level this build does not know")
                        );
                    }
                    FromWorker::Log {
                        level,
                        message,
                        dropped_bytes,
                    } => (self.lines)(SessionLine {
                        level,
                        message: &message,
                        dropped_bytes,
                    }),
                    FromWorker::Opened if awaited == Awaited::Opened => return Ok(None),
                    FromWorker::Answer { seq, target } if awaited == Awaited::Answer(seq) => {
                        return Ok(target);
                    }
                    FromWorker::Finished {
                        outcome: Finished::Failed { error },
                    } => return Err(self.said(error)),
                    FromWorker::Answer { seq, .. } => {
                        return Err(self.garbled(&format!(
                            "it answered callback {seq}, which was not the one asked"
                        )));
                    }
                    _ => return Err(self.garbled("it sent a frame no session's worker sends")),
                },
                Ok(Err(error)) => return Err(self.garbled(&error.to_string())),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(self.stopped(during)),
            }
            if self.interrupts.count() != interrupts {
                return Err(self.end(format!(
                    "the run was interrupted while its strategy {during}, and the strategy's \
                     worker was stopped"
                )));
            }
        }
    }

    /// Ends the session: its worker is killed and its scratch directory
    /// removed, and every callback from now on fails with `why`, which is
    /// handed back.
    pub(super) fn end(&mut self, why: String) -> String {
        self.process.retire();
        self.ended = Some(why.clone());
        why
    }

    /// The end of a session whose worker said why: a failure in the
    /// runtime's words, cut to their first `FAILURE_BYTES` bytes, between
    /// two characters, saying by how much. A worker fails a session as its
    /// bundle's fault, its own, or for want of a runtime, and as nothing
    /// else.
    fn said(&mut self, error: ErrorBody) -> String {
        let known = [
            ErrorCode::InvalidRequest,
            ErrorCode::Internal,
            ErrorCode::Unavailable,
        ];
        if !known.contains(&error.code) {
            return self.garbled(&format!(
                "it said the session failed as {:?}, which none does",
                error.code
            ));
        }
        let kept = start_of(&error.message, FAILURE_BYTES);
        let message = match error.message.len() - kept.len() {
            0 => error.message,
            cut => format!("{kept}… [{cut} more bytes left out]"),
        };
        self.end(message)
    }

    /// The end of a session whose worker sent what no worker of this build
    /// sends, logged with the start of why: a frame's refusal can quote
    /// the frame.
    fn garbled(&mut self, why: &str) -> String {
        warn!(
            why = start_of(why, 256),
            "a strategy's worker sent what its host cannot read"
        );
        self.end("the strategy's worker sent its host something it cannot read".to_string())
    }

    /// The end of a session whose worker's output ended: how it stopped.
    fn stopped(&mut self, during: &str) -> String {
        let how = match self.process.stopped(GRACE) {
            None => "it closed its output".to_string(),
            Some(status) => {
                let said = self.process.said(LAST_WORDS);
                match process::why(status, &said) {
                    Stop::Cpu => "it used all the CPU time its process may use".to_string(),
                    Stop::Memory => "it needed more memory than its process may use".to_string(),
                    Stop::Crash(how) => {
                        warn!(%status, said = said.trim(), "a strategy's worker stopped");
                        how
                    }
                }
            }
        };
        self.end(format!(
            "the strategy's worker stopped while its strategy {during}: {how}"
        ))
    }
}

impl Strategy for StrategySession {
    fn name(&self) -> &str {
        &self.name
    }

    fn on_start(&mut self, ctx: &StrategyContext) -> Result<(), StrategyError> {
        self.call(ctx, Callback::Start, "ran on_start").map(drop)
    }

    fn on_bar(
        &mut self,
        ctx: &StrategyContext,
        candle: &Candle,
    ) -> Result<Option<TargetPosition>, StrategyError> {
        let during = format!(
            "ran on_bar, at the bar that opened at {}",
            candle.open_time_ms
        );
        self.call(ctx, Callback::Bar { bar: bar(candle) }, &during)
    }

    fn on_finish(&mut self, ctx: &StrategyContext) -> Result<(), StrategyError> {
        self.call(ctx, Callback::Finish, "ran on_finish").map(drop)
    }
}

impl fmt::Debug for StrategySession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StrategySession")
            .field("name", &self.name)
            .field("pid", &self.process.pid)
            .field("calls", &self.calls)
            .field("ended", &self.ended)
            .finish_non_exhaustive()
    }
}
