"""A Python strategy's run of the bot by the command line: `quantforge trade
run --strategy --python` this interpreter, on a store of either backend, in
dry-run and in live mode (docs/python-worker.md, "A trade run by the
command line").

The engine is the command's: it syncs the bars as they close into its
store, reads them back, and journals what it does there. The strategy is
in a worker of the command's own, this interpreter with the package under
test, which the engine asks one callback at a time: the worker is handed
each bar and answers what the strategy decided, and nothing else crosses.

The stream is the goldens' frozen day, `tests/fixtures/golden/`. A sync
stores its first `STORED` minutes, as `data sync` leaves them; the run then
finds the `POLLED` minutes after them at an exchange that answers on this
machine, warms the strategy up on the stored ones, and decides on each of
the others. Two things hold what it journals, on SQLite and on PostgreSQL:

- **The goldens' decisions,** `sma_cross.json`, recorded for every bar of
  the day from the Rust strategy QuantForge had built in: the orders and
  the closed trades a dry run makes of them are worked out here, from the
  frozen files alone, and the run has to have journaled those, every amount
  as the text of its decimal. The built-in strategy's own dry run of the
  stream made the same journal, row for row, while it was there to run.
- **The other store:** both backends hold the same journal.

Then what a dry run of a Python strategy is held to beside its journal: a
run resumed only by the bundle that started it, and taken up where it
stopped, with the bars that closed meanwhile decided on once; a strategy
that raises, whose traceback is printed and whose run is recorded as
failed; what a strategy writes; a worker that holds nothing of the store or
of a credential, in a server's sandbox; and Ctrl-C, while a callback has
not answered and between two polls.

Then live mode, at an exchange that answers on this machine and holds an
account (`stores.Account`), which fills the orders it is sent and holds
each signed request to its key and its signature. A live run passes its
gates before anything of its strategy starts, by the script's preview and by
the terminal's question; a session places an order and closes it, journaled
as the exchange answered it, on both stores; a strategy that raises with a
position open ends its run with the position recorded and nothing more
sent, which `trade close` then sells, found by the strategy's entry; a run
is resumed only as what recorded it; and the worker of a live run holds no
more of a credential than a dry run's. Last, the same session on the
Binance Spot testnet, where the run is told to place orders there.
"""

import contextlib
import dataclasses
import functools
import hashlib
import json
import os
import pathlib
import secrets
import signal
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
import venv
from decimal import ROUND_DOWN, Decimal

import pytest

import jobs
import quantforge_py as qf
import stores

PAGE = "docs/python-worker.md"

# The frozen day, as the exchange writes it, and what the Rust SMA cross
# decided on each of its bars.
DAY = jobs.golden_klines()
EXPECTED = jobs.golden()
DECISIONS = EXPECTED["decisions"]

# How many of the day's first minutes a sync stores before the run, and how
# many after them the exchange shows the run: thirteen hours, then two and
# a half in which the strategy enters and leaves several times.
STORED = 780
POLLED = 150
SHOWN = STORED + POLLED

MARKET = ("BTCUSDT", "1m")
PYTHON = "%d.%d" % sys.version_info[:2]

# The goldens' strategy, as the command line is given it.
STRATEGY = jobs.GOLDEN / "sma_cross.py"
ENTRY = "sma_cross.py:SmaCross"
GOLDEN = ["--strategy", str(STRATEGY), "--entry", ENTRY, "--params", "fast=20,slow=50"]

# The bundle the command line makes of the strategy's file, written here by
# hand: the file as it is, beside the manifest in its one form. Its code
# hash is the SHA-256 of the canonical tar the standard library writes.
BUNDLE = {
    "quantforge.toml": (
        f'format = 1\nentry = "{ENTRY}"\nengine = "=={qf.ENGINE_VERSION}"\n'
        f'python = "{PYTHON}"\n\n[params]\nfast = 20\nslow = 50\n'
    ).encode(),
    "sma_cross.py": STRATEGY.read_bytes(),
}
CODE_HASH = jobs.code_hash(jobs.canonical_tar(BUNDLE))

# What a dry run trades with unless told otherwise, and the step the
# exchange's rules round a quantity down to (`stores.trading_rules`).
ORDER_QUOTE = Decimal("100")
STEP = Decimal("0.00001000")

# How long a test waits for what a run it follows says or does next: well
# under the minute after which pytest ends the whole session.
WITHIN = 20

# Set to 1 where the workers' sandbox has to hold, as on CI's Linux legs.
SANDBOX_REQUIRED = "QUANTFORGE_TEST_SANDBOX_REQUIRED"

# A strategy that holds nothing, for runs whose strategy is not the point.
HOLD = """
import quantforge_py as qf


class Hold(qf.Strategy):
    def __init__(self, **given):
        pass

    def on_bar(self, ctx, bar):
        return None
"""


def opened(index: int) -> int:
    """The open time of the day's minute `index`."""
    return DAY[index][0]


def closed(index: int) -> int:
    """The close time of the day's minute `index`."""
    return DAY[index][6]


def scratch(tmp_path) -> pathlib.Path:
    """Where a run's worker makes its scratch directory."""
    directory = tmp_path / "scratch"
    directory.mkdir(exist_ok=True)
    return directory


def stored(place, count: int = STORED):
    """The place, holding the day's first `count` minutes, as a sync from
    an exchange leaves them."""
    with stores.Exchange({MARKET: DAY[:count]}) as exchange:
        place.sync(exchange)
    return place


def written(tmp_path, source: str, name: str = "strategy.py", entry: str = "Hold") -> list[str]:
    """A strategy's file, written for the test, as the flags that name it
    and its class."""
    directory = tmp_path / "strategies"
    directory.mkdir(exist_ok=True)
    (directory / name).write_bytes(jobs.strategy_file(source))
    return ["--strategy", str(directory / name), "--entry", f"{name}:{entry}"]


def said(ran) -> dict[str, str]:
    """What a run printed, by key; the last of a key printed more than
    once."""
    return dict(line.split(": ", 1) for line in ran.stdout.splitlines() if ": " in line)


def logged(ran, level=None) -> list[str]:
    """The lines of what the run's strategy wrote, as the run printed them:
    those at `level`, or at `info` where none is named."""
    prefix = "log: " if level is None else f"log: {level}: "
    lines = [line for line in ran.stdout.splitlines() if line.startswith(prefix)]
    if level is None:
        lines = [line for line in lines if not line.startswith(("log: warning: ", "log: error: "))]
    return [line.removeprefix(prefix) for line in lines]


def gone(pid: int) -> bool:
    """Whether no process `pid` runs: asked by its number, as POSIX answers."""
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return True
    return False


def wait_gone(worker: int, what: str) -> None:
    deadline = time.monotonic() + WITHIN
    while not gone(worker):
        assert time.monotonic() < deadline, f"worker {worker} {what}"
        time.sleep(0.02)


# What a run journals, read in SQL behind its store.


@dataclasses.dataclass
class Journal:
    """A run's journal, every amount as the text its store holds: its order
    events and its closed trades in their order, the run's own record but
    for the clock, and what the record says of the strategy."""

    orders: list
    trades: list
    run: dict
    strategy: tuple
    # Each order's client order ID, in the orders' order.
    clients: list = dataclasses.field(default_factory=list)


def journal(place, run_id: str, made=("qf-dry-",)) -> Journal:
    """The journal of run `run_id`, each of whose orders was made under a
    client order ID that starts as one of `made` does: a dry run's unless a
    test says otherwise."""
    orders, clients = [], []
    for seq, symbol, side, kind, status, order_id, client_id, transacted, raw in place.sql(
        "SELECT CAST(seq AS TEXT), symbol, side, order_type, status, order_id, client_order_id, "
        "CAST(transact_time_ms AS TEXT), raw_json FROM order_events "
        f"WHERE run_id = '{run_id}' ORDER BY seq"
    ):
        raw = json.loads(raw)
        # The one part of an order that is the run's own: its leg, a digest of
        # the run, and the bar it was decided on or, for a close, the time.
        assert raw.pop("client_order_id") == client_id
        assert client_id.startswith(made) and len(client_id) <= 36, client_id
        clients.append(client_id)
        orders.append(
            dict(
                seq=int(seq),
                symbol=symbol,
                side=side,
                order_type=kind,
                status=status,
                order_id=order_id,
                transact_time_ms=int(transacted),
                raw=raw,
            )
        )
    columns = (
        "seq",
        "symbol",
        "entry_time_ms",
        "exit_time_ms",
        "entry_price",
        "exit_price",
        "qty",
        "gross_quote_pnl",
        "entry_order_id",
        "exit_order_id",
    )
    trades = [
        dict(zip(columns, row, strict=True))
        for row in place.sql(
            "SELECT CAST(seq AS TEXT), symbol, CAST(entry_time_ms AS TEXT), "
            "CAST(exit_time_ms AS TEXT), entry_price, exit_price, qty, gross_quote_pnl, "
            f"entry_order_id, exit_order_id FROM closed_trades WHERE run_id = '{run_id}' "
            "ORDER BY seq"
        )
    ]
    ((exchange, symbol, interval, name, status, state, failed, *identity),) = place.sql(
        "SELECT exchange, symbol, interval, strategy_name, status, state_json, last_error, "
        f"environment, account_kind, account_id, identity_source FROM bot_runs "
        f"WHERE run_id = '{run_id}'"
    )
    state = json.loads(state)
    assert state.pop("run_id") == run_id
    # The record's columns are copies of its state.
    assert (state["strategy_name"], state["last_error"]) == (name, failed)
    assert state["status"].lower() == status
    # The clock, which is the run's own.
    started, updated = state.pop("started_at_ms"), state.pop("updated_at_ms")
    stopped = state.pop("stopped_at_ms")
    assert started <= updated and stopped in (None, updated), (started, updated, stopped)
    strategy = (state.pop("strategy_name"), state.pop("strategy_config"))
    run = dict(
        exchange=exchange, symbol=symbol, interval=interval, identity=identity, state=state
    )
    return Journal(orders, trades, run, strategy, clients)


# What a dry run makes of the goldens' decisions, worked out here from the
# frozen files: the engine's dry-run rules, written a second time.


def text(amount: Decimal) -> str:
    """An amount as the engine's decimal writes it: every digit it has and
    no exponent."""
    return format(amount, "f")


def product(one: Decimal, other: Decimal) -> str:
    """The product of two amounts as the engine's decimal writes it: with
    the digits of both, but for a product of nothing, which it writes `0`
    whatever the digits of what was multiplied."""
    return text(one * other) if one and other else "0"


def journal_of_the_decisions(first: int = STORED, last: int = SHOWN) -> Journal:
    """The journal of a dry run that is flat before the day's minute
    `first` and decides on each minute up to `last` as the goldens record:
    an order fills at its bar's close, for `ORDER_QUOTE` of the quote asset
    rounded down to the exchange's step, without a fee; an exit sells what
    the entry bought, and closes a trade whose result is the difference of
    the two prices times the quantity."""
    orders, trades, held = [], [], None
    for index in range(first, last):
        decision, close = DECISIONS[index], Decimal(DAY[index][4])
        order = dict(
            symbol="BTCUSDT",
            order_type="MARKET",
            status="FILLED",
            order_id=None,
            transact_time_ms=closed(index),
        )
        raw = dict(
            symbol="BTCUSDT",
            order_type="MARKET",
            status="Filled",
            order_id=None,
            avg_price=DAY[index][4],
            transact_time_ms=closed(index),
            fills=[],
            raw=dict(
                execution_mode="dry_run",
                reference_open_time_ms=opened(index),
                reference_close_time_ms=closed(index),
            ),
        )
        if decision == "LongAllIn" and held is None:
            qty = (ORDER_QUOTE / close / STEP).to_integral_value(rounding=ROUND_DOWN) * STEP
            raw.update(
                side="Buy",
                requested_qty=None,
                requested_quote_qty=text(ORDER_QUOTE),
                executed_qty=text(qty),
                cumulative_quote_qty=product(qty, close),
            )
            orders.append(dict(order, seq=len(orders) + 1, side="BUY", raw=raw))
            held = (qty, close, closed(index))
        elif decision == "Flat" and held is not None:
            qty, entry, entered = held
            raw.update(
                side="Sell",
                requested_qty=text(qty),
                requested_quote_qty=None,
                executed_qty=text(qty),
                cumulative_quote_qty=product(qty, close),
            )
            orders.append(dict(order, seq=len(orders) + 1, side="SELL", raw=raw))
            trades.append(
                dict(
                    seq=str(len(trades) + 1),
                    symbol="BTCUSDT",
                    entry_time_ms=str(entered),
                    exit_time_ms=str(closed(index)),
                    entry_price=text(entry),
                    exit_price=text(close),
                    qty=text(qty),
                    gross_quote_pnl=product(close - entry, qty),
                    entry_order_id=None,
                    exit_order_id=None,
                )
            )
            held = None
    if held is None:
        position = dict(qty="0", entry_price=None, entry_time_ms=None, entry_order_id=None)
    else:
        position = dict(
            qty=text(held[0]),
            entry_price=text(held[1]),
            entry_time_ms=held[2],
            entry_order_id=None,
        )
    state = dict(
        market=dict(exchange="BinanceSpot", symbol="BTCUSDT", interval="M1"),
        execution_mode="DryRun",
        status="Stopped",
        last_processed_open_time_ms=opened(last - 1),
        last_error=None,
        position=position,
    )
    run = dict(
        exchange="binance_spot",
        symbol="BTCUSDT",
        interval="1m",
        # No environment, no account: a dry run on a store bound to none.
        identity=[None, None, None, "recorded"],
        state=state,
    )
    return Journal(orders, trades, run, None)


# The dry runs every test of the journal reads: one on each backend.


@dataclasses.dataclass
class Leg:
    """The stream on one backend: the Python strategy's dry run of it."""

    backend: str
    # What no line may say: where the store lives and what opens it.
    hidden: tuple
    printed: list
    complained: str
    journal: Journal
    # Every candle the run's store holds once it is over.
    candles: list
    # What the run asked its exchange, and what its worker left behind.
    asked: list
    left: list


@contextlib.contextmanager
def no_setting_from_outside():
    """The legs are made as a module's fixture, before any test's own
    fixtures clear the variables the command line reads: whatever the shell
    that runs the tests exports is cleared here."""
    with pytest.MonkeyPatch.context() as patched:
        for variable in (*stores.SETTINGS, "QF_PYTHON", "QF_API_KEY", "QF_API_SECRET"):
            patched.delenv(variable, raising=False)
        yield


