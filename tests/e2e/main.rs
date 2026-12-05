//! End-to-end CLI tests, tiered by external dependencies.
//!
//! - `offline`: driven against the scriptable mock Binance server in
//!   [`mock_binance`]; always runs, zero network
//! - `testnet`: real Binance Spot testnet; skips with a stderr marker
//!   unless `QF_API_KEY`/`QF_API_SECRET` are exported
//!
//! [`precedence`] asserts where each setting with a variable comes from:
//! flag, then `QF_*` variable, then default. No network, always runs.
//!
//! [`storage`] selects the storage backend by flag, variable and default,
//! and proves PostgreSQL is never replaced by SQLite and its password never
//! printed. No network, always runs.
//!
//! [`backends`] runs every command that reads or writes the store on each
//! backend, as [`offline`] does with its own, against the mock exchange: on
//! SQLite always, and on a real PostgreSQL when
//! `QUANTFORGE_TEST_POSTGRES_URL` names a server.
//!
//! [`serve`] runs `serve run` as a process on a loopback port: its routes,
//! and how it stops on a signal. Loopback only, always runs; the signal
//! tests run on unix. [`history`] reads its history routes back against
//! the store, and [`jobs`] submits jobs to it, each on each backend as
//! [`backends`] does.
//!
//! [`local`] runs `backtest --strategy` without `--remote`, a Python
//! strategy on this machine, as far as a leg with no Python that holds
//! `quantforge-py` goes: the interpreter named, the flags checked, the
//! candles read on each backend, and an interpreter that is no worker of
//! this build named with what to install. The run itself is the Python
//! package's suite's, with a real interpreter.
//!
//! [`python_run`] runs `trade run --strategy`, a Python strategy's run in
//! dry-run and in live mode, as far as a leg with no Python goes: the
//! interpreter named, the flags checked before the exchange is asked, the
//! gates of a live run the built-in strategy's own, passed before a worker
//! starts, and an interpreter that is no worker of this build named before
//! any run is recorded, on each backend. The run itself is the Python
//! package's suite's too.
//!
//! [`outages`] runs the binary while its store goes away: a live run the
//! operator stops while its store cannot take an order's fill, and `serve
//! run` on PostgreSQL crashing under it, on the server the tests may
//! restart.
//!
//! `interrupts` stops `trade run`, `data sync`, `monitor watch` and `trade
//! close` with Ctrl-C or SIGTERM outside a sleep, sent as the mock serves
//! one of their requests. Unix only, as no signal asks a process to stop on
//! Windows.
//!
//! [`migrate`] copies a SQLite store into PostgreSQL with `data migrate`,
//! held to the acceptance criteria and to the transfer fixture
//! ([`transfer_fixture`], shared with the storage tests): its refusals
//! always, everything else on a real PostgreSQL when
//! `QUANTFORGE_TEST_POSTGRES_URL` names a server.
//!
//! [`snapshot`] locks the CLI surface itself: committed `--help`
//! snapshots plus a check that the module tree mirrors the command tree.
//! [`layout`] keeps the annotated source tree in `docs/architecture.md` in
//! step with `src/`, each command's module labeled with its command.
//!
//! Shared infrastructure lives in [`harness`]: the env-isolated runners
//! (`assert_cmd`, and `std::process` for a command that keeps running),
//! per-test temp databases, `key: value` output parsing, and the tier gate.
//!
//! Run one tier alone: `cargo test --test e2e offline::` or
//! `cargo test --test e2e testnet::`.

mod backends;
#[allow(
    dead_code,
    unused_imports,
    reason = "the storage tests use the rest of it"
)]
#[path = "../storage/faults.rs"]
mod faults;
mod harness;
mod history;
#[cfg(unix)]
mod interrupts;
mod jobs;
mod layout;
mod local;
mod migrate;
mod mock_binance;
mod offline;
mod outages;
mod precedence;
mod python_run;
mod remote;
mod serve;
#[cfg(feature = "postgres")]
#[allow(dead_code, reason = "the storage tests use the rest of it")]
#[path = "../storage/postgres/server.rs"]
mod server;
mod snapshot;
mod storage;
mod testnet;
#[allow(dead_code, reason = "the storage tests use the rest of it")]
#[path = "../storage/transfer/fixture.rs"]
mod transfer_fixture;
