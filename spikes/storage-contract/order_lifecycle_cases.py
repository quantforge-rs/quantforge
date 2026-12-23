#!/usr/bin/env python3
"""The order journal's cases (ALG-690): an order's lifecycle along the
parity matrix's spot_order machine, written independently of the Rust code
under test.

Each case is an order and the steps it meets: the row recorded before its
request, the exchange's reports of it (its answers, lookups, pushes,
duplicates and late polls), and its refusal. The reference model below
applies the rules of docs/storage-schema.md ("The order journal") to each
step and records the row it leaves, or that it leaves none, or that it is
refused; every case also states what it expects of the steps that matter,
so the model and the case's author have to agree before anything is
written. The rows a case leaves are what each backend must read back after
appending them, each twice (tests/storage/conformance/transitions.rs), and
what the model must produce (tests/order_lifecycle.rs).

Run with ``python3 -I spikes/storage-contract/order_lifecycle_cases.py``
from the repository root; it writes
tests/fixtures/order_lifecycle_cases.json. Stdlib only.
"""

import json
import pathlib
from decimal import Decimal, localcontext
from fractions import Fraction

ROOT = pathlib.Path(__file__).resolve().parents[2]
OUT = ROOT / "tests" / "fixtures" / "order_lifecycle_cases.json"
FORMAT = 1

# The machine, as docs/parity/matrix.toml freezes it.
INITIAL = "PENDING_NEW"
STATES = ["PENDING_NEW", "NEW", "PARTIALLY_FILLED", "FILLED", "CANCELED", "REJECTED", "EXPIRED"]
TERMINAL = {"FILLED", "CANCELED", "REJECTED", "EXPIRED"}
MOVES = {
    ("PENDING_NEW", "NEW"), ("PENDING_NEW", "PARTIALLY_FILLED"), ("PENDING_NEW", "FILLED"),
    ("PENDING_NEW", "CANCELED"), ("PENDING_NEW", "REJECTED"), ("PENDING_NEW", "EXPIRED"),
    ("NEW", "PARTIALLY_FILLED"), ("NEW", "FILLED"), ("NEW", "CANCELED"), ("NEW", "EXPIRED"),
    ("PARTIALLY_FILLED", "FILLED"), ("PARTIALLY_FILLED", "CANCELED"),
    ("PARTIALLY_FILLED", "EXPIRED"),
}
# How far along a state is: a report nearer the start, with no more
# executed, arrived late.
RANK = {"PENDING_NEW": 0, "NEW": 1, "PARTIALLY_FILLED": 2, "FILLED": 3, "CANCELED": 3,
        "REJECTED": 3, "EXPIRED": 3}
# States in which nothing has executed, and those that say something has.
NOTHING_EXECUTED = {"PENDING_NEW", "NEW", "REJECTED"}
SOMETHING_EXECUTED = {"PARTIALLY_FILLED", "FILLED"}

AVERAGE_PRICE_PLACES = 12

FINGERPRINT = "5f2b8c0a9d1e3f47"
OPERATOR = {
    "exchange": "binance_spot",
    "environment": "testnet",
    "account": {"kind": "key_fingerprint", "id": FINGERPRINT},
    "run_id": None,
    "symbol": "BTCUSDT",
    "side": "BUY",
    "order_type": "LIMIT",
    "client_order_id": "qf-place-3k9x0b1c-1",
}


def subject(**changes):
    value = dict(OPERATOR)
    value.update(changes)
    return value


def plain(value: Decimal) -> str:
    """A decimal's shortest text, without an exponent: 0.00700000 is
    0.007, and 10.0 is 10."""
    text = format(value.normalize(), "f")
    return "0" if text in ("-0", "0") else text


def average_price(executed: str, quote):
    """quote / executed, exact to AVERAGE_PRICE_PLACES places and rounded
    half to even beyond them, trailing zeros dropped; None where nothing
    executed or the quote total is not known."""
    if quote is None or Decimal(executed) == 0:
        return None
    exact = Fraction(Decimal(quote)) / Fraction(Decimal(executed))
    with localcontext() as context:
        context.prec = 200
        scaled = exact * 10 ** AVERAGE_PRICE_PLACES
        whole, rest = divmod(scaled.numerator, scaled.denominator)
        twice = 2 * rest
        if twice > scaled.denominator or (twice == scaled.denominator and whole % 2 == 1):
            whole += 1
        return plain(Decimal(whole).scaleb(-AVERAGE_PRICE_PLACES))


