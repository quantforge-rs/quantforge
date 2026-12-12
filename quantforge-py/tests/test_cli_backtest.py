"""A Python strategy run by the command line itself: `quantforge backtest
--strategy --python` this interpreter, over the candles a store of either
backend holds (docs/python-worker.md, "A run by the command line").

The command reads the candles from its store and runs the strategy's bundle
in a worker of its own, the one `serve run --job-python` starts for a job:
the package under test, in the interpreter the tests run on. So the goldens'
SMA cross, run here from the command line on SQLite and on PostgreSQL,
prints their report digit for digit, the report a server's job gives; the
strategy the crate's own tests name runs here as its double does there; a
strategy that raises ends the run with its traceback printed; what a
strategy writes is printed as it runs; an import a bundle may not make is
refused in the words a server's worker refuses it with; a directory's own
manifest is held to the runtime that runs it; the sandbox is a server's
worker's, with no limit on the run; the worker holds nothing of the store,
its URL or an exchange credential of the command's; an interpreter without
the package is named with what to install; Ctrl-C stops the run and its
worker, and so does an output that can no longer be written; a strategy
that writes far ahead of what is read is told how many lines were left out;
and the page says what differs between a server's job and a run here."""

import contextlib
import json
import os
import pathlib
import re
import secrets
import signal
import subprocess
import sys
import threading
import time
import urllib.parse
import venv

import pytest

import jobs
import quantforge_py as qf
import stores

# The goldens' frozen day: 1,440 minutes from noon.
FIRST = stores.NOON
PYTHON = "%d.%d" % sys.version_info[:2]

# Set to 1 where the workers' sandbox has to hold, as on CI's Linux legs.
SANDBOX_REQUIRED = "QUANTFORGE_TEST_SANDBOX_REQUIRED"

# The goldens' strategy, as the command line is given it.
GOLDEN = [
    "--strategy",
    str(jobs.GOLDEN / "sma_cross.py"),
    "--entry",
    "sma_cross.py:SmaCross",
    "--params",
    "fast=20,slow=50",
]

# A strategy that holds nothing, for runs whose strategy is not the point.
HOLD = """
import quantforge_py as qf


class Hold(qf.Strategy):
    def on_bar(self, ctx, bar):
        return None
"""


def scratch(tmp_path) -> pathlib.Path:
    """Where a run's worker makes its scratch directory."""
    directory = tmp_path / "scratch"
    directory.mkdir(exist_ok=True)
    return directory


def with_minutes(place, count=30):
    """The place, holding the first `count` minutes of the goldens' day."""
    with stores.Exchange({("BTCUSDT", "1m"): jobs.golden_klines()[:count]}) as exchange:
        place.sync(exchange)
    return place


def written(tmp_path, source: str, name: str = "strategy.py") -> list[str]:
    """A strategy's file, written for the test, as the flags that name it
    and its class `Hold`."""
    directory = tmp_path / "strategies"
    directory.mkdir(exist_ok=True)
    (directory / name).write_bytes(jobs.strategy_file(source))
    return ["--strategy", str(directory / name), "--entry", f"{name}:Hold"]


def said(ran) -> dict[str, str]:
    """What a run printed before its report, by key; the last of a key that
    is printed more than once."""
    return dict(line.split(": ", 1) for line in ran.stdout.splitlines() if ": " in line)


def logged(ran, level=None) -> list[str]:
    """The lines of the run's log, as it printed them: those at `level`, or
    at `info` where none is named."""
    prefix = "log: " if level is None else f"log: {level}: "
    lines = [line for line in ran.stdout.splitlines() if line.startswith(prefix)]
    if level is None:
        lines = [line for line in lines if not line.startswith(("log: warning: ", "log: error: "))]
    return [line.removeprefix(prefix) for line in lines]


def offered(ran) -> dict[str, str]:
    """The packages the run's runtime offers, each at its version."""
    return dict(each.split(" ", 1) for each in said(ran)["runtime"].split(", ")[2:])


# How long a test waits for what a run it follows says or does next. Well
# under the minute after which pytest ends the whole session.
WITHIN = 20