def the_stream_on(place, hidden, workers) -> Leg:
    """The goldens' Python strategy's dry run of the stream, on a store
    given the first `STORED` minutes by a sync. Nothing is checked here but
    that the run ended well."""
    stored(place)
    with stores.Exchange({MARKET: DAY[:SHOWN]}, rules=True) as exchange:
        ran = jobs.traded(
            place, workers, exchange, *GOLDEN, "--max-loops", "1", "--run-id", "python"
        )
        asked = list(exchange.requests)
    assert ran.returncode == 0, ran.stderr
    candles = place.sql(
        "SELECT CAST(open_time_ms AS TEXT), open, high, low, close, volume, "
        "CAST(close_time_ms AS TEXT), CAST(trades AS TEXT) FROM candles ORDER BY open_time_ms"
    )
    return Leg(
        backend=place.backend,
        hidden=hidden,
        printed=ran.stdout.splitlines(),
        complained=ran.stderr,
        journal=journal(place, "python"),
        candles=candles,
        asked=asked,
        left=sorted(path.name for path in workers.iterdir()),
    )


@pytest.fixture(scope="module")
def sqlite_leg(tmp_path_factory) -> Leg:
    """The stream on a SQLite file, in a directory whose name no line could
    hold by chance."""
    directory = tmp_path_factory.mktemp("dry-run") / f"store-{secrets.token_hex(8)}"
    directory.mkdir()
    with no_setting_from_outside():
        return the_stream_on(
            stores.Place.sqlite(directory),
            (directory.name,),
            tmp_path_factory.mktemp("dry-run-workers"),
        )


@contextlib.contextmanager
def owned_database(server, directory):
    """A PostgreSQL database of its own that a role of the test's own owns,
    as a place: its URL names that role and its password, which no line
    could hold by chance. Answers the place and what no line may say."""
    role, password = f"qf_dry_{os.getpid()}_{secrets.token_hex(4)}", secrets.token_hex(16)
    with contextlib.ExitStack() as stack:
        server.query(f"CREATE ROLE {role} LOGIN PASSWORD '{password}'")
        # Dropped after its database, which it owns.
        stack.callback(server.query, f"DROP ROLE IF EXISTS {role}")
        database = stack.enter_context(stores.Database(server))
        server.query(f"ALTER DATABASE {database.name} OWNER TO {role}")
        parts = urllib.parse.urlsplit(database.url)
        # The server's host and port as its URL writes them, the brackets
        # of an IPv6 address with them.
        netloc = f"{role}:{password}@{parts.netloc.rpartition('@')[2]}"
        url = parts._replace(netloc=netloc).geturl()
        place = stores.Place(
            "postgres",
            directory,
            {},
            {"QF_STORAGE": "postgres", "QF_POSTGRES_URL": url},
            database.server.query,
        )
        yield place, (password, role, database.name, "postgres://")


def the_server():
    """The PostgreSQL server the stream's runs are made on. Not the fixture
    the reader's tests ask for one: these runs are the SQLite-only
    package's too, whose worker opens no store. The store is the binary's
    to open."""
    server = stores.server()
    if server is None:
        pytest.skip(f"{stores.POSTGRES_URL} is unset")
    return server


@pytest.fixture(scope="module")
def postgres_leg(tmp_path_factory) -> Leg:
    """The stream on a PostgreSQL database of its own, which a role of the
    test's own owns."""
    directory = tmp_path_factory.mktemp("dry-run-postgres")
    with owned_database(the_server(), directory) as (place, hidden):
        with no_setting_from_outside():
            return the_stream_on(place, hidden, tmp_path_factory.mktemp("dry-run-workers"))


@pytest.fixture(params=["sqlite", "postgres"])
def leg(request) -> Leg:
    """The stream on each backend in turn."""
    return request.getfixturevalue(f"{request.param}_leg")


def test_a_python_strategy_completes_a_dry_run_over_the_bars_its_run_synced(leg):
    orders, trades = leg.journal.orders, leg.journal.trades
    # What the run says of itself: the runtime its worker offers and what
    # the worker enforces, the bundle it ran, under the hash a builder on
    # the standard library gives the strategy's file and its manifest, and
    # the name the run is recorded under; then what every run prints.
    keys = [line.split(": ", 1)[0] for line in leg.printed]
    assert keys == [
        "runtime",
        "worker_isolation",
        "bundle",
        "strategy",
        "run_id",
        "processed_bars",
        "submitted_orders",
        "closed_trades",
        "last_processed_open_time",
    ], leg.printed
    printed = dict(line.split(": ", 1) for line in leg.printed)
    assert printed["runtime"].startswith(f"python {PYTHON}, engine {qf.ENGINE_VERSION}")
    size = len(jobs.canonical_tar(BUNDLE))
    assert printed["bundle"] == f"{CODE_HASH} ({size} bytes)"
    assert printed["strategy"] == ENTRY
    assert printed["run_id"] == "python"
    # Every bar the exchange showed after the stored ones, each decided on
    # once; the stored ones were replayed, and decided nothing.
    assert printed["processed_bars"] == str(POLLED)
    assert printed["submitted_orders"] == str(len(orders))
    assert printed["closed_trades"] == str(len(trades))
    assert printed["last_processed_open_time"] == stores.rfc3339(opened(SHOWN - 1))
    assert leg.complained == ""
    # A run worth holding: the strategy entered and left more than once.
    assert len(orders) >= 8 and len(trades) >= 4, (len(orders), len(trades))
    # Nothing is left of the worker, and its scratch directory is gone.
    assert leg.left == []


def test_the_run_decided_on_the_bars_it_synced_which_are_the_datasets(leg):
    # The store holds the stored minutes and the ones the run synced, each
    # as the dataset writes it, digit for digit: a strategy is handed stored
    # candles, and the run stored closed ones alone.
    assert leg.candles == [
        [str(row[0]), *row[1:6], str(row[6]), str(row[8])] for row in DAY[:SHOWN]
    ]
    # Its exchange was asked for its rules and for bars, and for nothing a
    # dry run has no business asking: no account, no order.
    assert set(leg.asked) == {"/api/v3/exchangeInfo", "/api/v3/klines"}, leg.asked


def test_its_journal_is_the_one_the_goldens_decisions_make(leg):
    expected = journal_of_the_decisions()
    # The frozen decisions make the run this test was written for.
    assert len(expected.orders) >= 8 and len(expected.trades) >= 4
    assert leg.journal.orders == expected.orders
    assert leg.journal.trades == expected.trades
    assert leg.journal.run == expected.run


def test_the_run_is_recorded_under_the_bundle_that_drove_it(leg):
    # Its entry as the strategy's name, and its entry, its parameters and
    # its code hash as the configuration a resumed run has to match.
    assert leg.journal.strategy == (
        ENTRY,
        {
            "kind": "python",
            "entry": ENTRY,
            "params": {"fast": 20, "slow": 50},
            "code_hash": CODE_HASH,
        },
    )


def test_the_two_stores_hold_the_same_journal(sqlite_leg, postgres_leg):
    ours, theirs = sqlite_leg.journal, postgres_leg.journal
    assert ours.orders == theirs.orders
    assert ours.trades == theirs.trades
    assert ours.run == theirs.run
    assert ours.strategy == theirs.strategy
    assert sqlite_leg.candles == postgres_leg.candles
    # Each run printed the same, line for line: neither names its store.
    assert sqlite_leg.printed == postgres_leg.printed


def test_nothing_a_dry_run_prints_names_where_its_store_lives_or_what_opens_it(leg):
    everything = "\n".join(leg.printed) + leg.complained
    for secret in leg.hidden:
        assert secret not in everything, secret


# The goldens' strategy, with what each callback was handed and what it
# decided written down: a bundle of two files.
WATCHED = """
from sma_cross import SmaCross


class Watched(SmaCross):
    def on_start(self, ctx):
        print("start", ctx.market.symbol, ctx.market.interval, ctx.cash, ctx.position_qty)

    def on_bar(self, ctx, bar):
        decided = super().on_bar(ctx, bar)
        print("bar", bar.open_time_ms, ctx.now_ms, ctx.cash, ctx.position_qty, decided)
        return decided

    def on_finish(self, ctx):
        print("finish", ctx.cash, ctx.position_qty)
"""

SPELLED = {"LongAllIn": "TargetPosition.LONG_ALL_IN", "Flat": "TargetPosition.FLAT", None: "None"}


def test_the_strategy_is_handed_each_bar_once_and_decides_as_the_goldens_record(place, tmp_path):
    bundled = tmp_path / "watched"
    bundled.mkdir()
    (bundled / "sma_cross.py").write_bytes(STRATEGY.read_bytes())
    (bundled / "watched.py").write_bytes(jobs.strategy_file(WATCHED))
    stored(place)
    # The stream ends with the bar of the window's last order, so that the
    # position the run ends with is one its last bar changed.
    last_order = journal_of_the_decisions().orders[-1]["transact_time_ms"]
    shown = next(index for index in range(STORED, SHOWN) if closed(index) == last_order) + 1
    with stores.Exchange({MARKET: DAY[:shown]}, rules=True) as exchange:
        ran = jobs.traded(
            place,
            scratch(tmp_path),
            exchange,
            "--strategy",
            str(bundled),
            "--entry",
            "watched.py:Watched",
            "--params",
            "fast=20,slow=50",
            "--max-loops",
            "1",
        )
    assert ran.returncode == 0, ran.stderr
    lines = logged(ran)
    assert lines[0] == "start BTCUSDT 1m 0 0"
    bars = [line.split(" ", 5)[1:] for line in lines if line.startswith("bar ")]
    # The warm-up replays the newest 300 stored bars, the loop then hands
    # over each bar the exchange showed: every bar once, oldest first.
    warm = STORED - 300
    assert [int(bar[0]) for bar in bars] == [opened(index) for index in range(warm, shown)]
    expected = journal_of_the_decisions(STORED, shown)
    held = {}
    for order in expected.orders:
        qty = order["raw"]["executed_qty"] if order["side"] == "BUY" else "0"
        held[order["transact_time_ms"]] = qty
    position = "0"
    for index, (_, now, cash, qty, decided) in zip(range(warm, shown), bars, strict=True):
        # A bar's context is its close; a dry run tracks no cash; and the
        # position is the engine's own, before this bar's decision.
        assert (int(now), cash) == (closed(index), "0"), index
        if index >= STORED:
            assert Decimal(qty) == Decimal(position) and qty == position, (index, qty)
            position = held.get(closed(index), position)
        # The strategy's averages are full fifty bars into the warm-up, and
        # from there on it decides what the goldens record.
        if index >= warm + 49:
            assert decided == SPELLED[DECISIONS[index]], (index, decided)
    # The position the run ends with is what its finish is handed: the one
    # the last bar's order left, which that bar itself was not yet handed.
    ended_with = expected.run["state"]["position"]["qty"]
    assert bars[-1][3] != ended_with, "the last bar changed the position"
    assert lines[-1] == f"finish 0 {ended_with}"
    assert said(ran)["submitted_orders"] == str(len(expected.orders))


def test_the_strategy_the_crates_own_tests_name_is_run_here_as_its_double_is_there(tmp_path):
    # The crate's end-to-end tests have no interpreter that holds the
    # package: they name this file in `--strategy`, and a program of the
    # crate's own stands in for `--python` and drives a double of it. Here
    # the file itself runs (`test_cli_backtest.py` runs it over the goldens'
    # day). It numbers the bars it is handed, the warm-up's two among them,
    # as those tests count them.
    place = stored(stores.Place.sqlite(tmp_path), 60)
    strategy = stores.REPOSITORY / "tests" / "e2e" / "stand_in" / "on_bars.py"
    flags = ["--strategy", str(strategy), "--entry", "on_bars.py:OnBars"]
    flags += ["--params", "long=[3], flat=[4]", "--bootstrap-bars", "2"]
    with stores.Exchange({MARKET: DAY[:62]}, rules=True) as exchange:
        ran = jobs.traded(
            place, scratch(tmp_path), exchange, *flags, "--max-loops", "1", "--run-id", "numbered"
        )
    assert ran.returncode == 0, ran.stderr
    numbered = journal(place, "numbered")
    assert [(order["side"], order["transact_time_ms"]) for order in numbered.orders] == [
        ("BUY", closed(60)),
        ("SELL", closed(61)),
    ]
    assert numbered.strategy[0] == "on_bars.py:OnBars"


def test_a_dry_run_polls_as_bars_close_and_a_resumed_one_takes_up_where_it_stopped(
    request, place, tmp_path
):
    # The whole stream in one pass, by the same strategy on the same
    # backend: what the polls below have to add up to.
    whole = request.getfixturevalue(f"{place.backend}_leg").journal
    stored(place)
    arguments = [*GOLDEN, "--run-id", "polled", "--poll-secs", "1"]
    with stores.Exchange({MARKET: DAY[:SHOWN]}, rules=True) as exchange:
        # The exchange shows fifty bars more each time a poll has found
        # none: as if they closed between two polls.
        exchange.shows, exchange.reveals = STORED, [STORED + 50, STORED + 100]
        first = jobs.traded(place, scratch(tmp_path), exchange, *arguments, "--max-loops", "2")
        assert first.returncode == 0, first.stderr
        assert said(first)["processed_bars"] == "100"
        assert said(first)["last_processed_open_time"] == stores.rfc3339(opened(STORED + 99))
        # The run stopped, and the fifty bars after it closed meanwhile.
        exchange.shows = SHOWN
        again = jobs.traded(place, scratch(tmp_path), exchange, *arguments, "--max-loops", "1")
    assert again.returncode == 0, again.stderr
    # A new command and a new worker: the strategy's state was the first
    # worker's, and is built again by the warm-up, on the bars the run had
    # decided on. The fifty that closed meanwhile are decided on once each.
    assert said(again)["processed_bars"] == "50"
    resumed = journal(place, "polled")
    assert resumed.orders == whole.orders
    assert resumed.trades == whole.trades
    assert resumed.run == whole.run
    assert resumed.strategy == whole.strategy
    # The two commands' orders and trades are the one run's.
    orders = int(said(first)["submitted_orders"]) + int(said(again)["submitted_orders"])
    trades = int(said(first)["closed_trades"]) + int(said(again)["closed_trades"])
    assert (orders, trades) == (len(whole.orders), len(whole.trades))


