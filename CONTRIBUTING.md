# Contributing

Thanks for contributing to QuantForge.

## Development principles

- keep the CLI deterministic and scriptable
- avoid `unwrap` in production paths
- prefer explicit data validation over silent coercion
- document public APIs and CLI changes
- add tests for every bug fix and user-facing behavior change

## Tooling

QuantForge currently targets Rust 1.89 or newer. CI checks the crate with
1.89 itself; `rustup toolchain install 1.89` lets `./scripts/release-check.sh`
do the same.

## Before you open a pull request

Run:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo clippy --all-targets --no-default-features -- -D warnings
cargo test --all-features --locked
cargo test --no-default-features --locked
./scripts/release-check.sh
```

The `--no-default-features` lines check the SQLite-only build. CI also runs
the whole suite against PostgreSQL 16, 17 and 18; to run it against one
locally, with Docker:

```bash
eval "$(scripts/postgres-test-servers.sh start 16)"
cargo test --all-features --locked --no-fail-fast
scripts/postgres-test-servers.sh stop
```

CI runs the same tests with
[cargo-nextest](docs/ci.md#the-tests-under-cargo-nextest), each in a process
of its own. So tests that take turns at something they share, by a lock or
because one program uses it alone, also need a group in
`.config/nextest.toml`.

[docs/ci.md](docs/ci.md) lists every check CI runs and which ones a merge
requires. No pull request runs on macOS or Windows by itself: for a change
that could behave otherwise there, ask a maintainer to start
[the checks of that platform](docs/ci.md#windows-and-macos).

A job added to a workflow runs on a RunsOn runner, as
[Moving a job to RunsOn](docs/ci.md#moving-a-job-to-runson) writes one, and
a fork's pull request runs it on GitHub's runners. `tests/workflows.rs`
fails a job that would run on GitHub's runners otherwise, or on a runner it
does not know, unless the table of
[GitHub's runners](docs/ci.md#githubs-runners) lists it with the issue that
answers for it. A maintainer decides where such a job runs before it gets
a row.

## The Python package

`quantforge-py/` is the Python package: a crate that builds a Python
extension module with [maturin](https://www.maturin.rs), and the package the
module is built into. [docs/python-package.md](docs/python-package.md) says
how it is named, built and tested, and
[docs/python-types.md](docs/python-types.md) what each type it binds takes
and gives.

None of the commands above builds it: `cargo fmt --all` formats it, and the
file-size budget covers its Rust files. After a change to it, or to what it
binds, run what CI's `python` job runs, with CPython 3.11 or later:

```bash
scripts/python-package-check.sh
```

CI's `wheel` legs build the wheel a release carries for Linux, macOS and
Windows, and test each on its platform: Linux on every pull request, and
macOS and Windows when a maintainer starts them. To test this platform's
wheel the same way, after `pip install "maturin>=1.16,<2.0"`:

```bash
maturin build --release --manifest-path quantforge-py/Cargo.toml --out dist
scripts/python-wheel-check.sh dist
```

[docs/ci.md](docs/ci.md#the-wheels) says what each leg builds and runs.

After a change to a server's job workers (`src/server/workers/`), to their
tests or to the images under `deploy/`, run what CI's `container` job runs
as well, on Linux with Docker: the workers' tests and the hostile bundles
with every worker in a container
([docs/ci.md](docs/ci.md#the-workers-sandbox)).

```bash
scripts/container-profile-check.sh
```

## Commit style

Small, reviewable commits are preferred.

Examples:

- `feat(cli): add download resume mode`
- `fix(storage): commit sqlite transaction after statement drop`
- `docs(readme): clarify determinism contract`

## Running the e2e tiers

Plain `cargo test` runs the offline tier (mock exchange, zero network).
Testnet-tier tests run only when `QF_API_KEY` and `QF_API_SECRET` (Binance
Spot *testnet* keys) are exported;
otherwise they skip with a `SKIP (testnet tier)` marker on stderr. Run one
tier alone with `cargo test --test e2e offline::` or
`cargo test --test e2e testnet::`.

No tier needs Python. A command of theirs that runs a strategy names a
program of the crate's own in `--python`, which stands in for an interpreter
that holds `quantforge-py` (`tests/e2e/stand_in/`,
[docs/architecture.md](docs/architecture.md#tests)). A whole `cargo test`
builds it; before one target alone, build it yourself:

```bash
cargo build --example stand-in-worker
```

Those tests only read, but three of the e2e tier's (`tests/e2e/testnet.rs`),
which take turns, since a live run halts over an order that its store does
not hold: a limit order, a buy of about 20 USDT of BTCUSDT resting well
below the market, placed, looked up, replaced and cancelled through
`monitor`; a live `trade run` that buys 20 USDT of BTCUSDT, whose fills the
account's stream brings before the run polls again, and `trade close` sells;
and a live run killed as it holds such a buy, which is started again after
orders were filled, cancelled and left to rest by hand, and settles or halts
over each ([docs/reconciliation.md](docs/reconciliation.md)). The Python
package's suite has a testnet session that trades too: a Python
strategy's live `trade run` that buys and sells about 20 USDT of BTCUSDT,
and one whose position `trade close` sells
(`quantforge-py/tests/test_cli_trade.py`). Exported keys alone never place
an order: all of these run only where `QUANTFORGE_TEST_TESTNET_ORDERS=1` is
set beside the keys, and are skipped anywhere else.

```bash
QUANTFORGE_TEST_TESTNET_ORDERS=1 \
  QF_API_KEY="$(cat ~/.config/quantforge/testnet-api-key)" \
  QF_API_SECRET="$(cat ~/.config/quantforge/testnet-api-secret)" \
  cargo test --test e2e testnet::