@contextlib.contextmanager
def begun(place, tmp_path, source: str):
    """A run of the strategy `source`, begun and followed by the test, which
    reads its output as it comes. The run is killed when the block ends, if
    it still runs."""
    environment = {name: os.environ[name] for name in ("PATH", "SYSTEMROOT") if name in os.environ}
    environment.update(place.variables)
    for variable in ("TMPDIR", "TMP", "TEMP"):
        environment[variable] = str(scratch(tmp_path))
    command = [str(stores.binary()), "--log-level", "error", "backtest", "--symbol", "BTCUSDT"]
    command += ["--python", sys.executable, *written(tmp_path, source)]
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
    """Kills the run where the block has not ended within `seconds`. A read
    of a run's output waits for the run, which has no limit of its own: this
    ends the run, and the read with it, and the test fails on what it read."""
    gives_up = threading.Timer(seconds, process.kill)
    gives_up.start()
    try:
        yield
    finally:
        gives_up.cancel()


def worker_named(process) -> int:
    """The process of the run's worker, which its strategy prints first as
    `worker <pid>`."""
    read = []
    with held_to(process):
        for line in process.stdout:
            if line.startswith("log: worker "):
                return int(line.split()[2])
            read.append(line)
        raise AssertionError(
            f"the run named no worker: it printed {read} and failed with {process.stderr.read()!r}"
        )


def gone(pid: int) -> bool:
    """Whether no process `pid` runs: asked by its number, as POSIX answers."""
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return True
    return False


def wait_gone(worker: int, what: str) -> None:
    """Waits for the worker's process to be gone, and fails where it is not
    within `WITHIN` seconds."""
    deadline = time.monotonic() + WITHIN
    while not gone(worker):
        assert time.monotonic() < deadline, f"worker {worker} {what}"
        time.sleep(0.02)


def test_the_command_line_runs_the_goldens_strategy_here_and_prints_their_report(place, tmp_path):
    with stores.Exchange({("BTCUSDT", "1m"): jobs.golden_klines()}) as exchange:
        place.sync(exchange)
    ran = jobs.here(place, scratch(tmp_path), *GOLDEN)
    assert ran.returncode == 0, ran.stderr
    lines = ran.stdout.splitlines()
    # The report is the goldens', every amount the text of its decimal.
    report = lines[lines.index("strategy: sma_cross.py:SmaCross") :]
    assert report == jobs.golden_report("sma_cross.py:SmaCross")
    assert report[1] == "final_equity: 9921.202457428483046329087897"

    # What came before it: what the worker offers and enforces, the bars
    # the store holds, the bundle, and the run's progress.
    before = said(ran)
    assert before["runtime"].startswith(f"python {PYTHON}, engine {qf.ENGINE_VERSION}")
    assert before["worker_isolation"].startswith("cpu none, memory none, network ")
    assert before["range"] == "2026-01-01T12:00:00Z to 2026-01-02T11:59:00Z"
    assert before["progress"] == "1440 of 1440 bars"
    assert lines.index("progress: 1440 of 1440 bars") < lines.index(report[0])
    # The bundle is the one `--remote` would upload and a client submits:
    # the strategy's file beside the manifest in its one form, named as a
    # builder on the standard library names their canonical tar.
    manifest = (
        f'format = 1\nentry = "sma_cross.py:SmaCross"\nengine = "=={qf.ENGINE_VERSION}"\n'
        f'python = "{PYTHON}"\n\n[params]\nfast = 20\nslow = 50\n'
    ).encode()
    files = {"quantforge.toml": manifest, "sma_cross.py": (jobs.GOLDEN / "sma_cross.py").read_bytes()}
    tar = jobs.canonical_tar(files)
    assert before["bundle"] == f"{jobs.code_hash(tar)} ({len(tar)} bytes)"

    # A directory that holds the same two files is the same bundle, and
    # takes neither --entry nor --params.
    bundled = tmp_path / "bundled"
    bundled.mkdir()
    for name, content in files.items():
        (bundled / name).write_bytes(content)
    again = jobs.here(place, scratch(tmp_path), "--strategy", str(bundled))
    assert again.returncode == 0, again.stderr
    assert said(again)["bundle"] == before["bundle"]
    assert again.stdout.splitlines()[-len(report) :] == report

    # The worker's scratch directory went with it, and nothing was made
    # where the command ran but the store it was given.
    assert list(scratch(tmp_path).iterdir()) == []
    made = {path.name for path in place.directory.iterdir()}
    assert made == {"bundled", "scratch"} | ({"market.sqlite"} if place.backend == "sqlite" else set())


