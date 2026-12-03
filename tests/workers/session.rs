//! A strategy session: one worker started for one strategy, which its host
//! asks one callback at a time, as a dry run of a Python strategy does.
//! The worker is this build's binary in the synthetic mode, whose session
//! strategy is described by its bundle's parameters: what each callback is
//! handed and what it answers, a strategy that cannot be built, a callback
//! that fails, a worker that stops, an operator's interrupt, and what is
//! left once a session is dropped.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use quantforge::protocol::jobs::LogLevel;
use quantforge::server::{
    Guard, Interrupts, SessionLines, StrategySession, StrategyWorker, WorkerMode,
};
use quantforge::{
    Candle, ExchangeId, Interval, MarketId, Strategy, StrategyContext, StrategyError, Symbol,
    TargetPosition,
};
use rust_decimal::Decimal;
use tempfile::TempDir;

#[cfg(unix)]
use crate::support::until;
use crate::support::{MINUTE, Pool, T, bundle, program, roomy, runtime, try_kill};

/// How long a test waits for a session, which has no limit of its own.
const PATIENCE: Duration = Duration::from_secs(30);

fn market() -> MarketId {
    MarketId::new(
        ExchangeId::BinanceSpot,
        Symbol::new("BTCUSDT").expect("a symbol"),
        Interval::M1,
    )
}

fn decimal(text: &str) -> Decimal {
    text.parse().expect("a decimal")
}

/// The bar `index` minutes after `T`, every price `close`.
fn bar(index: i64, close: &str) -> Candle {
    let close = decimal(close);
    Candle {
        open_time_ms: T + index * MINUTE,
        close_time_ms: T + (index + 1) * MINUTE - 1,
        open: close,
        high: close,
        low: close,
        close,
        volume: decimal("0.17235000"),
        trades: (index % 2 == 0).then_some(7),
    }
}

/// A callback's context at `now_ms`, holding `position_qty`.
fn ctx(now_ms: i64, position_qty: &str) -> StrategyContext {
    StrategyContext {
        market: market(),
        now_ms,
        cash: Decimal::ZERO,
        position_qty: decimal(position_qty),
    }
}

/// Runs `body`, and where it has not returned within `PATIENCE` kills the
/// worker `pid` from outside, at which whatever waits for it ends: a
/// session has no limit, and a test's every wait is bounded.
fn bounded<T: Send>(pid: u32, body: impl FnOnce() -> T + Send) -> T {
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let ran = scope.spawn(|| {
            let ran = body();
            done.store(true, Ordering::Release);
            ran
        });
        let deadline = Instant::now() + PATIENCE;
        while !done.load(Ordering::Acquire) && !ran.is_finished() {
            if Instant::now() >= deadline {
                try_kill(pid);
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        ran.join().expect("the session's thread")
    })
}

/// The lines a session's strategy wrote, as its host was handed them.
type Lines = Arc<Mutex<Vec<(LogLevel, String)>>>;

/// A session opened on a synthetic worker, with what its strategy writes
/// and the directory its worker's scratch directory is made in.
struct Opened {
    session: StrategySession,
    lines: Lines,
    interrupts: Interrupts,
    parent: TempDir,
}

impl Opened {
    fn said(&self) -> Vec<String> {
        self.lines
            .lock()
            .expect("the lines")
            .iter()
            .map(|(_, line)| line.clone())
            .collect()
    }
}

fn sink() -> (Lines, SessionLines) {
    let lines = Lines::default();
    let taken = Arc::clone(&lines);
    let sink: SessionLines = Box::new(move |line| {
        taken
            .lock()
            .expect("the lines")
            .push((line.level, line.message.to_string()));
    });
    (lines, sink)
}

/// Starts a synthetic worker and opens a session with the strategy `params`
/// describe, or says why it did not open.
fn open(params: &str) -> Result<Opened, StrategyError> {
    open_heeding(params, Interrupts::new())
}

