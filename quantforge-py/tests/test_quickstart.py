"""The README's quickstart, run as its reader runs it: from the first candle
downloaded, through a strategy written in Python and its backtest, to the bot
that trades it in dry-run.

Every command is the page's, word for word, and is run in the page's order,
each on what the ones before it left. What the page has its reader fetch or
build is what these tests stand on already: for the checkout, a directory
that holds nothing but the strategy's file, with the text the page shows; for
the environment the page builds, the interpreter the tests run on, which
holds the package under test; and for the exchange, one that answers on this
machine (`stores.Exchange`). What a command prints is what the page shows,
but for what only the market's own prices make: those are held to a run of
the same strategy here.

The page's strategy is `examples/crossover.py`, which the pages under `docs/`
submit and run as well. It is held to the goldens: it trades by the rule
their strategy has, so it makes their trades, digit for digit."""

import os
import shlex
import subprocess
import sys
from decimal import Decimal

import pytest

import jobs
import quantforge_py as qf
import stores

PAGE = "README.md"

# What the page has its reader run to fetch the checkout and to build the
# Python that runs strategies.
FETCHED = "git clone https://github.com/quantforge-rs/quantforge\ncd quantforge\n"
BUILT = (
    "python3 -m venv .venv\n"
    ".venv/bin/pip install ./quantforge-py\n"
    "export QF_PYTHON=.venv/bin/python\n"
)

# The first minute the page downloads, 2026-11-10T00:00:00Z, how many it does,
# and how many more have closed by the time its bot runs.
FIRST = 1_794_268_800_000
DOWNLOADED = 2 * 1440 + 1
SINCE = 30

MARKET = qf.MarketId("binance_spot", "BTCUSDT", "1m")

# The cash and the fee a backtest by the command line starts from, where no
# flag names others, with a position left open closed out as it ends.
DEFAULTS = qf.BacktestConfig(
    initial_cash=Decimal(10000), fee_bps=Decimal(10), close_out_at_end=True
)

# The manifest the command line writes for the page's strategy, for a Python
# of its output's version.
MANIFEST = (
    f'format = 1\nentry = "{jobs.EXAMPLE_ENTRY}"\nengine = "=={qf.ENGINE_VERSION}"\n'
    'python = "3.11"\n\n[params]\nfast = 20\nslow = 50\n'
)


def fences(lines: list[str]) -> list[tuple[str, str]]:
    """Every fence of a page's lines, in their order: its language and its
    text."""
    found, inside = [], None
    for line in lines:
        if inside is None and line.startswith("```"):
            inside = (line.removeprefix("```"), [])
        elif inside is not None and line == "```":
            found.append((inside[0], "".join(f"{each}\n" for each in inside[1])))
            inside = None
        elif inside is not None:
            inside[1].append(line)
    assert inside is None, "a fence is left open"
    return found


@pytest.fixture
def quickstart(page) -> list[tuple[str, str]]:
    """The fences of the page's quickstart."""
    lines = page(PAGE).lines
    return fences(lines[lines.index("## 🚀 Quickstart") : lines.index("## 📚 Cookbook")])


def words(command: str) -> list[str]:
    """What a `cargo run --` command of the page hands the binary."""
    program = "cargo run -- "
    assert command.startswith(program) and command.count("cargo") == 1, command
    return shlex.split(command.removeprefix(program).replace("\\\n", " "))


def market(minutes: int) -> list[list]:
    """That many minutes from the page's first on, at the prices of the
    goldens' day over and over."""
    day = jobs.golden_klines()
    rows = []
    for index in range(minutes):
        opened = FIRST + index * stores.MINUTE
        row = list(day[index % len(day)])
        row[0], row[6] = opened, opened + stores.MINUTE - 1
        rows.append(row)
    return rows


def keys(printed: str) -> list[str]:
    return [line.split(": ", 1)[0] for line in printed.splitlines()]