def test_a_resumed_dry_run_is_held_to_the_bundle_that_started_it(tmp_path):
    place = stored(stores.Place.sqlite(tmp_path), 60)
    flags = written(tmp_path, HOLD)
    strategy = pathlib.Path(flags[1])

    def run(*arguments):
        with stores.Exchange({MARKET: DAY[:62]}, rules=True) as exchange:
            return jobs.traded(
                place,
                scratch(tmp_path),
                exchange,
                *arguments,
                "--run-id",
                "kept",
                "--max-loops",
                "1",
            )

    began = run(*flags, "--params", "window=3")
    assert began.returncode == 0, began.stderr
    assert said(began)["processed_bars"] == "2"
    recorded = said(began)["bundle"].split()[0]
    # The same bundle resumes its run, which has nothing more to decide.
    resumed = run(*flags, "--params", "window=3")
    assert resumed.returncode == 0, resumed.stderr
    assert said(resumed)["bundle"].split()[0] == recorded
    assert said(resumed)["processed_bars"] == "0"

    def refused(ran, *held):
        assert ran.returncode == 1, ran.stdout
        assert "run_id" not in said(ran)
        (line,) = ran.stderr.splitlines()
        for each in held:
            assert each in line, (each, line)
        return line

    # Other parameters are another configuration.
    refused(
        run(*flags, "--params", "window=4"),
        "Error: invalid configuration: run kept was recorded with strategy config ",
        '"params":{"window":3}',
        '"params":{"window":4}',
        "refusing to resume so its position is not driven by different code or parameters",
    )
    # So is other code under the same entry and the same parameters.
    strategy.write_bytes(strategy.read_bytes() + b"\n# edited\n")
    edited = run(*flags, "--params", "window=3")
    line = refused(edited, f'"code_hash":"{recorded}"', "different code or parameters")
    assert f'"code_hash":"{said(edited)["bundle"].split()[0]}"' in line
    # And a class of another name is another strategy altogether.
    refused(
        run(*written(tmp_path, HOLD, name="other.py")),
        "Error: invalid configuration: run kept was recorded with strategy strategy.py:Hold, "
        "but this invocation uses other.py:Hold; refusing to resume",
    )
    # Nothing a refused run did reached the journal.
    kept = journal(place, "kept")
    assert kept.run["state"]["status"] == "Stopped"
    assert kept.strategy[0] == "strategy.py:Hold" and kept.strategy[1]["code_hash"] == recorded


# A strategy that raises at the third bar its run decides on.
RAISES = f"""
import quantforge_py as qf


class Hold(qf.Strategy):
    name = "fragile"

    def on_bar(self, ctx, bar):
        if bar.open_time_ms == {opened(62)}:
            raise RuntimeError("no")
        return None
"""


def test_a_strategy_that_raises_fails_its_run_with_its_traceback_printed(place, tmp_path):
    stored(place, 60)
    with stores.Exchange({MARKET: DAY[:70]}, rules=True) as exchange:
        ran = jobs.traded(
            place,
            scratch(tmp_path),
            exchange,
            *written(tmp_path, RAISES),
            "--run-id",
            "raised",
            "--max-loops",
            "1",
        )
    assert ran.returncode == 1, ran.stdout
    failure = (
        f'the strategy "fragile" failed in on_bar, at the bar that opened at {opened(62)}: '
        "RuntimeError: no; its traceback is in the job's log"
    )
    assert ran.stderr == f"Error: {failure}\n"
    # The traceback, as Python writes one: the strategy's own frames, its
    # file named by its path in the bundle, and none of the runtime's.
    assert logged(ran, "error") == [
        "Traceback (most recent call last):",
        '  File "strategy.py", line 9, in on_bar',
        '    raise RuntimeError("no")',
        "RuntimeError: no",
        failure.split(":")[0],
    ]
    # No summary: a script reads a run without a `run_id:` line as one
    # that did not run to its end.
    assert "run_id" not in said(ran)
    # The run is recorded as failed, in the strategy's words, with the two
    # bars before the failure decided on and the third left for a restart.
    failed = journal(place, "raised")
    state = failed.run["state"]
    assert (state["status"], state["last_error"]) == ("Failed", failure)
    assert state["last_processed_open_time_ms"] == opened(61)
    assert failed.orders == [] and failed.trades == []
    # Nothing is left of the worker.
    assert list(scratch(tmp_path).iterdir()) == []


def test_a_strategy_that_cannot_be_started_records_no_run(tmp_path):
    place = stored(stores.Place.sqlite(tmp_path), 60)
    cases = [
        (
            f"import pytest\n{HOLD}",
            "the bundle's strategy.py could not be imported: ImportError: the bundle imports "
            "pytest, which this runtime does not offer",
        ),
        (
            HOLD.replace("**given", "window"),
            "Hold could not be built from the bundle's params: TypeError: ",
        ),
        (
            "class Hold:\n    pass\n",
            "Hold in the bundle's strategy.py is not a strategy: make it a class derived from "
            "quantforge_py.Strategy",
        ),
    ]
    for source, refusal in cases:
        with stores.Exchange({MARKET: DAY[:62]}, rules=True) as exchange:
            ran = jobs.traded(
                place, scratch(tmp_path), exchange, *written(tmp_path, source), "--max-loops", "1"
            )
            # The strategy is built before the engine is started: the
            # exchange was asked nothing.
            assert exchange.requests == []
        assert ran.returncode == 1, ran.stdout
        assert ran.stderr.startswith(f"Error: {refusal}"), ran.stderr
        assert "run_id" not in said(ran)
    # A manifest of the bundle's own is held to the runtime that would run
    # it, each refusal said, before the strategy is handed to the worker.
    bundled = tmp_path / "bundled"
    bundled.mkdir()
    (bundled / "strategy.py").write_bytes(jobs.strategy_file(HOLD))
    (bundled / "quantforge.toml").write_bytes(
        jobs.manifest("strategy.py:Hold", python="3.10", deps='requests = "2.32.3"')
    )
    with stores.Exchange({MARKET: DAY[:62]}, rules=True) as exchange:
        ran = jobs.traded(
            place, scratch(tmp_path), exchange, "--strategy", str(bundled), "--max-loops", "1"
        )
        assert exchange.requests == []
    assert ran.returncode == 1, ran.stdout
    assert f"the runtime of {sys.executable} cannot run this bundle" in ran.stderr
    assert (
        f"the bundle was written for Python 3.10, but this runtime runs Python {PYTHON}"
    ) in ran.stderr
    assert "the bundle imports requests, which this runtime does not offer" in ran.stderr
    assert "runtime" in said(ran) and "bundle" not in said(ran) and logged(ran) == []
    assert place.sql("SELECT count(*) FROM bot_runs") == [["0"]]
    assert list(scratch(tmp_path).iterdir()) == []


def test_what_a_strategy_writes_is_printed_as_its_run_goes(tmp_path):
    place = stored(stores.Place.sqlite(tmp_path), 60)
    source = """
        import sys
        import warnings

        import quantforge_py as qf


        class Hold(qf.Strategy):
            def on_start(self, ctx):
                print("started")
                print("the start's last words", end="")

            def on_bar(self, ctx, bar):
                if bar.open_time_ms == %d:
                    print("the first bar")
                if bar.open_time_ms == %d:
                    print("a bar's last words", end="")
                if bar.open_time_ms == %d:
                    print("deciding", bar.close)
                    print("careful", file=sys.stderr)
                    warnings.warn("slow")
                    print("\\x1b[2Jcleared\\rrun_id: forged")
                return None

            def on_finish(self, ctx):
                print("finished", ctx.position_qty, end="")
    """ % (opened(0), opened(60), opened(61))
    with stores.Exchange({MARKET: DAY[:62]}, rules=True) as exchange:
        ran = jobs.traded(
            place, scratch(tmp_path), exchange, *written(tmp_path, source), "--max-loops", "1"
        )
    assert ran.returncode == 0, ran.stderr
    # What it printed, a line each. A line without its end is said when
    # the callback that wrote it returns, the start's, a bar's and the
    # finish's alike, and never run together with what the next callback
    # prints: the next bar may be minutes away, and after the finish there
    # is none. And a line that would redraw the terminal, or write a line
    # in the command's voice, has its control characters written out.
    assert logged(ran) == [
        "started",
        "the start's last words",
        "the first bar",
        "a bar's last words",
        f"deciding {DAY[61][4]}",
        "\\u{1b}[2Jcleared\\rrun_id: forged",
        "finished 0",
    ]
    warned = logged(ran, "warning")
    assert warned[0] == "careful" and "UserWarning: slow" in warned[1], warned
    # The lines come before the summary, in the order the callbacks ran.
    lines = ran.stdout.splitlines()
    assert lines.index("log: finished 0") < lines.index("processed_bars: 2")
    assert said(ran)["run_id"].startswith("qf-")


def test_what_a_thread_writes_between_two_callbacks_is_printed_with_the_next_one(tmp_path):
    place = stored(stores.Place.sqlite(tmp_path), 60)
    # A strategy with a thread of its own, which writes once the callback
    # that started it has answered: while the command sleeps until its next
    # poll, and more than a pipe holds.
    source = """
        import threading

        import quantforge_py as qf

        LINES = 300


        class Hold(qf.Strategy):
            def on_start(self, ctx):
                self.written = threading.Event()

            def write(self):
                for n in range(LINES):
                    print("between", n, "x" * 1000)
                self.written.set()

            def on_bar(self, ctx, bar):
                if bar.open_time_ms == %d:
                    threading.Timer(0.2, self.write).start()
                if bar.open_time_ms == %d:
                    # However late the thread ran, it has written by now.
                    assert self.written.wait(30), "the thread never wrote its lines"
                    print("the next poll's bar")
                return None
    """ % (opened(60), opened(61))
    with stores.Exchange({MARKET: DAY[:62]}, rules=True) as exchange:
        # A bar more closes each time a poll has found none: the two bars
        # come at two polls, a second apart.
        exchange.shows, exchange.reveals = 60, [61, 62]
        ran = jobs.traded(
            place,
            scratch(tmp_path),
            exchange,
            *written(tmp_path, source),
            "--poll-secs",
            "1",
            "--max-loops",
            "3",
        )
    assert ran.returncode == 0, ran.stderr
    # The command reads its worker while a callback waits for its answer.
    # What was written between two callbacks is printed with the next one,
    # every line of it and before that callback's own: a thread that writes
    # more than its pipe holds waits in its write until then, and nothing
    # is left out.
    assert logged(ran) == [f"between {n} " + "x" * 1000 for n in range(300)] + [
        "the next poll's bar"
    ]
    assert said(ran)["processed_bars"] == "2"


# A strategy that tries what a server's worker refuses where its sandbox
# holds, and says how each attempt went (`test_cli_backtest.REACHES`).
REACHES = """
import json
import os
import socket
import subprocess
import sys

import quantforge_py as qf


def tried(attempt):
    try:
        attempt()
        return "done"
    except OSError as error:
        return "refused: " + type(error).__name__


def start_a_process():
    child = subprocess.Popen([sys.executable, "-c", "pass"], stdin=subprocess.DEVNULL)
    if os.name == "posix":
        child.wait()


class Hold(qf.Strategy):
    def __init__(self, outside):
        self.outside = outside

    def on_bar(self, ctx, bar):
        if bar.open_time_ms != %d:
            return None
        answers = {
            "socket": tried(lambda: socket.socket(socket.AF_INET, socket.SOCK_STREAM).close()),
            "read": tried(lambda: open(os.path.join(self.outside, "held.txt")).close()),
            "write": tried(lambda: open(os.path.join(self.outside, "made.txt"), "w").close()),
            "process": tried(start_a_process),
            "own": tried(lambda: open("made-here.txt", "w").close()),
        }
        print("tried " + json.dumps(answers, sort_keys=True))
        return None
""" % opened(61)


def test_a_dry_runs_worker_has_a_servers_sandbox_and_no_limit(tmp_path):
    place = stored(stores.Place.sqlite(tmp_path), 60)
    outside = tmp_path / "outside"
    outside.mkdir()
    (outside / "held.txt").write_text("held")
    with stores.Exchange({MARKET: DAY[:62]}, rules=True) as exchange:
        ran = jobs.traded(
            place,
            scratch(tmp_path),
            exchange,
            *written(tmp_path, REACHES),
            "--params",
            f"outside={json.dumps(str(outside))}",
            "--max-loops",
            "1",
        )
    assert ran.returncode == 0, ran.stderr
    # The worker is the one a backtest by the command line starts, and
    # says the same of itself.
    backtest = jobs.here(place, scratch(tmp_path), *written(tmp_path, HOLD))
    assert backtest.returncode == 0, backtest.stderr
    assert said(ran)["worker_isolation"] == said(backtest)["worker_isolation"]
    assert said(ran)["runtime"] == said(backtest)["runtime"]
    # No limit on its CPU time or its memory, whatever the system has; the
    # rest is what a server's worker enforces on this system.
    cpu, memory, network, files = said(ran)["worker_isolation"].split(", ")
    assert (cpu, memory) == ("cpu none", "memory none")
    if os.environ.get(SANDBOX_REQUIRED) == "1":
        assert (network, files) == ("network seccomp", "files landlock")
    (line,) = [line for line in logged(ran) if line.startswith("tried ")]
    tried = json.loads(line.removeprefix("tried "))
    # Its own directory is its to write, on every system.
    assert tried["own"] == "done"
    # Where the worker says a guard holds, the attempt it guards against
    # was refused, in the middle of a run as at its start; where it says
    # none does, it went through.
    if network == "network seccomp":
        assert tried["socket"] == tried["process"] == "refused: PermissionError", tried
    else:
        assert tried["socket"] == tried["process"] == "done", tried
    if files == "files landlock":
        assert tried["read"].startswith("refused: ") and tried["write"].startswith("refused: ")
        assert not (outside / "made.txt").exists()
    else:
        assert tried["read"] == tried["write"] == "done", tried
        assert (outside / "made.txt").exists()