def key(row) -> str:
    s = row["subject"]
    environment = s["environment"] or "-"
    account = s["account"]
    if account is None:
        account_text = "-"
    elif account["kind"] == "venue":
        account_text = f"venue:{account['id']}"
    else:
        account_text = f"key:{account['id']}"
    if row["venue_order_id"] is not None:
        point = f"order:{row['venue_order_id']}|{row['to']}|{plain(Decimal(row['executed_qty']))}"
    else:
        point = f"client:{s['client_order_id']}|{row['to']}|{row['recorded_at_ms']}"
    return f"{s['exchange']}|{environment}|{account_text}|{s['symbol']}|{point}"


class Refused(Exception):
    pass


class Lifecycle:
    def __init__(self, subject_, venue_order_id=None, last=None):
        self.subject = subject_
        self.venue_order_id = venue_order_id
        self.last = last  # (state, executed text)

    def row(self, to, executed, quote, source, venue_time_ms, recorded_at_ms, rejection=None):
        row = {
            "subject": self.subject,
            "venue_order_id": self.venue_order_id,
            "from": self.last[0] if self.last else None,
            "to": to,
            "executed_qty": executed,
            "cumulative_quote_qty": quote,
            "average_price": average_price(executed, quote),
            "rejection": rejection,
            "source": source,
            "venue_time_ms": venue_time_ms,
            "recorded_at_ms": recorded_at_ms,
        }
        row["key"] = key(row)
        return row

    @classmethod
    def requested(cls, subject_, recorded_at_ms):
        lifecycle = cls(subject_)
        row = lifecycle.row(INITIAL, "0", None, "request", None, recorded_at_ms)
        lifecycle.last = (INITIAL, "0")
        return lifecycle, row

    def apply(self, report, source, recorded_at_ms):
        to = report["status"]
        if to not in STATES:
            raise Refused("none of an order's states")
        reported_id = report.get("venue_order_id")
        if self.venue_order_id and reported_id and reported_id != self.venue_order_id:
            raise Refused("of venue order")
        executed = report.get("executed_qty")
        if executed is None:
            if to in SOMETHING_EXECUTED or to in ("CANCELED", "EXPIRED"):
                raise Refused("without saying how much of it executed")
            executed = "0"
        quote = report.get("cumulative_quote_qty")
        if Decimal(executed) < 0:
            raise Refused("executed")
        if quote is not None and Decimal(quote) < 0:
            raise Refused("executed for")
        if to in NOTHING_EXECUTED and Decimal(executed) != 0:
            raise Refused("an order with fills is partially filled or final")
        if to in SOMETHING_EXECUTED and Decimal(executed) == 0:
            raise Refused("with nothing executed")
        if self.last is not None:
            state, held = self.last
            if Decimal(executed) < Decimal(held):
                return None
            if Decimal(executed) == Decimal(held) and (to == state or RANK[to] < RANK[state]):
                return None
            if state in TERMINAL:
                raise Refused("a final order moves no more")
            if to != state and (state, to) not in MOVES:
                raise Refused("which never moves to")
        if self.venue_order_id is None:
            self.venue_order_id = reported_id
        row = self.row(to, executed, quote, source, report.get("venue_time_ms"), recorded_at_ms)
        self.last = (to, executed)
        return row

    def rejected(self, rejection, recorded_at_ms):
        state = self.last[0] if self.last else None
        if state == "REJECTED":
            return None
        if state != INITIAL:
            raise Refused("no refusal can follow" if state else "no request of it")
        row = self.row("REJECTED", "0", None, "answer", None, recorded_at_ms, rejection)
        self.last = ("REJECTED", "0")
        return row


