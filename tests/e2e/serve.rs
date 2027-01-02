//! `serve run` as a process: it says where it listens, answers its routes,
//! keeps the store its settings select and never the other one, and stops
//! cleanly on a signal, finishing a request in progress first unless a
//! second signal says not to wait. Only unix has the signals, so those
//! tests sit in [`signals`], and the two stores side by side need a
//! PostgreSQL server ([`selected`]); every platform runs the rest.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use predicates::prelude::*;
use quantforge::protocol::{MIN_SUPPORTED, PROTO_VERSION};

use crate::harness::{TestBed, isolated_std_cmd, on_each_backend, unpinned_cmd};

/// How long one step may take before the test fails instead of hanging.
const PATIENCE: Duration = Duration::from_secs(30);

/// A running `serve run` on a free loopback port, logging errors only, so
/// that its stdout holds just its `key: value` lines. Dropping it kills the
/// process: declare it after its bed, whose directory outlives it.
pub(crate) struct Served {
    child: Child,
    /// Its temporary directory, which holds its job workers' scratch
    /// directories and goes once the process is killed: never the bed's,
    /// which must hold nothing a PostgreSQL server leaves.
    _temp: tempfile::TempDir,
    lines: Receiver<String>,
    stderr: Option<JoinHandle<String>>,
    /// The store it says it keeps, as `storage:` names it.
    pub(crate) storage: String,
    /// How many jobs the server says it runs at once.
    pub(crate) job_concurrency: String,
    /// The limits it says each job runs within.
    pub(crate) job_limits: String,
    /// How it says it starts its job workers: `process`, or `container`
    /// and what it starts them with.
    pub(crate) worker_profile: String,
    /// What it says its job workers enforce.
    pub(crate) worker_isolation: String,
    /// What it says its job workers run bundles on.
    pub(crate) job_runtime: String,
    /// Whom it says it answers: `open`, or `token`.
    pub(crate) access: String,
    /// The markets it says it takes in, each as its `ingest:` line names it.
    pub(crate) ingest: Vec<String>,
    /// Where it says a scrape is answered, where it was given an address
    /// for one: its `metrics:` line.
    pub(crate) metrics: Option<SocketAddr>,
    pub(crate) address: SocketAddr,
    /// What it logged so far: each line of its stdout that is none of its
    /// `key: value` lines, which a server that logs more than errors
    /// writes among them.
    logged: std::cell::RefCell<Vec<String>>,
}

impl Served {
    /// Starts `serve run` on the bed's store and waits until it says where
    /// it listens.
    pub(crate) fn start(bed: &TestBed) -> Self {
        Self::start_with(bed, |_| {})
    }

    /// [`Served::start`], with `configure` adding settings of `serve run`
    /// after its own.
    pub(crate) fn start_with(bed: &TestBed, configure: impl FnOnce(&mut Command)) -> Self {
        Self::start_in(bed.dir(), |cmd| {
            match bed.postgres_url() {
                Some(url) => cmd
                    .args(["--storage", "postgres"])
                    .env("QF_POSTGRES_URL", url),
                None => cmd.arg("--db").arg(bed.db_path()),
            };
            configure(cmd);
        })
    }

    /// Starts `serve run` in `dir` with no store selected but by what
    /// `configure` adds, a flag or a variable, and waits until it says
    /// where it listens.
    pub(crate) fn start_in(dir: &Path, configure: impl FnOnce(&mut Command)) -> Self {
        Self::start_logging(dir, "error", configure)
    }

