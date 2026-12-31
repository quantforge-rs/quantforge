//! A worker's process: started from this binary, or from the Python
//! interpreter Python bundles run on, with nothing of the server's but
//! three pipes and the variables its program names, its frames and the end
//! of its standard error read on threads of their own, and, once it stops,
//! why. On Unix a worker
//! is killed with its process group, so that a process it started goes too
//! unless it left the group, which the seccomp filter refuses on Linux
//! where it holds; on Windows only the worker itself is killed. A worker
//! in a container is the process of its engine's client here: its
//! container is killed first, by its name, and every process in it.

use std::io::{self, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::container::{self, Container};
use super::frames::{self, FromWorker, MOST_FROM_WORKER, ToWorker};
use super::isolation::Posture;
use super::profile::Launch;
use super::scratch;
use crate::protocol::bundle::Runtime;

/// The most bytes kept of what a worker writes to its standard error: its
/// last, which say why it stopped.
const STDERR_KEPT: usize = 64 << 10;

/// How many of a worker's frames wait to be taken at most. A worker that
/// writes faster than its server takes waits on its pipe: however much a
/// job says, the server holds this many frames of it and no more.
const FRAMES_AHEAD: usize = 8;

/// What a Rust process prints as it aborts for want of memory.
pub(super) const ALLOCATION_FAILED: &str = "memory allocation of ";

/// A worker that is ready for its job.
#[derive(Debug)]
pub(super) struct Worker {
    pub(super) process: Process,
    pub(super) posture: Posture,
    pub(super) runtime: Option<Runtime>,
}

/// A worker's process, its pipes and its scratch directory, all of which
/// go once it is retired or dropped.
#[derive(Debug)]
pub(super) struct Process {
    child: Child,
    pub(super) pid: u32,
    /// Open until the job ends: the worker reads its end as the server's.
    pub(super) stdin: Option<ChildStdin>,
    pub(super) frames: Receiver<io::Result<FromWorker>>,
    stderr: Arc<Mutex<Vec<u8>>>,
    stderr_done: Receiver<()>,
    pub(super) scratch: PathBuf,
    /// Its container, where it has one, until the engine is asked to kill
    /// it; and after that where it is still to be removed by its name: it
    /// never said it was ready, or the engine would not kill it.
    container: Option<Container>,
    unremoved: Option<Container>,
    ready: bool,
    /// Whether it runs in a container: its engine's client says how it stopped.
    contained: bool,
    retired: bool,
}

/// Starts the worker `launch` describes in `scratch`, sends it `setup`, and
/// waits up to `patience` for it to say it is ready.
pub(super) fn start(
    launch: &Launch<'_>,
    setup: &ToWorker,
    scratch: PathBuf,
    patience: Duration,
) -> io::Result<Worker> {
    let (mut command, container) = launch.command(&scratch);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    own_group(&mut command);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            scratch::wipe(&scratch);
            return Err(launch.unstarted(error));
        }
    };
    let pid = child.id();
    let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let kept = Arc::new(Mutex::new(Vec::new()));
    let (stderr_ended, stderr_done) = mpsc::channel();
    let (sender, frames) = frames_ahead();
    let mut process = Process {
        child,
        pid,
        stdin,
        frames,
        stderr: Arc::clone(&kept),
        stderr_done,
        scratch,
        contained: container.is_some(),
        container,
        unremoved: None,
        ready: false,
        retired: false,
    };
    let (Some(stdout), Some(stderr)) = (stdout, stderr) else {
        return Err(io::Error::other("the worker's pipes were not opened"));
    };
    read_frames(stdout, sender)?;
    keep_stderr(stderr, kept, stderr_ended)?;
    let Some(stdin) = process.stdin.as_mut() else {
        return Err(io::Error::other("the worker's input was not opened"));
    };
    if let Err(error) = frames::write(stdin, setup) {
        // A program that is no worker can be gone before it is written
        // to: that it stopped, and what it said, is what to report then,
        // never what its pipe says of a reader that is no longer there.
        let gone = (error.kind() == io::ErrorKind::BrokenPipe)
            .then(|| process.stopped(Duration::from_secs(1)))
            .flatten();
        return Err(match gone {
            Some(status) => process.stopped_as_it_started(Some(status)),
            None => error,
        });
    }
    match process.frames.recv_timeout(patience) {
        Ok(Ok(FromWorker::Ready {
            build,
            posture,
            runtime,
            ..
        })) => {
            if build != frames::build() {
                return Err(io::Error::other(format!(
                    "the worker is {build}, not {}",
                    frames::build()
                )));
            }
            process.ready = true;
            Ok(Worker {
                process,
                posture,
                runtime,
            })
        }
        Ok(Ok(_)) => Err(io::Error::other(
            "the worker spoke of a job before it was ready",
        )),
        Ok(Err(error)) => Err(error),
        Err(RecvTimeoutError::Timeout) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("the worker was not ready within {} s", patience.as_secs()),
        )),
        Err(RecvTimeoutError::Disconnected) => {
            let status = process.stopped(Duration::from_secs(1));
            Err(process.stopped_as_it_started(status))
        }
    }
}

/// Its own process group: a signal for the server's, such as the Ctrl-C a
/// terminal sends, never reaches a worker, nor the client of a container's
/// engine, which would send it on; and on Unix a worker is killed with
/// every process it started that is still in the group.
fn own_group(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }
}

/// Where a worker's frames wait until its server takes them: room for
/// `FRAMES_AHEAD`, so that whoever reads them in waits once it is full.
fn frames_ahead() -> (
    SyncSender<io::Result<FromWorker>>,
    Receiver<io::Result<FromWorker>>,
) {
    mpsc::sync_channel(FRAMES_AHEAD)
}

