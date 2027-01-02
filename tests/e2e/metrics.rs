//! `serve run --metrics-listen` as a process: a scrape answered on a
//! listener of its own, which the server's own listener never answers and
//! which is refused the server's address before a store is opened; and one
//! job followed through what the server logs, from the client that
//! submitted it to the worker that ran it, by its `job_id`. Loopback only,
//! always runs; the stop on a signal runs on unix.

use std::net::SocketAddr;

use crate::harness::{TestBed, isolated_cmd};
use crate::remote::{golden_trades, seed, stdout_lines, value};
use crate::serve::{Served, get};
use crate::stand_in;

/// The value of the sample `series` names in a scrape's answer.
fn sample(text: &str, series: &str) -> Option<u64> {
    text.lines()
        .filter_map(|line| line.rsplit_once(' '))
        .find(|(named, _)| *named == series)
        .and_then(|(_, value)| value.parse().ok())
}

/// A scrape of the listener at `metrics`.
fn scrape(metrics: SocketAddr) -> String {
    let (status, text) = get(metrics, "/metrics");
    assert_eq!(status, 200, "{text}");
    text
}

/// What `line` gives its field `name`: the word after `name=`.
fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let named = format!(" {name}=");
    let value = &line[line.find(&named)? + named.len()..];
    value.split(' ').next()
}

