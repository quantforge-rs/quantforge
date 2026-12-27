//! Faults a test puts on a store's database behind the store's back, each
//! the way its backend meets it in a deployment: a SQLite file that cannot
//! be opened; a PostgreSQL database that takes no connection, its sessions
//! ended; and the PostgreSQL server the tests may crash and restart, which
//! no other test uses (`docs/ci.md`). Shared through `#[path]` by the test
//! binaries that inject them, so it uses nothing but the standard library
//! and the drivers.

use std::path::{Path, PathBuf};

/// Fails a test that cargo-nextest runs outside `group`. The tests of a
/// group share what one of them at a time may use, and take turns through a
/// lock of their process, or because `cargo test` runs one program after
/// another. nextest gives each test a process, beside those of the other
/// programs, so there the group in `.config/nextest.toml` is what holds
/// them apart, and a test its filter does not name would run beside them.
pub fn takes_turns(group: &str) {
    if let Ok(held) = std::env::var("NEXTEST_TEST_GROUP") {
        assert_eq!(
            held, group,
            "the test belongs in the group {group} of .config/nextest.toml"
        );
    }
}

/// A SQLite database file that cannot be opened until this drops: the file,
/// with its write-ahead log and shared memory where they exist, set aside,
/// and a directory in its place. SQLite cannot open a directory, so a store
/// fails each call as unavailable, and never makes an empty file there.
pub struct Unopenable {
    path: PathBuf,
    aside: Vec<(PathBuf, PathBuf)>,
}

impl Unopenable {
    /// Sets the database at `path` aside. No connection to it may be open.
    pub fn at(path: &Path) -> Self {
        let mut aside = Vec::new();
        for suffix in ["", "-wal", "-shm"] {
            let file = PathBuf::from(format!("{}{suffix}", path.display()));
            if file.exists() {
                let moved = PathBuf::from(format!("{}.aside", file.display()));
                renamed(&file, &moved).expect("the file set aside");
                aside.push((file, moved));
            }
        }
        std::fs::create_dir(path).expect("a directory in the file's place");
        Self {
            path: path.to_path_buf(),
            aside,
        }
    }
}

impl Drop for Unopenable {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.path);
        for (file, moved) in &self.aside {
            let _ = renamed(moved, file);
        }
    }
}

/// `from` renamed to `to`, tried again for a while: on Windows a file that
/// something else has open for a moment, such as a scanner, cannot be.
fn renamed(from: &Path, to: &Path) -> std::io::Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match std::fs::rename(from, to) {
            Err(_) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            done => return done,
        }
    }
}

#[cfg(feature = "postgres")]
pub use postgres::{
    Down, END_SESSIONS, RESTART, RESTART_URL, RestartServer, Unreachable, end_sessions,
};