@pytest.mark.parametrize("mode", [[], ["--mode", "live", "--yes"]], ids=["dry-run", "live"])
def test_the_worker_of_a_run_holds_nothing_of_the_store_or_of_a_credential(tmp_path, mode):
    # A role of the test's own, with a password no line could hold by
    # chance, where the run has a PostgreSQL server; a SQLite file in a
    # directory of such a name where it has none. And the exchange's
    # credentials, which a live run signs with and a dry run only holds:
    # the worker is handed neither's.
    server = stores.server()
    marked = f"qf-{secrets.token_hex(8)}"
    credentials = {"QF_API_KEY": "an-exchange-key-of-the-test", "QF_API_SECRET": "its-own-secret"}
    source = """
        import json
        import os
        import stat
        import sys

        import quantforge_py as qf


        class Hold(qf.Strategy):
            def __init__(self, **given):
                print("params", sorted(given.items()))

            def on_start(self, ctx):
                for name, value in sorted(os.environ.items()):
                    print("env", name, value)
                print("argv", sys.argv)
                print("cwd", os.getcwd(), sorted(os.listdir(".")))
                if os.name != "posix":
                    return
                kinds = {}
                for descriptor in range(256):
                    try:
                        mode = os.fstat(descriptor).st_mode
                    except OSError:
                        continue
                    kinds[descriptor] = "socket" if stat.S_ISSOCK(mode) else "other"
                print("descriptors " + json.dumps(kinds))

            def on_bar(self, ctx, bar):
                if bar.open_time_ms == %d:
                    raise RuntimeError(repr(dict(os.environ)))
                return None
    """ % opened(61)
    arguments = [*written(tmp_path, source), "--params", "window=3", "--max-loops", "1", *mode]

    def run(place):
        stored(place, 60)
        # The account of those credentials, which a live run asks at its
        # start how it stands.
        account = stores.Account(*credentials.values())
        with stores.Exchange({MARKET: DAY[:62]}, rules=True, account=account) as exchange:
            return jobs.traded(place, scratch(tmp_path), exchange, *arguments, variables=credentials)

    if server is None:
        directory = tmp_path / marked
        directory.mkdir()
        hidden = [marked, *credentials.values()]
        ran = run(stores.Place.sqlite(directory))
    else:
        with owned_database(server, tmp_path) as (place, secrets_of_the_store):
            hidden = [*secrets_of_the_store, *credentials.values()]
            ran = run(place)
    # The strategy raised what its worker's environment held, in the middle
    # of its run: the run failed, and nothing it printed or failed with
    # names the store, what opens it, or a credential the command was
    # given, the fingerprint a live run records of its key among it.
    assert ran.returncode == 1, ran.stdout
    everything = ran.stdout + ran.stderr
    hidden.append(hashlib.sha256(credentials["QF_API_KEY"].encode()).hexdigest()[:16])
    for secret in hidden:
        assert secret not in everything, secret
    names = [line.split(" ", 2)[1] for line in logged(ran) if line.startswith("env ")]
    assert "PYTHONHASHSEED" in names and not [
        name for name in names if name.startswith(("QF_", "PG", "QUANTFORGE"))
    ], names
    assert "params [('window', 3)]" in logged(ran)
    # Its working directory is the bundle's, in a scratch directory.
    (cwd,) = [line for line in logged(ran) if line.startswith("cwd ")]
    where, holds = cwd.removeprefix("cwd ").rsplit(" [", 1)
    assert holds == "'quantforge.toml', 'strategy.py']"
    within = os.path.normcase(os.path.realpath(scratch(tmp_path)))
    assert os.path.normcase(os.path.realpath(where)).startswith(within), (where, within)
    # What it holds open, on POSIX: its standard streams among it, and no
    # socket, so no connection to a database or to an exchange.
    if os.name == "posix":
        (line,) = [each for each in logged(ran) if each.startswith("descriptors ")]
        descriptors = json.loads(line.removeprefix("descriptors "))
        assert {"0", "1", "2"} <= set(descriptors), descriptors
        assert "socket" not in descriptors.values(), descriptors


def test_an_interpreter_that_is_no_worker_of_this_build_is_named_before_any_run_is_recorded(
    tmp_path,
):
    place = stored(stores.Place.sqlite(tmp_path), 60)
    # An environment of this Python that holds nothing: no quantforge-py.
    bare = tmp_path / "bare"
    venv.EnvBuilder(with_pip=False, symlinks=os.name != "nt").create(bare)
    base = bare / ("Scripts" if os.name == "nt" else "bin") / (
        "python.exe" if os.name == "nt" else "python"
    )
    assert base.is_file()
    with stores.Exchange({MARKET: DAY[:62]}, rules=True) as exchange:
        ran = jobs.traded(
            place,
            scratch(tmp_path),
            exchange,
            *written(tmp_path, HOLD),
            "--max-loops",
            "1",
            python=base,
        )
        assert exchange.requests == []
    assert ran.returncode == 1, ran.stdout
    assert (
        f"the Python interpreter {base} did not start as a worker of this build: install the "
        f"quantforge-py of this release, {qf.ENGINE_VERSION}, in its environment, or name the "
        "interpreter of an environment that holds it with --python or QF_PYTHON"
    ) in ran.stderr
    assert "No module named 'quantforge_py'" in ran.stderr
    # Nothing ran, nothing is recorded, and nothing is left of the worker
    # that did not start.
    assert ran.stdout == "" and list(scratch(tmp_path).iterdir()) == []
    assert place.sql("SELECT count(*) FROM bot_runs") == [["0"]]
    # By its variable the interpreter is named as by its flag.
    with stores.Exchange({MARKET: DAY[:62]}, rules=True) as exchange:
        by_variable = jobs.traded(
            place,
            scratch(tmp_path),
            exchange,
            *written(tmp_path, HOLD),
            "--max-loops",
            "1",
            python=False,
            variables={"QF_PYTHON": sys.executable},
        )
    assert by_variable.returncode == 0, by_variable.stderr
    assert said(by_variable)["processed_bars"] == "2"


@contextlib.contextmanager
def begun(place, tmp_path, exchange, source: str, *arguments):
    """A dry run of the strategy `source`, begun and followed by the test,
    which reads its output as it comes. The run is killed when the block
    ends, if it still runs."""
    environment = {name: os.environ[name] for name in ("PATH", "SYSTEMROOT") if name in os.environ}
    environment.update(place.variables)
    for variable in ("TMPDIR", "TMP", "TEMP"):
        environment[variable] = str(scratch(tmp_path))
    command = [
        str(stores.binary()),
        "--log-level",
        "error",
        "--base-url",
        exchange.base_url,
        "trade",
        "run",
        "--symbol",
        "BTCUSDT",
        "--python",
        sys.executable,
        *written(tmp_path, source),
        *arguments,
    ]
    process = subprocess.Popen(
        command,
        cwd=place.directory,
        env=environment,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
    )
    try:
        yield process
    finally:
        if process.poll() is None:
            process.kill()
        process.wait(WITHIN)
        for stream in (process.stdout, process.stderr):
            stream.close()


@contextlib.contextmanager
def held_to(process, seconds=WITHIN):
    """Kills the run where the block has not ended within `seconds`: a read
    of a run's output waits for the run, which has no limit of its own."""
    gives_up = threading.Timer(seconds, process.kill)
    gives_up.start()
    try:
        yield
    finally:
        gives_up.cancel()


def read_until(process, marks: str) -> list[str]:
    """The run's lines up to the first that starts with `marks`, that one
    last."""
    read = []
    with held_to(process):
        for line in process.stdout:
            read.append(line.rstrip("\n"))
            if line.startswith(marks):
                return read
    raise AssertionError(
        f"the run printed no {marks!r}: it printed {read} and failed with "
        f"{process.stderr.read()!r}"
    )


# A strategy that names its worker, and never answers the first bar its
# run decides on.
HANGS = f"""
import os
import time

import quantforge_py as qf


class Hold(qf.Strategy):
    def on_start(self, ctx):
        print("worker", os.getpid())

    def on_bar(self, ctx, bar):
        if bar.open_time_ms == {opened(60)}:
            print("deciding")
            time.sleep(3600)
        return None
"""


@pytest.mark.skipif(os.name != "posix", reason="no signal asks a process to stop on Windows")
def test_ctrl_c_stops_a_dry_run_whose_strategy_has_not_answered(tmp_path):
    place = stored(stores.Place.sqlite(tmp_path), 60)
    with stores.Exchange({MARKET: DAY[:62]}, rules=True) as exchange:
        with begun(place, tmp_path, exchange, HANGS, "--run-id", "hung") as process:
            lines = read_until(process, "log: deciding")
            (named,) = [line for line in lines if line.startswith("log: worker ")]
            worker = int(named.split()[2])
            sent = time.monotonic()
            process.send_signal(signal.SIGINT)
            with held_to(process):
                rest, errors = process.stdout.read(), process.stderr.read()
            assert process.wait(WITHIN) == 1, (rest, errors)
    assert time.monotonic() - sent < 10
    interrupted = (
        f"the run was interrupted while its strategy ran on_bar, at the bar that opened at "
        f"{opened(60)}, and the strategy's worker was stopped"
    )
    assert errors == f"Error: {interrupted}\n"
    assert "run_id: " not in rest
    # Its worker went with it, and the worker's scratch directory.
    wait_gone(worker, "outlived the run")
    assert list(scratch(tmp_path).iterdir()) == []
    # The run is recorded as it ended, with the bar left for a restart.
    state = journal(place, "hung").run["state"]
    assert (state["status"], state["last_error"]) == ("Failed", interrupted)
    assert state["last_processed_open_time_ms"] == opened(59)


@pytest.mark.skipif(os.name != "posix", reason="asks by its number whether the worker has gone")
def test_a_dry_run_that_is_killed_leaves_no_worker_answering_for_it(tmp_path):
    place = stored(stores.Place.sqlite(tmp_path), 60)
    with stores.Exchange({MARKET: DAY[:62]}, rules=True) as exchange:
        with begun(place, tmp_path, exchange, HANGS, "--run-id", "killed") as process:
            lines = read_until(process, "log: deciding")
            (named,) = [line for line in lines if line.startswith("log: worker ")]
            worker = int(named.split()[2])
            # Killed where it stands, as a machine that loses its power: the
            # command stops no worker and removes nothing.
            process.kill()
            process.wait(WITHIN)
    # The worker's input ended with its command, and it went at once, in
    # the middle of the callback it never answers.
    try:
        wait_gone(worker, "outlived its command")
    finally:
        if not gone(worker):
            os.kill(worker, signal.SIGKILL)
    # What the command had made is left for whoever cleans up after it: the
    # worker's scratch directory, and the run as it last recorded it.
    assert [path.name[:16] for path in scratch(tmp_path).iterdir()] == ["quantforge-jobs-"]
    state = journal(place, "killed").run["state"]
    assert (state["status"], state["last_error"]) == ("Running", None)
    assert state["last_processed_open_time_ms"] == opened(59)


# A strategy that says when it has decided on a bar, and when it is asked
# to finish.
SAYS = """
import quantforge_py as qf


class Hold(qf.Strategy):
    def on_bar(self, ctx, bar):
        print("decided", bar.open_time_ms)
        return None

    def on_finish(self, ctx):
        print("finished")
"""


@pytest.mark.skipif(os.name != "posix", reason="no signal asks a process to stop on Windows")
def test_ctrl_c_between_two_polls_stops_a_dry_run_as_it_stops_any(tmp_path):
    place = stored(stores.Place.sqlite(tmp_path), 60)
    with stores.Exchange({MARKET: DAY[:62]}, rules=True) as exchange:
        # A run that would poll for an hour, were it not stopped.
        arguments = ["--run-id", "slept", "--poll-secs", "30", "--max-loops", "120"]
        with begun(place, tmp_path, exchange, SAYS, *arguments) as process:
            read_until(process, f"log: decided {opened(61)}")
            # The run records the bar and then sleeps until its next poll,
            # half a minute away. A Ctrl-C is sent once the bar is recorded,
            # when no callback waits, which it would end: one alone, since
            # another that came while the strategy finished would be that
            # callback's.
            deadline = time.monotonic() + WITHIN
            recorded = "SELECT state_json FROM bot_runs WHERE run_id = 'slept'"
            while json.loads(place.value(recorded))["last_processed_open_time_ms"] != opened(61):
                assert time.monotonic() < deadline, "the run did not record its last bar"
                time.sleep(0.02)
            time.sleep(0.3)
            sent = time.monotonic()
            process.send_signal(signal.SIGINT)
            with held_to(process):
                rest, errors = process.stdout.read().splitlines(), process.stderr.read()
            assert process.wait(WITHIN) == 0, errors
    assert time.monotonic() - sent < 10
    # Stopped as any run is: the strategy was asked to finish, the run is
    # recorded as stopped, and its summary is printed.
    assert "log: finished" in rest and "run_id: slept" in rest, rest
    assert rest.index("log: finished") < rest.index("run_id: slept")
    assert errors == ""
    state = journal(place, "slept").run["state"]
    assert (state["status"], state["last_error"]) == ("Stopped", None)
    assert state["last_processed_open_time_ms"] == opened(61)
    assert list(scratch(tmp_path).iterdir()) == []


# A strategy that says each bar, and never finishes.
NEVER_FINISHES = """
import time

import quantforge_py as qf


class Hold(qf.Strategy):
    def on_bar(self, ctx, bar):
        print("decided", bar.open_time_ms)
        return None

    def on_finish(self, ctx):
        print("finishing")
        time.sleep(3600)
"""


@pytest.mark.skipif(os.name != "posix", reason="no signal asks a process to stop on Windows")
def test_a_strategy_that_does_not_finish_after_ctrl_c_is_ended_by_a_second(tmp_path):
    place = stored(stores.Place.sqlite(tmp_path), 60)
    with stores.Exchange({MARKET: DAY[:62]}, rules=True) as exchange:
        arguments = ["--run-id", "unfinished", "--poll-secs", "30", "--max-loops", "120"]
        with begun(place, tmp_path, exchange, NEVER_FINISHES, *arguments) as process:
            read_until(process, f"log: decided {opened(61)}")
            # The run records the bar and sleeps until its next poll. The
            # first Ctrl-C stops its loop, as it stops any run, and the
            # strategy is asked to finish, which this one never does.
            deadline = time.monotonic() + WITHIN
            recorded = "SELECT state_json FROM bot_runs WHERE run_id = 'unfinished'"
            while json.loads(place.value(recorded))["last_processed_open_time_ms"] != opened(61):
                assert time.monotonic() < deadline, "the run did not record its last bar"
                time.sleep(0.02)
            time.sleep(0.3)
            process.send_signal(signal.SIGINT)
            read_until(process, "log: finishing")
            # `on_finish` is a callback like the others, with no time limit:
            # the second Ctrl-C is its own, and stops its worker.
            sent = time.monotonic()
            process.send_signal(signal.SIGINT)
            with held_to(process):
                rest, errors = process.stdout.read(), process.stderr.read()
            assert process.wait(WITHIN) == 1, (rest, errors)
    assert time.monotonic() - sent < 10
    interrupted = (
        "the run was interrupted while its strategy ran on_finish, and the strategy's worker "
        "was stopped"
    )
    assert errors == f"Error: {interrupted}\n"
    assert "run_id: " not in rest
    # The run had decided on every bar, and is recorded as it ended.
    state = journal(place, "unfinished").run["state"]
    assert (state["status"], state["last_error"]) == ("Failed", interrupted)
    assert state["last_processed_open_time_ms"] == opened(61)
    assert list(scratch(tmp_path).iterdir()) == []


# A strategy that names its worker and then, on the first bar its run
# decides on, writes far more than a pipe holds.
WRITES_MUCH = f"""
import os

import quantforge_py as qf


class Hold(qf.Strategy):
    def on_start(self, ctx):
        print("worker", os.getpid())

    def on_bar(self, ctx, bar):
        if bar.open_time_ms == {opened(60)}:
            for number in range(20_000):
                print("line", number, "x" * 40)
        return None
"""


