//! `--data-source`: a bot and a sync on another instance's bars, each as a
//! process, end to end. A server, `serve run --ingest`, takes a market in
//! from a stand-in for Binance whose bars close when the test says so, and
//! a `trade run --data-source` in another process, with a store of its own,
//! trades on what the server stores, asking the stand-in for the market's
//! rules alone.
//!
//! - The session is run twice, once on the exchange's own bars and once on
//!   the server's, over the same bars: the two stores then hold the same
//!   journal, every decimal with its scale, and the same candles. The
//!   server and the client are each on SQLite and on PostgreSQL, in all
//!   four pairings.
//! - The server is killed under a bot that is running, and stays away while
//!   bars close: the bot waits, and decides on each of them once when a
//!   server is back on the store. The bot itself is then killed and started
//!   again, and takes its journal up. What it leaves is the journal of the
//!   same session on the exchange's own bars, where nothing went away.
//! - A live run's bars are the server's and its orders the exchange's: the
//!   exchange is asked for no bar, and holds the one order.
//! - `data sync --data-source` stores what a sync of the exchange stores,
//!   over the server's history and, with `--transport ws`, its stream, and
//!   asks no exchange anything.
//! - A server that takes a token answers a sync and a run that send it,
//!   with `--data-source-token` or its variable, on its pages and on its
//!   stream, and refuses one that sends none, or `--remote-token`'s.
//!
//! Every bar is a minute's, of a few minutes ago: the engine reads the wall
//! clock, and a bar it is handed has closed long before.

use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::ops::RangeInclusive;
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use http_body_util::Full;
use hyper::body::Bytes;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use predicates::prelude::*;
use quantforge::{
    AnyStore, CandleQuery, CandleStore, ExchangeId, ExecutionMode, Interval, MarketId,
    OrderIdentity, RunJournalStore, RunStatus, Symbol, ms_to_rfc3339, now_utc_ms,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::harness::{CliOutput, TestBed, cli_cmd, offline_cmd_with_log, std_cmd};
use crate::history::text;
use crate::ingest::until;
use crate::mock_binance::{
    MockBinance, Scenario, exchange_info_btcusdt, kline_row, order_full_response,
};
use crate::serve::Served;
use crate::source::Door;
use crate::stand_in;

const MINUTE: i64 = 60_000;

/// The run every session here is.
const RUN: &str = "session";

/// The strategy of every session: long from the fourth bar it is handed,
/// flat from the seventh, and long again from the eighth, a run's warm-up
/// counted among them.
const LONG: [usize; 2] = [4, 8];
const FLAT: [usize; 1] = [7];

/// What each bar closes at, in turn: no two alike, and none a round number
/// of the quote asset, so that a quantity and a trade's result have digits
/// to lose.
const CLOSES: [&str; 8] = [
    "100.00000000",
    "100.37000000",
    "101.12000000",
    "104.25000000",
    "103.10000000",
    "105.87000000",
    "107.31000000",
    "102.45000000",
];

/// What a bot logs of a poll its server did not answer.
const LOST: &str = "the run could not read its bars";

/// An address nothing listens on: an exchange that is never to be asked.
const NOWHERE: &str = "http://127.0.0.1:9/";

fn market() -> MarketId {
    MarketId::new(
        ExchangeId::BinanceSpot,
        Symbol::new("BTCUSDT").expect("a symbol"),
        Interval::M1,
    )
}

/// The open time of the first bar: a quarter of an hour ago, on the minute.
fn anchor_ms() -> i64 {
    now_utc_ms() / MINUTE * MINUTE - 15 * MINUTE
}

/// A stand-in for Binance whose klines are the bars the test has closed
/// and no others, answered by the window a request asks for, as an exchange
/// answers, with the market's rules beside them. It stops when dropped.
struct Tape {
    url: String,
    anchor: i64,
    closed: Arc<Mutex<Vec<Value>>>,
    asked: Arc<Mutex<Vec<String>>>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    join: Option<JoinHandle<()>>,
}

impl Tape {
    /// A stand-in whose first bar opens at `anchor`, with none closed yet.
    fn start(anchor: i64) -> Self {
        let closed: Arc<Mutex<Vec<Value>>> = Arc::default();
        let asked: Arc<Mutex<Vec<String>>> = Arc::default();
        let (rows, paths) = (closed.clone(), asked.clone());
        let (shutdown, mut stop) = tokio::sync::oneshot::channel::<()>();
        let (bound, address) = std::sync::mpsc::channel();
        let join = thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime");
            runtime.block_on(async move {
                let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
                bound
                    .send(listener.local_addr().expect("an address"))
                    .expect("the address sent");
                loop {
                    let tcp = tokio::select! {
                        _ = &mut stop => break,
                        accepted = listener.accept() => match accepted {
                            Ok((tcp, _)) => tcp,
                            Err(_) => break,
                        },
                    };
                    let (rows, paths) = (rows.clone(), paths.clone());
                    tokio::spawn(async move {
                        let service = service_fn(move |request: Request<hyper::body::Incoming>| {
                            let (status, body) = answer(&rows, &paths, &request);
                            async move {
                                Response::builder()
                                    .status(status)
                                    .body(Full::new(Bytes::from(body)))
                            }
                        });
                        let _ = hyper::server::conn::http1::Builder::new()
                            .serve_connection(TokioIo::new(tcp), service)
                            .await;
                    });
                }
            });
        });
        let address: SocketAddr = address.recv().expect("the stand-in's address");
        Self {
            url: format!("http://{address}/"),
            anchor,
            closed,
            asked,
            shutdown: Some(shutdown),
            join: Some(join),
        }
    }

    /// The open time of bar `index`, counted from 0.
    fn bar(&self, index: usize) -> i64 {
        self.anchor + i64::try_from(index).expect("an index") * MINUTE
    }

    /// Closes the bars `indices`, which follow the ones closed before.
    fn close(&self, indices: RangeInclusive<usize>) {
        let mut closed = self.closed.lock().expect("the bars");
        for index in indices {
            assert_eq!(closed.len(), index, "the bars close in turn");
            closed.push(kline_row(self.bar(index), CLOSES[index]));
        }
    }

    /// The paths it was asked for, in turn.
    fn asked(&self) -> Vec<String> {
        self.asked.lock().expect("the paths").clone()
    }
}