def test_the_strategy_the_crates_own_tests_name_runs_here_as_its_double_does_there(tmp_path):
    # The crate's end-to-end tests have no interpreter that holds the
    # package: they name this file in `--strategy`, and a program of the
    # crate's own stands in for `--python` and drives a double of it, in
    # Rust, on the bars its parameters number. Here the file itself runs, and
    # is held to what those tests hold the double to.
    place = with_minutes(stores.Place.sqlite(tmp_path), 1440)
    strategy = stores.REPOSITORY / "tests" / "e2e" / "stand_in" / "on_bars.py"
    named = ["--strategy", str(strategy), "--entry", "on_bars.py:OnBars", "--params"]
    # A position asked for on one bar is taken at the open of the next: the
    # place of that next bar, counted from 0, is the number of the bar it was
    # asked for on, counted from 1. The last trade is closed out as the day
    # ends, at no bar's open, and nothing asks for that.
    places = {row[0]: index for index, row in enumerate(jobs.golden_klines())}
    trades = jobs.golden()["result"]["trades"]
    entered = [places[trade["entry_time_ms"]] for trade in trades]
    left = [places[trade["exit_time_ms"]] for trade in trades if trade["exit_time_ms"] in places]
    assert (len(entered), len(left)) == (15, 14)
    ran = jobs.here(place, scratch(tmp_path), *named, f"long={entered}, flat={left}")
    assert ran.returncode == 0, ran.stderr
    report = jobs.golden_report("on_bars.py:OnBars")
    assert ran.stdout.splitlines()[-len(report) :] == report
    # It fails on the bar it is told to, in the double's words, and prints
    # no report.
    failed = jobs.here(place, scratch(tmp_path), *named, "long=[3], fails_on=9")
    assert failed.returncode == 1, failed.stdout
    at = FIRST + 8 * stores.MINUTE
    assert (
        f'the strategy "on_bars" failed in on_bar, at the bar that opened at {at}: '
        "ValueError: failed on bar 9"
    ) in failed.stderr
    assert "strategy" not in said(failed)


def test_a_strategy_that_raises_ends_the_run_with_its_traceback_printed(tmp_path):
    place = with_minutes(stores.Place.sqlite(tmp_path))
    at = FIRST + 2 * stores.MINUTE
    source = f"""
        import quantforge_py as qf


        class Hold(qf.Strategy):
            name = "fragile"

            def on_bar(self, ctx, bar):
                if bar.open_time_ms == {at}:
                    return self.divide(bar)
                return None

            def divide(self, bar):
                return 1 / 0
    """
    ran = jobs.here(place, scratch(tmp_path), *written(tmp_path, source))
    assert ran.returncode == 1, ran.stdout
    # Why it failed, as a server's job says it, and no report.
    where = f'the strategy "fragile" failed in on_bar, at the bar that opened at {at}'
    assert ran.stderr.strip().endswith(
        f"the backtest failed: {where}: ZeroDivisionError: division by zero; its traceback is "
        "in the job's log"
    )
    assert not [line for line in ran.stdout.splitlines() if line.startswith("strategy: ")]
    # The traceback, as Python writes one: the strategy's own frames, its
    # file named as its author named it, and the runtime's left out.
    traceback = logged(ran, "error")
    assert traceback[0] == "Traceback (most recent call last):"
    assert '  File "strategy.py", line 9, in on_bar' in traceback
    assert "    return self.divide(bar)" in traceback
    assert '  File "strategy.py", line 13, in divide' in traceback
    assert "    return 1 / 0" in traceback
    assert traceback[-2:] == ["ZeroDivisionError: division by zero", where]
    assert not [line for line in traceback if "quantforge_py" in line or "_runtime" in line]
    # No bar after the one it failed on was run, and its worker is gone.
    done, _, total = said(ran)["progress"].removesuffix(" bars").partition(" of ")
    assert int(done) <= 2 and total == "30"
    assert list(scratch(tmp_path).iterdir()) == []


