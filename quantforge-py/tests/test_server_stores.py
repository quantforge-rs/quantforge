"""A QuantForge server on each store, over the goldens' frozen day:
`quantforge serve run` on SQLite and on PostgreSQL, its workers this
interpreter (docs/storage-schema.md, "What a server keeps").

- **A server that is killed, or stops, leaves every job to the next one on
  its store.** A job that succeeded keeps its result, its log and its
  provenance, byte for byte; the one that ran is failed, with what it had
  recorded; the queued one runs, once; and all are listed as they were. On
  PostgreSQL the database holds all of it: no SQLite file appears where
  the servers ran.
- **A server on either store tells the frozen day alike:** the same
  history, the same segments, the same result files and the same inputs
  under the same identity; only where the job's provenance was recorded
  differs.
- **A client opens no store.** A job is submitted, waited for and read
  back from a server whose store is PostgreSQL by a process that holds no
  storage setting, and in the SQLite-only build by a package that cannot
  open such a store at all. All the server says of its store is which
  backend recorded the job.
"""

import json
import os
import sys
import time

import pytest

import jobs
import quantforge_py as qf
import stores

# The goldens' frozen day: 1,440 minutes from noon, and the last of its
# first 30.
FIRST, LAST = stores.NOON, stores.NOON + 1439 * stores.MINUTE
THIRTIETH = FIRST + 29 * stores.MINUTE

MARKET = qf.MarketId("binance_spot", "BTCUSDT", "1m")
SETTINGS = qf.BacktestConfig(initial_cash=10000, fee_bps=10, close_out_at_end=True)

# Why a job that ran when its server went failed.
STOPPED = "the server stopped while the job ran; submit it again"

# How long a step here may take, in seconds: well within the minute after
# which a test ends the whole run, so that a job that never ends fails its
# test and leaves no server behind.
WITHIN = 30

# The day's range on the history route.
RANGE = (
    "/v1/candles?exchange=binance&category=spot&symbol=BTCUSDT&interval=1m"
    f"&start_open_ms={FIRST}&end_open_ms={LAST}"
)

# A strategy that says once that it started and holds nothing: a job of it
# that ran twice would say so twice.
SAYS_IT_STARTED = """
    import quantforge_py as qf


    class Strategy(qf.Strategy):
        def on_start(self, ctx):
            print("started")

        def on_bar(self, ctx, bar):
            return None
"""


def scratch(directory):
    """Where a server's workers make their scratch directories."""
    made = directory / "scratch"
    made.mkdir(parents=True, exist_ok=True)
    return made


def with_the_day(place):
    """The place, holding the goldens' day as a sync leaves it."""
    with stores.Exchange({("BTCUSDT", "1m"): jobs.golden_klines()}) as exchange:
        place.sync(exchange)
    return place


def bundle(source):
    return {
        "quantforge.toml": jobs.manifest("strategy.py:Strategy"),
        "strategy.py": jobs.strategy_file(source),
    }


def read(server, path) -> bytes:
    """The body of a route that has to answer."""
    status, _, body = server.request("GET", path)
    assert status == 200, (path, status, body[:300])
    return body


def until(what, check):
    """What `check` answers once it answers anything, or a failed test."""
    deadline = time.monotonic() + WITHIN
    while (found := check()) is None:
        assert time.monotonic() < deadline, f"no {what} within {WITHIN} seconds"
        time.sleep(0.02)
    return found


def reached(server, job, *kinds) -> dict:
    """The job's state once it is one of `kinds`."""

    def state():
        state = server.status(job)["state"]
        return state if state["kind"] in kinds else None

    return until(f"{' or '.join(kinds)} job {job}", state)


def ended(server, job) -> dict:
    """The job's state once it has ended."""
    return reached(server, job, "succeeded", "failed", "cancelled")


def whole_log(server, job) -> bytes:
    """The first page of the job's log once the server says the log has
    ended: a job's end is written before its log is said to be complete."""

    def page():
        body = read(server, f"/v1/backtests/{job}/logs")
        return body if json.loads(body)["complete"] else None

    return until(f"complete log of job {job}", page)


def recorded(server, job) -> bytes:
    """The job's provenance once the server has recorded it, which it does
    as the job starts, before its worker runs."""

    def provenance():
        status, _, body = server.request("GET", f"/v1/backtests/{job}/provenance")
        assert status in (200, 409), (status, body)
        return body if status == 200 else None

    return until(f"provenance of job {job}", provenance)


def everything_of(server, job) -> dict[str, bytes]:
    """Everything a client reads of a succeeded job, byte for byte: its
    status, its result's listing and each of its files, its provenance and
    its log."""
    kept = {
        "status": read(server, f"/v1/backtests/{job}"),
        "result": read(server, f"/v1/backtests/{job}/result"),
        "provenance": read(server, f"/v1/backtests/{job}/provenance"),
        "log": whole_log(server, job),
    }
    for each in json.loads(kept["result"])["results"]:
        kept[each["name"]] = read(server, each["path"])
        assert jobs.code_hash(kept[each["name"]]) == each["hash"], each
    return kept


