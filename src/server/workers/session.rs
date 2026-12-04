//! A strategy that answers from a worker: one worker, started for one
//! strategy, which an engine outside it then drives one callback at a time.
//! The worker builds the strategy from its bundle and keeps it, with
//! whatever state it holds, for as long as the session lasts; its host
//! hands it each callback's state and bar, and takes back what the strategy
//! decided. Nothing else crosses: the engine, the store it journals to and
//! the exchange it reaches stay with the host, and the worker is the one a
//! job runs in, with the same sandbox and nothing of its host's
//! ([`super`]).
//!
//! [`StrategyWorker`] is the worker once it is ready, which says what it
//! offers before any bundle is handed to it, and [`StrategySession`] the
//! session opened on it: an engine's [`Strategy`]. A session has no limit on
//! its CPU time, its memory or how long it lasts, and ends when it is
//! dropped: the worker is killed and its scratch directory removed.
//!
//! What a worker says is not taken on trust: a failure's words are cut
//! short, and a frame no session's worker sends, or an answer to another
//! callback than the one asked, ends the session. A worker that stops ends
//! it too, with how it stopped, and so does the operator, through
//! [`Interrupts`], while a callback has not answered.
//!
//! - `callbacks`: the session as an engine's strategy, each callback asked
//!   of the worker and waited for, and each way a session ends.

mod callbacks;

use std::fmt;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use self::callbacks::Awaited;
use super::config::{WorkerMode, WorkerProgram};
use super::frames::{self, SessionFrame, ToWorker};
use super::isolation::Posture;
use super::pool::READY_PATIENCE;
use super::process::{self, Process};
use super::scratch::{self, ScratchRoot};
use crate::model::MarketId;
use crate::protocol::bundle::{Bundle, Runtime};
use crate::protocol::jobs::LogLevel;
use crate::sdk::StrategyError;

pub use self::callbacks::StrategySession;

/// How many times the operator has asked the run to stop. An interrupt
/// that comes while a callback has not answered ends that callback, and its
/// worker is stopped; one that comes while no callback is waiting is the
/// engine's to act on, and the callbacks after it are still asked.
///
/// A session asks for the count as it asks a callback, and again while it
/// waits for the answer. Whoever counts an interrupt on a thread of its
/// own may count it late: an engine that heard the same interrupt, stopped
/// its loop and went on to ask its strategy to finish would then have that
/// callback ended by the interrupt that was the engine's. A host whose
/// engine hears interrupts too makes its count with
/// [`Interrupts::heard_by`], which the session asks itself, where it
/// looks: what was heard before a callback was asked is counted before it.
#[derive(Clone, Default)]
pub struct Interrupts {
    asked: Arc<AtomicU64>,
    heard: Option<Arc<dyn Fn() -> u64 + Send + Sync>>,
}

impl Interrupts {
    /// No interrupt yet, and each one said with [`Interrupts::interrupt`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Interrupts counted where a session looks for them: `heard` says how
    /// many more times the operator has asked since it was last called.
    pub fn heard_by(heard: impl Fn() -> u64 + Send + Sync + 'static) -> Self {
        Self {
            asked: Arc::default(),
            heard: Some(Arc::new(heard)),
        }
    }

    /// Says that the operator has asked the run to stop, once more.
    pub fn interrupt(&self) {
        self.asked.fetch_add(1, Ordering::SeqCst);
    }

    /// How many times the operator has asked so far, with what was heard
    /// since the count was last asked for.
    pub fn count(&self) -> u64 {
        if let Some(heard) = &self.heard {
            self.asked.fetch_add(heard(), Ordering::SeqCst);
        }
        self.asked.load(Ordering::SeqCst)
    }
}

impl fmt::Debug for Interrupts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Interrupts")
            .field("asked", &self.asked.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

/// A line a session's strategy wrote, as its host is handed it.
#[derive(Clone, Copy, Debug)]
pub struct SessionLine<'a> {
    /// `info` for what it printed, `warning` for what it wrote to its
    /// standard error, `error` for a failure's traceback.
    pub level: LogLevel,
    /// The line, as the strategy worded it.
    pub message: &'a str,
    /// How many bytes its worker cut from its end.
    pub dropped_bytes: u64,
}