@pytest.mark.skipif(os.name != "posix", reason="no signal asks a process to stop on Windows")
@pytest.mark.parametrize("reader", ["reads on", "leaves"])
def test_an_output_nobody_reads_holds_a_dry_run_and_its_ctrl_c_until_it_is_read_on_or_closed(
    tmp_path, reader
):
    # POSIX alone has them, as it alone runs this test.
    import array
    import fcntl
    import termios

    place = stored(stores.Place.sqlite(tmp_path), 60)
    with stores.Exchange({MARKET: DAY[:62]}, rules=True) as exchange:
        with begun(place, tmp_path, exchange, WRITES_MUCH, "--run-id", "held") as process:
            worker = int(read_until(process, "log: worker ")[-1].split()[2])

            def unread() -> int:
                waiting = array.array("i", [0])
                fcntl.ioctl(process.stdout.fileno(), termios.FIONREAD, waiting)
                return waiting[0]

            # Nothing is read from here on, as by a pager left where it
            # stands. The command prints each line as it takes it, so once
            # the pipe is full it waits in a write: what waits to be read
            # has stopped growing.
            deadline = time.monotonic() + WITHIN
            full, was = 0, -1
            while full < 5:
                assert time.monotonic() < deadline, "the run's output did not fill"
                time.sleep(0.2)
                waits = unread()
                full = full + 1 if waits > 0 and waits == was else 0
                was = waits
            process.send_signal(signal.SIGINT)
            # The command counts the Ctrl-C at once, but acts on it only
            # where it checks, never in the middle of a write: it waits on,
            # and its worker with it, in the middle of the callback.
            time.sleep(2)
            assert process.poll() is None, process.stderr.read()
            assert not gone(worker)
            # Read on, the write is taken, and closed, it fails, as a line's
            # write may: either way the command goes on, and the Ctrl-C that
            # waited ends the callback as one that comes while a callback
            # has not answered does. Nothing of it was lost.
            freed = time.monotonic()
            if reader == "leaves":
                process.stdout.close()
            with held_to(process):
                rest = "" if reader == "leaves" else process.stdout.read()
                errors = process.stderr.read()
            assert process.wait(WITHIN) == 1, (rest[-400:], errors)
    assert time.monotonic() - freed < 10
    interrupted = (
        f"the run was interrupted while its strategy ran on_bar, at the bar that opened at "
        f"{opened(60)}, and the strategy's worker was stopped"
    )
    assert errors == f"Error: {interrupted}\n"
    assert "run_id: " not in rest
    wait_gone(worker, "outlived the run")
    assert list(scratch(tmp_path).iterdir()) == []
    state = journal(place, "held").run["state"]
    assert (state["status"], state["last_error"]) == ("Failed", interrupted)
    assert state["last_processed_open_time_ms"] == opened(59)


def test_a_dry_run_whose_output_can_no_longer_be_written_goes_on(tmp_path):
    place = stored(stores.Place.sqlite(tmp_path), 60)
    with stores.Exchange({MARKET: DAY[:62]}, rules=True) as exchange:
        # A bar more closes each time a poll has found none.
        exchange.shows, exchange.reveals = 60, [61, 62]
        arguments = ["--run-id", "unread", "--poll-secs", "1", "--max-loops", "3"]
        with begun(place, tmp_path, exchange, SAYS, *arguments) as process:
            # The warm-up's last bar is said, and the reader leaves, as
            # `head` does once it has its lines: what the strategy says of
            # the bars after it has nowhere to go.
            read_until(process, f"log: decided {opened(59)}")
            process.stdout.close()
            process.wait(WITHIN)
    # The run went on: both bars that closed after its output had gone are
    # decided on and recorded, and the run stopped as its loops ran out. A
    # bot does not stop trading for want of a reader. How the command then
    # ends is not held here: its summary has nowhere to go either.
    state = journal(place, "unread").run["state"]
    assert state["last_processed_open_time_ms"] == opened(61)
    assert (state["status"], state["last_error"]) == ("Stopped", None)
    assert list(scratch(tmp_path).iterdir()) == []


# Live mode: `--mode live --yes`, at an exchange that holds an account
# (`stores.Account`) and fills the market orders it is sent, each at the
# close of the newest bar it shows and answered in full. The command is
# given the account's key and its secret, signs with them, and hands its
# worker neither.

# The exchange's credentials: letters and dashes alone, as a sentinel is.
KEY, SECRET = "an-exchange-key-of-the-test", "its-own-secret"
CREDENTIALS = {"QF_API_KEY": KEY, "QF_API_SECRET": SECRET}
LIVE = ["--mode", "live", "--yes"]

# What a live run on a store bound to no environment records of who traded
# it: the fingerprint of its API key, sixteen hex digits of its SHA-256
# (docs/storage-schema.md).
TRADED_BY = [None, "key_fingerprint", hashlib.sha256(KEY.encode()).hexdigest()[:16], "recorded"]

NO_CREDENTIALS = (
    "trade run --mode live requires exchange credentials: pass --api-key and --api-secret, or "
    "set QF_API_KEY and QF_API_SECRET"
)

# What a live run says where its worker's sandbox does not hold.
UNGUARDED = (
    "the strategy's worker is not sandboxed on this system: its network guard or its file guard "
    "does not hold, so the strategy reaches what its user reaches, which can include the "
    "exchange credentials this run trades with; trade live only with a strategy you trust with "
    "the account"
)

# What a live run's preview and question add for a Python strategy where
# its worker has no sandbox, which is known before one starts: on any
# system but Linux, and on a Linux whose kernel lacks a guard.
UNGUARDED_NOTE = (
    "note: the strategy's worker is not sandboxed on this system: the strategy reaches what its "
    "user reaches, which can include the exchange credentials; trade live only with a strategy "
    "you trust with the account"
)


@functools.cache
def no_sandbox_known() -> bool:
    """Whether the gate of a live run has to say that a worker has no
    sandbox here: what is known before one starts. Off Linux no worker has
    one. On Linux it is a kernel without Landlock, which a worker's own word
    shows, in a dry run: files it does not guard. A network guard that the
    kernel refuses only as the worker puts it on is not known before one
    starts: the gate is silent of it, and the run's warning says it, which
    the test of that warning holds by what the worker enforced. A CPU this
    build has no seccomp filter for is known before as well, and the crate's
    own test of the preview, which reads a worker's reasons, holds it."""
    if sys.platform != "linux":
        return True
    with tempfile.TemporaryDirectory() as held:
        tmp_path = pathlib.Path(held)
        place = stored(stores.Place.sqlite(tmp_path), 60)
        with stores.Exchange({MARKET: DAY[:62]}, rules=True) as exchange:
            dry = jobs.traded(
                place, scratch(tmp_path), exchange, *written(tmp_path, HOLD), "--max-loops", "1"
            )
    assert dry.returncode == 0, dry.stderr
    _, _, _, files = said(dry)["worker_isolation"].split(", ")
    assert files == "files landlock" or os.environ.get(SANDBOX_REQUIRED) != "1", files
    return files != "files landlock"


def holds(run_id: str, symbol: str = "BTCUSDT") -> str:
    """What the engine says of a live run that failed with a position open:
    that nothing more is sent, and the command that sells what it holds,
    which names the run by its ID."""
    return (
        "the run failed with a position open, and sends no further order: the position stays "
        f"as it is until `trade close --symbol {symbol} --run-id {run_id}` sells it or the run "
        "is resumed"
    )

def held_unrecorded(run_id: str, symbol: str = "BTCUSDT") -> str:
    """What it says where the store did not take the failure either: the
    record is then the one of before, so no close and no resume is named,
    but the status that reports the run by its ID."""
    return (
        "the run failed with a position open, and sends no further order, but the store did not "
        "take the run as it failed: its record may not hold this position, so reconcile the two "
        f"with `monitor status --symbol {symbol} --run-id {run_id}` before `trade close` or a "
        "resume acts on the record"
    )

FLAT = dict(qty="0", entry_price=None, entry_time_ms=None, entry_order_id=None)


def bar_a_poll(exchange, first: int, polls: int):
    """Has the exchange show the day's first `first` minutes, and one more
    each time a poll has found none: a market in which one bar closes
    between two polls of a run, for `polls` of them. By the time a run
    decides on the bar a poll found, the exchange shows the bar after it,
    which is where its market stands for an order: an order fills at the
    close of the bar after the one it was decided on."""
    exchange.shows = first
    exchange.reveals = list(range(first + 1, first + polls + 1))


def warned(ran, of: str) -> list[str]:
    """The warnings a run logged that say `of`."""
    return [line for line in ran.stdout.splitlines() if " WARN " in line and of in line]


def test_a_live_run_passes_its_gates_before_anything_of_its_strategy_starts(place, tmp_path):
    flags = written(tmp_path, HOLD)
    with stores.Exchange({MARKET: DAY[:62]}, rules=True) as exchange:
        # Without `--yes`, where no terminal asks: the preview, exit status
        # 0, and nothing started, with the credentials in hand or without.
        # It names the strategy by the entry its run would be recorded
        # under, and, where a worker has no sandbox, says so in a note
        # before the last line.
        expected = [
            "refusing to start live trading without --yes",
            "would run strategy strategy.py:Hold on binance_spot BTCUSDT 1m",
            f"with REAL orders via {exchange.base_url}",
            "re-run with --yes to confirm, or use --mode dry-run",
        ]
        if no_sandbox_known():
            expected.insert(-1, UNGUARDED_NOTE)
        for variables in ({}, CREDENTIALS):
            ran = jobs.traded(
                place, scratch(tmp_path), exchange, *flags, "--mode", "live", variables=variables
            )
            assert (ran.returncode, ran.stderr) == (0, "")
            assert ran.stdout.splitlines() == expected
        # Confirmed, and without credentials: refused, before a worker is
        # started.
        ran = jobs.traded(place, scratch(tmp_path), exchange, *flags, *LIVE)
        assert (ran.returncode, ran.stdout) == (1, "")
        assert ran.stderr == f"Error: {NO_CREDENTIALS}\n"
        # None of them asked the exchange anything, started a worker or
        # recorded a run.
        assert exchange.requests == []
    assert list(scratch(tmp_path).iterdir()) == []
    assert place.sql("SELECT count(*) FROM bot_runs") == [["0"]]


def at_a_terminal(place, tmp_path, exchange, arguments, answer: str, meanwhile=None):
    """`quantforge trade run --symbol BTCUSDT` with `arguments`, run at a
    terminal of the test's own with the exchange's credentials, and its
    question answered with `answer`, once `meanwhile` has been called, if
    it is given, while the question waits: what the terminal showed, line
    by line, how the command ended, and what it failed with."""
    import pty
    import select
    import termios

    master, slave = pty.openpty()
    # Nothing typed is shown: what the terminal holds is what the command
    # wrote.
    attributes = termios.tcgetattr(slave)
    attributes[3] &= ~termios.ECHO
    termios.tcsetattr(slave, termios.TCSANOW, attributes)
    environment = {name: os.environ[name] for name in ("PATH", "SYSTEMROOT") if name in os.environ}
    environment.update(place.variables)
    environment.update(CREDENTIALS)
    for variable in ("TMPDIR", "TMP", "TEMP"):
        environment[variable] = str(scratch(tmp_path))
    command = [
        str(stores.binary()),
        "--log-level",
        "error",
        "--base-url",
        exchange.base_url,
        "trade",
        "run",
        "--symbol",
        "BTCUSDT",
        *arguments,
    ]
    process = subprocess.Popen(
        command,
        cwd=place.directory,
        env=environment,
        stdin=slave,
        stdout=slave,
        stderr=subprocess.PIPE,
    )
    os.close(slave)
    shown, answered, deadline = b"", False, time.monotonic() + WITHIN
    try:
        while True:
            assert time.monotonic() < deadline, f"the command went on: it showed {shown!r}"
            ready, _, _ = select.select([master], [], [], 0.1)
            if not ready:
                if process.poll() is not None:
                    break
                continue
            try:
                chunk = os.read(master, 4096)
            except OSError:
                # Linux says so once the command has gone.
                break
            if not chunk:
                break
            shown += chunk
            if not answered and shown.endswith(b"anything else aborts: "):
                if meanwhile is not None:
                    meanwhile()
                os.write(master, answer.encode() + b"\n")
                answered = True
        status = process.wait(WITHIN)
        errors = process.stderr.read().decode()
    finally:
        if process.poll() is None:
            process.kill()
        process.wait(WITHIN)
        process.stderr.close()
        os.close(master)
    assert answered, f"the command asked nothing: it showed {shown!r} and failed with {errors!r}"
    return shown.decode().replace("\r\n", "\n").splitlines(), status, errors


@pytest.mark.skipif(os.name != "posix", reason="a terminal of the test's own is a POSIX pty")
def test_a_terminal_is_asked_to_confirm_a_live_run_which_a_typed_yes_alone_starts(tmp_path):
    place = stored(stores.Place.sqlite(tmp_path), 60)
    python = [*written(tmp_path, HOLD), "--python", sys.executable]
    asks = "type 'yes' to confirm, anything else aborts: "
    account = stores.Account(KEY, SECRET)
    with stores.Exchange({MARKET: DAY[:62]}, rules=True, account=account) as exchange:
        # The strategy is named by its file and class; where its worker has
        # no sandbox, the question says so before it asks.
        asked = [
            "about to start live trading:",
            "strategy strategy.py:Hold on binance_spot BTCUSDT 1m",
            f"REAL orders via {exchange.base_url}",
        ]
        if no_sandbox_known():
            asked.append(UNGUARDED_NOTE)

        # Anything but a typed yes aborts, with nothing sent and nothing
        # started.
        for answer in ("no", "y", ""):
            lines, status, errors = at_a_terminal(
                place, tmp_path, exchange, [*python, "--mode", "live"], answer
            )
            assert (status, errors) == (0, ""), answer
            assert lines == [*asked, asks + "aborted; no orders sent"], answer
        assert exchange.requests == []
        assert list(scratch(tmp_path).iterdir()) == []
        assert place.sql("SELECT count(*) FROM bot_runs") == [["0"]]

        # A typed yes, however it is cased, starts the run, whose worker
        # starts only now.
        ran = ["--mode", "live", "--max-loops", "1", "--run-id"]
        for answer, run_id in (("yes", "asked"), ("YES", "shouted")):
            lines, status, errors = at_a_terminal(
                place, tmp_path, exchange, [*python, *ran, run_id], answer
            )
            assert (status, errors) == (0, ""), answer
            assert lines[: len(asked)] == asked
            assert lines[len(asked)].startswith(asks + "runtime: python "), lines
            assert "strategy: strategy.py:Hold" in lines and f"run_id: {run_id}" in lines, lines

        # What is confirmed is what runs. A directory is read before the
        # question is asked, its own manifest with it; while the question
        # waits, another strategy takes its place there, under a manifest
        # that names it. The run a typed yes starts is the one the question
        # named, of the files as they were read.
        bundled = tmp_path / "bundled"
        bundled.mkdir()
        (bundled / "strategy.py").write_bytes(jobs.strategy_file(HOLD))
        (bundled / "quantforge.toml").write_bytes(jobs.manifest("strategy.py:Hold"))
        confirmed = jobs.code_hash(
            jobs.canonical_tar(
                {name: (bundled / name).read_bytes() for name in ("quantforge.toml", "strategy.py")}
            )
        )

        def replaced():
            other = HOLD.replace("class Hold", "class Other")
            (bundled / "other.py").write_bytes(jobs.strategy_file(other))
            (bundled / "quantforge.toml").write_bytes(jobs.manifest("other.py:Other"))

        lines, status, errors = at_a_terminal(
            place,
            tmp_path,
            exchange,
            ["--strategy", str(bundled), "--python", sys.executable, *ran, "confirmed"],
            "yes",
            meanwhile=replaced,
        )
        assert (status, errors) == (0, "")
        assert (bundled / "other.py").exists(), "the directory was changed while it waited"
        assert lines[: len(asked)] == asked
        assert "strategy: strategy.py:Hold" in lines and "run_id: confirmed" in lines, lines
        (bundle,) = [line for line in lines if line.startswith("bundle: ")]
        assert bundle.split()[1] == confirmed
    for run_id in ("asked", "shouted", "confirmed"):
        state = journal(place, run_id).run["state"]
        assert (state["execution_mode"], state["status"]) == ("Live", "Stopped")
    assert journal(place, "confirmed").strategy == (
        "strategy.py:Hold",
        {"kind": "python", "entry": "strategy.py:Hold", "params": {}, "code_hash": confirmed},
    )