    /// [`Served::start_in`], logging at `level`: what it logs is kept for
    /// [`Served::logged_through`].
    pub(crate) fn start_logging(
        dir: &Path,
        level: &str,
        configure: impl FnOnce(&mut Command),
    ) -> Self {
        let mut cmd = isolated_std_cmd();
        cmd.current_dir(dir);
        cmd.args(["--log-level", level, "serve", "run"])
            .args(["--listen", "127.0.0.1:0"]);
        let temp = tempfile::tempdir().expect("a temporary directory");
        for variable in ["TMPDIR", "TMP", "TEMP"] {
            cmd.env(variable, temp.path());
        }
        configure(&mut cmd);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("serve run starts");
        let stdout = child.stdout.take().expect("its stdout");
        let stderr = child.stderr.take().expect("its stderr");
        let (sender, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr = thread::spawn(move || {
            let mut text = String::new();
            let _ = BufReader::new(stderr).read_to_string(&mut text);
            text
        });
        let mut served = Self {
            child,
            _temp: temp,
            lines,
            stderr: Some(stderr),
            storage: String::new(),
            job_concurrency: String::new(),
            job_limits: String::new(),
            worker_profile: String::new(),
            worker_isolation: String::new(),
            job_runtime: String::new(),
            access: String::new(),
            ingest: Vec::new(),
            metrics: None,
            address: SocketAddr::from(([127, 0, 0, 1], 0)),
            logged: std::cell::RefCell::default(),
        };
        served.storage = served.next("storage");
        served.job_concurrency = served.next("job_concurrency");
        served.job_limits = served.next("job_limits");
        served.worker_profile = served.next("worker_profile");
        served.worker_isolation = served.next("worker_isolation");
        served.job_runtime = served.next("job_runtime");
        served.access = served.next("access");
        // Where a scrape is answered, if anywhere, a line for each market
        // it takes in, and then where it listens.
        let url = loop {
            let line = served.line("listening");
            if let Some(url) = line.strip_prefix("metrics: ") {
                let address = url
                    .strip_prefix("http://")
                    .and_then(|rest| rest.strip_suffix("/metrics"))
                    .and_then(|address| address.parse().ok());
                let address = address.unwrap_or_else(|| panic!("metrics on {url:?}"));
                served.metrics = Some(address);
                continue;
            }
            match line.strip_prefix("ingest: ") {
                Some(market) => served.ingest.push(market.to_string()),
                None => break value_of("listening", &line),
            }
        };
        served.address = url
            .strip_prefix("http://")
            .and_then(|address| address.parse().ok())
            .unwrap_or_else(|| panic!("listening on {url:?}, not http:// and an address"));
        served
    }

    /// The next stdout line, where a `key:` line is due: what the server
    /// logs meanwhile is kept, and passed over.
    fn line(&self, key: &str) -> String {
        loop {
            let line = self.lines.recv_timeout(PATIENCE).unwrap_or_else(|error| {
                let logged = self.logged.borrow();
                panic!("no `{key}:` line: {error}; it logged {logged:#?}")
            });
            if !is_logged(&line) {
                return line;
            }
            self.logged.borrow_mut().push(line);
        }
    }

    /// Everything the server logged so far, once a line of it holds
    /// `last`: its `key: value` lines that come meanwhile are passed over.
    pub(crate) fn logged_through(&self, last: &str) -> Vec<String> {
        let deadline = Instant::now() + PATIENCE;
        loop {
            if self.logged.borrow().iter().any(|line| line.contains(last)) {
                return self.logged.borrow().clone();
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) if is_logged(&line) => self.logged.borrow_mut().push(line),
                Ok(_) => {}
                Err(error) => panic!(
                    "no log line says {last:?}: {error}; it logged {:#?}",
                    self.logged.borrow()
                ),
            }
        }
    }

    /// The value of the next stdout line, which must be `key: value`.
    fn next(&self, key: &str) -> String {
        value_of(key, &self.line(key))
    }

    /// Kills the process where it stands, as a crash would, and waits until
    /// it is gone.
    pub(crate) fn kill(&mut self) {
        self.child.kill().expect("kill the server");
        self.wait();
    }

    /// The process's ID.
    #[cfg(all(unix, feature = "postgres"))]
    pub(crate) fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Its temporary directory, which holds its job workers' scratch
    /// directories while it runs.
    #[cfg(all(unix, feature = "postgres"))]
    pub(crate) fn temp(&self) -> &Path {
        self._temp.path()
    }