impl Drop for Tape {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// What the stand-in answers `request` with: the rules, the clock, or the
/// closed bars that open in the window asked for, as many as its limit.
fn answer(
    closed: &Mutex<Vec<Value>>,
    asked: &Mutex<Vec<String>>,
    request: &Request<hyper::body::Incoming>,
) -> (u16, String) {
    let path = request.uri().path();
    asked.lock().expect("the paths").push(path.to_string());
    let query = request.uri().query().unwrap_or("");
    let param = |name: &str| {
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix(&format!("{name}=")))
            .and_then(|value| value.parse::<i64>().ok())
    };
    match path {
        "/api/v3/exchangeInfo" => (200, exchange_info_btcusdt().to_string()),
        "/api/v3/time" => (200, json!({ "serverTime": now_utc_ms() }).to_string()),
        "/api/v3/klines" => {
            let (start, end) = (
                param("startTime").unwrap_or(i64::MIN),
                param("endTime").unwrap_or(i64::MAX),
            );
            let limit = usize::try_from(param("limit").unwrap_or(500)).expect("a limit");
            let rows: Vec<Value> = closed
                .lock()
                .expect("the bars")
                .iter()
                .filter(|row| {
                    let open = row[0].as_i64().expect("an open time");
                    (start..=end).contains(&open)
                })
                .take(limit)
                .cloned()
                .collect();
            (200, Value::Array(rows).to_string())
        }
        _ => (404, "{}".to_string()),
    }
}

/// `serve run` on `bed`'s store, which holds the bars `tape` has closed so
/// far, synced as any instance syncs them, and takes in each one it closes
/// from now on.
fn serving(bed: &TestBed, tape: &Tape) -> Served {
    serving_behind(bed, tape, None)
}

/// [`serving`], by a server that takes `token` where one is given.
fn serving_behind(bed: &TestBed, tape: &Tape, token: Option<&str>) -> Served {
    let last = tape.closed.lock().expect("the bars").len() - 1;
    cli_cmd(bed, "error")
        .args(["--base-url", &tape.url])
        .args(["data", "sync", "--symbol", "BTCUSDT", "--interval", "1m"])
        .args(["--start", &ms_to_rfc3339(tape.bar(0))])
        .args(["--end", &ms_to_rfc3339(tape.bar(last))])
        .assert()
        .success();
    let served = Served::start_with(bed, |cmd| {
        cmd.args(["--base-url", &tape.url]).args([
            "--ingest",
            "BTCUSDT:1m",
            "--ingest-poll-secs",
            "1",
        ]);
        if let Some(token) = token {
            cmd.env("QF_SERVER_TOKEN", token);
        }
    });
    assert_eq!(served.ingest, ["binance_spot BTCUSDT 1m"]);
    served
}

/// Waits until `bed`'s store holds bar `index` of `tape`.
fn holds(bed: &TestBed, tape: &Tape, index: usize) {
    let store = bed.store();
    until("bar in the server's store", || {
        let newest = store.max_open_time_ms(&market()).expect("the newest bar");
        (newest >= Some(tape.bar(index))).then_some(())
    });
}

/// `http://` and `address`, as `--data-source` takes a server.
fn at(address: SocketAddr) -> String {
    format!("http://{address}")
}