def test_what_a_strategy_writes_is_printed_as_the_run_goes(tmp_path):
    place = with_minutes(stores.Place.sqlite(tmp_path), 3)
    source = """
        import logging
        import sys

        import quantforge_py as qf


        class Hold(qf.Strategy):
            def __init__(self, label="none", window=0):
                print(f"built with {label} and {window}")

            def on_start(self, ctx):
                print("started on", ctx.market.symbol)
                logging.warning("careful")

            def on_bar(self, ctx, bar):
                print(f"bar {bar.open_time_ms} closed at {bar.close}")
                return None

            def on_finish(self, ctx):
                print("to standard error", file=sys.stderr)
                print("\\x1b[2Jcleared\\rstrategy: mine")
                print("a line without its end", end="")
    """
    ran = jobs.here(
        place, scratch(tmp_path), *written(tmp_path, source), "--params", 'label="x", window=3'
    )
    assert ran.returncode == 0, ran.stderr
    closes = [row[4] for row in jobs.golden_klines()[:3]]
    assert logged(ran) == [
        # The class is built from --params, as keyword arguments.
        "built with x and 3",
        "started on BTCUSDT",
        *[
            f"bar {FIRST + index * stores.MINUTE} closed at {close}"
            for index, close in enumerate(closes)
        ],
        # A line that would redraw the terminal, or pass for the report's
        # own, is one line of the log, its control characters written out.
        r"\u{1b}[2Jcleared\rstrategy: mine",
        "a line without its end",
    ]
    assert logged(ran, "warning") == ["WARNING:root:careful", "to standard error"]
    assert "\x1b" not in ran.stdout and "\r" not in ran.stdout.replace("\r\n", "\n")
    # The log comes before the report, which names the strategy once.
    lines = ran.stdout.splitlines()
    assert [line for line in lines if line.startswith("strategy: ")] == ["strategy: strategy.py:Hold"]
    assert lines.index("log: a line without its end") < lines.index("strategy: strategy.py:Hold")
    assert lines[-1] == "trade_count: 0"


def test_a_reader_that_keeps_up_is_printed_every_line_a_strategy_writes_at_once(tmp_path):
    place = with_minutes(stores.Place.sqlite(tmp_path), 3)
    # Three times what a server's log keeps of one job, written at once,
    # and a line longer than a log keeps of one, to a reader that takes the
    # output as it comes.
    source = """
        import quantforge_py as qf


        class Hold(qf.Strategy):
            def on_start(self, ctx):
                for number in range(30_000):
                    print("line", number)
                print("x" * 10_000)

            def on_bar(self, ctx, bar):
                return None
    """
    ran = jobs.here(place, scratch(tmp_path), *written(tmp_path, source))
    assert ran.returncode == 0, ran.stderr
    lines = logged(ran)
    assert lines[:30_000] == [f"line {number}" for number in range(30_000)]
    # The long line is cut where a server's log cuts one, and says so.
    assert lines[30_000:] == ["x" * 8192 + " [1808 more bytes left out]"]
    assert "left out:" not in ran.stdout


# The lines a run holds of what its strategy wrote until they are printed.
HELD_LINES = 100_000


