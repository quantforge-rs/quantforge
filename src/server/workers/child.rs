//! The worker's side: the process this binary becomes when a server starts
//! it with the `worker` command, and the one a Python worker runs through
//! `quantforge_py`. It reads its setup, readies its runtime, puts its
//! limits and sandbox on itself before any job's code runs, says it is
//! ready, runs the one job it is handed, says how it ended, a backtest's
//! rows first, and exits. Once it holds its job, the end of its input means
//! that the server has gone or given up on the job, and it exits at once.
//!
//! Handed a session in a job's place, it builds the session's strategy and
//! answers one callback after another for as long as its host asks: the
//! host stops it when the run is over, and the end of its input ends it at
//! once, in the middle of a callback too.

use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::sync::mpsc::{self, Receiver};

use super::backtest::Ended;
use super::config::WorkerMode;
use super::frames::{
    self, CallFrame, Finished, FromWorker, MOST_TO_WORKER, ROWS_PER_FRAME, ToWorker,
};
use super::isolation::{self, Limits};
use super::report::Reporter;
use super::runtime::{JobEnd, Prepared, WorkerJob, WorkerRuntime, WorkerSession, candle};
use super::synthetic::{self, Seen};
use crate::model::Candle;
use crate::protocol::ErrorCode;
use crate::server::jobs::NO_RUNTIME;

/// The first argument a worker runs itself again under, once it has marked
/// what it was given to close: a worker that sees it never runs itself
/// again.
#[cfg(unix)]
const SHED: &str = "quantforge-worker";

/// Why a worker stopped without running a job to its end.
#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    /// Descriptors it was given stayed open after it ran itself again.
    #[error("the worker still holds descriptors {open:?} after closing every one but its pipes")]
    Descriptors {
        /// The descriptors still open.
        open: Vec<u64>,
    },
    /// The frames to or from what started it failed.
    #[error("the worker's frames failed: {0}")]
    Frames(#[from] io::Error),
    /// What started it, a server or a command, is of another build.
    #[error(
        "this worker is {worker}, and was started by {server}; a worker runs only for a QuantForge of its own build"
    )]
    Build {
        /// The build that started the worker.
        server: String,
        /// This worker's.
        worker: String,
    },
    /// Its runtime could not be readied.
    #[error("the worker's runtime could not be readied: {0}")]
    Runtime(String),
    /// A frame came out of turn.
    #[error("the worker was sent a {got} frame where it expected {expected}")]
    OutOfTurn {
        /// The frame that came.
        got: &'static str,
        /// The frame the worker waited for.
        expected: &'static str,
    },
}

/// Runs this process as a job's worker, reading frames from `input`, its
/// standard input, and writing them to `output`, its standard output, which
/// nothing else may write to. Returns once it has said how its job ended,
/// or when the server goes away before handing it one. It runs no Python:
/// in the synthetic mode it runs the tests' workloads, and in any other it
/// offers no runtime.
pub fn run_worker<R, W>(input: R, output: W) -> Result<(), WorkerError>
where
    R: Read + Send + 'static,
    W: Write + Send,
{
    #[cfg(unix)]
    shed_descriptors()?;
    run_worker_with(input, output, &mut BuiltIn::default())
}