cd quantforge-py
QUANTFORGE_TEST_TESTNET_ORDERS=1 \
  QF_API_KEY="$(cat ~/.config/quantforge/testnet-api-key)" \
  QF_API_SECRET="$(cat ~/.config/quantforge/testnet-api-secret)" \
  python -m pytest tests/test_cli_trade.py -k testnet
```

Six tests ask Binance's futures demo, which its own keys open. One has a
profile of each futures line created on the venue's word and opened again
(`tests/policy/routes.rs`). One reads each line as a route does: its
instruments, prices and USD index, and, signed, the account, its positions,
an instrument's settings, brackets and fee rates, and a position by a symbol
outside ASCII (`tests/policy/account.rs`). Both send signed reads and no
order, and change nothing, only where `QUANTFORGE_TEST_FUTURES_DEMO=1` is
set beside the keys of a futures demo account, made on demo.binance.com, and
fail there without them. Run them alone, since every other test takes those
variables for Spot testnet keys:

```bash
QUANTFORGE_TEST_FUTURES_DEMO=1 \
  QF_API_KEY="$(cat ~/.config/quantforge/futures-demo-api-key)" \
  QF_API_SECRET="$(cat ~/.config/quantforge/futures-demo-api-secret)" \
  cargo test --test policy on_the_futures_demo
```

One more asks Binance's futures for public data alone, with no key: each
line's candles through the gateway `data sync --category` uses, on mainnet
and on the demo, a window walked a page at a time, a start before a
contract's first bar, and a minute its stream closes, which the pages have
to come to hold (`tests/futures_data/live.rs`). It takes a few minutes, and
runs only where `QUANTFORGE_TEST_FUTURES_MARKET_DATA=1` is set:

```bash
QUANTFORGE_TEST_FUTURES_MARKET_DATA=1 cargo test --test futures_data on_binances_futures -- --nocapture
```

The third changes a setting of that account, and so needs
`QUANTFORGE_TEST_FUTURES_DEMO_SETTINGS=1` as well: it sets the leverage of
`BTCUSDT` and of `BTCUSD_PERP` to another value, reads it back, and puts it
back where the account still holds what the test set: a leverage somebody
else has set since is left as it is, and the test fails and says so. Each
has to be flat with no order open, as the adapter requires. Before it
changes a leverage it writes the one it found, since a run that is cut short
between the two leaves the one it set: put that back by hand, or the next
run takes it for the account's own.

A fourth places orders on that account, and so needs
`QUANTFORGE_TEST_FUTURES_DEMO_ORDERS=1` beside the first variable and the
keys (`tests/policy/orders.rs`). On `BTCUSDT` and on `BTCUSD_PERP` it sends
the smallest market entry the contract takes, long and then short, finds
each order by its client order ID, reads it back with its trades, closes it
reduce-only, sends a second close, which finds nothing held and is not
sent, and cancels an order that has ended. It prints how long after it was
sent each order was first found, counted to the answer that found it, which
is what [docs/futures-venues.md](docs/futures-venues.md#unverified-items)
still lacks of the demo (item 15). Each contract has to be flat with no
order open before it runs, and is left flat: a run that fails part-way ends
the entry it did not see end, cancelling what is still open of it, closes
what the account still holds, reduce-only, reads the position again once
that close has ended, and says how the account stands then. An entry that
Binance still does not know by then may stand, and the run says so: look
at the account. Nobody may trade those two contracts on the account while
it runs.

```bash
QUANTFORGE_TEST_FUTURES_DEMO=1 QUANTFORGE_TEST_FUTURES_DEMO_ORDERS=1 \
  QF_API_KEY="$(cat ~/.config/quantforge/futures-demo-api-key)" \
  QF_API_SECRET="$(cat ~/.config/quantforge/futures-demo-api-secret)" \
  cargo test --test policy on_the_futures_demo_an_entry -- --nocapture