/// The flags of the session's run, after its global ones: a dry run unless
/// `extra` says otherwise, which polls every second.
fn session(extra: &[&str]) -> Vec<String> {
    let mut flags: Vec<String> = ["trade", "run", "--symbol", "BTCUSDT", "--interval", "1m"]
        .into_iter()
        .chain(["--bootstrap-bars", "30", "--poll-secs", "1"])
        .chain(["--quote-order-qty", "100", "--run-id", RUN])
        .chain(extra.iter().copied())
        .map(String::from)
        .collect();
    flags.extend(stand_in::strategy(&LONG, &FLAT));
    flags
}

/// One run of the session on `bed` that ends after a poll, with `exchange`
/// as its exchange, on the bars of the server at `server` or, without one,
/// on the exchange's own: what it printed.
fn bounded(bed: &TestBed, exchange: &Tape, server: Option<SocketAddr>) -> CliOutput {
    let mut cmd = cli_cmd(bed, "error");
    cmd.args(["--base-url", &exchange.url])
        .args(session(&["--max-loops", "1"]));
    if let Some(server) = server {
        cmd.args(["--data-source", &at(server)]);
    }
    let assert = cmd.timeout(Duration::from_secs(120)).assert().success();
    CliOutput::from_assert(&assert)
}

/// What a run says it did: the bars it decided on, the orders it sent and
/// the trades it closed.
fn did(output: &CliOutput) -> [Option<&str>; 3] {
    ["processed_bars", "submitted_orders", "closed_trades"].map(|key| output.get(key))
}

/// The journal `store` holds of the session, as text, every decimal with
/// its scale: the run, with the clock's readings taken out of it, each
/// order it sent, each row of the order journal those orders have, and
/// each trade it closed.
fn journal(store: &AnyStore) -> Vec<String> {
    let mut state = store
        .load_run_state(RUN)
        .expect("a journal read")
        .expect("the run");
    // When the run was started, saved last and stopped: the clock's alone.
    state.started_at_ms = 0;
    state.updated_at_ms = 0;
    state.stopped_at_ms = state.stopped_at_ms.map(|_| 0);
    let mut rows = vec![format!("{state:?}")];
    let orders = store.list_order_events(RUN, 100).expect("the orders");
    for order in &orders {
        rows.push(format!("{order:?}"));
        let identity = OrderIdentity {
            exchange: ExchangeId::BinanceSpot,
            environment: None,
            account: None,
            symbol: order.symbol.clone(),
            client_order_id: order.client_order_id.clone().expect("a client order id"),
        };
        let transitions = store.list_order_transitions(&identity);
        for mut transition in transitions.expect("the order journal") {
            transition.recorded_at_ms = 0;
            rows.push(format!("{transition:?}"));
        }
    }
    let trades = store.list_closed_trades(RUN, 100).expect("the trades");
    rows.extend(trades.iter().map(|trade| format!("{trade:?}")));
    rows
}

/// The candles `bed`'s store holds of the market, each as text.
fn candles(bed: &TestBed) -> Vec<String> {
    let stored = bed.store().load_candles(&market(), CandleQuery::default());
    stored.expect("the candles").iter().map(text).collect()
}

/// A command that keeps running while the test goes on, and what it has
/// printed so far, its errors among it. Dropping it kills the process.
struct Running {
    child: Child,
    printed: Arc<Mutex<String>>,
    reading: Vec<JoinHandle<()>>,
}

impl Running {
    fn start(mut cmd: std::process::Command) -> Self {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("the command starts");
        let printed: Arc<Mutex<String>> = Arc::default();
        let mut reading = Vec::new();
        let stdout = child.stdout.take().expect("its stdout");
        let stderr = child.stderr.take().expect("its stderr");
        let streams: [Box<dyn std::io::Read + Send>; 2] = [Box::new(stdout), Box::new(stderr)];
        for stream in streams {
            let printed = printed.clone();
            reading.push(thread::spawn(move || {
                for line in BufReader::new(stream).lines() {
                    let Ok(line) = line else { break };
                    let mut printed = printed.lock().expect("what it printed");
                    printed.push_str(&line);
                    printed.push('\n');
                }
            }));
        }
        Self {
            child,
            printed,
            reading,
        }
    }

    fn printed(&self) -> String {
        self.printed.lock().expect("what it printed").clone()
    }

    /// Waits until `met` answers, and fails where the command ends first.
    fn until<T>(&mut self, what: &str, mut met: impl FnMut(&Self) -> Option<T>) -> T {
        until(what, || {
            let ended = self.child.try_wait().expect("a look at the process");
            assert!(
                ended.is_none(),
                "the command ended, {ended:?}, before {what}:\n{}",
                self.printed()
            );
            met(self)
        })
    }

    /// Waits for the command to end by itself, and returns whether it
    /// succeeded and everything it printed.
    fn finish(mut self) -> (bool, String) {
        let status = until("end of the command", || {
            self.child.try_wait().expect("a look at the process")
        });
        (status.success(), self.read_out())
    }