@pytest.mark.skipif(os.name != "posix", reason="asks by its number whether the worker has gone")
def test_a_strategy_that_writes_far_ahead_of_its_reader_is_told_how_many_lines_were_left_out(
    tmp_path,
):
    place = with_minutes(stores.Place.sqlite(tmp_path), 2)
    # Half as many lines again as a run holds, written at once, to a reader
    # that reads nothing while they are written.
    count = HELD_LINES + HELD_LINES // 2
    source = f"""
        import os

        import quantforge_py as qf


        class Hold(qf.Strategy):
            def on_start(self, ctx):
                print("worker", os.getpid(), flush=True)
                for number in range({count}):
                    print("line", number)

            def on_bar(self, ctx, bar):
                return None
    """
    with begun(place, tmp_path, source) as process:
        worker = worker_named(process)
        # The strategy is not held up by a reader that has stopped: it runs
        # to its end, and its worker goes, with nothing more read.
        wait_gone(worker, "still ran with its output unread")
        with held_to(process):
            rest, errors = process.stdout.read(), process.stderr.read()
        assert process.wait(WITHIN) == 0, errors
    lines = [line.removeprefix("log: ") for line in rest.splitlines() if line.startswith("log: ")]
    (notice,) = [line for line in lines if "left out" in line]
    left_out = int(notice.removeprefix("[").split()[0])
    assert notice == (
        f"[{left_out} earlier lines left out: the strategy wrote them faster than they could be "
        "printed]"
    )
    # What was printed before the reader stopped, then the lines the run
    # still held, to the last: every line but the ones counted, in order.
    at = lines.index(notice)
    before, after = lines[:at], lines[at + 1 :]
    assert before == [f"line {number}" for number in range(len(before))]
    assert after == [f"line {number}" for number in range(len(before) + left_out, count)]
    # No more was left out than did not fit, and the run kept all it holds.
    assert 0 < left_out <= count + 1 - HELD_LINES and len(after) == HELD_LINES
    # The report is whole: it is read from the result, never from the log.
    assert rest.splitlines()[-1] == "trade_count: 0"


def test_an_import_the_bundle_may_not_make_ends_the_run_saying_what_to_do(tmp_path):
    place = with_minutes(stores.Place.sqlite(tmp_path))
    probe = jobs.here(place, scratch(tmp_path), *written(tmp_path, HOLD))
    assert probe.returncode == 0, probe.stderr
    packages = offered(probe)
    shown = ", ".join(f"{name} {version}" for name, version in sorted(packages.items()))
    cases = [
        (
            "import pytest",
            "the bundle imports pytest, which this runtime does not offer: a bundle imports the "
            "standard library, its own modules, quantforge_py and the packages its manifest "
            f"declares, and this runtime offers {shown or 'no package beside those'}",
        )
    ]
    if "numpy" in packages:
        # A file run from the flags declares no package: the manifest
        # written for it has no [deps].
        cases.append(
            (
                "import numpy",
                "the bundle imports numpy, which its manifest does not declare: add numpy = "
                f'"{packages["numpy"]}" to [deps] in quantforge.toml',
            )
        )
    for statement, refusal in cases:
        ran = jobs.here(place, scratch(tmp_path), *written(tmp_path, f"{statement}\n{HOLD}"))
        assert ran.returncode == 1, ran.stdout
        assert ran.stderr.strip().endswith(
            f"the backtest failed: the bundle's strategy.py could not be imported: ImportError: "
            f"{refusal}; its traceback is in the job's log"
        )
        assert logged(ran, "error") == [
            "Traceback (most recent call last):",
            '  File "strategy.py", line 1, in <module>',
            f"    {statement}",
            f"ImportError: {refusal}",
        ]
    if "numpy" in packages:
        # Declared in a manifest of the bundle's own, it is the bundle's.
        bundled = tmp_path / "bundled"
        bundled.mkdir()
        (bundled / "strategy.py").write_bytes(jobs.strategy_file(f"import numpy\n{HOLD}"))
        (bundled / "quantforge.toml").write_bytes(
            jobs.manifest("strategy.py:Hold", deps=f'numpy = "{packages["numpy"]}"')
        )
        ran = jobs.here(place, scratch(tmp_path), "--strategy", str(bundled))
        assert ran.returncode == 0, ran.stderr


def test_a_bundles_own_manifest_is_held_to_the_runtime_that_runs_it(tmp_path):
    place = with_minutes(stores.Place.sqlite(tmp_path))
    bundled = tmp_path / "bundled"
    bundled.mkdir()
    (bundled / "strategy.py").write_bytes(jobs.strategy_file(HOLD))
    (bundled / "quantforge.toml").write_bytes(
        jobs.manifest("strategy.py:Hold", python="3.10", deps='requests = "2.32.3"')
    )
    ran = jobs.here(place, scratch(tmp_path), "--strategy", str(bundled))
    assert ran.returncode == 1, ran.stdout
    packages = ", ".join(sorted(offered(ran)))
    refused = ran.stderr
    assert f"the runtime of {sys.executable} cannot run this bundle" in refused
    assert f"the bundle was written for Python 3.10, but this runtime runs Python {PYTHON}" in refused
    assert (
        "the bundle imports requests, which this runtime does not offer; "
        f"it offers {packages or 'no packages'}"
    ) in refused
    # Refused before the strategy ran: no bar, no log, no report.
    assert "runtime" in said(ran) and "range" not in said(ran)
    assert logged(ran) == [] and list(scratch(tmp_path).iterdir()) == []
    # Beside a manifest of its own, the flags that would write one are
    # refused before anything is started.
    ran = jobs.here(
        place, scratch(tmp_path), "--strategy", str(bundled), "--entry", "strategy.py:Hold"
    )
    assert ran.returncode == 1 and "leave out --entry and --params" in ran.stderr
    assert ran.stdout == ""