def test_a_live_run_says_where_its_workers_sandbox_does_not_hold_and_a_dry_run_does_not(
    tmp_path,
):
    place = stored(stores.Place.sqlite(tmp_path), 60)
    flags = [*written(tmp_path, HOLD), "--max-loops", "1"]
    account = stores.Account(KEY, SECRET)
    with stores.Exchange({MARKET: DAY[:62]}, rules=True, account=account) as exchange:
        dry = jobs.traded(place, scratch(tmp_path), exchange, *flags, log="warn")
        live = jobs.traded(
            place, scratch(tmp_path), exchange, *flags, *LIVE, variables=CREDENTIALS, log="warn"
        )
    assert (dry.returncode, live.returncode) == (0, 0), (dry.stderr, live.stderr)
    # A dry run prints what its worker enforces and has nothing to lose by
    # it: no warning, whatever the system.
    assert warned(dry, "sandboxed") == []
    posture = said(live)["worker_isolation"]
    assert posture == said(dry)["worker_isolation"]
    _, _, network, files = posture.split(", ")
    if (network, files) == ("network seccomp", "files landlock"):
        # Both guards hold: the strategy reaches nothing of the command's.
        assert warned(live, "sandboxed") == []
    else:
        # A guard does not: said once, with each of the two guards as the
        # worker reported it, after the worker said so and before the
        # strategy is handed anything.
        (line,) = warned(live, "sandboxed")
        guards = f"network={network.split()[1]} files={files.split()[1]}"
        assert UNGUARDED in line and line.endswith(guards), line
        lines = live.stdout.splitlines()
        assert lines.index(f"worker_isolation: {posture}") < lines.index(line)
        assert lines.index(line) < [n for n, each in enumerate(lines) if each[:8] == "bundle: "][0]
    if os.environ.get(SANDBOX_REQUIRED) == "1":
        assert warned(live, "sandboxed") == []


# A strategy that enters at the first bar its run decides on and leaves two
# bars later, and says the position it is handed at each.
ROUND_TRIP = f"""
import quantforge_py as qf


class RoundTrip(qf.Strategy):
    def on_bar(self, ctx, bar):
        if bar.open_time_ms >= {opened(60)}:
            print("held", bar.open_time_ms, ctx.position_qty)
        if bar.open_time_ms == {opened(60)}:
            return qf.TargetPosition.LONG_ALL_IN
        if bar.open_time_ms == {opened(62)}:
            return qf.TargetPosition.FLAT
        return None
"""


def test_a_live_session_places_an_order_and_closes_it_journaled_as_the_exchange_answered(
    place, tmp_path
):
    stored(place, 60)
    account = stores.Account(KEY, SECRET)
    flags = written(tmp_path, ROUND_TRIP, entry="RoundTrip")
    with stores.Exchange({MARKET: DAY[:64]}, rules=True, account=account) as exchange:
        # Four bars, one a poll: an entry, a bar held, an exit, a bar flat.
        bar_a_poll(exchange, 60, 4)
        ran = jobs.traded(
            place,
            scratch(tmp_path),
            exchange,
            *flags,
            *LIVE,
            "--poll-secs",
            "1",
            "--max-loops",
            "4",
            "--run-id",
            "live",
            variables=CREDENTIALS,
        )
        calls = list(exchange.calls)
    assert ran.returncode == 0, ran.stderr
    assert ran.stderr == ""
    printed = said(ran)
    assert printed["strategy"] == "strategy.py:RoundTrip"
    assert [printed[key] for key in ("processed_bars", "submitted_orders", "closed_trades")] == [
        "4",
        "2",
        "1",
    ]
    assert printed["last_processed_open_time"] == stores.rfc3339(opened(63))

    # The exchange filled two orders, each where its market stood by then:
    # at the close of the bar after the one it was decided on.
    buy, sell = account.orders
    assert (buy["side"], buy["fills"][0]["price"]) == ("BUY", DAY[61][4])
    assert (sell["side"], sell["fills"][0]["price"]) == ("SELL", DAY[63][4])
    # What the entry left: what it bought, less the fee the exchange took
    # of it.
    assert buy["fills"][0]["commissionAsset"] == "BTC"
    held = Decimal(buy["executedQty"]) - Decimal(buy["fills"][0]["commission"])
    assert Decimal(0) < held < Decimal(buy["executedQty"])
    # The strategy was handed the engine's position at each bar, which is
    # the exchange's fill and no bar's close times an amount: nothing
    # before the entry, what the entry left while it held, nothing since.
    assert logged(ran) == [
        f"held {opened(60)} 0",
        f"held {opened(61)} {text(held)}",
        f"held {opened(62)} {text(held)}",
        f"held {opened(63)} 0",
    ]

    # What the exchange was asked: the orders it has open, by which the run
    # compares itself with it as it starts, the entry, the account before
    # the exit, the exit, each under the key and signed with the secret;
    # and, with no key, what a dry run asks, the exchange's clock, which the
    # first signed request is timed by, and the stream of the account. This
    # exchange has none, so the run goes by its polls, which read the
    # account's trades once an order has filled. The secret itself is in no
    # request.
    signed = [call for call in calls if call.key is not None]
    assert {call.key for call in signed} == {KEY} and account.refused == []
    trades = [call for call in signed if call.path == "/api/v3/myTrades"]
    assert trades and {call.method for call in trades} == {"GET"}
    signed = [call for call in signed if call.path != "/api/v3/myTrades"]
    assert [(call.method, call.path) for call in signed] == [
        ("GET", "/api/v3/openOrders"),
        ("POST", "/api/v3/order"),
        ("GET", "/api/v3/account"),
        ("POST", "/api/v3/order"),
    ]
    assert {call.path for call in calls if call.key is None} == {
        "/api/v3/exchangeInfo",
        "/api/v3/klines",
        "/api/v3/time",
        "/ws-api/v3",
    }
    assert SECRET not in repr(calls)
    _, entry, _, exit_ = signed
    # An entry is sized by its quote amount, and an exit sells what the
    # entry left, in whole steps of the exchange's rules.
    asked = ("symbol", "side", "type", "newOrderRespType", "quoteOrderQty")
    assert [entry.asked[name] for name in asked] == ["BTCUSDT", "BUY", "MARKET", "FULL", "100"]
    assert "quantity" not in entry.asked
    sold = (held / STEP).to_integral_value(rounding=ROUND_DOWN) * STEP
    assert (exit_.asked["side"], Decimal(exit_.asked["quantity"])) == ("SELL", sold)
    assert "quoteOrderQty" not in exit_.asked
    assert Decimal(sell["executedQty"]) == sold

    # The journal holds each order as the exchange answered it: its ID, its
    # time, its answer whole, and every amount digit for digit.
    live = journal(place, "live", made=("qf-entry-", "qf-exit-"))
    assert live.clients == [buy["clientOrderId"], sell["clientOrderId"]]
    assert live.clients == [entry.asked["newClientOrderId"], exit_.asked["newClientOrderId"]]
    assert live.clients[0].startswith("qf-entry-") and live.clients[1].startswith("qf-exit-")
    for order, answered in zip(live.orders, account.orders, strict=True):
        assert [order[name] for name in ("symbol", "side", "order_type", "status")] == [
            "BTCUSDT",
            answered["side"],
            "MARKET",
            "FILLED",
        ]
        assert order["order_id"] == str(answered["orderId"])
        assert order["transact_time_ms"] == answered["transactTime"]
        raw = order["raw"]
        assert raw["raw"] == answered
        assert raw["executed_qty"] == answered["executedQty"]
        assert raw["cumulative_quote_qty"] == answered["cummulativeQuoteQty"]
        (fill,), (filled,) = raw["fills"], answered["fills"]
        assert [fill[name] for name in ("price", "qty", "commission", "commission_asset")] == [
            filled[name] for name in ("price", "qty", "commission", "commissionAsset")
        ]
    # And the trade the two made, at the exchange's prices and times.
    (trade,) = live.trades
    assert [trade[name] for name in ("symbol", "entry_order_id", "exit_order_id")] == [
        "BTCUSDT",
        "1",
        "2",
    ]
    assert (trade["entry_time_ms"], trade["exit_time_ms"]) == (str(closed(61)), str(closed(63)))
    entered, left = Decimal(DAY[61][4]), Decimal(DAY[63][4])
    assert (Decimal(trade["entry_price"]), Decimal(trade["exit_price"])) == (entered, left)
    assert trade["qty"] == sell["executedQty"]
    assert Decimal(trade["gross_quote_pnl"]) == (left - entered) * sold
    # The run is a live one, recorded under its bundle and under the key
    # that traded it, and ends flat: what the exit could not sell is less
    # than the exchange trades, and is written off.
    assert live.run == dict(
        exchange="binance_spot",
        symbol="BTCUSDT",
        interval="1m",
        identity=TRADED_BY,
        state=dict(
            market=dict(exchange="BinanceSpot", symbol="BTCUSDT", interval="M1"),
            execution_mode="Live",
            status="Stopped",
            last_processed_open_time_ms=opened(63),
            last_error=None,
            position=FLAT,
        ),
    )
    assert live.strategy == (
        "strategy.py:RoundTrip",
        {
            "kind": "python",
            "entry": "strategy.py:RoundTrip",
            "params": {},
            "code_hash": printed["bundle"].split()[0],
        },
    )
    assert list(scratch(tmp_path).iterdir()) == []


# A strategy that enters at the first bar its run decides on, and raises at
# the next.
ENTERS_THEN_RAISES = f"""
import quantforge_py as qf


class Fragile(qf.Strategy):
    name = "fragile"

    def on_bar(self, ctx, bar):
        if bar.open_time_ms == {opened(60)}:
            return qf.TargetPosition.LONG_ALL_IN
        if bar.open_time_ms == {opened(61)}:
            raise RuntimeError("no")
        return None
"""


