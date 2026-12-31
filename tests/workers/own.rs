//! A job of a command's own, as a local backtest of a Python strategy runs
//! one: a pool started for the one job, which has no limit on its CPU
//! time, its memory or how long it runs, run as the pool's last, so that
//! no worker starts in the place of the one that ran it; its log read a
//! page at a time while it runs; and its result read back from the files
//! it produced.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use quantforge::protocol::ErrorCode;
use quantforge::protocol::jobs::LogLevel;
use quantforge::protocol::results::{Metrics, decode_trades};
use quantforge::server::{
    Cancel, Execution, Guard, JobLog, LogLimits, WorkerLimits, WorkerOutcome,
};

use crate::results::{backtest, local_files, twelve_trades};
use crate::support::{Pool, candles, failure, input, roomy, try_kill, unread, until};

/// How long a test waits for a job without limits, which nothing else ends.
const PATIENCE: Duration = Duration::from_secs(60);

/// How long a job has to end by its cancel before its worker is killed.
const UNHEARD: Duration = Duration::from_secs(5);

/// What ends the job a pool without limits runs on a thread of a scope,
/// which waits for that thread whatever its test says. `done` is set as
/// the thread ends.
struct Ends<'a> {
    pool: &'a Pool,
    cancel: &'a Cancel,
    done: &'a AtomicBool,
}