```

A fifth places stops there under the same two variables and keys
(`tests/policy/stops.rs`). On `BTCUSDT` and on `BTCUSD_PERP`, long and then
short, it sends the smallest market entry and that position's stop through
Binance's algo order API, three per cent from the mark price, finds the
stop by its client ID, in the open list and by its reference, and reads it
back as covering what is held. It asks for a cancel of that only stop,
which the adapter refuses without sending it, replaces the stop through a
bridge by one three hundredths of a per cent from the mark price, and waits
up to three minutes for the mark price to reach that one: the stop is then
read with the order it became, that order's trades, and no forced order. It
prints each step as it reaches it, with how long after it was sent each
first stop was found, and its run is the evidence
[docs/futures-venues.md](docs/futures-venues.md#unverified-items) still
lacks of both lines, COIN-M's above all (items 1 and 32). Each contract has
to be flat with no order and no stop open before it runs, and is left so: a
side that fails part-way, or whose stop the mark price does not reach, ends
its entry, closes what the account holds, reduce-only, cancels each stop it
placed that still waits, and says what is left. Where that leaves the
account as it was found, the other sides still have their turn, and the run
fails once they have: run it again for the trigger a quiet market did not
bring. What ends the run at once is an account that is not left so: an
entry nobody saw end, a stop of the test's own profile that is still open,
or one whose request may have left a stop that Binance still does not show
once the propagation delay has passed. Look at the account then, since a
stop left waiting can close a later position on that contract. Nobody may
trade those two contracts on the account while it runs.

```bash
QUANTFORGE_TEST_FUTURES_DEMO=1 QUANTFORGE_TEST_FUTURES_DEMO_ORDERS=1 \
  QF_API_KEY="$(cat ~/.config/quantforge/futures-demo-api-key)" \
  QF_API_SECRET="$(cat ~/.config/quantforge/futures-demo-api-secret)" \
  cargo test --test policy on_the_futures_demo_a_stop -- --nocapture
```

A sixth follows the account's own stream (`tests/policy/stream.rs`). Under
the first variable and the keys alone it sends signed reads and no order:
on `BTCUSDT` and on `BTCUSD_PERP` it asks for the account's stream key,
opens the stream at the line's route, and reads the last six days of the
contract's ledger whole. With `QUANTFORGE_TEST_FUTURES_DEMO_ORDERS=1` as
well it then sends the smallest market entry and its reduce-only close,
waits for both orders' events on the stream, and reads the ledger until it
books every trade's commission. It prints what the stream brought and how
long after the last trade the ledger held its commission, which is the
evidence [docs/futures-venues.md](docs/futures-venues.md#unverified-items)
still lacks of both lines (items 11 and 41). Each contract has to be flat
with no order open before it trades, and is left flat, by the cleanup of
the fourth test. Nobody may trade those two contracts on the account while
it runs.

```bash
QUANTFORGE_TEST_FUTURES_DEMO=1 QUANTFORGE_TEST_FUTURES_DEMO_ORDERS=1 \
  QF_API_KEY="$(cat ~/.config/quantforge/futures-demo-api-key)" \
  QF_API_SECRET="$(cat ~/.config/quantforge/futures-demo-api-secret)" \
  cargo test --test policy on_the_futures_demo_an_accounts_stream -- --nocapture