/// Reads the worker's frames as they come, until its output ends or a
/// frame cannot be read, and sends each on.
fn read_frames(
    stdout: impl Read + Send + 'static,
    sender: SyncSender<io::Result<FromWorker>>,
) -> io::Result<()> {
    std::thread::Builder::new()
        .name("worker-frames".to_string())
        .spawn(move || {
            let mut stdout = BufReader::new(stdout);
            loop {
                match frames::read(&mut stdout, MOST_FROM_WORKER) {
                    Ok(Some(frame)) => {
                        if sender.send(Ok(frame)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        let _ = sender.send(Err(error));
                        break;
                    }
                }
            }
        })
        .map(drop)
}

/// Keeps the last `STDERR_KEPT` bytes of the worker's standard error, and
/// says when it ends.
fn keep_stderr(
    mut stderr: impl Read + Send + 'static,
    kept: Arc<Mutex<Vec<u8>>>,
    ended: mpsc::Sender<()>,
) -> io::Result<()> {
    std::thread::Builder::new()
        .name("worker-stderr".to_string())
        .spawn(move || {
            let mut chunk = [0_u8; 8192];
            loop {
                match stderr.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(read) => {
                        let mut kept = kept.lock().unwrap_or_else(PoisonError::into_inner);
                        kept.extend_from_slice(&chunk[..read]);
                        let excess = kept.len().saturating_sub(STDERR_KEPT);
                        kept.drain(..excess);
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            let _ = ended.send(());
        })
        .map(drop)
}

impl Process {
    /// Kills it, and on Unix every process in its group; and first its
    /// container, by its name and once, even where its client has ended:
    /// a killed client leaves its container running, and a job in it need
    /// not end because its input has.
    pub(super) fn kill(&mut self) {
        if let Some(container) = self.container.take() {
            let killed = container.kill();
            self.unremoved = (!self.ready || !killed).then_some(container);
        }
        #[cfg(unix)]
        if let Some(group) = i32::try_from(self.pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
        let _ = self.child.kill();
    }

    /// How it stopped, once it has, waiting up to `patience`; `None` if it
    /// still runs.
    pub(super) fn stopped(&mut self, patience: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + patience;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => return None,
            }
        }
    }

    /// The end of what it wrote to its standard error, once that has ended
    /// or `patience` has passed.
    pub(super) fn said(&self, patience: Duration) -> String {
        let _ = self.stderr_done.recv_timeout(patience);
        self.stderr_tail()
    }

    /// What is said of a worker that was gone before it was ready: how it
    /// stopped, where it has, and the end of what it wrote to its standard
    /// error.
    fn stopped_as_it_started(&self, status: Option<ExitStatus>) -> io::Error {
        let said = self.said(Duration::from_millis(500));
        io::Error::other(format!(
            "the worker stopped as it started ({}): {}",
            status.map_or_else(|| "still running".to_string(), |status| status.to_string()),
            said.trim()
        ))
    }

    fn stderr_tail(&self) -> String {
        let kept = self.stderr.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&kept).into_owned()
    }

    /// Kills it, waits for it, and removes its scratch directory.
    pub(super) fn retire(&mut self) {
        if self.retired {
            return;
        }
        self.retired = true;
        self.kill();
        let _ = self.child.wait();
        if let Some(container) = self.unremoved.take() {
            container.remove();
        }
        self.stdin = None;
        scratch::wipe(&self.scratch);
    }

    /// Why it stopped before it finished its job, from how it stopped and
    /// what it wrote last; in a container, as its engine's client says.
    pub(super) fn why(&self, status: ExitStatus, said: &str) -> Stop {
        self.contained
            .then(|| container::stopped(status.code(), said))
            .flatten()
            .unwrap_or_else(|| why(status, said))
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.retire();
    }
}

/// Why a worker stopped before it finished its job, from how it stopped and
/// the end of what it wrote to its standard error.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Stop {
    /// Its CPU time ran out.
    #[cfg_attr(not(unix), allow(dead_code))]
    Cpu,
    /// An allocation failed at its memory limit.
    #[cfg_attr(not(unix), allow(dead_code))]
    Memory,
    /// Anything else, said as a clause.
    Crash(String),
}

fn why(status: ExitStatus, said: &str) -> Stop {
    #[cfg(unix)]
    {
        use rustix::process::Signal;
        use std::os::unix::process::ExitStatusExt;

        if let Some(signal) = status.signal() {
            if signal == Signal::XCPU.as_raw() {
                return Stop::Cpu;
            }
            if signal == Signal::ABORT.as_raw() && said.contains(ALLOCATION_FAILED) {
                return Stop::Memory;
            }
            return Stop::Crash(format!(
                "it was stopped by signal {signal}{}",
                signal_name(signal)
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = said;
    match status.code() {
        Some(code) => Stop::Crash(format!("it exited with status {code}")),
        None => Stop::Crash("it stopped".to_string()),
    }
}

#[cfg(unix)]
fn signal_name(signal: i32) -> &'static str {
    use rustix::process::Signal;

    [
        (Signal::KILL, " (SIGKILL)"),
        (Signal::SEGV, " (SIGSEGV)"),
        (Signal::BUS, " (SIGBUS)"),
        (Signal::ILL, " (SIGILL)"),
        (Signal::FPE, " (SIGFPE)"),
        (Signal::ABORT, " (SIGABRT)"),
        (Signal::TERM, " (SIGTERM)"),
        (Signal::SYS, " (SIGSYS)"),
        (Signal::XFSZ, " (SIGXFSZ)"),
    ]
    .into_iter()
    .find_map(|(known, name)| (known.as_raw() == signal).then_some(name))
    .unwrap_or("")
}

#[cfg(all(test, unix))]
mod tests;