def test_the_quickstart_runs_as_written_from_the_first_candle_to_the_bots_dry_run(
    quickstart, as_given, tmp_path
):
    # The page's fences: what it has its reader fetch and build, the
    # strategy's file, and its commands, each before what it prints.
    assert [language for language, _ in quickstart] == [
        *["bash"],
        *["bash", "text"],
        *["bash", "text"],
        *["bash", "python"],
        *["bash", "text"],
        *["bash", "text"],
    ]
    texts = [text for _, text in quickstart]
    fetched, sync, synced, validate, valid, built, strategy, backtest, report, trade, traded = texts
    assert (fetched, built) == (FETCHED, BUILT)

    checkout, scratch = tmp_path / "quantforge", tmp_path / "scratch"
    (checkout / "examples").mkdir(parents=True)
    scratch.mkdir()
    (checkout / "examples" / "crossover.py").write_bytes(strategy.encode())

    with stores.Exchange({("BTCUSDT", "1m"): market(DOWNLOADED + SINCE)}, rules=True) as exchange:
        environment = {
            name: os.environ[name] for name in ("PATH", "SYSTEMROOT") if name in os.environ
        }
        environment.update(
            QF_PYTHON=sys.executable, QF_BASE_URL=exchange.base_url, QF_LOG="error"
        )
        environment.update({name: str(scratch) for name in ("TMPDIR", "TMP", "TEMP")})

        def ran(command: str, *more: str) -> str:
            done = subprocess.run(
                [str(stores.binary()), *words(command), *more],
                cwd=checkout,
                env=environment,
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                encoding="utf-8",
                timeout=jobs.PATIENCE,
            )
            assert (done.returncode, done.stderr) == (0, ""), (command, done)
            return done.stdout

        # The candles are downloaded, into the store the page names, and the
        # series is whole.
        assert ran(sync) == synced
        assert (checkout / "data" / "market.sqlite").is_file()
        assert ran(validate) == valid

        # The backtest prints the report of the same strategy run here over
        # the store the download left; what the worker says comes before it.
        with qf.CandleReader(db=str(checkout / "data" / "market.sqlite")) as reader:
            candles = reader.load(MARKET)
        assert len(candles) == DOWNLOADED
        here = as_given(qf.run_backtest(candles, jobs.example()(fast=20, slow=50), DEFAULTS))
        printed = ran(backtest)
        lines = printed[printed.index("strategy: ") :].splitlines()
        shown = report.splitlines()
        assert lines[: len(shown)] == [
            f"strategy: {jobs.EXAMPLE_ENTRY}",
            *[
                f"{field}: {here[field]}"
                for field in ("final_equity", "total_return_pct", "max_drawdown_pct", "trade_count")
            ],
        ]
        assert keys(report) == keys("\n".join(lines[: len(shown)])) and shown[0] == lines[0]
        assert here["trade_count"] > 5
        # "The last five trades follow. Run it again: every digit is the same."
        assert [line.split(": ")[0] for line in lines[len(shown) :]] == ["trade"] * 5
        again = ran(backtest)
        assert again[again.index("strategy: ") :] == printed[printed.index("strategy: ") :]

        # The bot takes up the bars that closed since, after a warm-up on the
        # stored ones, and can send no order. The page's reader stops it with
        # Ctrl-C; here it stops after its first poll.
        bot = ran(trade, "--max-loops", "1")
        assert set(exchange.requests) == {"/api/v3/exchangeInfo", "/api/v3/klines"}
    summary = bot[bot.index("run_id: ") :]
    assert keys(summary) == keys(traded)
    said = dict(line.split(": ", 1) for line in summary.splitlines())
    assert said["processed_bars"] == str(SINCE)
    last = stores.rfc3339(FIRST + (DOWNLOADED + SINCE - 1) * stores.MINUTE)
    assert said["last_processed_open_time"] == last
    # Nothing is left of any worker.
    assert list(scratch.iterdir()) == []


def test_the_page_shows_the_file_of_the_checkout_and_the_bundle_it_makes(quickstart, page):
    ((_, strategy),) = [fence for fence in quickstart if fence[0] == "python"]
    assert strategy.encode() == jobs.EXAMPLE.read_bytes()
    # The manifest the page shows for a directory is the one the command
    # line writes for the file, and the bundle both outputs name is what a
    # builder on the standard library makes of the two.
    readme = page(PAGE)
    assert readme.fences("toml")[0] == MANIFEST
    tar = jobs.canonical_tar(
        {"quantforge.toml": MANIFEST.encode(), "crossover.py": jobs.EXAMPLE.read_bytes()}
    )
    named = f"bundle: {jobs.code_hash(tar)} ({len(tar)} bytes"
    shown = [line for line in readme.lines if line.startswith("bundle: ")]
    assert shown == [f"{named})", f"{named}, stored)"]


def test_the_pages_strategy_makes_the_goldens_trades_digit_for_digit(as_given):
    fields = ("open", "high", "low", "close", "volume")
    candles = [
        qf.Candle(
            open_time_ms=row[0],
            close_time_ms=row[6],
            trades=row[8],
            **{field: Decimal(text) for field, text in zip(fields, row[1:6], strict=True)},
        )
        for row in jobs.golden_klines()
    ]
    assert jobs.GOLDEN_SETTINGS["initial_cash"] == str(DEFAULTS.initial_cash)
    strategy = jobs.example()(fast=20, slow=50)
    result = qf.run_backtest(candles, strategy, DEFAULTS, market=MARKET)
    assert as_given(result) == jobs.golden()["result"]