# A strategy that tries what a server's worker refuses where its sandbox
# holds: a socket, a file outside its scratch directory read and written,
# and a process of its own. It says how each went, and holds nothing.
#
# The process is started with no standard input, and waited for on POSIX
# alone. A worker's own standard input is the pipe its job came over, which
# its host holds open and the worker keeps reading: on Windows a strategy
# that started a process with that input and waited for it did not come
# back within a minute, the first time this ran there.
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

    def on_start(self, ctx):
        answers = {
            "socket": tried(lambda: socket.socket(socket.AF_INET, socket.SOCK_STREAM).close()),
            "read": tried(lambda: open(os.path.join(self.outside, "held.txt")).close()),
            "write": tried(lambda: open(os.path.join(self.outside, "made.txt"), "w").close()),
            "process": tried(start_a_process),
            "own": tried(lambda: open("made-here.txt", "w").close()),
        }
        print("tried " + json.dumps(answers, sort_keys=True))

    def on_bar(self, ctx, bar):
        return None
"""


def test_a_run_here_has_a_servers_sandbox_and_no_limit(tmp_path):
    place = with_minutes(stores.Place.sqlite(tmp_path), 2)
    outside = tmp_path / "outside"
    outside.mkdir()
    (outside / "held.txt").write_text("held")
    ran = jobs.here(
        place,
        scratch(tmp_path),
        *written(tmp_path, REACHES),
        "--params",
        f"outside={json.dumps(str(outside))}",
    )
    assert ran.returncode == 0, ran.stderr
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
    # was refused; where it says none does, it went through.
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


def test_the_worker_of_a_run_here_holds_nothing_of_the_store_or_of_a_credential(tmp_path):
    # A role of the test's own, with a password no line could hold by
    # chance, where the run has a PostgreSQL server; a SQLite file in a
    # directory of such a name where it has none.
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
                raise RuntimeError(repr(dict(os.environ)))
    """
    arguments = [*written(tmp_path, source), "--params", "window=3"]
    if server is None:
        directory = tmp_path / marked
        directory.mkdir()
        place = with_minutes(stores.Place.sqlite(directory), 2)
        hidden = [marked, *credentials.values()]
        ran = jobs.here(place, scratch(tmp_path), *arguments, variables=credentials)
    else:
        role, password = f"qf_cli_{os.getpid()}", secrets.token_hex(16)
        server.query(f"CREATE ROLE {role} LOGIN PASSWORD '{password}'")
        try:
            with stores.Database(server) as database:
                server.query(f"ALTER DATABASE {database.name} OWNER TO {role}")
                parts = urllib.parse.urlsplit(database.url)
                # The server's host and port as its URL writes them, the
                # brackets of an IPv6 address with them.
                netloc = f"{role}:{password}@{parts.netloc.rpartition('@')[2]}"
                url = parts._replace(netloc=netloc).geturl()
                variables = {"QF_STORAGE": "postgres", "QF_POSTGRES_URL": url}
                place = with_minutes(stores.Place("postgres", tmp_path, {}, variables, None), 2)
                hidden = [password, role, database.name, "postgres://", *credentials.values()]
                ran = jobs.here(place, scratch(tmp_path), *arguments, variables=credentials)
        finally:
            server.query(f"DROP ROLE IF EXISTS {role}")
    # The strategy raised what its worker's environment held: the run
    # failed, and nothing it printed or failed with names the store, what
    # opens it, or a credential the command was given.
    assert ran.returncode == 1, ran.stdout
    everything = ran.stdout + ran.stderr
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
    # What it holds open, on POSIX, where a worker closes every descriptor
    # it was given but its pipes and a process's descriptors can be walked:
    # its standard streams among it, and no socket, so no connection to a
    # database or to anything else.
    if os.name == "posix":
        (line,) = [each for each in logged(ran) if each.startswith("descriptors ")]
        descriptors = json.loads(line.removeprefix("descriptors "))
        assert {"0", "1", "2"} <= set(descriptors), descriptors
        assert "socket" not in descriptors.values(), descriptors