impl Ends<'_> {
    /// Ends the job by its cancel, and where it has not ended within
    /// `UNHEARD` of it, by killing its worker from outside, at which a job
    /// ends as one whose worker stopped: the cancel is among what these
    /// tests hold, so no wait for a job leans on it alone.
    fn end(&self) {
        self.cancel.cancel();
        let unheard = Instant::now() + UNHEARD;
        while !self.done.load(Ordering::Acquire) {
            if Instant::now() >= unheard {
                for job in self.pool.pool.running() {
                    try_kill(job.pid);
                }
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// A test that fails while its job still runs ends the job on its way out.
impl Drop for Ends<'_> {
    fn drop(&mut self) {
        self.end();
    }
}

/// Runs a job of a pool without limits on a thread of its own, `meanwhile`
/// called while it runs, and ends it once `PATIENCE` has passed: the pool
/// would let it run for ever, and a test's every wait is bounded. A job so
/// ended is `Cancelled` or failed, which no test here takes for the end it
/// waits for.
fn bounded(
    pool: &Pool,
    run: impl FnOnce(&Cancel) -> Execution + Send,
    mut meanwhile: impl FnMut(),
) -> Execution {
    let (cancel, done) = (Cancel::new(), AtomicBool::new(false));
    std::thread::scope(|scope| {
        let run = scope.spawn(|| {
            let ran = run(&cancel);
            done.store(true, Ordering::Release);
            ran
        });
        let ends = Ends {
            pool,
            cancel: &cancel,
            done: &done,
        };
        let deadline = Instant::now() + PATIENCE;
        while !run.is_finished() {
            if Instant::now() >= deadline {
                ends.end();
                break;
            }
            meanwhile();
            std::thread::sleep(Duration::from_millis(5));
        }
        run.join().expect("the run")
    })
}

/// How many scratch directories the pool's workers have now.
fn workers(pool: &Pool) -> usize {
    std::fs::read_dir(pool.pool.scratch_root())
        .expect("the pool's scratch directory")
        .count()
}

/// Why a guard does not hold.
fn why(guard: &Guard) -> &str {
    match guard {
        Guard::Unenforced { why } => why,
        Guard::Enforced { by } => panic!("a guard enforced by {by}"),
    }
}

#[test]
fn a_job_without_limits_runs_under_none_and_its_worker_says_so() {
    let pool = Pool::start_processes(1, WorkerLimits::NONE);
    assert_eq!(pool.pool.limits(), WorkerLimits::NONE);
    let posture = pool.pool.posture();
    // No limit was asked for, so none holds, whatever the system has.
    let cpu = why(&posture.cpu);
    let memory = why(&posture.memory);
    if cfg!(unix) {
        assert_eq!(cpu, "the job has no CPU-time limit");
    }
    if cfg!(target_os = "linux") {
        assert_eq!(memory, "the job has no memory limit");
    }
    assert!(
        posture.to_string().starts_with("cpu none, memory none, "),
        "{posture}"
    );
    // The sandbox is a server's worker's: what holds there holds here.
    let limited = Pool::start_processes(1, roomy());
    assert_eq!(posture.network, limited.pool.posture().network);
    assert_eq!(posture.files, limited.pool.posture().files);

    let stored = candles(300);
    let bars = twelve_trades();
    let job = input(&backtest(&bars), stored.clone());
    let ran = bounded(
        &pool,
        |cancel| pool.pool.execute(job, cancel, &unread()),
        || (),
    );
    let WorkerOutcome::Succeeded(files) = ran.outcome else {
        panic!("a succeeded job, not {:?}", ran.outcome);
    };
    assert!(files == local_files(&stored, &bars));
}

#[test]
fn a_pools_last_job_runs_as_any_other_and_no_worker_starts_in_its_place() {
    // A job run as any other is followed by a worker for the next.
    let kept = Pool::start_processes(1, WorkerLimits::NONE);
    assert_eq!(workers(&kept), 1);
    let stored = candles(300);
    let bars = twelve_trades();
    let job = input(&backtest(&bars), stored.clone());
    let ran = bounded(
        &kept,
        |cancel| kept.pool.execute(job, cancel, &unread()),
        || (),
    );
    assert!(matches!(ran.outcome, WorkerOutcome::Succeeded(_)));
    until("a worker in the place of the one that ran", || {
        (workers(&kept) == 1).then_some(())
    });

    // The last job leaves none: its own worker goes, and none comes.
    let pool = Pool::start_processes(1, WorkerLimits::NONE);
    let log = JobLog::new(LogLimits::default());
    let job = input(&backtest(&bars), stored.clone());
    let job_id = job.job_id.clone();
    let ran = bounded(
        &pool,
        |cancel| pool.pool.execute_last(job, cancel, &log),
        || (),
    );
    assert_eq!(workers(&pool), 0);
    assert!(pool.pool.running().is_empty());
    let WorkerOutcome::Succeeded(files) = ran.outcome else {
        panic!("a succeeded job, not {:?}", ran.outcome);
    };
    // The report a command prints is read from the files a server would
    // keep of the run.
    assert!(files == local_files(&stored, &bars));
    let metrics = Metrics::decode(&files[0].bytes).expect("the metrics");
    let trades = decode_trades(&files[1].bytes).expect("the trades");
    assert_eq!(
        metrics.trade_count,
        u64::try_from(trades.len()).expect("a count")
    );
    // And its progress is on the page whoever followed it reads last.
    let page = log.page(&job_id, 0, 100);
    let progress = page.progress.expect("the job's progress");
    assert_eq!((progress.bars_done, progress.bars_total), (300, 300));

    // Nothing runs after it, and no worker has started meanwhile.
    let after = input(r#"workload = "report""#, candles(1));
    let refused = bounded(
        &pool,
        |cancel| pool.pool.execute(after, cancel, &unread()),
        || (),
    );
    assert_eq!(
        failure(&refused),
        (
            ErrorCode::Unavailable,
            "the server is stopping; submit the job again".to_string()
        )
    );
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(workers(&pool), 0);
}

#[test]
fn a_job_without_limits_is_stopped_at_once_by_its_cancel() {
    let pool = Pool::start_processes(1, WorkerLimits::NONE);
    let held = input(r#"workload = "sleep""#, candles(10));
    let job = held.job_id.to_string();
    let (cancel, done) = (Cancel::new(), AtomicBool::new(false));
    std::thread::scope(|scope| {
        let run = scope.spawn(|| {
            let ran = pool.pool.execute_last(held, &cancel, &unread());
            done.store(true, Ordering::Release);
            ran
        });
        let ends = Ends {
            pool: &pool,
            cancel: &cancel,
            done: &done,
        };
        let pid = pool.worker_of(&job);
        let sent = Instant::now();
        cancel.cancel();
        // A cancel that is not heard leaves a job that sleeps for ever, and
        // a scope waits for its thread: past `UNHEARD` the worker is killed
        // from outside, and the job ends as one whose worker stopped.
        ends.end();
        let ran = run.join().expect("the run");
        assert_eq!(ran.outcome, WorkerOutcome::Cancelled);
        assert!(sent.elapsed() < UNHEARD, "{:?}", sent.elapsed());
        #[cfg(unix)]
        assert!(
            !crate::support::alive(pid),
            "worker {pid} outlived its cancel"
        );
        #[cfg(not(unix))]
        let _ = pid;
    });
    assert_eq!(workers(&pool), 0);
}

#[test]
fn a_log_is_followed_a_page_at_a_time_while_its_job_runs() {
    let pool = Pool::start_processes(1, WorkerLimits::NONE);
    let log = JobLog::new(LogLimits::default());
    let job = input("workload = \"log\"\nlines = 2500", candles(12));
    let job_id = job.job_id.clone();
    let mut lines = Vec::new();
    let mut after = 0;
    let mut read = |lines: &mut Vec<(u64, LogLevel, String)>| {
        loop {
            let page = log.page(&job_id, after, 1000);
            assert_eq!(page.dropped_lines, 0);
            let none = page.lines.is_empty();
            lines.extend(
                page.lines
                    .into_iter()
                    .map(|line| (line.seq, line.level, line.message)),
            );
            after = page.next_after;
            if none {
                return;
            }
        }
    };
    let ran = bounded(
        &pool,
        |cancel| pool.pool.execute_last(job, cancel, &log),
        || read(&mut lines),
    );
    assert!(matches!(ran.outcome, WorkerOutcome::Succeeded(_)));
    read(&mut lines);
    // Every line once, in the order it was written.
    assert_eq!(lines.len(), 2500);
    for (index, (seq, _, message)) in lines.iter().enumerate() {
        let number = index + 1;
        assert_eq!(*seq, u64::try_from(number).expect("a number"));
        assert_eq!(message, &format!("line {number} of 2500"));
    }
    assert_eq!(lines[1].1, LogLevel::Info);
}