```

A seventh, beside it, runs a profile's monitor on the same demo
([docs/futures-monitor.md](docs/futures-monitor.md)). Under the first
variable and the keys it sends signed reads and asks for the account's
stream key, and it sends no order, whether the second variable is set or
not: on each line it opens the stream through the profile's own route,
reads the whole account back into a store of its own that holds no cycle,
and shows whatever the account holds as read-only.

```bash
QUANTFORGE_TEST_FUTURES_DEMO=1 \
  QF_API_KEY="$(cat ~/.config/quantforge/futures-demo-api-key)" \
  QF_API_SECRET="$(cat ~/.config/quantforge/futures-demo-api-secret)" \
  cargo test --test policy on_the_futures_demo_a_monitor -- --nocapture
```

Two more ask the demo for the futures conformance gate
(`tests/futures_gate/live.rs`,
[docs/futures-conformance.md](docs/futures-conformance.md#running-it)), and
neither sends an order or changes a setting. The first needs no key: each
line's listing with what rule 1 keeps of it, the reference contracts in
their own units, and their prices. The second signs with a futures demo
account's keys, where `QUANTFORGE_TEST_FUTURES_DEMO=1` is set too: whose
account they open, its kind, and each reference contract's modes,
position, brackets and fee rates. Each writes what it found, without the
account's ID or any amount it holds, to the directory named:

```bash
QUANTFORGE_TEST_FUTURES_GATE_LIVE=1 QUANTFORGE_TEST_FUTURES_DEMO=1 \
  QUANTFORGE_TEST_FUTURES_GATE_EVIDENCE=docs/parity/evidence \
  QF_API_KEY="$(cat ~/.config/quantforge/futures-demo-api-key)" \
  QF_API_SECRET="$(cat ~/.config/quantforge/futures-demo-api-secret)" \
  cargo test --test futures_gate live:: -- --nocapture
```

One test needs no exchange and no key, and a program most machines lack: the
reference TLS edge of [docs/webhook-admission.md](docs/webhook-admission.md#the-reference-edge),
`deploy/edge/haproxy.cfg` as it is shipped, in front of the webhook route
(`tests/webhook/edge.rs`). It runs where `QUANTFORGE_TEST_HAPROXY` names an
`haproxy` of 2.2 or later and `openssl` is on the path, makes its own
certificates for the run, and is skipped elsewhere:

```bash
QUANTFORGE_TEST_HAPROXY="$(command -v haproxy)" \
  cargo test --test webhook edge:: -- --nocapture
```

## The conformance suite

`src/exchange/conformance/` holds every exchange connector to one contract,
what the engines rely on, written down as checks; `tests/conformance/` runs
each check against every registered exchange.

- Plain `cargo test` replays each check's fixture from
  `tests/conformance/fixtures/<exchange>/<check>.json`, with no network. It
  also proves every check can fail, keeps
  [docs/exchange-feature-matrix.md](docs/exchange-feature-matrix.md) in step
  with the results, and checks that recordings hold no credentials.
- `CONFORMANCE_MODE=testnet` runs the checks live against the testnet of the
  exchange `CONFORMANCE_EXCHANGE` names, signing with that exchange's testnet
  keys. The order checks place small market orders there, sized from the
  symbol's minimum notional, and sell back what they buy; the limit-order
  checks rest buys well below the market, replace them and cancel them, so
  nothing they place fills or is left resting. The partial-fill check is
  the exception: on the thinner market its profile names
  (`partial_fill_symbol`), it buys the whole best ask, as far as the account
  can pay for it, and a little more, which rests until it is cancelled, then
  sells back what filled. The `conformance` workflow runs this every day; it
  never runs on pull requests.
- `CONFORMANCE_MODE=record` does the same, and rewrites the fixture of every
  check that passes and then replays exactly as it ran.

```bash
CONFORMANCE_MODE=record CONFORMANCE_EXCHANGE=binance \
  QF_API_KEY="$(cat ~/.config/quantforge/testnet-api-key)" \
  QF_API_SECRET="$(cat ~/.config/quantforge/testnet-api-secret)" \
  cargo test --locked --test conformance live:: -- --nocapture
