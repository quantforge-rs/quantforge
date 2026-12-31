//! `serve run --server-token`, as a process: a server given a token says
//! so, and answers its history, its jobs and its stream to a caller that
//! sends the token and to no other, while a probe is answered to anyone; a
//! `--remote` command is let in with the token, and told where to give it
//! without; and a server that listens beyond this machine without a token
//! says that it answers whoever reaches it. The token of a `--data-source`
//! is in [`data_source`](crate::data_source), and where each token comes
//! from, a flag or its variable, in [`precedence`](crate::precedence).

use std::io::{BufRead, BufReader};
use std::process::{Child, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use quantforge::protocol::ErrorCode;
use quantforge::protocol::stream::{CloseCode, ServerFrame};
use quantforge::{ExchangeId, Interval, MarketId, Symbol};
use serde_json::Value;

use crate::harness::{TestBed, isolated_cmd, isolated_std_cmd};
use crate::history::request;
use crate::jobs::{bundle, seed, submission};
use crate::live::{Session, subscribe};
use crate::serve::{Served, get};

/// The token the tests' server takes.
const TOKEN: &str = "the-servers-own";

/// 2026-10-20T00:00:00Z, where the seeded bars start.
const T: i64 = 1_792_454_400_000;
const MINUTE: i64 = 60_000;

/// What a caller without a token is told, and one with another's.
const NONE: &str = "this server takes a token, and the request carries none";
const UNKNOWN: &str = "the token is unknown to this server or has expired";

/// A server on `bed`'s store that takes [`TOKEN`], by its variable.
fn guarded(bed: &TestBed) -> Served {
    Served::start_with(bed, |cmd| {
        cmd.env("QF_SERVER_TOKEN", TOKEN);
    })
}

#[test]
fn serve_run_with_a_token_answers_its_token_alone_on_every_surface_and_a_probe_to_anyone() {
    let bed = TestBed::new();
    seed(&bed);
    let mut served = guarded(&bed);
    assert_eq!(served.access, "token");
    assert_eq!(get(served.address, "/healthz"), (200, "ok".to_string()));

    // The history, the jobs, the server's own word of itself, and a path
    // it does not answer: each as it answers once the caller is let in.
    let range = format!(
        "/v1/candles?exchange=binance&symbol=BTCUSDT&interval=1m&start_open_ms={T}&\
         end_open_ms={}",
        T + 9 * MINUTE
    );
    let job = submission(&bundle()).to_string();
    let asked: [(&str, &str, Option<&[u8]>, u16); 6] = [
        ("GET", "/version", None, 200),
        ("GET", "/v1/markets", None, 200),
        ("GET", &range, None, 200),
        ("GET", "/v1/backtests", None, 200),
        // The job's bundle was never uploaded.
        ("POST", "/v1/backtests", Some(job.as_bytes()), 400),
        ("GET", "/nope", None, 404),
    ];
    let theirs = format!("Bearer {TOKEN}");
    for (method, path, body, let_in) in asked {
        let what = format!("{method} {path}");
        let with = |authorization: Option<&str>| {
            let mut extra = vec![("Content-Type", "application/json")];
            extra.extend(authorization.map(|sent| ("Authorization", sent)));
            request(served.address, method, path, &extra, body)
        };
        for (sent, said) in [(None, NONE), (Some("Bearer not-the-servers"), UNKNOWN)] {
            let refused = with(sent);
            assert_eq!(refused.status, 401, "{what}: {}", refused.text());
            assert_eq!(refused.header("www-authenticate"), Some("Bearer"), "{what}");
            let envelope: Value = refused.json();
            assert_eq!(envelope["error"]["code"], "unauthorized", "{what}");
            assert_eq!(envelope["error"]["message"], said, "{what}");
        }
        let answered = with(Some(&theirs));
        assert_eq!(answered.status, let_in, "{what}: {}", answered.text());
    }

    // The stream opens to anyone, and a session to the token alone.
    for (token, said) in [
        (
            "",
            "this server takes a token, and the session's hello carries none",
        ),
        ("not-the-servers", UNKNOWN),
    ] {
        let mut session = Session::greeting(served.address, token);
        match session.frame() {
            ServerFrame::Error(refused) => {
                assert_eq!(refused.code, ErrorCode::Unauthorized, "{token:?}");
                assert_eq!(refused.message, said, "{token:?}");
            }
            other => panic!("a hello with {token:?} was answered {other:?}"),
        }
        assert_eq!(session.closed(), CloseCode::Unauthorized, "{token:?}");
    }
    let market = MarketId::new(
        ExchangeId::BinanceSpot,
        Symbol::new("BTCUSDT").expect("a symbol"),
        Interval::M1,
    );
    let mut session = Session::open_as(served.address, TOKEN);
    session.say(&subscribe(&market, T + 9 * MINUTE));
    match session.frame() {
        ServerFrame::BarClosed(closed) => assert_eq!(closed.bar.open_time_ms, T + 9 * MINUTE),
        other => panic!("no bar: {other:?}"),
    }

    // Nothing the server wrote shows its token.
    served.kill();
    assert_eq!(served.stderr(), "");
}

#[test]
fn a_remote_command_is_let_in_with_the_servers_token_and_told_where_to_give_it_without() {
    let bed = TestBed::new();
    let served = guarded(&bed);
    let job = "0".repeat(32);
    let give = "; give the server's token with --remote-token or QF_REMOTE_TOKEN";
    let no_job = format!("the server holds no job {job}");
    type Configure = fn(&mut assert_cmd::Command);
    let cases: [(Configure, String); 5] = [
        (|_| {}, format!("{NONE}{give}")),
        (
            |cmd| {
                cmd.args(["--remote-token", "not-the-servers"]);
            },
            format!("{UNKNOWN}{give}"),
        ),
        // The token of a `--data-source` is no token of this command's.
        (
            |cmd| {
                cmd.env("QF_DATA_SOURCE_TOKEN", TOKEN);
            },
            format!("{NONE}{give}"),
        ),
        // With the server's own, it is asked for the job, and holds none.
        (
            |cmd| {
                cmd.env("QF_REMOTE_TOKEN", TOKEN);
            },
            no_job.clone(),
        ),
        (
            |cmd| {
                cmd.args(["--remote-token", TOKEN]);
            },
            no_job.clone(),
        ),
    ];
    for (configure, said) in cases {
        let mut cmd = isolated_cmd();
        cmd.current_dir(bed.dir())
            .args(["backtest", "jobs", "status", &job])
            .args(["--remote", &format!("http://{}", served.address)]);
        configure(&mut cmd);
        let output = cmd.output().expect("a run");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains(&said), "{said}: {stderr}");
        assert!(!stderr.contains(TOKEN), "{stderr}");
    }
}