    /// Waits for the process to exit.
    pub(crate) fn wait(&mut self) -> ExitStatus {
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Some(status) = self.child.try_wait().expect("the process status") {
                return status;
            }
            assert!(Instant::now() < deadline, "serve run did not exit");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Everything the process wrote to stderr, once it has exited.
    pub(crate) fn stderr(&mut self) -> String {
        self.stderr
            .take()
            .expect("stderr is read once")
            .join()
            .expect("the stderr reader")
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Whether a line of the server's stdout is one it logged: those start with
/// their time, and none of its `key: value` lines starts with a digit.
fn is_logged(line: &str) -> bool {
    line.starts_with(|first: char| first.is_ascii_digit())
}

/// The value of `line`, which must be `key: value`.
fn value_of(key: &str, line: &str) -> String {
    line.strip_prefix(&format!("{key}: "))
        .unwrap_or_else(|| panic!("expected `{key}: ...`, got {line:?}"))
        .to_string()
}

/// Reads a response to the end of its connection: its status and body.
pub(crate) fn response(mut stream: TcpStream) -> (u16, String) {
    let mut text = String::new();
    stream.read_to_string(&mut text).expect("a response");
    let (head, body) = text
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("no end of headers in {text:?}"));
    let status = head
        .split(' ')
        .nth(1)
        .and_then(|status| status.parse().ok())
        .unwrap_or_else(|| panic!("no status in {head:?}"));
    (status, body.to_string())
}

/// A connection to `address` that gives up on a silent server.
fn connect(address: SocketAddr) -> TcpStream {
    let stream = TcpStream::connect(address).expect("a connection");
    stream
        .set_read_timeout(Some(PATIENCE))
        .expect("a read timeout");
    stream
}

/// `GET path` on a connection the server closes once it has answered.
pub(crate) fn get(address: SocketAddr, path: &str) -> (u16, String) {
    let mut stream = connect(address);
    let request = format!("GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(request.as_bytes())
        .expect("send the request");
    response(stream)
}

fn serve_run_says_where_it_listens_and_answers_health_and_version(bed: &TestBed) {
    let mut served = Served::start(bed);
    assert_eq!(served.storage, bed.storage_text());
    // No interpreter was given: the workers run no bundle.
    assert_eq!(served.job_runtime, "none");
    // Nor a token: the server answers whoever reaches it.
    assert_eq!(served.access, "open");
    assert_eq!(get(served.address, "/healthz"), (200, "ok".to_string()));
    let version = format!(
        r#"{{"version":"{}","proto_version":{},"min_supported":{}}}"#,
        env!("CARGO_PKG_VERSION"),
        PROTO_VERSION.0,
        MIN_SUPPORTED.0
    );
    assert_eq!(get(served.address, "/version"), (200, version));
    assert_eq!(bed.postgres_url().is_none(), bed.db_path().is_file());

    served.child.kill().expect("stop the server");
    served.wait();
    assert_eq!(served.stderr(), "");
}

on_each_backend!(serve_run_says_where_it_listens_and_answers_health_and_version);

#[test]
fn serve_run_fails_naming_an_address_it_cannot_listen_on() {
    let bed = TestBed::new();
    let taken = TcpListener::bind("127.0.0.1:0").expect("a listener");
    let address = taken.local_addr().expect("its address").to_string();
    let mut cmd = unpinned_cmd(&bed);
    cmd.args(["--log-level", "error", "serve", "run", "--listen", &address]);
    cmd.assert()
        .code(1)
        .stdout(predicate::str::contains("listening").not())
        .stderr(predicate::str::contains(format!(
            "failed to listen on {address}"
        )));
}

/// The store `serve run` keeps is the one its settings select, by a flag
/// or, where there is none, by a variable, and it never touches the other:
/// these need a real PostgreSQL server beside a SQLite file.
#[cfg(feature = "postgres")]
mod selected {
    use super::*;
    use crate::history::request;
    use crate::jobs::{bundle, seed, submission, until_state};
    use crate::server::query;

    /// Stores the bundle through the server at `address`, as a client does:
    /// `201` where the store did not hold it, `200` where it did.
    fn upload(address: SocketAddr) -> u16 {
        let bundle = bundle();
        let stored = request(
            address,
            "PUT",
            &format!("/v1/bundles/{}", bundle.code_hash()),
            &[("Content-Type", "application/x-tar")],
            Some(&bundle.canonical_tar()),
        );
        stored.status
    }

    /// One number the database answers `sql` with.
    fn counted(url: &str, sql: &str) -> u64 {
        query(url, sql)[0][0]
            .as_deref()
            .and_then(|count| count.parse().ok())
            .unwrap_or_else(|| panic!("no count from {sql}"))
    }

    /// How many tables the database holds: none until a store is made in it.
    fn tables(url: &str) -> u64 {
        counted(
            url,
            "SELECT CAST(count(*) AS TEXT) FROM pg_tables WHERE schemaname = current_schema()",
        )
    }

    fn holds_nothing(dir: &Path) -> bool {
        std::fs::read_dir(dir)
            .expect("the directory")
            .next()
            .is_none()
    }

    #[test]
    fn serve_run_keeps_the_store_its_flags_select_or_its_variables_and_never_the_other() {
        let Some(bed) = TestBed::on_postgres() else {
            return;
        };
        let url = bed.postgres_url().expect("a URL").to_string();
        let exported = |cmd: &mut Command| {
            cmd.env("QF_STORAGE", "postgres")
                .env("QF_POSTGRES_URL", &url);
        };

        // A flag over the variables: SQLite, though PostgreSQL is exported.
        // The file takes the bundle, and the database gains no table.
        let flagged = tempfile::tempdir().expect("a directory");
        {
            let served = Served::start_in(flagged.path(), |cmd| {
                exported(cmd);
                cmd.args(["--storage", "sqlite", "--db", "flagged.sqlite"]);
            });
            assert_eq!(served.storage, "sqlite flagged.sqlite");
            assert_eq!(upload(served.address), 201);
        }
        let file = rusqlite::Connection::open(flagged.path().join("flagged.sqlite"))
            .expect("the file the flag named");
        let kept: i64 = file
            .query_row("SELECT count(*) FROM bundles", [], |row| row.get(0))
            .expect("a count");
        assert_eq!(kept, 1);
        assert_eq!(
            tables(&url),
            0,
            "a server on SQLite made a store in PostgreSQL"
        );

        // The variables alone: PostgreSQL, and no file where the server ran.
        let by_variables = tempfile::tempdir().expect("a directory");
        {
            let served = Served::start_in(by_variables.path(), exported);
            assert_eq!(served.storage, bed.storage_text());
            assert_eq!(upload(served.address), 201);
        }
        assert_eq!(
            counted(&url, "SELECT CAST(count(*) AS TEXT) FROM bundles"),
            1
        );
        assert!(holds_nothing(by_variables.path()));

        // The flags alone, beside a variable that says SQLite: the same
        // database, which holds the bundle already.
        let by_flags = tempfile::tempdir().expect("a directory");
        {
            let served = Served::start_in(by_flags.path(), |cmd| {
                cmd.env("QF_STORAGE", "sqlite").args([
                    "--storage",
                    "postgres",
                    "--postgres-url",
                    &url,
                ]);
            });
            assert_eq!(served.storage, bed.storage_text());
            assert_eq!(upload(served.address), 200);
        }
        assert!(holds_nothing(by_flags.path()));
        assert!(holds_nothing(bed.dir()));
    }

    /// Anything that opened the default SQLite path would choke on this
    /// file. A server on PostgreSQL neither reads it nor changes it, through
    /// a bundle, a job and a look at its history.
    #[test]
    fn serve_run_on_postgresql_never_opens_a_file_at_the_default_sqlite_path() {
        let Some(bed) = TestBed::on_postgres() else {
            return;
        };
        let path = bed.dir().join("data").join("market.sqlite");
        let beside = path.parent().expect("a directory");
        std::fs::create_dir_all(beside).expect("the directory");
        std::fs::write(&path, b"not a database").expect("the file");
        seed(&bed);
        {
            let served = Served::start(&bed);
            assert_eq!(served.storage, bed.storage_text());
            assert_eq!(upload(served.address), 201);
            let body = submission(&bundle()).to_string();
            let submitted = request(
                served.address,
                "POST",
                "/v1/backtests",
                &[("Content-Type", "application/json")],
                Some(body.as_bytes()),
            );
            assert_eq!(submitted.status, 201, "{}", submitted.text());
            let queued: serde_json::Value = submitted.json();
            let job = queued["job_id"].as_str().expect("a job id");
            until_state(served.address, job, "failed");
            let markets = request(served.address, "GET", "/v1/markets", &[], None);
            assert_eq!(markets.status, 200, "{}", markets.text());
            assert!(markets.text().contains("BTCUSDT"), "{}", markets.text());
        }
        assert_eq!(std::fs::read(&path).expect("the file"), b"not a database");
        assert_eq!(
            std::fs::read_dir(beside).expect("the directory").count(),
            1,
            "a journal appeared beside it"
        );
    }
}

#[cfg(unix)]
pub(crate) mod signals {
    use std::process::Command;

    use super::*;

    /// How long a fresh connection's first bytes are given to reach the
    /// server before the test goes on as if the server had read them.
    const SETTLE: Duration = Duration::from_millis(500);

    impl Served {
        /// The stdout lines not yet read, once the process has exited.
        pub(crate) fn rest_of_stdout(&self) -> Vec<String> {
            self.lines.iter().collect()
        }

        /// Sends the signal `name`, such as `TERM`, as `kill -s` does.
        pub(crate) fn signal(&self, name: &str) {
            let pid = self.child.id().to_string();
            let status = Command::new("kill")
                .args(["-s", name, &pid])
                .status()
                .expect("kill runs");
            assert!(status.success(), "kill -s {name} {pid}: {status}");
        }

        /// A request still in progress: a fresh connection whose headers
        /// lack the blank line that ends them. The server keeps such a
        /// connection open through its shutdown, until it can answer.
        pub(crate) fn start_request(&self) -> TcpStream {
            unfinished_request(self.address, "/healthz")
        }

        /// Whether the process still runs.
        pub(crate) fn runs(&mut self) -> bool {
            let status = self.child.try_wait().expect("the process status");
            status.is_none()
        }

        /// Waits until the server refuses new connections: it has stopped
        /// accepting them.
        pub(crate) fn wait_until_refused(&self) {
            let deadline = Instant::now() + PATIENCE;
            while TcpStream::connect(self.address).is_ok() {
                assert!(Instant::now() < deadline, "serve run kept accepting");
                thread::sleep(Duration::from_millis(20));
            }
        }
    }

    /// `GET path` at `address`, its headers sent but for the blank line
    /// that ends them: a request in progress until that line is sent.
    pub(crate) fn unfinished_request(address: SocketAddr, path: &str) -> TcpStream {
        let mut stream = connect(address);
        let headers = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n");
        stream
            .write_all(headers.as_bytes())
            .expect("send the headers");
        thread::sleep(SETTLE);
        stream
    }

    fn stops_cleanly_on(signal: &str, reported: &str) {
        let bed = TestBed::new();
        let mut served = Served::start(&bed);
        served.signal(signal);
        let status = served.wait();
        assert!(status.success(), "{status}");
        assert_eq!(
            served.rest_of_stdout(),
            [
                format!("shutdown: {reported}"),
                "stopped: requests in progress finished".to_string()
            ]
        );
        assert_eq!(served.stderr(), "");
    }

    #[test]
    fn sigterm_stops_serve_run_cleanly() {
        stops_cleanly_on("TERM", "SIGTERM");
    }

    #[test]
    fn sigint_stops_serve_run_cleanly() {
        stops_cleanly_on("INT", "SIGINT");
    }

    #[test]
    fn serve_run_tells_a_stream_session_that_it_is_going_away_as_it_stops() {
        use quantforge::protocol::stream::CloseCode;

        let bed = TestBed::new();
        let mut served = Served::start(&bed);
        let mut session = crate::live::Session::open(served.address);
        served.signal("TERM");
        assert_eq!(session.closed(), CloseCode::GoingAway);
        let status = served.wait();
        assert!(status.success(), "{status}");
        assert_eq!(
            served.rest_of_stdout(),
            [
                "shutdown: SIGTERM".to_string(),
                "stopped: requests in progress finished".to_string()
            ]
        );
        assert_eq!(served.stderr(), "");
    }

    #[test]
    fn serve_run_stops_taking_its_markets_in_as_it_stops() {
        use quantforge::{CandleStore, ExchangeId, Interval, MarketId, Symbol};

        let stand_in = crate::streams::StandIn::pushing();
        let bed = TestBed::new();
        let mut served = Served::start_with(&bed, |cmd| {
            cmd.args(["--base-url", &stand_in.url]).args([
                "--ingest",
                "BTCUSDT:1s",
                "--ingest-transport",
                "ws",
            ]);
        });
        assert_eq!(served.ingest, ["binance_spot BTCUSDT 1s"]);
        // A bar is stored: the server follows the exchange's stream.
        let store = bed.store();
        let symbol = Symbol::new("BTCUSDT").expect("a symbol");
        let market = MarketId::new(ExchangeId::BinanceSpot, symbol, Interval::S1);
        let newest = || store.max_open_time_ms(&market).expect("the newest bar");
        let deadline = Instant::now() + PATIENCE;
        while newest().is_none() {
            assert!(Instant::now() < deadline, "the server stored no bar");
            thread::sleep(Duration::from_millis(20));
        }

        // A request in progress holds the server in its shutdown: whatever
        // stops meanwhile was stopped by the server, not by its exit.
        let mut request = served.start_request();
        served.signal("TERM");
        assert_eq!(served.next("shutdown"), "SIGTERM");
        served.wait_until_refused();
        // The bar it had in hand is stored by now, and no bar after it is,
        // though the exchange goes on closing one every second.
        thread::sleep(SETTLE);
        let stopped_at = newest();
        thread::sleep(Duration::from_millis(2_500));
        assert_eq!(newest(), stopped_at, "a bar stored while the server stops");
        let running = served.child.try_wait().expect("the process status");
        assert_eq!(running, None, "the server exited before its request");

        request.write_all(b"\r\n").expect("finish the request");
        assert_eq!(response(request), (200, "ok".to_string()));
        assert!(served.wait().success());
        assert_eq!(served.next("stopped"), "requests in progress finished");
        assert_eq!(served.stderr(), "");
        assert_eq!(newest(), stopped_at);
    }

    #[test]
    fn serve_run_answers_a_request_in_progress_before_it_exits() {
        let bed = TestBed::new();
        let mut served = Served::start(&bed);
        let mut request = served.start_request();
        served.signal("TERM");
        assert_eq!(served.next("shutdown"), "SIGTERM");
        served.wait_until_refused();

        request.write_all(b"\r\n").expect("finish the request");
        assert_eq!(response(request), (200, "ok".to_string()));
        assert!(served.wait().success());
        assert_eq!(served.next("stopped"), "requests in progress finished");
    }

    #[test]
    fn serve_run_closes_the_log_stream_of_a_job_that_has_not_ended_as_it_stops() {
        use tungstenite::Message;
        use tungstenite::protocol::frame::coding::CloseCode;
        use tungstenite::stream::MaybeTlsStream;

        let bed = TestBed::new();
        let mut served = Served::start(&bed);
        // A job that runs nowhere: its stream has nothing to say, and waits.
        let job = crate::jobs::left_running(&bed);
        let url = format!("ws://{}/v1/backtests/{job}/logs", served.address);
        let (mut socket, _) = tungstenite::connect(url).expect("a log stream");
        if let MaybeTlsStream::Plain(tcp) = socket.get_mut() {
            tcp.set_read_timeout(Some(PATIENCE))
                .expect("a bound on each read");
        }

        served.signal("TERM");
        assert_eq!(served.next("shutdown"), "SIGTERM");
        // Told that the server is going, with no end: the job has none.
        let close = loop {
            match socket.read().expect("the server's close") {
                Message::Close(close) => break close.expect("a close that says why"),
                Message::Ping(_) => {}
                other => panic!("a stream of a job that runs nowhere sent {other:?}"),
            }
        };
        assert_eq!(close.code, CloseCode::Away);
        assert_eq!(
            close.reason.as_str(),
            "the server is stopping; ask again once it is back"
        );
        assert!(served.wait().success());
        assert_eq!(served.next("stopped"), "requests in progress finished");
        assert_eq!(served.stderr(), "");
    }

    #[test]
    fn a_second_signal_stops_serve_run_without_waiting() {
        let bed = TestBed::new();
        let mut served = Served::start(&bed);
        let _request = served.start_request();
        served.signal("TERM");
        assert_eq!(served.next("shutdown"), "SIGTERM");
        served.signal("INT");

        assert_eq!(served.wait().code(), Some(1));
        assert!(
            served.rest_of_stdout().is_empty(),
            "it reported stopping cleanly"
        );
        let stderr = served.stderr();
        assert!(
            stderr.contains(
                "SIGINT received while finishing requests in progress; stopped without waiting \
                 for them"
            ),
            "{stderr}"
        );
    }
}
