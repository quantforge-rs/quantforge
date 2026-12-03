//! A session in the worker (`worker.rs`): a bundle's strategy built once,
//! in the shared runtime (`runtime.rs`), kept for as long as the worker
//! lives, and asked one callback at a time by a host whose own engine
//! drives it, as `quantforge trade run --strategy --python` does for a dry
//! run. The strategy is driven through the adapter (`adapter.rs`), as an
//! engine in this process drives one, and what it decides is all that goes
//! back: the engine, the store it journals to and the exchange it reaches
//! are the host's, and nothing of them is here.
//!
//! - **The next callback is waited for without the interpreter.** A bar
//!   comes when it closes, and a thread of the strategy's own runs
//!   meanwhile. Each callback takes the interpreter again on the worker's
//!   main thread, whose own state, such as a decimal context the strategy
//!   set, Python keeps from one callback to the next.
//! - **A line waits for its end, or for its callback's.** What a callback
//!   wrote without an end of line is said as the callback returns: the
//!   next bar may be minutes away.
//! - **A callback that raises ends the session,** as it ends a job: its
//!   traceback goes to the log, and the session fails in the words a job
//!   fails with.

use std::collections::BTreeMap;
use std::path::Path;

use pyo3::prelude::*;
use quantforge::protocol::ErrorCode;
use quantforge::protocol::jobs::LogLevel;
use quantforge::server::{JobEnd, Reporter, WorkerSession, run_session};
use quantforge::{StrategyContext, StrategyError, TargetPosition};

use crate::adapter::PyStrategy;
use crate::runtime::{self, BundleSpec, Failure};
use crate::worker::capture;

/// Opens the session and answers its callbacks, what its strategy writes
/// taken into its log through the descriptor `frames`, and says why it
/// ended, where it ended by itself. `offered` is what the worker offers a
/// bundle to import.
pub(crate) fn answer(
    py: Python<'_>,
    frames: i32,
    offered: &BTreeMap<String, String>,
    session: &mut WorkerSession<'_>,
    reporter: &mut Reporter<'_>,
) -> JobEnd {
    let root = session.bundle_dir();
    let streams = match capture(py, frames) {
        Ok(streams) => streams,
        Err(error) => {
            return JobEnd::failed(
                ErrorCode::Internal,
                format!("the worker could not take in what the strategy writes: {error}"),
            );
        }
    };
    let said = [streams.0.clone().unbind(), streams.1.clone().unbind()];
    let ran = answered(py, offered, session, reporter, &root, said);
    // A last line without its end, before anything said after it.
    for stream in [&streams.0, &streams.1] {
        let _ = stream.call_method0("finish");
    }
    match ran {
        Ok(ended) => ended,
        Err(Failure { message, traceback }) => {
            for line in traceback.lines() {
                reporter.line(LogLevel::Error, line);
            }
            JobEnd::failed(ErrorCode::InvalidRequest, message)
        }
    }
}

/// The bundle's strategy, built, and each callback its host asks for
/// answered by it, until the host stops the worker or a callback fails.
fn answered(
    py: Python<'_>,
    offered: &BTreeMap<String, String>,
    session: &mut WorkerSession<'_>,
    reporter: &mut Reporter<'_>,
    root: &Path,
    said: [Py<PyAny>; 2],
) -> Result<JobEnd, Failure> {
    let bundle = BundleSpec {
        root,
        entry: session.entry(),
        module: session.module(),
        class: session.class(),
        params: session.params_json(),
        deps: session.deps(),
        offered,
    };
    let mut strategy = runtime::strategy(py, &bundle)?;
    let mut asked = Asked {
        strategy: &mut strategy,
        said,
    };
    let ended = py.detach(|| run_session(session, &mut asked, reporter));
    match strategy.failure() {
        Some(error) => Err(runtime::failed(py, &error, root)),
        None => Ok(ended),
    }
}

/// A session's strategy as its callbacks are asked: the bundle's own,
/// through the adapter, with what a callback wrote without an end of line
/// said as the callback returns.
struct Asked<'a> {
    strategy: &'a mut PyStrategy,
    /// Standard output and standard error, as the worker took them.
    said: [Py<PyAny>; 2],
}

impl Asked<'_> {
    fn finish_lines(&self) {
        Python::attach(|py| {
            for stream in &self.said {
                let _ = stream.bind(py).call_method0("finish");
            }
        });
    }
}

impl quantforge::Strategy for Asked<'_> {
    fn name(&self) -> &str {
        quantforge::Strategy::name(&*self.strategy)
    }

    fn on_start(&mut self, ctx: &StrategyContext) -> Result<(), StrategyError> {
        let answered = quantforge::Strategy::on_start(self.strategy, ctx);
        self.finish_lines();
        answered
    }

    fn on_bar(
        &mut self,
        ctx: &StrategyContext,
        bar: &quantforge::Candle,
    ) -> Result<Option<TargetPosition>, StrategyError> {
        let answered = quantforge::Strategy::on_bar(self.strategy, ctx, bar);
        self.finish_lines();
        answered
    }

    fn on_finish(&mut self, ctx: &StrategyContext) -> Result<(), StrategyError> {
        let answered = quantforge::Strategy::on_finish(self.strategy, ctx);
        self.finish_lines();
        answered
    }
}