/// A process that is killed, and waited for, when this is dropped: however
/// the test that started it leaves.
struct Killed(Child);

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// What `serve run` prints, at the level that shows its warnings, up to the
/// line that says where it listens: on `listen`, with `token` where one is
/// given. The server is then killed.
fn start_lines(listen: &str, token: Option<&str>) -> Vec<String> {
    let bed = TestBed::new();
    let temp = tempfile::tempdir().expect("a temporary directory");
    let mut cmd = isolated_std_cmd();
    cmd.current_dir(bed.dir())
        .args(["--log-level", "warn", "--db"])
        .arg(bed.db_path())
        .args(["serve", "run", "--listen", listen]);
    for variable in ["TMPDIR", "TMP", "TEMP"] {
        cmd.env(variable, temp.path());
    }
    if let Some(token) = token {
        cmd.env("QF_SERVER_TOKEN", token);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = Killed(cmd.spawn().expect("serve run starts"));
    let stdout = child.0.stdout.take().expect("its stdout");
    let (sender, lines) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let mut printed = Vec::new();
    loop {
        let line = lines
            .recv_timeout(Duration::from_secs(30))
            .unwrap_or_else(|error| panic!("no `listening:` line: {error}; {printed:?}"));
        let listening = line.starts_with("listening: ");
        printed.push(line);
        if listening {
            break;
        }
    }
    drop(child);
    printed
}

#[test]
fn serve_run_without_a_token_says_that_it_answers_anyone_where_it_listens_beyond_this_machine() {
    let warning = "the server takes no token and listens beyond this machine";
    let warned = |lines: &[String]| lines.iter().filter(|line| line.contains(warning)).count();

    let exposed = start_lines("0.0.0.0:0", None);
    assert_eq!(warned(&exposed), 1, "{exposed:?}");
    let said = exposed
        .iter()
        .find(|line| line.contains(warning))
        .expect("the warning");
    assert!(said.contains("WARN"), "{said}");
    assert!(
        said.contains(
            "set --server-token or QF_SERVER_TOKEN, or keep it behind a proxy that checks who \
             asks"
        ),
        "{said}"
    );
    assert!(exposed.contains(&"access: open".to_string()), "{exposed:?}");

    // With a token, or on this machine alone, it has nothing to say.
    let guarded = start_lines("0.0.0.0:0", Some(TOKEN));
    assert_eq!(warned(&guarded), 0, "{guarded:?}");
    assert!(
        guarded.contains(&"access: token".to_string()),
        "{guarded:?}"
    );
    assert!(
        !guarded.iter().any(|line| line.contains(TOKEN)),
        "{guarded:?}"
    );
    let local = start_lines("127.0.0.1:0", None);
    assert_eq!(warned(&local), 0, "{local:?}");
}