/// Runs this process as a job's worker, as [`run_worker`] does, with
/// `runtime` readying itself for the server's setup and running the job.
/// The caller has left the process no descriptor but its pipes, and starts
/// no thread before this returns: the sandbox covers the threads started
/// after it.
pub fn run_worker_with<R, W>(
    input: R,
    output: W,
    runtime: &mut dyn WorkerRuntime,
) -> Result<(), WorkerError>
where
    R: Read + Send + 'static,
    W: Write + Send,
{
    let mut input = BufReader::new(input);
    let mut output = BufWriter::new(output);
    let Some(first) = frames::read::<_, serde_json::Value>(&mut input, MOST_TO_WORKER)? else {
        return Ok(());
    };
    // The build is read before the rest of the frame, which another build
    // may write in a form this one does not read: a worker of another
    // build says that it is one, never that a frame failed.
    let named = |member: &str| first.get(member).and_then(serde_json::Value::as_str);
    if let (Some("setup"), Some(build)) = (named("type"), named("build")) {
        if build != frames::build() {
            return Err(WorkerError::Build {
                server: build.to_string(),
                worker: frames::build(),
            });
        }
    }
    let setup: ToWorker = serde_json::from_value(first)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let ToWorker::Setup {
        mode,
        cpu_secs,
        memory_bytes,
        ..
    } = setup
    else {
        return Err(out_of_turn(&setup, "setup"));
    };
    let scratch = std::env::current_dir()?;
    let Prepared {
        runtime: offered,
        readable,
    } = runtime
        .prepare(&mode, &scratch)
        .map_err(WorkerError::Runtime)?;
    let posture = isolation::isolate(
        Limits {
            cpu_secs,
            memory_bytes,
        },
        &scratch,
        &readable,
    );
    frames::write(
        &mut output,
        &FromWorker::Ready {
            build: frames::build(),
            pid: std::process::id(),
            posture: posture.clone(),
            runtime: offered,
        },
    )?;

    let Some(handed) = frames::read::<_, ToWorker>(&mut input, MOST_TO_WORKER)? else {
        return Ok(());
    };
    let job = match handed {
        ToWorker::Job(job) => job,
        ToWorker::Session(session) => {
            let mut held = WorkerSession {
                frame: &session,
                scratch: &scratch,
                calls: calls(input)?,
            };
            let mut reporter = Reporter::new(&mut output);
            let ended = runtime.session(&mut held, &mut reporter);
            say(&mut output, ended.0)?;
            return Ok(());
        }
        other => return Err(out_of_turn(&other, "job or session")),
    };
    let candles = read_candles(&mut input, job.bars)?;
    watch(input)?;
    // What the job says while it runs goes out as it says it.
    let mut reporter = Reporter::new(&mut output);
    let held = WorkerJob {
        frame: &job,
        candles: &candles,
        posture: &posture,
        scratch: &scratch,
    };
    let ended = runtime.run(&held, &mut reporter);
    say(&mut output, ended.0)?;
    Ok(())
}

/// What this binary runs a job in: the synthetic workloads, in the
/// synthetic mode, which sees what the worker was given before its sandbox
/// hides it; in any other mode, nothing, and the job fails as it starts.
#[derive(Default)]
struct BuiltIn {
    seen: Option<Seen>,
}

impl WorkerRuntime for BuiltIn {
    fn prepare(&mut self, mode: &WorkerMode, scratch: &Path) -> Result<Prepared, String> {
        if matches!(mode, WorkerMode::Synthetic { .. }) {
            self.seen = Some(Seen::now(scratch));
        }
        Ok(Prepared {
            runtime: mode.runtime(),
            readable: Vec::new(),
        })
    }

    fn run(&mut self, job: &WorkerJob<'_>, reporter: &mut Reporter<'_>) -> JobEnd {
        match &self.seen {
            Some(seen) => JobEnd(synthetic::run(
                job.frame,
                job.candles,
                seen,
                job.posture,
                reporter,
            )),
            None => JobEnd::failed(ErrorCode::Unavailable, NO_RUNTIME),
        }
    }

    fn session(&mut self, session: &mut WorkerSession<'_>, reporter: &mut Reporter<'_>) -> JobEnd {
        match &self.seen {
            Some(_) => synthetic::session(session, reporter),
            None => JobEnd::failed(ErrorCode::Unavailable, NO_RUNTIME),
        }
    }
}

/// Says how the job ended: a backtest's trades and equity curve first, a
/// frame per run of rows, then the one `finished` frame.
fn say<W: Write>(output: &mut W, ended: Ended) -> io::Result<()> {
    let outcome = match ended {
        Ended::Said(outcome) => outcome,
        Ended::Backtest(result) => {
            for rows in result.trades.chunks(ROWS_PER_FRAME) {
                let rows = rows.iter().map(Into::into).collect();
                frames::write(output, &FromWorker::Trades { rows })?;
            }
            for rows in result.equity.chunks(ROWS_PER_FRAME) {
                let rows = rows.iter().map(Into::into).collect();
                frames::write(output, &FromWorker::Equity { rows })?;
            }
            Finished::Backtest {
                metrics: result.metrics,
            }
        }
    };
    frames::write(output, &FromWorker::Finished { outcome })
}

