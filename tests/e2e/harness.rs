//! Shared e2e infrastructure: an env-isolated CLI runner, per-test
//! databases, `key: value` output parsing, and tier gating.
//!
//! # Isolation guarantees
//!
//! - Every [`TestBed`] owns a fresh temp directory and database path, or a
//!   database of its own on PostgreSQL; nothing is shared between tests and
//!   everything is deleted on drop.
//! - Every command starts from [`isolated_cmd`], or from
//!   [`isolated_std_cmd`] when it must keep running while the test talks
//!   to it (`serve run`): `env_clear()` plus an explicit allowlist, so the
//!   parent shell's environment (notably a sourced `.env` with real
//!   credentials and a base-URL override) can never leak into a test. The
//!   only `QF_*` values a child sees are the ones a builder injects
//!   explicitly.
//! - Every builder from [`cli_cmd`] up selects the bed's store and passes
//!   `--log-level` as a flag, so even a hypothetical `QF_DB`/`QF_LOG` leak
//!   would be inert (flags win). Precedence tests pin nothing and start
//!   from [`unpinned_cmd`] instead.
//! - Bed-bound commands run with the bed as their working directory, so a
//!   relative path — including the default `data/market.sqlite` — resolves
//!   inside the bed, never in the checkout.
//!
//! # Backends
//!
//! [`on_each_backend!`] runs a scenario, a `fn(&TestBed)`, as two tests of
//! its name: `sqlite`, and `postgres`, which needs
//! `QUANTFORGE_TEST_POSTGRES_URL` and otherwise skips. The scenario reaches
//! the store only through the builders and [`TestBed::store`], so the same
//! assertions hold on both, and the `postgres` test then proves no SQLite
//! file appeared in the bed. Everything else runs on a plain SQLite bed.
//!
//! # Tiers
//!
//! - Offline commands use [`offline_cmd`]: the mock server's base URL plus
//!   fake credentials ([`FAKE_API_KEY`]/[`FAKE_API_SECRET`]) — inert for
//!   `data`/`backtest`, and they satisfy the credential gate for
//!   `monitor`/`trade` without any real secret. Tests about credential
//!   sources start from [`mock_cmd`] instead and supply their own.
//! - Testnet commands use [`testnet_cmd`] (credentials as env vars) or
//!   [`testnet_flag_cmd`] (as flags): the public Spot testnet URL, the
//!   operator's real testnet credentials, and a 30-second command timeout
//!   (the HTTP client itself has none). Run them through
//!   [`assert_testnet_success`], never `.assert()`: assert_cmd's failure
//!   report prints the whole command, keys included. Gate tests with
//!   [`skip_unless_testnet!`]; without credentials they return early and
//!   write a `SKIP (testnet tier)` marker straight to stderr — direct
//!   `io::stderr()` writes bypass libtest's output capture, so the marker
//!   is visible on a plain `cargo test` even though the test reports `ok`
//!   (runtime gating cannot change the summary line). Runners that
//!   capture at the file-descriptor level (cargo-nextest) swallow the
//!   marker; tests still pass there, only skip visibility is lost.
//! - A testnet test that places orders is gated with
//!   [`skip_unless_testnet_orders!`] instead: it runs only where
//!   `QUANTFORGE_TEST_TESTNET_ORDERS=1` is set beside the keys, as the
//!   Python suite's trading session does, so exported keys alone never
//!   place an order.
//!
//! # Output parsing
//!
//! The CLI prints `key: value` lines on stdout; [`CliOutput`] extracts
//! them for value assertions. Parse only `--log-level error` output — the
//! tracing subscriber also writes to stdout at higher levels. Indented
//! detail rows, bare section headers, and `---` separators are skipped;
//! repeated keys (backtest `trade:` lines) are kept in order.
//!
//! ```text
//! let bed = TestBed::new();
//! let mut cmd = cli_cmd(&bed, "error");
//! cmd.args(["data", "validate", "--symbol", "BTCUSDT", "--interval", "1m"]);
//! let assert = cmd.assert().success();
//! let output = CliOutput::from_assert(&assert);
//! assert_eq!(output.get("issues"), Some("0"));
//! ```