def listed(server) -> list[tuple[str, str]]:
    """The server's jobs as it lists them: each job and where it stands."""
    answered = server.json("GET", "/v1/backtests")["jobs"]
    return [(each["job_id"], each["state"]["kind"]) for each in answered]


@pytest.mark.parametrize(
    "ending",
    [
        "killed",
        pytest.param(
            "stopped",
            marks=pytest.mark.skipif(
                os.name != "posix", reason="a server is asked to stop by a signal, POSIX's"
            ),
        ),
    ],
)
def test_a_server_that_goes_leaves_every_job_to_the_next_one_on_its_store(
    place, tmp_path, ending
):
    with_the_day(place)
    workers = scratch(tmp_path)
    with jobs.served(place, workers) as server:
        assert server.said["storage"] == f"{place.backend} {place.location}"
        # One job run to its end, with everything a client reads of it.
        done = server.submit(server.upload(jobs.golden_bundle()), FIRST, LAST)
        assert ended(server, done)["kind"] == "succeeded"
        before = everything_of(server, done)
        # One that runs until its server goes, which recorded what it runs
        # on as it started; and one queued behind it.
        running = server.submit(server.upload(bundle(jobs.WAITS)), FIRST, THIRTIETH)
        started = reached(server, running, "running")
        ran_on = recorded(server, running)
        queued = server.submit(server.upload(bundle(SAYS_IT_STARTED)), FIRST, THIRTIETH)
        assert listed(server) == [(queued, "queued"), (running, "running"), (done, "succeeded")]
        if ending == "killed":
            # Asked nothing, it finishes nothing: the job is left running.
            server.kill()
            left = "running"
        else:
            # Asked to stop, it fails the job it runs before it goes.
            server.stop()
            left = "failed"
    # What the store holds, with no server on it.
    assert place.sql("SELECT job_id, state FROM jobs ORDER BY seq") == [
        [done, "succeeded"],
        [running, left],
        [queued, "queued"],
    ]

    with jobs.served(place, workers) as server:
        # The job that ended: nothing of it changed.
        assert everything_of(server, done) == before
        # The one that ran: failed, by the server that stopped while it ran
        # or by this one as it started, before it answered anything, with
        # the start it had and the provenance it recorded, and no result.
        state = server.status(running)["state"]
        assert (state["kind"], state.get("error")) == (
            "failed",
            {"code": "internal", "message": STOPPED},
        )
        assert state["started_at_ms"] == started["started_at_ms"]
        assert read(server, f"/v1/backtests/{running}/provenance") == ran_on
        with pytest.raises(jobs.Refused) as refused:
            server.json("GET", f"/v1/backtests/{running}/result")
        assert (refused.value.status, refused.value.message) == (
            409,
            f"job {running} failed; only a job that has succeeded has a result",
        )
        # The queued one: run by this server, once.
        assert ended(server, queued)["kind"] == "succeeded"
        log = json.loads(whole_log(server, queued))
        assert [line["message"] for line in log["lines"]] == ["started"]
        assert log["progress"] == {"bars_done": 30, "bars_total": 30}
        # All three, listed as they were submitted, each where it ended; and
        # the first one rerun from what it recorded, to the same result.
        after = listed(server)
        assert after == [(queued, "succeeded"), (running, "failed"), (done, "succeeded")]
        report = server.json("POST", f"/v1/backtests/{done}/rerun")
        assert report["verdict"] == "verified", report
        left_as = {job: read(server, f"/v1/backtests/{job}") for job, _ in after}

    # A server that starts on jobs that have all ended changes none of them.
    with jobs.served(place, workers) as server:
        assert listed(server) == after
        assert {job: read(server, f"/v1/backtests/{job}") for job, _ in after} == left_as
        assert everything_of(server, done) == before

    # Where the servers ran: the workers' directory and, on SQLite, the
    # store's file. A server on PostgreSQL makes no file.
    made = sorted(path.name for path in place.directory.iterdir())
    if place.backend == "postgres":
        assert made == ["scratch"], made
    else:
        assert made[0] == "market.sqlite" and made[-1] == "scratch", made


def told_by(server) -> dict:
    """Everything a server tells of the frozen day, the job's name and the
    clock aside: its history, the segments the day's bars are read from, a
    job's result and what it ran on, and its rerun."""
    told = {"markets": read(server, "/v1/markets"), "range": read(server, RANGE)}
    planned = json.loads(told["range"])
    # The first half of the day as the segment a sync packed, and the
    # second as the bars no refresh packs yet.
    assert [each["range"]["bar_count"] for each in planned["segments"]] == [720]
    assert len(planned["tip"]) == 720

    job = server.submit(server.upload(jobs.golden_bundle()), FIRST, LAST)
    assert ended(server, job)["kind"] == "succeeded"
    result = server.json("GET", f"/v1/backtests/{job}/result")
    expected = jobs.golden()["result"]
    assert result["metrics"] == {field: expected[field] for field in jobs.METRICS}
    told["metrics"] = result["metrics"]
    for each in result["results"]:
        raw = read(server, each["path"])
        assert jobs.code_hash(raw) == each["hash"], each
        told[f"result {each['name']}"] = (each["hash"], each["size_bytes"], raw)

    provenance = server.json("GET", f"/v1/backtests/{job}/provenance")
    names = [each["hash"] for each in provenance["inputs"]["data"]["segments"]]
    # The segment history lists, and the one packed for the job, each
    # served under its name.
    assert names[0] == planned["segments"][0]["hash"] and len(names) == 2
    told["segments"] = [(name, read(server, f"/v1/segments/{name}")) for name in names]
    for part in ("inputs", "identity", "strategy"):
        told[part] = provenance[part]
    told["schema_version"] = provenance["recorded"]["schema_version"]
    told["backend"] = provenance["recorded"]["backend"]

    report = server.json("POST", f"/v1/backtests/{job}/rerun")
    assert report["verdict"] == "verified", report
    del report["job_id"]
    told["rerun"] = report
    return told