def resumed(rows, venue_order_id):
    """The order a report of venue_order_id is about among rows, every row
    of one client ID, oldest first: its lifecycle and its rows, or None. It
    stands where the row furthest along left it, since two writers' rows may
    land out of the order of its life."""
    first = next((i for i, row in enumerate(rows)
                  if venue_order_id is not None and row["venue_order_id"] == venue_order_id),
                 None)
    if first is not None:
        held = []
        if rows[first]["from"] == INITIAL:
            before = [row for row in rows[:first] if row["venue_order_id"] is None]
            if before and before[-1]["to"] == INITIAL:
                held.append(before[-1])
        held.extend(row for row in rows[first:] if row["venue_order_id"] == venue_order_id)
    else:
        if not rows:
            return None
        last = rows[-1]
        if last["venue_order_id"] is not None or last["to"] != INITIAL:
            return None
        held = [last]
    last = max(held, key=lambda row: (RANK[row["to"]], Decimal(row["executed_qty"])))
    lifecycle = Lifecycle(last["subject"], last["venue_order_id"],
                          (last["to"], last["executed_qty"]))
    return lifecycle, held


def run_case(name, subject_, steps, expect_final):
    """Runs a case's steps on the model: every step records the row it
    leaves, None, or the refusal it meets."""
    lifecycle = None
    rows = []
    written = []
    for step in steps:
        out = dict(step)
        kind = step["do"]
        try:
            if kind == "request":
                lifecycle, row = Lifecycle.requested(subject_, step["recorded_at_ms"])
            elif kind == "sighted":
                lifecycle, row = Lifecycle(subject_), None
            elif kind == "report":
                row = lifecycle.apply(step["report"], step["source"], step["recorded_at_ms"])
            elif kind == "rejection":
                row = lifecycle.rejected(step["rejection"], step["recorded_at_ms"])
            else:
                raise ValueError(kind)
        except Refused as refusal:
            expected = step.get("expect_refused")
            assert expected, f"{name}: step {step} was refused ({refusal}) unexpectedly"
            assert str(refusal) == expected, f"{name}: refused as {refusal}, not {expected}"
            out["refused"] = expected
            written.append(out)
            continue
        assert "expect_refused" not in step, f"{name}: step {step} was not refused"
        if "expect_row" in step:
            assert (row is not None) == step["expect_row"], f"{name}: step {step} gave {row}"
        if kind != "sighted":
            out["row"] = row
        if row is not None:
            rows.append(row)
        written.append(out)
    for out in written:
        out.pop("expect_row", None)
        out.pop("expect_refused", None)
    final = {"status": lifecycle.last[0] if lifecycle.last else None,
             "executed_qty": lifecycle.last[1] if lifecycle.last else None,
             "venue_order_id": lifecycle.venue_order_id}
    last_with_quote = next((row for row in reversed(rows)
                            if row["to"] == final["status"]), None)
    final["average_price"] = last_with_quote["average_price"] if last_with_quote else None
    for field, value in expect_final.items():
        assert final[field] == value, f"{name}: final {field} is {final[field]}, not {value}"
    return {"name": name, "subject": subject_, "steps": written, "rows": rows, "final": final}


def report(status, venue_order_id="4242", executed=None, quote=None, time=None):
    out = {"status": status, "venue_order_id": venue_order_id,
           "executed_qty": executed, "cumulative_quote_qty": quote, "venue_time_ms": time}
    return out