#[cfg(feature = "postgres")]
use crate::server::{IsolatedDatabase, VARIABLE, query, selection, server_url};
use assert_cmd::Command;
use quantforge::{AnyStore, StorageRequest, StorageSettings, StoreFactory, StoreOwner, Supplied};
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;
use tempfile::TempDir;

pub const FAKE_API_KEY: &str = "test-key";
pub const FAKE_API_SECRET: &str = "test-secret";
pub const TESTNET_BASE_URL: &str = "https://testnet.binance.vision/";

/// Per-test isolated working directory and store: a SQLite file in the
/// directory unless the bed has a database of its own on PostgreSQL.
pub struct TestBed {
    tempdir: TempDir,
    #[cfg(feature = "postgres")]
    database: Option<IsolatedDatabase>,
}

impl TestBed {
    pub fn new() -> Self {
        Self {
            tempdir: tempfile::tempdir().expect("tempdir"),
            #[cfg(feature = "postgres")]
            database: None,
        }
    }

    /// A bed on a database of its own on the server the tests were given,
    /// or `None`, with a note, when there is none.
    #[cfg(feature = "postgres")]
    pub fn on_postgres() -> Option<Self> {
        let Some(server) = server_url() else {
            eprintln!("skipping: {VARIABLE} is unset");
            return None;
        };
        Some(Self::on_server(&server))
    }

    /// A bed on a database of its own on `server`.
    #[cfg(feature = "postgres")]
    pub fn on_server(server: &str) -> Self {
        Self {
            database: Some(IsolatedDatabase::create(server)),
            ..Self::new()
        }
    }

    pub fn dir(&self) -> &Path {
        self.tempdir.path()
    }

    pub fn db_path(&self) -> PathBuf {
        self.dir().join("market.sqlite")
    }

    /// The URL of the bed's PostgreSQL database; a SQLite bed has none.
    pub fn postgres_url(&self) -> Option<&str> {
        #[cfg(feature = "postgres")]
        if let Some(database) = &self.database {
            return Some(&database.url);
        }
        None
    }

    /// The bed's store as a command names it, worked out here rather than
    /// asked of the library. A PostgreSQL URL loses its user and password.
    pub fn storage_text(&self) -> String {
        match self.postgres_url() {
            Some(url) => {
                let url = url::Url::parse(url).expect("the bed's URL");
                format!(
                    "postgres postgres://{}:{}{}",
                    url.host_str().expect("a host"),
                    url.port().unwrap_or(5432),
                    url.path()
                )
            }
            None => format!("sqlite {}", self.db_path().display()),
        }
    }

    /// Opens the bed's store for direct state assertions the way the binary
    /// does, through the factory, so its schema is in place.
    pub fn store(&self) -> AnyStore {
        StoreFactory::builtin()
            .open(&self.selection())
            .expect("the bed's store")
    }

    #[cfg(feature = "postgres")]
    fn selection(&self) -> StorageSettings {
        match self.postgres_url() {
            Some(url) => selection(url),
            None => self.sqlite_selection(),
        }
    }

    #[cfg(not(feature = "postgres"))]
    fn selection(&self) -> StorageSettings {
        self.sqlite_selection()
    }

    fn sqlite_selection(&self) -> StorageSettings {
        let mut request = StorageRequest::default();
        request.sqlite_path = Some(Supplied::new(self.db_path(), "--db"));
        StorageSettings::resolve(request, StoreOwner::Command).expect("settings")
    }

    /// Runs `sql` on the bed's store itself, for a state no command leaves.
    pub fn execute(&self, sql: &str) {
        #[cfg(feature = "postgres")]
        if let Some(url) = self.postgres_url() {
            query(url, sql);
            return;
        }
        rusqlite::Connection::open(self.db_path())
            .expect("the bed's file")
            .execute_batch(sql)
            .expect("the statement");
    }

    /// What the bed's directory holds.
    pub fn created(&self) -> Vec<std::ffi::OsString> {
        std::fs::read_dir(self.dir())
            .expect("read the bed")
            .map(|entry| entry.expect("an entry").file_name())
            .collect()
    }