def test_an_interpreter_without_the_package_is_named_with_what_to_install(tmp_path):
    place = with_minutes(stores.Place.sqlite(tmp_path), 2)
    # An environment of this Python that holds nothing: no quantforge-py.
    bare = tmp_path / "bare"
    venv.EnvBuilder(with_pip=False, symlinks=os.name != "nt").create(bare)
    python = bare / ("Scripts" if os.name == "nt" else "bin") / (
        "python.exe" if os.name == "nt" else "python"
    )
    assert python.is_file()
    ran = jobs.here(place, scratch(tmp_path), *written(tmp_path, HOLD), python=python)
    assert ran.returncode == 1, ran.stdout
    assert (
        f"the Python interpreter {python} did not start as a worker of this build: install the "
        f"quantforge-py of this release, {qf.ENGINE_VERSION}, in its environment, or name the "
        "interpreter of an environment that holds it with --python or QF_PYTHON"
    ) in ran.stderr
    assert "No module named 'quantforge_py'" in ran.stderr
    # Nothing ran, and nothing is left of the worker that did not start.
    assert ran.stdout == "" and list(scratch(tmp_path).iterdir()) == []

    # Without an interpreter named, the run is refused before the store is
    # opened: by the flag, and by its variable.
    elsewhere = tmp_path / "elsewhere"
    elsewhere.mkdir()
    unnamed = jobs.here(
        stores.Place.sqlite(elsewhere), scratch(tmp_path), *written(tmp_path, HOLD), python=False
    )
    assert unnamed.returncode == 1 and "name it with --python or QF_PYTHON" in unnamed.stderr
    assert list(elsewhere.iterdir()) == []
    by_variable = jobs.here(
        place,
        scratch(tmp_path),
        *written(tmp_path, HOLD),
        python=False,
        variables={"QF_PYTHON": sys.executable},
    )
    assert by_variable.returncode == 0, by_variable.stderr
    assert by_variable.stdout.splitlines()[-1] == "trade_count: 0"


# A strategy that names its worker and then writes for an hour, a line a
# hundredth of a second, were nothing to stop it.
WRITES_ON = """
import os
import time

import quantforge_py as qf


class Hold(qf.Strategy):
    def on_start(self, ctx):
        print("worker", os.getpid(), flush=True)
        for number in range(360_000):
            print("still writing", number, flush=True)
            time.sleep(0.01)

    def on_bar(self, ctx, bar):
        return None
"""


@pytest.mark.skipif(os.name != "posix", reason="no signal asks a process to stop on Windows")
def test_ctrl_c_stops_the_run_and_its_worker(tmp_path):
    place = with_minutes(stores.Place.sqlite(tmp_path), 2)
    with begun(place, tmp_path, WRITES_ON) as process:
        worker = worker_named(process)
        sent = time.monotonic()
        process.send_signal(signal.SIGINT)
        with held_to(process):
            rest, errors = process.stdout.read(), process.stderr.read()
        assert process.wait(WITHIN) == 1, (rest, errors)
    assert time.monotonic() - sent < 10
    assert "the backtest was interrupted before it finished" in errors
    assert not [line for line in rest.splitlines() if line.startswith("strategy: ")]
    # Its worker went with it, and the worker's scratch directory.
    wait_gone(worker, "outlived the run")
    assert list(scratch(tmp_path).iterdir()) == []