def cases():
    out = []
    # The acceptance's sequence: a limit buy that rests, fills in part
    # twice, is polled twice over and late, and is cancelled with its fills.
    out.append(run_case(
        "a limit buy that rests, fills in part twice and is cancelled keeps its fills",
        subject(),
        [
            {"do": "request", "recorded_at_ms": 1_000, "expect_row": True},
            {"do": "report", "source": "answer", "recorded_at_ms": 1_100,
             "report": report("NEW", executed="0.00000000", quote="0.00000000", time=1_090),
             "expect_row": True},
            {"do": "report", "source": "query", "recorded_at_ms": 2_000,
             "report": report("PARTIALLY_FILLED", executed="0.00400000",
                              quote="120.00172000"),
             "expect_row": True},
            {"do": "report", "source": "query", "recorded_at_ms": 2_100,
             "report": report("PARTIALLY_FILLED", executed="0.00400000",
                              quote="120.00172000"),
             "expect_row": False},
            {"do": "report", "source": "query", "recorded_at_ms": 3_000,
             "report": report("PARTIALLY_FILLED", executed="0.00700000",
                              quote="210.00517000"),
             "expect_row": True},
            {"do": "report", "source": "query", "recorded_at_ms": 3_100,
             "report": report("PARTIALLY_FILLED", executed="0.00400000",
                              quote="120.00172000"),
             "expect_row": False},
            {"do": "report", "source": "query", "recorded_at_ms": 3_200,
             "report": report("NEW", executed="0.00000000", quote="0.00000000"),
             "expect_row": False},
            {"do": "report", "source": "answer", "recorded_at_ms": 4_000,
             "report": report("CANCELED", executed="0.00700000", quote="210.00517000",
                              time=3_990),
             "expect_row": True},
            {"do": "report", "source": "query", "recorded_at_ms": 4_100,
             "report": report("PARTIALLY_FILLED", executed="0.00700000",
                              quote="210.00517000"),
             "expect_row": False},
            {"do": "report", "source": "query", "recorded_at_ms": 4_200,
             "report": report("CANCELED", executed="0.00700000", quote="210.00517000"),
             "expect_row": False},
        ],
        {"status": "CANCELED", "executed_qty": "0.00700000",
         "average_price": "30000.738571428571"},
    ))
    # A market buy filled at once, over a total whose average repeats.
    out.append(run_case(
        "a market buy filled at once averages its quote total exactly to twelve places",
        subject(order_type="MARKET", client_order_id="qf-entry-1a2b3c4d-lmn0",
                run_id="run-a", account={"kind": "key_fingerprint", "id": FINGERPRINT}),
        [
            {"do": "request", "recorded_at_ms": 10_000, "expect_row": True},
            {"do": "report", "source": "answer", "recorded_at_ms": 10_050,
             "report": report("FILLED", venue_order_id="77", executed="0.00300000",
                              quote="100.00000000", time=10_040),
             "expect_row": True},
            {"do": "report", "source": "query", "recorded_at_ms": 10_060,
             "report": report("FILLED", venue_order_id="77", executed="0.00300000",
                              quote="100.00000000"),
             "expect_row": False},
        ],
        {"status": "FILLED", "average_price": "33333.333333333333"},
    ))
    # A price that falls exactly half way at the thirteenth place rounds
    # to the even neighbour, down here and up in the next case.
    out.append(run_case(
        "an average exactly half way at the thirteenth place rounds to even, down",
        subject(order_type="MARKET", client_order_id="manual-close-0aa0bb1c-q1"),
        [
            {"do": "request", "recorded_at_ms": 20_000},
            {"do": "report", "source": "answer", "recorded_at_ms": 20_010,
             "report": report("FILLED", venue_order_id="901", executed="2",
                              quote="30000.000000000001"),
             "expect_row": True},
        ],
        {"status": "FILLED", "average_price": "15000"},
    ))
    out.append(run_case(
        "an average exactly half way at the thirteenth place rounds to even, up",
        subject(order_type="MARKET", client_order_id="manual-close-0aa0bb1c-q2"),
        [
            {"do": "request", "recorded_at_ms": 21_000},
            {"do": "report", "source": "answer", "recorded_at_ms": 21_010,
             "report": report("FILLED", venue_order_id="902", executed="2",
                              quote="30000.000000000003"),
             "expect_row": True},
        ],
        {"status": "FILLED", "average_price": "15000.000000000002"},
    ))
    # A refusal: the reason verbatim, once.
    rejection = {"kind": "insufficient_balance", "code": -2010,
                 "reason": "Account has insufficient balance for requested action."}
    out.append(run_case(
        "a refused buy is rejected once, with the exchange's reason word for word",
        subject(client_order_id="qf-place-3k9x0b1c-2"),
        [
            {"do": "request", "recorded_at_ms": 30_000, "expect_row": True},
            {"do": "rejection", "recorded_at_ms": 30_020, "rejection": rejection,
             "expect_row": True},
            {"do": "rejection", "recorded_at_ms": 30_030, "rejection": rejection,
             "expect_row": False},
        ],
        {"status": "REJECTED", "executed_qty": "0", "venue_order_id": None},
    ))
    # A refusal with no code from the exchange, such as one refused before
    # it was sent.
    out.append(run_case(
        "a refusal without the exchange's code is rejected with its reason alone",
        subject(client_order_id="qf-place-3k9x0b1c-3"),
        [
            {"do": "request", "recorded_at_ms": 31_000},
            {"do": "rejection", "recorded_at_ms": 31_005,
             "rejection": {"kind": "invalid_request", "code": None,
                           "reason": "this exchange takes no FOK limit order"},
             "expect_row": True},
        ],
        {"status": "REJECTED"},
    ))
    # Fill or kill and immediate or cancel: final at once.
    out.append(run_case(
        "an immediate-or-cancel buy that fills in part expires with its fills",
        subject(client_order_id="qf-place-3k9x0b1c-4"),
        [
            {"do": "request", "recorded_at_ms": 40_000},
            {"do": "report", "source": "answer", "recorded_at_ms": 40_010,
             "report": report("EXPIRED", venue_order_id="5001", executed="0.00200000",
                              quote="60.00000000", time=40_005),
             "expect_row": True},
        ],
        {"status": "EXPIRED", "executed_qty": "0.00200000", "average_price": "30000"},
    ))
    out.append(run_case(
        "a fill-or-kill buy that fills nothing expires with nothing executed and no price",
        subject(client_order_id="qf-place-3k9x0b1c-5"),
        [
            {"do": "request", "recorded_at_ms": 41_000},
            {"do": "report", "source": "answer", "recorded_at_ms": 41_010,
             "report": report("EXPIRED", venue_order_id="5002", executed="0.00000000",
                              quote="0.00000000"),
             "expect_row": True},
        ],
        {"status": "EXPIRED", "average_price": None},
    ))
    # An order whose request went unanswered, found by a lookup.
    out.append(run_case(
        "an order whose request went unanswered moves from pending new as a lookup finds it",
        subject(order_type="MARKET", side="SELL", client_order_id="qf-exit-1a2b3c4d-lmn1",
                run_id="run-a"),
        [
            {"do": "request", "recorded_at_ms": 50_000},
            {"do": "report", "source": "query", "recorded_at_ms": 80_000,
             "report": report("FILLED", venue_order_id="6001", executed="0.01000000",
                              quote="301.23456789"),
             "expect_row": True},
        ],
        {"status": "FILLED", "average_price": "30123.456789"},
    ))
    # An order met first in a lookup: its first row has no state before.
    out.append(run_case(
        "an order met first in a lookup starts its journal there",
        subject(client_order_id="web-1700000000000"),
        [
            {"do": "sighted"},
            {"do": "report", "source": "query", "recorded_at_ms": 60_000,
             "report": report("PARTIALLY_FILLED", venue_order_id="7001",
                              executed="0.00100000", quote="30.00000000"),
             "expect_row": True},
            {"do": "report", "source": "query", "recorded_at_ms": 61_000,
             "report": report("FILLED", venue_order_id="7001", executed="0.00500000",
                              quote="150.50000000"),
             "expect_row": True},
        ],
        {"status": "FILLED", "average_price": "30100"},
    ))
    # Polls out of order: the latest word is the one with the most executed.
    out.append(run_case(
        "polls that arrive out of order never move an order back",
        subject(client_order_id="qf-place-3k9x0b1c-6"),
        [
            {"do": "request", "recorded_at_ms": 70_000},
            {"do": "report", "source": "answer", "recorded_at_ms": 70_010,
             "report": report("NEW", venue_order_id="8001", executed="0.00000000",
                              quote="0.00000000"),
             "expect_row": True},
            {"do": "report", "source": "query", "recorded_at_ms": 71_000,
             "report": report("FILLED", venue_order_id="8001", executed="0.01000000",
                              quote="300.00000000"),
             "expect_row": True},
            {"do": "report", "source": "query", "recorded_at_ms": 71_010,
             "report": report("PARTIALLY_FILLED", venue_order_id="8001",
                              executed="0.00400000", quote="120.00000000"),
             "expect_row": False},
            {"do": "report", "source": "query", "recorded_at_ms": 71_020,
             "report": report("NEW", venue_order_id="8001", executed="0.00000000",
                              quote="0.00000000"),
             "expect_row": False},
        ],
        {"status": "FILLED", "executed_qty": "0.01000000"},
    ))
    # Reports the machine has no move for, or that contradict themselves or
    # the rows before: each refused, changing nothing.
    out.append(run_case(
        "reports the machine has no move for are refused and change nothing",
        subject(client_order_id="qf-place-3k9x0b1c-7"),
        [
            {"do": "request", "recorded_at_ms": 90_000},
            {"do": "report", "source": "answer", "recorded_at_ms": 90_010,
             "report": report("NEW", venue_order_id="9001", executed="0.00100000",
                              quote="30.00000000"),
             "expect_refused": "an order with fills is partially filled or final"},
            {"do": "report", "source": "answer", "recorded_at_ms": 90_020,
             "report": report("FILLED", venue_order_id="9001", executed="0.00000000",
                              quote="0.00000000"),
             "expect_refused": "with nothing executed"},
            {"do": "report", "source": "answer", "recorded_at_ms": 90_030,
             "report": report("FILLED", venue_order_id="9001"),
             "expect_refused": "without saying how much of it executed"},
            {"do": "report", "source": "answer", "recorded_at_ms": 90_040,
             "report": report("NEW", venue_order_id="9001", executed="0.00000000",
                              quote="0.00000000"),
             "expect_row": True},
            {"do": "report", "source": "query", "recorded_at_ms": 90_050,
             "report": report("PARTIALLY_FILLED", venue_order_id="9002",
                              executed="0.00100000", quote="30.00000000"),
             "expect_refused": "of venue order"},
            {"do": "rejection", "recorded_at_ms": 90_060,
             "rejection": {"kind": "rejected", "code": -2010, "reason": "late"},
             "expect_refused": "no refusal can follow"},
            {"do": "report", "source": "query", "recorded_at_ms": 90_070,
             "report": report("REJECTED", venue_order_id="9001", executed="0.00000000"),
             "expect_refused": "which never moves to"},
            {"do": "report", "source": "query", "recorded_at_ms": 90_080,
             "report": report("FILLED", venue_order_id="9001", executed="0.01000000",
                              quote="300.00000000"),
             "expect_row": True},
            {"do": "report", "source": "query", "recorded_at_ms": 90_090,
             "report": report("CANCELED", venue_order_id="9001", executed="0.01000000",
                              quote="300.00000000"),
             "expect_refused": "a final order moves no more"},
            {"do": "report", "source": "query", "recorded_at_ms": 90_100,
             "report": report("FILLED", venue_order_id="9001", executed="0.02000000",
                              quote="600.00000000"),
             "expect_refused": "a final order moves no more"},
        ],
        {"status": "FILLED", "executed_qty": "0.01000000"},
    ))
    # The exchange pushes each fill as it happens, one of them twice, and
    # its answer comes after the last: neither the push that repeats nor the
    # answer nor a lookup says more than the rows do.
    out.append(run_case(
        "a market sell whose fills are pushed before its answer counts each of them once",
        subject(order_type="MARKET", side="SELL", client_order_id="qf-exit-1a2b3c4d-lmn2",
                run_id="run-a"),
        [
            {"do": "request", "recorded_at_ms": 110_000, "expect_row": True},
            {"do": "report", "source": "stream", "recorded_at_ms": 110_020,
             "report": report("NEW", venue_order_id="9101", executed="0.00000000",
                              quote="0.00000000", time=110_010),
             "expect_row": True},
            {"do": "report", "source": "stream", "recorded_at_ms": 110_021,
             "report": report("PARTIALLY_FILLED", venue_order_id="9101",
                              executed="0.00600000", quote="180.00600000", time=110_010),
             "expect_row": True},
            {"do": "report", "source": "stream", "recorded_at_ms": 110_022,
             "report": report("PARTIALLY_FILLED", venue_order_id="9101",
                              executed="0.00600000", quote="180.00600000", time=110_010),
             "expect_row": False},
            {"do": "report", "source": "stream", "recorded_at_ms": 110_023,
             "report": report("FILLED", venue_order_id="9101", executed="0.01000000",
                              quote="300.01000000", time=110_010),
             "expect_row": True},
            {"do": "report", "source": "answer", "recorded_at_ms": 110_030,
             "report": report("FILLED", venue_order_id="9101", executed="0.01000000",
                              quote="300.01000000", time=110_010),
             "expect_row": False},
            {"do": "report", "source": "query", "recorded_at_ms": 111_000,
             "report": report("FILLED", venue_order_id="9101", executed="0.01000000",
                              quote="300.01000000"),
             "expect_row": False},
        ],
        {"status": "FILLED", "executed_qty": "0.01000000", "average_price": "30001"},
    ))
    return out


