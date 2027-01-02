//! The spans that name what a line of the server's log is about: a job's
//! run, the worker that ran it, and a session of the stream. A line logged
//! in one carries its fields, `job_id`, `worker_pid` or `session_id`, each
//! spelled here and nowhere else, so that one search finds every line of a
//! job or a session.
//!
//! A span that a log filter leaves out takes its fields with it, and the
//! lines logged in it then name nothing. So these are opened at the level
//! of an error, whatever their lines are logged at: `--log-level warn` and
//! `error` show a job's failures with its `job_id` as `info` does. And they
//! share one target, [`TARGET`], which whoever sets the filter keeps at
//! `error`, as the `quantforge` command does under any filter it is given:
//! a filter of an operator's own, which may turn every module off but one,
//! then shows that module's lines with their fields. A span writes no line
//! of its own, so keeping it on shows nothing more.

use tracing::{Span, error_span};

use crate::model::JobId;
use crate::protocol::stream::SessionId;

/// The target of the spans that name a job, its worker and a session. A
/// log filter that leaves it at `error` keeps `job_id`, `worker_pid` and
/// `session_id` on every line it shows.
pub const TARGET: &str = "quantforge::server::spans";

/// The span of a job's run in the queue: every line logged in it names the
/// job.
pub(in crate::server) fn job(job_id: &JobId) -> Span {
    error_span!(target: TARGET, "job", %job_id)
}

/// The span of a job's run on its worker: every line logged in it names
/// the job, as the queue's lines do, and the worker's process.
pub(in crate::server) fn worker(job_id: &str, worker_pid: u32) -> Span {
    error_span!(target: TARGET, "worker", %job_id, worker_pid)
}

/// The span of a session of the stream, from its welcome to its end: every
/// line logged in it names the session as its client knows it.
pub(in crate::server) fn session(session_id: &SessionId) -> Span {
    error_span!(target: TARGET, "session", %session_id)
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Arc, Mutex, PoisonError};

    use tracing_subscriber::EnvFilter;

    use super::*;

    /// Where a test's subscriber writes.
    #[derive(Clone, Default)]
    struct Written(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Written {
        fn write(&mut self, line: &[u8]) -> io::Result<usize> {
            let mut written = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            written.extend_from_slice(line);
            Ok(line.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// What `logs` writes under `filter`, as `--log-level` reads one, in
    /// the binary's own format.
    fn logged(filter: &str, logs: impl FnOnce()) -> String {
        let written = Written::default();
        let writer = written.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(EnvFilter::new(filter))
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .with_target(false)
            .compact()
            .finish();
        tracing::subscriber::with_default(subscriber, logs);
        let written = written.0.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&written).into_owned()
    }

    #[test]
    fn a_line_names_its_job_its_worker_and_its_session_at_every_level_that_shows_it() {
        let job_id = JobId::generate();
        let session_id = SessionId::new("a-session-of-the-test").expect("a session id");
        for level in ["error", "warn", "info", "debug"] {
            let text = logged(level, || {
                job(&job_id).in_scope(|| tracing::error!("the store failed"));
                worker(job_id.as_str(), 4_242).in_scope(|| tracing::warn!("a worker stopped"));
                session(&session_id).in_scope(|| tracing::error!("a frame cannot be written"));
            });
            let lines: Vec<&str> = text.lines().collect();
            // A warning is no line of a server that logs errors alone.
            let shown = if level == "error" { 2 } else { 3 };
            assert_eq!(lines.len(), shown, "{level}: {text}");
            let of_the_job = format!(" job_id={job_id}");
            assert!(lines[0].contains(" job: "), "{level}: {text}");
            assert!(lines[0].ends_with(&of_the_job), "{level}: {text}");
            let last = lines[shown - 1];
            assert!(last.contains(" session: "), "{level}: {text}");
            assert!(
                last.ends_with(" session_id=a-session-of-the-test"),
                "{level}: {text}"
            );
            if shown == 3 {
                assert!(lines[1].contains(" worker: "), "{level}: {text}");
                let of_the_worker = format!("{of_the_job} worker_pid=4242");
                assert!(lines[1].ends_with(&of_the_worker), "{level}: {text}");
            }
        }
    }

    #[test]
    fn a_line_one_module_is_raised_for_keeps_the_span_it_was_logged_in() {
        let session_id = SessionId::new("a-session-of-the-test").expect("a session id");
        let raised = "quantforge::server::live::session::subscribe";
        let text = logged(&format!("warn,{raised}=info"), || {
            session(&session_id).in_scope(|| {
                tracing::info!(target: "quantforge::server::live::session::subscribe", "follows");
                tracing::info!("a line of this module, which the filter leaves out");
            });
        });
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(
            text.trim_end()
                .ends_with("follows session_id=a-session-of-the-test"),
            "{text}"
        );
    }

    #[test]
    fn the_spans_target_is_the_module_they_are_opened_in() {
        assert_eq!(TARGET, module_path!().trim_end_matches("::tests"));
    }

    #[test]
    fn a_filter_of_an_operators_own_keeps_the_spans_while_it_leaves_their_target_on() {
        let job_id = JobId::generate();
        // A line of another module, as a store's failure is.
        let elsewhere = "quantforge::server::refusal";
        let logs = || {
            job(&job_id)
                .in_scope(|| tracing::error!(target: "quantforge::server::refusal", "failed"));
        };
        let named = format!("failed job_id={job_id}");
        for kept in [
            "off,quantforge::server=error".to_string(),
            format!("off,{TARGET}=error,{elsewhere}=error"),
        ] {
            let text = logged(&kept, logs);
            assert!(text.trim_end().ends_with(&named), "{kept}: {text}");
        }
        // Everything off but that one module, or the spans turned off by
        // name: the line is shown, and names nothing. So the command adds
        // the target to whatever filter it is given.
        for lost in [
            format!("off,{elsewhere}=error"),
            format!("error,{TARGET}=off"),
        ] {
            let text = logged(&lost, logs);
            assert_eq!(text.lines().count(), 1, "{lost}: {text}");
            assert!(text.trim_end().ends_with("failed"), "{lost}: {text}");
        }
    }
}