/// The same, with the interrupts the session is to heed.
fn open_heeding(params: &str, interrupts: Interrupts) -> Result<Opened, StrategyError> {
    let parent = tempfile::tempdir().expect("a directory");
    let worker = StrategyWorker::start(
        &program(),
        &WorkerMode::Synthetic { runtime: runtime() },
        parent.path(),
    )
    .expect("a started worker");
    let (lines, sink) = sink();
    let pid = worker.pid();
    let session = bounded(pid, || {
        worker.open(&bundle(params), &market(), sink, &interrupts)
    })?;
    Ok(Opened {
        session,
        lines,
        interrupts,
        parent,
    })
}

/// How many entries `dir` holds.
fn entries(dir: &Path) -> usize {
    std::fs::read_dir(dir).expect("the directory").count()
}

/// Waits until the process `pid` no longer runs, where a process can be
/// asked for by its number.
fn gone(pid: u32) {
    #[cfg(unix)]
    until("worker gone", || {
        (!crate::support::alive(pid)).then_some(())
    });
    #[cfg(not(unix))]
    let _ = pid;
}

#[test]
fn a_session_is_handed_each_callback_exactly_and_answers_what_its_strategy_decided() {
    let mut opened = open("fast = 1\nslow = 2\nsay = true").expect("a session");
    let pid = opened.session.pid();
    // Named by the bundle's entry, the name its run is recorded under.
    assert_eq!(opened.session.name(), "strategy.py:Hold");
    let answers = bounded(pid, || {
        let session = &mut opened.session;
        session.on_start(&ctx(5, "0")).expect("a start");
        let mut answers = Vec::new();
        // A close above the one before it asks for the position, one below
        // for none, and an equal one for nothing: the strategy's state
        // lives in the worker from one callback to the next.
        for (index, close, held) in [
            (0, "100.10", "0"),
            (1, "100.10", "0"),
            (2, "100.2000", "0"),
            (3, "99.5", "0.0080"),
        ] {
            let candle = bar(index, close);
            let answer = session
                .on_bar(&ctx(candle.close_time_ms, held), &candle)
                .expect("a bar");
            answers.push(answer);
        }
        session.on_finish(&ctx(9, "0")).expect("a finish");
        answers
    });
    assert_eq!(
        answers,
        [
            None,
            None,
            Some(TargetPosition::LongAllIn),
            Some(TargetPosition::Flat)
        ]
    );
    // What each callback was handed, as the strategy wrote it down: every
    // decimal with its scale, an unknown trade count as none.
    let c = |index: i64| T + (index + 1) * MINUTE - 1;
    let o = |index: i64| T + index * MINUTE;
    assert_eq!(
        opened.said(),
        [
            "on_start market=binance_spot BTCUSDT 1m now_ms=5 cash=0 position_qty=0".to_string(),
            format!(
                "on_bar market=binance_spot BTCUSDT 1m now_ms={} cash=0 position_qty=0 \
                 bar={} {} 100.10 100.10 100.10 100.10 0.17235000 Some(7)",
                c(0),
                o(0),
                c(0)
            ),
            format!(
                "on_bar market=binance_spot BTCUSDT 1m now_ms={} cash=0 position_qty=0 \
                 bar={} {} 100.10 100.10 100.10 100.10 0.17235000 None",
                c(1),
                o(1),
                c(1)
            ),
            format!(
                "on_bar market=binance_spot BTCUSDT 1m now_ms={} cash=0 position_qty=0 \
                 bar={} {} 100.2000 100.2000 100.2000 100.2000 0.17235000 Some(7)",
                c(2),
                o(2),
                c(2)
            ),
            format!(
                "on_bar market=binance_spot BTCUSDT 1m now_ms={} cash=0 position_qty=0.0080 \
                 bar={} {} 99.5 99.5 99.5 99.5 0.17235000 None",
                c(3),
                o(3),
                c(3)
            ),
            "on_finish market=binance_spot BTCUSDT 1m now_ms=9 cash=0 position_qty=0".to_string(),
        ]
    );
    assert!(
        opened
            .lines
            .lock()
            .expect("the lines")
            .iter()
            .all(|(level, _)| *level == LogLevel::Info)
    );
}