```

`CONFORMANCE_CHECK=<id>`, such as `orders.lifecycle`, narrows a live run to
one check. After recording, refresh the matrix and review both diffs:

```bash
UPDATE_SNAPSHOTS=1 cargo test --test conformance
```

The checks that script faults no testnet produces on demand — clock skew,
rate limits and the pauses and bans that follow them, outages, garbled
responses — run against hand-written fixtures only, and record mode leaves
those alone.

Binance's two futures lines have a gate of their own, `tests/futures_gate/`,
which holds each cell of the parity matrix to the cases an independent
model names for it, on SQLite and on PostgreSQL:
[docs/futures-conformance.md](docs/futures-conformance.md) says what a pass
is there, and how a run records its evidence.

## Adding an exchange

An exchange is an adapter that implements the connector traits, a registry
entry, and fixtures it passes the conformance suite with;
[docs/adding-an-exchange.md](docs/adding-an-exchange.md) walks through each
step.

## Adding a CLI command

The module tree under `src/cli/` mirrors the command tree (see
[docs/architecture.md](docs/architecture.md)), so a new command is a new file
at its mirroring path: `quantforge <group> <name>` lives in
`src/cli/<group>/<name>.rs`, with dashes in the name turned into
underscores. `src/cli/data/validate.rs` is a small complete command to copy
from; `monitor` commands such as `src/cli/monitor/orders.rs` get the
connectors they need (and the store, if they need it) from
`monitor::dispatch` instead of `AppContext`. Commands reach the exchange only
through the `ports` connector traits; `tests/exchange_boundary.rs` fails if
any code outside `src/exchange/` names a concrete adapter, or if any code or
`--help` outside the Binance adapter names Binance beyond the few registry
and exchange-id lines it lists.

1. Create the file. Start it with a module doc naming the command
   (`` //! `quantforge <group> <name>` — what it does ``), then add:
   - an args struct, `<Group><Name>Args`, deriving `Args` and `Debug`. Take
     shared flags from `src/cli/common.rs` with `#[command(flatten)]` instead
     of declaring them again: `SymbolArgs` (`--symbol`), `MarketArgs`
     (`--symbol`, `--interval`), `ConfirmArgs` (`--yes`), and `PollArgs`
     (`--poll-secs`, `--max-loops`).
     Flattened flags appear in `--help` where their field sits, so field
     order is help order. Give each flag you declare a `///` comment, its
     text in `--help` and in `docs/cli.json`: a test fails on a flag without
     one. The global flags (`--db`, `--exchange`, `--base-url`, `--log-level`,
     and the credentials) are applied once by `AppContext::init`; a handler
     uses `ctx.store`, `ctx.base_url`, or `ctx.exchange` (the selected
     exchange's connectors), and never declares them again.
   - a handler, `handle_<group>_<name>`, that parses and validates every
     argument at its top, before it reads the store or calls the exchange,
     using `parse_market` (with `ctx.exchange_id()`, which keys the market to
     the selected exchange), `parse_positive_decimal`, and
     `parse_non_negative_decimal`. Take money amounts as `String` flags and
     parse them into `Decimal`, never a float. Print results as `key: value`
     lines, and send diagnostics through `tracing`.
2. Gate what needs gating. A command that sends signed requests gets the
   signed connectors from `ctx.require_signed("<group> <name> requires
   exchange credentials")`, which fails with a remedy naming both credential
   mechanisms; `monitor` commands skip this, because `run()` checks
   credentials once for the whole group. A command that changes exchange
   state flattens `ConfirmArgs` and, without `--yes`, prints what it would do
   (or that nothing was sent) and exits 0.
3. Register it in `src/cli/<group>/mod.rs`: declare the module, add a
   variant to the group's command enum (its `///` doc comment becomes the
   `--help` summary), and add an arm to `dispatch`. A new top-level command
   lives in `src/cli/<name>/mod.rs` and also needs `mod <name>;`, a `Command`
   variant, and a `run()` arm in `src/cli/mod.rs`. A group's `mod.rs` holds
   its enum and `dispatch`; a leaf like `backtest` holds its args and
   `handle_<name>`.
