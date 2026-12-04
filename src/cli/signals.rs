//! The operator's requests to stop a command that runs until it is
//! stopped: Ctrl-C and, on Unix, SIGTERM, which service managers and
//! container runtimes send. `trade run`, `data sync`, `monitor watch` and
//! `trade close` listen from before their first request until the process
//! ends, and count each signal in the `Interrupts` their engine checks, and
//! a Python strategy's session too: from then on neither signal has its
//! default action, which ends the process where it stands.

use anyhow::{Context, Result};
use quantforge::Interrupts;

/// Listens for the signals that stop a command, from now until the process
/// ends, and counts each in the interrupts returned. A task of its own
/// counts them: the engine and a strategy's session check the same count,
/// so they agree on which signal stopped the run.
pub(crate) fn listen() -> Result<Interrupts> {
    let mut signals = Signals::register().context("failed to listen for Ctrl-C")?;
    let interrupts = Interrupts::new();
    let counted = interrupts.clone();
    tokio::spawn(async move {
        while signals.recv().await {
            counted.interrupt();
        }
    });
    Ok(interrupts)
}

/// SIGINT, which Ctrl-C sends, and SIGTERM.
#[cfg(unix)]
struct Signals {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl Signals {
    /// Installs the handlers now, not at the first wait.
    fn register() -> std::io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    /// Waits for the next signal, and says whether one came: never, once
    /// neither stream can bring one.
    async fn recv(&mut self) -> bool {
        tokio::select! {
            Some(()) = self.interrupt.recv() => true,
            Some(()) = self.terminate.recv() => true,
            else => false,
        }
    }
}

/// Ctrl-C, on Windows, which has no SIGTERM.
#[cfg(windows)]
struct Signals {
    ctrl_c: tokio::signal::windows::CtrlC,
}

#[cfg(windows)]
impl Signals {
    /// Installs the handler now, not at the first wait.
    fn register() -> std::io::Result<Self> {
        Ok(Self {
            ctrl_c: tokio::signal::windows::ctrl_c()?,
        })
    }

    /// Waits for the next Ctrl-C, and says whether one came.
    async fn recv(&mut self) -> bool {
        self.ctrl_c.recv().await.is_some()
    }
}