/// Leaves the worker no descriptor but its three pipes, before it reads or
/// runs anything: one its server held without close-on-exec as it started
/// the worker, whether given to the server or still being opened by another
/// of its threads, would reach the job past its sandbox. The worker marks
/// every such descriptor to close on exec and runs itself again, in place,
/// as the same worker; the kernel closes them.
#[cfg(unix)]
fn shed_descriptors() -> Result<(), WorkerError> {
    use std::os::unix::process::CommandExt;

    let again = std::env::args_os()
        .next()
        .is_some_and(|first| first == SHED);
    let given = isolation::descriptors()
        .map(|open| open.into_iter().filter(|&fd| fd > 2).collect::<Vec<_>>());
    match given {
        Some(open) if open.is_empty() => return Ok(()),
        Some(open) if again => return Err(WorkerError::Descriptors { open }),
        None if again => return Ok(()),
        _ => {}
    }
    close_fds::set_fds_cloexec(3, &[]);
    let failed = std::process::Command::new(std::env::current_exe()?)
        .args(std::env::args_os().skip(1))
        .arg0(SHED)
        .exec();
    Err(failed.into())
}

/// The job's candles, from the `candles` frames that follow it.
fn read_candles<R: Read>(input: &mut R, bars: u64) -> Result<Vec<Candle>, WorkerError> {
    let expected = usize::try_from(bars).unwrap_or(usize::MAX);
    let mut candles = Vec::with_capacity(expected.min(1 << 20));
    while candles.len() < expected {
        let frame = frames::read::<_, ToWorker>(input, MOST_TO_WORKER)?
            .ok_or(io::Error::from(io::ErrorKind::UnexpectedEof))?;
        let ToWorker::Candles { bars } = frame else {
            return Err(out_of_turn(&frame, "candles"));
        };
        candles.extend(bars.into_iter().map(candle));
    }
    if candles.len() > expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("the server sent {} bars, not {expected}", candles.len()),
        )
        .into());
    }
    Ok(candles)
}

/// Reads the session's `call` frames as they come, each handed on once the
/// one before it was taken, and ends the process once `input` ends: the
/// host closes it only when it has gone, or has given up on the session,
/// and a strategy in the middle of a callback is not waited for.
fn calls<R: Read + Send + 'static>(mut input: R) -> io::Result<Receiver<io::Result<CallFrame>>> {
    let (sender, receiver) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("host-calls".to_string())
        .spawn(move || {
            loop {
                let call = match frames::read::<_, ToWorker>(&mut input, MOST_TO_WORKER) {
                    Ok(Some(ToWorker::Call(call))) => Ok(call),
                    Ok(Some(other)) => Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("a {} frame where a call was expected", name(&other)),
                    )),
                    // The host has gone, between two frames or inside one.
                    Ok(None) => break,
                    Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => break,
                    Err(error) => Err(error),
                };
                // What cannot be read is the session's to say, and its
                // last: the session ends the worker.
                let unread = call.is_err();
                if sender.send(call).is_err() || unread {
                    return;
                }
            }
            std::process::exit(0);
        })?;
    Ok(receiver)
}

/// Ends the process once `input` ends: the server closes it only when it
/// has gone, or has given up on the job.
fn watch<R: Read + Send + 'static>(mut input: R) -> io::Result<()> {
    std::thread::Builder::new()
        .name("server-watch".to_string())
        .spawn(move || {
            let mut ignored = [0_u8; 512];
            loop {
                match input.read(&mut ignored) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            std::process::exit(0);
        })
        .map(drop)
}

fn out_of_turn(frame: &ToWorker, expected: &'static str) -> WorkerError {
    WorkerError::OutOfTurn {
        got: name(frame),
        expected,
    }
}

/// The frame's name, as its `type` writes it.
fn name(frame: &ToWorker) -> &'static str {
    match frame {
        ToWorker::Setup { .. } => "setup",
        ToWorker::Job(_) => "job",
        ToWorker::Candles { .. } => "candles",
        ToWorker::Session(_) => "session",
        ToWorker::Call(_) => "call",
    }
}