def test_a_strategy_that_raises_with_a_position_open_halts_its_live_run_and_trade_close_sells_it(
    place, tmp_path
):
    stored(place, 60)
    account = stores.Account(KEY, SECRET)
    flags = written(tmp_path, ENTERS_THEN_RAISES, entry="Fragile")
    entry = "strategy.py:Fragile"
    live = [*flags, *LIVE, "--poll-secs", "1", "--run-id", "fragile"]
    with stores.Exchange({MARKET: DAY[:64]}, rules=True, account=account) as exchange:
        bar_a_poll(exchange, 60, 4)
        ran = jobs.traded(
            place,
            scratch(tmp_path),
            exchange,
            *live,
            "--max-loops",
            "4",
            variables=CREDENTIALS,
            log="warn",
        )
        # The run failed at its second bar, in the strategy's words, its
        # traceback printed.
        failure = (
            f'the strategy "fragile" failed in on_bar, at the bar that opened at {opened(61)}: '
            "RuntimeError: no; its traceback is in the job's log"
        )
        assert ran.returncode == 1, ran.stdout
        assert ran.stderr == f"Error: {failure}\n"
        assert logged(ran, "error") == [
            "Traceback (most recent call last):",
            '  File "strategy.py", line 11, in on_bar',
            '    raise RuntimeError("no")',
            "RuntimeError: no",
            failure.split(":")[0],
        ]
        assert "run_id: " not in ran.stdout

        # The engine stopped where it stood. The exchange was sent the
        # entry and no order since: none of a strategy that had failed, and
        # no exit to flatten what the run holds. It was asked for no
        # account either, only for its open orders as the run started, and
        # for the trades that the entry made.
        (buy,) = account.orders
        signed = [(call.method, call.path) for call in exchange.calls if call.key is not None]
        assert signed[:2] == [("GET", "/api/v3/openOrders"), ("POST", "/api/v3/order")]
        assert set(signed[2:]) == {("GET", "/api/v3/myTrades")} and account.refused == []
        held = Decimal(buy["executedQty"]) - Decimal(buy["fills"][0]["commission"])
        # It says what it holds, once: the run, the market and the quantity,
        # and the command that sells it, which names the run by its ID.
        (line,) = warned(ran, "position open")
        said_of_it = (holds("fragile"), "run_id=fragile", "symbol=BTCUSDT")
        for part in (*said_of_it, f"position_qty={text(held)}"):
            assert part in line, (part, line)

        # The journal is whole: the run failed, in the strategy's words,
        # holding what the exchange filled; the one order the exchange was
        # sent, as it answered it; no trade; and the bar the strategy
        # failed on left for a restart.
        failed = journal(place, "fragile", made=("qf-entry-",))
        state = failed.run["state"]
        assert (state["status"], state["last_error"]) == ("Failed", failure)
        assert state["last_processed_open_time_ms"] == opened(60)
        assert state["execution_mode"] == "Live" and failed.run["identity"] == TRADED_BY
        position = state["position"]
        assert (position["qty"], position["entry_order_id"]) == (text(held), "1")
        assert Decimal(position["entry_price"]) == Decimal(DAY[61][4])
        assert position["entry_time_ms"] == closed(61)
        (order,) = failed.orders
        assert (order["side"], order["order_id"], order["raw"]["raw"]) == ("BUY", "1", buy)
        assert failed.trades == []
        assert list(scratch(tmp_path).iterdir()) == []

        # The strategy mended is another bundle, and its run is not the old
        # one's to take up: refused before the exchange is asked anything.
        strategy = pathlib.Path(flags[1])
        mended = ENTERS_THEN_RAISES.replace('raise RuntimeError("no")', "return None")
        strategy.write_bytes(jobs.strategy_file(mended))
        before = len(exchange.calls)
        resumed = jobs.traded(
            place, scratch(tmp_path), exchange, *live, "--max-loops", "1", variables=CREDENTIALS
        )
        assert resumed.returncode == 1, resumed.stdout
        assert resumed.stderr.rstrip().endswith(
            "refusing to resume so its position is not driven by different code or parameters"
        )
        assert len(exchange.calls) == before
        assert journal(place, "fragile", made=("qf-entry-",)).run == failed.run

        # `trade close` sells what the run holds. Named by its strategy's
        # entry, the name it was recorded under, the run is found while it
        # is the latest of that strategy on the market: the entry of another
        # strategy finds none.
        def close(*arguments):
            return jobs.commanded(
                place,
                exchange,
                "trade",
                "close",
                "--symbol",
                "BTCUSDT",
                *arguments,
                variables=CREDENTIALS,
            )

        other = close("--entry", "strategy.py:Other", "--yes")
        assert other.returncode == 1 and other.stderr == (
            "Error: no run found for market=BTCUSDT interval=1m entry=strategy.py:Other; runs "
            "are found by --interval and --entry, so pass the interval the bot traded on and "
            "the entry its `strategy:` line named, or name the run with --run-id\n"
        )
        assert len(account.orders) == 1
        sold = (held / STEP).to_integral_value(rounding=ROUND_DOWN) * STEP
        looked = close("--entry", entry)
        assert looked.returncode == 0, looked.stderr
        assert looked.stdout.splitlines() == [
            "run_id: fragile",
            f"sell_qty: {text(sold)}",
            "No order sent. Re-run with --yes to execute the market sell.",
        ]
        assert len(account.orders) == 1
        # A run of the strategy started since, a dry run of the mended one,
        # is the latest from then on: the entry names that run, which holds
        # nothing an exchange knows of, and the close by it is refused. The
        # position of the run that failed is still where it was.
        later = jobs.traded(
            place, scratch(tmp_path), exchange, *flags, "--max-loops", "1", "--run-id", "later"
        )
        assert later.returncode == 0, later.stderr
        shadowed = close("--entry", entry, "--yes")
        assert shadowed.returncode == 1 and shadowed.stderr == (
            "Error: run later was recorded in dry-run mode; its position is synthetic and there "
            "is nothing to close on the exchange\n"
        )
        assert len(account.orders) == 1
        # `monitor status` by the entry reports that later run as well. By
        # its ID, as the warning of a failure the store did not take writes
        # the command out, it reports the run that failed, with what it
        # holds.
        def monitor_status(*arguments):
            return jobs.commanded(
                place,
                exchange,
                "monitor",
                "status",
                "--symbol",
                "BTCUSDT",
                *arguments,
                variables=CREDENTIALS,
            )

        latest = monitor_status("--entry", entry)
        assert latest.returncode == 0, latest.stderr
        assert said(latest)["latest_run_id"] == "later"
        named = monitor_status("--run-id", "fragile")
        assert named.returncode == 0, named.stderr
        reported = said(named)
        assert "latest_run_id" not in reported
        assert [reported[key] for key in ("run_id", "run_status", "position_qty")] == [
            "fragile",
            "failed",
            text(held),
        ]
        assert len(account.orders) == 1
        # By its ID, as the warning wrote the command out, the run that
        # failed is the one closed: looked at first, then sold.
        by_id = ("--run-id", "fragile")
        assert close(*by_id).stdout.splitlines() == looked.stdout.splitlines()
        assert len(account.orders) == 1
        closed_run = close(*by_id, "--yes")
        assert closed_run.returncode == 0, closed_run.stderr
        _, sell = account.orders
        assert (sell["side"], Decimal(sell["executedQty"])) == ("SELL", sold)
        # The market stood, for the sell, at the newest bar the exchange
        # shows by now.
        newest = exchange.newest("BTCUSDT")
        assert sell["fills"][0]["price"] == newest[4]

        # And `monitor status` finds the run by its strategy's entry: the
        # close made it the latest again.
        status = monitor_status("--entry", entry)
        assert status.returncode == 0, status.stderr
        reported = said(status)
        assert [reported[key] for key in ("latest_run_id", "run_status", "position_qty")] == [
            "fragile",
            "stopped",
            "0",
        ]
        assert (reported["open_orders"], reported["recent_trades"]) == ("0", "2")

    # The run is flat and stopped, its failure answered by the close, with
    # the trade the entry and the close made, and still its bundle's.
    after = journal(place, "fragile", made=("qf-entry-", "manual-close-"))
    state = after.run["state"]
    assert (state["status"], state["last_error"], state["position"]) == ("Stopped", None, FLAT)
    assert [order["side"] for order in after.orders] == ["BUY", "SELL"]
    assert after.orders[1]["raw"]["raw"] == sell
    (trade,) = after.trades
    assert (trade["entry_order_id"], trade["exit_order_id"]) == ("1", "2")
    assert (Decimal(trade["entry_price"]), Decimal(trade["exit_price"])) == (
        Decimal(DAY[61][4]),
        Decimal(newest[4]),
    )
    assert trade["qty"] == sell["executedQty"]
    assert after.strategy == failed.strategy and after.strategy[0] == entry


# A strategy that enters at the first bar its run decides on, and holds.
ENTERS = f"""
import quantforge_py as qf


class Enters(qf.Strategy):
    def __init__(self, **given):
        pass

    def on_bar(self, ctx, bar):
        if bar.open_time_ms == {opened(60)}:
            return qf.TargetPosition.LONG_ALL_IN
        return None
"""


def test_a_live_run_of_a_python_strategy_is_resumed_only_as_what_recorded_it(place, tmp_path):
    stored(place, 60)
    account = stores.Account(KEY, SECRET)
    flags = written(tmp_path, ENTERS, entry="Enters")
    with stores.Exchange({MARKET: DAY[:64]}, rules=True, account=account) as exchange:
        exchange.shows = 62

        def run(*arguments, variables=CREDENTIALS):
            return jobs.traded(
                place,
                scratch(tmp_path),
                exchange,
                *flags,
                *arguments,
                "--run-id",
                "kept",
                "--max-loops",
                "1",
                variables=variables,
            )

        def refused(ran, *held):
            assert ran.returncode == 1, ran.stdout
            assert "run_id" not in said(ran)
            (line,) = ran.stderr.splitlines()
            for each in held:
                assert each in line, (each, line)

        # A live run that entered and stopped, holding what it bought.
        began = run(*LIVE)
        assert began.returncode == 0, began.stderr
        assert (said(began)["processed_bars"], said(began)["submitted_orders"]) == ("2", "1")
        recorded = journal(place, "kept", made=("qf-entry-",))
        # A bar has closed since.
        exchange.shows = 63
        asked = len(exchange.calls)

        # Not in dry-run: what the exchange holds is no dry run's to take.
        refused(
            run(),
            "Error: invalid configuration: run kept was recorded in live mode, but this "
            "invocation is dry_run mode; refusing to resume so a live position cannot leak into "
            "dry_run trading",
        )
        # Not under another key: the account that holds it is not that
        # key's to sell.
        another = {"QF_API_KEY": "another-key-of-the-test", "QF_API_SECRET": SECRET}
        refused(
            run(*LIVE, variables=another),
            f"Error: invalid configuration: run kept: account was recorded as "
            f"key_fingerprint:{TRADED_BY[2]}, but this invocation is key_fingerprint:",
            "; refusing to resume",
        )
        # Not under other parameters, which are another configuration.
        refused(
            run(*LIVE, "--params", "window=4"),
            '"params":{"window":4}',
            "refusing to resume so its position is not driven by different code or parameters",
        )
        # Not by a strategy of another name.
        refused(
            jobs.traded(
                place,
                scratch(tmp_path),
                exchange,
                *written(tmp_path, HOLD, name="other.py"),
                *LIVE,
                "--run-id",
                "kept",
                variables=CREDENTIALS,
            ),
            "Error: invalid configuration: run kept was recorded with strategy "
            "strategy.py:Enters, but this invocation uses other.py:Hold; refusing to resume",
        )
        # None of them asked the exchange anything, and the run is as it
        # was recorded.
        assert len(exchange.calls) == asked and len(account.orders) == 1
        assert journal(place, "kept", made=("qf-entry-",)).run == recorded.run

        # Under the bundle, the mode and the key that recorded it, the run
        # goes on: the bar that closed since is decided on, the position is
        # the one it holds, and nothing is bought again.
        resumed = run(*LIVE)
        assert resumed.returncode == 0, resumed.stderr
        assert (said(resumed)["processed_bars"], said(resumed)["submitted_orders"]) == ("1", "0")
        assert len(account.orders) == 1
    kept = journal(place, "kept", made=("qf-entry-",))
    assert kept.run["state"]["position"] == recorded.run["state"]["position"]
    assert kept.run["state"]["last_processed_open_time_ms"] == opened(62)
    assert kept.strategy == recorded.strategy and kept.orders == recorded.orders


# A strategy that enters at the first bar its run decides on, holds, and
# says each callback it is asked.
ENTERS_AND_SAYS = f"""
import quantforge_py as qf


class Says(qf.Strategy):
    def on_start(self, ctx):
        print("asked to start")

    def on_bar(self, ctx, bar):
        if bar.open_time_ms >= {opened(60)}:
            print("asked at", bar.open_time_ms)
        if bar.open_time_ms == {opened(60)}:
            return qf.TargetPosition.LONG_ALL_IN
        return None
"""


def test_a_live_run_whose_position_was_sold_by_hand_halts_before_its_strategy_is_asked_anything(
    place, tmp_path
):
    stored(place, 60)
    account = stores.Account(KEY, SECRET)
    flags = written(tmp_path, ENTERS_AND_SAYS, entry="Says")
    with stores.Exchange({MARKET: DAY[:64]}, rules=True, account=account) as exchange:
        exchange.shows = 62

        def run():
            return jobs.traded(
                place,
                scratch(tmp_path),
                exchange,
                *flags,
                *LIVE,
                "--run-id",
                "kept",
                "--max-loops",
                "1",
                variables=CREDENTIALS,
                log="warn",
            )

        # A live run that entered and stopped, holding what it bought.
        began = run()
        assert began.returncode == 0, began.stderr
        assert logged(began) == ["asked to start", *(f"asked at {opened(n)}" for n in (60, 61))]
        recorded = journal(place, "kept", made=("qf-entry-",))
        (buy,) = account.orders
        held = Decimal(buy["executedQty"]) - Decimal(buy["fills"][0]["commission"])

        # A bar has closed since, and what the run holds was sold by hand,
        # as at the exchange's website.
        exchange.shows = 63
        sold = (held / STEP).to_integral_value(rounding=ROUND_DOWN) * STEP
        by_hand = dict(symbol="BTCUSDT", side="SELL", quantity=text(sold), newClientOrderId="web_1")
        assert account.fill(by_hand, exchange.newest("BTCUSDT"))[0] == 200
        asked = len(exchange.calls)

        # The run compares what it recorded with the exchange as it starts,
        # and halts: the error names each difference, and what settles it.
        halted = run()
        assert halted.returncode == 1, halted.stdout
        (line,) = halted.stderr.splitlines()
        assert line.startswith(
            "Error: the run's journal and its exchange differ, and the run sends nothing over "
            "that: "
        )
        differences = [
            f"the run's position is {text(held)} BTC, but the account holds {text(held - sold)} "
            "BTC free and 0.00000000 locked",
            f"SELL order web_1 (venue order 2) sold {stores.eight(sold)} BTC at ",
        ]
        for each in (*differences, "`trade close --symbol BTCUSDT --run-id kept --yes`"):
            assert each in line, (each, line)
        # Its strategy was asked nothing, and the exchange was sent nothing.
        assert logged(halted) == [] and "run_id" not in said(halted)
        signed = [call for call in exchange.calls[asked:] if call.key is not None]
        assert signed and {call.method for call in signed} == {"GET"}
        assert len(account.orders) == 2 and account.refused == []
        # What it holds by its record stays recorded, and the warning beside
        # the error names the report of what differs, and no close.
        (line,) = warned(halted, "position open")
        assert "`monitor status --symbol BTCUSDT --run-id kept`" in line, line
        assert "trade close" not in line and f"position_qty={text(held)}" in line, line

        # That report has both, as they stand now.
        status = jobs.commanded(
            place,
            exchange,
            *("monitor", "status", "--symbol", "BTCUSDT", "--run-id", "kept"),
            variables=CREDENTIALS,
        )
        assert status.returncode == 0, status.stderr
        assert said(status)["reconciliation"] == "drifts=2 halts=2"
        for each in differences:
            assert each in status.stdout, (each, status.stdout)
    kept = journal(place, "kept", made=("qf-entry-",))
    assert kept.run["state"]["status"] == "Failed"
    assert kept.run["state"]["position"] == recorded.run["state"]["position"]
    assert kept.run["state"]["last_processed_open_time_ms"] == opened(61)
    assert kept.orders == recorded.orders and kept.trades == []


# The same session on the Binance Spot testnet: real requests and real
# fills, in a market whose bars are a second long. It runs only where the
# tests are told to place orders there, `QUANTFORGE_TEST_TESTNET_ORDERS=1`,
# with the account's keys in `QF_API_KEY` and `QF_API_SECRET`: exported keys
# alone place no order.

TESTNET_ORDERS = "QUANTFORGE_TEST_TESTNET_ORDERS"
TESTNET = "https://testnet.binance.vision/"
ONE_SECOND = ["--symbol", "BTCUSDT", "--interval", "1s"]


class Keys:
    """The keys of the Spot testnet account the tests may trade on, which
    nothing here shows: not the report of a failed assertion, which shows
    the values it compared, and not a report asked for the names of a
    frame."""

    def __init__(self, key: str, secret: str):
        self._key, self._secret = key, secret

    def __repr__(self) -> str:
        return "<the testnet keys>"

    def given(self) -> dict:
        """The variables a command reads them from."""
        return {"QF_API_KEY": self._key, "QF_API_SECRET": self._secret}

    def traded_by(self) -> list:
        """What a run on a store bound to the testnet records of who
        traded it."""
        fingerprint = hashlib.sha256(self._key.encode()).hexdigest()[:16]
        return ["testnet", "key_fingerprint", fingerprint, "recorded"]

    def hidden(self, said: str) -> str:
        """What a command said, either key written out as what it is."""
        return said.replace(self._key, "<the key>").replace(self._secret, "<the secret>")


