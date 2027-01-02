# QuantForge

[![ci](https://github.com/quantforge-rs/quantforge/actions/workflows/ci.yml/badge.svg)](https://github.com/quantforge-rs/quantforge/actions/workflows/ci.yml)
[![codeql](https://github.com/quantforge-rs/quantforge/actions/workflows/codeql.yml/badge.svg?branch=main)](https://github.com/quantforge-rs/quantforge/actions/workflows/codeql.yml)
[![gitleaks](https://github.com/quantforge-rs/quantforge/actions/workflows/gitleaks.yml/badge.svg?branch=main)](https://github.com/quantforge-rs/quantforge/actions/workflows/gitleaks.yml)
[![crates.io](https://img.shields.io/crates/v/quantforge.svg)](https://crates.io/crates/quantforge)
[![docs.rs](https://img.shields.io/docsrs/quantforge)](https://docs.rs/quantforge)
[![license](https://img.shields.io/crates/l/quantforge.svg)](https://github.com/quantforge-rs/quantforge/blob/main/LICENSE)

**Deterministic market data, backtests and controlled live trading for
Binance Spot, from one command line.**

There is no UI: the CLI is the product, and every engine behind it is a Rust
library too.

> 🚨 QuantForge is engineering software. It is **not** investment advice,
> recommends no trades and promises no profit.

- 📥 **Sync** settled candles into SQLite or PostgreSQL, and validate them
- 🐍 **Write** a strategy in Python: one class that answers each closed bar
  with the position it wants
- 🧪 **Backtest** it bar by bar in decimal arithmetic: the same inputs give
  the same result on every run and every machine
- 🤖 **Trade** it on live bars: dry-run by default, real orders only after
  an explicit confirmation
- 👀 **Monitor** balances, orders and trades, and cancel or close by hand
- 🌐 **Serve** candle history to other instances over HTTP, and run
  strategies as backtest jobs, each in a worker of its own
- 🦀 **Embed** it: the engines are plain Rust APIs

[Quickstart](#-quickstart) ·
[Cookbook](#-cookbook) ·
[Dry-run and live](#-dry-run-and-live) ·
[Credentials](#-credentials) ·
[Library](#-use-it-as-a-library) ·
[Documentation](#-documentation)

All of the documentation, for each release and for what is on `main`, is at
**[docs.quantforge.rs](https://docs.quantforge.rs)**.

## 🚀 Quickstart

You need Rust 1.89 or newer, and Python 3.11 or newer for the strategies.
There is no account and no API key to set up: market data is public, and the
bot starts in dry-run.

```bash
git clone https://github.com/quantforge-rs/quantforge
cd quantforge
```

### 1. Download two days of 1-minute candles

```bash
cargo run -- data sync --symbol BTCUSDT --interval 1m \
  --start 2026-11-10T00:00:00Z --end 2026-11-12T00:00:00Z
```

```text
iterations: 1
written: 2881
first_synced_open_time: 2026-11-10T00:00:00Z
last_open_time: 2026-11-12T00:00:00Z
segments_built: 2
```

### 2. Check the series for gaps, duplicates and impossible prices

```bash
cargo run -- data validate --symbol BTCUSDT --interval 1m
```

```text
market: binance_spot BTCUSDT 1m
candles: 2881
issues: 0
```

### 3. Set up the Python that runs your strategies

A strategy runs in a worker process: the interpreter of an environment that
holds QuantForge's Python package, built from the same checkout. pip
compiles the package, which takes a few minutes:

```bash
python3 -m venv .venv
.venv/bin/pip install ./quantforge-py
export QF_PYTHON=.venv/bin/python
```

On Windows the two programs are `.venv\Scripts\pip` and
`.venv\Scripts\python.exe`.

### 4. Write a strategy

A strategy is one class. It is handed each closed bar once and answers with
the position it wants, or with `None` to keep what it holds. This one is in
the checkout, as
[`examples/crossover.py`](https://github.com/quantforge-rs/quantforge/blob/main/examples/crossover.py):

```python
"""A moving-average crossover, the strategy of the README's quickstart: long
while the fast average of closes is above the slow one, and flat while it is
below."""

from collections import deque

import quantforge_py as qf


class Crossover(qf.Strategy):
    def __init__(self, fast, slow):
        if not 0 < fast < slow:
            raise ValueError("fast must be at least 1 and smaller than slow")
        self.fast, self.slow = fast, slow
        # The closes of the last `slow` bars, the newest last.
        self.closes = deque(maxlen=slow)

    def on_bar(self, ctx, bar):
        self.closes.append(bar.close)
        if len(self.closes) < self.slow:
            return None  # still warming up
        closes = list(self.closes)
        fast = sum(closes[-self.fast :]) / self.fast
        slow = sum(closes) / self.slow
        if fast > slow:
            return qf.TargetPosition.LONG_ALL_IN
        if fast < slow:
            return qf.TargetPosition.FLAT
        return None  # equal: keep the position held
```

### 5. Backtest it

```bash
cargo run -- backtest --symbol BTCUSDT --interval 1m \
  --strategy examples/crossover.py --entry crossover.py:Crossover \
  --params fast=20,slow=50
```

```text
strategy: crossover.py:Crossover
final_equity: 9023.052458195077526031947817
total_return_pct: -9.769475418049224739680521830
max_drawdown_pct: 9.938864734276031155165049330
trade_count: 35
```

The last five trades follow. Run it again: every digit is the same.

### 6. Let the bot watch live bars, in dry-run

```bash
cargo run -- trade run --symbol BTCUSDT --interval 1m \
  --strategy examples/crossover.py --entry crossover.py:Crossover \
  --params fast=20,slow=50
```

It downloads the bars it needs, warms the strategy up on them, then acts on
each newly closed bar, with no way to send an order. Ctrl-C, or SIGTERM,
stops it once the bar in hand is recorded:

```text
run_id: qf-f317a3e7039943029b1664da6b42f34b
processed_bars: 1
submitted_orders: 0
closed_trades: 0
last_processed_open_time: 2026-11-12T13:25:00Z
```

The outputs above leave out the log lines, which `--log-level warn` hides,
and what the last two commands first say of the worker and the strategy's
bundle ([below](#-python-strategies)).

## 📚 Cookbook

Every example runs from a checkout through `cargo run`. With the binary
installed (`cargo install --path . --locked`), `quantforge` takes the same
arguments. The examples follow `main`, which can be ahead of the release on
crates.io.

Data goes to `data/market.sqlite` unless `--db` or `QF_DB` names another
file. A strategy runs in the Python that `QF_PYTHON` names, as the
quickstart exports it, or `--python`.

### 📥 Market data

```bash
# from now on, until Ctrl-C
cargo run -- data sync --symbol BTCUSDT --interval 1m

# backfill a window, then stop
cargo run -- data sync --symbol BTCUSDT --interval 1m \
  --start 2026-11-01T00:00:00Z --end 2026-11-08T00:00:00Z

# backfill from a date, then keep following new candles
cargo run -- data sync --symbol BTCUSDT --interval 1m --start 2026-11-01T00:00:00Z

# catch up to now in one pass and exit: for cron and CI
cargo run -- data sync --symbol BTCUSDT --interval 1m \
  --start 2026-11-01T00:00:00Z --max-loops 1

# follow until a set end, then stop
cargo run -- data sync --symbol BTCUSDT --interval 1m \
  --start 2026-11-01T00:00:00Z --end 2027-01-01T00:00:00Z --follow

# follow by the candle stream, each candle as it closes, not by the pages
cargo run -- data sync --symbol BTCUSDT --interval 1m --transport ws

# hourly candles of another market, in the same database
cargo run -- data sync --symbol ETHUSDT --interval 1h \
  --start 2026-10-01T00:00:00Z --end 2026-11-01T00:00:00Z

# testnet candles, kept apart in a database of their own
cargo run -- --db data/testnet.sqlite --base-url https://testnet.binance.vision/ \
  data sync --symbol BTCUSDT --interval 1m

# check a whole series, or one window of it
cargo run -- data validate --symbol BTCUSDT --interval 1m
cargo run -- data validate --symbol BTCUSDT --interval 1m \
  --start 2026-11-01T00:00:00Z --end 2026-11-02T00:00:00Z
```

- Intervals: `1s 1m 3m 5m 15m 30m 1h 2h 4h 6h 8h 12h 1d 3d 1w`. Times are
  RFC 3339, such as `2026-11-01T00:00:00Z`.
- Without `--start` a sync begins now, with no backfill. Without `--end` it
  runs until Ctrl-C.
- Only settled candles are stored: a candle is written a second after it
  closes, so every stored candle is final.
- A sync that follows reads the pages again every `--poll-secs`, 5 by
  default. With `--transport ws`, or `QF_TRANSPORT=ws` exported, it takes
  each candle from the exchange's stream as it closes instead, which counts
  as settled, fills from the pages whatever the stream did not bring, and
  connects again by itself:
  [configuration.md](https://github.com/quantforge-rs/quantforge/blob/main/docs/configuration.md#following-a-market-by-its-stream).
- `--category linear` or `--category inverse` reads one of Binance's
  futures lines, USDⓈ-M or COIN-M, where Spot is read by default, from the
  hosts of the environment the store is bound to. Its candles are another
  market, `binance_linear BTCUSDT` beside `binance_spot BTCUSDT`, and a
  COIN-M volume is a count of contracts:
  [configuration.md](https://github.com/quantforge-rs/quantforge/blob/main/docs/configuration.md#futures-lines-in-the-data-commands).
- `written` counts the candles sent to the store, so repeating a sync
  reports them again and changes nothing.
- Each pass packs closed windows, such as one UTC day of `1m` candles, into
  immutable segments for the server; `segments_built` counts them.

A sync or a bot that starts later leaves a hole behind it. `data validate`
names the hole and exits non-zero:

```text
market: binance_spot BTCUSDT 1m
candles: 3180
issues: 1
  00: Gap { expected_open_time_ms: 1794441660000, open_time_ms: 1794471480000 }
Error: data validate found 1 issue(s)
```

A bounded sync over the hole fills it:

```bash
cargo run -- data sync --symbol BTCUSDT --interval 1m \
  --start 2026-11-12T00:00:00Z --end 2026-11-12T09:00:00Z
```

### 🧪 Backtests

```bash
# the defaults: --cash 10000 --fee-bps 10, over every bar the store holds
cargo run -- backtest --symbol BTCUSDT --interval 1m \
  --strategy examples/crossover.py --entry crossover.py:Crossover \
  --params fast=20,slow=50

# other averages, starting cash and fee
cargo run -- backtest --symbol BTCUSDT --interval 1m \
  --strategy examples/crossover.py --entry crossover.py:Crossover \
  --params fast=10,slow=30 --cash 5000 --fee-bps 7.5

# one slice of the stored history
cargo run -- backtest --symbol BTCUSDT --interval 1m \
  --strategy examples/crossover.py --entry crossover.py:Crossover \
  --params fast=20,slow=50 \
  --start 2026-11-11T00:00:00Z --end 2026-11-11T12:00:00Z

# a directory whose quantforge.toml names its entry and parameters, without fees
cargo run -- backtest --symbol BTCUSDT --interval 1m --strategy ./my-strategy --fee-bps 0

# hourly bars of another market, in an interpreter named by its flag
cargo run -- backtest --symbol ETHUSDT --interval 1h --strategy ./my-strategy \
  --python .venv/bin/python
```

- A decision made on one bar fills at the **next bar's open**, a price the
  strategy had not seen when it decided: there is no look-ahead.
- Every fill pays `--fee-bps` basis points, and a position still open at the
  end is sold at the last close.
- A strategy starts with no history: the crossover decides nothing before
  its `slow` window is full.
- A backtest replays what the store holds and does not check it: run
  `data validate` first.

The
[backtest module](https://github.com/quantforge-rs/quantforge/blob/main/src/engine/backtest.rs)
states the whole execution model.

### 🐍 Python strategies

A strategy derives from `quantforge_py.Strategy` and defines `on_bar`, as
[the quickstart's](#4-write-a-strategy) does. `bar` is one closed candle,
its prices and volume exact decimals; `ctx` holds the market, the time, the
cash and the position. `on_start` and `on_finish` are there to define as
well.

`--strategy` names its file, `--entry` the file and the class in it, and
`--params` what the class is built from, as keyword arguments. Or it names a
directory, whose own `quantforge.toml` says the same:

```toml
format = 1
entry = "crossover.py:Crossover"
engine = "==0.2.0"
python = "3.11"

[params]
fast = 20
slow = 50
```

What the quickstart's backtest prints in full:

```text
runtime: python 3.11, engine 0.2.0
worker_isolation: cpu none, memory none, network seccomp, files landlock
range: 2026-11-10T00:00:00Z to 2026-11-12T00:00:00Z
bundle: sha256:5ce68ffe9df243c8736d88c68fbdd672051f5361e6fc6e097bb3fa17b5250260 (3584 bytes)
progress: 2881 of 2881 bars
strategy: crossover.py:Crossover
final_equity: 9023.052458195077526031947817
total_return_pct: -9.769475418049224739680521830
max_drawdown_pct: 9.938864734276031155165049330
trade_count: 35
trade: entry=1794417480000 @ 74413.34000000 exit=1794420360000 @ 74425.19000000 qty=0.1221191771778627645027697883 gross_pnl=-16.728926566404968650970614
…
```

- The strategy runs in a worker process: the interpreter `--python` names,
  or `QF_PYTHON`, with `quantforge-py` of this release installed beside it.
  The `quantforge` binary links no Python, and nothing is looked for on
  `PATH`.
- A strategy that imports NumPy or pandas declares it in the `[deps]` of its
  `quantforge.toml`, and has it installed in that environment:
  `.venv/bin/pip install "./quantforge-py[numpy,pandas]"`.
- It is the bundle `--remote` uploads and the worker a server runs a job
  in: the same rules for what a strategy imports, the same sandbox, and the
  same trades. A run here has no limit on its CPU time, its memory or how
  long it takes; Ctrl-C stops it.
- What the strategy prints shows as `log:` lines as it runs. A strategy
  that raises ends the run, its traceback printed.
- The worker is handed the candles and the bundle, and nothing else of the
  command's: no store, no database URL, no exchange credential.

[configuration.md](https://github.com/quantforge-rs/quantforge/blob/main/docs/configuration.md#local-python-backtests)
has the details, and
[python-worker.md](https://github.com/quantforge-rs/quantforge/blob/main/docs/python-worker.md#a-run-by-the-command-line)
what a strategy may import.

### 🤖 Trading bot

```bash
# dry-run is the default: real candles, and no order can be sent
cargo run -- trade run --symbol BTCUSDT --interval 1m \
  --strategy examples/crossover.py --entry crossover.py:Crossover \
  --params fast=20,slow=50

# other averages on 5-minute bars, 250 of the quote currency per entry
cargo run -- trade run --symbol BTCUSDT --interval 5m \
  --strategy examples/crossover.py --entry crossover.py:Crossover \
  --params fast=10,slow=30 --quote-order-qty 250

# stop by itself after 12 polls, 10 seconds apart
cargo run -- trade run --symbol BTCUSDT --interval 1m --strategy ./my-strategy \
  --poll-secs 10 --max-loops 12

# name a run; the same command later picks it up where it stopped
cargo run -- trade run --symbol BTCUSDT --interval 1m --strategy ./my-strategy \
  --run-id btc-dry

# act at once on what the warm-up decided, instead of waiting for the next signal
cargo run -- trade run --symbol BTCUSDT --interval 1m --strategy ./my-strategy \
  --bootstrap-enter
```

- A new run downloads the last `--bootstrap-bars` (300) closed bars and
  replays them through the strategy before it acts.
- The bot's engine stays in the command, and asks the strategy, in its
  worker, for a decision on each closed bar. The strategy answers a position
  or nothing: the engine sends a live run's orders, and the worker is handed
  no credential.
- Without `--run-id` every command starts a new run with a flat position.
- A run is recorded under its strategy's entry, its parameters and its
  bundle's code hash. It resumes only under those, and under the market,
  mode, environment and account it started with. It replays the last bars it
  had decided on, then decides once on each bar that closed while it was
  stopped.

Live trading, on the Binance Spot testnet first:

```bash
export QF_DB=data/testnet.sqlite
export QF_BASE_URL=https://testnet.binance.vision/
export QF_API_KEY="$(cat ~/.config/quantforge/testnet-api-key)"
export QF_API_SECRET="$(cat ~/.config/quantforge/testnet-api-secret)"

# once: tie this database to the testnet for life
cargo run -- store bind --environment testnet --yes

# without --yes a terminal asks for a typed yes, and a script only gets a preview
cargo run -- trade run --symbol BTCUSDT --interval 1m --mode live \
  --strategy examples/crossover.py --entry crossover.py:Crossover \
  --params fast=20,slow=50

# with --yes: real orders
cargo run -- trade run --symbol BTCUSDT --interval 1m --mode live --yes \
  --strategy examples/crossover.py --entry crossover.py:Crossover \
  --params fast=20,slow=50

# sell what the latest run of the strategy holds: look first, then confirm
cargo run -- trade close --symbol BTCUSDT --entry crossover.py:Crossover
cargo run -- trade close --symbol BTCUSDT --entry crossover.py:Crossover --yes
```

The preview a script gets, with exit status 0 and nothing sent:

```text
refusing to start live trading without --yes
would run strategy crossover.py:Crossover on binance_spot BTCUSDT 1m
with REAL orders via https://testnet.binance.vision/
re-run with --yes to confirm, or use --mode dry-run
```

An order that fills is recorded before the run goes on. If the store cannot
take what the fill left, the run waits for it, trying again with longer pauses,
and never sends the order a second time. Stopped with Ctrl-C meanwhile, it
fails naming the order, which it finds at the exchange as it starts again.

A live run compares its journal with the exchange before its strategy is
asked anything, as it starts and once its stream is back after an outage.
What can mean one thing only it mends: an order it was killed over is found
by its ID, and what it left is recorded, so nothing is bought twice. Anything
else ends the run with what differs and what settles it, and it trades over
none of it: an order or a sell that somebody placed by hand, say, or a
position that the account does not cover. Such a comparison sends no order
and cancels none
([reconciliation.md](https://github.com/quantforge-rs/quantforge/blob/main/docs/reconciliation.md)).

A live run follows its account by the stream on which the exchange pushes its
orders, fills and balances, so a fill is in the store as the exchange reports
it, not at the next poll. While that stream is down the run goes on: it asks
for its orders at each poll, and reads back what the stream missed once the
next connection is up
([configuration.md](https://github.com/quantforge-rs/quantforge/blob/main/docs/configuration.md#following-a-live-runs-account)).

A run that fails sends nothing more, and never an exit of its own. A live
run that fails with a position open says so, naming the run, the quantity
and the command that sells it: the position stays at the exchange and in
the run's record until `trade close --run-id` sells it, by the run's ID, or
`trade run --run-id` takes the run up again. A run fails where a callback of
its strategy raises or its worker stops, as much as where the exchange
refuses or the store does not take the record of the run's stop. Where
the store does not take the failure either, the run's record may not hold
the position: the warning then names `monitor status --run-id` in place of
the close, to reconcile the two before a close or a resume acts on the
record. It does so too where a difference from its exchange ended the run:
settle that first, or the run taken up again ends over it as well. A
strategy that was mended is another bundle, which its old run refuses: close
that run, and start a new one.

A strategy is read once, as the command starts: what a live run's
confirmation names is what runs. Its worker is sandboxed on Linux. Where it
is not, as on macOS and Windows, the preview and the question say so before
you confirm, and the run warns again as it starts: the strategy reaches
what its user reaches, the exchange credentials among it, so trade live
there only with a strategy you trust with the account
([python-worker.md](https://github.com/quantforge-rs/quantforge/blob/main/docs/python-worker.md#live-mode)).

### 👀 Monitor and intervene

Every `monitor` command signs its requests, so it needs
[credentials](#-credentials).

```bash
# balances, the latest run of a strategy, open orders and recent trades
cargo run -- monitor status --symbol BTCUSDT --entry crossover.py:Crossover

# the same report every 10 seconds, until Ctrl-C
cargo run -- monitor watch --symbol BTCUSDT --entry crossover.py:Crossover \
  --poll-secs 10

# a run on another interval than 1m is found by it
cargo run -- monitor status --symbol BTCUSDT --interval 5m \
  --entry crossover.py:Crossover

# one run by its ID, though a run of its strategy started since is the latest
cargo run -- monitor status --symbol BTCUSDT --run-id btc-dry

# the account alone
cargo run -- monitor status --symbol BTCUSDT

cargo run -- monitor orders --symbol BTCUSDT
cargo run -- monitor trades --symbol BTCUSDT --limit 50

# rest one limit buy, good till cancelled unless --time-in-force says ioc
# or fok: without --yes nothing is sent, and run again under the same
# --client-order-id it places no second order
cargo run -- monitor place-order --symbol BTCUSDT --side buy \
  --quantity 0.001 --price 50000
cargo run -- monitor place-order --symbol BTCUSDT --side buy \
  --quantity 0.001 --price 50000 --client-order-id my-first-order --yes

# move it, recorded in the bound store as one replacement; --quantity is
# the new total of the order, what it has filled included
cargo run -- monitor replace-order --symbol BTCUSDT \
  --client-order-id my-first-order --price 49500 --quantity 0.001 --yes

# cancel one order: without --yes nothing is sent
cargo run -- monitor cancel-order --symbol BTCUSDT --order-id 123456789
cargo run -- monitor cancel-order --symbol BTCUSDT --order-id 123456789 --yes

# sell the whole free base balance at market
cargo run -- monitor close-position --symbol BTCUSDT
cargo run -- monitor close-position --symbol BTCUSDT --yes

# ask the exchange where one order stands, record it, and print every
# state the order journal holds of it
cargo run -- monitor order-history --symbol BTCUSDT \
  --client-order-id my-first-order
```

`monitor status` says what feeds the live run it reports, `account_feed:`,
the exchange's stream or the run's own polls, and then why the stream was
lost; since when fills may be missing from what the run logged, `fill_gap:`,
after an outage in which the account made more than 1,000 trades on the
market, `or earlier` or `unknown` where the run has more than 10,000 rows of
what fed it; and what the run last knew of the market's two assets,
`run_balances:`, beside the balances the exchange reports. It also says how
the run's journal and the exchange stand, `reconciliation:`, naming each
difference and what settles it, and what the run itself last found,
`last_reconciliation:`.

`trade close` sells what a run holds and records the trade in its journal;
`monitor close-position` sells the account's whole free balance of the base
asset and records no trade, only its order.

Every order that `trade run`, `trade close`, `monitor place-order` and
`monitor close-position` send is in the store's order journal before it is
sent, under its run for the first two, a dry run's simulated orders too;
where the store cannot take it, nothing is sent. `monitor replace-order` and
`monitor cancel-order` journal what the exchange answers them. Where the
store does not take the row of an answer, `trade close`, once its closed
trade is written, and `monitor place-order`, `monitor cancel-order` and
`monitor close-position`, which give the store 30 s to take it, warn,
naming the lookup that records it, and succeed, since what the exchange did
stands. What the
exchange reports of an order, and what a later lookup finds, moves it
through its states there, each once, with what it executed, the quote
amount and their average price as exact decimals, and a refusal's reason as
the exchange worded it. `monitor order-history` prints them, one
`transition:` line each, after it has recorded where the exchange says the
order stands; by `--client-order-id`, it shows an order the exchange no
longer knows from the journal alone.

`monitor place-order` looks its `--client-order-id` up before it sends,
which is what keeps a second run under that ID from placing a second order.
The lookup finds the order open, filled or cancelled, until the exchange
archives it, as Binance does 90 days after an order was cancelled or
expired with nothing filled. It reserves nothing, though, and finds an
order only once it reaches the books, up to 30 seconds after its request,
while the exchange takes a repeated ID once the first order is no longer
open: run one such command per ID at a time, and after one that stopped
before printing its `order:` line, such as one interrupted, wait 30 seconds
before running it again.

`monitor replace-order` records each change in the store before it sends
anything, so bind the store first (`store bind`). It prints the change's
state: `accepted`, `partially_applied` where the order was cancelled and
its new one refused, `rejected` where neither took effect, and
`outcome_unknown` where an answer was lost. It never sends an open change
twice: while one is `pending` or `outcome_unknown`, the same command run
again asks the exchange what became of it, sends nothing, and exits 1
whatever that was, since the price and quantity it was given were not
sent. A change that has settled is not resumed: the command then sends a
new one, where the order still rests. Run one such command per order at a
time. `monitor status` lists the changes still open. Changes are kept under
the API key that made them, as runs are: under another key of the same
account, `monitor status` lists none of them and the command resumes none,
so settle a key's open changes before trading the account under another
key. A replaced order loses its place in the queue ([execution-store.md](https://github.com/quantforge-rs/quantforge/blob/main/docs/execution-store.md#operations)).

The first report with every setting as a flag and no `QF_*` variable set:

```bash
cargo run -- \
  --db data/testnet.sqlite \
  --base-url https://testnet.binance.vision/ \
  --api-key "$(cat ~/.config/quantforge/testnet-api-key)" \
  --api-secret "$(cat ~/.config/quantforge/testnet-api-secret)" \
  monitor status --symbol BTCUSDT --entry crossover.py:Crossover
```

### 💾 The store

```bash
# identity, schema, environment, durability, migrations and legacy runs
cargo run -- store status
```

```text
storage: sqlite data/market.sqlite
store_id: 7abd29cecea04835a8ee00807789e9ed
schema_version: 9
environment: undeclared
activation: inactive
activation_epoch: 0
durability: met (journal_mode=wal synchronous=full fullfsync=on)
transfer: none
migrations: 1
  0 -> 9 at 2026-11-12T13:17:14.766Z by quantforge 0.2.0
legacy_runs: 0
```

```bash
# bind a database to the environment it trades, once and for life:
# look first, then confirm
cargo run -- --db data/testnet.sqlite --base-url https://testnet.binance.vision/ \
  store bind --environment testnet
cargo run -- --db data/testnet.sqlite --base-url https://testnet.binance.vision/ \
  store bind --environment testnet --yes

# a database of production candles is bound to mainnet the same way
cargo run -- store bind --environment mainnet --yes

# bring a run an earlier release wrote back under a verified identity
cargo run -- store adopt-run --run-id qf-legacy-run --execution-mode dry-run --yes
```

A store bound to `testnet` refuses a production URL before any request, and
the other way round:

```text
Error: store aa17f12592e24eed8f8c6a5e63f7362d is bound to testnet, but https://api.binance.com/ is a production endpoint; refusing before any request (pass the testnet base URL, or use another --db)
```

Testnet and production candles look alike in one database, so give each
environment a database of its own and bind it.

### 🐘 PostgreSQL

SQLite is the default. `--storage postgres` moves everything, candles,
segments, runs and jobs, into one PostgreSQL database (16 to 18):

```bash
export QF_STORAGE=postgres
export QF_POSTGRES_URL=postgres://USER:PASSWORD@HOST:5432/DATABASE

# coming from SQLite: copy the store in first, while the database is empty,
# then compare every row
cargo run -- data migrate --from data/market.sqlite --verify

# every command now reads and writes that database
cargo run -- store status
cargo run -- data sync --symbol BTCUSDT --interval 1m \
  --start 2026-11-01T00:00:00Z --end 2026-11-08T00:00:00Z
cargo run -- backtest --symbol BTCUSDT --interval 1m --strategy ./my-strategy
```

- The password lives only in the URL: keep it in `QF_POSTGRES_URL`, not on
  the command line. No log line, error or `--help` output shows it.
- The database must exist and hold QuantForge alone; the first command
  creates the schema.
- A connection to another machine is always verified TLS; `sslrootcert` in
  the URL names one more CA to trust.
- `data migrate` refuses a database that already holds rows of its own, so
  it comes before any other write. It never changes the SQLite file and can
  be resumed;
  [storage-migration.md](https://github.com/quantforge-rs/quantforge/blob/main/docs/storage-migration.md)
  covers the switch and the way back.

### 🌐 HTTP server

```bash
cargo run -- serve run
```

```text
storage: sqlite data/market.sqlite
job_concurrency: 4
job_limits: cpu 600 s, memory 4096 MiB, wall clock 1800 s
worker_profile: process
worker_isolation: cpu rlimit, memory rlimit, network seccomp, files landlock
job_runtime: none
access: open
listening: http://127.0.0.1:9600
```

From another terminal:

```bash
curl http://127.0.0.1:9600/healthz
curl http://127.0.0.1:9600/version
curl http://127.0.0.1:9600/v1/markets

# which segments hold 2026-11-10, with the newest candles inline
DAY='http://127.0.0.1:9600/v1/candles?exchange=binance&category=spot&symbol=BTCUSDT&interval=1m&start_open_ms=1794268800000&end_open_ms=1794355140000'
curl "$DAY"

# a segment is named by the SHA-256 of its payload: fetch one and check it
HASH=$(curl -s "$DAY" | jq -r '.segments[0].hash')
curl -s -o segment.zst "http://127.0.0.1:9600/v1/segments/$HASH"
zstd -dc segment.zst | sha256sum

# the backtest jobs the server holds
curl http://127.0.0.1:9600/v1/backtests
```

`/v1/markets` answers what the store holds:

```json
{
  "markets": [
    {
      "exchange": "binance",
      "category": "spot",
      "symbol": "BTCUSDT",
      "interval": "1m",
      "first_open_ms": 1794268800000,
      "last_open_ms": 1794489360000
    }
  ]
}
```

Another address, a smaller range limit and two jobs at a time:

```bash
cargo run -- serve run --listen 127.0.0.1:8080 --max-span-bars 100000 --job-concurrency 2
```

A server holds what its callers ask of it to limits, each with a flag and a
default: a range's span, the jobs that wait to run, the submissions and the
history requests it takes in a minute, the markets one session follows, and
each job's CPU time, memory and wall-clock time. A request past one is
refused naming the limit and the server's value of it, and one too many in
a minute is told how many seconds to wait:
[what a server limits](https://github.com/quantforge-rs/quantforge/blob/main/docs/configuration.md#what-a-server-limits).

Backtest jobs run their strategy bundles in the Python `--job-python`
names, whose environment holds `quantforge-py` of the same release and the
packages bundles may import, NumPy and pandas; without it, `job_runtime:
none`, and every job fails as it starts:

```bash
cargo run -- serve run --job-python /srv/quantforge-jobs/bin/python
```

```text
job_runtime: python 3.12, engine 0.2.0, numpy 2.3.5, pandas 2.3.3
```

[python-worker.md](https://github.com/quantforge-rs/quantforge/blob/main/docs/python-worker.md)
says how a job runs, what a bundle may import, and how a failure reaches
the job's log with its traceback.

A server takes in the markets `--ingest` names itself, as `data sync`
would, and sends each bar to the sessions of `/stream` that follow its
market, once the store has it:

```bash
# Two markets, each bar taken from the stream of the exchange as it closes
cargo run -- serve run --ingest BTCUSDT:1m --ingest ETHUSDT:1m --ingest-transport ws
```

```text
ingest: binance_spot BTCUSDT 1m
ingest: binance_spot ETHUSDT 1m
listening: http://127.0.0.1:9600
```

What a server counts is read on a listener of its own, which
`--metrics-listen` names, as `GET /metrics` in Prometheus' text format:
its jobs by state, how long they waited and ran, the workers in use, the
sessions of `/stream`, how long a bar took to reach them, and every request
by route and status. That listener asks no token and answers nothing else,
so bind it where only the scraper reaches it:

```bash
cargo run -- serve run --metrics-listen 127.0.0.1:9601
```

```text
metrics: http://127.0.0.1:9601/metrics
```

A server's log names each job as `job_id` and each session as
`session_id`, on every line from its start to its end.
[server-operations.md](https://github.com/quantforge-rs/quantforge/blob/main/docs/server-operations.md)
is the page for whoever runs a server: starting and stopping, what a
restart does with its jobs, what to back up, what each metric means, the
panels they make, and how to follow a job through the log.

| Route | Answers |
| --- | --- |
| `GET /healthz` | `ok` |
| `GET /version` | the server's version and the protocol versions it speaks |
| `GET /stream` | a WebSocket session that follows markets' bars as they close, from the stored bars it asks to resume from |
| `GET /v1/markets` | every market held, with the span of its candles |
| `GET /v1/candles` | the segments that hold a range, and its newest candles inline |
| `GET /v1/segments/{hash}` | one segment; it never changes, so any cache may keep it for a year, or the client's own alone where the request carried a token |
| `GET /v1/runtime` | what the workers run bundles on: the engine, Python and packages, or none |
| `PUT /v1/bundles/{code_hash}` | takes a strategy bundle as its canonical tar |
| `POST /v1/backtests` | queues a backtest job on candles the store holds |
| `GET /v1/backtests`, `GET /v1/backtests/{job_id}` | where jobs stand |
| `POST /v1/backtests/{job_id}/cancel` | cancels a job |
| `GET /v1/backtests/{job_id}/result` | a succeeded job's metrics and its files: `metrics.json`, `trades.arrow`, `equity.arrow` |
| `GET /v1/backtests/{job_id}/logs` | a job's log, a page at a time or as a WebSocket stream |
| `GET /v1/backtests/{job_id}/provenance` | what a job ran on, recorded before it ran: its bundle's code hash, every segment holding its bars, its settings and runtime, and their identity |
| `POST /v1/backtests/{job_id}/rerun` | runs a succeeded job again from its provenance and says whether its result came out the same, or where it first did not |

- A server answers whoever reaches it, and the default address takes
  connections from this machine only. Leave it there, or give the server a
  token with `--server-token`, better with `QF_SERVER_TOKEN`: with
  `--job-python`, whoever a server answers can run code on it. With a
  token, a request carries it as `Authorization: Bearer` and a session of
  `/stream` in its hello, a caller without it is answered `401
  unauthorized` whatever it asks, and only `/healthz` needs none
  ([server-access.md](https://github.com/quantforge-rs/quantforge/blob/main/docs/server-access.md)).
  A server without one that listens beyond this machine says so as it
  starts.
- Who a server answers is a port of the library, `AccessPolicy`, asked for
  every request and again with the market and the range wherever a request
  names them: a program built on the crate hands `server::serve` a policy
  of its own, such as one that gives each token its own markets, and no
  route changes.
- Jobs run `--job-concurrency` at a time, half the CPU cores unless set,
  each in a worker process of its own, held to `--job-cpu-secs`,
  `--job-memory-mib` and `--job-wall-secs`; on Linux a worker reaches no
  network, starts no process, signals none but itself, and changes no file
  outside its scratch directory, and reads none but, for a Python worker,
  its interpreter's own files and the system's libraries
  ([worker isolation](https://github.com/quantforge-rs/quantforge/blob/main/docs/worker-isolation.md)).
  On macOS and Windows there is no such sandbox, and a bundle runs as the
  server's user: run only bundles you would run by hand. The
  [threat model](https://github.com/quantforge-rs/quantforge/blob/main/docs/security/remote-execution.md)
  says what each layer stops, what the tests show, and what nothing stops.
- For bundles from people you do not know, `--worker-profile container
  --worker-image <image>` starts each worker in a container of its own
  instead, through Docker or Podman: no network, a read-only root, and the
  job's memory and CPU time held by the container, whatever the worker in
  it enforces. `process` stays the default and needs no engine
  ([deploying a server](https://github.com/quantforge-rs/quantforge/blob/main/docs/server-deployment.md)).
- Without `--job-python` the workers have no runtime, so each job fails as
  it starts, saying so.
- Every job runs on bars of segments its provenance names: those the
  store has packed, and segments packed for the job from the bars no
  segment held yet, so a later correction of the candles never changes
  what a job ran on, and a rerun of it reads the same bars.
- A session of `/stream` agrees on its protocol version in its first two
  frames, and follows each market it subscribes to: the stored bars it
  resumes from, then each bar as it closes, with a notice of every bar that
  does not go. A session that does not read as fast as its bars close is
  told which it lost and closed, to resume in a new one; the server never
  keeps more than 1,024 frames waiting for it.
- The bars that close are those of the markets `--ingest` names, each
  followed from the bar after the last the store holds, over the pages or,
  with `--ingest-transport ws`, the stream of the exchange, on Spot or with
  `--ingest-category` on a futures line. A bar is sent only once the store
  has committed it, so a client that fills a gap from `/v1/candles` finds
  every bar it was ever sent; a market's bars go in the order they opened,
  each once; and an exchange or a store that fails is waited out, and
  nothing is sent of a write that did not land
  ([configuration.md](https://github.com/quantforge-rs/quantforge/blob/main/docs/configuration.md#what-a-server-takes-in)).
  Without `--ingest` a server takes nothing in, and a session is sent what
  it resumes from and nothing after.
- Another instance reads those bars with `--data-source`
  ([below](#-bars-from-another-instance)), through the library's
  [`net::source`](https://github.com/quantforge-rs/quantforge/blob/main/src/net/source/mod.rs),
  a server's bars behind the port the engines read market data through: a
  sync on it catches up over `/v1/candles`, follows a session of `/stream`,
  reads from the history whatever the session did not send, and takes the
  market up again after a server that went away.
- On Ctrl-C or SIGTERM the server finishes the requests in progress, tells
  the sessions of `/stream` that it is going away, stops taking its
  markets in, and fails the jobs that run, so that their clients submit
  them again; a second signal stops it without waiting.

The rustdoc of
[`protocol`](https://github.com/quantforge-rs/quantforge/blob/main/src/protocol/mod.rs)
is the wire specification, for
[history](https://github.com/quantforge-rs/quantforge/blob/main/src/protocol/segments/mod.rs)
and for
[jobs](https://github.com/quantforge-rs/quantforge/blob/main/src/protocol/jobs/mod.rs);
the
[bundle](https://github.com/quantforge-rs/quantforge/blob/main/docs/bundle-spec.md)
and
[result](https://github.com/quantforge-rs/quantforge/blob/main/docs/result-spec.md)
specs cover what a job takes and gives back.

### 📡 Bars from another instance

`--data-source` has `trade run` and `data sync` read a market's bars from
another instance's server, in the exchange's place:

```bash
# the instance that takes the market in
cargo run -- serve run --ingest BTCUSDT:1m

# another one trades on its bars, in dry-run, with a store of its own
cargo run -- --db data/bot.sqlite trade run --symbol BTCUSDT --interval 1m \
  --data-source http://127.0.0.1:9600 \
  --strategy examples/crossover.py --entry crossover.py:Crossover \
  --params fast=20,slow=50

# or mirrors them into its store, following the stream of the server
cargo run -- --db data/mirror.sqlite data sync --symbol BTCUSDT --interval 1m \
  --data-source http://127.0.0.1:9600 --transport ws

# or names the server once per shell, and the token of one that takes a token
export QF_DATA_SOURCE=http://127.0.0.1:9600
export QF_DATA_SOURCE_TOKEN=my-token
```

```text
data_source: http://127.0.0.1:9600/ (QuantForge 0.2.0, protocol v1)
```

- The server is asked for bars, and sent its own token where it takes one
  (`--data-source-token`, a token of its own and never `--remote-token`'s)
  and nothing else: no order, no credential of the exchange's, nothing of
  the run. The store and the
  journal stay the command's own, on SQLite or PostgreSQL whichever the
  server is on.
- A user and a password in the URL, as of a proxy before the server, go
  only over `https` or to this machine: a URL that would send them in clear
  text is refused.
- A run still reads its market's rules from the exchange, and **a live run
  still trades there**, with its own credentials and behind the same gates;
  its preview names the server its bars come from.
- **A server that goes away under a run is waited for.** The run warns,
  asks again after a wait that grows from a second to a minute, and then
  decides on every bar that closed meanwhile, each once. A run on the
  exchange's own bars still fails on a poll that fails.
- A dry run on a server's bars leaves the journal the same run leaves on
  the exchange's own, digit for digit.
- **Nothing checks which of an exchange's systems a server's bars came
  from**: that a server takes in mainnet's bars for a mainnet store is
  yours to see to, and a bound store says so in a warning.

[configuration.md](https://github.com/quantforge-rs/quantforge/blob/main/docs/configuration.md#bars-from-another-instance)
has the details.

### 🛰️ Remote backtests

`--remote` runs a strategy on a server's candles, in the server's Python,
and prints the report a local backtest prints:

```bash
# a file and its class; the manifest is written from --entry and --params
cargo run -- backtest --symbol BTCUSDT --interval 1m \
  --remote http://127.0.0.1:9600 \
  --strategy examples/crossover.py --entry crossover.py:Crossover \
  --params fast=20,slow=50

# a directory with its own quantforge.toml, over one day of the stored bars
cargo run -- backtest --symbol BTCUSDT --interval 1m \
  --remote http://127.0.0.1:9600 --strategy ./my-strategy \
  --start 2026-11-10T00:00:00Z --end 2026-11-10T23:59:00Z

# queue it and leave; ask later, or follow its log to its end
cargo run -- backtest --symbol BTCUSDT --remote http://127.0.0.1:9600 \
  --strategy ./my-strategy --no-wait
cargo run -- backtest jobs status 57917a9825f44d75ad4a2e6329d00ec7 \
  --remote http://127.0.0.1:9600 --follow

# the token of a server started with --server-token goes with every request
export QF_REMOTE_TOKEN=my-token
```

```text
remote: http://127.0.0.1:9600/ (QuantForge 0.2.0, protocol v1)
range: 2026-11-10T00:00:00Z to 2026-11-12T00:00:00Z
bundle: sha256:5ce68ffe9df243c8736d88c68fbdd672051f5361e6fc6e097bb3fa17b5250260 (3584 bytes, stored)
job_id: 57917a9825f44d75ad4a2e6329d00ec7
progress: 56 of 2881 bars
progress: 308 of 2881 bars
…
progress: 2881 of 2881 bars
state: succeeded
strategy: crossover.py:Crossover
final_equity: 9023.052458195077526031947817
total_return_pct: -9.769475418049224739680521830
max_drawdown_pct: 9.938864734276031155165049330
trade_count: 35
trade: entry=1794417480000 @ 74413.34000000 exit=1794420360000 @ 74425.19000000 qty=0.1221191771778627645027697883 gross_pnl=-16.728926566404968650970614
…
```

- The bundle is built and checked here, by the code a server checks it
  with, and uploaded under the code hash computed here. A file, or a
  directory without a `quantforge.toml`, gets a manifest written for the
  server's Python and for this build's engine, so the server runs the
  engine a local run would.
- `--start` and `--end` select the bars a local run over the same store
  would; the server must store the market.
- The job's log prints as it runs. **Ctrl-C stops following and leaves the
  job running**; `backtest jobs status <job id> --remote <url>` reports
  it, and `--follow` follows it again.
- The report is a local run's, line for line.
- A refusal prints the server's own message.

[configuration.md](https://github.com/quantforge-rs/quantforge/blob/main/docs/configuration.md#remote-backtests)
has the details.

### 🔧 Configuration

Every setting is a flag. The global ones, those of `serve run`,
`--remote-token`, `--python`, `--transport`, `--data-source` and
`--data-source-token` also read a `QF_*` variable; a flag wins over its variable, which wins over the
default.

| Flag | Variable | Default |
| --- | --- | --- |
| `--db` | `QF_DB` | `data/market.sqlite` |
| `--storage` | `QF_STORAGE` | `sqlite` |
| `--postgres-url` | `QF_POSTGRES_URL` | none |
| `--exchange` | `QF_EXCHANGE` | `binance`, so far the only one |
| `--base-url` | `QF_BASE_URL` | the exchange's production endpoint |
| `--log-level` | `QF_LOG` | `info` |
| `--api-key` | `QF_API_KEY` | none |
| `--api-secret` | `QF_API_SECRET` | none |

```bash
# a global flag goes before or after the subcommand
cargo run -- --db data/research.sqlite store status
cargo run -- store status --db data/research.sqlite

# or set it once per shell
export QF_DB=data/research.sqlite
cargo run -- store status

# result lines only
cargo run -- --log-level warn data validate --symbol BTCUSDT --interval 1m

# everything, or a filter per target
cargo run -- --log-level debug store status
export QF_LOG=warn,quantforge=debug
```

The
[configuration matrix](https://github.com/quantforge-rs/quantforge/blob/main/docs/configuration.md)
lists every flag with its variable, default and scope, and the settings
renamed from their earlier `--binance-*` and `QF_BINANCE_*` names.

### 🦀 Use it as a library

A strategy of yours is written [in Python](#-python-strategies), and the
command line runs it. The library is for a program that embeds an engine:
it hands the engine candles and something that decides. The API changed
after `0.2.0`, so depend on the repository until the next release:

```toml
[dependencies]
quantforge = { git = "https://github.com/quantforge-rs/quantforge" }
rust_decimal = "1"
```

What decides is behind one trait, as the Python package's strategies are. It
sees closed bars and answers with the position it wants:

```rust
use quantforge::{
    BacktestConfig, BacktestEngine, Candle, ExchangeId, Indicator, Interval, MarketId, Sma,
    Strategy, StrategyContext, StrategyError, Symbol, TargetPosition,
};
use rust_decimal::Decimal;

/// Long while the close is above its moving average, flat while below it.
struct AboveAverage {
    average: Sma,
}

impl Strategy for AboveAverage {
    fn name(&self) -> &str {
        "above_average"
    }

    fn on_bar(
        &mut self,
        _ctx: &StrategyContext,
        bar: &Candle,
    ) -> Result<Option<TargetPosition>, StrategyError> {
        let Some(average) = self.average.update(bar.close) else {
            return Ok(None); // still warming up
        };
        Ok(if bar.close > average {
            Some(TargetPosition::LongAllIn)
        } else if bar.close < average {
            Some(TargetPosition::Flat)
        } else {
            None
        })
    }
}

/// A one-minute bar that opens and closes at `price`.
fn bar(minute: i64, price: i64) -> Candle {
    let price = Decimal::from(price);
    Candle {
        open_time_ms: minute * 60_000,
        close_time_ms: minute * 60_000 + 59_999,
        open: price,
        high: price,
        low: price,
        close: price,
        volume: Decimal::ONE,
        trades: None,
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Prices climb from 100 to 119, then fall back to 100.
    let prices = (100..120).chain((100..120).rev());
    let candles: Vec<Candle> = (0..)
        .zip(prices)
        .map(|(minute, price)| bar(minute, price))
        .collect();

    let market = MarketId::new(ExchangeId::BinanceSpot, Symbol::new("BTCUSDT")?, Interval::M1);
    let engine = BacktestEngine::new(BacktestConfig {
        initial_cash: Decimal::from(10_000),
        fee_bps: Decimal::from(10),
        close_out_at_end: true,
    });
    let mut strategy = AboveAverage { average: Sma::new(5)? };
    let result = engine.run(&market, &candles, &mut strategy)?;

    // A decision fills at the next bar's open: in at 105, out at 117.
    assert_eq!(result.trade_count, 1);
    assert_eq!(result.trades[0].entry_price, Decimal::from(105));
    assert_eq!(result.trades[0].exit_price, Decimal::from(117));
    println!("final equity: {}", result.final_equity);
    Ok(())
}
```

Run one over the candles `data sync` stored:

```rust,no_run
use quantforge::{
    BacktestConfig, BacktestEngine, CandleQuery, CandleStore, ExchangeId, Interval, MarketId,
    SqliteStore, Strategy, Symbol, validate_candles,
};
use rust_decimal::Decimal;

fn over_the_store(strategy: &mut dyn Strategy) -> Result<(), Box<dyn std::error::Error>> {
    let market = MarketId::new(ExchangeId::BinanceSpot, Symbol::new("BTCUSDT")?, Interval::M1);

    let store = SqliteStore::new("data/market.sqlite");
    CandleStore::init(&store)?;
    let candles = store.load_candles(&market, CandleQuery::default())?;

    let report = validate_candles(&market, &candles);
    assert!(report.is_ok(), "{} issue(s) in the series", report.issues.len());

    let engine = BacktestEngine::new(BacktestConfig {
        initial_cash: Decimal::from(10_000),
        fee_bps: Decimal::from(10),
        close_out_at_end: true,
    });
    let result = engine.run(&market, &candles, strategy)?;

    println!("return: {} %", result.total_return_pct);
    println!("max drawdown: {} %", result.max_drawdown_pct);
    for trade in &result.trades {
        println!("{} -> {}: {}", trade.entry_price, trade.exit_price, trade.gross_quote_pnl);
    }
    Ok(())
}
```

Decimals, timestamps and rounding, the way the engines use them:

```rust
use quantforge::{Indicator, Interval, Sma, ms_to_rfc3339, parse_rfc3339_to_ms, round_down_to_step};
use rust_decimal::Decimal;
use std::str::FromStr;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Decimal arithmetic: the average of 0.1, 0.2 and 0.3 is exactly 0.2.
    let mut sma = Sma::new(3)?;
    assert_eq!(sma.update(Decimal::from_str("0.1")?), None);
    assert_eq!(sma.update(Decimal::from_str("0.2")?), None);
    assert_eq!(sma.update(Decimal::from_str("0.3")?), Some(Decimal::from_str("0.2")?));

    // Timestamps are UTC epoch milliseconds.
    let open_ms = parse_rfc3339_to_ms("2026-11-10T00:00:00Z")?;
    assert_eq!(open_ms, 1_794_268_800_000);
    assert_eq!(ms_to_rfc3339(open_ms + Interval::H1.step_ms()), "2026-11-10T01:00:00Z");

    // A quantity is rounded down to the exchange's step, never up.
    let qty = round_down_to_step(Decimal::from_str("0.123456")?, Decimal::from_str("0.001")?);
    assert_eq!(qty, Decimal::from_str("0.123")?);
    Ok(())
}
```

## 🚦 Dry-run and live

`trade run` has two modes, selected with `--mode`.

| | dry-run, the default | live |
| --- | --- | --- |
| Candles | real | real |
| Orders | none: the engine is built without a trading connector | real spot market orders |
| Needs | nothing | `--mode live`, credentials, and a confirmation |

- **Confirmation** is `--yes`, or a typed `yes` at the prompt an interactive
  terminal shows. A script without `--yes` gets a preview and exit status 0.
- **Automation** must pass `--yes`, and should treat output without a
  `run_id:` line as "the bot did not run".
- **Production** endpoints are marked `(PRODUCTION)` in the confirmation and
  in the logs. That guards against operator mistakes; it is not a security
  boundary.
- **Every command that changes something** asks the same way: `trade close`,
  `monitor place-order`, `monitor replace-order`, `monitor cancel-order`,
  `monitor close-position`, `store bind` and `store adopt-run` say what they
  would do and exit 0 without `--yes`.
- **Test on the testnet**, with a database of its own, bound to it.

## 🔐 Credentials

The signed commands need the exchange's API key and secret: every `monitor`
command, `trade close`, `trade run --mode live`, and `store adopt-run` for a
live run. Everything else runs without them.

| Credential | Flag | Environment variable |
| --- | --- | --- |
| API key | `--api-key` | `QF_API_KEY` |
| API secret | `--api-secret` | `QF_API_SECRET` |

Keep each secret in a file only you can read (`chmod 600`) and load it with
command substitution, once per shell:

```bash
export QF_API_KEY="$(cat ~/.config/quantforge/testnet-api-key)"
export QF_API_SECRET="$(cat ~/.config/quantforge/testnet-api-secret)"
export QF_BASE_URL=https://testnet.binance.vision/
```

- **Start on the testnet**: create keys at <https://testnet.binance.vision/>.
- **Both or neither**: a lone or empty value counts as missing, and the
  command stops with an error that names both mechanisms.
- **A flag wins over its variable**, one credential at a time: with both
  variables exported, `--api-secret` replaces only the secret. An empty flag
  never falls back to its variable, so a missing file fails the command
  instead of quietly using another key.
- **Prefer the variables**: arguments show in process listings (`ps`) while
  QuantForge runs, and a secret typed literally lands in your shell history;
  with command substitution, history records only `$(cat ...)`. On an
  interactive terminal QuantForge warns when a credential arrives as a flag.
- **Mind usage errors**: a value that loses its flag is echoed back
  (`unexpected argument '...'`), on screen and in any captured log.

## 🎯 Determinism

- timestamps are UTC epoch milliseconds
- prices and volumes use decimal arithmetic, never floating point
- strategies see only closed bars
- backtests fill a decision at the **next bar's open**
- live trading polls closed bars, follows its account by the exchange's
  stream, and records run state in the selected store

## 🧱 Architecture

One Cargo package, layered as modules, innermost first:

| Module | Holds |
| --- | --- |
| `model` | markets, candles, orders, decimals and timestamps; `model::futures`, the futures contract, with its [risk sizing](https://github.com/quantforge-rs/quantforge/blob/main/docs/risk-sizing.md) |
| `ports` | the connector and storage traits every adapter implements |
| `exchange` | the registry behind `--exchange`, one adapter per exchange (`binance` today), the gateway to a venue's futures, whose candles `data sync --category` reads, and the conformance checks every Spot adapter passes ([feature matrix](https://github.com/quantforge-rs/quantforge/blob/main/docs/exchange-feature-matrix.md)) |
| `storage` | the `sqlite` and `postgres` backends, and the [segment format](https://github.com/quantforge-rs/quantforge/blob/main/docs/segment-spec.md) both pack candles into |
| `sdk` | the `Strategy` trait a Python strategy is run behind, and indicator math |
| `engine` | the drivers: `backtest`, `data_sync` and `live` |
| `automation` | execution on external signals; so far the [policy service](https://github.com/quantforge-rs/quantforge/blob/main/docs/automation-policy.md), the [signal service](https://github.com/quantforge-rs/quantforge/blob/main/docs/signal-payload.md) and the ledger over the [execution store](https://github.com/quantforge-rs/quantforge/blob/main/docs/execution-store.md), which only `monitor replace-order` reaches yet, for a Spot replacement |
| `protocol` | the versioned wire types between instances; it uses nothing else in the crate, so that it can become a crate of its own |
| `server` | what `serve run` hosts: history, the stream's sessions, the job queue and its workers |

The binary adds `cli`, a module tree that mirrors the command tree:
`quantforge monitor cancel-order` lives in `src/cli/monitor/cancel_order.rs`.
The
[architecture overview](https://github.com/quantforge-rs/quantforge/blob/main/docs/architecture.md)
annotates every source file and maps each command to its file.

## 📖 Documentation

[docs.quantforge.rs](https://docs.quantforge.rs) opens on the latest release,
each release keeps a version of its own there, and
[`next`](https://docs.quantforge.rs/next) is what is on `main`. This file
follows `main`, so the table leads to `next`. The API of the library is on
[docs.rs](https://docs.rs/quantforge).

| Topic | Read |
| --- | --- |
| Every command, with its flags | [CLI reference](https://docs.quantforge.rs/next/cli) |
| Every flag, variable and default | [Configuration](https://docs.quantforge.rs/next/configuration) |
| Every command and flag as data, for a program to read | [cli.json](https://github.com/quantforge-rs/quantforge/blob/main/docs/cli.json), [its format](https://docs.quantforge.rs/next/configuration#the-command-line-as-data) |
| Reading these docs with a coding agent | [Coding agents](https://docs.quantforge.rs/next/coding-agents) |
| The source tree, command by command | [Architecture](https://docs.quantforge.rs/next/architecture) |
| Upgrading a database | [Upgrading](https://docs.quantforge.rs/next/upgrading) |
| Moving a store to PostgreSQL | [Storage migration](https://docs.quantforge.rs/next/storage-migration) |
| Where a live run and its exchange differ, and what settles it | [Reconciliation](https://docs.quantforge.rs/next/reconciliation) |
| What a commit survives | [Storage durability](https://docs.quantforge.rs/next/storage-durability) |
| Tables and migrations | [The storage schema](https://docs.quantforge.rs/next/storage-schema) |
| Candle segments | [Segment spec](https://docs.quantforge.rs/next/segment-spec) |
| Strategy bundles and job results | [Bundle spec](https://docs.quantforge.rs/next/bundle-spec), [Result spec](https://docs.quantforge.rs/next/result-spec) |
| What a job's worker may do, and how it runs a Python bundle | [Worker isolation](https://docs.quantforge.rs/next/worker-isolation), [The Python worker](https://docs.quantforge.rs/next/python-worker) |
| Who a server that runs uploaded code is defended against, and what nothing stops | [The threat model](https://docs.quantforge.rs/next/security/remote-execution), [Security policy](https://docs.quantforge.rs/next/security) |
| Exchanges: what each supports, adding one | [Feature matrix](https://docs.quantforge.rs/next/exchange-feature-matrix), [Adding an exchange](https://docs.quantforge.rs/next/adding-an-exchange) |
| Decimals and float64 | [Decimal and float64](https://docs.quantforge.rs/next/decimal-float-policy) |
| The Python package, not released yet: the types it holds, the strategy a class implements, how a backtest is run, a batch of candles as NumPy arrays, candles and results as pandas DataFrames, the reader of the candles a store holds, and the client of a server's backtest jobs | [The package](https://docs.quantforge.rs/next/python-package), [Types](https://docs.quantforge.rs/next/python-types), [NumPy](https://docs.quantforge.rs/next/python-numpy), [pandas](https://docs.quantforge.rs/next/python-pandas), [Candle reader](https://docs.quantforge.rs/next/python-reader), [Client](https://docs.quantforge.rs/next/python-client) |
| The goldens: one frozen backtest a strategy written in Python has to reproduce digit for digit | [The goldens](https://docs.quantforge.rs/next/golden-parity) |
| Futures automation: decisions, sizing, policies, alert payloads, the execution store | [ADR 0002](https://docs.quantforge.rs/next/adr/0002-automation-architecture), [Risk sizing](https://docs.quantforge.rs/next/risk-sizing), [Policies](https://docs.quantforge.rs/next/automation-policy), [Alert payloads](https://docs.quantforge.rs/next/signal-payload), [Execution store](https://docs.quantforge.rs/next/execution-store) |
| Contributing and CI | [Contributing](https://docs.quantforge.rs/next/contributing), [CI](https://docs.quantforge.rs/next/ci) |
| What changed | [Changelog](https://docs.quantforge.rs/next/changelog) |

## ⏫ Upgrading

A database from an earlier release is migrated in place the first time a
newer release opens it, never deleted: candles, journals, IDs, timestamps
and every decimal's exact text stay as they were. Back the file up first,
then follow the
[upgrade guide](https://github.com/quantforge-rs/quantforge/blob/main/docs/upgrading.md),
which also says how `store status` and `store adopt-run` bring a run an
earlier release wrote back under a verified environment and account, and
how a run of the strategy that those releases had built in is closed: no
later release resumes one.

## 🧰 Development

Run the checks CI runs before opening a pull request:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo clippy --all-targets --no-default-features -- -D warnings
cargo test --all-features --locked
cargo test --no-default-features --locked
./scripts/release-check.sh
```

`cargo test` needs no network and no keys: the exchange conformance suite
replays recorded testnet traffic, and a scheduled workflow runs it live
against each testnet.
[CONTRIBUTING.md](https://github.com/quantforge-rs/quantforge/blob/main/CONTRIBUTING.md)
has the rest: the PostgreSQL legs, the
[conformance suite](https://github.com/quantforge-rs/quantforge/blob/main/CONTRIBUTING.md#the-conformance-suite),
the CLI snapshots, and how to add a command or an exchange.

## 🧭 Roadmap

- Bybit, in a release after 0.3, and further exchanges
- richer indicators
- TradingView alerts executed as risk-sized trades in USDT-settled linear
  and coin-settled inverse futures on Binance, with stop losses held by the
  exchange, monitoring, and Telegram notifications
  ([ADR 0002](https://github.com/quantforge-rs/quantforge/blob/main/docs/adr/0002-automation-architecture.md))
- research-oriented parameter sweeps and snapshot reports

## 🙏 Acknowledgements

QuantForge uses [RunsOn](https://runs-on.com) under its free license for
open-source projects: the project's CI is moving to RunsOn's runners in
AWS.

## 📄 License

Licensed under MIT.
