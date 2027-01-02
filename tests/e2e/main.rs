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
//! [`backends`] does. [`access`] gives it a token, which every surface
//! then asks for, and has it say so where it listens beyond this machine
//! without one. [`metrics`] gives it a listener for its counts, scrapes
//! it, and follows one job through what the server logs, by its `job_id`.
//!
//! [`stand_in`] is the Python of these tests, which have none that holds
//! `quantforge-py`: a program of the crate's own that `--python` names,
//! which answers as a worker does and drives the crate's test double in the
//! place of a strategy's class. A whole `cargo test` builds it. Alone,
//! `cargo test --test e2e` builds no example, so build it first, with the
//! same features: `cargo build --example stand-in-worker`.
//!
//! [`local`] runs `backtest --strategy` without `--remote`, a strategy on
//! this machine: the interpreter named, the flags checked, the candles read
//! on each backend, the report of a run held to the goldens', and an
//! interpreter that is no worker of this build named with what to install.
//! With a real interpreter the runs are the Python package's suite's.
//!
//! [`python_run`] holds what `trade run` does before its strategy starts,
//! in dry-run and in live mode: the interpreter named, the flags checked
//! before the exchange is asked, the gates of a live run passed before a
//! worker starts, and an interpreter that is no worker of this build named
//! before any run is recorded, on each backend. The runs themselves are
//! [`offline`]'s and [`backends`]', and with a real interpreter the Python
//! package's suite's too.
//!
//! [`profile`] holds `serve run`'s `--worker-profile` and the settings of
//! its container profile: what is refused before the store is opened, an
//! engine that is not there, and, on unix, what the server asks an engine
//! for and that it stops every worker by its container's name, with a
//! stand-in for one. No engine is needed, and it always runs.
//!
//! [`outages`] runs the binary while its store goes away: a live run the
//! operator stops while its store cannot take an order's fill, and `serve
//! run` on PostgreSQL crashing under it, on the server the tests may
//! restart.
//!
//! [`account_stream`] follows the account of a live `trade run` by the
//! exchange's stream, which the mock serves on its WebSocket API: the
//! subscription signed, the fills and balances logged as they are pushed, a
//! dropped connection made up for by the next one, credentials that are
//! refused, and none of it printed at any log level.
//!
//! [`reconciliation`] compares a live `trade run` with the mock exchange,
//! on each backend: a run killed as its entry fills takes the fill as it
//! starts again and sends no second order, one that finds an order nobody
//! journaled halts, and one closed beside itself ends; and `monitor status`
//! says where the two stand.
//!
//! [`streams`] follows a market with `data sync --transport ws` against a
//! stand-in that serves the klines pages and the kline stream on one
//! loopback port: a lost network, a daily cut and a shutdown waited out,
//! and every candle stored once, as a sync over the pages stores it.
//!
//! [`ingest`] has `serve run --ingest` take that stand-in's market in, on
//! each backend, with a session held to the store as each bar reaches it:
//! a server killed between the exchange's answer and its store's commit has
//! sent no bar the store does not hold, the one started after it sends a
//! session that resumes every bar once, and a store that takes no write is
//! sent nothing of meanwhile.
//!
//! [`source`] follows such a server from this process, a sync on
//! `RemoteMarketDataSource` with a store of its own: the server is killed
//! under it, stays away for bars on end and is started again, and the
//! sync's store then holds every bar the server's does, each once.
//!
//! [`data_source`] runs `trade run --data-source` and `data sync
//! --data-source` against such a server, each a process with a store of its
//! own: a dry run on the server's bars leaves the journal of the same run on
//! the exchange's own, in every pairing of the two backends, a bot goes on
//! through its server's restart and its own, and a live run's orders stay
//! with the exchange.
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
//! [`limit_orders`] places and replaces limit orders with `monitor
//! place-order` and `monitor replace-order` against the mock exchange: the
//! rules and the balance checked first, one client ID never placed twice,
//! and each replacement one operation of the store's ledger, which
//! `monitor status` lists while it is open.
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
//! `cargo test --test e2e testnet::`, the stand-in built first.

use quantforge::{Candle, Strategy, StrategyContext, StrategyError, TargetPosition};

mod access;
mod account_stream;
mod backends;
mod data_source;
#[path = "../../src/sdk/double.rs"]
mod double;
#[allow(
    dead_code,
    unused_imports,
    reason = "the storage tests use the rest of it"
)]
#[path = "../storage/faults.rs"]
mod faults;
mod harness;
mod history;
mod ingest;
#[cfg(unix)]
mod interrupts;
mod jobs;
mod layout;
mod limit_orders;
mod live;
mod local;
mod metrics;
mod migrate;
mod mock_binance;
mod offline;
mod outages;
mod precedence;
mod profile;
mod python_run;
mod reconciliation;
mod remote;
mod serve;
#[cfg(feature = "postgres")]
#[allow(dead_code, reason = "the storage tests use the rest of it")]
#[path = "../storage/postgres/server.rs"]
mod server;
mod snapshot;
mod source;
mod stand_in;
mod storage;
mod streams;
mod testnet;
#[allow(dead_code, reason = "the storage tests use the rest of it")]
#[path = "../storage/transfer/fixture.rs"]
mod transfer_fixture;