    /// Kills the command where it stands, and returns what it printed.
    fn kill(mut self) -> String {
        self.child.kill().expect("kill the command");
        let _ = self.child.wait();
        self.read_out()
    }

    fn read_out(&mut self) -> String {
        for reading in self.reading.drain(..) {
            let _ = reading.join();
        }
        self.printed()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Waits until the session's run on `store`, which `bot` is, has decided
/// on bar `index` of `tape`.
fn decided(bot: &mut Running, store: &AnyStore, tape: &Tape, index: usize) {
    bot.until("decision on the bar", |_| {
        let state = store.load_run_state(RUN).expect("a journal read")?;
        (state.last_processed_open_time_ms == Some(tape.bar(index))).then_some(())
    });
}

/// The backend a bed is on.
#[derive(Clone, Copy, Debug)]
enum Backend {
    Sqlite,
    #[cfg(feature = "postgres")]
    Postgres,
}

/// A bed on `backend`, or `None`, with a note, where the tests were given
/// no PostgreSQL server.
fn bed_on(backend: Backend) -> Option<TestBed> {
    match backend {
        Backend::Sqlite => Some(TestBed::new()),
        #[cfg(feature = "postgres")]
        Backend::Postgres => TestBed::on_postgres(),
    }
}

/// The beds of a scenario: the server's, its client's, and the one the
/// same session runs on with no server.
struct Beds {
    served: TestBed,
    remote: TestBed,
    local: TestBed,
}

/// Runs `scenario` with a server on `server` and, on `client`, its client
/// and the session it is compared with. A bed on PostgreSQL holds no file
/// afterwards.
fn paired(server: Backend, client: Backend, scenario: fn(&Beds)) {
    let (Some(served), Some(remote), Some(local)) =
        (bed_on(server), bed_on(client), bed_on(client))
    else {
        return;
    };
    let beds = Beds {
        served,
        remote,
        local,
    };
    scenario(&beds);
    for bed in [&beds.served, &beds.remote, &beds.local] {
        if bed.postgres_url().is_some() {
            assert_eq!(bed.created(), Vec::<std::ffi::OsString>::new());
        }
    }
}

/// Runs each scenario named on each pairing listed, as a test named by the
/// pairing in a module named by the scenario.
macro_rules! on_pairings {
    ($scenario:ident: $($name:ident($server:ident, $client:ident)),+ $(,)?) => {
        mod $scenario {
            use super::{Backend, paired};
            $(on_pairings!(@test $scenario, $name, $server, $client);)+
        }
    };
    (@test $scenario:ident, $name:ident, Sqlite, Sqlite) => {
        #[test]
        fn $name() {
            paired(Backend::Sqlite, Backend::Sqlite, super::$scenario);
        }
    };
    (@test $scenario:ident, $name:ident, $server:ident, $client:ident) => {
        #[cfg(feature = "postgres")]
        #[test]
        fn $name() {
            paired(Backend::$server, Backend::$client, super::$scenario);
        }
    };
}

fn a_dry_run_on_a_servers_bars_leaves_the_journal_of_one_on_the_exchanges_own(beds: &Beds) {
    let anchor = anchor_ms();
    let tape = Tape::start(anchor);
    tape.close(0..=2);
    let server = serving(&beds.served, &tape);
    // The exchange as the server's client reaches it: one that closes no
    // bar, so that whatever bar the client decides on is the server's.
    let rules = Tape::start(anchor);

    // The session starts: three bars to warm up on, and none to decide on.
    let local = bounded(&beds.local, &tape, None);
    let remote = bounded(&beds.remote, &rules, Some(server.address));
    assert_eq!(did(&local), [Some("0"), Some("0"), Some("0")]);
    assert_eq!(did(&remote), did(&local));
    // The run on the server's bars says which server it reads them from.
    assert_eq!(
        remote.get("data_source"),
        Some(
            format!(
                "http://{}/ (QuantForge {}, protocol v1)",
                server.address,
                env!("CARGO_PKG_VERSION")
            )
            .as_str()
        )
    );
    assert_eq!(local.get("data_source"), None);

    // Four bars close, which the server takes in. Taken up again, the run
    // decides on each: it enters on the first of them and leaves on the
    // last.
    tape.close(3..=6);
    holds(&beds.served, &tape, 6);
    let local = bounded(&beds.local, &tape, None);
    let remote = bounded(&beds.remote, &rules, Some(server.address));
    assert_eq!(did(&local), [Some("4"), Some("2"), Some("1")]);
    assert_eq!(did(&remote), did(&local));

    // The same journal, row for row and digit for digit, and the same
    // candles, which are the server's.
    let (kept, compared) = (beds.remote.store(), beds.local.store());
    let rows = journal(&kept);
    assert_eq!(rows, journal(&compared));
    // The run, two orders with two rows of the order journal each, and the
    // trade they closed.
    assert_eq!(rows.len(), 8, "{rows:#?}");
    let state = kept.load_run_state(RUN).expect("a journal read");
    let state = state.expect("the run");
    assert_eq!(
        (state.status, state.execution_mode),
        (RunStatus::Stopped, ExecutionMode::DryRun)
    );
    assert_eq!(state.last_processed_open_time_ms, Some(tape.bar(6)));
    assert_eq!(candles(&beds.remote), candles(&beds.local));
    assert_eq!(candles(&beds.remote), candles(&beds.served));
    assert_eq!(candles(&beds.remote).len(), 7);

    // The client asked its exchange for the market's rules, once a run, and
    // for nothing else: no bar, above all.
    assert_eq!(rules.asked(), ["/api/v3/exchangeInfo"; 2]);
}

on_pairings!(a_dry_run_on_a_servers_bars_leaves_the_journal_of_one_on_the_exchanges_own:
    a_sqlite_server_and_a_sqlite_client(Sqlite, Sqlite),
    a_sqlite_server_and_a_postgres_client(Sqlite, Postgres),
    a_postgres_server_and_a_sqlite_client(Postgres, Sqlite),
    a_postgres_server_and_a_postgres_client(Postgres, Postgres),
);

fn a_bot_goes_on_through_its_servers_restart_and_through_its_own(beds: &Beds) {
    let anchor = anchor_ms();
    let tape = Tape::start(anchor);
    tape.close(0..=2);
    let door = Door::open();
    let mut server = serving(&beds.served, &tape);
    door.leads_to(Some(server.address));
    let rules = Tape::start(anchor);

    // A bot that runs until it is killed, at the one address it is given.
    let mut cmd = std_cmd(&beds.remote, "info", &rules.url);
    cmd.args(session(&["--data-source", &at(door.address)]));
    let mut bot = Running::start(cmd);
    let store = beds.remote.store();
    decided(&mut bot, &store, &tape, 2);
    // The fourth bar it is handed: it enters.
    tape.close(3..=3);
    decided(&mut bot, &store, &tape, 3);

    // The server is killed under it, and stays away while two bars close
    // and the bot's polls fail.
    server.kill();
    door.leads_to(None);
    tape.close(4..=5);
    bot.until("poll that failed", |bot| {
        (bot.printed().matches(LOST).count() >= 2).then_some(())
    });
    let state = store.load_run_state(RUN).expect("a journal read");
    let state = state.expect("the run");
    assert_eq!(state.last_processed_open_time_ms, Some(tape.bar(3)));
    assert_eq!(state.status, RunStatus::Running);

    // A server started on the same store takes in what closed meanwhile,
    // and one bar more: the bot finds it at its address, decides on each
    // bar once, in turn, and leaves on the last.
    let server = serving_again(&beds.served, &tape);
    door.leads_to(Some(server.address));
    tape.close(6..=6);
    decided(&mut bot, &store, &tape, 6);
    bot.until("word that the bars are back", |bot| {
        bot.printed()
            .contains("the run reads its bars again")
            .then_some(())
    });

    // The bot is killed where it stands, with no chance to record a stop.
    // Started again, it takes its journal up, and enters on the bar that
    // closed meanwhile.
    let printed = bot.kill();
    assert!(!printed.contains("Error:"), "{printed}");
    tape.close(7..=7);
    holds(&beds.served, &tape, 7);
    let resumed = bounded(&beds.remote, &rules, Some(door.address));
    assert_eq!(did(&resumed), [Some("1"), Some("1"), Some("0")]);

    // The same session on the exchange's own bars, where nothing went
    // away: started on three bars, taken up when four more have closed,
    // and again after the last.
    let exchange = Tape::start(anchor);
    exchange.close(0..=2);
    bounded(&beds.local, &exchange, None);
    exchange.close(3..=6);
    let through = bounded(&beds.local, &exchange, None);
    assert_eq!(did(&through), [Some("4"), Some("2"), Some("1")]);
    exchange.close(7..=7);
    let last = bounded(&beds.local, &exchange, None);
    assert_eq!(did(&last), did(&resumed));

    // No bar left out and none decided on twice: the journal is the one of
    // the session that nothing interrupted, row for row.
    let rows = journal(&store);
    assert_eq!(rows, journal(&beds.local.store()));
    // The run, three orders with two rows of the order journal each, and
    // the trade the first two closed.
    assert_eq!(rows.len(), 11, "{rows:#?}");
    assert_eq!(candles(&beds.remote), candles(&beds.local));
    assert_eq!(candles(&beds.remote).len(), 8);
    // The client asked its exchange for the rules alone, and was handed
    // nothing of the server's store: its address is all it was given.
    assert!(
        rules
            .asked()
            .iter()
            .all(|path| path == "/api/v3/exchangeInfo"),
        "{:?}",
        rules.asked()
    );
    if let Some(url) = beds.served.postgres_url() {
        let password = url::Url::parse(url).expect("the bed's URL");
        let password = password.password().expect("a password").to_string();
        assert!(!printed.contains(&password), "the server's password");
    }
}

/// `serve run` on `bed`'s store as [`serving`] starts it, without the sync
/// before it: a server started again takes its market up by itself.
fn serving_again(bed: &TestBed, tape: &Tape) -> Served {
    Served::start_with(bed, |cmd| {
        cmd.args(["--base-url", &tape.url]).args([
            "--ingest",
            "BTCUSDT:1m",
            "--ingest-poll-secs",
            "1",
        ]);
    })
}

on_pairings!(a_bot_goes_on_through_its_servers_restart_and_through_its_own:
    a_sqlite_server_and_a_sqlite_client(Sqlite, Sqlite),
    a_sqlite_server_and_a_postgres_client(Sqlite, Postgres),
    a_postgres_server_and_a_sqlite_client(Postgres, Sqlite),
    a_postgres_server_and_a_postgres_client(Postgres, Postgres),
);

/// The fake key's account, as a live run of the offline harness records it.
fn live_order(client_order_id: &str) -> OrderIdentity {
    crate::offline::journaled(client_order_id)
}

#[test]
fn a_live_run_on_a_servers_bars_sends_its_order_to_the_exchange_and_asks_it_for_no_bar() {
    let (served, bed) = (TestBed::new(), TestBed::new());
    let tape = Tape::start(anchor_ms());
    tape.close(0..=3);
    let server = serving(&served, &tape);

    // The exchange the run trades at: its rules, and the fill of one order.
    // Any other request it is not scripted for fails the run.
    let mut scenario = Scenario::new();
    scenario.exchange_info(exchange_info_btcusdt());
    // 100 of the quote asset at the fourth bar's close, down to the step,
    // less a fee of a thousandth in the base asset.
    scenario.order_response(order_full_response(
        "BUY",
        1_001,
        "0.95923000",
        "99.99972750",
        "104.25000000",
        "0.00095923",
    ));
    let mock = MockBinance::start(scenario);

    // Long from the fourth bar it is handed, the last of its warm-up, which
    // `--bootstrap-enter` buys as the run starts.
    let mut cmd = offline_cmd_with_log(&bed, &mock, "warn");
    cmd.args(session(&["--mode", "live", "--yes", "--bootstrap-enter"]))
        .args(["--max-loops", "1", "--data-source", &at(server.address)]);
    let assert = cmd.timeout(Duration::from_secs(120)).assert().success();
    let output = CliOutput::from_assert(&assert);
    assert_eq!(did(&output), [Some("0"), Some("1"), Some("0")]);

    // The exchange was asked for the rules, for the account's open orders
    // as a live run starts, and to take the order, signed with the
    // command's own key: never for a bar.
    let requests = mock.requests();
    assert!(
        requests
            .iter()
            .all(|request| request.path != "/api/v3/klines"),
        "{requests:?}"
    );
    let orders: Vec<_> = requests
        .iter()
        .filter(|request| request.method == "POST" && request.path == "/api/v3/order")
        .collect();
    let [order] = orders.as_slice() else {
        panic!("one order sent: {orders:?}");
    };
    assert!(order.has_param("side", "BUY"));
    assert!(order.has_param("quoteOrderQty", "100"));
    assert_eq!(order.api_key.as_deref(), Some(crate::harness::FAKE_API_KEY));

    // The run holds what the exchange says the order bought, and its order
    // is journaled under the account of the key, as any live run's is.
    let store = bed.store();
    let state = store.load_run_state(RUN).expect("a journal read");
    let state = state.expect("the run");
    assert_eq!(state.execution_mode, ExecutionMode::Live);
    assert_eq!(state.position.qty.to_string(), "0.95827077");
    let id = order.param("newClientOrderId").expect("a client order id");
    let rows = store.list_order_transitions(&live_order(id));
    assert_eq!(rows.expect("the order journal").len(), 2);
    // The bars it warmed up on are the server's.
    assert_eq!(candles(&bed), candles(&served));
}

fn a_sync_of_a_servers_bars_stores_what_a_sync_of_the_exchange_stores(beds: &Beds) {
    let tape = Tape::start(anchor_ms());
    tape.close(0..=4);
    let server = serving(&beds.served, &tape);
    let window = |last: usize| {
        [
            "--start".to_string(),
            ms_to_rfc3339(tape.bar(0)),
            "--end".to_string(),
            ms_to_rfc3339(tape.bar(last)),
        ]
    };
    let sync = ["data", "sync", "--symbol", "BTCUSDT", "--interval", "1m"];

    // Over the server's history, with an exchange that would not answer:
    // none is asked.
    let assert = cli_cmd(&beds.remote, "error")
        .args(["--base-url", NOWHERE])
        .args(sync)
        .args(window(4))
        .args(["--data-source", &at(server.address)])
        .assert()
        .success();
    let read = CliOutput::from_assert(&assert);
    assert_eq!(read.get("written"), Some("5"));
    assert!(read.get("data_source").is_some());
    assert_eq!(
        read.get("last_open_time"),
        Some(ms_to_rfc3339(tape.bar(4)).as_str())
    );

    // And by its stream, for the bars that close once the sync follows it,
    // which says at debug level that its session is open: it ends once its
    // window is complete.
    let mut cmd = std_cmd(&beds.remote, "error,quantforge=debug", NOWHERE);
    cmd.args(sync)
        .args(["--start", &ms_to_rfc3339(tape.bar(5))])
        .args(["--end", &ms_to_rfc3339(tape.bar(7))])
        .args(["--follow", "--transport", "ws"])
        .args(["--data-source", &at(server.address)]);
    let mut following = Running::start(cmd);
    following.until("session of the server's stream", |sync| {
        sync.printed().contains("candle stream open").then_some(())
    });
    tape.close(5..=7);
    let (succeeded, printed) = following.finish();
    assert!(succeeded, "{printed}");
    let followed = CliOutput::parse(printed.as_bytes());
    assert_eq!(followed.get("written"), Some("3"), "{printed}");

    // A sync of the same window from the exchange stores the same rows.
    cli_cmd(&beds.local, "error")
        .args(["--base-url", &tape.url])
        .args(sync)
        .args(window(7))
        .assert()
        .success();
    assert_eq!(candles(&beds.remote), candles(&beds.local));
    assert_eq!(candles(&beds.remote).len(), 8);
}

on_pairings!(a_sync_of_a_servers_bars_stores_what_a_sync_of_the_exchange_stores:
    a_sqlite_server_and_a_sqlite_client(Sqlite, Sqlite),
    a_postgres_server_and_a_postgres_client(Postgres, Postgres),
);

#[test]
fn a_bound_store_holds_a_run_to_its_exchange_and_a_sync_of_a_servers_bars_to_nothing() {
    let (served, bed) = (TestBed::new(), TestBed::new());
    let tape = Tape::start(anchor_ms());
    tape.close(0..=2);
    let server = serving(&served, &tape);
    cli_cmd(&bed, "error")
        .args(["--base-url", NOWHERE])
        .args(["store", "bind", "--environment", "testnet", "--yes"])
        .assert()
        .success();
    let unchecked = "the store is bound to testnet, and a QuantForge server does not say which of \
                     the exchange's systems its bars came from";

    // No base URL is named: the exchange's own, which is production. A run
    // reads its rules there, and is refused as any run is.
    cli_cmd(&bed, "error")
        .args(session(&["--data-source", &at(server.address)]))
        .assert()
        .code(1)
        .stdout("")
        .stderr(predicate::str::contains(
            "is bound to testnet, but https://api.binance.com/ is a production endpoint; \
             refusing before any request",
        ));

    // A sync of the server's bars asks no exchange, and is held to none:
    // it says that nothing checks whose bars they are.
    cli_cmd(&bed, "warn")
        .args(["data", "sync", "--symbol", "BTCUSDT", "--interval", "1m"])
        .args(["--start", &ms_to_rfc3339(tape.bar(0))])
        .args(["--end", &ms_to_rfc3339(tape.bar(2))])
        .args(["--data-source", &at(server.address)])
        .assert()
        .success()
        .stdout(predicate::str::contains(unchecked))
        .stdout(predicate::str::contains("written: 3\n"));

    // So does a run, at an endpoint of the store's environment.
    cli_cmd(&bed, "warn")
        .args(["--base-url", &tape.url])
        .args(session(&["--max-loops", "1"]))
        .args(["--data-source", &at(server.address)])
        .timeout(Duration::from_secs(120))
        .assert()
        .success()
        .stdout(predicate::str::contains(unchecked))
        .stdout(predicate::str::contains("processed_bars: 0\n"));
}

#[test]
fn a_server_that_stores_no_bars_of_the_market_is_said_to_before_a_bar_is_read() {
    let (served, bed) = (TestBed::new(), TestBed::new());
    let server = Served::start(&served);
    let none_yet = "the server stores no bars of binance spot BTCUSDT 1m yet, so none is read \
                    from it until it does";

    // A sync of a window the server holds nothing of stores nothing, and
    // says why before it says so.
    cli_cmd(&bed, "warn")
        .args(["--base-url", NOWHERE])
        .args(["data", "sync", "--symbol", "BTCUSDT", "--interval", "1m"])
        .args(["--start", &ms_to_rfc3339(anchor_ms()), "--max-loops", "1"])
        .args(["--data-source", &at(server.address)])
        .assert()
        .success()
        .stdout(predicate::str::contains(none_yet))
        .stdout(predicate::str::contains("written: 0\n"));

    // A server that stores the market is not said to.
    let tape = Tape::start(anchor_ms());
    tape.close(0..=2);
    drop(server);
    let server = serving(&served, &tape);
    cli_cmd(&bed, "warn")
        .args(["--base-url", NOWHERE])
        .args(["data", "sync", "--symbol", "BTCUSDT", "--interval", "1m"])
        .args(["--start", &ms_to_rfc3339(tape.bar(0)), "--max-loops", "1"])
        .args(["--data-source", &at(server.address)])
        .assert()
        .success()
        .stdout(predicate::str::contains(none_yet).not())
        .stdout(predicate::str::contains("written: 3\n"));
}

/// The token of the server that takes one.
const TOKEN: &str = "the-servers-own";

#[test]
fn a_server_that_takes_a_token_answers_the_sync_and_the_run_that_send_it() {
    let tape = Tape::start(anchor_ms());
    tape.close(0..=4);
    let (served, remote) = (TestBed::new(), TestBed::new());
    let server = serving_behind(&served, &tape, Some(TOKEN));
    assert_eq!(server.access, "token");
    let sync = ["data", "sync", "--symbol", "BTCUSDT", "--interval", "1m"];
    let window = [
        "--start".to_string(),
        ms_to_rfc3339(tape.bar(0)),
        "--end".to_string(),
        ms_to_rfc3339(tape.bar(4)),
    ];
    let give = "; give the server's token with --data-source-token or QF_DATA_SOURCE_TOKEN";
    let none = "this server takes a token, and the request carries none";
    let unknown = "the token is unknown to this server or has expired";

    // A sync and a run that send no token, another server's, or the
    // variable of `--remote-token`, which these commands do not read: each
    // is told so by the server, and stores nothing.
    type Configure = fn(&mut assert_cmd::Command);
    let cases: [(Configure, &str); 3] = [
        (|_| {}, none),
        (
            |cmd| {
                cmd.env("QF_REMOTE_TOKEN", TOKEN);
            },
            none,
        ),
        (
            |cmd| {
                cmd.args(["--data-source-token", "not-the-servers"]);
            },
            unknown,
        ),
    ];
    for (configure, said) in cases {
        let mut syncing = cli_cmd(&remote, "error");
        syncing
            .args(["--base-url", NOWHERE])
            .args(sync)
            .args(&window)
            .args(["--data-source", &at(server.address)]);
        let mut running = cli_cmd(&remote, "error");
        running
            .args(["--base-url", &tape.url])
            .args(session(&["--max-loops", "1"]))
            .args(["--data-source", &at(server.address)]);
        for mut cmd in [syncing, running] {
            configure(&mut cmd);
            cmd.timeout(Duration::from_secs(120))
                .assert()
                .code(1)
                .stderr(predicate::str::contains(format!("{said}{give}")))
                .stderr(predicate::str::contains(TOKEN).not());
        }
    }
    assert_eq!(candles(&remote).len(), 0);
    let run = remote.store().load_run_state(RUN).expect("a journal read");
    assert!(run.is_none(), "a run the server refused was recorded");

    // With its token, by the flag: the server's pages.
    let assert = cli_cmd(&remote, "error")
        .args(["--base-url", NOWHERE])
        .args(sync)
        .args(&window)
        .args(["--data-source", &at(server.address)])
        .args(["--data-source-token", TOKEN])
        .assert()
        .success();
    assert_eq!(CliOutput::from_assert(&assert).get("written"), Some("5"));

    // By the variable: its stream, whose hello carries the token. No line
    // the sync prints shows it, at the level that logs each session.
    let mut cmd = std_cmd(&remote, "error,quantforge=debug", NOWHERE);
    cmd.args(sync)
        .args(["--start", &ms_to_rfc3339(tape.bar(5))])
        .args(["--end", &ms_to_rfc3339(tape.bar(7))])
        .args(["--follow", "--transport", "ws"])
        .args(["--data-source", &at(server.address)])
        .env("QF_DATA_SOURCE_TOKEN", TOKEN);
    let mut following = Running::start(cmd);
    following.until("session of the server's stream", |sync| {
        sync.printed().contains("candle stream open").then_some(())
    });
    tape.close(5..=7);
    let (succeeded, printed) = following.finish();
    assert!(succeeded, "{printed}");
    assert!(!printed.contains(TOKEN), "{printed}");
    let followed = CliOutput::parse(printed.as_bytes());
    assert_eq!(followed.get("written"), Some("3"), "{printed}");
    assert_eq!(candles(&remote), candles(&served));

    // And a run, which trades on the server's bars.
    let mut cmd = cli_cmd(&remote, "error");
    cmd.args(["--base-url", &tape.url])
        .args(session(&["--max-loops", "1"]))
        .args(["--data-source", &at(server.address)])
        .args(["--data-source-token", TOKEN]);
    let assert = cmd.timeout(Duration::from_secs(120)).assert().success();
    assert!(CliOutput::from_assert(&assert).get("data_source").is_some());
    let run = remote.store().load_run_state(RUN).expect("a journal read");
    assert!(run.is_some(), "the run the server let in was not recorded");
}
