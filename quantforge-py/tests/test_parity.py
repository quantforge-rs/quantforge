"""The parity contract: the goldens, a run made here, a run the command line
made and a run a server made are one result, on SQLite and on PostgreSQL
(docs/golden-parity.md, "The parity contract").

The command line stores the goldens' frozen day twice, as a sync from an
exchange leaves it: in a SQLite file, and in a PostgreSQL database that a
role of the test's own owns. On each store the goldens' SMA cross, the file
`tests/fixtures/golden/sma_cross.py` with its two windows, is run three
ways:

- **here,** by `run_backtest` in this process, over the candles a
  `CandleReader` read from the store;
- **by the command line,** `quantforge backtest --strategy` of the file,
  which reads the candles from the store itself and runs the strategy in a
  worker of its own, this interpreter;
- **by a server,** as a job of a `quantforge serve run` on that store, its
  worker this interpreter: the bundle `client.backtest.submit` makes of the
  strategy's file, submitted twice.

That is six legs, `sqlite local`, `sqlite cli`, `sqlite remote`, `postgres
local`, `postgres cli` and `postgres remote`, each held to the frozen files
and to nothing this build computes:

- **Its result is the goldens',** `sma_cross.json`: every trade, the equity
  at every bar, the final equity, the return and the drawdown, each amount
  compared as the text of its decimal. Nothing is compared within a
  tolerance, and nothing as a float. The command line prints a report, the
  summary and the last five trades, which is held to the same text.
- **Its candles are the dataset's,** `candles.csv`, digit for digit: as the
  store holds them, as the reader gives them, as the server reads the bars
  it has not packed yet, and as the segments a job ran on, each named by
  the hash the segment spec's own encoder gives of the file's candles.
- **What a job ran on is written here, from the frozen files and the
  runtime of the run:** the bundle's code hash, by a builder on the
  standard library's `tarfile`; the market, the range and the two segments;
  the settings; and the engine and the Python that ran it. The identity
  taken here of those inputs is the one every job's server gave, for both
  submissions and on both stores. So no store's name, no connection, no
  job's ID and no clock is any part of what a job ran on. The bundle the
  command line runs is the same one, under the same code hash.
- **The two stores tell the day alike,** but for which backend recorded a
  job; and nothing a client reads, or the command line prints, says where a
  store lives or what opens it.

The PostgreSQL legs skip where the run has no server, and fail where it was
told that PostgreSQL has to be tested, as in CI on Linux (`stores.server`).
The SQLite-only build opens no PostgreSQL store, so `postgres local` is no
leg of its run; `postgres cli` and `postgres remote` are, since a worker and
a client open no store: the binary does.

Nothing here names the Rust strategy that wrote the frozen files, which
QuantForge had built in: the contract held before it was removed, and holds
as long as the files do.
"""

import contextlib
import csv
import dataclasses
import hashlib
import importlib.util
import itertools
import json
import os
import re
import secrets
import sys
import urllib.parse
from decimal import Decimal

import pytest

import jobs
import quantforge_py as qf
import stores

PAGE = "docs/golden-parity.md"
README = "quantforge-py/README.md"
SEGMENT_SPEC = "docs/segment-spec.md"

# The frozen files: the dataset, and what the Rust SMA cross made of it.
GOLDEN = jobs.GOLDEN
EXPECTED = jobs.golden()

# The strategy: its file, the class in it as a bundle's entry names one, and
# what the class is built from.
STRATEGY = GOLDEN / "sma_cross.py"
ENTRY = "sma_cross.py:SmaCross"
PARAMS = EXPECTED["strategy"]["params"]

# The run, as the goldens were run: the market, on the product line the
# file names, and how fills are simulated.
MARKET = qf.MarketId(**EXPECTED["dataset"]["market"])
SETTINGS = qf.BacktestConfig(
    initial_cash=Decimal(EXPECTED["config"]["initial_cash"]),
    fee_bps=Decimal(EXPECTED["config"]["fee_bps"]),
    close_out_at_end=EXPECTED["config"]["close_out_at_end"],
)
FIRST, LAST = EXPECTED["dataset"]["first_open_ms"], EXPECTED["dataset"]["last_open_ms"]

PYTHON = "%d.%d" % sys.version_info[:2]

# The six legs: each store, and on it the run made here, the one the command
# line made and the one a server made.
BACKENDS = ("sqlite", "postgres")
LEGS = [f"{backend} {where}" for backend in BACKENDS for where in ("local", "cli", "remote")]

# How long a job may take, in seconds: well within the minute after which a
# test ends the whole run, so that a job that never ends fails here and
# leaves no server behind.
WITHIN = 30

# The day's range on the history route.
RANGE = (
    "/v1/candles?exchange=binance&category=spot&symbol=BTCUSDT&interval=1m"
    f"&start_open_ms={FIRST}&end_open_ms={LAST}"
)

CANDLE_DECIMALS = ("open", "high", "low", "close", "volume")