#[test]
fn a_sessions_worker_has_a_workers_sandbox_and_no_limit() {
    let parent = tempfile::tempdir().expect("a directory");
    let worker = StrategyWorker::start(
        &program(),
        &WorkerMode::Synthetic { runtime: runtime() },
        parent.path(),
    )
    .expect("a started worker");
    assert_eq!(worker.runtime(), Some(&runtime()));
    // No limit was asked for, so none holds, whatever the system has.
    let posture = worker.posture();
    for guard in [&posture.cpu, &posture.memory] {
        assert!(
            matches!(guard, Guard::Unenforced { .. }),
            "a session has no limit, and its worker says {guard:?}"
        );
    }
    assert!(
        posture.to_string().starts_with("cpu none, memory none, "),
        "{posture}"
    );
    // The sandbox is a job's worker's: what holds there holds here.
    let pool = Pool::start(1, roomy());
    assert_eq!(posture.network, pool.pool.posture().network);
    assert_eq!(posture.files, pool.pool.posture().files);
    // One scratch directory of its own, in a directory of the host's.
    assert_eq!(entries(parent.path()), 1);
    drop(worker);
    assert_eq!(entries(parent.path()), 0, "nothing is left of a worker");
}

#[test]
fn a_strategy_that_cannot_be_built_fails_the_session_as_it_opens() {
    let refused = match open("fast = 5\nslow = 2") {
        Ok(_) => panic!("a strategy whose windows cannot cross was built"),
        Err(refused) => refused,
    };
    assert_eq!(
        refused.to_string(),
        "the strategy cannot be built: fast window must be smaller than slow window"
    );
}

#[test]
fn a_worker_that_runs_nothing_fails_a_session_for_want_of_a_runtime() {
    let parent = tempfile::tempdir().expect("a directory");
    let worker = StrategyWorker::start(&program(), &WorkerMode::NoRuntime, parent.path())
        .expect("a started worker");
    assert_eq!(worker.runtime(), None);
    let (_, sink) = sink();
    let pid = worker.pid();
    let refused = bounded(pid, || {
        worker.open(
            &bundle("fast = 1\nslow = 2"),
            &market(),
            sink,
            &Interrupts::new(),
        )
    })
    .expect_err("no runtime");
    assert_eq!(
        refused.to_string(),
        "the strategy's worker offers no runtime to run a bundle on"
    );
    // Refused before anything was handed over, and the worker is gone.
    assert_eq!(entries(parent.path()), 0);
}

#[test]
fn a_callback_that_fails_ends_the_session_in_the_strategys_words() {
    let mut opened =
        open("fail_at = 2\nmessage = \"ZeroDivisionError: division by zero\"").expect("a session");
    let pid = opened.session.pid();
    let (first, failed, after) = bounded(pid, || {
        let session = &mut opened.session;
        let first = session.on_bar(&ctx(1, "0"), &bar(0, "100"));
        let failed = session.on_bar(&ctx(2, "0"), &bar(1, "101"));
        // Nothing is asked of a session that is over.
        let after = session.on_finish(&ctx(3, "0"));
        (first, failed, after)
    });
    assert_eq!(first.expect("the first bar"), None);
    let failed = failed.expect_err("the second bar").to_string();
    assert_eq!(
        failed,
        "the strategy failed: ZeroDivisionError: division by zero"
    );
    assert_eq!(
        after.expect_err("a session that is over").to_string(),
        failed
    );
    gone(pid);
}