#[test]
fn serve_run_answers_a_scrape_on_a_listener_of_its_own_and_none_on_its_servers() {
    let bed = TestBed::new();
    let served = Served::start_with(&bed, |cmd| {
        cmd.args(["--metrics-listen", "127.0.0.1:0"])
            .args(["--job-concurrency", "2"]);
    });
    let metrics = served.metrics.expect("a `metrics:` line");
    assert_ne!(metrics, served.address);
    assert_eq!(get(served.address, "/healthz").0, 200);
    // Neither listener answers what the other is for.
    assert_eq!(get(served.address, "/metrics").0, 404);
    assert_eq!(get(metrics, "/healthz").0, 404);

    let text = scrape(metrics);
    let version = format!(
        r#"quantforge_build_info{{version="{}"}}"#,
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(sample(&text, &version), Some(1));
    assert_eq!(sample(&text, "quantforge_store_up"), Some(1));
    // The server's requests so far, and none of the scrape's own.
    let answered = |route: &str, status: u16| {
        let series = format!(
            r#"quantforge_http_requests_total{{route="{route}",method="GET",status="{status}"}}"#
        );
        sample(&text, &series)
    };
    assert_eq!(answered("/healthz", 200), Some(1));
    assert_eq!(answered("unmatched", 404), Some(1));
    assert_eq!(answered("/metrics", 200), None);
    // Its pool of workers, each started ahead of a job.
    assert_eq!(sample(&text, "quantforge_worker_pool_size"), Some(2));
    assert_eq!(sample(&text, "quantforge_job_slots"), Some(2));
    assert_eq!(
        sample(&text, r#"quantforge_workers{state="idle"}"#),
        Some(2)
    );
    assert_eq!(
        sample(&text, r#"quantforge_workers{state="busy"}"#),
        Some(0)
    );
}

#[test]
fn serve_run_without_the_flag_says_nothing_of_metrics_and_answers_no_scrape() {
    let bed = TestBed::new();
    let served = Served::start(&bed);
    assert_eq!(served.metrics, None);
    assert_eq!(get(served.address, "/metrics").0, 404);
}

#[test]
fn serve_run_takes_the_metrics_address_from_its_variable_and_the_flag_before_it() {
    let bed = TestBed::new();
    let from_variable = Served::start_with(&bed, |cmd| {
        cmd.env("QF_METRICS_LISTEN", "127.0.0.1:0");
    });
    let metrics = from_variable.metrics.expect("a `metrics:` line");
    assert!(scrape(metrics).contains("quantforge_build_info"));
    drop(from_variable);

    // A flag's address is used, and the variable's, which no address is,
    // is not even read.
    let other = TestBed::new();
    let from_flag = Served::start_with(&other, |cmd| {
        cmd.env("QF_METRICS_LISTEN", "nonsense")
            .args(["--metrics-listen", "127.0.0.1:0"]);
    });
    assert!(from_flag.metrics.is_some());
}

#[test]
fn serve_run_refuses_metrics_on_its_servers_address_before_it_opens_a_store() {
    let bed = TestBed::new();
    let output = isolated_cmd()
        .current_dir(bed.dir())
        .arg("--db")
        .arg(bed.db_path())
        .args(["--log-level", "error", "serve", "run"])
        .args(["--listen", "127.0.0.1:9600"])
        .args(["--metrics-listen", "127.0.0.1:9600"])
        .output()
        .expect("serve run runs");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim_end(),
        "Error: --metrics-listen names 127.0.0.1:9600, the address --listen has: the metrics \
         are answered on a listener of their own; give it another port"
    );
    assert!(bed.created().is_empty(), "{:?}", bed.created());
}

#[test]
fn a_metrics_address_that_is_none_is_a_usage_error_before_a_store_is_opened() {
    // Set and empty is set: it never reads as no listener at all.
    for (variable, flag, named) in [
        (Some(""), None, "''"),
        (None, Some("localhost:9601"), "'localhost:9601'"),
    ] {
        let bed = TestBed::new();
        let mut cmd = isolated_cmd();
        cmd.current_dir(bed.dir())
            .arg("--db")
            .arg(bed.db_path())
            .args(["--log-level", "error", "serve", "run"])
            .args(["--listen", "127.0.0.1:0"]);
        if let Some(variable) = variable {
            cmd.env("QF_METRICS_LISTEN", variable);
        }
        if let Some(flag) = flag {
            cmd.args(["--metrics-listen", flag]);
        }
        let output = cmd.output().expect("serve run runs");
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        let refused = String::from_utf8_lossy(&output.stderr);
        let expected = format!("invalid value {named} for '--metrics-listen <ADDR>'");
        assert!(refused.contains(&expected), "{refused}");
        assert!(bed.created().is_empty(), "{:?}", bed.created());
    }
}

#[test]
fn a_job_is_followed_through_the_servers_log_from_its_submission_to_its_worker() {
    let bed = TestBed::new();
    seed(&bed);
    let served = Served::start_logging(bed.dir(), "info", |cmd| {
        cmd.arg("--db")
            .arg(bed.db_path())
            .args(["--job-python", &stand_in::python()])
            .args(["--job-concurrency", "1"])
            .args(["--metrics-listen", "127.0.0.1:0"]);
    });
    let elsewhere = tempfile::tempdir().expect("a directory");
    let output = isolated_cmd()
        .current_dir(elsewhere.path())
        .args(["--log-level", "error", "backtest", "--symbol", "BTCUSDT"])
        .args(["--remote", &format!("http://{}", served.address)])
        .args(stand_in::bundle(&golden_trades()))
        .output()
        .expect("a remote run");
    assert!(output.status.success(), "{output:?}");
    let printed = stdout_lines(&output);
    // What the client was told is what the server's lines name.
    let job = value(&printed, "job_id");

    let logged = served.logged_through("a job ended");
    // Plain lines, where stdout is no terminal: every field reads whole.
    assert!(
        logged.iter().all(|line| !line.contains('\u{1b}')),
        "{logged:#?}"
    );
    let lines: Vec<&String> = logged
        .iter()
        .filter(|line| field(line, "job_id") == Some(job))
        .collect();
    let said = [
        "a job was queued",
        "a job started",
        "a worker took the job",
        "the worker's run ended",
        "a job ended",
    ];
    let told: Vec<&str> = lines
        .iter()
        .filter_map(|line| said.iter().copied().find(|words| line.contains(words)))
        .collect();
    assert_eq!(told, said, "{lines:#?}");
    assert_eq!(lines.len(), said.len(), "{lines:#?}");
    assert_eq!(
        field(lines[0], "market"),
        Some("binance_spot:BTCUSDT:1m"),
        "{}",
        lines[0]
    );
    // The worker's two lines name the one process that ran the job.
    let worker = field(lines[2], "worker_pid").expect("a process");
    assert!(worker.parse::<u32>().is_ok_and(|pid| pid > 0), "{worker}");
    assert_eq!(field(lines[3], "worker_pid"), Some(worker));
    assert_eq!(field(lines[3], "outcome"), Some("succeeded"));
    assert_eq!(field(lines[4], "state"), Some("succeeded"));
    assert_eq!(field(lines[4], "worker_pid"), None);

    // And the counts say the same of it.
    let text = scrape(served.metrics.expect("a `metrics:` line"));
    for (series, value) in [
        (r#"quantforge_jobs_ended_total{state="succeeded"}"#, 1),
        (r#"quantforge_job_run_seconds_count{state="succeeded"}"#, 1),
        ("quantforge_job_wait_seconds_count", 1),
        (r#"quantforge_jobs{state="queued"}"#, 0),
        (
            r#"quantforge_http_requests_total{route="/v1/backtests",method="POST",status="201"}"#,
            1,
        ),
    ] {
        assert_eq!(sample(&text, series), Some(value), "{series}");
    }
}

#[test]
fn a_filter_that_shows_one_modules_lines_shows_them_with_their_job_and_their_session() {
    use quantforge::protocol::stream::ServerFrame;

    let bed = TestBed::new();
    seed(&bed);
    // Everything off but the lines of the jobs and of the stream: the spans
    // that name a job and a session are in neither module.
    let filter = "off,quantforge::server::jobs=info,quantforge::server::live=info";
    let served = Served::start_logging(bed.dir(), filter, |cmd| {
        cmd.arg("--db")
            .arg(bed.db_path())
            .args(["--job-python", &stand_in::python()])
            .args(["--job-concurrency", "1"]);
    });
    let elsewhere = tempfile::tempdir().expect("a directory");
    let output = isolated_cmd()
        .current_dir(elsewhere.path())
        .args(["--log-level", "error", "backtest", "--symbol", "BTCUSDT"])
        .args(["--remote", &format!("http://{}", served.address)])
        .args(stand_in::bundle(&golden_trades()))
        .output()
        .expect("a remote run");
    assert!(output.status.success(), "{output:?}");
    let printed = stdout_lines(&output);
    let job = value(&printed, "job_id");

    let mut session = crate::live::Session::greeting(served.address, "test-token");
    let ServerFrame::Welcome(welcome) = session.frame() else {
        panic!("no welcome");
    };
    drop(session);

    let logged = served.logged_through("a session ended");
    let said = |words: &str| {
        let found = logged.iter().find(|line| line.contains(words));
        found.unwrap_or_else(|| panic!("no line says {words:?}: {logged:#?}"))
    };
    // The queue's lines, which name their job by its span alone, and none
    // of the worker's, whose module the filter leaves off.
    for words in ["a job started", "a job ended"] {
        assert_eq!(field(said(words), "job_id"), Some(job), "{words}");
    }
    assert!(
        !logged.iter().any(|line| line.contains("a worker took")),
        "{logged:#?}"
    );
    // And the session's, which name it as its client was told.
    let named = welcome.session_id.as_str();
    for words in ["a session opened", "a session ended"] {
        let names_it = field(said(words), "session_id") == Some(named);
        assert!(names_it, "the line that says {words:?} names another");
    }
}

/// How a server with a listener for its metrics stops: on unix, which has
/// the signals.
#[cfg(unix)]
mod stopping {
    use std::io::Write;
    use std::net::TcpStream;

    use super::*;
    use crate::serve::{response, signals::unfinished_request};

    #[test]
    fn serve_run_answers_scrapes_while_it_stops_and_lets_their_listener_go_last() {
        let bed = TestBed::new();
        let mut served = Served::start_with(&bed, |cmd| {
            cmd.args(["--metrics-listen", "127.0.0.1:0"]);
        });
        let metrics = served.metrics.expect("a `metrics:` line");
        // A request in progress holds the server in its shutdown.
        let mut request = served.start_request();
        served.signal("TERM");
        served.wait_until_refused();
        assert!(served.runs(), "the server exited before its request");
        // Its own listener takes no one, and a scrape is answered still,
        // with the request that waits counted among nothing yet.
        let text = scrape(metrics);
        assert_eq!(sample(&text, "quantforge_store_up"), Some(1));
        assert!(text.contains("quantforge_start_time_seconds"), "{text}");

        request.write_all(b"\r\n").expect("finish the request");
        assert_eq!(response(request), (200, "ok".to_string()));
        assert!(served.wait().success());
        assert_eq!(
            served.rest_of_stdout(),
            [
                "shutdown: SIGTERM",
                "stopped: requests in progress finished"
            ]
        );
        assert_eq!(served.stderr(), "");
        assert!(TcpStream::connect(metrics).is_err());
    }

    #[test]
    fn a_second_signal_stops_a_server_that_waits_for_a_scrape_in_progress() {
        let bed = TestBed::new();
        let mut served = Served::start_with(&bed, |cmd| {
            cmd.args(["--metrics-listen", "127.0.0.1:0"]);
        });
        let metrics = served.metrics.expect("a `metrics:` line");
        // A scrape in progress: everything else of the server stops, and
        // its metrics listener, which goes last, waits for this one.
        let _scrape = unfinished_request(metrics, "/metrics");
        served.signal("TERM");
        served.wait_until_refused();
        std::thread::sleep(std::time::Duration::from_secs(2));
        assert!(served.runs(), "the server did not wait for its scrape");

        served.signal("INT");
        assert_eq!(served.wait().code(), Some(1));
        assert_eq!(served.rest_of_stdout(), ["shutdown: SIGTERM"]);
        assert_eq!(
            served.stderr().trim_end(),
            "Error: SIGINT received while finishing requests in progress; stopped without \
             waiting for them"
        );
    }
}