# A decision as the goldens spell it, which is the engine's name for it.
TARGETS = {
    "LongAllIn": qf.TargetPosition.LONG_ALL_IN,
    "Flat": qf.TargetPosition.FLAT,
    None: None,
}


def frozen_rows() -> list[dict]:
    """The dataset's lines, each field as the file writes it."""
    with open(GOLDEN / "candles.csv", newline="", encoding="utf-8") as file:
        return list(csv.DictReader(file))


ROWS = frozen_rows()


def candle_of(row: dict) -> dict:
    """A line of the dataset as a candle whose decimals are still text."""
    return {
        "open_time_ms": int(row["open_time_ms"]),
        "close_time_ms": int(row["close_time_ms"]),
        **{name: row[name] for name in CANDLE_DECIMALS},
        # No line of the dataset is without its count.
        "trades": int(row["trades"]),
    }


# The dataset, candle for candle: two times, five decimals as the file
# writes them, and a trade count.
FROZEN = [tuple(candle_of(row).values()) for row in ROWS]


def as_text(batch: qf.CandleBatch) -> list[tuple]:
    """Every candle of a batch as the dataset writes one, each decimal as
    its text, with every digit it has."""
    columns = [batch.open, batch.high, batch.low, batch.close, batch.volume]
    texts = [[format(value, "f") for value in column] for column in columns]
    return list(zip(batch.open_time_ms, batch.close_time_ms, *texts, batch.trades))


def entry(path, name: str) -> type:
    """A class of a file, as a bundle's entry names one: the file is imported
    by its path, under no name another import could find, and no bytecode is
    written beside it, so the fixture's directory holds what it held."""
    spec = importlib.util.spec_from_file_location(path.stem, path)
    module = importlib.util.module_from_spec(spec)
    written, sys.dont_write_bytecode = sys.dont_write_bytecode, True
    try:
        spec.loader.exec_module(module)
    finally:
        sys.dont_write_bytecode = written
    return getattr(module, name)


SmaCross = entry(STRATEGY, "SmaCross")


class Watched(SmaCross):
    """The goldens' strategy, with every decision it makes written down."""

    def __init__(self, **windows):
        super().__init__(**windows)
        self.decisions = []

    def on_bar(self, ctx, bar):
        decision = super().on_bar(ctx, bar)
        self.decisions.append(decision)
        return decision


# The bundle a client makes of the strategy's file, written here by hand:
# the file as it is, beside the manifest in its one form, for the Python the
# server's workers run and the engine this package is. Its code hash is the
# SHA-256 of the canonical tar the standard library writes of the two.
BUNDLE = {
    "quantforge.toml": (
        f'format = 1\nentry = "{ENTRY}"\nengine = "=={qf.ENGINE_VERSION}"\n'
        f'python = "{PYTHON}"\n\n[params]\nfast = {PARAMS["fast"]}\nslow = {PARAMS["slow"]}\n'
    ).encode(),
    "sma_cross.py": STRATEGY.read_bytes(),
}
CODE_HASH = jobs.code_hash(jobs.canonical_tar(BUNDLE))


def identity_of(inputs: dict) -> str:
    """The identity of a job's inputs, as the protocol takes it: the SHA-256
    of their compact JSON, member for member in the order they are written."""
    compact = json.dumps(inputs, separators=(",", ":"), ensure_ascii=False)
    return "sha256:" + hashlib.sha256(compact.encode()).hexdigest()


@dataclasses.dataclass
class Ran:
    """One submission of the strategy's file, as its client holds it once
    the job has ended."""

    job: qf.Job
    result: qf.JobResult
    whole: qf.BacktestResult
    provenance: qf.Provenance
    # The provenance as the server's own route answers it.
    recorded: dict
    lines: list


@dataclasses.dataclass
class Day:
    """The frozen day on one store, and what its two legs made of it."""

    backend: str
    location: str
    # What no answer may say: where the store lives and what opens it.
    hidden: tuple
    # The store's own rows, read in SQL behind it.
    lines: list = None
    held: list = None
    # The run made here; `None` in a build that cannot open the store.
    reader: tuple = None
    read: qf.CandleBatch = None
    local: qf.BacktestResult = None
    decisions: list = None
    # The run the command line made: every line it printed, and what it
    # wrote to its standard error.
    printed: list = None
    complained: str = None
    # The runs a server made, and what it answered beside them.
    said: dict = None
    server_version: str = None
    proto_version: int = None
    jobs: list = dataclasses.field(default_factory=list)
    plan: dict = None
    # Every route a client reads, as the server answered it: the route, its
    # status, its headers and its body. The last is the first job run again.
    answered: list = dataclasses.field(default_factory=list)
    # What the store's directory held once the server had stopped.
    left: list = None


@contextlib.contextmanager
def no_setting_from_outside():
    """The legs are made as a module's fixture, before any test's own
    fixtures clear the variables the reader and the client read: whatever
    the shell that runs the tests exports is cleared here."""
    with pytest.MonkeyPatch.context() as patched:
        for variable in (*stores.SETTINGS, "QF_REMOTE_TOKEN"):
            patched.delenv(variable, raising=False)
        yield


