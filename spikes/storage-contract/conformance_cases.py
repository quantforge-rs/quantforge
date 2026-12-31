#!/usr/bin/env python3
"""The storage conformance cases of docs/storage-conformance.md, written
independently of the Rust code under test.

A reference model of the candle, journal and segment ports, taken from the
documents (docs/storage-conformance.md, docs/segment-spec.md,
docs/storage-schema.md), runs every scenario and records what each step
must return. The order journal's rows are those of every case of
order_lifecycle_cases.py, the lifecycle's own oracle, keys and all, and the
account log's hold the JSON that docs/storage-schema.md gives each event.
The segment packer is the one docs/segment-spec.md prints; it is checked
against every case of tests/fixtures/segment_cases.json before anything is
written.

Run with ``python3 -I spikes/storage-contract/conformance_cases.py`` from
the repository root; it writes tests/fixtures/storage_conformance_cases.json.
Stdlib only.
"""

import hashlib
import json
import pathlib
import re
import struct
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))

from order_lifecycle_cases import TERMINAL as ORDER_ENDS  # noqa: E402
from order_lifecycle_cases import Lifecycle  # noqa: E402
from order_lifecycle_cases import cases as lifecycle_cases  # noqa: E402
from order_lifecycle_cases import key as transition_key  # noqa: E402
from order_lifecycle_cases import resumptions as lifecycle_resumptions  # noqa: E402

ROOT = pathlib.Path(__file__).resolve().parents[2]
OUT = ROOT / "tests" / "fixtures" / "storage_conformance_cases.json"
SEGMENT_CASES = ROOT / "tests" / "fixtures" / "segment_cases.json"

I64_MIN, I64_MAX = -(2**63), 2**63 - 1
MINUTE = 60_000
DAY = 86_400_000
# 2026-10-20T00:00:00Z, a UTC midnight.
T = 1_792_454_400_000
# 29 decimal places: more than a Decimal holds.
INEXACT = "1.00000000000000000000000000001"
# The schema every backend creates; a new store logs one step to it from 0.
SCHEMA_VERSION = 14
WINDOW_BARS = 1440
STEP_MS = {
    "1s": 1_000,
    "1m": MINUTE,
    "3m": 3 * MINUTE,
    "5m": 5 * MINUTE,
    "15m": 15 * MINUTE,
    "30m": 30 * MINUTE,
    "1h": 60 * MINUTE,
    "2h": 120 * MINUTE,
    "4h": 240 * MINUTE,
    "6h": 360 * MINUTE,
    "8h": 480 * MINUTE,
    "12h": 720 * MINUTE,
    "1d": DAY,
    "3d": 3 * DAY,
    "1w": 7 * DAY,
}

# The markets the scenarios name: the same symbol on both venues and every
# family, beside another symbol and other intervals.
MARKETS = {
    "spot": ("binance_spot", "BTCUSDT", "1m"),
    "linear": ("binance_linear", "BTCUSDT", "1m"),
    "inverse": ("binance_inverse", "BTCUSD", "1m"),
    "bybit_spot": ("bybit_spot", "BTCUSDT", "1m"),
    "bybit_linear": ("bybit_linear", "BTCUSDT", "1m"),
    "bybit_inverse": ("bybit_inverse", "BTCUSD", "1m"),
    "eth": ("binance_spot", "ETHUSDT", "1m"),
    "spot_5m": ("binance_spot", "BTCUSDT", "5m"),
    "eth_5m": ("binance_spot", "ETHUSDT", "5m"),
    "spot_3d": ("binance_spot", "BTCUSDT", "3d"),
    "spot_1w": ("binance_spot", "BTCUSDT", "1w"),
}

SERIES_RULE = (
    "candle i of a series, for i from 0 to count - 1 (only those in range [a, b) when a "
    "range is given, and none listed in skip): open_time_ms = from + i * spacing_ms "
    "(spacing_ms defaults to the market's interval step); close_time_ms = open_time_ms + "
    "step - 1; open, high, low and close are the close text when one is given, otherwise "
    "\"{100 + i % 50}.{i % 100, two digits}\"; volume is \"0.50000000\"; trades is "
    "open_time_ms modulo 97, never negative; candles are written in rising i"
)

# --- The packer of docs/segment-spec.md, "In Python" -------------------------

EXACT = re.compile(r"-?(0|[1-9][0-9]*)(\.[0-9]+)?")
COLUMNS = ("open", "high", "low", "close", "volume")


def exact(text: str) -> bool:
    """Whether text is a decimal in its exact form."""
    if len(text) > 31 or not EXACT.fullmatch(text):
        return False
    unsigned = text.removeprefix("-")
    if text.startswith("-") and set(unsigned) <= {"0", "."}:
        return False  # no sign on zero
    integer, _, fraction = unsigned.partition(".")
    return len(fraction) <= 28 and int(integer + fraction) < 2**96


def payload(candles: list) -> bytes:
    """The payload of 1 to 1,440 candles with rising open times."""
    n = len(candles)
    if not 1 <= n <= WINDOW_BARS:
        raise ValueError(f"{n} candles do not fit a segment")
    out = bytearray(b"QFSEGMNT") + struct.pack("<II", 1, n)
    out += struct.pack(f"<{n}q", *(c["open_time_ms"] for c in candles))
    out += struct.pack(f"<{n}q", *(c["close_time_ms"] for c in candles))
    out += struct.pack(f"<{n}Q", *(c["trades"] or 0 for c in candles))
    out += bytes(c["trades"] is not None for c in candles)
    for column in COLUMNS:
        texts = [c[column] for c in candles]
        if not all(exact(text) for text in texts):
            raise ValueError(f"a {column} is not an exact decimal")
        out += bytes(len(text) for text in texts) + "".join(texts).encode("ascii")
    return bytes(out)


def name(data: bytes) -> str:
    return "sha256:" + hashlib.sha256(data).hexdigest()


def check_packer() -> None:
    """Refuses to go on unless the packer reproduces every shared case."""
    cases = json.loads(SEGMENT_CASES.read_text())["cases"]
    for case in cases:
        packed = payload(case["candles"])
        if packed.hex() != case["payload_hex"] or name(packed) != case["hash"]:
            raise SystemExit(f"the packer disagrees with segment case {case['name']!r}")
    print(f"packer: all {len(cases)} segment cases reproduced")


# --- Building blocks ---------------------------------------------------------


def candle(open_time_ms, close, interval="1m", trades=1, **columns):
    """A candle whose open, high, low and close are `close` unless given."""
    out = {
        "open_time_ms": open_time_ms,
        "close_time_ms": open_time_ms + STEP_MS[interval] - 1,
        "open": close,
        "high": close,
        "low": close,
        "close": close,
        "volume": "1.000",
        "trades": trades,
    }
    out.update(columns)
    return out


def series_candles(market: str, series: dict) -> list:
    """The candles a series names, by SERIES_RULE."""
    step = STEP_MS[MARKETS[market][2]]
    spacing = series.get("spacing_ms", step)
    first, end = series.get("range", [0, series["count"]])
    skip = set(series.get("skip", []))
    out = []
    for i in range(first, min(end, series["count"])):
        if i in skip:
            continue
        open_time_ms = series["from"] + i * spacing
        price = series.get("close", f"{100 + i % 50}.{i % 100:02d}")
        out.append(
            {
                "open_time_ms": open_time_ms,
                "close_time_ms": open_time_ms + step - 1,
                "open": price,
                "high": price,
                "low": price,
                "close": price,
                "volume": "0.50000000",
                "trades": open_time_ms % 97,
            }
        )
    return out


def fingerprint(key: str) -> str:
    """The first 16 hex digits of the SHA-256 of an API key."""
    return hashlib.sha256(key.encode()).hexdigest()[:16]


def identity(environment=None, key=None, source="recorded"):
    account = None if key is None else {"key": key, "fingerprint": fingerprint(key)}
    return {"environment": environment, "account": account, "source": source}


LEGACY_IDENTITY = identity(source="legacy")


def refusal(contains: str) -> dict:
    return {"kind": "invalid_argument", "contains": contains}


def holds_exactly(text: str) -> bool:
    """Whether a Decimal reads text without rounding or overflow: at most
    28 decimal places and a mantissa below 2**96. QuantForge writes only
    such text; anything else was written behind the store's back, and is
    refused when read, never rounded."""
    integer, _, fraction = text.removeprefix("-").partition(".")
    return len(fraction) <= 28 and int(integer + fraction) < 2**96


CANDLE_DECIMALS = ["open", "high", "low", "close", "volume"]
TRADE_DECIMALS = ["entry_price", "exit_price", "qty", "gross_quote_pnl"]


def unreadable(rows, columns):
    """The refusal for the first stored text no Decimal holds exactly, in
    the order the rows are read, or None."""
    for row in rows:
        for column in columns:
            if not holds_exactly(row[column]):
                return refusal(row[column])
    return None


def newest(rows, limit):
    """The newest `limit` of rows in open-time order, all of them for a
    limit beyond their count, and the refusal of a read of them."""
    out = rows[max(len(rows) - limit, 0) :]
    # Read newest first, then returned oldest first.
    return out, unreadable(list(reversed(out)), CANDLE_DECIMALS)


# --- The reference model -----------------------------------------------------