def test_a_server_on_either_store_tells_the_frozen_day_alike(postgres_server, tmp_path):
    told = {}
    with stores.Database(postgres_server) as database:
        places = {}
        for backend in ("sqlite", "postgres"):
            (tmp_path / backend).mkdir()
        places["sqlite"] = stores.Place.sqlite(tmp_path / "sqlite")
        places["postgres"] = stores.Place.postgres(database, tmp_path / "postgres")
        for backend, place in places.items():
            with_the_day(place)
            with jobs.served(place, scratch(tmp_path / f"{backend}-workers")) as server:
                told[backend] = told_by(server)
    one, other = told["sqlite"], told["postgres"]
    # Where the provenance was recorded is the one thing that differs, and
    # no part of what the job ran on.
    assert (one.pop("backend"), other.pop("backend")) == ("sqlite", "postgres")
    assert list(one) == list(other)
    for part in one:
        # Said, never printed: a segment is a hundred kilobytes.
        assert one[part] == other[part], f"the two stores differ in the {part}"


def test_a_client_opens_no_store_to_run_a_job_on_a_server_whose_store_is_postgresql(
    tmp_path, storage_backends, refused
):
    # Not the fixture the reader's tests ask for the server: this test runs
    # in the SQLite-only build too, whose package opens no PostgreSQL store.
    # The server's store is the binary's to open, and the client's and the
    # worker's package only speaks to the server.
    server_of_the_tests = stores.server()
    if server_of_the_tests is None:
        pytest.skip(f"{stores.POSTGRES_URL} is unset")
    with stores.Database(server_of_the_tests) as database:
        if "postgres" not in storage_backends:
            assert qf.STORAGE_BACKENDS == ("sqlite",)
            said = (
                "postgres storage is not in this build, which was compiled without the "
                "`postgres` feature; use a build with default features, or select the sqlite "
                "backend; quantforge_py.STORAGE_BACKENDS names the stores this build opens"
            )
            refused(
                ValueError, said, qf.CandleReader, storage="postgres", postgres_url=database.url
            )
        place = with_the_day(stores.Place.postgres(database, tmp_path))
        with jobs.served(place, scratch(tmp_path)) as server:
            assert server.said["storage"] == f"postgres {place.location}"
            # The client is given the server's address and nothing else: no
            # variable of its process names a store.
            assert not [name for name in stores.SETTINGS if name in os.environ]
            client = qf.Client(f"http://127.0.0.1:{server.port}")
            job = client.backtest.submit(
                jobs.GOLDEN / "sma_cross.py",
                entry="sma_cross.py:SmaCross",
                params={"fast": 20, "slow": 50},
                market=MARKET,
                config=SETTINGS,
            )
            assert job.wait(WITHIN).state == "succeeded", job.status.error_message
            result, provenance = job.result(), job.provenance()
            lines = list(job.stream_logs())
            remote = result.to_backtest_result()
            # Every route a client reads, as the server answers it.
            answered = b"".join(
                read(server, path)
                for path in [
                    "/version",
                    "/v1/runtime",
                    "/v1/markets",
                    RANGE,
                    "/v1/backtests",
                    f"/v1/backtests/{job.id}",
                    f"/v1/backtests/{job.id}/result",
                    f"/v1/backtests/{job.id}/provenance",
                    f"/v1/backtests/{job.id}/logs",
                ]
            )
    # The goldens' summary, as the client read it.
    expected = jobs.golden()["result"]
    assert {
        name: value if name == "trade_count" else format(value, "f")
        for name, value in result.metrics.items()
    } == {field: expected[field] for field in jobs.METRICS}
    assert (len(remote.trades), len(remote.equity_curve)) == (15, 1440)
    assert lines == []
    # What a server says of its store: which backend recorded the job. Not
    # the database's name, which no other test's database has, nor a URL.
    assert provenance.backend == "postgres"
    for said in (answered.decode(), repr(job), repr(provenance), repr(result)):
        assert database.name not in said and "postgres://" not in said, said[:300]
    assert sorted(path.name for path in tmp_path.iterdir()) == ["scratch"]
    assert "%d.%d" % sys.version_info[:2] == provenance.python