def the_day_on(place, hidden, workers, *, local: bool) -> Day:
    """Stores the frozen day in a place with the command line, runs both
    legs on it, and keeps what each gave: nothing is checked here but that
    each job ended well."""
    day = Day(place.backend, place.location, hidden)
    with stores.Exchange({("BTCUSDT", "1m"): jobs.golden_klines()}) as exchange:
        place.sync(exchange)
    day.lines = place.sql("SELECT DISTINCT exchange, symbol, interval FROM candles")
    day.held = [
        (int(opened), int(closed), *decimals, int(trades))
        for opened, closed, *decimals, trades in place.sql(
            "SELECT CAST(open_time_ms AS TEXT), CAST(close_time_ms AS TEXT), open, high, low, "
            "close, volume, CAST(trades AS TEXT) FROM candles ORDER BY open_time_ms"
        )
    ]
    if local:
        with qf.CandleReader(**place.arguments) as reader:
            day.reader = (reader.backend, reader.location)
            day.read = reader.load(MARKET)
        strategy = Watched(**PARAMS)
        # On the market the batch names.
        day.local = qf.run_backtest(day.read, strategy, SETTINGS)
        day.decisions = strategy.decisions
    # The command line's own run of the file: it reads the candles from the
    # store, and its worker is this interpreter.
    ran = jobs.here(
        place,
        workers,
        "--strategy",
        str(STRATEGY),
        "--entry",
        ENTRY,
        "--params",
        ",".join(f"{name}={value}" for name, value in PARAMS.items()),
        "--cash",
        EXPECTED["config"]["initial_cash"],
        "--fee-bps",
        EXPECTED["config"]["fee_bps"],
    )
    assert ran.returncode == 0, ran.stderr
    day.printed, day.complained = ran.stdout.splitlines(), ran.stderr
    with jobs.served(place, workers) as server:
        day.said = dict(server.said)
        client = qf.Client(f"http://127.0.0.1:{server.port}")
        paths = ["/version", "/v1/runtime", "/v1/markets", RANGE]
        for _ in range(2):
            job = client.backtest.submit(
                STRATEGY, entry=ENTRY, params=dict(PARAMS), market=MARKET, config=SETTINGS
            )
            assert job.wait(WITHIN).state == "succeeded", job.status.error_message
            result = job.result()
            root = f"/v1/backtests/{job.id}"
            day.jobs.append(
                Ran(
                    job,
                    result,
                    result.to_backtest_result(),
                    job.provenance(),
                    server.json("GET", f"{root}/provenance"),
                    list(job.stream_logs()),
                )
            )
            paths += [root, f"{root}/result", f"{root}/provenance", f"{root}/logs"]
            # Each file of the result, where the server's own listing has it.
            paths += [each["path"] for each in server.json("GET", f"{root}/result")["results"]]
        day.server_version, day.proto_version = client.server_version, client.proto_version
        day.plan = server.json("GET", RANGE)
        # Every route a client reads, as the server answers it, and the
        # first job run again from what it recorded.
        for method, path in [
            *[("GET", path) for path in [*paths, "/v1/backtests"]],
            ("POST", f"/v1/backtests/{day.jobs[0].job.id}/rerun"),
        ]:
            day.answered.append((f"{method} {path}", *server.request(method, path)))
    day.left = sorted(path.name for path in place.directory.iterdir())
    return day


@pytest.fixture(scope="module")
def sqlite_day(tmp_path_factory) -> Day:
    """The frozen day in a SQLite file, in a directory whose name no answer
    could hold by chance."""
    directory = tmp_path_factory.mktemp("parity") / f"store-{secrets.token_hex(8)}"
    directory.mkdir()
    place = stores.Place.sqlite(directory)
    with no_setting_from_outside():
        return the_day_on(
            place, (directory.name,), tmp_path_factory.mktemp("parity-workers"), local=True
        )


@pytest.fixture(scope="module")
def postgres_day(tmp_path_factory, storage_backends) -> Day:
    """The frozen day in a PostgreSQL database of its own, which a role of
    the test's own owns: the store's URL names that role and its password,
    which no line could hold by chance.

    Not the fixture the reader's tests ask for the server: the legs a server
    runs are legs of the SQLite-only build too, whose package opens no such
    store. The store is the binary's to open."""
    server = stores.server()
    if server is None:
        pytest.skip(f"{stores.POSTGRES_URL} is unset")
    directory = tmp_path_factory.mktemp("parity-postgres")
    role, password = f"qf_parity_{os.getpid()}", secrets.token_hex(16)
    with contextlib.ExitStack() as stack:
        server.query(f"CREATE ROLE {role} LOGIN PASSWORD '{password}'")
        # Dropped after its database, which it owns.
        stack.callback(server.query, f"DROP ROLE IF EXISTS {role}")
        database = stack.enter_context(stores.Database(server))
        server.query(f"ALTER DATABASE {database.name} OWNER TO {role}")
        parts = urllib.parse.urlsplit(database.url)
        opened_by = f"{role}:{password}@{parts.hostname}:{parts.port or 5432}"
        url = parts._replace(netloc=opened_by).geturl()
        place = stores.Place(
            "postgres",
            directory,
            {"storage": "postgres", "postgres_url": url},
            {"QF_STORAGE": "postgres", "QF_POSTGRES_URL": url},
            database.server.query,
        )
        place.location = f"postgres://{parts.hostname}:{parts.port or 5432}/{database.name}"
        hidden = (password, role, database.name, "postgres://")
        with no_setting_from_outside():
            return the_day_on(
                place,
                hidden,
                tmp_path_factory.mktemp("parity-workers"),
                local="postgres" in storage_backends,
            )