#[test]
fn an_answer_no_callback_asked_for_ends_the_session_and_is_never_a_decision() {
    // At its second bar the strategy writes an answer of its own to the
    // worker's output, asking for the position, under a number no callback
    // has: what a bundle that means harm would try.
    let mut opened = open("forge_at = 2").expect("a session");
    let pid = opened.session.pid();
    let (first, forged, after) = bounded(pid, || {
        let session = &mut opened.session;
        let first = session.on_bar(&ctx(1, "0"), &bar(0, "100"));
        let forged = session.on_bar(&ctx(2, "0"), &bar(1, "101"));
        let after = session.on_bar(&ctx(3, "0"), &bar(2, "102"));
        (first, forged, after)
    });
    assert_eq!(first.expect("the first bar"), None);
    // The forged answer is no decision: the callback fails, and so does
    // every one after it.
    let refused = "the strategy's worker sent its host something it cannot read";
    assert_eq!(forged.expect_err("a forged answer").to_string(), refused);
    assert_eq!(
        after.expect_err("a session that is over").to_string(),
        refused
    );
    gone(pid);
}

#[test]
fn a_worker_that_stops_in_a_callback_ends_the_session_saying_how() {
    let mut opened = open("exit_at = 1\ncode = 7").expect("a session");
    let pid = opened.session.pid();
    let stopped = bounded(pid, || opened.session.on_bar(&ctx(1, "0"), &bar(0, "100")))
        .expect_err("a worker that exited");
    assert_eq!(
        stopped.to_string(),
        format!(
            "the strategy's worker stopped while its strategy ran on_bar, at the bar that \
             opened at {T}: it exited with status 7"
        )
    );
}

