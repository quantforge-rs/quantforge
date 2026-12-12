//! The interpreter the crate's own tests name in `--python`: a stand-in for
//! the one of an environment that holds `quantforge-py`, which no leg of
//! these tests has. The binary starts it as it starts an interpreter, with
//! an interpreter's arguments, which it leaves unread, and it answers as
//! the worker of `quantforge_py` does: it is the library's own worker
//! (`run_worker_with`), with its frames and its sandbox, and everything on
//! the binary's side of them is what an operator's run goes through.
//!
//! It runs no Python. In the place of the bundle's class it drives the one
//! strategy the crate's tests have (`src/sdk/double.rs`), on the bars the
//! bundle's parameters number, as `on_bars.py` beside this file would in a
//! real interpreter.
//!
//! An `[[example]]` in name only: `cargo test` builds one beside the tests,
//! and nothing that installs or publishes the crate puts it in a user's
//! hands.

use std::path::Path;
use std::process::ExitCode;

use quantforge::protocol::ErrorCode;
use quantforge::server::{
    JobEnd, Prepared, Reporter, WorkerJob, WorkerMode, WorkerRuntime, WorkerSession, run_backtest,
    run_session, run_worker_with,
};
use quantforge::{
    Candle, ENGINE_VERSION, Strategy, StrategyContext, StrategyError, TargetPosition,
};
use serde_json::{Map, Value, json};

#[path = "../../../src/sdk/double.rs"]
mod double;

use double::OnBars;

fn main() -> ExitCode {
    match run_worker_with(std::io::stdin(), std::io::stdout(), &mut StandIn) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

/// What runs in a real interpreter's place.
struct StandIn;

impl WorkerRuntime for StandIn {
    fn prepare(&mut self, mode: &WorkerMode, _scratch: &Path) -> Result<Prepared, String> {
        if !matches!(mode, WorkerMode::Python { .. }) {
            return Err(format!("a stand-in for Python was started as {mode:?}"));
        }
        let runtime = json!({"engine": ENGINE_VERSION, "python": "3.12", "packages": {}});
        Ok(Prepared {
            runtime: Some(serde_json::from_value(runtime).map_err(|error| error.to_string())?),
            readable: Vec::new(),
        })
    }

    fn run(&mut self, job: &WorkerJob<'_>, reporter: &mut Reporter<'_>) -> JobEnd {
        match on_bars(job.params()) {
            Ok(mut strategy) => run_backtest(job, &mut strategy, reporter),
            Err(refused) => refused,
        }
    }

    fn session(&mut self, session: &mut WorkerSession<'_>, reporter: &mut Reporter<'_>) -> JobEnd {
        match on_bars(session.params()) {
            Ok(mut strategy) => run_session(session, &mut strategy, reporter),
            Err(refused) => refused,
        }
    }
}

/// The strategy a bundle's `params` describe, as `on_bars.py` takes them:
/// `long` and `flat`, the bars it decides on, and `fails_on`, the bar it
/// fails on. Any other parameter fails the run, as it fails the class's
/// `__init__`: a test that misspells one is told so.
fn on_bars(params: &Map<String, Value>) -> Result<OnBars, JobEnd> {
    let refuse = |what: String| JobEnd::failed(ErrorCode::InvalidRequest, what);
    let (mut long, mut flat, mut fails_on) = (Vec::new(), Vec::new(), None);
    for (name, value) in params {
        let numbers = || {
            let listed = value.as_array()?;
            let numbers = listed.iter().map(number).collect::<Option<Vec<_>>>()?;
            Some(numbers)
        };
        let taken = match name.as_str() {
            "long" => numbers().map(|bars| long = bars),
            "flat" => numbers().map(|bars| flat = bars),
            "fails_on" => number(value).map(|bar| fails_on = Some(bar)),
            _ => None,
        };
        taken.ok_or_else(|| refuse(format!("the strategy takes no {name}={value}")))?;
    }
    let mut strategy = OnBars::new(long, flat);
    strategy.fails_on = fails_on;
    Ok(strategy)
}

/// A bar's number.
fn number(value: &Value) -> Option<usize> {
    value.as_u64().and_then(|number| number.try_into().ok())
}