def keys_of_the_testnet() -> Keys:
    """The account's keys, where the tests were told to place orders on
    the testnet; anywhere else the test is skipped, saying how to run it."""
    key = os.environ.get("QF_API_KEY", "").strip()
    secret = os.environ.get("QF_API_SECRET", "").strip()
    if os.environ.get(TESTNET_ORDERS) != "1" or not key or not secret:
        pytest.skip(
            f"places orders on the Binance Spot testnet: set {TESTNET_ORDERS}=1, with the "
            "account's keys in QF_API_KEY and QF_API_SECRET"
        )
    return Keys(key, secret)


def on_the_testnet(place, tmp_path, keys: Keys, *arguments, within: int = 40):
    """`quantforge` with `arguments` against the Spot testnet, in the
    place's directory on the place's store, the account's keys in its
    environment and nowhere else: not among its arguments, and under no
    name of this frame, which a failure's report could show. It is not
    held to succeeding, only to ending within `within` seconds."""
    variables = {name: os.environ[name] for name in ("PATH", "SYSTEMROOT") if name in os.environ}
    variables.update(place.variables)
    for variable in ("TMPDIR", "TMP", "TEMP"):
        variables[variable] = str(scratch(tmp_path))
    command = [str(stores.binary()), "--log-level", "error", "--base-url", TESTNET, *arguments]
    try:
        return subprocess.run(
            command,
            cwd=place.directory,
            env={**variables, **keys.given()},
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            encoding="utf-8",
            timeout=within,
        )
    except subprocess.TimeoutExpired:
        failed = f"went on for {within} s"
    except Exception as failure:
        # A command that could not be started, or whose output could not be
        # read: whatever it is, the frames it was raised through hold the
        # environment the command was given.
        failed = f"could not be run: {type(failure).__name__}"
    # Raised out here, with no frame of the run beneath it, nothing of what
    # the run was given, and no failure it could be traced back to.
    raise AssertionError(f"`quantforge {' '.join(arguments[:2])}` {failed}")


@contextlib.contextmanager
def sold_if_it_fails(place, tmp_path, keys: Keys, run_id: str):
    """A stretch of a testnet test in which run `run_id` may hold what it
    bought. A test that fails there would leave the position open on the
    account, with nothing to say which run holds it: instead the run is
    closed by its ID, as its operator would close it, and the failure is
    told what that close answered."""
    try:
        yield
    except Exception as failure:
        closed = on_the_testnet(
            place, tmp_path, keys, "trade", "close", *ONE_SECOND, "--run-id", run_id, "--yes"
        )
        answered = keys.hidden((closed.stdout + closed.stderr).strip()) or "nothing"
        failure.add_note(
            f"run {run_id} may have held a position on the testnet when this failed: "
            f"`trade close --run-id {run_id} --yes` ended with status {closed.returncode} and "
            f"answered {answered!r}"
        )
        raise


def status_on_the_testnet(place, tmp_path, keys: Keys, entry: str) -> dict:
    """What `monitor status` reports of the one-second market and of the
    latest run of the strategy `entry` on it."""
    ran = on_the_testnet(
        place, tmp_path, keys, "monitor", "status", *ONE_SECOND, "--entry", entry
    )
    assert ran.returncode == 0, keys.hidden(ran.stderr)
    return said(ran)


def run_on_the_testnet(
    place, tmp_path, keys: Keys, source: str, entry: str, run_id: str, loops: int
):
    """A live run of the strategy `source` on the one-second market of the
    testnet, on a store bound to it: twenty of the quote asset an entry, a
    poll a second, `loops` of them."""
    bound = on_the_testnet(
        place, tmp_path, keys, "store", "bind", "--environment", "testnet", "--yes"
    )
    assert bound.returncode == 0, keys.hidden(bound.stderr)
    ran = on_the_testnet(
        place,
        tmp_path,
        keys,
        "trade",
        "run",
        *ONE_SECOND,
        "--python",
        sys.executable,
        *written(tmp_path, source, entry=entry),
        *LIVE,
        "--quote-order-qty",
        "20",
        "--bootstrap-bars",
        "5",
        "--poll-secs",
        "1",
        "--max-loops",
        str(loops),
        "--run-id",
        run_id,
    )
    assert ran.returncode == 0, keys.hidden(ran.stdout + ran.stderr)
    return ran


def test_a_testnet_command_that_fails_to_run_shows_nothing_of_its_keys(tmp_path, monkeypatch):
    # A report that shows the names of each frame a failure was raised
    # through, as pytest's does when asked, shows whatever those frames
    # hold. The command's environment is in the frames of the run itself,
    # so a failure there is not let through: what is raised has no frame of
    # the run beneath it and no failure behind it.
    keys = Keys("the-key-of-an-account", "the-secret-of-an-account")
    place = stores.Place.sqlite(tmp_path)

    def shown(failure) -> str:
        """Everything a report with every frame's names would show."""
        said, behind = [str(failure), repr(failure)], failure
        while behind is not None:
            frame = behind.__traceback__
            while frame is not None:
                said.extend(repr(value) for value in frame.tb_frame.f_locals.values())
                frame = frame.tb_next
            behind = behind.__cause__ or behind.__context__
        return "\n".join(said)

    for raised in (
        PermissionError(13, "Permission denied"),
        subprocess.TimeoutExpired("quantforge", 40),
        UnicodeDecodeError("utf-8", b"\xff", 0, 1, "invalid start byte"),
    ):

        def failing(*arguments, raised=raised, **given):
            # As the run itself holds it when it fails.
            environment = dict(given["env"])
            assert "the-secret-of-an-account" in environment.values()
            raise raised

        monkeypatch.setattr(subprocess, "run", failing)
        with pytest.raises(AssertionError) as caught:
            on_the_testnet(place, tmp_path, keys, "monitor", "status", "--symbol", "BTCUSDT")
        failure = caught.value
        assert failure.__cause__ is None and failure.__context__ is None, raised
        assert "`quantforge monitor status` " in str(failure), failure
        everything = shown(failure)
        assert "the-key-of-an-account" not in everything, raised
        assert "the-secret-of-an-account" not in everything, raised
    # And the keys themselves are shown as what they are, never as their
    # values.
    assert repr(keys) == "<the testnet keys>"
    assert keys.hidden("the-key-of-an-account the-secret-of-an-account") == (
        "<the key> <the secret>"
    )


def filled(order: dict) -> Decimal:
    """What the exchange says it executed of an order the journal holds,
    which it filled whole: by the answer to its request, or by the report on
    the account's stream, whichever came first."""
    reported = order["raw"]
    assert (order["status"], reported["status"]) == ("FILLED", "Filled"), reported
    assert order["order_id"] == reported["order_id"]
    return Decimal(reported["executed_qty"])


# A strategy that enters as soon as it is flat, leaves at the next bar, and
# then holds nothing: it decides by the position it is handed, so the
# bars of the warm-up, which hand it none, decide nothing.
ENTERS_AND_LEAVES = """
import quantforge_py as qf


class RoundTrip(qf.Strategy):
    def __init__(self):
        self.left = False

    def on_bar(self, ctx, bar):
        if ctx.position_qty > 0:
            self.left = True
            return qf.TargetPosition.FLAT
        if self.left:
            return None
        return qf.TargetPosition.LONG_ALL_IN
"""


def test_a_testnet_session_of_a_python_strategy_places_an_order_and_closes_it(place, tmp_path):
    keys = keys_of_the_testnet()
    entry = "strategy.py:RoundTrip"
    open_before = status_on_the_testnet(place, tmp_path, keys, entry)["open_orders"]
    # The run buys and sells: one that fails between the two is closed.
    with sold_if_it_fails(place, tmp_path, keys, "testnet"):
        ran = run_on_the_testnet(
            place, tmp_path, keys, ENTERS_AND_LEAVES, "RoundTrip", "testnet", loops=8
        )
        printed = said(ran)
        assert (printed["submitted_orders"], printed["closed_trades"]) == ("2", "1"), ran.stdout
    assert printed["strategy"] == entry

    # The journal holds the entry and the exit as the testnet answered
    # them, each filled whole, and the trade they made.
    live = journal(place, "testnet", made=("qf-entry-", "qf-exit-"))
    buy, sell = live.orders
    assert (buy["side"], sell["side"]) == ("BUY", "SELL")
    assert buy["order_id"] != sell["order_id"]
    bought, sold = filled(buy), filled(sell)
    assert Decimal(0) < sold <= bought
    (trade,) = live.trades
    assert (trade["entry_order_id"], trade["exit_order_id"]) == (buy["order_id"], sell["order_id"])
    assert Decimal(trade["qty"]) == sold
    assert Decimal(trade["entry_price"]) > 0 and Decimal(trade["exit_price"]) > 0
    # The run is a live one on the testnet, under the key that traded it
    # and under its bundle, and ended flat.
    assert live.run["identity"] == keys.traded_by()
    state = live.run["state"]
    assert (state["execution_mode"], state["status"], state["last_error"]) == (
        "Live",
        "Stopped",
        None,
    )
    assert state["position"] == FLAT
    assert live.strategy[0] == entry
    assert live.strategy[1]["code_hash"] == printed["bundle"].split()[0]
    # Nothing is left open at the exchange: a market order rests nowhere.
    after = status_on_the_testnet(place, tmp_path, keys, entry)
    assert [after[key] for key in ("latest_run_id", "run_status", "position_qty")] == [
        "testnet",
        "stopped",
        "0",
    ]
    assert after["open_orders"] == open_before
    assert list(scratch(tmp_path).iterdir()) == []


# A strategy that enters and holds.
ENTERS_AND_HOLDS = """
import quantforge_py as qf


class Enters(qf.Strategy):
    def on_bar(self, ctx, bar):
        return qf.TargetPosition.LONG_ALL_IN
"""


def test_a_testnet_position_a_python_strategy_left_is_sold_by_trade_close(place, tmp_path):
    keys = keys_of_the_testnet()
    entry = "strategy.py:Enters"
    named = [*ONE_SECOND, "--entry", entry]
    open_before = status_on_the_testnet(place, tmp_path, keys, entry)["open_orders"]
    # From its buy to the close below the run holds a position: a failure
    # anywhere between the two closes it by its ID.
    with sold_if_it_fails(place, tmp_path, keys, "held"):
        ran = run_on_the_testnet(
            place, tmp_path, keys, ENTERS_AND_HOLDS, "Enters", "held", loops=4
        )
        assert said(ran)["submitted_orders"] == "1", ran.stdout
        # The run stopped holding what it bought.
        held = journal(place, "held", made=("qf-entry-",))
        (buy,) = held.orders
        position = held.run["state"]["position"]
        assert Decimal(0) < Decimal(position["qty"]) <= filled(buy)
        assert position["entry_order_id"] == buy["order_id"]

        # `trade close` finds the run by its strategy's entry, of which it
        # is the latest run here: looked at first, then sold.
        looked = on_the_testnet(place, tmp_path, keys, "trade", "close", *named)
        assert looked.returncode == 0, keys.hidden(looked.stderr)
        assert looked.stdout.splitlines()[0] == "run_id: held"
        assert looked.stdout.splitlines()[2:] == [
            "No order sent. Re-run with --yes to execute the market sell."
        ]
        assert len(journal(place, "held", made=("qf-entry-",)).orders) == 1
        closed_run = on_the_testnet(place, tmp_path, keys, "trade", "close", *named, "--yes")
        assert closed_run.returncode == 0, keys.hidden(closed_run.stdout + closed_run.stderr)

    after = journal(place, "held", made=("qf-entry-", "manual-close-"))
    _, sell = after.orders
    assert sell["side"] == "SELL" and Decimal(0) < filled(sell) <= filled(buy)
    (trade,) = after.trades
    assert (trade["entry_order_id"], trade["exit_order_id"]) == (buy["order_id"], sell["order_id"])
    state = after.run["state"]
    assert (state["status"], state["position"]) == ("Stopped", FLAT)
    assert after.run["identity"] == keys.traded_by() and after.strategy == held.strategy
    status = status_on_the_testnet(place, tmp_path, keys, entry)
    assert [status[key] for key in ("latest_run_id", "run_status", "position_qty")] == [
        "held",
        "stopped",
        "0",
    ]
    assert status["open_orders"] == open_before


def test_the_pages_say_what_a_trade_run_of_a_python_strategy_is_held_to(page, tmp_path):
    rows = page(PAGE).rows("sessions")
    assert [row[0] for row in rows] == [
        "The engine",
        "What the worker is handed",
        "What it gives back",
        "Orders",
        "How long it runs",
        "A line without its end",
        "What is held of the log",
        "An output that can no longer be written",
        "An output that is full and unread",
    ]
    said = " ".join(page(PAGE).text.split())
    configured = " ".join(page("docs/configuration.md").text.split())
    # What a live run warns of is on both pages as the command says it, word
    # for word, and so is how its preview names the strategy.
    for quoted in (
        f"`{UNGUARDED}`",
        f"`{UNGUARDED_NOTE}`",
        f"``{holds('<run id>', '<symbol>')}``",
        f"``{held_unrecorded('<run id>', '<symbol>')}``",
        "`would run strategy crossover.py:Crossover on binance_spot BTCUSDT 1m`",
    ):
        assert quoted in said, quoted
        assert quoted in configured, quoted
    # Neither page speaks of a mode a Python strategy is refused.
    for text in (said, configured):
        assert "dry-run only" not in text and "--mode live with --strategy" not in text
    # And the page's own run of the command line is one the command takes:
    # every flag it names is a flag of `trade run`, the close the first
    # warning writes out of a failed run's position is one `trade close`
    # takes, and the status the second writes out one `monitor status`
    # takes.
    shown = (
        "quantforge trade run --symbol BTCUSDT --python .venv/bin/python \\ --strategy "
        "crossover.py --entry crossover.py:Crossover --params fast=20,slow=50"
    )
    assert shown in said
    helped = stores.quantforge("trade", "run", "--help", cwd=tmp_path).stdout
    for flag in ("--symbol", "--python", "--strategy", "--entry", "--params", "--mode"):
        assert f"{flag} <" in helped, flag
    helped = stores.quantforge("trade", "close", "--help", cwd=tmp_path).stdout
    for flag in ("--symbol <", "--entry <", "--run-id <", "--yes"):
        assert flag in helped, flag
    helped = stores.quantforge("monitor", "status", "--help", cwd=tmp_path).stdout
    for flag in ("--symbol <", "--run-id <"):
        assert flag in helped, flag