def window(interval: str, open_time_ms: int):
    """The window holding a candle, or None where it cannot be written."""
    span = STEP_MS[interval] * WINDOW_BARS
    start = (open_time_ms // span) * span
    end = start + span
    if start < I64_MIN or end > I64_MAX:
        return None
    return start, end


class Model:
    """What a conforming store holds, port by port."""

    def __init__(self):
        self.candles = {}  # market -> {open_time_ms: candle}
        self.dirty = {}  # market -> {window start: mark}
        self.index = {}  # market -> {window start: segment ref}
        self.segments = {}  # name -> payload
        self.marks = 0
        self.runs = {}  # run_id -> record
        self.journal = []  # (kind, run_id, name), in append order
        self.edits = {}  # (run_id, trade name) -> columns written behind the store's back
        self.transitions = []  # (name, row) of the order journal, in append order
        self.transition_edits = {}  # name -> columns written behind the store's back
        self.account_log = []  # names of the account log's rows, in append order
        self.account_edits = {}  # name -> columns written behind the store's back
        self.environment = None  # the store's binding
        self.activation = "inactive"  # the store's authority to execute
        self.epoch = 0  # one more with each activation
        self.control_log = []  # every change of activation, in order
        self.bundles = {}  # name -> bytes
        self.results = {}  # name -> what the store keeps of a result
        self.logs = {}  # job ID -> what a server kept of the job's log, as text
        self.jobs = []  # records, in submission order
        self.provenance = {}  # job ID -> its provenance, as recorded
        self.packed = {}  # name -> (payload length, bytes kept) of a segment packed for a job
        self.profiles = {}  # profile ID -> the identity it was created with
        self.policies = {}  # profile ID -> [(revision, changed_at_ms, text)], as appended
        self.foreign = {}  # (profile ID, revision) -> what a read says of a row written over

    # Candles.

    def upsert(self, market, candles):
        interval = MARKETS[market][2]
        for c in candles:
            if window(interval, c["open_time_ms"]) is None:
                return None, refusal(str(c["open_time_ms"]))
        rows = self.candles.setdefault(market, {})
        changed = set()
        for c in candles:
            if rows.get(c["open_time_ms"]) != c:
                rows[c["open_time_ms"]] = dict(c)
                changed.add(window(interval, c["open_time_ms"])[0])
        for start in sorted(changed):
            self.marks += 1
            self.dirty.setdefault(market, {})[start] = self.marks
        return len(candles), None

    def rows(self, market):
        return [self.candles[market][t] for t in sorted(self.candles.get(market, {}))]

    def load(self, market, start=None, end=None, limit=None):
        out = [
            c
            for c in self.rows(market)
            if (start is None or c["open_time_ms"] >= start)
            and (end is None or c["open_time_ms"] <= end)
        ]
        out = out if limit is None else out[:limit]
        return out, unreadable(out, CANDLE_DECIMALS)

    def recent(self, market, limit):
        return newest(self.rows(market), limit)

    def recent_up_to(self, market, end, limit):
        return newest([c for c in self.rows(market) if c["open_time_ms"] <= end], limit)

    def max_open_time(self, market):
        rows = self.rows(market)
        return rows[-1]["open_time_ms"] if rows else None

    def coverage(self):
        """Every market holding candles, by its stored key, with its first and last open time."""
        out = []
        for market, rows in self.candles.items():
            if rows:
                exchange, symbol, interval = MARKETS[market]
                out.append(
                    {
                        "exchange": exchange,
                        "symbol": symbol,
                        "interval": interval,
                        "first_open_ms": min(rows),
                        "last_open_ms": max(rows),
                    }
                )
        # Code point order, which is UTF-8's byte order.
        return sorted(out, key=lambda m: (m["exchange"], m["symbol"], m["interval"]))

    # Jobs.

    def store_bundle(self, name, data):
        if name in self.bundles:
            return False
        self.bundles[name] = data
        return True

    def load_bundle(self, name):
        data = self.bundles.get(name)
        return None if data is None else data.hex()

    def find_job(self, job_id):
        return next((job for job in self.jobs if job["job_id"] == job_id), None)

    def submit_job(self, job):
        if self.find_job(job["job_id"]) is not None:
            return refusal(f"job {job['job_id']} is already recorded")
        if job["bundle"] not in self.bundles:
            return refusal(f"the store holds no bundle {job['bundle']}")
        self.jobs.append(dict(job, phase="queued", started_at_ms=None, finished_at_ms=None,
                              results_json=None, failure_json=None))
        return None

    def job(self, job_id):
        found = self.find_job(job_id)
        return None if found is None else dict(found)

    def listed_jobs(self, limit):
        return [dict(job) for job in reversed(self.jobs)][:limit]

    def queued_jobs(self):
        return sum(1 for job in self.jobs if job["phase"] == "queued")

    def claim_job(self, at):
        for job in self.jobs:
            if job["phase"] == "queued":
                # A job never starts before it was submitted.
                job["phase"], job["started_at_ms"] = "running", max(at, job["submitted_at_ms"])
                return dict(job)
        return None

    @staticmethod
    def ended_at(job, at):
        """When a job given `at` ends: never before it started, or before it
        was submitted, whether it started or not."""
        started = job["started_at_ms"]
        return max(at, job["submitted_at_ms"], job["submitted_at_ms"] if started is None else started)

    def finish_job(self, job_id, outcome, at):
        job = self.find_job(job_id)
        if job is None or job["phase"] != "running":
            return False
        if "succeeded" in outcome:
            job["phase"], job["results_json"] = "succeeded", outcome["succeeded"]
            # Stored with the end, each once: the first bytes under a name stay.
            for result in outcome.get("results", []):
                self.results.setdefault(result["hash"], result["data"])
        else:
            job["phase"], job["failure_json"] = "failed", outcome["failed"]
        job["finished_at_ms"] = self.ended_at(job, at)
        return True

    def load_result(self, name):
        return self.results.get(name)

    def store_job_log(self, job_id, text):
        """Whether it was new, and why it was refused, if it was."""
        if self.find_job(job_id) is None:
            return None, refusal(f"the store holds no job {job_id}")
        if job_id in self.logs:
            return False, None
        self.logs[job_id] = text
        return True, None

    def job_log(self, job_id):
        return self.logs.get(job_id)

    def record_provenance(self, job_id, identity, text, segments, packed, at):
        """Whether it was new, and why it was refused, if it was. Recorded
        once, with the segments packed for the job, or nothing at all."""
        if self.find_job(job_id) is None:
            return None, refusal(f"the store holds no job {job_id}")
        if job_id in self.provenance:
            return False, None
        handed = {segment["hash"] for segment in packed}
        for name in segments:
            if name not in self.segments and name not in self.packed and name not in handed:
                return None, refusal(f"the store holds no segment {name}")
        for segment in packed:
            # A segment is stored once: the first bytes under a name stay.
            self.packed.setdefault(
                segment["hash"], (segment["payload_len"], len(bytes.fromhex(segment["data"])))
            )
        self.provenance[job_id] = {
            "job_id": job_id,
            "identity": identity,
            "provenance_json": text,
            "schema_version": SCHEMA_VERSION,
            "recorded_at_ms": at,
        }
        return True, None

    def job_provenance(self, job_id):
        found = self.provenance.get(job_id)
        return None if found is None else dict(found)

    def packed_rows(self):
        return [[name, str(length), str(size)] for name, (length, size) in sorted(self.packed.items())]

    def cancel_job(self, job_id, at):
        job = self.find_job(job_id)
        if job is None:
            return None
        if job["phase"] in ("queued", "running"):
            job["phase"], job["finished_at_ms"] = "cancelled", self.ended_at(job, at)
        return dict(job)

    def fail_running_jobs(self, failure, at):
        failed = 0
        for job in self.jobs:
            if job["phase"] == "running":
                ended = self.ended_at(job, at)
                job["phase"], job["finished_at_ms"], job["failure_json"] = "failed", ended, failure
                failed += 1
        return failed

    # Segments.

    def tip_window(self, market):
        newest = self.max_open_time(market)
        return None if newest is None else window(MARKETS[market][2], newest)[0]

    def window_candles(self, market, start):
        interval = MARKETS[market][2]
        end = start + STEP_MS[interval] * WINDOW_BARS
        return [c for c in self.rows(market) if start <= c["open_time_ms"] < end]

    def pack(self, market, start):
        """('blocked', None), ('clear', None), ('keep', None) or ('write', ref), as packing finds it."""
        candles = self.window_candles(market, start)
        if not candles:
            return "clear", None
        try:
            data = payload(candles)
        except ValueError:
            return "blocked", None
        indexed = self.index.get(market, {}).get(start)
        if indexed is not None and indexed["hash"] == name(data):
            return "keep", None
        return "write", {
            "window_start_ms": start,
            "first_open_ms": candles[0]["open_time_ms"],
            "last_open_ms": candles[-1]["open_time_ms"],
            "bar_count": len(candles),
            "hash": name(data),
            "payload_len": len(data),
            "_payload": data,
        }

    def write_back(self, market, start, outcome):
        kind, ref = outcome
        if kind == "write":
            ref = dict(ref)
            self.segments.setdefault(ref["hash"], ref.pop("_payload"))
            self.index.setdefault(market, {})[start] = ref
        elif kind == "clear":
            self.index.get(market, {}).pop(start, None)
        del self.dirty[market][start]

    def refresh(self, market):
        counts = {"built": 0, "unchanged": 0, "blocked": 0}
        tip = self.tip_window(market)
        if tip is None:
            return counts
        for start in sorted(w for w in self.dirty.get(market, {}) if w < tip):
            outcome = self.pack(market, start)
            if outcome[0] == "blocked":
                counts["blocked"] += 1
                continue
            counts["unchanged" if outcome[0] == "keep" else "built"] += 1
            self.write_back(market, start, outcome)
        return counts

    def resolve(self, market, first, last):
        if first > last:
            return None, refusal("after the last")
        tip = self.tip_window(market)
        if tip is None:
            return {"segments": [], "tip": {"first_open_ms": first, "last_open_ms": last}}, None
        dirty = self.dirty.get(market, {})
        tip_start = min([tip, *dirty])
        refs = [
            ref
            for start, ref in sorted(self.index.get(market, {}).items())
            if start < tip_start and ref["last_open_ms"] >= first and ref["first_open_ms"] <= last
        ]
        tail = None
        if last >= tip_start:
            tail = {"first_open_ms": max(first, tip_start), "last_open_ms": last}
        return {"segments": [dict(ref) for ref in refs], "tip": tail}, None

    def load_segment(self, hash_text):
        data = self.segments.get(hash_text)
        return None if data is None else {"bar_count": struct.unpack_from("<I", data, 12)[0]}

    # Journal.

    def create_run(self, run, ident):
        if ident["source"] == "legacy":
            return refusal("only a migration marks runs legacy")
        if run["run_id"] in self.runs:
            return refusal(f"run {run['run_id']} already exists")
        self.runs[run["run_id"]] = {
            "spec": run["name"],
            "identity": ident,
            "market": run["market"],
            "strategy": run["strategy_name"],
            "started": run["started_at_ms"],
            "updated": run["updated_at_ms"],
            "loads": True,
        }
        return None

    def seed_legacy(self, run, recorded_mode):
        self.runs[run["run_id"]] = {
            "spec": run["name"],
            "identity": LEGACY_IDENTITY,
            "market": run["market"],
            "strategy": run["strategy_name"],
            "started": run["started_at_ms"],
            "updated": run["updated_at_ms"],
            "loads": recorded_mode,
        }

    def save_run(self, run):
        record = self.runs.get(run["run_id"])
        if record is None:
            return refusal(f"run {run['run_id']} was never created")
        # The state changes; the identity, the market, the strategy and the
        # start stay as created.
        record["spec"] = run["name"]
        record["updated"] = run["updated_at_ms"]
        return None

    def loaded(self, run_id):
        record = self.runs[run_id]
        if not record["loads"]:
            return None, refusal(f"run {run_id} was recorded by QuantForge 0.2.0 without its execution mode")
        return record["spec"], None

    def load_run(self, run_id):
        return (None, None) if run_id not in self.runs else self.loaded(run_id)

    def latest_run(self, market, strategy):
        found = [
            (r["updated"], r["started"], run_id)
            for run_id, r in self.runs.items()
            if r["market"] == market and r["strategy"] == strategy
        ]
        return (None, None) if not found else self.loaded(max(found)[2])

    def identity_matches(self, run_id, current):
        recorded = self.runs[run_id]["identity"]
        if recorded["source"] == "legacy":
            return "unverified"
        if recorded["environment"] != current["environment"]:
            return "environment"
        if recorded["account"] != current["account"]:
            return "account"
        return "ok"

    def append(self, kind, run_id, item):
        self.journal.append((kind, run_id, item))

    # The store's record.

    def change_activation(self, to, at_ms):
        """The activation contract of docs/storage-schema.md, "The store's
        record": inactive -> active -> deactivated -> active; each
        activation is a new epoch and needs a bound store; a deactivation
        keeps the epoch; each change logs one row."""
        if to == "active":
            if self.activation == "active":
                return refusal(f"is already active, at epoch {self.epoch}")
            if self.environment is None:
                return refusal("is bound to no environment yet; bind it before it is activated")
            self.epoch += 1
        elif self.activation != "active":
            return refusal(f"is {self.activation}, and only an active store is deactivated")
        self.control_log.append(
            {"from": self.activation, "to": to, "epoch": self.epoch, "at_ms": at_ms}
        )
        self.activation = to
        return None

    def bind(self, environment):
        if self.environment in (None, environment):
            self.environment = environment
            return None
        return refusal(f"is bound to {self.environment}; a store keeps its environment for life")

    def legacy_runs(self):
        found = sorted(
            (r["started"], run_id) for run_id, r in self.runs.items() if r["identity"]["source"] == "legacy"
        )
        out = []
        for _, run_id in found:
            spec = RUNS[self.runs[run_id]["spec"]]
            out.append(
                {
                    "run_id": run_id,
                    "market": spec["market"],
                    "status": spec["status"],
                    "execution_mode": spec["execution_mode"] if self.runs[run_id]["loads"] else None,
                    "started_at_ms": spec["started_at_ms"],
                }
            )
        return out

    def adopt(self, run_id, ident, mode):
        if ident["source"] != "adopted":
            return refusal(f"identity source is adopted, not {ident['source']}")
        record = self.runs.get(run_id)
        if record is None:
            return refusal(f"no run found for run_id={run_id}")
        if record["identity"]["source"] != "legacy":
            return refusal(f"run {run_id} already has an identity ({record['identity']['source']})")
        if record["loads"] and mode is not None:
            return refusal(f"run {run_id} already records its execution mode")
        if not record["loads"] and mode is None:
            return refusal(f"run {run_id} recorded no execution mode")
        # A run that recorded no mode loads with the one stated, which the
        # scenarios take from its spec.
        assert mode is None or mode == RUNS[record["spec"]]["execution_mode"]
        record["identity"] = ident
        record["loads"] = True
        return None

    # Policies.

    def create_profile(self, document, at):
        ident = document["identity"]
        profile = ident["id"]
        if document["revision"] != 1:
            return refusal(
                f"a profile is created with revision 1 of its policy, not revision {document['revision']}"
            )
        asked = ident["account_ref"]["environment"].lower()
        if self.environment is None:
            return refusal(f"the store is bound to no environment yet, and profile {profile} needs one")
        if self.environment != asked:
            return refusal(f"profile {profile} is for {asked}, and the store is bound to {self.environment}")
        if profile in self.profiles:
            return refusal(f"profile {profile} is already recorded")
        if any(held["owner_tag"] == ident["owner_tag"] for held in self.profiles.values()):
            return refusal(f"owner tag {ident['owner_tag']} already belongs to another profile of this store")
        self.profiles[profile] = ident
        self.policies[profile] = [(1, at, policy_text(document))]
        return None

    def listed_profiles(self):
        return [self.profiles[key] for key in sorted(self.profiles, key=lambda text: text.encode("utf-8"))]

    def read_policy(self, profile, row):
        if row is None:
            return None, None
        says = self.foreign.get((profile, row[0]))
        return (None, refusal(says)) if says else (row[2], None)

    def profile_policy(self, profile):
        rows = self.policies.get(profile)
        return self.read_policy(profile, rows[-1] if rows else None)

    def profile_policy_at(self, profile, revision):
        rows = [row for row in self.policies.get(profile, []) if row[0] == revision]
        return self.read_policy(profile, rows[0] if rows else None)

    def policy_revisions(self, profile):
        return [{"revision": revision, "changed_at_ms": at} for revision, at, _ in self.policies.get(profile, [])]

    def save_policy(self, document, at):
        ident = document["identity"]
        profile, revision = ident["id"], document["revision"]
        if revision == 1:
            return None, refusal(
                f"revision 1 of profile {profile}'s policy is written when the profile is created, and never again"
            )
        held = self.profiles.get(profile)
        if held is None:
            return None, refusal(f"the store holds no profile {profile}")
        if held != ident:
            return None, refusal(
                f"the policy names another account, product family or owner tag than profile {profile} was created with"
            )
        rows = self.policies[profile]
        # Appended only after the revision before it: of two made from one
        # revision the second finds the profile moved on, and changes nothing.
        if rows[-1][0] != revision - 1:
            return False, None
        rows.append((revision, at, policy_text(document)))
        return True, None

    def listed(self, kind, run_id, limit):
        names = [item for k, r, item in self.journal if k == kind and r == run_id]
        names = list(reversed(names))[:limit]
        if kind != "trade":
            return names, None
        rows = [{**TRADES[name], **self.edits.get((run_id, name), {})} for name in names]
        return names, unreadable(rows, TRADE_DECIMALS)

    # The order journal.

    def append_transition(self, name):
        """Appends a row unless one with its key is held: whether it was
        appended."""
        row = TRANSITIONS[name]
        if any(held["key"] == row["key"] for _, held in self.transitions):
            return False
        self.transitions.append((name, row))
        return True

    def listed_transitions(self, order):
        """The rows of the order `order` names, in append order, and the
        refusal of reading them."""
        return self.read_transitions(
            [name for name, row in self.transitions if order_identity(row["subject"]) == order])

    def transitions_since(self, scope, since_ms):
        """The rows of the orders of `scope` recorded at `since_ms` or later,
        in append order, and the refusal of reading them."""
        return self.read_transitions(
            [name for name, row in self.transitions
             if order_scope(row["subject"]) == scope and row["recorded_at_ms"] >= since_ms])

    def read_transitions(self, names):
        """`names`, and the refusal of a total among them that a decimal
        cannot hold exactly."""
        rows = [{**TRANSITIONS[name], **self.transition_edits.get(name, {})} for name in names]
        for row in rows:
            for column in TRANSITION_DECIMALS:
                if row[column] is not None and not holds_exactly(row[column]):
                    return names, refusal(row[column])
        return names, None

    def unsettled(self, scope):
        """The orders of `scope` whose end no row holds, each as its last
        row, in the order those were appended: the orders the exchange gave
        an ID, and the requests no row of their client ID follows."""
        held = [(at, name, row) for at, (name, row) in enumerate(self.transitions)
                if order_scope(row["subject"]) == scope]
        placed, last = {}, {}
        for at, name, row in held:
            client = row["subject"]["client_order_id"]
            last[client] = (at, name, row)
            if row["venue_order_id"] is not None:
                placed.setdefault((client, row["venue_order_id"]), []).append((at, name, row))
        unsettled = [rows[-1] for rows in placed.values()
                     if not any(row["to"] in ORDER_ENDS for _, _, row in rows)]
        unsettled += [(at, name, row) for at, name, row in last.values()
                      if row["venue_order_id"] is None and row["to"] not in ORDER_ENDS]
        return [name for _, name, _ in sorted(unsettled, key=lambda found: found[0])]

    # The account log.

    def append_account_event(self, name):
        """Appends a row unless its run has one with its key: whether it was
        appended."""
        row = ACCOUNT_LOG[name]
        if any((ACCOUNT_LOG[held]["run_id"], ACCOUNT_LOG[held]["key"])
               == (row["run_id"], row["key"]) for held in self.account_log):
            return False
        self.account_log.append(name)
        return True

    def listed_account_events(self, run_id, kind, limit):
        """The last `limit` rows of `kind` in a run's log, the newest first,
        and the refusal of reading them."""
        rows = [(name, {**ACCOUNT_LOG[name], **self.account_edits.get(name, {})})
                for name in reversed(self.account_log)]
        listed = [(name, row) for name, row in rows
                  if row["run_id"] == run_id and row["kind"] == kind][:limit]
        for name, row in listed:
            if row["event"] != ACCOUNT_LOG[name]["event"] or row["kind"] != ACCOUNT_LOG[name]["kind"]:
                return None, refusal(row["key"])
        return [name for name, _ in listed], None


# --- Scenarios ---------------------------------------------------------------


class Scenario:
    """Steps and, from the model, what each must return."""

    def __init__(self, sid, doc):
        self.id, self.doc, self.steps, self.model = sid, doc, [], Model()

    def out(self):
        return {"id": self.id, "doc": self.doc, "steps": self.steps}

    def step(self, op, **fields):
        self.steps.append({"op": op, **fields})

    def upsert(self, market, candles=None, series=None):
        rows = candles if series is None else series_candles(market, series)
        written, refused = self.model.upsert(market, rows)
        source = {"candles": candles} if series is None else {"series": series}
        if refused:
            self.step("upsert", market=market, **source, refused=refused)
        else:
            self.step("upsert", market=market, **source, written=written)

    def load(self, market, start=None, end=None, limit=None):
        expect, refused = self.model.load(market, start, end, limit)
        answer = {"refused": refused} if refused else {"expect": expect}
        self.step("load", market=market, start=start, end=end, limit=limit, **answer)

    def recent(self, market, limit):
        expect, refused = self.model.recent(market, limit)
        answer = {"refused": refused} if refused else {"expect": expect}
        self.step("recent", market=market, limit=limit, **answer)

    def recent_up_to(self, market, end, limit):
        expect, refused = self.model.recent_up_to(market, end, limit)
        answer = {"refused": refused} if refused else {"expect": expect}
        self.step("recent_up_to", market=market, end=end, limit=limit, **answer)

    def max_open_time(self, market):
        self.step("max_open_time", market=market, expect=self.model.max_open_time(market))

    def coverage(self):
        self.step("coverage", expect=self.model.coverage())

    def refresh(self, market):
        self.step("refresh", market=market, expect=self.model.refresh(market))

    def store_bundle(self, data):
        name = bundle_name(data)
        self.step("store_bundle", hash=name, data=data.hex(),
                  expect=self.model.store_bundle(name, data))
        return name

    def load_bundle(self, name):
        self.step("load_bundle", hash=name, expect=self.model.load_bundle(name))

    def submit_job(self, job):
        refused = self.model.submit_job(job)
        extra = {"refused": refused} if refused else {}
        self.step("submit_job", job=job, **extra)

    def job(self, job_id):
        self.step("job", job_id=job_id, expect=self.model.job(job_id))

    def jobs(self, limit):
        self.step("jobs", limit=limit, expect=self.model.listed_jobs(limit))

    def queued_jobs(self):
        self.step("queued_jobs", expect=self.model.queued_jobs())

    def claim_job(self, at):
        self.step("claim_job", at=at, expect=self.model.claim_job(at))

    def finish_job(self, job_id, outcome, at):
        self.step("finish_job", job_id=job_id, outcome=outcome, at=at,
                  expect=self.model.finish_job(job_id, outcome, at))

    def load_result(self, name):
        self.step("load_result", hash=name, expect=self.model.load_result(name))

    def store_job_log(self, job_id, text, at):
        stored, refused = self.model.store_job_log(job_id, text)
        answer = {"refused": refused} if refused else {"expect": stored}
        self.step("store_job_log", job_id=job_id, log_json=text, at=at, **answer)

    def job_log(self, job_id):
        self.step("job_log", job_id=job_id, expect=self.model.job_log(job_id))

    def record_provenance(self, job_id, identity, text, segments, packed, at):
        new, refused = self.model.record_provenance(job_id, identity, text, segments, packed, at)
        answer = {"refused": refused} if refused else {"expect": new}
        self.step("record_provenance", job_id=job_id, identity=identity, provenance_json=text,
                  segments=segments, packed=packed, at=at, **answer)

    def provenance(self, job_id):
        self.step("provenance", job_id=job_id, expect=self.model.job_provenance(job_id))

    def packed_segments(self):
        self.raw_select(PACKED_SQL, self.model.packed_rows())

    def cancel_job(self, job_id, at):
        self.step("cancel_job", job_id=job_id, at=at, expect=self.model.cancel_job(job_id, at))

    def fail_running_jobs(self, failure, at):
        self.step("fail_running_jobs", failure=failure, at=at,
                  expect=self.model.fail_running_jobs(failure, at))

    def resolve(self, market, first, last):
        plan, refused = self.model.resolve(market, first, last)
        if refused:
            self.step("resolve", market=market, first=first, last=last, refused=refused)
        else:
            self.step("resolve", market=market, first=first, last=last, expect=plan)
        return plan

    def load_segment(self, hash_text):
        self.step("load_segment", hash=hash_text, expect=self.model.load_segment(hash_text))

    def create_profile(self, document, at):
        refused = self.model.create_profile(document, at)
        extra = {"refused": refused} if refused else {}
        self.step("create_profile", policy=policy_text(document), at=at, **extra)

    def profiles(self):
        self.step("profiles", expect=self.model.listed_profiles())

    def profile_policy(self, profile):
        found, refused = self.model.profile_policy(profile)
        answer = {"refused": refused} if refused else {"expect": found}
        self.step("profile_policy", profile=profile, **answer)

    def profile_policy_at(self, profile, revision):
        found, refused = self.model.profile_policy_at(profile, revision)
        answer = {"refused": refused} if refused else {"expect": found}
        self.step("profile_policy_at", profile=profile, revision=revision, **answer)

    def policy_revisions(self, profile):
        self.step("policy_revisions", profile=profile, expect=self.model.policy_revisions(profile))

    def save_policy(self, document, at):
        stored, refused = self.model.save_policy(document, at)
        answer = {"refused": refused} if refused else {"expect": stored}
        self.step("save_policy", policy=policy_text(document), at=at, **answer)

    def write_over_policy(self, profile, revision, text, says):
        """Writes other text under a revision's key, behind the store's back;
        `says` is what a read of that row says from then on."""
        self.model.foreign[(profile, revision)] = says
        self.raw_execute(
            f"UPDATE policy_revisions SET policy_json = {sql_text(text)} "
            f"WHERE profile_id = {sql_text(profile)} AND revision = {revision}"
        )

    def raw_select(self, sql, expect):
        self.step("raw_select", sql=sql, expect=expect)

    def raw_contains(self, sql, contains):
        self.step("raw_contains", sql=sql, contains=contains)

    def raw_execute(self, sql):
        self.step("raw_execute", sql=sql)

    def value_types(self, table, column, expect):
        self.step("value_types", table=table, column=column, expect=expect)

    def reopen(self):
        self.step("reopen")

    def create_run(self, run, ident):
        refused = self.model.create_run(RUNS[run], ident)
        extra = {"refused": refused} if refused else {}
        self.step("create_run", run=run, identity=ident, **extra)

    def save_run(self, run):
        refused = self.model.save_run(RUNS[run])
        extra = {"refused": refused} if refused else {}
        self.step("save_run", run=run, **extra)

    def seed_legacy_run(self, run, recorded_mode):
        self.model.seed_legacy(RUNS[run], recorded_mode)
        self.step("raw_execute", sql=legacy_insert(RUNS[run], recorded_mode))

    def load_run(self, run_id):
        found, refused = self.model.load_run(run_id)
        if refused:
            self.step("load_run", run_id=run_id, refused=refused)
        else:
            self.step("load_run", run_id=run_id, expect=found)

    def run_identity(self, run_id):
        record = self.model.runs.get(run_id)
        self.step("run_identity", run_id=run_id, expect=None if record is None else record["identity"])

    def latest_run(self, market, strategy="sma_cross"):
        found, refused = self.model.latest_run(market, strategy)
        if refused:
            self.step("latest_run", market=market, strategy=strategy, refused=refused)
        else:
            self.step("latest_run", market=market, strategy=strategy, expect=found)

    def identity_matches(self, run_id, current):
        expect = self.model.identity_matches(run_id, current)
        self.step("identity_matches", run_id=run_id, invocation=current, expect=expect)

    def append_order_event(self, run_id, order):
        self.model.append("order", run_id, order)
        self.step("append_order_event", run_id=run_id, order=order)

    def list_order_events(self, run_id, limit):
        expect, _ = self.model.listed("order", run_id, limit)
        self.step("list_order_events", run_id=run_id, limit=limit, expect=expect)

    def append_closed_trade(self, run_id, trade):
        self.model.append("trade", run_id, trade)
        self.step("append_closed_trade", run_id=run_id, trade=trade)

    def list_closed_trades(self, run_id, limit):
        expect, refused = self.model.listed("trade", run_id, limit)
        answer = {"refused": refused} if refused else {"expect": expect}
        self.step("list_closed_trades", run_id=run_id, limit=limit, **answer)

    def append_transition(self, name):
        expect = self.model.append_transition(name)
        self.step("append_transition", transition=name, expect=expect)

    def list_transitions(self, order):
        expect, refused = self.model.listed_transitions(order)
        answer = {"refused": refused} if refused else {"expect": expect}
        self.step("list_transitions", order=order, **answer)

    def transitions_since(self, scope, since_ms):
        expect, refused = self.model.transitions_since(scope, since_ms)
        answer = {"refused": refused} if refused else {"expect": expect}
        self.step("transitions_since", scope=scope, since_ms=since_ms, **answer)

    def unsettled_orders(self, scope):
        self.step("unsettled_orders", scope=scope, expect=self.model.unsettled(scope))

    def append_account_event(self, name):
        expect = self.model.append_account_event(name)
        self.step("append_account_event", event=name, expect=expect)

    def list_account_events(self, run_id, kind, limit=10):
        expect, refused = self.model.listed_account_events(run_id, kind, limit)
        answer = {"refused": refused} if refused else {"expect": expect}
        self.step("list_account_events", run_id=run_id, kind=kind, limit=limit, **answer)

    def store_record(self):
        expect = {
            "schema_version": SCHEMA_VERSION,
            "environment": self.model.environment,
            "activation": self.model.activation,
            "activation_epoch": self.model.epoch,
        }
        self.step("store_record", expect=expect)

    def activate(self, at_ms):
        refused = self.model.change_activation("active", at_ms)
        answer = {"refused": refused} if refused else {}
        self.step("activate", at_ms=at_ms, **answer)

    def deactivate(self, at_ms):
        refused = self.model.change_activation("deactivated", at_ms)
        answer = {"refused": refused} if refused else {}
        self.step("deactivate", at_ms=at_ms, **answer)

    def control_events(self):
        self.step("control_events", expect=list(self.model.control_log))

    def migrations(self):
        self.step("migrations", expect=[{"to_version": SCHEMA_VERSION, "from_version": 0}])

    def bind_environment(self, environment):
        refused = self.model.bind(environment)
        answer = {"refused": refused} if refused else {}
        self.step("bind_environment", environment=environment, **answer)

    def legacy_runs(self):
        self.step("legacy_runs", expect=self.model.legacy_runs())

    def adopt_run(self, run_id, ident, mode=None):
        refused = self.model.adopt(run_id, ident, mode)
        answer = {"refused": refused} if refused else {}
        self.step("adopt_run", run_id=run_id, identity=ident, execution_mode=mode, **answer)


def where(market):
    exchange, symbol, interval = MARKETS[market]
    return f"exchange = '{exchange}' AND symbol = '{symbol}' AND interval = '{interval}'"


# --- Journal records ---------------------------------------------------------

POSITION_FLAT = {"qty": "0", "entry_price": None, "entry_time_ms": None, "entry_order_id": None}


def run(name, run_id, market="spot", **fields):
    out = {
        "name": name,
        "run_id": run_id,
        "market": market,
        "strategy_name": "sma_cross",
        "strategy_config": {"kind": "sma_cross", "fast": 20, "slow": 50},
        "execution_mode": "dry_run",
        "status": "running",
        "last_processed_open_time_ms": None,
        "started_at_ms": T,
        "updated_at_ms": T,
        "stopped_at_ms": None,
        "last_error": None,
        "position": POSITION_FLAT,
    }
    out.update(fields)
    return out


OPEN_POSITION = {
    "qty": "0.00120",
    "entry_price": "67012.34000000",
    "entry_time_ms": T + 60_000,
    "entry_order_id": "1321003749386327552",
}

RUNS = {
    r["name"]: r
    for r in [
        run(
            "full",
            "run-1",
            execution_mode="live",
            last_processed_open_time_ms=T + 120_000,
            updated_at_ms=T + 180_000,
            last_error="the last poll timed out",
            position=OPEN_POSITION,
            strategy_config={"kind": "sma_cross", "fast": 7, "slow": 25, "note": "ünïcode"},
        ),
        run("first", "run-1"),
        run(
            "first_stopped",
            "run-1",
            status="stopped",
            last_processed_open_time_ms=T + 120_000,
            updated_at_ms=T + 180_000,
            stopped_at_ms=T + 180_000,
        ),
        run("second", "run-2", market="eth"),
        run("older", "run-a", updated_at_ms=1_000),
        run("newer", "run-b", updated_at_ms=2_000),
        run("other_strategy", "run-c", strategy_name="other_strategy", updated_at_ms=3_000),
        run("other_interval", "run-d", market="spot_5m", updated_at_ms=4_000),
        run("other_venue", "run-e", market="bybit_spot", updated_at_ms=5_000),
        run("other_family", "run-f", market="linear", updated_at_ms=6_000),
        run("tie_m", "run-m", updated_at_ms=9_000, started_at_ms=1),
        run("tie_a", "run-a", updated_at_ms=9_000, started_at_ms=2),
        run("tie_z", "run-z", updated_at_ms=9_000, started_at_ms=2),
        run("tie_q", "run-q", updated_at_ms=9_000, started_at_ms=3),
        run("tie_m_later", "run-m", updated_at_ms=9_500, started_at_ms=1),
        # Byte order puts "B" (0x42) before "a" (0x61); a linguistic
        # collation would not.
        run("tie_upper", "run-B", updated_at_ms=9_000, started_at_ms=2),
        run("tie_lower", "run-a", updated_at_ms=9_000, started_at_ms=2),
        run(
            "legacy",
            "run-legacy",
            execution_mode="live",
            status="stopped",
            last_processed_open_time_ms=T + 60_000,
            updated_at_ms=T + 120_000,
            stopped_at_ms=T + 120_000,
            position={"qty": "0.0254", "entry_price": "3933.07", "entry_time_ms": T + 60_100, "entry_order_id": "7"},
        ),
        run("legacy_no_mode", "run-old", updated_at_ms=T + 120_000),
        # Byte order lists "run-Z" first; a linguistic collation would not.
        run("legacy_upper", "run-Z", updated_at_ms=T + 120_000),
    ]
}

# The serde tokens of the run's state_json, as a migration leaves it and as
# any build reads it: the dual channels of the enums (wire forms in columns,
# tokens in JSON).
TOKENS = {
    "binance_spot": "BinanceSpot",
    "1m": "M1",
    "dry_run": "DryRun",
    "live": "Live",
    "running": "Running",
    "stopped": "Stopped",
}


def state_json(spec, recorded_mode=True):
    exchange, symbol, interval = MARKETS[spec["market"]]
    state = {
        "run_id": spec["run_id"],
        "market": {"exchange": TOKENS[exchange], "symbol": symbol, "interval": TOKENS[interval]},
        "strategy_name": spec["strategy_name"],
        "strategy_config": spec["strategy_config"],
        "execution_mode": TOKENS[spec["execution_mode"]],
        "status": TOKENS[spec["status"]],
        "last_processed_open_time_ms": spec["last_processed_open_time_ms"],
        "started_at_ms": spec["started_at_ms"],
        "updated_at_ms": spec["updated_at_ms"],
        "stopped_at_ms": spec["stopped_at_ms"],
        "last_error": spec["last_error"],
        "position": spec["position"],
    }
    if not recorded_mode:
        del state["execution_mode"]
    return json.dumps(state, separators=(",", ":"))


def sql_text(value):
    return "NULL" if value is None else "'" + str(value).replace("'", "''") + "'"


def legacy_insert(spec, recorded_mode):
    """A run as the schema-5 migration leaves one an earlier build wrote:
    no environment, no account, source legacy, its JSON kept beside it."""
    exchange, symbol, interval = MARKETS[spec["market"]]
    text = state_json(spec, recorded_mode)
    values = [
        sql_text(spec["run_id"]),
        sql_text(exchange),
        sql_text(symbol),
        sql_text(interval),
        sql_text(spec["strategy_name"]),
        sql_text(spec["status"]),
        sql_text(text),
        str(spec["started_at_ms"]),
        str(spec["updated_at_ms"]),
        "NULL" if spec["stopped_at_ms"] is None else str(spec["stopped_at_ms"]),
        sql_text(spec["last_error"]),
        "NULL",
        "NULL",
        "NULL",
        "'legacy'",
        "NULL",
        sql_text(text),
    ]
    return (
        "INSERT INTO bot_runs(run_id, exchange, symbol, interval, strategy_name, status, "
        "state_json, started_at_ms, updated_at_ms, stopped_at_ms, last_error, environment, "
        "account_kind, account_id, identity_source, identity_at_ms, legacy_state_json) "
        f"VALUES ({', '.join(values)})"
    )


def order(name, order_id, **fields):
    out = {
        "name": name,
        "symbol": "BTCUSDT",
        "side": "BUY",
        "order_type": "MARKET",
        "status": "FILLED",
        "order_id": order_id,
        "client_order_id": f"qf-{name}",
        "requested_qty": None,
        "requested_quote_qty": "100.00",
        "executed_qty": "0.00150",
        "cumulative_quote_qty": "100.5180000",
        "avg_price": "67012.00",
        "transact_time_ms": T + 1,
        "fills": [
            {
                "price": "67012.00",
                "qty": "0.00150",
                "commission": "0.00000150",
                "commission_asset": "BTC",
                "trade_id": order_id,
            }
        ],
        "raw": {"orderId": order_id, "note": name},
    }
    out.update(fields)
    return out


ORDERS = {
    o["name"]: o
    for o in [
        order("o1", "1"),
        order("o2", "2", side="SELL", fills=None, executed_qty=None, cumulative_quote_qty=None),
        order("o3", "1321003749386327552", status="PARTIALLY_FILLED", fills=[]),
        order("o7", "7"),
        order("unknown_id", None, client_order_id=None, fills=None, avg_price=None, raw={}),
    ]
}


def trade(name, entry_time_ms, **fields):
    out = {
        "name": name,
        "symbol": "BTCUSDT",
        "entry_time_ms": entry_time_ms,
        "exit_time_ms": entry_time_ms + 60_000,
        "entry_price": "67012.34000000",
        "exit_price": "67100.10",
        "qty": "0.00150",
        "gross_quote_pnl": "0.131640000000",
        "entry_order_id": "7",
        "exit_order_id": "8",
    }
    out.update(fields)
    return out


TRADES = {
    t["name"]: t
    for t in [
        trade("t1", T),
        trade("t2", T + 120_000, entry_order_id=None, exit_order_id=None, qty="0.010", gross_quote_pnl="-0.5"),
        trade("t3", T + 240_000, entry_order_id="a1b2c3-d4", exit_order_id="00000042"),
    ]
}


# --- The order journal's rows -----------------------------------------------

TRANSITION_DECIMALS = ["executed_qty", "cumulative_quote_qty", "average_price"]


def order_identity(subject):
    """What names an order in the journal: where it was sent, from which
    account, its symbol and its client order ID."""
    return {field: subject[field]
            for field in ("exchange", "environment", "account", "symbol", "client_order_id")}


def order_scope(subject):
    """What the orders of one market that one account placed share: an
    order's identity but for its client order ID."""
    return {field: subject[field] for field in ("exchange", "environment", "account", "symbol")}


def moved(row, **subject):
    """`row` as the same order under another identity would leave it, its
    key derived again."""
    out = {**row, "subject": {**row["subject"], **subject}}
    out["key"] = transition_key(out)
    return out


LIFECYCLE = lifecycle_cases()
# Each row of each case of the order lifecycle cases, named `c<case>.<row>`.
TRANSITIONS = {
    f"c{number}.{index}": row
    for number, case in enumerate(LIFECYCLE, 1)
    for index, row in enumerate(case["rows"], 1)
}
FIRST = TRANSITIONS["c1.1"]
# The first case's request under the same client ID, each from somewhere
# else: none of them is that order.
TRANSITIONS.update({
    "elsewhere.symbol": moved(FIRST, symbol="ETHUSDT"),
    "elsewhere.exchange": moved(FIRST, exchange="bybit_spot"),
    "elsewhere.environment": moved(FIRST, environment="mainnet"),
    "elsewhere.account": moved(FIRST, account={"kind": "key_fingerprint", "id": fingerprint("b")}),
    "elsewhere.venue_account": moved(FIRST, account={"kind": "venue", "id": "71002233"}),
    "elsewhere.nowhere": moved(FIRST, environment=None, account=None),
})
# A client ID the exchange took three times: an order refused, one filled,
# and a request nothing has answered.
TRANSITIONS.update({
    f"reused.{index}": row
    for index, row in enumerate(lifecycle_resumptions()[1]["rows"], 1)
})
# The first case's client ID sent again while that order rests, and refused
# for it.
AGAIN, AGAIN_REQUEST = Lifecycle.requested(FIRST["subject"], 200_000)
TRANSITIONS["again.1"] = AGAIN_REQUEST
TRANSITIONS["again.2"] = AGAIN.rejected(
    {"kind": "rejected", "code": -2010, "reason": "Duplicate order sent."}, 200_010)


# --- The account log's rows --------------------------------------------------


def stored(event):
    """An event as the log's column holds it: compact JSON, its members in
    the order docs/storage-schema.md gives them."""
    return json.dumps(event, separators=(",", ":"), ensure_ascii=False)


def filled(run_id, source, trade_id, order_id, qty, quote_qty, recorded_at_ms,
           commission="0.00000000", commission_asset="BTC", price="30000.43"):
    """One trade of the account: its key is its market and the exchange's
    IDs for its order and itself, whichever report brought it."""
    return {
        "run_id": run_id,
        "key": f"fill|BTCUSDT|{order_id}|{trade_id}",
        "kind": "fill",
        "event": stored({"Fill": {"source": source, "trade": {
            "symbol": "BTCUSDT", "trade_id": trade_id, "order_id": order_id, "side": "Buy",
            "price": price, "qty": qty, "quote_qty": quote_qty, "commission": commission,
            "commission_asset": commission_asset, "time_ms": T + 100}}}),
        "venue_time_ms": T + 100,
        "recorded_at_ms": recorded_at_ms,
    }


def balances(run_id, name, source, held, venue_time_ms, recorded_at_ms):
    return {
        "run_id": run_id,
        "key": f"balances|{name}",
        "kind": "balances",
        "event": stored({"Balances": {"source": source, "balances": [
            {"asset": asset, "free": free, "locked": locked} for asset, free, locked in held]}}),
        "venue_time_ms": venue_time_ms,
        "recorded_at_ms": recorded_at_ms,
    }


def feed(run_id, name, state, recorded_at_ms):
    return {"run_id": run_id, "key": f"feed|{name}", "kind": "feed",
            "event": stored({"Feed": state}), "venue_time_ms": None,
            "recorded_at_ms": recorded_at_ms}


def compared(run_id, name, trigger, position_qty, drifts, recorded_at_ms):
    """A comparison of the run's journal with its exchange: what for, what
    the run held after it, and each place where the two differed."""
    return {"run_id": run_id, "key": f"reconciliation|{name}", "kind": "reconciliation",
            "event": stored({"Reconciliation": {
                "trigger": trigger, "position_qty": position_qty, "drifts": drifts}}),
            "venue_time_ms": None, "recorded_at_ms": recorded_at_ms}


ACCOUNT_KINDS = ["fill", "balances", "feed", "reconciliation"]
PUSHED = filled("run-1", "Stream", "28457", "4242", "0.00400000", "120.00172000", T + 150,
                commission="0.00000400")
ACCOUNT_LOG = {
    "live": feed("run-1", "a1", {"Live": {
        "connection": 1, "subscription": "0", "orders": 0, "fills": 0, "complete": True}}, T),
    "pushed": PUSHED,
    # The same fill, read back from the account's trades after an outage.
    "read": filled("run-1", "Query", "28457", "4242", "0.00400000", "120.00172000", T + 9_000,
                   commission="0.00000400"),
    # A trade of zero cost, paid in an asset that is not ASCII, and one whose
    # exchange named no asset.
    "second": filled("run-1", "Stream", "28458", "4242", "0.0030", "90.00345000", T + 160,
                     commission_asset="BTCÜ"),
    "unnamed": filled("run-1", "Query", "28459", "4243", "1", "30000.43", T + 170,
                      commission="1.10", commission_asset=None),
    "other": filled("run-2", "Stream", "28457", "4242", "0.00400000", "120.00172000", T + 150,
                    commission="0.00000400"),
    "opening": balances("run-1", "b1", "Query",
                        [("BTC", "0.00000000", "0.00000000"),
                         ("USDT", "900.10000000", "0.00000000")], None, T + 10),
    "after": balances("run-1", "b2", "Stream",
                      [("BTC", "0.00399600", "0"), ("USDT", "780.09828000", "10.50")],
                      T + 100, T + 155),
    "refused": feed("run-1", "a2", {"Polling": {
        "reason": "exchange request failed: signature: status 401, code -1022: Signature for "
                  "this request is not valid.",
        "kind": "signature", "code": -1022}}, T + 5_000),
    "closed": feed("run-1", "a3", {"Polling": {
        "reason": "the exchange closed the connection", "kind": None, "code": None}}, T + 6_000),
    "ended": feed("run-1", "a4", "Ended", T + 60_000),
    # A run in step with its exchange, one that took what its entry bought,
    # and one that halted: over an order the exchange named by its own ID
    # alone, and over an amount, which is no order's.
    "in_step": compared("run-1", "c1", "Start", "0", [], T + 5),
    "adopted": compared("run-1", "c2", "Start", "0.00399600", [
        {"class": "OrderMissing", "action": "Adopt",
         "order": {"client_order_id": "qf-entry-1a2b3c4d-lmn1", "venue_order_id": "4242",
                   "side": "Buy", "status": "Filled", "executed_qty": "0.00400000"},
         "detail": "BUY order qf-entry-1a2b3c4d-lmn1 (venue order 4242) executed 0.00400000 "
                   "BTC, which the run's position lacked",
         "remedy": None}], T + 70_000),
    "halted": compared("run-1", "c3", "Reconnect", "0.00399600", [
        {"class": "OrderUnknown", "action": "Halt",
         "order": {"client_order_id": None, "venue_order_id": "4300", "side": "Sell",
                   "status": None, "executed_qty": None},
         "detail": "SELL venue order 4300 is open at the exchange", "remedy": "cancel it"},
        {"class": "PositionMismatch", "action": "Halt", "order": None,
         "detail": "the run's position is 0.00399600 BTC, but its orders left 0.10 BTC",
         "remedy": "see what moved it"}], T + 80_000),
    "elsewhere": compared("run-2", "c4", "Execution", "0.010", [], T + 70_000),
}

# --- The candle scenarios ----------------------------------------------------


def candle_scenarios():
    out = []

    s = Scenario("candles.empty_market", "a market without candles reads nothing")
    s.upsert("eth", [candle(T, "1")])
    s.load("spot")
    s.recent("spot", 5)
    s.recent_up_to("spot", T, 5)
    s.max_open_time("spot")
    out.append(s)

    s = Scenario(
        "candles.written_counts_statements",
        "an upsert counts the candles it was given, not the rows it added",
    )
    pair = [candle(0, "101"), candle(MINUTE, "102")]
    s.upsert("spot", [])
    s.upsert("spot", pair)
    s.upsert("spot", pair)
    s.load("spot")
    out.append(s)

    s = Scenario(
        "candles.duplicate_overwrites",
        "a candle written again under its open time replaces every other column",
    )
    s.upsert("spot", [candle(0, "105")])
    s.upsert(
        "spot",
        [
            candle(
                0,
                "106",
                close_time_ms=59_000,
                open="101",
                high="111",
                low="91",
                volume="43.21",
                trades=43,
            )
        ],
    )
    s.load("spot")
    out.append(s)

    s = Scenario(
        "candles.every_column_counts",
        "a candle written again with any one column changed is stored with that change",
    )
    stored = candle(0, "100")
    s.upsert("spot", [stored])
    for column, value in [
        ("close_time_ms", 59_000),
        ("open", "99"),
        ("high", "101"),
        ("low", "98"),
        ("close", "100.5"),
        ("volume", "2.000"),
        ("trades", 2),
    ]:
        # Each write differs from the stored row in this one column.
        stored = {**stored, column: value}
        s.upsert("spot", [stored])
        s.load("spot")
    out.append(s)

    s = Scenario("candles.later_duplicate_wins", "of two candles with one open time in a batch, the later is kept")
    s.upsert("spot", [candle(0, "1"), candle(MINUTE, "5"), candle(0, "2")])
    s.load("spot")
    out.append(s)

    s = Scenario(
        "candles.bounds_order_and_limit",
        "a load is ascending with both bounds included and keeps the oldest; recent keeps the newest, ascending",
    )
    # Closes fall as open times rise, so no other column can pass for time.
    ordered = [candle(i * MINUTE, close) for i, close in enumerate(["105", "104", "103", "102", "101"])]
    s.upsert("spot", [ordered[i] for i in (3, 0, 4, 2, 1)])
    s.load("spot", start=MINUTE, end=3 * MINUTE)
    s.load("spot")
    s.load("spot", limit=2)
    s.load("spot", start=MINUTE, limit=2)
    s.recent("spot", 2)
    s.recent("spot", 50)
    out.append(s)

    s = Scenario("candles.empty_ranges", "a range holding no candle, a zero limit and a reversed range read nothing")
    s.upsert("spot", [candle(0, "1"), candle(2 * MINUTE, "2"), candle(4 * MINUTE, "3")])
    s.load("spot", start=3 * MINUTE, end=MINUTE)
    s.load("spot", start=MINUTE, end=2 * MINUTE - 1)
    s.load("spot", limit=0)
    s.recent("spot", 0)
    s.load("spot", start=5 * MINUTE)
    s.load("spot", end=-1)
    out.append(s)

    s = Scenario("candles.exact_bounds", "a bound on a candle's open time includes it, and one past it does not")
    s.upsert("spot", [candle(0, "1"), candle(2 * MINUTE, "2"), candle(4 * MINUTE, "3")])
    s.load("spot", start=2 * MINUTE, end=2 * MINUTE)
    s.load("spot", start=2 * MINUTE + 1, end=4 * MINUTE - 1)
    s.load("spot", start=2 * MINUTE - 1, end=2 * MINUTE + 1)
    out.append(s)

    s = Scenario(
        "candles.recent_up_to_bounds",
        "a read of the newest candles up to a time is ascending and keeps the newest: a time on a candle's open time includes it, one between two candles reads up to the earlier, and one before the first candle reads nothing",
    )
    # Two minutes apart, so a time can fall between two candles; closes
    # fall as open times rise, so no other column can pass for time.
    spaced = [candle(i * 2 * MINUTE, close) for i, close in enumerate(["105", "104", "103", "102", "101"])]
    s.upsert("spot", [spaced[i] for i in (3, 0, 4, 2, 1)])
    s.recent_up_to("spot", 4 * MINUTE, 2)
    s.recent_up_to("spot", 5 * MINUTE, 2)
    s.recent_up_to("spot", 4 * MINUTE - 1, 2)
    s.recent_up_to("spot", 8 * MINUTE, 2)
    s.recent_up_to("spot", I64_MAX, 2)
    s.recent("spot", 2)
    s.recent_up_to("spot", 0, 2)
    s.recent_up_to("spot", -1, 2)
    s.recent_up_to("spot", I64_MIN, 2)
    out.append(s)

    s = Scenario(
        "candles.recent_up_to_limits",
        "a read up to a time with a zero limit reads nothing, and one whose limit is beyond the candles up to that time reads every one of them, the largest limit there is included",
    )
    s.upsert("spot", [candle(i * MINUTE, f"{101 + i}") for i in range(6)])
    s.recent_up_to("spot", 3 * MINUTE, 0)
    s.recent_up_to("spot", 3 * MINUTE, 3)
    s.recent_up_to("spot", 3 * MINUTE, 4)
    s.recent_up_to("spot", 3 * MINUTE, 5)
    s.recent_up_to("spot", 3 * MINUTE, 2**64 - 1)
    out.append(s)

    s = Scenario(
        "candles.recent_up_to_across_a_gap",
        "where the store lacks candles before a time, a read up to it keeps the newest the store holds, however long the stretch it lacks",
    )
    # A hundred candles, a stretch of ten thousand the store lacks, then
    # three: a resumed run's warm-up over a store that lacks nearly a week
    # of bars.
    s.upsert("spot", series={"from": T, "count": 100})
    s.upsert("spot", series={"from": T, "count": 10_103, "range": [10_100, 10_103]})
    s.recent_up_to("spot", T + 10_101 * MINUTE, 5)
    s.recent_up_to("spot", T + 10_100 * MINUTE, 1)
    s.recent_up_to("spot", T + 10_100 * MINUTE - 1, 3)
    s.recent_up_to("spot", T + 5_000 * MINUTE, 2)
    out.append(s)

    s = Scenario(
        "candles.recent_up_to_markets_isolated",
        "a read up to a time reads only its own market's candles, whatever other product lines, symbols and intervals hold before and after that time",
    )
    s.upsert("spot", [candle(T + i * 2 * MINUTE, f"10{i}") for i in range(3)])
    # Each beside the spot market's key: the product line before it, the
    # symbol and the interval after it, and the other venue.
    s.upsert("linear", [candle(T + (i - 5) * MINUTE, "201") for i in range(10)])
    s.upsert("eth", [candle(T + (i - 5) * MINUTE, "301") for i in range(10)])
    s.upsert("spot_5m", [candle(T + (i - 1) * 5 * MINUTE, f"40{i}", interval="5m") for i in range(3)])
    s.upsert("bybit_spot", [candle(T + MINUTE, "501")])
    s.recent_up_to("spot", T + 3 * MINUTE, 50)
    s.recent_up_to("spot", T - MINUTE, 50)
    s.recent_up_to("linear", T + 3 * MINUTE, 3)
    s.recent_up_to("spot_5m", T + 3 * MINUTE, 50)
    s.recent_up_to("eth_5m", T + 3 * MINUTE, 50)
    out.append(s)

    s = Scenario(
        "candles.markets_isolated",
        "the same open time on every product line, symbol and interval reads back only its own candle",
    )
    names = ["spot", "linear", "inverse", "bybit_spot", "bybit_linear", "bybit_inverse", "eth", "spot_5m"]
    for index, market in enumerate(names):
        s.upsert(market, [candle(T, f"{100 + index}.{index}0", interval=MARKETS[market][2])])
    for market in names:
        s.load(market)
        s.max_open_time(market)
    s.max_open_time("eth_5m")
    s.recent("eth_5m", 1)
    out.append(s)

    s = Scenario("candles.decimal_scale", "every decimal column keeps the text it was written with, scale included")
    scaled = candle(0, "105.5000", open="100.50", high="110.000", low="0.010", volume="12.340")
    s.upsert("spot", [scaled, candle(MINUTE, "0.0000001", volume="123456789.123456789012345678")])
    s.load("spot")
    s.raw_select(
        f"SELECT open, high, low, close, volume FROM candles WHERE {where('spot')} ORDER BY open_time_ms",
        [
            ["100.50", "110.000", "0.010", "105.5000", "12.340"],
            ["0.0000001", "0.0000001", "0.0000001", "0.0000001", "123456789.123456789012345678"],
        ],
    )
    out.append(s)

    s = Scenario("candles.unknown_trades", "an unknown trade count stays unknown and is not zero")
    s.upsert("spot", [candle(0, "1", trades=None), candle(MINUTE, "1", trades=0)])
    s.load("spot")
    s.upsert("spot", [candle(0, "1", trades=0)])
    s.load("spot", end=0)
    s.upsert("spot", [candle(0, "1", trades=None)])
    s.load("spot", end=0)
    out.append(s)

    s = Scenario("candles.trade_count_range", "every trade count from 0 to the largest unsigned 64-bit one reads back unchanged")
    counts = [0, 1, I64_MAX, I64_MAX + 1, 2**64 - 1]
    s.upsert("spot", [candle(i * MINUTE, "1", trades=count) for i, count in enumerate(counts)])
    s.load("spot")
    s.recent("spot", 2)
    out.append(s)

    s = Scenario("candles.unwritable_batch", "a batch holding a candle no segment window can hold is refused whole")
    far = candle(I64_MAX - 100, "1", close_time_ms=I64_MAX)
    s.upsert("spot", [candle(T, "1"), far])
    s.load("spot")
    s.max_open_time("spot")
    out.append(s)

    s = Scenario("candles.reopened", "a store opened again on the same database resumes from its newest candle")
    s.upsert("spot", [candle(i * MINUTE, "101") for i in range(3)])
    s.reopen()
    s.max_open_time("spot")
    s.load("spot")
    out.append(s)

    s = Scenario(
        "candles.inexact_text_refused",
        "stored text a decimal cannot hold exactly is refused by every read that returns it, never rounded",
    )
    s.upsert("spot", [candle(T + i * MINUTE, "101") for i in range(3)])
    # Written behind the store's back: 29 decimal places.
    s.raw_execute(f"UPDATE candles SET close = '{INEXACT}' WHERE {where('spot')} AND open_time_ms = {T + MINUTE}")
    s.model.candles["spot"][T + MINUTE]["close"] = INEXACT
    s.load("spot")
    s.load("spot", end=T)
    s.recent("spot", 1)
    s.recent("spot", 2)
    s.recent_up_to("spot", T, 1)
    s.recent_up_to("spot", T + MINUTE, 1)
    s.recent_up_to("spot", T + 2 * MINUTE, 1)
    s.recent_up_to("spot", T + 2 * MINUTE, 2)
    s.max_open_time("spot")
    out.append(s)

    s = Scenario(
        "candles.coverage",
        "every market's first and last open time, under its own key, and nothing of a key this build cannot read back",
    )
    s.coverage()
    s.upsert("spot", [candle(T + i * MINUTE, "101") for i in (0, 1, 1500)])
    s.upsert("linear", [candle(T + 7 * MINUTE, "102")])
    s.upsert("bybit_spot", [candle(T - DAY, "103"), candle(T, "103")])
    s.upsert("eth", [candle(-MINUTE, "104")])
    s.upsert("spot_5m", [candle(T, "105", interval="5m")])
    # Keys only a later build, or a hand, could write: a product line, a
    # symbol not in its normalized form, an empty one, and an interval.
    for exchange, symbol, interval in [
        ("okx_spot", "BTCUSDT", "1m"),
        ("binance_spot", "btcusdt", "1m"),
        ("binance_spot", "", "1m"),
        ("binance_spot", "BTCUSDT", "2m"),
    ]:
        s.raw_execute(
            "INSERT INTO candles(exchange, symbol, interval, open_time_ms, close_time_ms, open, "
            "high, low, close, volume, trades) VALUES "
            f"('{exchange}', '{symbol}', '{interval}', {T}, {T + MINUTE - 1}, '1', '1', '1', '1', '1', NULL)"
        )
    s.coverage()
    s.upsert("spot", [candle(T - 3 * MINUTE, "100")])
    s.coverage()
    out.append(s)
    return out


# --- The journal scenarios ---------------------------------------------------


def journal_scenarios():
    out = []
    testnet_a = identity("testnet", "a")

    s = Scenario("journal.round_trip", "a run reads back in full: position, cursor, error and configuration")
    s.create_run("full", testnet_a)
    s.load_run("run-1")
    s.run_identity("run-1")
    out.append(s)

    s = Scenario("journal.unknown_run", "a run never created reads nothing")
    s.create_run("first", identity())
    s.load_run("missing")
    s.run_identity("missing")
    s.list_order_events("missing", 10)
    s.list_closed_trades("missing", 10)
    s.latest_run("eth")
    out.append(s)

    s = Scenario("journal.created_once", "a run is created once, and its first identity stays")
    s.create_run("first", testnet_a)
    s.create_run("first", identity())
    s.run_identity("run-1")
    s.create_run("second", LEGACY_IDENTITY)
    s.load_run("run-2")
    out.append(s)

    s = Scenario("journal.saved_after_created", "a run is saved only after it was created")
    s.save_run("first")
    s.load_run("run-1")
    s.run_identity("run-1")
    out.append(s)

    s = Scenario("journal.save_keeps_identity", "saving replaces the state and never the identity")
    s.create_run("first", testnet_a)
    s.save_run("first_stopped")
    s.load_run("run-1")
    s.run_identity("run-1")
    s.raw_select(
        "SELECT environment, account_kind, account_id, identity_source, status FROM bot_runs "
        "WHERE run_id = 'run-1'",
        [["testnet", "key_fingerprint", fingerprint("a"), "recorded", "stopped"]],
    )
    s.raw_select("SELECT CAST(COUNT(*) AS TEXT) FROM bot_runs", [["1"]])
    out.append(s)

    s = Scenario(
        "journal.last_save_wins",
        "the last save replaces the state whatever its times, and a refused create changes nothing: one process drives a run at a time",
    )
    s.create_run("first", identity())
    s.save_run("first_stopped")
    # Older than the save before it, as a second process driving the run
    # would write: it still replaces the state.
    s.save_run("first")
    s.load_run("run-1")
    s.create_run("full", identity("testnet", "key-a"))
    s.load_run("run-1")
    s.run_identity("run-1")
    out.append(s)

    s = Scenario(
        "journal.latest_per_market",
        "the latest run is the last updated of its market and strategy; another strategy, interval, venue or family never wins",
    )
    for name in ["older", "newer", "other_strategy", "other_interval", "other_venue", "other_family"]:
        s.create_run(name, identity())
    s.latest_run("spot")
    s.latest_run("spot", "other_strategy")
    s.latest_run("spot_5m")
    s.latest_run("bybit_spot")
    s.latest_run("linear")
    s.latest_run("eth")
    out.append(s)

    s = Scenario(
        "journal.latest_tie",
        "of runs updated in the same millisecond the one started later is the latest, then the greater run ID",
    )
    # Created in the order that a store returning the first row it finds
    # would get wrong.
    s.create_run("tie_m", identity())
    s.create_run("tie_a", identity())
    s.latest_run("spot")
    s.create_run("tie_z", identity())
    s.latest_run("spot")
    s.create_run("tie_q", identity())
    s.latest_run("spot")
    s.save_run("tie_m_later")
    s.latest_run("spot")
    out.append(s)

    s = Scenario(
        "journal.latest_tie_by_bytes",
        "on a tie of both times, run IDs compare byte by byte, so run-a outranks run-B whatever the database's collation",
    )
    s.create_run("tie_lower", identity())
    s.create_run("tie_upper", identity())
    s.latest_run("spot")
    out.append(s)

    s = Scenario("journal.order_events", "order events read back newest first, up to the limit, exactly as appended")
    s.create_run("first", identity())
    for o in ["o1", "o2", "o3", "unknown_id"]:
        s.append_order_event("run-1", o)
    s.list_order_events("run-1", 10)
    s.list_order_events("run-1", 2)
    s.list_order_events("run-1", 0)
    # Venue IDs are text, however much they look like numbers.
    s.value_types("order_events", "order_id", ["text"])
    out.append(s)

    s = Scenario("journal.duplicate_event", "an order event appended twice is listed twice")
    s.create_run("first", identity())
    s.append_order_event("run-1", "o7")
    s.append_order_event("run-1", "o7")
    s.list_order_events("run-1", 10)
    out.append(s)

    s = Scenario(
        "journal.closed_trades",
        "closed trades read back newest first with their scale and their missing order IDs",
    )
    s.create_run("first", identity())
    for t in ["t1", "t2", "t3"]:
        s.append_closed_trade("run-1", t)
    s.list_closed_trades("run-1", 10)
    s.list_closed_trades("run-1", 1)
    s.value_types("closed_trades", "entry_order_id", ["text"])
    s.value_types("closed_trades", "exit_order_id", ["text"])
    out.append(s)

    s = Scenario(
        "journal.inexact_text_refused",
        "a closed trade whose stored text a decimal cannot hold exactly is refused when listed, never rounded",
    )
    s.create_run("first", identity())
    for t in ["t1", "t2"]:
        s.append_closed_trade("run-1", t)
    # Written behind the store's back: 29 decimal places.
    s.raw_execute(f"UPDATE closed_trades SET qty = '{INEXACT}' WHERE run_id = 'run-1' AND entry_time_ms = {T}")
    s.model.edits[("run-1", "t1")] = {"qty": INEXACT}
    s.list_closed_trades("run-1", 1)
    s.list_closed_trades("run-1", 10)
    out.append(s)

    s = Scenario("journal.runs_apart", "two runs' journals never mix")
    s.create_run("first", identity())
    s.create_run("second", identity())
    s.append_order_event("run-1", "o1")
    s.append_order_event("run-2", "o2")
    s.append_order_event("run-1", "o3")
    s.append_closed_trade("run-2", "t1")
    s.append_closed_trade("run-1", "t2")
    s.list_order_events("run-1", 10)
    s.list_order_events("run-2", 10)
    s.list_closed_trades("run-1", 10)
    s.list_closed_trades("run-2", 10)
    out.append(s)

    s = Scenario("journal.reopened", "a store opened again on the same database loads a run for resume")
    s.create_run("full", testnet_a)
    s.reopen()
    s.load_run("run-1")
    s.run_identity("run-1")
    out.append(s)

    s = Scenario(
        "journal.wire_forms",
        "columns hold the wire forms and the JSON the serde tokens",
    )
    s.create_run("first", identity())
    s.append_order_event("run-1", "o1")
    s.raw_select(
        "SELECT exchange, symbol, interval, strategy_name, status FROM bot_runs WHERE run_id = 'run-1'",
        [["binance_spot", "BTCUSDT", "1m", "sma_cross", "running"]],
    )
    s.raw_contains(
        "SELECT state_json FROM bot_runs WHERE run_id = 'run-1'",
        ['"BinanceSpot"', '"M1"', '"DryRun"', '"Running"'],
    )
    s.raw_select(
        "SELECT symbol, side, order_type, status, order_id FROM order_events WHERE run_id = 'run-1'",
        [["BTCUSDT", "BUY", "MARKET", "FILLED", "1"]],
    )
    s.raw_contains("SELECT raw_json FROM order_events WHERE run_id = 'run-1'", ['"Buy"', '"Filled"', '"1"'])
    out.append(s)

    s = Scenario(
        "journal.legacy_unresolved",
        "a legacy run loads with no environment and no account, is found as the latest, and is never driven",
    )
    s.seed_legacy_run("legacy", True)
    s.load_run("run-legacy")
    s.run_identity("run-legacy")
    s.latest_run("spot")
    s.identity_matches("run-legacy", identity())
    s.identity_matches("run-legacy", identity("testnet"))
    s.create_run("legacy", identity())
    s.load_run("run-legacy")
    out.append(s)

    s = Scenario(
        "journal.legacy_without_mode",
        "a legacy run that recorded no execution mode is refused on load, never given one",
    )
    s.seed_legacy_run("legacy_no_mode", False)
    s.load_run("run-old")
    s.latest_run("spot")
    s.run_identity("run-old")
    out.append(s)
    return out + transition_scenarios()


def transition_scenarios():
    out = []
    first = order_identity(FIRST["subject"])

    s = Scenario(
        "journal.order_lifecycles",
        "the rows of every order lifecycle case read back in the order appended, every total and price as its text, and the refusals word for word",
    )
    for number, case in enumerate(LIFECYCLE, 1):
        for index in range(1, len(case["rows"]) + 1):
            s.append_transition(f"c{number}.{index}")
    for case in LIFECYCLE:
        s.list_transitions(order_identity(case["subject"]))
    out.append(s)

    s = Scenario(
        "journal.transition_once",
        "a row appended again, after its append answered or not, is held once, and the append says so",
    )
    s.append_transition("c1.1")
    s.append_transition("c1.1")
    s.append_transition("c1.2")
    s.append_transition("c1.1")
    s.append_transition("c1.3")
    s.append_transition("c1.3")
    s.append_transition("c1.2")
    s.list_transitions(first)
    s.raw_select("SELECT CAST(COUNT(*) AS TEXT) FROM order_transitions", [["3"]])
    out.append(s)

    s = Scenario(
        "journal.transitions_apart",
        "orders under one client ID on another symbol, exchange, environment or account never read as one another's",
    )
    names = ["c1.1", "elsewhere.symbol", "elsewhere.exchange", "elsewhere.environment",
             "elsewhere.account", "elsewhere.venue_account", "elsewhere.nowhere", "c1.2"]
    for name in names:
        s.append_transition(name)
    for name in names[:-1]:
        s.list_transitions(order_identity(TRANSITIONS[name]["subject"]))
    s.list_transitions({**first, "client_order_id": "qf-place-never-sent"})
    out.append(s)

    s = Scenario(
        "journal.transition_inexact_text_refused",
        "an order whose stored total a decimal cannot hold exactly is refused when read, never rounded",
    )
    for index in range(1, 4):
        s.append_transition(f"c1.{index}")
    # Written behind the store's back: 29 decimal places.
    s.raw_execute(
        f"UPDATE order_transitions SET cumulative_quote_qty = '{INEXACT}' "
        f"WHERE transition_key = '{TRANSITIONS['c1.3']['key']}'"
    )
    s.model.transition_edits["c1.3"] = {"cumulative_quote_qty": INEXACT}
    s.list_transitions(first)
    # Among the rows of the market's orders too, unless it is not asked for.
    recorded_at_ms = TRANSITIONS["c1.3"]["recorded_at_ms"]
    s.transitions_since(order_scope(FIRST["subject"]), recorded_at_ms)
    s.transitions_since(order_scope(FIRST["subject"]), recorded_at_ms + 1)
    out.append(s)

    s = Scenario(
        "journal.transitions_reopened",
        "a store opened again on the same database reads an order's rows as they were appended, and holds each once",
    )
    for index in range(1, 3):
        s.append_transition(f"c1.{index}")
    s.reopen()
    s.append_transition("c1.2")
    s.append_transition("c1.3")
    s.list_transitions(first)
    out.append(s)

    s = Scenario(
        "journal.transition_wire_forms",
        "the order journal's columns hold the wire forms, every total as its text with its scale, and a refusal's code as a number",
    )
    refused = TRANSITIONS["c5.2"]
    for name in ["c1.1", "c1.2", "c1.3", "c5.1", "c5.2"]:
        s.append_transition(name)
    s.raw_select(
        "SELECT exchange, environment, account_kind, account_id, symbol, side, order_type, "
        "venue_order_id, from_status, status, executed_qty, cumulative_quote_qty, "
        f"average_price, source FROM order_transitions WHERE transition_key = '{TRANSITIONS['c1.3']['key']}'",
        [["binance_spot", "testnet", "key_fingerprint", FIRST["subject"]["account"]["id"],
          "BTCUSDT", "BUY", "LIMIT", "4242", "NEW", "PARTIALLY_FILLED", "0.00400000",
          "120.00172000", "30000.43", "query"]],
    )
    s.raw_select(
        "SELECT rejection_kind, CAST(rejection_code AS TEXT), rejection_reason, from_status, "
        f"status FROM order_transitions WHERE transition_key = '{refused['key']}'",
        [[refused["rejection"]["kind"], str(refused["rejection"]["code"]),
          refused["rejection"]["reason"], "PENDING_NEW", "REJECTED"]],
    )
    for column in ["executed_qty", "cumulative_quote_qty", "average_price", "venue_order_id"]:
        s.value_types("order_transitions", column, ["text"])
    out.append(s)
    return out + since_scenarios() + unsettled_scenarios() + account_log_scenarios()


def since_scenarios():
    out = []
    scope = order_scope(FIRST["subject"])

    s = Scenario(
        "journal.transitions_since",
        "the rows of a market's orders recorded at a moment or later are answered in the order they were appended, whichever order they are of and whenever it began",
    )
    s.transitions_since(scope, 0)
    # An operator's order that rests and is cancelled, with a run's request
    # beside it. Another writer appends the row of its first fill last.
    names = ["c1.1", "c1.2", "c9.1", "c1.4", "c1.5", "c1.3"]
    for name in names:
        s.append_transition(name)
    recorded = {TRANSITIONS[name]["recorded_at_ms"] for name in names}
    for at_ms in sorted(recorded):
        for since_ms in [at_ms, at_ms + 1]:
            s.transitions_since(scope, since_ms)
    s.transitions_since(scope, I64_MIN)
    s.transitions_since(scope, I64_MAX)
    out.append(s)

    s = Scenario(
        "journal.transitions_since_apart",
        "a row of another symbol, exchange, environment or account is never answered among a market's own, whenever it was recorded",
    )
    names = ["c1.1", "elsewhere.symbol", "elsewhere.exchange", "elsewhere.environment",
             "elsewhere.account", "elsewhere.venue_account", "elsewhere.nowhere", "c1.2"]
    for name in names:
        s.append_transition(name)
    for name in names[:-1]:
        s.transitions_since(order_scope(TRANSITIONS[name]["subject"]), 0)
    s.transitions_since({**scope, "symbol": "BTCUSDC"}, 0)
    out.append(s)
    return out


def unsettled_scenarios():
    out = []
    scope = order_scope(FIRST["subject"])

    s = Scenario(
        "journal.unsettled_orders",
        "each order whose end the journal does not hold is answered as its last row, and none once a row ends it",
    )
    s.unsettled_orders(scope)
    # A limit buy that rests, fills in part twice and is cancelled, with
    # another placed beside it, and a request nothing answers.
    for name in ["c1.1", "c12.1", "c1.2", "c12.2", "c1.3", "c9.1", "c1.4", "c1.5", "c12.3"]:
        s.append_transition(name)
        s.unsettled_orders(scope)
    for number, case in enumerate(LIFECYCLE, 1):
        for index in range(1, len(case["rows"]) + 1):
            s.append_transition(f"c{number}.{index}")
    s.unsettled_orders(scope)
    out.append(s)

    s = Scenario(
        "journal.unsettled_out_of_order",
        "an order with an end anywhere among its rows has ended, whichever row came last",
    )
    for name in ["c1.1", "c1.2", "c1.5", "c1.3", "c1.4"]:
        s.append_transition(name)
        s.unsettled_orders(scope)
    out.append(s)

    s = Scenario(
        "journal.unsettled_client_id_reused",
        "of several orders under one client ID, each is answered for itself, and a request until a row follows it",
    )
    for name in [*(f"reused.{index}" for index in range(1, 6)),
                 "c1.1", "c1.2", "again.1", "again.2", "c1.5"]:
        s.append_transition(name)
        s.unsettled_orders(scope)
    out.append(s)

    s = Scenario(
        "journal.unsettled_apart",
        "an order of another symbol, exchange, environment or account is never answered among a market's own",
    )
    names = ["c1.1", "elsewhere.symbol", "elsewhere.exchange", "elsewhere.environment",
             "elsewhere.account", "elsewhere.venue_account", "elsewhere.nowhere", "c1.2"]
    for name in names:
        s.append_transition(name)
    for name in names[:-1]:
        s.unsettled_orders(order_scope(TRANSITIONS[name]["subject"]))
    s.unsettled_orders({**scope, "symbol": "BTCUSDC"})
    out.append(s)
    return out


def account_log_scenarios():
    out = []

    s = Scenario(
        "journal.account_log",
        "a run's fills, balances, feeds and comparisons with its exchange read back a kind at a time, the newest first, every amount as its text",
    )
    for kind in ACCOUNT_KINDS:
        s.list_account_events("run-1", kind)
    for name in ["in_step", "live", "opening", "pushed", "after", "second", "unnamed", "refused",
                 "closed", "other", "ended", "adopted", "elsewhere", "halted"]:
        s.append_account_event(name)
    for run_id in ["run-1", "run-2", "run-3"]:
        for kind in ACCOUNT_KINDS:
            s.list_account_events(run_id, kind)
    for limit in [0, 1, 2, 3]:
        s.list_account_events("run-1", "fill", limit)
    s.list_account_events("run-1", "feed", 1)
    s.list_account_events("run-1", "reconciliation", 1)
    out.append(s)

    s = Scenario(
        "journal.account_event_once",
        "a fill pushed twice, or read back after it was pushed, is held once in its run, as it first came, and the append says so",
    )
    for name in ["pushed", "pushed", "read", "other", "other", "second", "read"]:
        s.append_account_event(name)
    s.list_account_events("run-1", "fill")
    s.list_account_events("run-2", "fill")
    s.raw_select("SELECT CAST(COUNT(*) AS TEXT) FROM account_events", [["3"]])
    out.append(s)

    s = Scenario(
        "journal.account_log_reopened",
        "a store opened again on the same database reads a run's account log as it was appended, and holds each row once",
    )
    for name in ["adopted", "live", "pushed", "opening"]:
        s.append_account_event(name)
    s.reopen()
    for name in ["read", "live", "adopted", "second", "halted"]:
        s.append_account_event(name)
    for kind in ACCOUNT_KINDS:
        s.list_account_events("run-1", kind)
    out.append(s)

    s = Scenario(
        "journal.account_event_foreign_text_refused",
        "an event whose stored text is not the one its values are written as is refused when read, never rounded, and so is one stored as another kind",
    )
    for name in ["pushed", "opening", "after", "live", "adopted"]:
        s.append_account_event(name)
    # Written behind the store's back: 29 decimal places, then a number in
    # an amount's place, then a comparison that lacks what the run held, then
    # an event moved to another kind.
    for name, text in [
        ("pushed", ACCOUNT_LOG["pushed"]["event"].replace('"30000.43"', f'"{INEXACT}"')),
        ("after", ACCOUNT_LOG["after"]["event"].replace('"10.50"', "10.50")),
        ("adopted", ACCOUNT_LOG["adopted"]["event"]
         .replace('"position_qty":"0.00399600",', "").replace("'", "''")),
    ]:
        assert text != ACCOUNT_LOG[name]["event"]
        s.raw_execute(f"UPDATE account_events SET event_json = '{text}' "
                      f"WHERE event_key = '{ACCOUNT_LOG[name]['key']}'")
        s.model.account_edits[name] = {"event": text}
        s.list_account_events("run-1", ACCOUNT_LOG[name]["kind"])
    s.raw_execute(f"UPDATE account_events SET kind = 'balances' "
                  f"WHERE event_key = '{ACCOUNT_LOG['live']['key']}'")
    s.model.account_edits["live"] = {"kind": "balances"}
    s.list_account_events("run-1", "feed")
    s.raw_execute("DELETE FROM account_events WHERE event_key = "
                  f"'{ACCOUNT_LOG['after']['key']}'")
    s.model.account_log.remove("after")
    s.list_account_events("run-1", "balances", 1)
    s.list_account_events("run-1", "balances")
    out.append(s)

    s = Scenario(
        "journal.account_event_wire_forms",
        "the account log's columns hold the kind, the key that tells a row apart in its run and the event as its JSON, and no time where the exchange gave none",
    )
    for name in ["pushed", "refused", "in_step"]:
        s.append_account_event(name)
    s.raw_select(
        "SELECT run_id, event_key, kind, event_json, CAST(venue_time_ms AS TEXT), "
        "CAST(recorded_at_ms AS TEXT) FROM account_events ORDER BY seq",
        [[row["run_id"], row["key"], row["kind"], row["event"],
          None if row["venue_time_ms"] is None else str(row["venue_time_ms"]),
          str(row["recorded_at_ms"])]
         for row in (ACCOUNT_LOG["pushed"], ACCOUNT_LOG["refused"], ACCOUNT_LOG["in_step"])],
    )
    out.append(s)
    return out


# --- The job store's scenarios ------------------------------------------------


def bundle_name(data):
    return "sha256:" + hashlib.sha256(data).hexdigest()


# Every byte value, and a manifest's start with a NUL after it: a bundle's
# bytes are kept exactly.
BUNDLE_A = bytes(range(256))
BUNDLE_B = b"quantforge.toml\x00" + bytes(16) + "SmaCross ✓".encode("utf-8")


def job_id(n):
    return f"{n:032x}"


def new_job(n, bundle, request=None, at=None):
    """Job n, submitted at `at`, or else n milliseconds after T: before every
    time a scenario gives a claim, an end or a cancel, which each is then
    stamped with, but in the two scenarios that give a time before it."""
    return {"job_id": job_id(n), "bundle": bundle_name(bundle),
            "request_json": request or f'{{"job":{n}}}',
            "submitted_at_ms": T + n if at is None else at}


SUCCEEDED = {"succeeded": '[{"name":"metrics","media_type":"application/json"}]'}


def result(data, size=None):
    """What a store is handed of one result: its name, the size of the file
    it stands for, and the bytes to keep, which a store never reads. The
    name here is the hash of those bytes, which is all a store needs."""
    return {"hash": bundle_name(data), "size_bytes": len(data) if size is None else size,
            "data": data.hex()}


def succeeded_with(*results):
    listed = ",".join(f'{{"hash":"{r["hash"]}"}}' for r in results)
    return {"succeeded": f"[{listed}]", "results": list(results)}


# Every byte value, and bytes with a NUL after text: a result's bytes are
# kept exactly.
RESULT_A = bytes(reversed(range(256)))
RESULT_B = b"ARROW1\x00\x00" + "equity ✓".encode("utf-8") + bytes(8)
FAILED = {"failed": '{"code":"invalid_request","message":"the strategy raised ValueError"}'}
RESTARTED = '{"code":"internal","message":"the server stopped while the job ran"}'


# The segments a provenance writes, as each backend's SQL reads them: the
# name, the payload's length, and how many bytes are kept, which a store
# never reads.
PACKED_SQL = (
    "SELECT hash, CAST(payload_len AS TEXT), CAST(length(data) AS TEXT) FROM segments "
    "ORDER BY hash"
)

# What a server hands a store of a job's provenance: an identity, the
# record as text the store keeps and never reads, and segments as bytes it
# keeps and never reads, named here by the hash of those bytes.
IDENTITY_A = "sha256:" + "1a" * 32
IDENTITY_B = "sha256:" + "2b" * 32
PROVENANCE_A = '{"format":1,"inputs":{"symbol":"币安人生USDT"},"strategy":"kept as given ✓"}'
PROVENANCE_B = '{"format":1,"inputs":{"symbol":"BTCUSDT"}}'
SEGMENT_A = b"QFSEGMNT" + bytes(range(24))
SEGMENT_B = b"QFSEGMNT\x01\x00\x00\x00" + "bars ✓".encode("utf-8")
SEGMENT_C = bytes(reversed(range(40)))


def packed(data, payload_len, name=None):
    """One segment packed for a job, as a store is handed it: its name, its
    payload's length, and its stored bytes as hex."""
    return {"hash": name or bundle_name(data), "payload_len": payload_len, "data": data.hex()}


def jobs_scenarios():
    out = []

    s = Scenario("jobs.bundle_stored_once", "a bundle is stored once under its name, every byte kept, and loaded back; an unknown name loads nothing")
    s.load_bundle(bundle_name(BUNDLE_A))
    name = s.store_bundle(BUNDLE_A)
    s.store_bundle(BUNDLE_A)
    s.load_bundle(name)
    s.store_bundle(BUNDLE_B)
    s.load_bundle(bundle_name(BUNDLE_B))
    s.reopen()
    s.load_bundle(name)
    out.append(s)

    s = Scenario("jobs.submitted_queued", "a job is recorded queued with nothing else yet; a job ID twice and a bundle the store does not hold are refused")
    s.store_bundle(BUNDLE_A)
    s.submit_job(new_job(1, BUNDLE_A))
    s.job(job_id(1))
    s.submit_job(dict(new_job(1, BUNDLE_A), request_json='{"again":true}'))
    s.submit_job(new_job(2, BUNDLE_B))
    s.job(job_id(2))
    s.job(job_id(1))
    out.append(s)

    s = Scenario("jobs.listed_newest_first", "jobs are listed the last submitted first, at most as many as asked for")
    s.store_bundle(BUNDLE_A)
    s.jobs(10)
    for n in (1, 2, 3):
        s.submit_job(new_job(n, BUNDLE_A))
    s.jobs(10)
    s.jobs(2)
    s.jobs(0)
    out.append(s)

    s = Scenario("jobs.claimed_in_submission_order", "a claim takes the job submitted first of those queued and starts it; with none queued it takes nothing")
    s.store_bundle(BUNDLE_A)
    s.claim_job(T)
    for n in (1, 2, 3):
        s.submit_job(new_job(n, BUNDLE_A))
    s.claim_job(T + 100)
    s.claim_job(T + 200)
    s.cancel_job(job_id(3), T + 300)
    s.claim_job(T + 400)
    s.jobs(10)
    out.append(s)

    s = Scenario("jobs.queued_counted", "the queued jobs are counted: a submission adds one, and a claim or a cancel of a queued job takes one away; a refused submission, an end, a cancel of a running job and a failure on restart change nothing, and a store opened again counts the same")
    s.queued_jobs()
    s.store_bundle(BUNDLE_A)
    s.queued_jobs()
    for n in (1, 2, 3, 4):
        s.submit_job(new_job(n, BUNDLE_A))
    s.queued_jobs()
    s.submit_job(new_job(1, BUNDLE_A))
    s.submit_job(new_job(5, BUNDLE_B))
    s.queued_jobs()
    s.claim_job(T + 100)
    s.queued_jobs()
    s.cancel_job(job_id(3), T + 200)
    s.queued_jobs()
    s.cancel_job(job_id(3), T + 250)
    s.finish_job(job_id(1), FAILED, T + 300)
    s.queued_jobs()
    s.claim_job(T + 400)
    s.cancel_job(job_id(2), T + 500)
    s.queued_jobs()
    s.reopen()
    s.queued_jobs()
    s.claim_job(T + 600)
    s.fail_running_jobs(RESTARTED, T + 700)
    s.queued_jobs()
    s.claim_job(T + 800)
    out.append(s)

    s = Scenario("jobs.finished_only_from_running", "a running job ends once, succeeded with its results or failed with why; a queued or ended job is left as it is")
    s.store_bundle(BUNDLE_A)
    for n in (1, 2, 3):
        s.submit_job(new_job(n, BUNDLE_A))
    s.claim_job(T + 100)
    s.finish_job(job_id(1), SUCCEEDED, T + 200)
    s.finish_job(job_id(1), FAILED, T + 300)
    s.finish_job(job_id(3), SUCCEEDED, T + 300)
    s.claim_job(T + 400)
    s.finish_job(job_id(2), FAILED, T + 500)
    s.finish_job(job_id(9), SUCCEEDED, T + 600)
    s.jobs(10)
    out.append(s)

    s = Scenario("jobs.cancelled_queued_or_running", "a queued or running job is cancelled, keeping when it started; an ended job stays as it is and an unknown one is not found")
    s.store_bundle(BUNDLE_A)
    for n in (1, 2, 3):
        s.submit_job(new_job(n, BUNDLE_A))
    s.cancel_job(job_id(1), T + 100)
    s.claim_job(T + 200)
    s.cancel_job(job_id(2), T + 300)
    s.finish_job(job_id(2), SUCCEEDED, T + 400)
    s.cancel_job(job_id(2), T + 500)
    s.claim_job(T + 600)
    s.finish_job(job_id(3), SUCCEEDED, T + 700)
    s.cancel_job(job_id(3), T + 800)
    s.cancel_job(job_id(9), T + 900)
    out.append(s)

    s = Scenario("jobs.running_failed_on_restart", "every running job, and nothing else, is failed with the reason given, as a server does as it starts")
    s.store_bundle(BUNDLE_A)
    for n in (1, 2, 3, 4):
        s.submit_job(new_job(n, BUNDLE_A))
    s.claim_job(T + 100)
    s.claim_job(T + 200)
    s.claim_job(T + 300)
    s.finish_job(job_id(3), SUCCEEDED, T + 400)
    s.fail_running_jobs(RESTARTED, T + 500)
    s.fail_running_jobs(RESTARTED, T + 600)
    s.jobs(10)
    s.claim_job(T + 700)
    out.append(s)

    # A server reads the clock before its store call, and the call can wait:
    # a claim or a cancel can be given a time from before the job last moved.
    s = Scenario("jobs.start_not_before_submission", "a claim given a time before its job was submitted starts the job at its submission, and one given that time or later starts it then: a job never starts before it was submitted")
    s.store_bundle(BUNDLE_A)
    for n in (1, 2, 3):
        s.submit_job(new_job(n, BUNDLE_A, at=T + n * MINUTE))
    s.claim_job(T + 100)
    s.claim_job(T + 2 * MINUTE)
    s.claim_job(T + 4 * MINUTE)
    s.jobs(10)
    out.append(s)

    s = Scenario("jobs.end_not_before_start", "an end, a cancel or a failure on restart given a time before its job started ends the job at its start, a cancel of a queued job given a time before its submission ends it at its submission, and one given a later time ends it then: a job never ends before it started or was submitted")
    s.store_bundle(BUNDLE_A)
    for n in (1, 2, 3, 4, 5):
        s.submit_job(new_job(n, BUNDLE_A, at=T + n * MINUTE))
    s.cancel_job(job_id(1), T + 100)
    s.claim_job(T + 10 * MINUTE)
    s.finish_job(job_id(2), SUCCEEDED, T + 200)
    s.claim_job(T + 11 * MINUTE)
    s.cancel_job(job_id(3), T + 300)
    s.claim_job(T + 12 * MINUTE)
    s.claim_job(T + 13 * MINUTE)
    s.fail_running_jobs(RESTARTED, T + 12 * MINUTE + 500)
    s.jobs(10)
    out.append(s)

    s = Scenario("jobs.json_kept_verbatim", "a job's request, results and failure are kept as the text given, whatever it holds")
    s.store_bundle(BUNDLE_B)
    request = '{"symbol":"币安人生USDT","note":"tab\\tquote\\"","n":1.10}'
    s.submit_job(new_job(1, BUNDLE_B, request))
    s.submit_job(new_job(2, BUNDLE_B, "{}"))
    s.claim_job(T + 100)
    s.finish_job(job_id(1), {"succeeded": '[{"name":"ünïcode","size_bytes":0}]'}, T + 200)
    s.claim_job(T + 300)
    s.finish_job(job_id(2), {"failed": '{"message":"a\\nb"}'}, T + 400)
    s.jobs(10)
    out.append(s)

    s = Scenario("jobs.results_stored_with_the_end", "a succeeded job's results are stored as it ends, every byte kept, and loaded back by name; an unknown name loads nothing, and a store opened again still holds them")
    s.store_bundle(BUNDLE_A)
    s.submit_job(new_job(1, BUNDLE_A))
    s.claim_job(T + 100)
    a, b = result(RESULT_A, size=4096), result(RESULT_B)
    s.load_result(a["hash"])
    s.finish_job(job_id(1), succeeded_with(a, b), T + 200)
    s.load_result(a["hash"])
    s.load_result(b["hash"])
    s.load_result(bundle_name(BUNDLE_A))
    s.job(job_id(1))
    s.reopen()
    s.load_result(a["hash"])
    s.load_result(b["hash"])
    out.append(s)

    s = Scenario("jobs.results_of_no_end_not_stored", "an end that changes nothing stores nothing: not the results of a job cancelled as it ran, of one that had ended, of a queued one or of an unknown one; a failed job stores none")
    s.store_bundle(BUNDLE_A)
    for n in (1, 2, 3, 4):
        s.submit_job(new_job(n, BUNDLE_A))
    a, b = result(RESULT_A), result(RESULT_B)
    s.claim_job(T + 100)
    s.cancel_job(job_id(1), T + 200)
    s.finish_job(job_id(1), succeeded_with(a), T + 300)
    s.finish_job(job_id(4), succeeded_with(a), T + 300)
    s.finish_job(job_id(9), succeeded_with(a), T + 300)
    s.claim_job(T + 400)
    s.finish_job(job_id(2), FAILED, T + 500)
    s.finish_job(job_id(2), succeeded_with(a), T + 600)
    s.load_result(a["hash"])
    s.claim_job(T + 700)
    s.finish_job(job_id(3), succeeded_with(b), T + 800)
    s.finish_job(job_id(3), succeeded_with(a), T + 900)
    s.load_result(a["hash"])
    s.load_result(b["hash"])
    out.append(s)

    s = Scenario("jobs.result_stored_once", "a result two jobs produce is stored once under its name: the second job ends with its results listed, and the bytes stored first stay")
    s.store_bundle(BUNDLE_A)
    for n in (1, 2):
        s.submit_job(new_job(n, BUNDLE_A))
    first = result(RESULT_A)
    again = dict(first, data=RESULT_B.hex(), size_bytes=1)
    s.claim_job(T + 100)
    s.finish_job(job_id(1), succeeded_with(first), T + 200)
    s.claim_job(T + 300)
    s.finish_job(job_id(2), succeeded_with(again, result(RESULT_B)), T + 400)
    s.load_result(first["hash"])
    s.load_result(bundle_name(RESULT_B))
    s.jobs(10)
    out.append(s)

    # A log as a server writes one, and text that is no JSON at all: a store
    # keeps either as given.
    log_a = '{"dropped_lines":2,"lines":[{"seq":3,"at_ms":1792454400003,"level":"info","message":"币安人生 ✓ tab\\t and \\"quotes\\""}],"progress":{"bars_done":3,"bars_total":4}}'
    log_b = "not JSON: a store never reads a log \u2603"

    s = Scenario("jobs.log_stored_once", "a job's log is stored once under the job, kept as the text given, and read back; a job with none reads nothing, a log stored again changes nothing, and a store opened again still holds it")
    s.store_bundle(BUNDLE_A)
    for n in (1, 2):
        s.submit_job(new_job(n, BUNDLE_A))
    s.job_log(job_id(1))
    s.claim_job(T + 100)
    s.store_job_log(job_id(1), log_a, T + 200)
    s.job_log(job_id(1))
    s.store_job_log(job_id(1), log_b, T + 300)
    s.job_log(job_id(1))
    s.job_log(job_id(2))
    s.job(job_id(1))
    s.reopen()
    s.job_log(job_id(1))
    s.job_log(job_id(2))
    out.append(s)

    s = Scenario("jobs.log_of_any_job_held", "a log is stored for a job wherever it stands, queued, running, ended or cancelled, and changes nothing else of it; one for a job the store does not hold is refused")
    s.store_bundle(BUNDLE_A)
    for n in (1, 2, 3, 4):
        s.submit_job(new_job(n, BUNDLE_A))
    s.cancel_job(job_id(1), T + 100)
    s.claim_job(T + 200)
    s.finish_job(job_id(2), SUCCEEDED, T + 300)
    s.claim_job(T + 400)
    for n in (1, 2, 3, 4):
        s.store_job_log(job_id(n), log_b + f" {n}", T + 500 + n)
    s.store_job_log(job_id(9), log_a, T + 600)
    s.job_log(job_id(9))
    for n in (1, 2, 3, 4):
        s.job_log(job_id(n))
    s.jobs(10)
    out.append(s)

    s = Scenario("jobs.provenance_recorded_once", "a job's provenance is recorded once under the job, its text kept as given with its identity, and read back with the time and the store's own backend and schema version; one recorded again changes nothing, its segments included, and a job with none reads nothing")
    s.store_bundle(BUNDLE_A)
    for n in (1, 2):
        s.submit_job(new_job(n, BUNDLE_A))
    s.provenance(job_id(1))
    s.claim_job(T + 100)
    a, b = bundle_name(SEGMENT_A), bundle_name(SEGMENT_B)
    s.record_provenance(job_id(1), IDENTITY_A, PROVENANCE_A, [a], [packed(SEGMENT_A, 137)], T + 150)
    s.provenance(job_id(1))
    s.record_provenance(job_id(1), IDENTITY_B, PROVENANCE_B, [b], [packed(SEGMENT_B, 99)], T + 160)
    s.provenance(job_id(1))
    s.packed_segments()
    s.provenance(job_id(2))
    s.job(job_id(1))
    s.reopen()
    s.provenance(job_id(1))
    out.append(s)

    s = Scenario("jobs.provenance_stores_its_segments", "the segments packed for a job are stored with its provenance, each once under its name, the bytes stored first staying; a later provenance names a segment the store holds without handing it again")
    s.store_bundle(BUNDLE_A)
    for n in (1, 2, 3):
        s.submit_job(new_job(n, BUNDLE_A))
    a, b, c = bundle_name(SEGMENT_A), bundle_name(SEGMENT_B), bundle_name(SEGMENT_C)
    s.record_provenance(job_id(1), IDENTITY_A, PROVENANCE_A, [a, b],
                        [packed(SEGMENT_A, 137), packed(SEGMENT_B, 99)], T + 100)
    # The same name handed with other bytes: the bytes stored first stay.
    s.record_provenance(job_id(2), IDENTITY_A, PROVENANCE_A, [a, c],
                        [packed(SEGMENT_C + SEGMENT_C, 137, name=a), packed(SEGMENT_C, 12)], T + 200)
    s.record_provenance(job_id(3), IDENTITY_B, PROVENANCE_B, [b, c], [], T + 300)
    s.packed_segments()
    for n in (1, 2, 3):
        s.provenance(job_id(n))
    out.append(s)

    s = Scenario("jobs.provenance_names_held_segments", "a provenance naming a segment the store neither holds nor is handed is refused, storing nothing, the segments handed with it included; one for a job the store does not hold is refused")
    s.store_bundle(BUNDLE_A)
    s.submit_job(new_job(1, BUNDLE_A))
    a, missing = bundle_name(SEGMENT_A), bundle_name(SEGMENT_C)
    s.record_provenance(job_id(1), IDENTITY_A, PROVENANCE_A, [a, missing],
                        [packed(SEGMENT_A, 137)], T + 100)
    s.packed_segments()
    s.provenance(job_id(1))
    s.record_provenance(job_id(9), IDENTITY_A, PROVENANCE_A, [a], [packed(SEGMENT_A, 137)], T + 150)
    s.provenance(job_id(9))
    s.record_provenance(job_id(1), IDENTITY_A, PROVENANCE_A, [a], [packed(SEGMENT_A, 137)], T + 200)
    s.provenance(job_id(1))
    s.packed_segments()
    out.append(s)

    s = Scenario("jobs.reopened", "a store opened again keeps every job as it stood, and claims on in order")
    s.store_bundle(BUNDLE_A)
    for n in (1, 2):
        s.submit_job(new_job(n, BUNDLE_A))
    s.claim_job(T + 100)
    s.reopen()
    s.jobs(10)
    s.claim_job(T + 200)
    s.claim_job(T + 300)
    out.append(s)
    return out


# --- The policy store's scenarios --------------------------------------------

NO_DEFAULTS = {"enabled": False, "risk_percent": None, "stop_percent": None, "leverage": None,
               "revision": 1}
# A made-up key fingerprint: sixteen hex digits, plain enough that a secret
# scanner does not take a fixture's fingerprint for a key.
FINGERPRINT = "00000000000000a1"


def policy(profile="main", revision=1, tag="k3x9p2", account=("Venue", "71002233"),
           category="Linear", environment="Demo", label=None, settings=NO_DEFAULTS, assets=(),
           funds=()):
    """One revision of a profile's policy as a store is given it and keeps
    it: the whole document, policy format 1 of docs/automation-policy.md."""
    return {
        "format": 1,
        "identity": {
            "id": profile,
            "account_ref": {
                "venue": "Bybit",
                "environment": environment,
                "venue_account_id": {account[0]: account[1]},
            },
            "category": category,
            "owner_tag": tag,
        },
        "revision": revision,
        "label": label,
        "defaults": settings,
        "assets": list(assets),
        "capital": list(funds),
    }


def policy_text(document):
    """The document in the one spelling a store keeps: compact JSON, fields
    in the order of the format, text as it is."""
    return json.dumps(document, separators=(",", ":"), ensure_ascii=False)


def policy_scenarios():
    out = []
    first = policy()
    second = policy(revision=2, label="second")
    third = policy(revision=3, label="third")
    columns = (
        "SELECT profile_id, venue, environment, account_kind, account_id, category, owner_tag, "
        "CAST(created_at_ms AS TEXT) FROM automation_profiles ORDER BY created_at_ms"
    )

    s = Scenario(
        "policies.profile_created_once",
        "a profile is recorded once, with the first revision of its policy; recorded again it is refused, and nothing of the second is kept",
    )
    s.bind_environment("demo")
    s.profiles()
    s.profile_policy("main")
    s.policy_revisions("main")
    s.create_profile(first, T)
    s.profiles()
    s.profile_policy("main")
    s.profile_policy_at("main", 1)
    s.profile_policy_at("main", 2)
    s.policy_revisions("main")
    s.create_profile(policy(label="again"), T + 1)
    s.profile_policy("main")
    s.policy_revisions("main")
    s.raw_select(columns, [["main", "bybit", "demo", "venue", "71002233", "linear", "k3x9p2", str(T)]])
    out.append(s)

    s = Scenario(
        "policies.owner_tag_of_its_own",
        "a profile whose owner tag another profile of the store holds is refused, and nothing of it is kept",
    )
    s.bind_environment("demo")
    s.create_profile(first, T)
    other = ("KeyFingerprint", FINGERPRINT)
    s.create_profile(policy(profile="other", account=other, category="Inverse"), T + 1)
    s.profiles()
    s.profile_policy("other")
    s.policy_revisions("other")
    s.create_profile(policy(profile="other", tag="a1b2c3", account=other, category="Inverse"), T + 2)
    s.profiles()
    s.raw_select(
        columns,
        [
            ["main", "bybit", "demo", "venue", "71002233", "linear", "k3x9p2", str(T)],
            ["other", "bybit", "demo", "key_fingerprint", FINGERPRINT, "inverse", "a1b2c3",
             str(T + 2)],
        ],
    )
    out.append(s)

    s = Scenario(
        "policies.environment_of_the_store",
        "a store bound to no environment takes no profile, and a bound one takes only profiles of its own environment",
    )
    s.create_profile(first, T)
    s.profiles()
    s.bind_environment("demo")
    s.create_profile(policy(profile="live", tag="a1b2c3", environment="Mainnet"), T + 1)
    s.create_profile(policy(profile="test", tag="b1b2c3", environment="Testnet"), T + 2)
    s.profiles()
    s.create_profile(first, T + 3)
    s.profiles()
    s.policy_revisions("main")
    out.append(s)

    s = Scenario(
        "policies.first_revision_comes_with_the_profile",
        "a profile is created with revision 1 of its policy and no other, and revision 1 is never written again",
    )
    s.bind_environment("demo")
    s.create_profile(second, T)
    s.profiles()
    s.create_profile(first, T + 1)
    s.save_policy(policy(label="first again"), T + 2)
    s.profile_policy("main")
    s.policy_revisions("main")
    out.append(s)

    s = Scenario(
        "policies.revisions_appended",
        "each revision is appended after the one before it, read back by its number word for word, and listed with the time it was given; the newest is the policy in force",
    )
    s.bind_environment("demo")
    s.create_profile(first, T)
    s.save_policy(second, T + MINUTE)
    s.profile_policy("main")
    s.save_policy(third, T + 2 * MINUTE)
    s.profile_policy("main")
    for revision in (1, 2, 3, 4):
        s.profile_policy_at("main", revision)
    s.policy_revisions("main")
    s.raw_select(
        "SELECT CAST(revision AS TEXT), CAST(changed_at_ms AS TEXT) FROM policy_revisions "
        "WHERE profile_id = 'main' ORDER BY seq",
        [["1", str(T)], ["2", str(T + MINUTE)], ["3", str(T + 2 * MINUTE)]],
    )
    out.append(s)

    s = Scenario(
        "policies.one_of_two_from_one_revision",
        "of two revisions made from the same one the first is stored, and the second changes nothing, however often it is offered",
    )
    s.bind_environment("demo")
    s.create_profile(first, T)
    s.save_policy(second, T + 1)
    s.save_policy(policy(revision=2, label="the other second"), T + 2)
    s.save_policy(policy(revision=2, label="the other second"), T + 3)
    s.save_policy(second, T + 4)
    s.profile_policy("main")
    s.policy_revisions("main")
    s.save_policy(third, T + 5)
    s.profile_policy("main")
    s.policy_revisions("main")
    out.append(s)

    s = Scenario(
        "policies.no_revision_skipped",
        "a revision that does not follow the newest one is not stored",
    )
    s.bind_environment("demo")
    s.create_profile(first, T)
    s.save_policy(third, T + 1)
    s.profile_policy("main")
    s.save_policy(second, T + 2)
    s.save_policy(policy(revision=4, label="fourth"), T + 3)
    s.save_policy(third, T + 4)
    s.policy_revisions("main")
    out.append(s)

    s = Scenario(
        "policies.only_its_own_profile",
        "a policy is stored only for the profile it names: one for a profile the store does not hold is refused, and so is one naming another account, product family or owner tag than the profile was created with",
    )
    s.bind_environment("demo")
    s.create_profile(first, T)
    s.save_policy(policy(profile="ghost", revision=2), T + 1)
    s.save_policy(policy(revision=2, tag="zzzzzz"), T + 2)
    s.save_policy(policy(revision=2, account=("Venue", "71002234")), T + 3)
    s.save_policy(policy(revision=2, account=("KeyFingerprint", FINGERPRINT)), T + 4)
    s.save_policy(policy(revision=2, category="Inverse"), T + 5)
    s.save_policy(policy(revision=2, environment="Testnet"), T + 6)
    # Refused for whose it is, whatever revision it claims.
    s.save_policy(policy(revision=5, tag="zzzzzz"), T + 7)
    s.profile_policy("main")
    s.policy_revisions("main")
    s.policy_revisions("ghost")
    out.append(s)

    s = Scenario("policies.profiles_in_byte_order", "profiles are listed by ID, byte by byte")
    s.bind_environment("demo")
    for n, profile in enumerate(("main_3", "main0", "main-2", "main", "z9")):
        s.create_profile(policy(profile=profile, tag=f"tag00{n}", account=("Venue", str(71002233 + n))), T + n)
    s.profiles()
    out.append(s)

    s = Scenario(
        "policies.profiles_apart",
        "each profile has revisions of its own: a revision of one changes nothing of another",
    )
    s.bind_environment("demo")
    hedge = {"profile": "hedge", "tag": "a1b2c3", "category": "Inverse"}
    s.create_profile(first, T)
    s.create_profile(policy(**hedge), T + 1)
    s.save_policy(second, T + 2)
    s.save_policy(policy(revision=2, label="hedge's second", **hedge), T + 3)
    s.save_policy(third, T + 4)
    # A revision made of another profile's history is not this one's next.
    s.save_policy(policy(revision=4, label="not hedge's", **hedge), T + 5)
    for profile in ("main", "hedge"):
        s.profile_policy(profile)
        s.policy_revisions(profile)
    out.append(s)

    scaled = policy(
        revision=2,
        label="측정 ž \"x\" \\",
        settings={"enabled": True, "risk_percent": "1.50", "stop_percent": "3.50", "leverage": "5.0",
                  "revision": 2},
        assets=[
            {"instrument": {"exchange": "BybitLinear", "symbol": "BTCUSDT", "settle": "USDT"},
             "enabled": False, "risk_percent": None, "stop": "Inherit", "leverage": None,
             "revision": 2},
            {"instrument": {"exchange": "BybitLinear", "symbol": "SOLUSDT", "settle": "USDT"},
             "enabled": True, "risk_percent": "0.10", "stop": {"Percent": "2.500"},
             "leverage": "12.5", "revision": 2},
        ],
        funds=[{"amount": {"amount": "15000.00", "asset": "USDT"}, "revision": 2}],
    )
    s = Scenario(
        "policies.text_kept",
        "a policy reads back as the text that was stored, every decimal with its scale",
    )
    s.bind_environment("demo")
    s.create_profile(first, T)
    s.save_policy(scaled, T + 1)
    s.profile_policy("main")
    s.raw_select(
        "SELECT policy_json FROM policy_revisions WHERE profile_id = 'main' ORDER BY revision",
        [[policy_text(first)], [policy_text(scaled)]],
    )
    s.value_types("policy_revisions", "policy_json", ["text"])
    out.append(s)

    s = Scenario(
        "policies.reopened",
        "a store opened again holds every profile and every revision as they stood, and appends on",
    )
    s.bind_environment("demo")
    s.create_profile(first, T)
    s.save_policy(second, T + 1)
    s.reopen()
    s.profiles()
    s.profile_policy("main")
    s.policy_revisions("main")
    s.save_policy(second, T + 2)
    s.save_policy(third, T + 3)
    s.reopen()
    for revision in (1, 2, 3):
        s.profile_policy_at("main", revision)
    s.policy_revisions("main")
    out.append(s)

    s = Scenario(
        "policies.foreign_document_refused",
        "a row whose document is another profile's, another revision's or of another format is refused when read, and the rows beside it still read",
    )
    s.bind_environment("demo")
    s.create_profile(first, T)
    s.save_policy(second, T + 1)
    s.save_policy(third, T + 2)
    s.create_profile(policy(profile="other", tag="a1b2c3"), T + 3)
    theirs = policy_text(policy(profile="other", revision=3, tag="a1b2c3"))
    s.write_over_policy(
        "main", 3, theirs,
        "the stored policy of profile main at revision 3 cannot be read: it is the policy of profile other",
    )
    s.write_over_policy(
        "main", 2, policy_text(policy(revision=7, label="seventh")),
        "the stored policy of profile main at revision 2 cannot be read: it is revision 7",
    )
    later = dict(first, format=2)
    s.write_over_policy(
        "other", 1, policy_text(later),
        "the stored policy of profile other at revision 1 cannot be read: policy format 2 is not supported; this build reads format 1",
    )
    s.profile_policy("main")
    s.profile_policy_at("main", 3)
    s.profile_policy_at("main", 2)
    s.profile_policy_at("main", 1)
    s.profile_policy("other")
    # What is listed is the rows' keys, which nothing was written over.
    s.policy_revisions("main")
    s.profiles()
    out.append(s)
    return out


# --- The store record's scenarios --------------------------------------------


def control_scenarios():
    out = []

    s = Scenario(
        "control.new_store",
        "a new store is inactive at epoch 0, bound to no environment, and logs one step to the current schema from 0",
    )
    s.store_record()
    s.migrations()
    s.control_events()
    s.reopen()
    s.store_record()
    out.append(s)

    s = Scenario(
        "control.bound_for_life",
        "a store is bound to one environment for life; binding it again to the same one changes nothing",
    )
    s.bind_environment("testnet")
    s.bind_environment("testnet")
    s.bind_environment("mainnet")
    s.reopen()
    s.store_record()
    out.append(s)

    s = Scenario(
        "control.activation_is_a_new_epoch",
        "an activation takes a bound store to active at the next epoch, a deactivation keeps the epoch, and the log keeps every change in order, for a store opened again too",
    )
    s.bind_environment("testnet")
    s.activate(T)
    s.store_record()
    s.control_events()
    s.deactivate(T + 60_000)
    s.store_record()
    s.activate(T + 120_000)
    s.reopen()
    s.store_record()
    s.control_events()
    s.raw_select(
        "SELECT from_activation, to_activation, CAST(activation_epoch AS TEXT), "
        "CAST(changed_at_ms AS TEXT) FROM store_control_events ORDER BY seq",
        [
            ["inactive", "active", "1", str(T)],
            ["active", "deactivated", "1", str(T + 60_000)],
            ["deactivated", "active", "2", str(T + 120_000)],
        ],
    )
    out.append(s)

    s = Scenario(
        "control.activation_refusals",
        "a store bound to no environment is not activated, an active one is not activated again, and only an active store is deactivated; a refusal changes nothing and logs nothing",
    )
    s.activate(T)
    s.deactivate(T)
    s.bind_environment("demo")
    s.deactivate(T + 1)
    s.store_record()
    s.control_events()
    s.activate(T + 2)
    s.activate(T + 3)
    s.store_record()
    s.deactivate(T + 4)
    s.deactivate(T + 5)
    s.store_record()
    s.control_events()
    out.append(s)

    s = Scenario(
        "control.legacy_runs_listed",
        "legacy runs are listed oldest first, then by run ID, with the mode only a run that recorded one has; recorded runs are not listed",
    )
    s.create_run("first", identity())
    s.seed_legacy_run("legacy_no_mode", False)
    s.seed_legacy_run("legacy", True)
    s.seed_legacy_run("legacy_upper", True)
    s.legacy_runs()
    out.append(s)

    s = Scenario(
        "control.adopt_a_legacy_run",
        "an adopted legacy run takes the verified identity, loads, matches only that identity, and keeps its original state beside it",
    )
    s.seed_legacy_run("legacy", True)
    s.bind_environment("testnet")
    adopted = identity("testnet", "key-a", source="adopted")
    s.adopt_run("run-legacy", adopted)
    s.run_identity("run-legacy")
    s.load_run("run-legacy")
    s.identity_matches("run-legacy", identity("testnet", "key-a"))
    s.identity_matches("run-legacy", identity("testnet", "key-b"))
    s.legacy_runs()
    s.raw_select(
        "SELECT legacy_state_json FROM bot_runs WHERE run_id = 'run-legacy'",
        [[state_json(RUNS["legacy"], True)]],
    )
    s.adopt_run("run-legacy", adopted)
    out.append(s)

    s = Scenario(
        "control.adopt_states_the_missing_mode",
        "a legacy run that recorded no execution mode is adopted only with the mode the operator states, then loads with it",
    )
    s.seed_legacy_run("legacy_no_mode", False)
    s.bind_environment("testnet")
    adopted = identity("testnet", source="adopted")
    s.adopt_run("run-old", adopted)
    s.load_run("run-old")
    s.adopt_run("run-old", adopted, mode="dry_run")
    s.load_run("run-old")
    s.run_identity("run-old")
    s.raw_select(
        "SELECT legacy_state_json FROM bot_runs WHERE run_id = 'run-old'",
        [[state_json(RUNS["legacy_no_mode"], False)]],
    )
    out.append(s)

    s = Scenario(
        "control.adopt_refusals",
        "only a legacy run is adopted, only under an adopted identity, and a run that recorded its mode refuses another; a refusal changes nothing",
    )
    s.create_run("first", identity())
    s.seed_legacy_run("legacy", True)
    adopted = identity("testnet", "key-a", source="adopted")
    s.adopt_run("run-1", adopted)
    s.adopt_run("run-none", adopted)
    s.adopt_run("run-legacy", adopted, mode="live")
    s.adopt_run("run-legacy", identity("testnet", "key-a"))
    s.run_identity("run-legacy")
    s.run_identity("run-1")
    s.legacy_runs()
    out.append(s)
    return out


# --- The segment scenarios ---------------------------------------------------


def segment_scenarios():
    out = []
    unknown = name(b"no segment")

    s = Scenario("segments.no_candles", "a market without candles is all tip")
    s.refresh("spot")
    s.resolve("spot", T, T + DAY)
    out.append(s)

    s = Scenario("segments.packs_closed_windows", "a refresh packs every closed window and leaves the tip")
    s.upsert("spot", series={"from": T, "count": 2 * 1440 + 1})
    s.refresh("spot")
    s.resolve("spot", T, T + 3 * DAY)
    out.append(s)

    s = Scenario("segments.fill_order", "candles written in any order pack to the same segments")
    for end in range(2 * 1440 + 1, 0, -500):
        s.upsert("spot", series={"from": T, "count": 2 * 1440 + 1, "range": [max(0, end - 500), end]})
    s.refresh("spot")
    s.resolve("spot", T, T + 3 * DAY)
    out.append(s)

    s = Scenario("segments.nothing_changed", "a second refresh, and an identical resync, change nothing")
    s.upsert("spot", series={"from": T, "count": 1441})
    s.refresh("spot")
    s.resolve("spot", T, T + DAY)
    s.refresh("spot")
    s.upsert("spot", series={"from": T, "count": 1441})
    s.refresh("spot")
    s.resolve("spot", T, T + DAY)
    out.append(s)

    s = Scenario("segments.changed_back", "a window changed and changed back keeps its segment")
    s.upsert("spot", series={"from": T, "count": 1441})
    s.refresh("spot")
    s.upsert("spot", series={"from": T, "count": 1, "close": "999"})
    s.upsert("spot", series={"from": T, "count": 1441, "range": [0, 1]})
    s.refresh("spot")
    s.resolve("spot", T, T + DAY)
    out.append(s)

    s = Scenario("segments.tip_until_next_window", "the window of the newest candle stays in the tip until a later window starts")
    s.upsert("spot", series={"from": T, "count": 1440})
    s.refresh("spot")
    s.resolve("spot", T, T + DAY)
    s.upsert("spot", series={"from": T + DAY, "count": 1, "close": "1"})
    s.refresh("spot")
    s.resolve("spot", T, T + DAY)
    out.append(s)

    s = Scenario(
        "segments.backfill_keeps_old_segment",
        "a backfill reopens its window at once, the next refresh packs only that window, and the segment it replaced still loads",
    )
    s.upsert("spot", series={"from": T, "count": 2 * 1440 + 1, "skip": [100]})
    s.refresh("spot")
    before = s.resolve("spot", T, T + 3 * DAY)
    s.upsert("spot", series={"from": T, "count": 2 * 1440 + 1, "range": [100, 101]})
    s.resolve("spot", T, T + 3 * DAY)
    s.refresh("spot")
    s.resolve("spot", T, T + 3 * DAY)
    s.load_segment(before["segments"][0]["hash"])
    out.append(s)

    s = Scenario(
        "segments.correction_keeps_old_segment",
        "a corrected window is indexed under its new segment, and the segment it replaced stays stored and opens under its own name",
    )
    s.upsert("spot", series={"from": T, "count": 1441})
    s.refresh("spot")
    old = s.resolve("spot", T, T)["segments"][0]["hash"]
    s.upsert("spot", series={"from": T, "count": 1, "close": "999"})
    s.refresh("spot")
    new = s.resolve("spot", T, T)["segments"][0]["hash"]
    assert old != new
    s.load_segment(old)
    s.load_segment(new)
    s.raw_select("SELECT CAST(COUNT(*) AS TEXT) FROM segments", [["2"]])
    s.raw_select(f"SELECT hash FROM segment_index WHERE {where('spot')}", [[new]])
    out.append(s)

    s = Scenario(
        "segments.emptied_window",
        "a marked window with no candles left loses its index entry, and its segment stays stored",
    )
    s.upsert("spot", series={"from": T, "count": 3})
    s.upsert("spot", series={"from": T + DAY, "count": 1, "close": "1"})
    s.refresh("spot")
    packed = s.resolve("spot", T, T + 2 * MINUTE)["segments"][0]["hash"]
    # Written behind the store's back, as a repair might: the candles go, and
    # the mark a writer would leave comes.
    s.raw_execute(f"DELETE FROM candles WHERE {where('spot')} AND open_time_ms < {T + DAY}")
    exchange, symbol, interval = MARKETS["spot"]
    s.raw_execute(
        "INSERT INTO segment_dirty(exchange, symbol, interval, window_start_ms) "
        f"VALUES ('{exchange}', '{symbol}', '{interval}', {T})"
    )
    s.model.candles["spot"] = {t: c for t, c in s.model.candles["spot"].items() if t >= T + DAY}
    s.model.marks += 1
    s.model.dirty.setdefault("spot", {})[T] = s.model.marks
    s.resolve("spot", T, T + 2 * MINUTE)
    s.refresh("spot")
    s.resolve("spot", T, T + 2 * MINUTE)
    s.load_segment(packed)
    s.raw_select(f"SELECT CAST(COUNT(*) AS TEXT) FROM segment_index WHERE {where('spot')}", [["0"]])
    out.append(s)

    s = Scenario("segments.scale_is_a_change", "a candle written again with another scale packs to a new segment")
    s.upsert("spot", series={"from": T, "count": 1, "close": "1.10"})
    s.upsert("spot", series={"from": T + DAY, "count": 1, "close": "1"})
    s.refresh("spot")
    before = s.resolve("spot", T, T)
    s.upsert("spot", series={"from": T, "count": 1, "close": "1.1"})
    s.refresh("spot")
    s.resolve("spot", T, T)
    s.load_segment(before["segments"][0]["hash"])
    out.append(s)

    s = Scenario("segments.plan_ranges", "a plan lists the segments a range overlaps, oldest first, then the tip")
    s.upsert("spot", series={"from": T, "count": 3 * 1440 + 1})
    s.refresh("spot")
    for first, last in [
        (T - 10 * DAY, T - 1),
        (T + 30 * MINUTE, T + DAY + 10 * MINUTE),
        (T + DAY - MINUTE, T + DAY),
        (T + DAY, T + DAY),
        (T + 2 * DAY + 5, T + 4 * DAY),
        (T + 3 * DAY, T + 5 * DAY),
        (T + 10 * DAY, T + 11 * DAY),
        (T, T + 3 * DAY - 1),
        (T + 1, T),
        (-(2**63), 2**63 - 1),
    ]:
        s.resolve("spot", first, last)
    out.append(s)

    s = Scenario("segments.long_windows", "three-day and weekly candles stay in the tip of their long windows")
    # 2017-08-17 on the 3d grid, and a Monday, 2017-08-14, for the weekly.
    for market, first in [("spot_3d", 1_502_928_000_000), ("spot_1w", 1_502_668_800_000)]:
        s.upsert(market, series={"from": first, "count": 100, "close": "100"})
        s.refresh(market)
        s.resolve(market, first, first + 99 * STEP_MS[MARKETS[market][2]])
    out.append(s)

    s = Scenario(
        "segments.crowded_window",
        "a window holding more candles than a segment keeps itself and every later window in the tip",
    )
    s.upsert("spot", series={"from": T, "count": 1441, "spacing_ms": 30_000, "close": "1"})
    s.upsert("spot", series={"from": T + DAY, "count": 10})
    s.upsert("spot", series={"from": T + 2 * DAY, "count": 1, "close": "1"})
    s.refresh("spot")
    s.resolve("spot", T, T + 3 * DAY)
    s.refresh("spot")
    out.append(s)

    s = Scenario("segments.inexact_text", "stored text not in its exact form is left unpacked rather than corrected")
    s.upsert("spot", series={"from": T, "count": 3})
    s.upsert("spot", series={"from": T + DAY, "count": 1, "close": "1"})
    # Written behind the store's back, as an older or foreign writer might.
    s.raw_execute(f"UPDATE candles SET close = '0100.00' WHERE {where('spot')} AND open_time_ms = {T}")
    s.model.candles["spot"][T]["close"] = "0100.00"
    s.refresh("spot")
    s.resolve("spot", T, T)
    out.append(s)

    s = Scenario("segments.opens_to_its_candles", "a stored segment opens under its name to the candles it packs; an unknown name loads nothing")
    s.upsert("spot", series={"from": T, "count": 1441})
    s.refresh("spot")
    s.resolve("spot", T, T)
    s.load_segment(unknown)
    out.append(s)

    s = Scenario(
        "segments.shared_name",
        "the same candles under two product lines share one segment, listed by two index entries",
    )
    for market in ["spot", "linear"]:
        s.upsert(market, series={"from": T, "count": 3})
        s.upsert(market, series={"from": T + DAY, "count": 1, "close": "1"})
        s.refresh(market)
    plan = s.resolve("spot", T, T + 2 * MINUTE)
    s.resolve("linear", T, T + 2 * MINUTE)
    shared = plan["segments"][0]["hash"]
    s.raw_select(f"SELECT CAST(COUNT(*) AS TEXT) FROM segments WHERE hash = '{shared}'", [["1"]])
    s.raw_select(
        f"SELECT exchange FROM segment_index WHERE hash = '{shared}' ORDER BY exchange",
        [["binance_linear"], ["binance_spot"]],
    )
    out.append(s)

    s = Scenario(
        "segments.product_lines_apart",
        "the same symbol on two product lines keeps its own windows: a refresh of one packs none of the other's, and a change to one leaves the other's plan as it was",
    )
    for market, close in [("spot", "1.5"), ("linear", "2.5")]:
        s.upsert(market, series={"from": T, "count": 3, "close": close})
        s.upsert(market, series={"from": T + DAY, "count": 1, "close": close})
    s.refresh("spot")
    s.resolve("spot", T, T + DAY)
    s.resolve("linear", T, T + DAY)
    s.refresh("linear")
    s.resolve("linear", T, T + DAY)
    s.upsert("linear", series={"from": T, "count": 1, "close": "9"})
    s.resolve("spot", T, T + DAY)
    s.resolve("linear", T, T + DAY)
    s.refresh("spot")
    s.refresh("linear")
    s.resolve("linear", T, T + DAY)
    out.append(s)
    return out


# --- The races, stepped by each backend --------------------------------------


def races():
    out = []
    window_start = (0 // (MINUTE * WINDOW_BARS)) * MINUTE * WINDOW_BARS

    def setup(model):
        rows = [candle(0, "1", trades=7), candle(MINUTE, "1", trades=7), candle(DAY, "1", trades=7)]
        model.upsert("spot", rows)
        return [{"op": "upsert", "market": "spot", "candles": rows}]

    model = Model()
    steps = setup(model)
    snapshot_id = model.dirty["spot"][window_start]
    snapshot = model.pack("spot", window_start)
    later = [candle(MINUTE, "2", trades=7)]
    model.upsert("spot", later)
    current = model.dirty["spot"][window_start]
    outcome = "dirty" if current != snapshot_id else "done"
    assert outcome == "dirty" and snapshot[0] == "write"
    after = []
    plan, _ = model.resolve("spot", 0, 2 * DAY)
    after.append({"op": "resolve", "market": "spot", "first": 0, "last": 2 * DAY, "expect": plan})
    after.append({"op": "refresh", "market": "spot", "expect": model.refresh("spot")})
    plan, _ = model.resolve("spot", 0, 2 * DAY)
    after.append({"op": "resolve", "market": "spot", "first": 0, "last": 2 * DAY, "expect": plan})
    out.append(
        {
            "id": "races.write_between_read_and_write_back",
            "doc": "a write between a refresh's read and its write-back keeps the window dirty, and the next refresh packs the new candles",
            "setup": steps,
            "window_start_ms": window_start,
            "steps": [
                {"op": "read", "as": "a"},
                {"op": "upsert", "market": "spot", "candles": later},
                {"op": "write_back", "of": "a", "expect": outcome},
            ],
            "after": after,
        }
    )

    def settle(model, reads):
        """Writes each read back in turn, and what each answers."""
        outcomes = []
        for mark, packed in reads:
            current = model.dirty["spot"].get(window_start)
            if current is None:
                outcomes.append("elsewhere")
            elif current != mark:
                outcomes.append("dirty")
            else:
                model.write_back("spot", window_start, packed)
                outcomes.append("done")
        return outcomes

    model = Model()
    steps = setup(model)
    first = (model.dirty["spot"][window_start], model.pack("spot", window_start))
    second = (model.dirty["spot"][window_start], model.pack("spot", window_start))
    outcomes = settle(model, [first, second])
    plan, _ = model.resolve("spot", 0, 2 * DAY)
    out.append(
        {
            "id": "races.two_refreshes",
            "doc": "of two refreshes packing one window, the later finds it done elsewhere",
            "setup": steps,
            "window_start_ms": window_start,
            "steps": [
                {"op": "read", "as": "a"},
                {"op": "read", "as": "b"},
                {"op": "write_back", "of": "a", "expect": outcomes[0]},
                {"op": "write_back", "of": "b", "expect": outcomes[1]},
            ],
            "after": [{"op": "resolve", "market": "spot", "first": 0, "last": 2 * DAY, "expect": plan}],
        }
    )

    model = Model()
    steps = setup(model)
    read = (model.dirty["spot"][window_start], model.pack("spot", window_start))
    same = [candle(MINUTE, "1", trades=7)]
    model.upsert("spot", same)
    outcomes = settle(model, [read])
    assert outcomes == ["done"]
    plan, _ = model.resolve("spot", 0, 2 * DAY)
    out.append(
        {
            "id": "races.identical_write_between_read_and_write_back",
            "doc": "a write that changes nothing between a refresh's read and its write-back leaves the mark as it was, and the write-back publishes",
            "setup": steps,
            "window_start_ms": window_start,
            "steps": [
                {"op": "read", "as": "a"},
                {"op": "upsert", "market": "spot", "candles": same},
                {"op": "write_back", "of": "a", "expect": outcomes[0]},
            ],
            "after": [{"op": "resolve", "market": "spot", "first": 0, "last": 2 * DAY, "expect": plan}],
        }
    )

    model = Model()
    steps = setup(model)
    stale = (model.dirty["spot"][window_start], model.pack("spot", window_start))
    later = [candle(MINUTE, "2", trades=7)]
    model.upsert("spot", later)
    fresh = (model.dirty["spot"][window_start], model.pack("spot", window_start))
    outcomes = settle(model, [fresh, stale])
    assert outcomes == ["done", "elsewhere"]
    plan, _ = model.resolve("spot", 0, 2 * DAY)
    out.append(
        {
            "id": "races.stale_refresh_after_a_newer_one",
            "doc": "a refresh that read before a correction finds the window done elsewhere once a later refresh published it, and publishes nothing over it",
            "setup": steps,
            "window_start_ms": window_start,
            "steps": [
                {"op": "read", "as": "a"},
                {"op": "upsert", "market": "spot", "candles": later},
                {"op": "read", "as": "b"},
                {"op": "write_back", "of": "b", "expect": outcomes[0]},
                {"op": "write_back", "of": "a", "expect": outcomes[1]},
            ],
            "after": [{"op": "resolve", "market": "spot", "first": 0, "last": 2 * DAY, "expect": plan}],
        }
    )
    return out


def strip(record):
    return {k: v for k, v in record.items() if k != "name"}


CASES = {
    "format": 1,
    "note": (
        "The storage conformance cases of docs/storage-conformance.md: scenarios for the "
        "candle, journal and segment ports, each step with what a conforming store returns, "
        "and the dirty-window races each backend steps through. Written by "
        "spikes/storage-contract/conformance_cases.py, not by the Rust code under test."
    ),
    "markets": {
        key: {"exchange": exchange, "symbol": symbol, "interval": interval}
        for key, (exchange, symbol, interval) in MARKETS.items()
    },
    "series_rule": SERIES_RULE,
}


def main() -> int:
    check_packer()
    cases = dict(CASES)
    cases["runs"] = {key: strip(value) for key, value in RUNS.items()}
    cases["orders"] = {key: strip(value) for key, value in ORDERS.items()}
    cases["trades"] = {key: strip(value) for key, value in TRADES.items()}
    cases["transitions"] = TRANSITIONS
    cases["account_log"] = ACCOUNT_LOG
    cases["candles"] = [s.out() for s in candle_scenarios()]
    cases["journal"] = [s.out() for s in journal_scenarios()]
    cases["segments"] = [s.out() for s in segment_scenarios()]
    cases["races"] = races()
    cases["control"] = [s.out() for s in control_scenarios()]
    cases["jobs"] = [s.out() for s in jobs_scenarios()]
    cases["policies"] = [s.out() for s in policy_scenarios()]
    groups = ("candles", "journal", "segments", "races", "control", "jobs", "policies")
    ids = [s["id"] for group in groups for s in cases[group]]
    if len(ids) != len(set(ids)):
        raise SystemExit("scenario ids repeat")
    OUT.write_text(json.dumps(cases, indent=1, ensure_ascii=False) + "\n")
    counts = ", ".join(f"{len(cases[g])} {g}" for g in groups)
    print(f"wrote {OUT.relative_to(ROOT)}: {counts}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