#[cfg(feature = "postgres")]
mod postgres {
    use std::process::{Command, Stdio};
    use std::sync::{Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    use tokio_postgres::NoTls;

    /// The server the tests may crash and restart, and no other test uses.
    pub const RESTART_URL: &str = "QUANTFORGE_TEST_POSTGRES_RESTART_URL";

    /// How that server is stopped and started: `docker:<container>`, or
    /// `pg_ctl:<data directory>` for a cluster of the machine's own.
    pub const RESTART: &str = "QUANTFORGE_TEST_POSTGRES_RESTART";

    /// Set to `1` where PostgreSQL must be tested (`docs/ci.md`).
    const REQUIRED: &str = "QUANTFORGE_TEST_POSTGRES_REQUIRED";

    /// Ends every session of the current database but the asker's.
    pub const END_SESSIONS: &str = "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
         WHERE datname = current_database() AND pid <> pg_backend_pid()";

    /// How long a started server has to take connections.
    const READY_WITHIN: Duration = Duration::from_secs(90);

    fn required() -> bool {
        std::env::var(REQUIRED).ok().as_deref() == Some("1")
    }

    /// Runs `sql` against `url` on a thread and a runtime of their own, so
    /// that async tests may call it too.
    fn execute(url: &str, sql: &str) -> Result<(), String> {
        let (url, sql) = (url.to_string(), sql.to_string());
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| error.to_string())?;
            runtime.block_on(async {
                let (client, connection) = tokio_postgres::connect(&url, NoTls)
                    .await
                    .map_err(|error| error.to_string())?;
                tokio::spawn(async move {
                    let _ = connection.await;
                });
                client
                    .batch_execute(&sql)
                    .await
                    .map_err(|error| format!("{sql}: {error:?}"))
            })
        })
        .join()
        .unwrap_or_else(|_| Err("the statement's thread panicked".to_string()))
    }

    /// The `postgres` database of the server `database` is on, and the
    /// name of `database`.
    fn server_of(database: &str) -> (String, String) {
        let mut url = url::Url::parse(database).expect("a database URL");
        let name = url.path().trim_start_matches('/').to_string();
        url.set_path("/postgres");
        (url.to_string(), name)
    }

    /// Ends every session of the database `url` names but the asker's.
    pub fn end_sessions(url: &str) {
        execute(url, END_SESSIONS).unwrap_or_else(|error| panic!("{error}"));
    }

    /// A PostgreSQL database that takes no new connection until this
    /// drops, every session of it ended as it begins: what a store sees of
    /// a server it cannot reach, without stopping the server that other
    /// tests use.
    pub struct Unreachable {
        server: String,
        name: String,
    }

    impl Unreachable {
        /// Refuses every connection to the database `url` names.
        pub fn on(url: &str) -> Self {
            let (server, name) = server_of(url);
            let sql = format!(
                "ALTER DATABASE {name} ALLOW_CONNECTIONS false; \
                 SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{name}'"
            );
            execute(&server, &sql).unwrap_or_else(|error| panic!("{error}"));
            // A session told to end can take a moment to go.
            let deadline = Instant::now() + Duration::from_secs(10);
            let gone = format!(
                "DO $$ BEGIN IF EXISTS (SELECT FROM pg_stat_activity WHERE datname = '{name}') \
                 THEN RAISE EXCEPTION 'still there'; END IF; END $$"
            );
            while execute(&server, &gone).is_err() {
                assert!(
                    Instant::now() < deadline,
                    "the sessions of {name} never ended"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            Self { server, name }
        }
    }

    impl Drop for Unreachable {
        fn drop(&mut self) {
            let sql = format!("ALTER DATABASE {} ALLOW_CONNECTIONS true", self.name);
            let _ = execute(&self.server, &sql);
        }
    }

    /// How the server the tests restart is stopped and started.
    #[derive(Clone)]
    enum Control {
        Docker(String),
        PgCtl(String),
    }

    /// The PostgreSQL server the tests may crash and restart: no other
    /// test uses it, and one test at a time holds it, by its lock under
    /// `cargo test` and by its group under cargo-nextest.
    #[derive(Clone)]
    pub struct RestartServer {
        /// The server's `postgres` database.
        pub url: String,
        control: Control,
    }

    impl RestartServer {
        /// The server, or `None` to skip; a failure where PostgreSQL must
        /// be tested.
        pub fn from_env() -> Option<Self> {
            let read = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
            match (read(RESTART_URL), read(RESTART)) {
                (Some(url), Some(control)) => {
                    let control = if let Some(container) = control.strip_prefix("docker:") {
                        Control::Docker(container.to_string())
                    } else if let Some(directory) = control.strip_prefix("pg_ctl:") {
                        Control::PgCtl(directory.to_string())
                    } else {
                        panic!("{RESTART} is neither docker:<container> nor pg_ctl:<directory>")
                    };
                    Some(Self { url, control })
                }
                _ if required() => panic!(
                    "{RESTART_URL} or {RESTART} is unset, and {REQUIRED} says PostgreSQL must \
                     be tested"
                ),
                _ => None,
            }
        }

        /// Holds the server for one test of this process at a time: a
        /// crash ends every session on it.
        pub fn exclusive(&self) -> MutexGuard<'static, ()> {
            static ONE: Mutex<()> = Mutex::new(());
            super::takes_turns("restart-server");
            ONE.lock().unwrap_or_else(PoisonError::into_inner)
        }

        /// Ends every process of the server at once, as a crash does, and
        /// starts it again: it recovers from its write-ahead log. Returns
        /// once it takes connections.
        pub fn crash(&self) {
            drop(self.crashed());
        }

        /// Ends every process of the server at once, as a crash does, and
        /// leaves it down until the guard drops, which starts it again and
        /// waits until it takes connections.
        pub fn crashed(&self) -> Down {
            match &self.control {
                Control::Docker(container) => {
                    run("docker", &["kill", "--signal", "KILL", container]);
                }
                Control::PgCtl(directory) => {
                    run(
                        "pg_ctl",
                        &["-D", directory, "-w", "-m", "immediate", "stop"],
                    );
                }
            }
            Down(self.clone())
        }

        /// Stops the server as an operator does, rolling back what is in
        /// flight and writing a checkpoint, and starts it again. Returns
        /// once it takes connections.
        pub fn restart(&self) {
            self.stop();
            self.start();
        }

        /// Stops the server as an operator does until the guard drops,
        /// which starts it again and waits until it takes connections.
        pub fn down(&self) -> Down {
            self.stop();
            Down(self.clone())
        }

        fn stop(&self) {
            match &self.control {
                Control::Docker(container) => run("docker", &["stop", "--time", "60", container]),
                Control::PgCtl(directory) => {
                    run("pg_ctl", &["-D", directory, "-w", "-m", "fast", "stop"]);
                }
            }
        }

        fn start(&self) {
            match &self.control {
                Control::Docker(container) => run("docker", &["start", container]),
                Control::PgCtl(directory) => start_cluster(directory),
            }
            self.wait_until_ready();
        }

        /// Waits until the server takes a connection and answers on it.
        fn wait_until_ready(&self) {
            let deadline = Instant::now() + READY_WITHIN;
            while let Err(error) = execute(&self.url, "SELECT 1") {
                assert!(
                    Instant::now() < deadline,
                    "the restarted server took no connection: {error}"
                );
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    /// The server stopped, until this drops.
    pub struct Down(RestartServer);

    impl Drop for Down {
        fn drop(&mut self) {
            self.0.start();
        }
    }

    fn start_cluster(directory: &str) {
        let log = format!("{directory}.log");
        run("pg_ctl", &["-D", directory, "-w", "-l", &log, "start"]);
    }

    fn run(program: &str, arguments: &[&str]) {
        let output = Command::new(program)
            .args(arguments)
            .stdin(Stdio::null())
            .output()
            .unwrap_or_else(|error| panic!("{program} cannot run: {error}"));
        assert!(
            output.status.success(),
            "{program} {arguments:?}: {}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