/// Waits until the strategy of a session has written `count` lines. It
/// writes one as each callback begins, so the callback of that number is
/// in the worker by then, and its host waits for the answer. A worker
/// that has not got there within ten seconds is killed before the test
/// fails: the callback it holds ends with it, and with the callback the
/// thread that asked, which a scope would otherwise wait for without end.
fn in_the_worker(lines: &Lines, count: usize, pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while lines.lock().expect("the lines").len() < count {
        if Instant::now() >= deadline {
            try_kill(pid);
            panic!("no callback in the worker within ten seconds");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
#[test]
fn a_worker_killed_from_outside_ends_the_callback_it_was_in() {
    let mut opened = open("say = true\nhold_at = 1").expect("a session");
    let (pid, lines) = (opened.session.pid(), Arc::clone(&opened.lines));
    let stopped = std::thread::scope(|scope| {
        let asked = scope.spawn(|| opened.session.on_bar(&ctx(1, "0"), &bar(0, "100")));
        // The callback is in the worker, which never answers it.
        in_the_worker(&lines, 1, pid);
        assert!(!asked.is_finished(), "a callback that holds answered");
        crate::support::kill(pid);
        asked.join().expect("the callback")
    })
    .expect_err("a killed worker");
    assert_eq!(
        stopped.to_string(),
        format!(
            "the strategy's worker stopped while its strategy ran on_bar, at the bar that \
             opened at {T}: it was stopped by signal 9 (SIGKILL)"
        )
    );
}

#[test]
fn an_interrupt_ends_a_callback_that_has_not_answered_and_stops_its_worker() {
    let mut opened = open("say = true\nhold_at = 2").expect("a session");
    let (pid, lines) = (opened.session.pid(), Arc::clone(&opened.lines));
    let interrupts = opened.interrupts.clone();
    let (answered, interrupted) = std::thread::scope(|scope| {
        let asked = scope.spawn(|| {
            let session = &mut opened.session;
            let answered = session.on_bar(&ctx(1, "0"), &bar(0, "100"));
            (answered, session.on_bar(&ctx(2, "0"), &bar(1, "101")))
        });
        // The second callback is in the worker, which never answers it.
        in_the_worker(&lines, 2, pid);
        assert!(!asked.is_finished(), "a callback that holds answered");
        let asked_at = Instant::now();
        interrupts.interrupt();
        let ended = bounded(pid, || asked.join().expect("the callbacks"));
        assert!(
            asked_at.elapsed() < Duration::from_secs(5),
            "an interrupt is heard at once"
        );
        ended
    });
    assert_eq!(answered.expect("the first bar"), None);
    assert_eq!(
        interrupted
            .expect_err("an interrupted callback")
            .to_string(),
        format!(
            "the run was interrupted while its strategy ran on_bar, at the bar that opened at \
             {}, and the strategy's worker was stopped",
            T + MINUTE
        )
    );
    gone(pid);
}

#[test]
fn an_interrupt_that_comes_between_two_callbacks_is_not_the_sessions_to_act_on() {
    let mut opened = open("say = true").expect("a session");
    let pid = opened.session.pid();
    // The engine stops its loop on an interrupt that comes while it
    // sleeps, and then still asks the strategy to finish.
    opened.interrupts.interrupt();
    bounded(pid, || {
        opened
            .session
            .on_bar(&ctx(1, "0"), &bar(0, "100"))
            .expect("a bar after an interrupt");
        opened
            .session
            .on_finish(&ctx(2, "0"))
            .expect("a finish after an interrupt");
    });
    assert_eq!(opened.said().len(), 2);
}

#[test]
fn an_interrupt_heard_as_a_callback_is_asked_is_counted_before_it_and_a_later_one_ends_it() {
    // Interrupts the session asks for itself, as a host makes them whose
    // engine hears the operator too: `heard` is what has come since.
    let heard = Arc::new(AtomicU64::new(0));
    let interrupts = Interrupts::heard_by({
        let heard = Arc::clone(&heard);
        move || heard.swap(0, Ordering::SeqCst)
    });
    let mut opened = open_heeding("say = true\nhold_at = 2", interrupts).expect("a session");
    let (pid, lines) = (opened.session.pid(), Arc::clone(&opened.lines));

    // One came while no callback was waiting, and the engine has acted on
    // it. Nothing has counted it yet, as a thread of its own might not
    // have: the session counts it as it asks the next callback, which is
    // asked and answers.
    heard.store(1, Ordering::SeqCst);
    bounded(pid, || opened.session.on_bar(&ctx(1, "0"), &bar(0, "100")))
        .expect("a bar after an interrupt");
    assert_eq!(
        heard.load(Ordering::SeqCst),
        0,
        "the session did not ask what was heard"
    );

    // One that comes while a callback has not answered ends that callback.
    let interrupted = std::thread::scope(|scope| {
        let asked = scope.spawn(|| opened.session.on_bar(&ctx(2, "0"), &bar(1, "101")));
        in_the_worker(&lines, 2, pid);
        heard.store(1, Ordering::SeqCst);
        bounded(pid, || asked.join().expect("the callback"))
    })
    .expect_err("an interrupted callback");
    assert_eq!(
        interrupted.to_string(),
        format!(
            "the run was interrupted while its strategy ran on_bar, at the bar that opened at \
             {}, and the strategy's worker was stopped",
            T + MINUTE
        )
    );
    gone(pid);
}

#[test]
fn a_session_asked_about_another_market_than_its_own_ends() {
    let mut opened = open("say = true").expect("a session");
    let pid = opened.session.pid();
    let mut other = ctx(1, "0");
    other.market = MarketId::new(
        ExchangeId::BinanceSpot,
        Symbol::new("ETHUSDT").expect("a symbol"),
        Interval::M1,
    );
    let refused = bounded(pid, || opened.session.on_start(&other)).expect_err("another market");
    assert_eq!(
        refused.to_string(),
        "the strategy's session was opened for binance_spot BTCUSDT 1m, and was asked about \
         binance_spot ETHUSDT 1m"
    );
    assert!(opened.said().is_empty(), "nothing reached the strategy");
}

#[test]
fn a_dropped_session_leaves_no_worker_and_no_scratch_directory() {
    let mut opened = open("say = true").expect("a session");
    let pid = opened.session.pid();
    bounded(pid, || {
        opened
            .session
            .on_bar(&ctx(1, "0"), &bar(0, "100"))
            .expect("a bar")
    });
    // The bundle's files are in the worker's scratch directory meanwhile.
    assert_eq!(entries(opened.parent.path()), 1);
    let Opened {
        session, parent, ..
    } = opened;
    drop(session);
    gone(pid);
    assert_eq!(entries(parent.path()), 0, "nothing is left of a session");
}