/// Where a session's lines go, each as it comes.
pub type SessionLines = Box<dyn for<'a> FnMut(SessionLine<'a>) + Send>;

/// The directory that holds a session's worker's scratch directory,
/// removed with everything in it once the worker has gone.
pub(super) struct Root(ScratchRoot);

impl Drop for Root {
    fn drop(&mut self) {
        self.0.remove();
    }
}

/// A worker started for one strategy session, ready and handed nothing
/// yet. Dropped, it is killed and its scratch directory removed.
pub struct StrategyWorker {
    // Dropped in this order: the worker goes before the directory around
    // its own.
    process: Process,
    posture: Posture,
    runtime: Option<Runtime>,
    root: Root,
}

impl StrategyWorker {
    /// Starts one worker of `program`, which runs what `mode` says, with a
    /// scratch directory of its own in `scratch_parent`, and waits until it
    /// is ready. It puts a worker's sandbox on itself and no limit: a
    /// session lasts as long as its run does.
    pub fn start(
        program: &WorkerProgram,
        mode: &WorkerMode,
        scratch_parent: &Path,
    ) -> io::Result<Self> {
        let root = Root(ScratchRoot::create(scratch_parent)?);
        let setup = ToWorker::Setup {
            build: frames::build(),
            mode: mode.clone(),
            cpu_secs: None,
            memory_bytes: None,
        };
        let worker = process::start(program, &setup, root.0.new_dir()?, READY_PATIENCE)?;
        Ok(Self {
            process: worker.process,
            posture: worker.posture,
            runtime: worker.runtime,
            root,
        })
    }

    /// What the worker enforces on itself.
    pub fn posture(&self) -> &Posture {
        &self.posture
    }

    /// The runtime a bundle is admitted against, or `None` where the
    /// worker runs none.
    pub fn runtime(&self) -> Option<&Runtime> {
        self.runtime.as_ref()
    }

    /// The worker's process.
    pub fn pid(&self) -> u32 {
        self.process.pid
    }

    /// Hands the worker `bundle`, which the caller admitted against
    /// [`StrategyWorker::runtime`], and has it build the bundle's strategy
    /// for `market`: the session, once the strategy is built. What the
    /// strategy writes goes to `lines`, and `interrupts` ends a callback
    /// that has not answered. A bundle whose strategy cannot be built
    /// fails here, in the runtime's words.
    pub fn open(
        mut self,
        bundle: &Bundle,
        market: &MarketId,
        lines: SessionLines,
        interrupts: &Interrupts,
    ) -> Result<StrategySession, StrategyError> {
        if self.runtime.is_none() {
            return Err(StrategyError::msg(
                "the strategy's worker offers no runtime to run a bundle on",
            ));
        }
        // Counted before the bundle is handed over: an interrupt that comes
        // from here on ends the wait for the strategy to be built.
        let asked = interrupts.count();
        let manifest = bundle.manifest();
        let entry = manifest.entry();
        let handed = scratch::write_bundle(&self.process.scratch, bundle).and_then(|()| {
            let frame = SessionFrame {
                market: market.clone(),
                entry: entry.to_string(),
                module: entry.module().to_string(),
                class: entry.class().to_string(),
                params: manifest.params().as_map().clone(),
                deps: manifest
                    .deps()
                    .iter()
                    .map(|(name, version)| (name.to_string(), version.to_string()))
                    .collect(),
            };
            match self.process.stdin.as_mut() {
                Some(stdin) => frames::write(stdin, &ToWorker::Session(Box::new(frame))),
                None => Err(io::Error::other("the worker has no input open")),
            }
        });
        let mut session = StrategySession::over(
            self.process,
            self.root,
            entry.to_string(),
            market.clone(),
            lines,
            interrupts.clone(),
        );
        if let Err(failure) = handed {
            return Err(StrategyError::msg(session.end(format!(
                "the strategy's bundle could not be handed to its worker: {failure}"
            ))));
        }
        match session.wait(Awaited::Opened, "was built", asked) {
            Ok(_) => Ok(session),
            Err(why) => Err(StrategyError::msg(why)),
        }
    }
}

impl fmt::Debug for StrategyWorker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StrategyWorker")
            .field("pid", &self.process.pid)
            .field("posture", &self.posture)
            .finish_non_exhaustive()
    }
}