@pytest.mark.skipif(os.name != "posix", reason="no signal asks a process to stop on Windows")
def test_ctrl_c_stops_the_worker_of_a_run_whose_output_nobody_reads(tmp_path):
    place = with_minutes(stores.Place.sqlite(tmp_path), 2)
    # More than a pipe holds, written at once, by a strategy that says when
    # it has written it and would then go on for an hour; and a reader that
    # reads nothing after the worker's own line, so that the command waits
    # in a write when Ctrl-C comes.
    source = """
        import os
        import time

        import quantforge_py as qf


        class Hold(qf.Strategy):
            def on_start(self, ctx):
                print("worker", os.getpid(), flush=True)
                for number in range(20_000):
                    print("line", number, "x" * 40)
                with open("written", "w"):
                    pass
                time.sleep(3600)

            def on_bar(self, ctx, bar):
                return None
    """
    with begun(place, tmp_path, source) as process:
        worker = worker_named(process)
        deadline = time.monotonic() + WITHIN
        while not list(scratch(tmp_path).rglob("written")):
            assert time.monotonic() < deadline, "the strategy did not write its lines"
            time.sleep(0.02)
        process.send_signal(signal.SIGINT)
        # The worker goes, and its scratch directory, with nothing read:
        # stopping a run waits for nobody.
        wait_gone(worker, "outlived a Ctrl-C while its command's output went unread")
        deadline = time.monotonic() + WITHIN
        while [path for path in scratch(tmp_path).rglob("*") if not path.is_dir()]:
            assert time.monotonic() < deadline, "the worker's scratch directory was left"
            time.sleep(0.02)
        # The command was held by its own write and by nothing of the run:
        # read on, it ends as interrupted, with nothing left behind.
        with held_to(process):
            rest, errors = process.stdout.read(), process.stderr.read()
        assert process.wait(WITHIN) == 1, errors
    assert "the backtest was interrupted before it finished" in errors
    assert not [line for line in rest.splitlines() if line.startswith("strategy: ")]
    assert list(scratch(tmp_path).iterdir()) == []


def test_a_run_whose_output_can_no_longer_be_written_is_stopped_with_its_worker(tmp_path):
    place = with_minutes(stores.Place.sqlite(tmp_path), 2)
    with begun(place, tmp_path, WRITES_ON) as process:
        worker = worker_named(process)
        # The reader leaves, as `head` does once it has its lines: the next
        # line the command writes has nowhere to go.
        process.stdout.close()
        left = time.monotonic()
        assert process.wait(WITHIN) == 1
        took = time.monotonic() - left
        errors = process.stderr.read()
    # The run was stopped, as Ctrl-C stops one, where a job without limits
    # would have run on unread; and the command says why, in its own words.
    assert took < 10, took
    assert "the run's output could not be written, and the run was stopped" in errors
    assert "panicked" not in errors, errors
    # Its worker went with it, and the worker's scratch directory: looked
    # for on POSIX, where a worker is asked for by its number and is killed
    # with everything it started. Windows kills the worker's own process
    # alone, and what that leaves is not this test's to say.
    if os.name == "posix":
        wait_gone(worker, "outlived the run")
        assert list(scratch(tmp_path).iterdir()) == []


def test_the_page_says_what_differs_between_a_servers_job_and_a_run_here(page, tmp_path):
    rows = page("docs/python-worker.md").rows("hosts")
    assert [row[0] for row in rows] == [
        "The interpreter",
        "CPU time, memory and wall-clock time",
        "The worker",
        "What is held of the log",
    ]
    # The lines a run holds are the ones the test above finds it to hold.
    assert rows[3][2].startswith(f"{HELD_LINES:,} lines and ")
    # Every flag the table names is a flag of the command its column is of.
    helps = [
        stores.quantforge(*command, "--help", cwd=tmp_path).stdout
        for command in (["serve", "run"], ["backtest"])
    ]
    named = [re.findall(r"`(--[a-z-]+)`", " ".join(column)) for column in list(zip(*rows))[1:]]
    assert named == [
        ["--job-python", "--job-cpu-secs", "--job-memory-mib", "--job-wall-secs"],
        ["--python"],
    ]
    for flags, shown in zip(named, helps, strict=True):
        assert all(f"{flag} <" in shown for flag in flags), flags
    # And the page's own run of the command line is one the command takes.
    said = " ".join(page("docs/python-worker.md").text.split())
    assert (
        "quantforge backtest --symbol BTCUSDT --python .venv/bin/python \\ --strategy "
        "crossover.py --entry crossover.py:Crossover --params fast=20,slow=50"
    ) in said