    /// Selects the bed's store on `cmd`: by flag, and a URL by its variable,
    /// where an operator keeps it.
    fn select_store(&self, cmd: &mut Command) {
        match self.postgres_url() {
            Some(url) => cmd
                .args(["--storage", "postgres"])
                .env("QF_POSTGRES_URL", url),
            None => cmd.arg("--db").arg(self.db_path()),
        };
    }
}

impl Default for TestBed {
    fn default() -> Self {
        Self::new()
    }
}

/// Level 0: the binary with a cleared environment. No `QF_*` values, no
/// database, no log level — build on this only when a builder below does
/// not fit.
pub fn isolated_cmd() -> Command {
    Command::from_std(isolated_std_cmd())
}

/// Level 0 as a [`std::process::Command`], for a child that keeps running
/// while the test talks to it: `assert_cmd` only runs a command to
/// completion. [`isolated_cmd`] is built on it.
pub fn isolated_std_cmd() -> std::process::Command {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_quantforge"));
    cmd.env_clear();
    // Windows children need SystemRoot for winsock and PATH/TEMP for the
    // CRT (rust-lang/rust#114737; the empty-env spawn failure itself was
    // #31259): re-add a minimal allowlist. If the windows CI leg still
    // fails, extend with SYSTEMDRIVE, USERPROFILE, COMSPEC, PATHEXT.
    #[cfg(windows)]
    for key in ["SystemRoot", "PATH", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd
}

/// Level 1 with nothing pinned: an isolated command running in the bed's
/// directory, for tests about where settings come from. Every setting
/// takes its default unless the test supplies a flag or variable.
pub fn unpinned_cmd(bed: &TestBed) -> Command {
    let mut cmd = isolated_cmd();
    cmd.current_dir(bed.dir());
    cmd
}

/// Level 1: an isolated command bound to the bed's store with an explicit
/// log level. Use `"error"` unless a test asserts log output.
pub fn cli_cmd(bed: &TestBed, log_level: &str) -> Command {
    let mut cmd = unpinned_cmd(bed);
    bed.select_store(&mut cmd);
    cmd.arg("--log-level").arg(log_level);
    cmd
}

/// Level 2, offline tier: bed + mock base URL + fake credentials.
pub fn offline_cmd(bed: &TestBed, mock: &crate::mock_binance::MockBinance) -> Command {
    offline_cmd_with_log(bed, mock, "error")
}

pub fn offline_cmd_with_log(
    bed: &TestBed,
    mock: &crate::mock_binance::MockBinance,
    log_level: &str,
) -> Command {
    let mut cmd = mock_cmd(bed, mock, log_level);
    cmd.env("QF_API_KEY", FAKE_API_KEY)
        .env("QF_API_SECRET", FAKE_API_SECRET);
    cmd
}

/// [`offline_cmd_with_log`] as a [`std::process::Command`]: for a command
/// that keeps running while the test talks to it, or that the test kills.
pub fn offline_std_cmd(
    bed: &TestBed,
    mock: &crate::mock_binance::MockBinance,
    log_level: &str,
) -> std::process::Command {
    let mut cmd = std_cmd(bed, log_level, &mock.base_url());
    cmd.env("QF_API_KEY", FAKE_API_KEY)
        .env("QF_API_SECRET", FAKE_API_SECRET);
    cmd
}

/// A [`std::process::Command`] on the bed's store and the exchange at
/// `base_url`, whose output the test can read as it runs.
pub fn std_cmd(bed: &TestBed, log_level: &str, base_url: &str) -> std::process::Command {
    let mut cmd = isolated_std_cmd();
    cmd.current_dir(bed.dir());
    match bed.postgres_url() {
        Some(url) => cmd
            .args(["--storage", "postgres"])
            .env("QF_POSTGRES_URL", url),
        None => cmd.arg("--db").arg(bed.db_path()),
    };
    cmd.args(["--log-level", log_level, "--base-url", base_url])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    cmd
}

/// Level 2, offline tier without credentials: bed + mock base URL, for
/// tests that supply credentials through flags or env vars themselves.
pub fn mock_cmd(
    bed: &TestBed,
    mock: &crate::mock_binance::MockBinance,
    log_level: &str,
) -> Command {
    let mut cmd = cli_cmd(bed, log_level);
    cmd.arg("--base-url").arg(mock.base_url());
    cmd
}

/// Level 2, testnet tier: bed + Spot testnet URL + the operator's real
/// testnet credentials as env vars + a 30s wall-clock guard (the HTTP
/// client has no timeouts of its own).
pub fn testnet_cmd(bed: &TestBed, testnet: &TestnetEnv) -> Command {
    let mut cmd = testnet_base_cmd(bed);
    cmd.env("QF_API_KEY", &testnet.api_key)
        .env("QF_API_SECRET", &testnet.api_secret);
    cmd
}

/// [`testnet_cmd`] with the credentials passed as flags instead, so the
/// child environment holds no `QF_*` value at all.
pub fn testnet_flag_cmd(bed: &TestBed, testnet: &TestnetEnv) -> Command {
    let mut cmd = testnet_base_cmd(bed);
    cmd.arg("--api-key")
        .arg(&testnet.api_key)
        .arg("--api-secret")
        .arg(&testnet.api_secret);
    cmd
}

/// [`testnet_cmd`] as a [`std::process::Command`], which nothing ends but
/// the test, for one it kills. Never print it: it holds the keys.
pub fn testnet_std_cmd(bed: &TestBed, testnet: &TestnetEnv) -> std::process::Command {
    let mut cmd = std_cmd(bed, "error", TESTNET_BASE_URL);
    cmd.env("QF_API_KEY", &testnet.api_key)
        .env("QF_API_SECRET", &testnet.api_secret);
    cmd
}

fn testnet_base_cmd(bed: &TestBed) -> Command {
    let mut cmd = cli_cmd(bed, "error");
    cmd.arg("--base-url")
        .arg(TESTNET_BASE_URL)
        .timeout(Duration::from_secs(30));
    cmd
}

/// Runs a command carrying the operator's real testnet credentials and
/// asserts it succeeded, reporting only the exit status and the CLI's own
/// stderr (which never echoes a credential). `.assert()` would instead
/// print the whole `Command` on failure: its arguments and, on Unix, its
/// environment.
pub fn assert_testnet_success(cmd: &mut Command) -> Output {
    let output = cmd.output().expect("run testnet command");
    assert!(
        output.status.success(),
        "testnet command failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

/// The operator's testnet credentials, read from the real (test-runner)
/// environment. Both-or-nothing with blank values counting as unset,
/// mirroring `ApiCredentials::resolve`. An environment read rather than
/// a flag because libtest owns the test binary's arguments; it is the
/// runner's opt-in to the testnet tier, not a quantforge setting.
pub struct TestnetEnv {
    pub api_key: String,
    pub api_secret: String,
}

/// Never prints the keys, so a stray `{:?}` in a failing test cannot leak
/// them.
impl fmt::Debug for TestnetEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestnetEnv").finish_non_exhaustive()
    }
}

pub fn testnet_env() -> Option<TestnetEnv> {
    let present = |name: &str| {
        std::env::var(name)
            .ok()
            .filter(|value| !value.trim().is_empty())
    };
    Some(TestnetEnv {
        api_key: present("QF_API_KEY")?,
        api_secret: present("QF_API_SECRET")?,
    })
}

/// Evaluates to the [`TestnetEnv`] or returns from the test with a visible
/// skip marker on stderr (see the module docs for why the marker stays
/// visible under libtest capture).
macro_rules! skip_unless_testnet {
    () => {
        match crate::harness::testnet_env() {
            Some(testnet) => testnet,
            None => {
                use std::io::Write as _;
                let _ = writeln!(
                    std::io::stderr(),
                    "SKIP (testnet tier) {}:{}: QF_API_KEY/QF_API_SECRET not set; \
                     export Spot testnet keys to run",
                    module_path!(),
                    line!(),
                );
                return;
            }
        }
    };
}
pub(crate) use skip_unless_testnet;

/// What tells the tests to place orders on the testnet, beside its keys.
pub const TESTNET_ORDERS: &str = "QUANTFORGE_TEST_TESTNET_ORDERS";

/// The operator's testnet credentials where the runner has also told the
/// tests to place orders there: [`TESTNET_ORDERS`] set to `1`.
pub fn testnet_orders_env() -> Option<TestnetEnv> {
    let told = std::env::var(TESTNET_ORDERS).is_ok_and(|value| value == "1");
    told.then(testnet_env).flatten()
}

/// [`skip_unless_testnet!`] for a test that places orders: it evaluates
/// to the [`TestnetEnv`] only where [`TESTNET_ORDERS`] is `1` beside the
/// keys, and otherwise returns with a visible skip marker.
macro_rules! skip_unless_testnet_orders {
    () => {
        match crate::harness::testnet_orders_env() {
            Some(testnet) => testnet,
            None => {
                use std::io::Write as _;
                let _ = writeln!(
                    std::io::stderr(),
                    "SKIP (testnet orders) {}:{}: places orders on the Binance Spot testnet; set \
                     {}=1 beside QF_API_KEY/QF_API_SECRET to run",
                    module_path!(),
                    line!(),
                    crate::harness::TESTNET_ORDERS,
                );
                return;
            }
        }
    };
}
pub(crate) use skip_unless_testnet_orders;

/// Runs each scenario named, a `fn(&TestBed)`, on each backend: see the
/// module docs.
macro_rules! on_each_backend {
    ($($scenario:ident),+ $(,)?) => {$(
        mod $scenario {
            use crate::harness::TestBed;

            #[test]
            fn sqlite() {
                super::$scenario(&TestBed::new());
            }

            #[cfg(feature = "postgres")]
            #[test]
            fn postgres() {
                if let Some(bed) = TestBed::on_postgres() {
                    super::$scenario(&bed);
                    assert_eq!(bed.created(), Vec::<std::ffi::OsString>::new());
                }
            }
        }
    )+};
}
pub(crate) use on_each_backend;

/// Parsed `key: value` stdout lines for value assertions.
#[derive(Debug)]
pub struct CliOutput {
    pairs: Vec<(String, String)>,
}

impl CliOutput {
    /// Keeps only non-indented lines containing `": "`: indented detail
    /// rows (`  00: Gap...`, balance/order/trade rows), bare section
    /// headers (`balances:`), `---` separators, and any other line without
    /// a `": "` (monitor trade rows) are all dropped.
    pub fn parse(stdout: &[u8]) -> Self {
        let text = String::from_utf8_lossy(stdout);
        let pairs = text
            .lines()
            .filter(|line| !line.starts_with([' ', '\t']))
            .filter_map(|line| line.split_once(": "))
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        Self { pairs }
    }

    pub fn from_assert(assert: &assert_cmd::assert::Assert) -> Self {
        Self::parse(&assert.get_output().stdout)
    }

    /// First value printed for `key`.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.pairs
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    /// Every value printed for `key`, in output order (the CLI repeats
    /// keys, e.g. backtest `trade:` lines).
    pub fn get_all(&self, key: &str) -> Vec<&str> {
        self.pairs
            .iter()
            .filter(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_output_parser_skips_detail_lines_and_collects_repeated_keys() {
        let stdout = b"market: binance_spot BTCUSDT 1m\n\
            candles: 2\n\
            issues: 1\n\
            \x20 00: Gap { expected_open_time_ms: 60000, open_time_ms: 120000 }\n\
            balances:\n\
            \x20 BTC free=0.05 locked=0.00\n\
            ---\n\
            trade: entry=0 @ 100 exit=1 @ 110\n\
            trade: entry=2 @ 110 exit=3 @ 90\n";

        let output = CliOutput::parse(stdout);
        assert_eq!(output.get("market"), Some("binance_spot BTCUSDT 1m"));
        assert_eq!(output.get("candles"), Some("2"));
        assert_eq!(output.get("issues"), Some("1"));
        // Indented detail rows, bare headers, and separators are dropped —
        // dropped entirely, not kept under a whitespace-padded key.
        assert_eq!(output.get("00"), None);
        assert_eq!(output.get("  00"), None);
        assert_eq!(output.get("  BTC free=0.05 locked=0.00"), None);
        assert_eq!(output.get("balances"), None);
        assert_eq!(output.get("---"), None);
        // Repeated keys stay in order.
        assert_eq!(
            output.get_all("trade"),
            vec!["entry=0 @ 100 exit=1 @ 110", "entry=2 @ 110 exit=3 @ 90"]
        );
        assert_eq!(output.get("trade"), Some("entry=0 @ 100 exit=1 @ 110"));
    }
}