def resumptions():
    """Which order a report of a venue ID is about, among the rows the
    journal holds under its client ID."""
    first = cases()[0]["rows"]
    # An earlier order of the same client ID, refused, then a request since.
    reused = subject(client_order_id="qf-place-3k9x0b1c-9")
    refused_request, request_row = Lifecycle.requested(reused, 100_000)
    refusal = refused_request.rejected(
        {"kind": "rule_violation", "code": -1013, "reason": "Filter failure: NOTIONAL"},
        100_010)
    filled_before, before_row = Lifecycle.requested(reused, 101_000)
    before_answer = filled_before.apply(
        report("FILLED", venue_order_id="1100", executed="0.01000000", quote="300.00000000"),
        "answer", 101_010)
    pending, pending_row = Lifecycle.requested(reused, 102_000)
    held_rows = [request_row, refusal, before_row, before_answer, pending_row]
    # Two writers of one order: the command that sent it, whose answer comes
    # late, and a live run that recorded what the stream brought meanwhile.
    shared = subject(client_order_id="qf-place-3k9x0b1c-10")
    sender, sent = Lifecycle.requested(shared, 103_000)
    late_answer = sender.apply(report("NEW", venue_order_id="1500"), "answer", 103_030)
    follower, _ = resumed([sent], "1500")
    partly = follower.apply(
        report("PARTIALLY_FILLED", venue_order_id="1500", executed="0.00400000",
               quote="120.00000000"),
        "stream", 103_010)
    filled = follower.apply(
        report("FILLED", venue_order_id="1500", executed="0.01000000", quote="300.00000000"),
        "stream", 103_020)
    slower, _ = resumed([sent], "1500")
    late_partial = slower.apply(
        report("PARTIALLY_FILLED", venue_order_id="1500", executed="0.00200000",
               quote="60.00000000"),
        "answer", 103_040)
    out = []
    for name, rows, venue_order_id in [
        ("a report of an order's venue ID resumes its rows after the request it answered",
         first, "4242"),
        ("a report no row has the venue ID of answers the request still pending",
         held_rows, "1200"),
        ("a report of an earlier order of the same client ID resumes that order alone",
         held_rows, "1100"),
        ("a report no row answers starts a journal of its own",
         held_rows[:4], "1300"),
        ("a report on a client ID the journal holds nothing of starts a journal of its own",
         [], "1400"),
        ("an order whose late answer landed after its end is resumed as it ended",
         [sent, partly, filled, late_answer], "1500"),
        ("an order whose late answer landed after a partial fill is resumed as partly filled",
         [sent, partly, late_answer], "1500"),
        ("an order whose earlier partial fill landed last is resumed with what the later one had",
         [sent, partly, late_partial], "1500"),
    ]:
        found = resumed(rows, venue_order_id)
        out.append({
            "name": name,
            "rows": rows,
            "venue_order_id": venue_order_id,
            "resumed": None if found is None else {
                "status": found[0].last[0],
                "executed_qty": found[0].last[1],
                "venue_order_id": found[0].venue_order_id,
                "rows": [rows.index(row) for row in found[1]],
            },
        })
    assert out[0]["resumed"]["rows"] == list(range(len(first)))
    assert out[1]["resumed"] == {"status": INITIAL, "executed_qty": "0",
                                 "venue_order_id": None, "rows": [4]}
    assert out[2]["resumed"]["rows"] == [2, 3]
    assert out[3]["resumed"] is None and out[4]["resumed"] is None
    assert out[5]["resumed"] == {"status": "FILLED", "executed_qty": "0.01000000",
                                 "venue_order_id": "1500", "rows": [0, 1, 2, 3]}
    assert out[6]["resumed"] == {"status": "PARTIALLY_FILLED", "executed_qty": "0.00400000",
                                 "venue_order_id": "1500", "rows": [0, 1, 2]}
    assert out[7]["resumed"] == out[6]["resumed"]
    return out


def main() -> None:
    fixture = {
        "generated_by": "spikes/storage-contract/order_lifecycle_cases.py",
        "format": FORMAT,
        "average_price_places": AVERAGE_PRICE_PLACES,
        "states": STATES,
        "cases": cases(),
        "resumptions": resumptions(),
    }
    OUT.write_text(json.dumps(fixture, indent=2, ensure_ascii=False) + "\n")
    print(f"wrote {OUT.relative_to(ROOT)}: {len(fixture['cases'])} cases, "
          f"{len(fixture['resumptions'])} resumptions")


if __name__ == "__main__":
    main()