@pytest.fixture(params=BACKENDS)
def day(request) -> Day:
    """The frozen day on each store in turn."""
    return request.getfixturevalue(f"{request.param}_day")


@pytest.fixture
def local(day) -> Day:
    """The day on a store this build opens: the run made here is a leg."""
    if day.local is None:
        pytest.skip(f"the SQLite-only build opens no {day.backend} store")
    return day


@pytest.fixture(scope="module")
def encoder(page) -> dict:
    """The segment spec's own encoder, as the page writes it in Python:
    `payload` gives candles their payload, and `name` a payload its name."""
    (shown,) = page(SEGMENT_SPEC).fences("python")
    names = {}
    exec(compile(shown, SEGMENT_SPEC, "exec"), names)
    return names


@pytest.fixture(scope="module")
def segments(page, encoder) -> list[dict]:
    """The segments that hold the frozen day, written here from the
    dataset's file with the spec's own encoder: one for each window that
    holds a candle, as a provenance writes a segment."""
    (bars,) = [line for line in page(SEGMENT_SPEC).section("window bars") if line.strip()]
    window = int(bars) * stores.MINUTE
    made = []
    for _, rows in itertools.groupby(ROWS, key=lambda row: int(row["open_time_ms"]) // window):
        candles = [candle_of(row) for row in rows]
        made.append(
            {
                "hash": encoder["name"](encoder["payload"](candles)),
                "first_open_ms": candles[0]["open_time_ms"],
                "last_open_ms": candles[-1]["open_time_ms"],
                "bar_count": len(candles),
            }
        )
    return made


def frozen_inputs(segments: list[dict], proto_version: int) -> dict:
    """What a job of the goldens' bundle over the frozen day ran on, written
    from the frozen files and the runtime of this run, as the protocol
    writes a provenance's inputs: the market as the wire has written one
    since the product lines, the venue by its name with its family beside
    it."""
    return {
        "code_hash": CODE_HASH,
        "data": {
            **jobs.MARKET,
            "start_open_ms": FIRST,
            "end_open_ms": LAST,
            "bar_count": len(ROWS),
            "segments": segments,
        },
        "backtest": EXPECTED["config"],
        "runtime": {"engine": qf.ENGINE_VERSION, "python": PYTHON, "deps": {}},
        "proto_version": proto_version,
    }


# What the contract is measured with.


def test_the_frozen_files_are_the_ones_the_goldens_page_pins(page, quoted):
    pinned = {quoted(name): quoted(digest) for name, digest in page(PAGE).rows("frozen")}
    assert pinned == {
        name: hashlib.sha256((GOLDEN / name).read_bytes()).hexdigest()
        for name in ("candles.csv", "sma_cross.json")
    }
    # The results are of these candles, and of the run every leg makes.
    dataset = EXPECTED["dataset"]
    assert dataset["sha256"] == pinned["candles.csv"]
    assert (len(ROWS), FROZEN[0][0], FROZEN[-1][0]) == (dataset["candles"], FIRST, LAST)
    assert dataset["market"] == {"exchange": "binance_spot", "symbol": "BTCUSDT", "interval": "1m"}
    assert EXPECTED["strategy"] == {"name": SmaCross.name, "params": {"fast": 20, "slow": 50}}
    assert EXPECTED["config"] == {
        "initial_cash": "10000",
        "fee_bps": "10",
        "close_out_at_end": True,
    }
    # A price keeps the eight decimal places the exchange wrote it with, and
    # a bar in which nothing traded its volume of zero: what a store or a
    # reader that normalized a decimal would lose.
    assert ROWS[0]["open"] == "82499.72000000"
    assert any(row["volume"] == "0.00000000" for row in ROWS)


def test_the_segment_specs_own_encoder_gives_the_specs_shared_cases_their_names(
    page, repository, encoder
):
    # The encoder that names the segments here is the one the spec shows a
    # reader, run as it is written: it gives the page's worked example its
    # name, and every shared case its payload and its name.
    spec = page(SEGMENT_SPEC)
    example = json.loads("\n".join(spec.section("worked example candles")[1:-1]))
    (named,) = [line.strip() for line in spec.section("worked example hash") if line.strip()]
    assert encoder["name"](encoder["payload"](example)) == named
    shared = json.loads(
        (repository / "tests" / "fixtures" / "segment_cases.json").read_text("utf-8")
    )
    assert shared["format"] == 1 and len(shared["cases"]) == 8
    for case in shared["cases"]:
        payload = encoder["payload"](case["candles"])
        assert payload.hex() == case["payload_hex"], case["name"]
        assert encoder["name"](payload) == case["hash"], case["name"]


def test_the_frozen_day_is_two_windows_of_candles_and_so_two_segments(segments):
    # The day runs from noon to noon: its first half is a window a store
    # packs into a segment, and its second the bars no store has packed yet.
    assert [each["bar_count"] for each in segments] == [720, 720]
    assert (segments[0]["first_open_ms"], segments[-1]["last_open_ms"]) == (FIRST, LAST)
    assert segments[1]["first_open_ms"] == segments[0]["last_open_ms"] + stores.MINUTE
    assert all(re.fullmatch(r"sha256:[0-9a-f]{64}", each["hash"]) for each in segments)
    assert segments[0]["hash"] != segments[1]["hash"]


# The run made here.


def test_a_store_holds_the_frozen_candles_as_the_text_the_exchange_wrote(day):
    # One series, on the product line the goldens name, and every decimal
    # the text the dataset has: its trailing zeros are part of what a
    # segment hashes and of the prices a trade copies.
    assert day.lines == [["binance_spot", "BTCUSDT", "1m"]]
    assert day.held == FROZEN


def test_a_reader_gives_the_frozen_candles_digit_for_digit_from_each_store(local):
    assert local.reader == (local.backend, local.location)
    batch = local.read
    assert type(batch) is qf.CandleBatch and len(batch) == len(FROZEN) == 1440
    assert batch.market == MARKET
    assert as_text(batch) == FROZEN
    assert all(type(value) is Decimal for value in batch.close + batch.volume)


def test_a_run_made_here_over_each_stores_candles_is_the_goldens_digit_for_digit(local, as_given):
    # The strategy decided as the Rust one did on every bar.
    recorded = [TARGETS[decision] for decision in EXPECTED["decisions"]]
    assert len(local.decisions) == len(recorded) == 1440
    differs = [
        (bar, made, given)
        for bar, (made, given) in enumerate(zip(local.decisions, recorded, strict=True))
        if made is not given
    ]
    assert differs == []
    # The trade list, the final equity and the drawdown, each amount as the
    # text of its decimal; then the rest of the result, the return and the
    # equity at every bar among it.
    given, expected = as_given(local.local), EXPECTED["result"]
    assert given["trades"] == expected["trades"]
    assert given["final_equity"] == expected["final_equity"] == "9921.202457428483046329087897"
    assert given["max_drawdown_pct"] == expected["max_drawdown_pct"]
    assert given["max_drawdown_pct"] == "1.8091109103945370264444945700"
    assert given["equity_curve"] == expected["equity_curve"]
    assert given == expected
    assert (len(local.local.trades), len(local.local.equity_curve)) == (15, 1440)


# The run the command line made.


def test_the_command_lines_own_run_over_each_stores_candles_prints_the_goldens_report(day):
    # The report: the strategy by its entry, the summary and the last five
    # trades, every amount the text of the frozen file's decimal.
    lines = day.printed
    report = lines[lines.index(f"strategy: {ENTRY}") :]
    assert report == jobs.golden_report(ENTRY)
    expected = EXPECTED["result"]
    assert report[1] == f"final_equity: {expected['final_equity']}"
    assert report[1] == "final_equity: 9921.202457428483046329087897"
    assert report[3] == f"max_drawdown_pct: {expected['max_drawdown_pct']}"
    assert len(report) == 5 + 5 and expected["trade_count"] == 15
    # What it ran: the day's bars as its store holds them, and the bundle a
    # client submits of the same file, under the code hash written here.
    said = dict(line.split(": ", 1) for line in lines[: lines.index(report[0])])
    assert said["range"] == f"{stores.rfc3339(FIRST)} to {stores.rfc3339(LAST)}"
    assert said["bundle"] == f"{CODE_HASH} ({len(jobs.canonical_tar(BUNDLE))} bytes)"
    assert said["progress"] == f"{len(ROWS)} of {len(ROWS)} bars"
    # Its runtime is the one a server's worker offers: this interpreter,
    # and the engine this package is.
    assert said["runtime"] == day.said["job_runtime"]
    assert said["runtime"].startswith(f"python {PYTHON}, engine {qf.ENGINE_VERSION}")
    # The strategy wrote nothing, and the run complained of nothing.
    assert not [line for line in lines if line.startswith("log: ")]
    assert day.complained == ""
    # A job's summary on the same store says what the report says.
    metrics = day.jobs[0].result.metrics
    assert report[1:5] == [
        f"{name}: {metrics[name] if name == 'trade_count' else format(metrics[name], 'f')}"
        for name in jobs.METRICS[1:]
    ]


# The run a server made.


def test_a_job_on_each_store_is_the_goldens_digit_for_digit(day, as_given):
    expected = EXPECTED["result"]
    summary = {field: expected[field] for field in jobs.METRICS}
    assert len(day.jobs) == 2
    for ran in day.jobs:
        assert ran.job.status.state == "succeeded"
        # The trade list, the final equity and the drawdown, each amount as
        # the text of its decimal; then the rest of the result.
        given = as_given(ran.whole)
        assert given["trades"] == expected["trades"]
        assert given["final_equity"] == expected["final_equity"]
        assert given["max_drawdown_pct"] == expected["max_drawdown_pct"]
        assert given["equity_curve"] == expected["equity_curve"]
        assert given == expected
        # The summary a client reads before it downloads a table says the
        # same, every amount an exact decimal.
        metrics = ran.result.metrics
        assert all(type(metrics[name]) is Decimal for name in jobs.METRICS[:-1])
        assert {
            name: value if name == "trade_count" else format(value, "f")
            for name, value in metrics.items()
        } == summary
        # The strategy wrote nothing, and so its job's log holds nothing.
        assert ran.lines == []
    # The two jobs produced the same three files, byte for byte.
    one, other = day.jobs
    assert [each.name for each in one.result.files] == ["metrics", "trades", "equity"]
    assert one.result.files == other.result.files
    assert one.whole == other.whole


def test_a_run_made_here_and_a_run_a_server_made_are_one_result(local, as_given):
    # Each is the goldens', and so each is the other: said outright, as the
    # package's own type and as the text of every amount.
    for ran in local.jobs:
        assert type(ran.whole) is type(local.local) is qf.BacktestResult
        assert ran.whole == local.local
        assert as_given(ran.whole) == as_given(local.local)


def test_two_submissions_of_the_same_file_are_one_bundle_under_one_code_hash(day):
    one, other = day.jobs
    assert one.job.id != other.job.id
    # The client named the bundle before it uploaded it, each time alike,
    # and the server recorded each job under that name.
    assert one.job.status.bundle == other.job.status.bundle
    assert one.provenance.code_hash == other.provenance.code_hash == one.job.status.bundle
    # It is the name a builder on the standard library gives the strategy's
    # file beside the manifest in its one form.
    assert one.provenance.code_hash == CODE_HASH
    assert BUNDLE["sma_cross.py"] == STRATEGY.read_bytes()


def test_what_a_job_ran_on_is_the_frozen_files_and_its_runtime_under_one_identity(day, segments):
    inputs = frozen_inputs(segments, day.proto_version)
    identity = identity_of(inputs)
    for ran in day.jobs:
        # Member for member, and so nothing beside them: no store, no
        # connection, no job and no time is any part of what a job ran on.
        assert ran.recorded["inputs"] == inputs
        assert ran.recorded["identity"] == identity
        assert ran.recorded["strategy"] == {"entry": ENTRY, "params": PARAMS}
        # And as the client gives it, in the package's own types, with the
        # identity it took again itself.
        provenance = ran.provenance
        assert provenance.identity == identity
        assert provenance.job_id == ran.job.id
        assert provenance.market == MARKET == ran.job.status.market
        assert (provenance.start_open_ms, provenance.end_open_ms) == (FIRST, LAST)
        assert provenance.bar_count == len(FROZEN)
        assert [
            (each.hash, each.first_open_ms, each.last_open_ms, each.bar_count)
            for each in provenance.segments
        ] == [tuple(each.values()) for each in segments]
        assert provenance.config == SETTINGS == ran.job.status.config
        assert (provenance.engine, provenance.python) == (qf.ENGINE_VERSION, PYTHON)
        assert provenance.deps == {} and provenance.proto_version == day.proto_version
        assert (provenance.entry, provenance.params) == (ENTRY, PARAMS)
        assert provenance.results == ran.result.files
        # Where it was recorded is the store's, and no input.
        assert provenance.backend == ran.recorded["recorded"]["backend"] == day.backend
        assert provenance.schema_version == ran.recorded["recorded"]["schema_version"]
    # Two jobs of one submission share everything the identity covers, and
    # are two jobs still.
    one, other = day.jobs
    assert one.provenance.identity == other.provenance.identity
    assert one.provenance.segments == other.provenance.segments
    assert one.provenance != other.provenance


def test_a_server_reads_from_its_store_the_candles_the_reader_does(day, segments):
    # The day as the server's history gives it: its first half as the
    # segment a sync packed, under the name the spec's encoder gives the
    # file's candles, and its second as the bars no refresh has packed yet,
    # each read from the store, digit for digit.
    plan = day.plan
    assert {name: plan[name] for name in jobs.MARKET} == jobs.MARKET
    (packed,) = plan["segments"]
    assert (packed["hash"], packed["range"]) == (
        segments[0]["hash"],
        {name: segments[0][name] for name in ("first_open_ms", "last_open_ms", "bar_count")},
    )
    assert [tuple(bar.values()) for bar in plan["tip"]] == FROZEN[720:]
    assert list(plan["tip"][0]) == list(candle_of(ROWS[0]))


def rerun_of(day: Day) -> dict:
    """What the server answered when the day's first job was run again."""
    route, status, _, body = day.answered[-1]
    assert route.startswith("POST ") and status == 200, (route, status, body[:300])
    return json.loads(body)


def test_a_job_runs_again_from_what_it_recorded_to_the_same_result(day, segments):
    report, first = rerun_of(day), day.jobs[0]
    assert report["verdict"] == "verified", report
    assert report["job_id"] == first.job.id
    assert report["identity"] == identity_of(frozen_inputs(segments, day.proto_version))
    assert report["runtime"] == {"engine": qf.ENGINE_VERSION, "python": PYTHON, "deps": {}}
    produced = [(each.name, each.hash) for each in first.result.files]
    assert [(each["name"], each["recorded"]) for each in report["results"]] == produced
    assert [(each["name"], each["rerun"]) for each in report["results"]] == produced


# Every leg, and the two stores.


def test_every_leg_runs_one_dataset_one_strategy_and_one_engine_on_one_spot_line(day):
    # One product line, in each form the adopted identity writes it: the
    # store's own name for it, the package's market, and on the wire the
    # venue by its name with its family beside it.
    assert day.lines == [[str(MARKET.exchange), str(MARKET.symbol), str(MARKET.interval)]]
    assert (str(MARKET.exchange), str(MARKET.category)) == ("binance_spot", "spot")
    assert MARKET.exchange == qf.ExchangeId.BINANCE_SPOT
    assert f"{jobs.MARKET['exchange']}_{jobs.MARKET['category']}" == str(MARKET.exchange)
    assert (jobs.MARKET["symbol"], jobs.MARKET["interval"]) == (
        str(MARKET.symbol),
        str(MARKET.interval),
    )
    if day.read is not None:
        assert day.read.market == MARKET and day.read.market.category == MARKET.category
    for ran in day.jobs:
        assert ran.job.status.market == MARKET == ran.provenance.market
        assert {name: ran.recorded["inputs"]["data"][name] for name in jobs.MARKET} == jobs.MARKET
        # No order reached an exchange: a trade's two order IDs, text since
        # the venues' IDs are, are none, as the goldens write them.
        assert {(trade.entry_order_id, trade.exit_order_id) for trade in ran.whole.trades} == {
            (None, None)
        }
        # One strategy, with the same two windows: the file the run made
        # here imported is the one the bundle carries.
        assert (ran.provenance.entry, ran.provenance.params) == (ENTRY, PARAMS)
        assert ran.provenance.code_hash == CODE_HASH
        # One engine: the package's own, the one that ran the bundle, and
        # the server's.
        assert ran.provenance.engine == qf.ENGINE_VERSION == day.server_version
        assert ran.provenance.python == PYTHON
    assert day.said["job_runtime"].startswith(f"python {PYTHON}, engine {qf.ENGINE_VERSION}")
    assert day.said["storage"] == f"{day.backend} {day.location}"


# Everything a `Provenance` holds, by whether the two stores give it alike:
# what a job ran on, what it produced and the schema both stores are at; and
# what is a job's own, or says which store recorded it.
ALIKE = [
    "identity",
    "code_hash",
    "market",
    "start_open_ms",
    "end_open_ms",
    "bar_count",
    "segments",
    "config",
    "engine",
    "python",
    "deps",
    "proto_version",
    "entry",
    "params",
    "results",
    "schema_version",
]
OWN = ["job_id", "backend", "recorded_at_ms"]


def test_the_two_stores_tell_the_frozen_day_alike_but_for_which_recorded_a_job(
    sqlite_day, postgres_day
):
    one, other = sqlite_day, postgres_day
    assert (one.backend, other.backend) == ("sqlite", "postgres")
    # The candles, as each store holds them and as the reader gives them.
    assert one.lines == other.lines and one.held == other.held
    if other.read is not None:
        assert one.read == other.read and as_text(one.read) == as_text(other.read)
        # The run made here.
        assert one.local == other.local and one.decisions == other.decisions
    # The runs a server made: the result, its three files by their hashes
    # and sizes, and everything of a provenance but the job's own name, when
    # it was recorded and by which backend.
    published = sorted(name for name in dir(qf.Provenance) if not name.startswith("_"))
    assert published == sorted(ALIKE + OWN)
    for ran, same in zip(one.jobs, other.jobs, strict=True):
        assert ran.whole == same.whole
        assert ran.result.metrics == same.result.metrics
        assert ran.result.files == same.result.files
        for field in ALIKE:
            assert getattr(ran.provenance, field) == getattr(same.provenance, field), field
        assert ran.recorded["inputs"] == same.recorded["inputs"]
        assert ran.recorded["strategy"] == same.recorded["strategy"]
        assert (ran.provenance.backend, same.provenance.backend) == ("sqlite", "postgres")
        assert ran.provenance.job_id != same.provenance.job_id
    # The command line's own run printed the same on each: what its worker
    # offers and enforces, the range, the bundle and the report, line for
    # line. How far a run had come when it was last looked at is the
    # moment's, and no part of what it ran on or made.
    said = [[line for line in day.printed if not line.startswith("progress: ")] for day in (one, other)]
    assert said[0] == said[1] and len(said[0]) == 4 + 10
    # History's plan of the day, the stored size of its segment among it,
    # and a run made again, but for the job it names.
    assert one.plan == other.plan
    assert {**rerun_of(one), "job_id": None} == {**rerun_of(other), "job_id": None}
    assert (one.server_version, one.proto_version) == (other.server_version, other.proto_version)
    # A server on PostgreSQL makes no file where it runs, and a reader none.
    assert other.left == [] and one.left[0] == "market.sqlite"


def test_no_answer_says_where_a_store_lives_or_what_opens_it(day):
    # The values are the store's own, and none could be met by chance: the
    # directory of a SQLite file; a PostgreSQL role, its password and the
    # database it owns, and the scheme a URL of one starts with.
    assert all(len(hidden) >= 10 for hidden in day.hidden), day.backend
    if day.backend == "postgres":
        _, role, database, _ = day.hidden
        assert role.startswith("qf_parity_") and day.location.endswith(f"/{database}")
    # Every route a client reads, a job run again among them: the body and
    # the headers of each.
    assert len(day.answered) == 4 + 2 * 7 + 2
    for route, status, headers, body in day.answered:
        assert status == 200, (route, status, body[:300])
        for hidden in day.hidden:
            assert hidden.encode() not in body, route
            assert hidden not in repr(headers), route
    # And what a client holds of each job, as it shows it.
    for ran in day.jobs:
        shown = repr(
            [
                ran.job,
                ran.job.status,
                ran.result,
                ran.result.files,
                ran.provenance,
                ran.provenance.segments,
                ran.provenance.params,
                ran.recorded,
            ]
        )
        assert not [hidden for hidden in day.hidden if hidden in shown], shown[:300]
    # Nor does what the command line printed of its own run, or wrote to
    # its standard error.
    shown = "\n".join(day.printed) + day.complained
    assert not [hidden for hidden in day.hidden if hidden in shown], shown[:300]
    # All a server says of its store to a client is which backend recorded a
    # job. Where it lives is said to whoever started the server, and what
    # opens it to nobody.
    assert {ran.provenance.backend for ran in day.jobs} == {day.backend}
    if day.backend == "postgres":
        password, role, _, _ = day.hidden
        said = repr(day.said)
        assert password not in said and role not in said and day.location in said


# The pages.


def test_the_page_names_every_leg_and_the_test_of_every_clause(page, quoted):
    read = page(PAGE)
    assert [quoted(leg) for leg, _, _ in read.rows("parity legs")] == LEGS
    # Every test of the contract is a clause the page states, and every
    # clause names its test.
    clauses = [quoted(test) for _, test in read.rows("parity contract")]
    of_the_pages = {
        test_the_page_names_every_leg_and_the_test_of_every_clause.__name__,
        test_the_readme_states_the_contract_and_points_to_its_test_and_its_page.__name__,
    }
    here = [
        name
        for name, value in globals().items()
        if name.startswith("test_") and callable(value) and name not in of_the_pages
    ]
    assert clauses == here
    said = " ".join(read.text.split())
    assert "`quantforge-py/tests/test_parity.py`" in said
    # No page leaves the contract, or the command line's own run, to a
    # later story any more.
    for name in (PAGE, "docs/ci.md", "docs/python-package.md", "docs/python-jobs.md"):
        assert "QUA-458" not in page(name).text, name
    for name in (PAGE, "docs/ci.md", "docs/python-package.md", "docs/python-worker.md"):
        assert "QUA-461" not in page(name).text, name


def test_the_readme_states_the_contract_and_points_to_its_test_and_its_page(page, repository):
    readme = page(README)
    said = " ".join(readme.text.split())
    (stated,) = re.findall(r"\*\*([^*]*parity contract[^*]*)\*\*", said)
    assert stated.endswith(".")
    # What PyPI shows links to the repository: the test, and the page that
    # states every clause of it.
    blob = "https://github.com/quantforge-rs/quantforge/blob/main/"
    assert f"({blob}quantforge-py/tests/test_parity.py)" in said
    assert f"({blob}{PAGE}#the-parity-contract)" in said
    assert (repository / "quantforge-py" / "tests" / "test_parity.py").is_file()
    assert "## The parity contract" in page(PAGE).lines
    # It names both stores and both ways a run is made, and no tolerance.
    paragraph = said[said.index(f"**{stated}**") :].split(f"{PAGE}#the-parity-contract)")[0]
    for named in (
        "SQLite",
        "PostgreSQL",
        "`run_backtest`",
        "`CandleReader`",
        "`quantforge backtest --strategy`",
        "`quantforge serve run`",
        "`client.backtest.submit`",
    ):
        assert named in paragraph, named
    assert "never as a float" in paragraph and "never within a tolerance" in paragraph