4. Update what CI checks:
   - add the command to `COMMANDS` in `tests/e2e/snapshot.rs`, then run
     `UPDATE_SNAPSHOTS=1 cargo test --bins --test e2e snapshot::` and
     review the diff: the new `tests/snapshots/<group>-<name>.txt` (dashes
     kept), `<group>.txt`, which now lists it, and `docs/cli.json`;
   - add each new flag to the matrix in `docs/configuration.md`, and the
     command to the scope of each shared flag it takes;
     `configuration_doc_matches_every_flag_env_var_default_and_scope` names
     every setting that is missing from the doc or stale in it;
   - add the file to the tree in `docs/architecture.md`, with a note that
     starts with `quantforge <group> <name>:`;
   - add tests: argument validation and error text in `tests/cli.rs`, with
     `--base-url http://127.0.0.1:9/` so a validation-ordering bug fails
     instead of reaching the exchange, and exchange flows in
     `tests/e2e/offline.rs` against the mock server;
   - add a `CHANGELOG.md` entry.

## CLI snapshots

The `--help` output of every command is locked by committed snapshots in
`tests/snapshots/`, alongside a clap self-check and a test that the module
tree mirrors the command tree. `docs/cli.json` is the same surface as data,
made from the parser and held to it and to the snapshots
([its format](docs/configuration.md#the-command-line-as-data)). A renamed
flag, a changed default, or a reordered argument fails CI. After an
intentional change to the CLI surface, refresh them all and review the diff:

```bash
UPDATE_SNAPSHOTS=1 cargo test --bins --test e2e snapshot::
```

## The goldens

`tests/fixtures/golden/` holds one frozen backtest: a day of candles, and
what an SMA cross in Rust made of them. The engine and a strategy written
in Python are both held to it, digit for digit
([docs/golden-parity.md](docs/golden-parity.md)).

**Unlike a snapshot, the two data files are never refreshed.** A golden test
that fails says the change under test moved a result: mend the change, not
the files. A change that is meant to move a backtest's result needs the
maintainer's decision first.

`cargo test` holds the engine to them, and the Python package's check holds
the strategy written in Python, so a change to the engine or to the
strategy boundary needs both:

```bash
cargo test --test golden
scripts/python-package-check.sh
```

The package's check also holds the parity contract: the same strategy, run
in Python, by the command line's own `backtest --strategy` and as a
server's job, over candles read out of a SQLite store and out of a
PostgreSQL one, has to bring the goldens every time; and it holds the bot's
dry run of that strategy, `trade run --strategy`, to the goldens' decisions
on both stores, a live run of a Python strategy to what an exchange of the
test's own answered, and the README's quickstart to what it shows, command
by command. So a change to a
store, to the candle reader, to `backtest`, to `trade run` or the live
engine, to a server's jobs, to their workers or to the Python client needs
the check too, with
`QUANTFORGE_TEST_POSTGRES_URL` naming a server, or its PostgreSQL legs skip
([docs/ci.md](docs/ci.md#the-parity-contract)).

## File size budget

Each `.rs` file under `src/`, and under the Python package's
`quantforge-py/src/`, has a line budget: more than 400 lines prints a
warning, and more than 600 lines fails CI and `./scripts/release-check.sh`.
Lines are counted raw, so comments, blank lines, and an in-file
`#[cfg(test)] mod tests` all count; files under `tests/` are not checked. Run
the check on its own with:

```bash
./scripts/file-size-check.sh
```

To bring a file back under budget, split it along a responsibility boundary,
the way `src/engine/live/` separates the runner, order execution, and run
state. A large test module can move to its own file: keep
`#[cfg(test)] mod tests;` in the module and move the body to `tests.rs` beside
a `mod.rs`, or to `<name>/tests.rs` beside a `<name>.rs` (for example
`src/engine/live/execution/tests.rs`).

A file that cannot reasonably be split yet can get a higher ceiling in
`scripts/file-size-allowlist.txt`: one `<path> <ceiling> <justification>`
entry per line, with the ceiling above 600. The file still fails above its
ceiling, and the entry itself fails once the file is back at 600 lines or
fewer or no longer exists, so remove it in the same change as the split.

## Security and secrets

Do not commit API keys, secrets, `.env` files, or production credentials.

Every pull request is scanned for leaked secrets with gitleaks. To run the same
scan locally over the committed history:

```bash
gitleaks git .
```

The `git` subcommand scans commits only, so untracked files such as your local
`.env` are never read.
