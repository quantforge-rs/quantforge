#!/usr/bin/env python3
"""What Binance's futures answer when asked for a contract's candles, over
REST and on their kline streams, and what a line's market data makes of each
answer: an independent model of the candles of the futures adapter and of a
sync that stores them.

It writes the cases the Rust is held to:

    python3 -I spikes/futures-contract/market_data_cases.py --write tests/fixtures/binance_futures_market_data_cases.json

and, on its own, what Binance's public hosts answered on one day:

    python3 -I spikes/futures-contract/market_data_cases.py --record spikes/futures-contract/market-data-YYYY-MM-DD.json

A case is one call: the requests it must send, in order, each with the
answer Binance gives, the stream connections it must open, each with the
frames Binance pushes on it, and what the call must come to. The listings
and the candles of the reference contracts are the recording's, as the hosts
gave them. The other candles are made up to the same shape, since a gap, a
delisting or a page out of order cannot be asked for. Nothing here is a
credential, and no row comes from the Rust.

`--record` asks for public data alone, unsigned and without an API key, and
listens to public streams. It exits non-zero where a host contradicts what
the cases take for granted.

Standard library only. Run it with `python3 -I`, from the repository root.
"""

import argparse
import base64
import concurrent.futures
import copy
import datetime
import decimal
import http.client
import json
import os
import re
import socket
import ssl
import struct
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

FIXTURE_FORMAT = 1

READ = "2026-12-28"

# The recording the cases take their public answers from.
RECORD = "spikes/futures-contract/market-data-2026-12-28.json"

# What the other oracles of this directory say: where each line is served,
# and what each error code means.
ENDPOINTS = "tests/fixtures/binance_futures_endpoints.json"
ERRORS = "tests/fixtures/binance_futures_errors.json"

CATALOG = "https://developers.binance.com/en/docs/catalog/"
DOCS = "https://developers.binance.com/docs/derivatives/"
NOTICE = "https://developers.binance.com/en/docs/products/derivatives-trading-coin-futures/Important-CM-UM-Integration-Notice"

# Each page that was read, the day it says it was last modified where it
# says one, and what it gives here.
PAGES = [
    (CATALOG + "core-trading-derivatives-trading-usd-s-m-futures/api/rest-api/market-data", None,
     "GET /fapi/v1/klines: its parameters, a limit of 500 by default and 1500 at most, the weight by the limit, "
     "the twelve elements of a row, and that its symbol 'accepts both UM and CM symbols' since the integration; "
     "GET /fapi/v1/markPriceKlines, another series; GET /fapi/v1/time"),
    (CATALOG + "core-trading-derivatives-trading-coin-m-futures/api/rest-api/market-data", None,
     "GET /dapi/v1/klines: the same, its volume a count of contracts and its turnover in base asset, 'accepts "
     "both CM and UM symbols', and a window of 200 days at most between startTime and endTime; GET /dapi/v1/time"),
    (DOCS + "usds-margined-futures/common-definition", "2026-12-28",
     "the kline intervals of USD-M, 1s among them, which its klines refuse"),
    (DOCS + "coin-margined-futures/common-definition", "2026-12-28", "the kline intervals of COIN-M, without 1s"),
    (DOCS + "usds-margined-futures/websocket-market-streams/Connect", "2026-12-28",
     "the routes, /stream?streams=, the combined frame, 24 hours a connection, a ping every 3 minutes and a "
     "disconnection after 10 without a pong, lowercase symbols"),
    (DOCS + "coin-margined-futures/websocket-market-streams/Connect", "2026-12-28",
     "the same of COIN-M, which names no route"),
    ("https://developers.binance.com/en/docs/products/derivatives-trading-usds-futures/websocket-market-streams/"
     "Important-WebSocket-Change-Notice", "2026-12-28",
     "<symbol>@kline_<interval> is served on the market route alone"),
    (NOTICE, "2026-06-10",
     "D.4 and D.6: st marks an event as UM's (1) or CM's (2) on the streams it lists, among which no kline "
     "stream is; both lines' kline streams may be subscribed on either host"),
]

LINES = ("linear", "inverse")
ENVIRONMENTS = ("mainnet", "demo")

# Where each line is asked for its candles, its clock and its listing.
PATHS = {
    "linear": {"klines": "fapi/v1/klines", "time": "fapi/v1/time", "instruments": "fapi/v1/exchangeInfo"},
    "inverse": {"klines": "dapi/v1/klines", "time": "dapi/v1/time", "instruments": "dapi/v1/exchangeInfo"},
}

# What a klines request weighs, by its limit, on both lines' pages.
KLINE_WEIGHTS = [[1, 99, 1], [100, 499, 2], [500, 1000, 5], [1001, 1500, 10]]
KLINE_DEFAULT_LIMIT = 500
KLINE_MAX_LIMIT = 1500

# The longest window COIN-M's page allows one request, which its hosts did
# not enforce on the day of the recording: the adapter keeps to it anyway.
INVERSE_WINDOW_DAYS = 200

# How long after a candle's close a line's pages may still change its row.
# No page says: the recording measures how long they took to hold the row
# the stream closed, and for how long after a close they still served
# another row than their last. The adapter waits at least twice the longest
# of either, and no longer than the shortest interval a line serves: a sync
# that follows the stream reads the candle before the stream's from the
# pages an interval after its close, whatever wait is stated.
PAGES_SETTLE_MS = 60_000

# The intervals QuantForge has, and which of them the lines serve.
INTERVALS = {
    "1s": None, "1m": 60_000, "3m": 180_000, "5m": 300_000, "15m": 900_000, "30m": 1_800_000,
    "1h": 3_600_000, "2h": 7_200_000, "4h": 14_400_000, "6h": 21_600_000, "8h": 28_800_000,
    "12h": 43_200_000, "1d": 86_400_000, "3d": 259_200_000, "1w": 604_800_000,
}
SECOND_MS = 1_000

# What marks an event of each line on the streams that mark one.
SYMBOL_TYPE = {"linear": 1, "inverse": 2}

# Binance pings a futures connection every 3 minutes: one that brought
# nothing for three of them is given up.
STREAM_SILENCE_SECONDS = 540

# The contracts the cases are about. Each line's listing holds its own alone.
REFERENCE = {"linear": ["BTCUSDT", "ETHUSDT"], "inverse": ["BTCUSD_PERP", "ETHUSD_PERP"]}

# 2100-12-25T08:00:00Z, where Binance dates a perpetual that is not to be
# delisted.
NO_DELIVERY_MS = 4_133_404_800_000

DAY_MS = 86_400_000
MINUTE_MS = 60_000

# 2026-12-01T00:00:00Z: the minute the recorded candles start at, and the
# midnight the made-up ones lie around.
W0 = 1_796_083_200_000

# The clock a case's line reads by, after everything that was recorded:
# 2026-12-29T00:00:00Z.
NOW_MS = 1_798_502_400_000

# How far ahead of its clock a line takes a stream's closed candle to close.
STREAM_AHEAD_MS = 60_000

DECIMAL = re.compile(r"-?[0-9]+(\.[0-9]+)?\Z")


def fail(message):
    print(f"market_data_cases: {message}", file=sys.stderr)
    sys.exit(1)


def load(path):
    with open(path, encoding="utf-8") as handle:
        return json.load(handle)


def endpoints():
    """Each line's REST host and market stream route, by environment."""
    rows = load(ENDPOINTS)["endpoints"]
    return {(row["environment"], row["line"]): row for row in rows}


# --- The recording -------------------------------------------------------

AGENT = "market-data-probe/1"
TIMEOUT_SECONDS = 20
# A one-minute candle closes within this many seconds of any moment.
LISTEN_SECONDS = 70
# How many closes of each line the pages are watched after, every other
# minute, and for how long after each: the last row read is taken for final.
SAMPLED_CLOSES = 6
WATCHED_MS = 75_000


def ask(url):
    """A GET's status, the weight header and the JSON body, refusals too. A
    request that gets no answer is made again, three times at most."""
    request = urllib.request.Request(url, headers={"User-Agent": AGENT})
    for attempt in range(3):
        try:
            with urllib.request.urlopen(request, timeout=TIMEOUT_SECONDS) as response:
                status, headers, raw = response.status, response.headers, response.read()
            break
        except urllib.error.HTTPError as error:
            status, headers, raw = error.code, error.headers, error.read()
            break
        except OSError:
            if attempt == 2:
                raise
            time.sleep(2)
    return {
        "url": url,
        "status": status,
        "used_weight": headers.get("x-mbx-used-weight-1m"),
        "body": json.loads(raw),
    }


def klines_url(host, line, symbol, interval, start=None, end=None, limit=None):
    return host + PATHS[line]["klines"] + "?" + query(symbol, interval, start, end, limit)


class Closed(Exception):
    pass


class Reader:
    """Reads whole WebSocket frames off a socket."""

    def __init__(self, sock, buffered):
        self.sock = sock
        self.buffer = bytearray(buffered)

    def take(self, count):
        while len(self.buffer) < count:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise Closed
            self.buffer += chunk
        taken = bytes(self.buffer[:count])
        del self.buffer[:count]
        return taken

    def frame(self):
        first, second = self.take(2)
        length = second & 127
        if length == 126:
            (length,) = struct.unpack(">H", self.take(2))
        elif length == 127:
            (length,) = struct.unpack(">Q", self.take(8))
        return first & 15, self.take(length)


def listen(url, seconds, until_closed=False):
    """Opens `url` and keeps its first text frame, how many came, and the
    first that says its candle closed, for which it stops early."""
    parts = urllib.parse.urlsplit(url)
    path = parts.path + ("?" + parts.query if parts.query else "")
    key = base64.b64encode(os.urandom(16)).decode()
    head = (
        f"GET {path} HTTP/1.1\r\nHost: {parts.hostname}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
        f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nUser-Agent: {AGENT}\r\n\r\n"
    )
    heard = {"url": url, "status": 0, "frames": 0, "first": None, "closed": None, "ended": "by this probe"}
    raw = socket.create_connection((parts.hostname, parts.port or 443), timeout=TIMEOUT_SECONDS)
    with ssl.create_default_context().wrap_socket(raw, server_hostname=parts.hostname) as sock:
        sock.sendall(head.encode())
        answer = bytearray()
        while b"\r\n\r\n" not in answer:
            chunk = sock.recv(4096)
            if not chunk:
                return heard
            answer += chunk
        head, _, rest = bytes(answer).partition(b"\r\n\r\n")
        heard["status"] = int(head.split()[1])
        if heard["status"] != 101:
            return heard
        reader = Reader(sock, rest)
        end = time.time() + seconds
        try:
            while time.time() < end:
                sock.settimeout(max(0.1, end - time.time()))
                kind, payload = reader.frame()
                if kind == 9:
                    mask = os.urandom(4)
                    masked = bytes(byte ^ mask[index % 4] for index, byte in enumerate(payload))
                    sock.sendall(bytes([0x8A, 0x80 | len(payload)]) + mask + masked)
                if kind != 1:
                    continue
                text = payload.decode()
                heard["frames"] += 1
                heard["first"] = heard["first"] or text
                event = json.loads(text).get("data", {})
                if event.get("k", {}).get("x") is True:
                    heard["closed"] = text
                    if until_closed:
                        break
                elif not until_closed and heard["frames"] >= 3:
                    break
        except TimeoutError:
            pass
        except (Closed, OSError):
            heard["ended"] = "by the venue"
    return heard


def stream_url(route, name):
    return route + "stream?streams=" + urllib.parse.quote(name, safe="@_")


def record_line(environment, line, row):
    """What one line's REST host answered."""
    host = row["rest"]
    other = "inverse" if line == "linear" else "linear"
    listed = ask(host + PATHS[line]["instruments"])["body"]["symbols"]
    by_symbol = {entry["symbol"]: entry for entry in listed}
    status_of = lambda entry: entry.get("status") or entry.get("contractStatus")
    settling = [
        entry for entry in listed
        if entry["contractType"] == "PERPETUAL" and status_of(entry) == "SETTLING"
        and entry["deliveryDate"] < NO_DELIVERY_MS
    ]
    perpetuals = [entry for entry in listed if entry["contractType"] == "PERPETUAL"]
    read_ms = round(time.time() * 1000)
    out = {
        "host": host,
        "listing": {
            "count": len(listed),
            "read_ms": read_ms,
            "perpetuals": len(perpetuals),
            # A delisting is announced ahead and then carried out: no
            # perpetual trades on past the date its listing states.
            "trading_past_their_delivery": [
                entry["symbol"] for entry in perpetuals
                if status_of(entry) == "TRADING" and entry["deliveryDate"] < read_ms
            ],
            "holds_the_other_lines": [symbol for symbol in REFERENCE[other] if symbol in by_symbol],
            "symbols": {symbol: by_symbol[symbol] for symbol in REFERENCE[line]},
        },
        "klines": {},
    }
    for symbol in REFERENCE[line]:
        out["klines"][symbol] = ask(klines_url(host, line, symbol, "1m", W0, W0 + 2 * MINUTE_MS, 3))
    first = REFERENCE[line][0]
    rows = out["klines"][first]["body"]
    out["bounds"] = {
        "both_inclusive": ask(klines_url(host, line, first, "1m", rows[0][0], rows[2][0])),
        "a_start_and_a_limit": ask(klines_url(host, line, first, "1m", rows[0][0], None, 2)),
        "an_end_and_a_limit": ask(klines_url(host, line, first, "1m", None, rows[2][0], 2)),
    }
    year_2000 = 946_684_800_000
    out["windows"] = {
        "in_2000": ask(klines_url(host, line, first, "1m", year_2000, year_2000 + 10 * MINUTE_MS)),
        "ahead": ask(klines_url(host, line, first, "1m", NOW_MS + 400 * DAY_MS, NOW_MS + 401 * DAY_MS)),
        "from_2000_on": ask(klines_url(host, line, first, "1d", year_2000, W0, 3)),
        "of_300_days": ask(klines_url(host, line, first, "1d", W0 - 300 * DAY_MS, W0, 1000)),
    }
    out["grids"] = {
        interval: ask(klines_url(host, line, first, interval, W0, None, 2)) for interval in ("1h", "1d", "3d", "1w")
    }
    most = ask(klines_url(host, line, first, "1m", None, None, KLINE_MAX_LIMIT))
    most["body"] = {"rows": len(most["body"])}
    out["limits"] = {"the_most": most, "one_more": ask(klines_url(host, line, first, "1m", None, None, 1501))}
    out["refusals"] = {
        "an_unknown_symbol": ask(klines_url(host, line, "NOSUCHCONTRACT", "1m", None, None, 1)),
        "one_second": ask(klines_url(host, line, first, "1s", None, None, 1)),
    }
    theirs = REFERENCE[other][0]
    out["the_other_lines_symbol"] = ask(klines_url(host, line, theirs, "1m", W0, W0 + 2 * MINUTE_MS, 3))
    out["clock"] = ask(host + PATHS[line]["time"])
    if settling:
        gone = settling[0]
        at = gone["deliveryDate"]
        hour = 3_600_000
        out["delisted"] = {
            "listing": gone,
            "around_its_delivery": ask(klines_url(host, line, gone["symbol"], "1h", at - 3 * hour, None, 6)),
            "today": ask(klines_url(host, line, gone["symbol"], "1d", None, None, 1)),
        }
    return out


def record_streams(environment, line, row):
    """What one line's stream route brought, each stream on a thread, and
    then how the pages settled after several closes."""
    route = row["market_stream"]
    symbol = REFERENCE[line][0]
    other = "inverse" if line == "linear" else "linear"
    name = symbol.lower() + "@kline_1m"
    probes = {
        "kline": (stream_url(route, name), LISTEN_SECONDS, True),
        "the_other_lines_kline": (stream_url(route, REFERENCE[other][0].lower() + "@kline_1m"), 15, False),
        "an_unknown_name": (stream_url(route, "nosuchcontract@kline_1m"), 15, False),
        "mark_price": (stream_url(route, symbol.lower() + "@markPrice@1s"), 15, False),
    }
    if line == "linear":
        probes["on_the_public_route"] = (stream_url(row["public_stream"], name), 15, False)
    with concurrent.futures.ThreadPoolExecutor(len(probes)) as pool:
        heard = {key: pool.submit(listen, *probe) for key, probe in probes.items()}
        out = {key: future.result() for key, future in heard.items()}
    closed = out["kline"]["closed"]
    if closed:
        kline = json.loads(closed)["data"]["k"]
        watched = watch(row["rest"], line, symbol, kline["t"], WATCHED_MS)
        told = told_by(kline)
        agreed = [read["ms_after_close"] for read in watched["rows"] if read["row"] == told]
        out["kline"]["the_pages"] = {
            **watched,
            "held_the_streams_row_ms_after_close": agreed[0] if agreed else None,
            "ends_on_it": watched["rows"][-1]["row"] == told,
        }
    out["settling"] = []
    for _ in range(SAMPLED_CLOSES):
        now_ms = time.time() * 1000
        forming = int(now_ms // MINUTE_MS) * MINUTE_MS
        time.sleep(max(0.0, (forming + MINUTE_MS - now_ms) / 1000 + 0.2))
        out["settling"].append(watch(row["rest"], line, symbol, forming, WATCHED_MS))
    return out


def told_by(kline):
    """What a stream's candle says that a page's row says too."""
    return [kline[key] for key in ("t", "o", "h", "l", "c", "v", "T", "q", "n")]


def watch(host, line, symbol, open_ms, for_ms):
    """The pages' row of the one-minute candle that opened at `open_ms`,
    read again and again for `for_ms` after its close, over one connection:
    each row that differed from the one read before, with how long after
    the close it was read, and when a row other than the last one was last
    read. A read that fails is counted, and is no row."""
    url = klines_url(host, line, symbol, "1m", open_ms, open_ms, 1)
    parts = urllib.parse.urlsplit(url)
    closes_ms = open_ms + MINUTE_MS - 1
    reads, rows, failed = [], [], 0
    connection = None
    while time.time() * 1000 < closes_ms + for_ms:
        try:
            connection = connection or http.client.HTTPSConnection(parts.hostname, timeout=TIMEOUT_SECONDS)
            connection.request("GET", f"{parts.path}?{parts.query}", headers={"User-Agent": AGENT})
            response = connection.getresponse()
            body = json.loads(response.read()) if response.status == 200 else None
        except (OSError, http.client.HTTPException, ValueError):
            body, connection = None, None
        after_ms = round(time.time() * 1000 - closes_ms)
        if isinstance(body, list) and body:
            read = body[0][:9]
            reads.append((after_ms, read))
            if not rows or rows[-1]["row"] != read:
                rows.append({"ms_after_close": after_ms, "row": read})
        else:
            failed += 1
        time.sleep(0.5)
    if connection:
        connection.close()
    last = reads[-1][1] if reads else None
    differed = [after_ms for after_ms, read in reads if read != last]
    return {
        "url": url, "reads": len(reads), "failed_reads": failed, "rows": rows,
        "last_read_ms_after_close": reads[-1][0] if reads else None,
        "last_differed_ms_after_close": max(differed, default=0),
    }


def record():
    served = endpoints()
    out = {
        "format": 1,
        "recorded": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "note": (
            "What Binance's public futures hosts answered, unsigned and without an API key, to "
            "market_data_cases.py --record: each line's listing rows of the reference contracts, their candles, "
            "how a window, a limit and a refusal are answered, the other line's symbol asked of each host, a "
            "delisted contract's candles, what each line's market stream route brought, and how long after a "
            "close the pages took to hold a candle's last row."
        ),
        "lines": {},
    }
    keys = [(environment, line) for environment in ENVIRONMENTS for line in LINES]
    for environment, line in keys:
        out["lines"][f"{environment} {line}"] = record_line(environment, line, served[(environment, line)])
    # The streams of the four lines side by side: each takes minutes.
    with concurrent.futures.ThreadPoolExecutor(len(keys)) as pool:
        heard = {key: pool.submit(record_streams, *key, served[key]) for key in keys}
        for (environment, line), future in heard.items():
            out["lines"][f"{environment} {line}"]["streams"] = future.result()
    return out


# --- What the recording has to bear out ----------------------------------

def is_row(row):
    """Whether `row` is a klines row as both pages describe one."""
    return (
        isinstance(row, list) and len(row) == 12
        and all(type(row[index]) is int for index in (0, 6, 8))
        and all(isinstance(row[index], str) and DECIMAL.match(row[index]) for index in (1, 2, 3, 4, 5, 7, 9, 10))
    )


def check_record(recorded):
    """Everything the cases take for granted of the hosts. Returns what the
    recording contradicts."""
    wrong = []

    def hold(condition, what):
        if not condition:
            wrong.append(what)

    for key, entry in recorded["lines"].items():
        environment, line = key.split()
        other = "inverse" if line == "linear" else "linear"
        first = REFERENCE[line][0]
        hold(not entry["listing"]["holds_the_other_lines"], f"{key}: its listing holds the other line's contracts")
        hold(
            not entry["listing"]["trading_past_their_delivery"],
            f"{key}: a perpetual trades on past the delivery date its listing states",
        )
        hold(set(entry["listing"]["symbols"]) == set(REFERENCE[line]), f"{key}: a reference contract is not listed")
        for symbol, answer in entry["klines"].items():
            rows = answer["body"]
            hold(answer["status"] == 200 and len(rows) == 3 and all(map(is_row, rows)), f"{key} {symbol}: no three rows")
            hold([row[0] for row in rows] == [W0, W0 + MINUTE_MS, W0 + 2 * MINUTE_MS], f"{key} {symbol}: not oldest first")
            hold(all(row[6] == row[0] + MINUTE_MS - 1 for row in rows), f"{key} {symbol}: a close time is no bar's end")
            if line == "inverse":
                hold(all("." not in row[5] for row in rows), f"{key} {symbol}: a volume that is no count of contracts")
        rows = entry["klines"][first]["body"]
        bounds = entry["bounds"]
        hold(bounds["both_inclusive"]["body"] == rows, f"{key}: a window is not inclusive at both ends")
        hold(bounds["a_start_and_a_limit"]["body"] == rows[:2], f"{key}: a start and a limit give no first two")
        hold(bounds["an_end_and_a_limit"]["body"] == rows[1:], f"{key}: an end and a limit give no last two")
        windows = entry["windows"]
        hold(windows["in_2000"]["body"] == [], f"{key}: a window in 2000 holds candles")
        hold(windows["ahead"]["body"] == [], f"{key}: a window ahead holds candles")
        oldest = windows["from_2000_on"]["body"]
        hold(len(oldest) == 3 and oldest[0][0] > 946_684_800_000, f"{key}: a start before the first bar skips to none")
        if environment == "mainnet":
            # COIN-M's page allows 200 days: its hosts answered more that day.
            hold(len(windows["of_300_days"]["body"]) == 301, f"{key}: a window of 300 days is not answered whole")
        for interval, answer in entry["grids"].items():
            step = INTERVALS[interval]
            grid = answer["body"]
            hold(
                len(grid) == 2 and all(row[6] == row[0] + step - 1 for row in grid) and grid[1][0] - grid[0][0] == step,
                f"{key}: {interval} candles are no whole bars on one grid",
            )
        limits = entry["limits"]
        hold(limits["the_most"]["body"] == {"rows": KLINE_MAX_LIMIT}, f"{key}: {KLINE_MAX_LIMIT} rows are not served")
        hold(limits["one_more"]["body"].get("code") == -1130, f"{key}: a limit of 1501 is not refused")
        refusals = entry["refusals"]
        hold(refusals["an_unknown_symbol"]["body"].get("code") == -1121, f"{key}: an unknown symbol is not -1121")
        hold(refusals["one_second"]["body"].get("code") == -1120, f"{key}: 1s candles are not refused")
        theirs = recorded["lines"][f"{environment} {other}"]["klines"][REFERENCE[other][0]]["body"]
        hold(
            entry["the_other_lines_symbol"]["body"] == theirs,
            f"{key}: its host does not answer for the other line's contract as that line's does",
        )
        hold(type(entry["clock"]["body"].get("serverTime")) is int, f"{key}: no clock")
        if "delisted" in entry:
            gone = entry["delisted"]
            at = gone["listing"]["deliveryDate"]
            after = [row for row in gone["around_its_delivery"]["body"] if row[0] > at]
            hold(
                after and all(row[1] == row[2] == row[3] == row[4] and row[8] == 0 for row in after),
                f"{key}: a delisted contract's later candles are not flat and empty",
            )
            hold(len(gone["today"]["body"]) == 1, f"{key}: a delisted contract has no candle of today")
        streams = entry["streams"]
        kline = streams["kline"]
        hold(
            all(heard["ended"] == "by this probe" for name, heard in streams.items() if name != "settling"),
            f"{key}: the venue ended a stream that was being listened to, so the recording says nothing of it",
        )
        hold(kline["status"] == 101 and kline["closed"], f"{key}: its kline stream closed no candle")
        if kline["closed"]:
            frame = json.loads(kline["closed"])
            event = frame["data"]
            hold(frame["stream"] == first.lower() + "@kline_1m", f"{key}: a frame names another stream")
            hold(event["e"] == "kline" and event["s"] == first, f"{key}: a frame is no kline of the contract")
            hold("st" not in event, f"{key}: a kline event states its line")
            pages = kline["the_pages"]
            hold(pages["ends_on_it"], f"{key}: the pages do not come to hold the candle the stream closed")
            watches = [pages] + streams["settling"]
            # Each watch read the pages often, and for at least as long after
            # the close as the slowest of them may be seen to take below.
            hold(
                all(watched["reads"] >= 40 and watched["last_read_ms_after_close"] * 2 >= PAGES_SETTLE_MS
                    for watched in watches),
                f"{key}: the pages were not read often or long enough after a close to say when they settled",
            )
            slowest = max(watched["last_differed_ms_after_close"] for watched in watches)
            # A sync waits at least twice as long as the pages were seen to take.
            hold(
                slowest * 2 <= PAGES_SETTLE_MS,
                f"{key}: the pages still changed a candle {slowest} ms after its close, more than half of "
                f"{PAGES_SETTLE_MS}",
            )
        hold(streams["the_other_lines_kline"]["frames"] > 0, f"{key}: its route brings no kline of the other line")
        hold(streams["an_unknown_name"]["frames"] == 0, f"{key}: a stream nothing is called speaks")
        mark = streams["mark_price"]["first"]
        hold(
            mark and json.loads(mark)["data"].get("st") == SYMBOL_TYPE[line],
            f"{key}: a mark price is not marked as its line's",
        )
        if environment == "mainnet" and line == "linear":
            hold(streams["on_the_public_route"]["frames"] == 0, f"{key}: a kline stream speaks on the public route")
    mainnet = recorded["lines"]["mainnet linear"]
    hold("delisted" in mainnet, "mainnet linear: no delisted perpetual was listed")
    return wrong


# --- The model: what Binance answers -------------------------------------

def query(symbol, interval, start=None, end=None, limit=None):
    """A klines request's query, as it is encoded and in the order sent."""
    parts = [("symbol", urllib.parse.quote(symbol, safe="")), ("interval", interval)]
    for name, value in (("startTime", start), ("endTime", end), ("limit", limit)):
        if value is not None:
            parts.append((name, str(value)))
    return "&".join(f"{name}={value}" for name, value in parts)


def served(bars, start, end, limit):
    """What Binance answers a window with: the bars that open in it, oldest
    first, as many as the limit, or 500."""
    rows = [bar for bar in bars if (start is None or bar[0] >= start) and (end is None or bar[0] <= end)]
    return rows[: limit or KLINE_DEFAULT_LIMIT]


def bar(open_ms, step, price, volume, trades):
    """A made-up row of the shape the hosts gave: `price` the open, and the
    other prices set a little around it."""
    price = decimal.Decimal(price)
    tick = decimal.Decimal(1).scaleb(price.as_tuple().exponent)
    high, low, close = price + 3 * tick, price - 2 * tick, price + tick
    return [
        open_ms, str(price), str(high), str(low), str(close), volume, open_ms + step - 1,
        "1.00000000", trades, "0", "0.00000000", "0",
    ]


def asked(line, path, query_text, answer, status=200):
    return {
        "host": "rest", "method": "GET", "path": "/" + PATHS[line][path], "query": query_text,
        "status": status, "answer": answer,
    }


def candle(row):
    """A candle in the stored form: the row's times, prices, volume and
    count of trades, each decimal as its text."""
    return {
        "open_time_ms": row[0], "close_time_ms": row[6], "open": row[1], "high": row[2], "low": row[3],
        "close": row[4], "volume": row[5], "trades": row[8],
    }


# --- The model: what the listing says of a contract ----------------------

def describe(line, entry):
    """What a listing row says of a contract's candles, or the kind of
    refusal it earns: its units, and where its history ends, which is the
    delisting it states, whatever it says of the status."""
    kind = entry["contractType"]
    if kind == "TRADIFI_PERPETUAL" or kind != "PERPETUAL":
        return None, "invalid_request"
    if line == "linear" and entry["marginAsset"] != "USDT":
        return None, "invalid_request"
    stated = entry["deliveryDate"] if entry["deliveryDate"] < NO_DELIVERY_MS else None
    volume = entry["baseAsset"] if line == "linear" else f"contracts of {entry['contractSize']} {entry['quoteAsset']}"
    return {
        "instrument": f"binance_{line} {entry['symbol']}",
        "settle": entry["marginAsset"],
        "price_unit": entry["quoteAsset"],
        "volume_unit": volume,
        "candles_end_ms": stated,
    }, None


def resolve(line, listing, symbol):
    """The requests a line's market data sends to find `symbol`, and what
    it finds: a description, or an error's kind."""
    request = asked(line, "instruments", "", {"symbols": listing})
    found = [entry for entry in listing if entry["symbol"] == symbol.strip().upper()]
    if not found:
        return [request], None, "unknown_symbol"
    described, error = describe(line, found[0])
    return [request], described, error


# --- The model: one page, and a walk over a window -----------------------

def read_page(rows, step, start, end, limit):
    """The candles of an answer, or `None` where it is no page: every row a
    whole bar, ascending and unique on one grid, inside the window, and no
    more of them than were asked for."""
    if not isinstance(rows, list) or not all(map(is_row, rows)):
        return None
    if limit is not None and len(rows) > limit:
        return None
    previous = None
    for row in rows:
        if row[6] != row[0] + step - 1:
            return None
        if previous is not None and (row[0] <= previous or (row[0] - previous) % step):
            return None
        if (start is not None and row[0] < start) or (end is not None and row[0] > end):
            return None
        previous = row[0]
    return [candle(row) for row in rows]


def fetch(line, described, symbol, interval, start, end, limit, answers):
    """One page of a contract the line lists: the requests it sends, and its
    candles or its error's kind. `answers` gives Binance's answer to a
    window: a list of rows, or a status and a body."""
    step = INTERVALS[interval]
    ends = described["candles_end_ms"]
    if ends is not None:
        if start is not None and start > ends - 1:
            return [], [], None
        end = ends - 1 if end is None else min(end, ends - 1)
    if step is None:
        return [], None, "invalid_request"
    limit = None if limit is None else min(limit, KLINE_MAX_LIMIT)
    sent = []
    walks = line == "inverse" and start is not None and end is not None
    span = INVERSE_WINDOW_DAYS * DAY_MS
    if walks:
        start = max(start, 0)
    while True:
        until = min(end, start + span - 1) if walks else end
        answer = answers(start, until, limit)
        status, body = answer if isinstance(answer, tuple) else (200, answer)
        sent.append(asked(line, "klines", query(symbol, interval, start, until, limit), body, status))
        if status != 200:
            return sent, None, refusal(line, body)
        page = read_page(body, step, start, until, limit)
        if page is None:
            return sent, None, "invalid_response"
        if page or not walks or until >= end or until >= NOW_MS:
            return sent, page, None
        start = until + 1


def refusal(line, body):
    """What the other oracle says a refusal's code means on this line."""
    codes = load(ERRORS)["codes"][line]
    kinds = {row[0]: row[3] for row in codes}
    return kinds[body["code"]]


def walk(line, described, symbol, interval, start, end, page, answers):
    """A window walked a page at a time, each page from one bar after the
    last candle of the one before, until a page is empty or the window is
    walked."""
    step = INTERVALS[interval]
    sent, candles = [], []
    page = min(page, KLINE_MAX_LIMIT)
    following = start
    while following is not None and following <= end:
        requests, got, error = fetch(line, described, symbol, interval, following, end, page, answers)
        sent += requests
        if error:
            return sent, candles, error
        if not got:
            break
        candles += got
        asked_from, following = following, got[-1]["open_time_ms"] + step
        if following <= asked_from:
            break
    return sent, candles, None


# --- The model: one connection of a kline stream --------------------------

def frame(symbol, interval, row, closed=True, stream=None, event="kline", extra=None):
    """A frame of the combined stream as the hosts sent one, its candle the
    row's: forming, or closed."""
    kline = {
        "t": row[0], "T": row[6], "s": symbol, "i": interval, "f": 100, "L": 100 + row[8],
        "o": row[1], "c": row[4], "h": row[2], "l": row[3], "v": row[5], "n": row[8], "x": closed,
        "q": row[7], "V": row[9], "Q": row[10], "B": "0",
    }
    data = {"e": event, "E": row[6] + 6, "s": symbol}
    data.update(extra or {})
    data["k"] = kline
    name = stream or f"{symbol.lower()}@kline_{interval}"
    return json.dumps({"stream": name, "data": data}, separators=(",", ":"), ensure_ascii=False)


def stream_path(line, served_at, symbol, interval):
    """The path and query a connection asks its route for."""
    route = urllib.parse.urlsplit(served_at["market_stream"]).path
    name = urllib.parse.quote(f"{symbol.lower()}@kline_{interval}", safe="@_")
    return f"{route}stream?streams={name}"


def hear(line, symbol, interval, text, ends):
    """What one frame is to the stream of `symbol`'s `interval` candles: a
    closed candle, nothing, or an error's kind."""
    name = f"{symbol.lower()}@kline_{interval}"
    try:
        whole = json.loads(text)
        event = whole["data"]
        kind = event["e"]
        if not isinstance(whole["stream"], str) or not isinstance(kind, str):
            return None, "invalid_response"
    except (ValueError, KeyError, TypeError):
        return None, "invalid_response"
    if whole["stream"] != name or kind != "kline":
        return None, None
    try:
        kline = event["k"]
        named = (event["s"], kline["i"], kline["x"])
        times = (kline["t"], kline["T"], kline["n"])
        amounts = [kline[key] for key in ("o", "h", "l", "c", "v")]
    except (KeyError, TypeError):
        return None, "invalid_response"
    whole_numbers = all(type(value) is int for value in times) and times[2] >= 0
    texts = all(isinstance(value, str) for value in named[:2] + tuple(amounts))
    if not whole_numbers or not texts or type(named[2]) is not bool:
        return None, "invalid_response"
    if named[0] != symbol or named[1] != interval:
        return None, "invalid_response"
    if "st" in event and (type(event["st"]) is not int or event["st"] != SYMBOL_TYPE[line]):
        return None, "invalid_response"
    if not named[2]:
        return None, None
    if not all(DECIMAL.match(amount) for amount in amounts):
        return None, "invalid_response"
    if times[1] != times[0] + INTERVALS[interval] - 1 or times[1] > NOW_MS + STREAM_AHEAD_MS:
        return None, "invalid_response"
    if ends is not None and times[0] >= ends:
        return None, None
    return {
        "open_time_ms": times[0], "close_time_ms": times[1], "open": amounts[0], "high": amounts[1],
        "low": amounts[2], "close": amounts[3], "volume": amounts[4], "trades": times[2],
    }, None


def listened(line, symbol, interval, frames, then, ends):
    """What reading a connection to its end comes to, a read at a time."""
    reads = []
    for text in frames:
        got, error = hear(line, symbol, interval, text, ends)
        if error:
            return reads + [{"error": error}]
        if got:
            reads.append({"candle": got})
    return reads + [{"ended": True} if then == "closes" else {"error": "transport"}]


# --- The model: a sync into a store --------------------------------------

class Sync:
    """Data sync over a line's market data: a pass over the pages, then, for
    one that follows a stream, each connection in turn. `history` is every
    bar the contract ever closed, and `known` the open time of the newest
    the pages hold at this point of the script. `spoil` names one klines
    request of the case, counted from 0, whose answer comes out of order."""

    def __init__(self, line, served_at, described, symbol, interval, history, stored, spoil=None):
        self.line, self.served_at, self.described = line, served_at, described
        self.symbol, self.interval, self.step = symbol, interval, INTERVALS[interval]
        self.history, self.stored, self.spoil = history, stored, spoil
        self.steps = []
        self.known = None
        self.requests = 0
        # How many windows the store had packed when the sync last packed.
        self.packed = 0

    def answers(self, start, end, limit):
        rows = served([row for row in self.history if row[0] <= self.known], start, end, limit)
        self.requests += 1
        if self.spoil == self.requests - 1:
            rows = list(reversed(rows))
        return rows

    def pages(self, start, end, limit):
        """A walk of the pages into the store: its error's kind, if any."""
        sent, candles, error = walk(
            self.line, self.described, self.symbol, self.interval, start, end, limit, self.answers
        )
        self.steps += [{"rest": request} for request in sent]
        self.take(candles, packs=error is None)
        return error

    def take(self, candles, packs=True):
        """Stores `candles`, the first of which is the first this run wrote
        where it wrote none before, and moves the next start past the
        newest candle stored. The windows they closed are packed unless the
        iteration failed: what its pages stored before it did stays, and is
        packed by the next that ends."""
        for got in candles:
            self.stored[got["open_time_ms"]] = got
        if self.first is None and candles:
            self.first = candles[0]["open_time_ms"]
        if self.stored:
            self.following = max(self.following, max(self.stored) + self.step)
        if packs:
            self.packed = packed(self.stored, self.step)

    def run(self, config, known, connections):
        """One run of `config`, the pages holding the bars through `known`
        as it starts: what it wrote first and holds last, or its error."""
        self.known = known
        self.following = config["start_ms"]
        self.first = None
        end, limit = config["end_ms"], config["limit"]

        def summary(error=None):
            if error:
                return {"error": error}
            return {
                "first_synced_open_time_ms": self.first,
                "last_open_time_ms": max(self.stored) if self.stored else None,
            }

        def passed():
            return self.pages(self.following, end, limit) if self.following <= end else None

        error = passed()
        if error or config["transport"] == "rest" or self.following > end:
            return summary(error)
        catch_up = False
        for connection in connections:
            self.known = max(self.known, connection["pages_hold_through_ms"])
            if catch_up:
                error = passed()
                if error or self.following > end:
                    return summary(error)
            self.steps.append({"stream": {
                "asked": stream_path(self.line, self.served_at, self.symbol, self.interval),
                "frames": connection["frames"],
                "then": connection["then"],
            }})
            error = passed()
            if error or self.following > end:
                return summary(error)
            for text in connection["frames"]:
                got, error = hear(self.line, self.symbol, self.interval, text, self.described["candles_end_ms"])
                if error:
                    return summary(error)
                if not got:
                    continue
                opened = got["open_time_ms"]
                # It closed, so the pages hold every bar through it.
                self.known = max(self.known, opened)
                if opened < self.following:
                    continue
                if opened > self.following:
                    error = self.pages(self.following, min(end, opened - 1), limit)
                    if error or self.following > end:
                        return summary(error)
                if opened > end:
                    return summary()
                self.take([got])
                if self.following > end:
                    return summary()
            catch_up = True
        fail("a sync case's script ran out of connections")


def gaps(stored, step):
    """What validation says of a stored series: each gap, as the open time
    that was due and the one that came."""
    opens = sorted(stored)
    return [[before + step, after] for before, after in zip(opens, opens[1:]) if after != before + step]


def packed(stored, step):
    """How many windows of 1,440 bars a store has closed: every one before
    the window of its newest candle that holds a candle."""
    span = 1_440 * step
    windows = sorted({opened - opened % span for opened in stored})
    return len(windows[:-1])


# --- The cases ------------------------------------------------------------

def cases(recorded):
    served_at = endpoints()
    out = []

    def of(environment, line):
        return recorded["lines"][f"{environment} {line}"]

    def listing(environment, line, *more):
        return list(of(environment, line)["listing"]["symbols"].values()) + list(more)

    def changed(environment, line, contract, **fields):
        """A listing row of `contract`, some of its fields changed."""
        entry = copy.deepcopy(of(environment, line)["listing"]["symbols"][contract])
        entry.update(fields)
        return entry

    def rows_of(environment, line, symbol):
        return of(environment, line)["klines"][symbol]["body"]

    def add(name, environment, line, call, venue, **rest):
        out.append({"name": name, "environment": environment, "line": line, "call": call, "venue": venue, **rest})

    # What a line's listing says of a contract's candles.
    for environment in ENVIRONMENTS:
        for line in LINES:
            for symbol in REFERENCE[line]:
                sent, described, error = resolve(line, listing(environment, line), symbol)
                add(f"{environment} {line}: {symbol}'s candles are measured as its listing says", environment, line,
                    "instrument", sent, symbol=symbol, expected={"ok": described})
    other_line_symbols = {"linear": "BTCUSD_PERP", "inverse": "BTCUSDT"}
    for line in LINES:
        theirs = other_line_symbols[line]
        sent, _, error = resolve(line, listing("mainnet", line), theirs)
        add(f"mainnet {line}: the other line's {theirs} is no contract of this line, whatever its host answers",
            "mainnet", line, "instrument", sent, symbol=theirs, expected={"error": error})
    variants = [
        ("a dated contract", {"symbol": "BTCUSDT_270326", "contractType": "CURRENT_QUARTER", "deliveryDate": 1_806_048_000_000}),
        ("a tradfi perpetual", {"symbol": "TSLAUSDT", "contractType": "TRADIFI_PERPETUAL", "baseAsset": "TSLA"}),
        ("a perpetual margined in usdc", {"symbol": "BTCUSDC", "marginAsset": "USDC", "quoteAsset": "USDC"}),
    ]
    for what, fields in variants:
        entry = changed("mainnet", "linear", "BTCUSDT", **fields)
        sent, _, error = resolve("linear", listing("mainnet", "linear", entry), entry["symbol"])
        add(f"mainnet linear: {what} is outside the universe whose candles are read", "mainnet", "linear",
            "instrument", sent, symbol=entry["symbol"], expected={"error": error})
    delisted_at = W0 + 2 * MINUTE_MS
    settled = changed("mainnet", "linear", "ETHUSDT", symbol="OMGUSDT", baseAsset="OMG", status="SETTLING",
                      deliveryDate=delisted_at)
    announced = changed("mainnet", "linear", "ETHUSDT", symbol="MKRUSDT", baseAsset="MKR",
                        deliveryDate=NOW_MS + DAY_MS)
    put_off = changed("mainnet", "linear", "ETHUSDT", symbol="WAVESUSDT", baseAsset="WAVES",
                      deliveryDate=NOW_MS - DAY_MS)
    for what, entry in [
        ("a delisted perpetual's history ends at its delisting", settled),
        ("a delisting announced ahead ends the history of a contract that still trades", announced),
        ("a delisting whose time has passed ends the history of a contract the listing still calls trading", put_off),
    ]:
        sent, described, _ = resolve("linear", listing("mainnet", "linear", entry), entry["symbol"])
        add(f"mainnet linear: {what}", "mainnet", "linear", "instrument", sent, symbol=entry["symbol"],
            expected={"ok": described})

    # One page of a contract's candles.
    def page_case(name, environment, line, symbol, interval, start, end, limit, bars, more=(), answers=None):
        entries = listing(environment, line, *more)
        sent, described, error = resolve(line, entries, symbol)
        request = {"symbol": symbol, "interval": interval, "start_ms": start, "end_ms": end, "limit": limit}
        if error is None:
            window = answers or (lambda start, end, limit: served(bars, start, end, limit))
            requests, page, error = fetch(line, described, symbol.strip().upper(), interval, start, end, limit, window)
            sent += requests
        expected = {"error": error} if error else {"ok": page}
        add(name, environment, line, "klines", sent, request=request, expected=expected)

    for environment in ENVIRONMENTS:
        for line in LINES:
            for symbol in REFERENCE[line]:
                rows = rows_of(environment, line, symbol)
                page_case(f"{environment} {line}: {symbol}'s recorded candles are read digit for digit",
                          environment, line, symbol, "1m", W0, W0 + 2 * MINUTE_MS, 3, rows)
    btc = rows_of("mainnet", "linear", "BTCUSDT")
    coin = rows_of("mainnet", "inverse", "BTCUSD_PERP")
    page_case("mainnet linear: a symbol is asked for in capitals, whatever case it was given in",
              "mainnet", "linear", " btcusdt ", "1m", W0, W0 + MINUTE_MS, 2, btc)
    page_case("mainnet linear: both ends of a window are inclusive on open time",
              "mainnet", "linear", "BTCUSDT", "1m", W0 + MINUTE_MS, W0 + 2 * MINUTE_MS, None, btc)
    page_case("mainnet linear: a window that holds no bar is an empty page",
              "mainnet", "linear", "BTCUSDT", "1m", W0 + 10 * MINUTE_MS, W0 + 20 * MINUTE_MS, 1000, btc)
    page_case("mainnet linear: a limit above what binance serves is capped, never sent",
              "mainnet", "linear", "BTCUSDT", "1m", W0, None, 65_535, btc)
    page_case("mainnet linear: a request without a window is sent without one",
              "mainnet", "linear", "BTCUSDT", "1m", None, None, None, btc)
    page_case("mainnet linear: one-second candles are refused before any is asked for",
              "mainnet", "linear", "BTCUSDT", "1s", W0, W0 + SECOND_MS, 2, btc)
    page_case("mainnet inverse: the other line's contract is refused before a candle is asked for",
              "mainnet", "inverse", "BTCUSDT", "1m", W0, W0 + MINUTE_MS, 2, btc)
    page_case("mainnet linear: a contract the listing does not hold is refused, though binance still serves its candles",
              "mainnet", "linear", "SRMUSDT", "1d", W0, W0 + DAY_MS, 2, btc)

    # Interval edges: a week opens on a Monday, and the newest bar may be forming.
    monday = 1_796_601_600_000
    weeks = [bar(monday + index * INTERVALS["1w"], INTERVALS["1w"], "90320.50", "296847.166", 6_767_987) for index in range(2)]
    page_case("mainnet linear: weekly candles are whole bars from one monday to the next",
              "mainnet", "linear", "BTCUSDT", "1w", W0, monday + 2 * INTERVALS["1w"], 5, weeks)
    forming = [bar(NOW_MS - MINUTE_MS, MINUTE_MS, "48496.20", "75.617", 1_758), bar(NOW_MS, MINUTE_MS, "48451.60", "3.065", 75)]
    page_case("mainnet linear: the newest candle may still be forming, and keeps its whole bar's close time",
              "mainnet", "linear", "BTCUSDT", "1m", NOW_MS - MINUTE_MS, NOW_MS + MINUTE_MS, 1000, forming)

    # A page that is not what Binance says of one.
    def broken(change):
        rows = copy.deepcopy(btc)
        change(rows)
        return lambda start, end, limit: rows

    def swap(rows):
        rows[0], rows[1] = rows[1], rows[0]

    def twice(rows):
        rows.insert(1, copy.deepcopy(rows[1]))

    def off_the_grid(rows):
        rows[2][0] += 1
        rows[2][6] += 1

    def before_the_window(rows):
        rows[0][0], rows[0][6] = W0 - MINUTE_MS, W0 - 1

    def short_bar(rows):
        rows[2][6] -= 1

    def float_price(rows):
        rows[0][1] = float(rows[0][1])

    def eleven(rows):
        rows[0].pop()

    def exponent(rows):
        rows[1][5] = "1e3"

    for what, change in [
        ("out of order", swap),
        ("with a bar twice", twice),
        ("with a bar off the grid", off_the_grid),
        ("with a bar before the window", before_the_window),
        ("with a bar that is no whole minute", short_bar),
        ("with a price that is a number", float_price),
        ("with a row of eleven", eleven),
        ("with an exponent in a volume", exponent),
    ]:
        page_case(f"mainnet linear: a page {what} cannot be read", "mainnet", "linear", "BTCUSDT", "1m",
                  W0, W0 + 2 * MINUTE_MS, None, btc, answers=broken(change))
    page_case("mainnet linear: more candles than were asked for are no page", "mainnet", "linear", "BTCUSDT", "1m",
              W0, W0 + 2 * MINUTE_MS, 2, btc, answers=lambda start, end, limit: btc)
    gone = (400, {"code": -1121, "msg": "Invalid symbol."})
    page_case("mainnet linear: a contract binance refuses after listing it is an unknown symbol, never an empty page",
              "mainnet", "linear", "BTCUSDT", "1m", W0, W0 + MINUTE_MS, 2, btc, answers=lambda start, end, limit: gone)

    # COIN-M's window of 200 days.
    span = INVERSE_WINDOW_DAYS * DAY_MS
    listed_at = W0 - 450 * DAY_MS
    days = [bar(listed_at + index * DAY_MS, DAY_MS, "90338.0", str(115_101 + index), 1_249 + index) for index in range(460)]
    page_case("mainnet inverse: a window longer than 200 days is asked for 200 days at a time, up to its first bar",
              "mainnet", "inverse", "BTCUSD_PERP", "1d", listed_at - 500 * DAY_MS, W0, 3, days)
    page_case("mainnet inverse: a window of 200 days and no bar is asked for once, and is empty",
              "mainnet", "inverse", "BTCUSD_PERP", "1d", listed_at - span, listed_at - 1, 3, days)
    page_case("mainnet inverse: a window with no bar anywhere is empty once every part was asked for",
              "mainnet", "inverse", "BTCUSD_PERP", "1d", listed_at - 3 * span, listed_at - 1, 3, days)
    page_case("mainnet linear: a long window is asked for whole, and skips to the first bar",
              "mainnet", "linear", "BTCUSDT", "1d", listed_at - 500 * DAY_MS, W0, 3, days)
    page_case("mainnet inverse: a window that reaches past the clock is asked for up to the part that holds now",
              "mainnet", "inverse", "BTCUSD_PERP", "1d", NOW_MS - 100 * DAY_MS, NOW_MS + 1000 * DAY_MS, 3, [])
    page_case("mainnet inverse: a start without an end is sent as it is",
              "mainnet", "inverse", "BTCUSD_PERP", "1m", W0, None, 2, coin)

    # A contract whose history ends.
    flat = [bar(delisted_at + index * MINUTE_MS, MINUTE_MS, "0.2910", "0", 0) for index in range(4)]
    for row in flat:
        row[2] = row[3] = row[4] = row[1]
    traded = [bar(W0 + index * MINUTE_MS, MINUTE_MS, "0.2903", "524859.1", 1_226 + index) for index in range(2)]
    omg = traded + flat
    page_case("mainnet linear: a delisted contract's window is asked for up to its delisting, and nothing after",
              "mainnet", "linear", "OMGUSDT", "1m", W0, W0 + 10 * MINUTE_MS, 1000, omg, more=[settled])
    page_case("mainnet linear: a window that starts at a contract's delisting is empty, and nothing is asked for",
              "mainnet", "linear", "OMGUSDT", "1m", delisted_at, delisted_at + MINUTE_MS, 1000, omg, more=[settled])
    page_case("mainnet linear: a delisted contract's window without an end is given its delisting for one",
              "mainnet", "linear", "OMGUSDT", "1m", W0, None, 1000, omg, more=[settled])

    # A window walked a page at a time.
    def walk_case(name, environment, line, symbol, interval, start, end, page, bars, more=()):
        entries = listing(environment, line, *more)
        sent, described, _ = resolve(line, entries, symbol)
        window = lambda start, end, limit: served(bars, start, end, limit)
        requests, candles, error = walk(line, described, symbol, interval, start, end, page, window)
        add(name, environment, line, "walk", sent + requests,
            window={"symbol": symbol, "interval": interval, "start_ms": start, "end_ms": end, "page": page},
            expected={"error": error} if error else {"ok": candles})

    minutes = [bar(W0 + index * MINUTE_MS, MINUTE_MS, "90338.0", str(7_000 + index), 500 + index) for index in range(12)]
    holed = minutes[:4] + minutes[7:]
    walk_case("mainnet inverse: a window is walked from one bar after each page's last candle, each candle once",
              "mainnet", "inverse", "BTCUSD_PERP", "1m", W0, W0 + 11 * MINUTE_MS, 5, minutes)
    walk_case("mainnet inverse: a window that overlaps the one before is walked to the same candles",
              "mainnet", "inverse", "BTCUSD_PERP", "1m", W0 + 3 * MINUTE_MS, W0 + 8 * MINUTE_MS, 4, minutes)
    walk_case("mainnet inverse: a gap in a contract's history is walked across, and no candle is made up for it",
              "mainnet", "inverse", "BTCUSD_PERP", "1m", W0, W0 + 11 * MINUTE_MS, 3, holed)
    walk_case("mainnet inverse: a walk that ends on a full page asks once more, and stops on the empty one",
              "mainnet", "inverse", "BTCUSD_PERP", "1m", W0, W0 + 20 * MINUTE_MS, 6, minutes)
    walk_case("mainnet linear: a walk across a delisting ends with the contract's history",
              "mainnet", "linear", "OMGUSDT", "1m", W0, W0 + 10 * MINUTE_MS, 1, omg, more=[settled])

    # One connection of a kline stream.
    def stream_case(name, environment, line, symbol, interval, frames, then, more=()):
        entries = listing(environment, line, *more)
        sent, described, error = resolve(line, entries, symbol)
        case = {"symbol": symbol, "interval": interval}
        if error or INTERVALS[interval] is None:
            add(name, environment, line, "stream", sent, **case, connection=None,
                expected={"error": error or "invalid_request"})
            return
        connection = {
            "asked": stream_path(line, served_at[(environment, line)], symbol, interval),
            "frames": frames, "then": then,
        }
        reads = listened(line, symbol, interval, frames, then, described["candles_end_ms"])
        add(name, environment, line, "stream", sent, **case, connection=connection, expected={"reads": reads})

    for environment in ENVIRONMENTS:
        for line in LINES:
            symbol = REFERENCE[line][0]
            heard = of(environment, line)["streams"]["kline"]
            stream_case(f"{environment} {line}: the frames {symbol}'s stream sent are a forming candle and a closed one",
                        environment, line, symbol, "1m", [heard["first"], heard["closed"]], "closes")
    f = lambda row, **more: frame("BTCUSD_PERP", "1m", row, **more)
    stream_case("mainnet inverse: only the candles that closed are handed on, in the order they came, one of them twice",
                "mainnet", "inverse", "BTCUSD_PERP", "1m",
                [f(minutes[0], closed=False), f(minutes[0]), f(minutes[1], closed=False), f(minutes[1]), f(minutes[1]),
                 f(minutes[0]), f(minutes[3])], "closes")
    stream_case("mainnet inverse: a connection that breaks off fails after the candles it brought",
                "mainnet", "inverse", "BTCUSD_PERP", "1m", [f(minutes[0])], "drops")
    mark = json.loads(of("mainnet", "inverse")["streams"]["mark_price"]["first"])
    others = [
        frame("BTCUSD_PERP", "1m", minutes[0], event="markPrice_kline"),
        frame("BTCUSD_PERP", "1m", minutes[0], event="indexPrice_kline"),
        frame("BTCUSD_PERP", "1m", minutes[0], event="continuous_kline"),
        frame("BTCUSDT", "1m", btc[0], stream="btcusdt@kline_1m"),
        json.dumps(mark, separators=(",", ":")),
        f(minutes[2]),
    ]
    stream_case("mainnet inverse: a mark price's, an index's and another stream's events are never a candle of trades",
                "mainnet", "inverse", "BTCUSD_PERP", "1m", others, "closes")
    stream_case("mainnet inverse: a candle marked as its own line's is read",
                "mainnet", "inverse", "BTCUSD_PERP", "1m", [f(minutes[0], extra={"st": 2})], "closes")
    stream_case("mainnet inverse: a candle marked as the other line's is refused",
                "mainnet", "inverse", "BTCUSD_PERP", "1m", [f(minutes[0]), f(minutes[1], extra={"st": 1})], "closes")
    stream_case("mainnet inverse: a candle of another contract on the stream asked for is refused",
                "mainnet", "inverse", "BTCUSD_PERP", "1m",
                [frame("ETHUSD_PERP", "1m", minutes[0], stream="btcusd_perp@kline_1m")], "closes")
    stream_case("mainnet inverse: a candle of another interval on the stream asked for is refused",
                "mainnet", "inverse", "BTCUSD_PERP", "1m",
                [frame("BTCUSD_PERP", "5m", minutes[0], stream="btcusd_perp@kline_1m")], "closes")
    short = copy.deepcopy(minutes[1])
    short[6] -= 1
    stream_case("mainnet inverse: a closed candle that is no whole bar is refused",
                "mainnet", "inverse", "BTCUSD_PERP", "1m", [f(minutes[0]), f(short)], "closes")
    ahead = bar(NOW_MS + 60 * MINUTE_MS, MINUTE_MS, "90338.0", "7000", 500)
    stream_case("mainnet inverse: a closed candle from an hour ahead of the clock is refused",
                "mainnet", "inverse", "BTCUSD_PERP", "1m", [f(minutes[0]), f(ahead)], "closes")
    stream_case("mainnet inverse: a frame that is no json is an answer that cannot be read",
                "mainnet", "inverse", "BTCUSD_PERP", "1m", [f(minutes[0]), "{\"stream\":"], "closes")
    stream_case("mainnet linear: the other line's contract has no stream on this line, though its route would bring it",
                "mainnet", "linear", "BTCUSD_PERP", "1m", [], "closes")
    stream_case("mainnet linear: one-second candles are refused before a connection is opened",
                "mainnet", "linear", "BTCUSDT", "1s", [], "closes")
    g = lambda row, **more: frame("OMGUSDT", "1m", row, **more)
    stream_case("mainnet linear: a delisted contract's stream brings nothing that opens from its delisting on",
                "mainnet", "linear", "OMGUSDT", "1m", [g(omg[1]), g(omg[2]), g(omg[3])], "closes", more=[settled])

    # A sync into a store, on the demo, which a stand-in on this machine plays.
    def sync_case(name, line, symbol, interval, history, runs, more=(), beside=None, spoil=None):
        environment = "demo"
        entries = listing(environment, line, *more)
        sent, described, _ = resolve(line, entries, symbol)
        stored = {}
        sync = Sync(line, served_at[(environment, line)], described, symbol, interval, history, stored, spoil)
        told = []
        for index, run in enumerate(runs):
            sync.steps = [{"rest": request} for request in sent] if index == 0 else []
            summary = sync.run(run["config"], run["pages_hold_through_ms"], run.get("connections", []))
            told.append({"config": run["config"], "steps": sync.steps, "expected": summary})
        step = INTERVALS[interval]
        out.append({
            "name": name, "environment": environment, "line": line, "call": "sync", "symbol": symbol,
            "interval": interval, "describes": described, "runs": told, "beside": beside,
            "expected": {
                "stored": [stored[opened] for opened in sorted(stored)],
                "gaps": gaps(stored, step),
                "segments": sync.packed,
            },
        })

    def config(start, end, limit, transport="rest"):
        return {"start_ms": start, "end_ms": end, "limit": limit, "transport": transport}

    night = W0 - 4 * MINUTE_MS
    def minutes_of(price, first_volume, scale):
        return [bar(night + index * MINUTE_MS, MINUTE_MS, price, scale(first_volume + index), 900 + index)
                for index in range(12)]

    whole = lambda count: str(count)
    usdm = minutes_of("90338.10", 393, lambda count: f"{count}.365")
    btc_contracts = minutes_of("90338.0", 115_101, whole)
    eth_contracts = minutes_of("2998.41", 30_117, whole)
    last = night + 11 * MINUTE_MS

    spot_beside = {
        "exchange": "binance_spot", "symbol": "BTCUSDT",
        "candles": [candle(bar(night + index * MINUTE_MS, MINUTE_MS, "90299.99", "1.00000000", 7)) for index in range(3)],
    }
    sync_case("demo linear: a window is stored a page at a time across a midnight, each candle once, beside spot's of the same name",
              "linear", "BTCUSDT", "1m", usdm,
              [{"config": config(night, last, 5), "pages_hold_through_ms": last}], beside=spot_beside)
    sync_case("demo linear: a sync over a window that overlaps the one before stores nothing twice",
              "linear", "BTCUSDT", "1m", usdm,
              [{"config": config(night, night + 6 * MINUTE_MS, 4), "pages_hold_through_ms": last},
               {"config": config(night + 3 * MINUTE_MS, last, 4), "pages_hold_through_ms": last},
               {"config": config(night, last, 1000), "pages_hold_through_ms": last}])
    sync_case("demo linear: a gap in the history is stored as a gap, and validation says where",
              "linear", "BTCUSDT", "1m", usdm[:3] + usdm[6:],
              [{"config": config(night, last, 4), "pages_hold_through_ms": last}])
    sync_case("demo inverse: a contract of 100 usd is stored in contracts, as binance counts it",
              "inverse", "BTCUSD_PERP", "1m", btc_contracts,
              [{"config": config(night - 450 * DAY_MS, last, 1000), "pages_hold_through_ms": last}])
    sync_case("demo inverse: a contract of 10 usd is stored in contracts of its own, beside the other's",
              "inverse", "ETHUSD_PERP", "1m", eth_contracts,
              [{"config": config(night, last, 1000), "pages_hold_through_ms": last}],
              beside={"exchange": "binance_inverse", "symbol": "BTCUSD_PERP",
                      "candles": [candle(row) for row in btc_contracts[:3]]})
    demo_settled = changed("demo", "linear", "ETHUSDT", symbol="OMGUSDT", baseAsset="OMG", status="SETTLING",
                           deliveryDate=night + 5 * MINUTE_MS)
    flat_after = copy.deepcopy(usdm)
    for row in flat_after[5:]:
        row[2] = row[3] = row[4] = row[1]
        row[5], row[8] = "0", 0
    sync_case("demo linear: a delisted contract is stored up to its delisting, and none of the flat bars after",
              "linear", "OMGUSDT", "1m", flat_after,
              [{"config": config(night, last, 3), "pages_hold_through_ms": last}], more=[demo_settled])

    sync_case("demo linear: a page out of order ends the sync, and nothing of it is stored",
              "linear", "BTCUSDT", "1m", usdm,
              [{"config": config(night, last, 5), "pages_hold_through_ms": last}], spoil=1)

    def frames_of(symbol, rows, plan):
        """Frames by a plan: `(index, closed)` pairs into `rows`."""
        return [frame(symbol, "1m", rows[index], closed=closed) for index, closed in plan]

    ws = lambda start, end, limit: config(start, end, limit, "ws")
    sync_case("demo linear: a stream is followed from where the pages end, a skipped candle is filled from the pages, "
              "and one that comes again or late is passed over",
              "linear", "BTCUSDT", "1m", usdm,
              [{"config": ws(night, last, 4), "pages_hold_through_ms": night + 2 * MINUTE_MS, "connections": [
                  {"pages_hold_through_ms": night + 2 * MINUTE_MS, "then": "closes", "frames": frames_of("BTCUSDT", usdm, [
                      (3, False), (2, True), (3, True), (4, False), (4, True), (4, True), (3, True), (7, True),
                      (8, True), (9, True), (10, True), (11, False), (11, True),
                  ])},
              ]}])
    sync_case("demo inverse: a connection that ends is opened again, and what closed meanwhile is caught up from the pages",
              "inverse", "BTCUSD_PERP", "1m", btc_contracts,
              [{"config": ws(night, last, 1000), "pages_hold_through_ms": night + 1 * MINUTE_MS, "connections": [
                  {"pages_hold_through_ms": night + 1 * MINUTE_MS, "then": "closes",
                   "frames": frames_of("BTCUSD_PERP", btc_contracts, [(2, True), (3, False), (3, True)])},
                  {"pages_hold_through_ms": night + 7 * MINUTE_MS, "then": "closes",
                   "frames": frames_of("BTCUSD_PERP", btc_contracts, [(7, True), (8, True), (9, True)])},
                  {"pages_hold_through_ms": night + 9 * MINUTE_MS, "then": "closes",
                   "frames": frames_of("BTCUSD_PERP", btc_contracts, [(10, True), (11, True)])},
              ]}])
    sync_case("demo inverse: a connection that breaks off is waited out, and its candles are filled once",
              "inverse", "ETHUSD_PERP", "1m", eth_contracts,
              [{"config": ws(night, night + 7 * MINUTE_MS, 1000), "pages_hold_through_ms": night, "connections": [
                  {"pages_hold_through_ms": night, "then": "drops",
                   "frames": frames_of("ETHUSD_PERP", eth_contracts, [(1, True), (2, True)])},
                  {"pages_hold_through_ms": night + 5 * MINUTE_MS, "then": "closes",
                   "frames": frames_of("ETHUSD_PERP", eth_contracts, [(6, True), (7, True)])},
              ]}])
    return out


# --- What the cases have to cover -----------------------------------------

def check_cases(listed):
    """The cases are what the story asks for, and each is whole."""
    names = [case["name"] for case in listed]
    if len(set(names)) != len(names):
        fail("two cases share a name")
    needed = [
        "empty page", "overlaps", "out of order", "bar twice", "weekly", "a gap in", "opened again",
        "breaks off", "delisted", "100 usd", "10 usd", "beside spot", "the other line", "200 days",
        "still be forming", "marked as the other line", "no whole bar", "ahead of the clock", "past the clock",
    ]
    for word in needed:
        if not any(word in name for name in names):
            fail(f"no case is about {word!r}")
    for case in listed:
        text = json.dumps(case)
        if re.search(r'"(open|high|low|close|volume)": -?[0-9]', text):
            fail(f"{case['name']}: an amount is a number")
        for line in LINES:
            if case["line"] == line:
                for step in steps_of(case):
                    request = step.get("rest") or step
                    if "path" in request and not request["path"].startswith("/" + PATHS[line]["klines"][:4]):
                        fail(f"{case['name']}: a request goes to the other line's API")
    shortest = min(step for step in INTERVALS.values() if step is not None)
    if PAGES_SETTLE_MS > shortest:
        fail(f"the pages' wait of {PAGES_SETTLE_MS} ms is longer than the shortest interval served, {shortest} ms")
    calls = {case["call"] for case in listed}
    if calls != {"instrument", "klines", "walk", "stream", "sync"}:
        fail(f"the cases call {sorted(calls)}")
    for line in LINES:
        for call in sorted(calls):
            if not any(case["line"] == line and case["call"] == call for case in listed):
                fail(f"no {call} case is of the {line} line")


def steps_of(case):
    if case["call"] == "sync":
        return [step for run in case["runs"] for step in run["steps"]]
    return case["venue"]


def document(recorded):
    listed = cases(recorded)
    check_cases(listed)
    served_at = endpoints()
    return {
        "format": FIXTURE_FORMAT,
        "read": READ,
        "record": RECORD,
        "recorded": recorded["recorded"],
        "note": (
            "Written by spikes/futures-contract/market_data_cases.py, an independent model of the candles of "
            "Binance's futures lines. Change a case there, never here."
        ),
        "pages": [{"url": url, "last_modified": modified, "gives": gives} for url, modified, gives in PAGES],
        "now_ms": NOW_MS,
        "paths": {
            line: {
                "klines": PATHS[line]["klines"], "time": PATHS[line]["time"], "instruments": PATHS[line]["instruments"],
            } for line in LINES
        },
        "klines": {
            "weights": KLINE_WEIGHTS,
            "default_limit": KLINE_DEFAULT_LIMIT,
            "max_limit": KLINE_MAX_LIMIT,
            "window_days": {"linear": None, "inverse": INVERSE_WINDOW_DAYS},
            "settle_ms": PAGES_SETTLE_MS,
            "intervals": {name: step is not None for name, step in INTERVALS.items()},
        },
        "streams": {
            "name": "<symbol>@kline_<interval>",
            "symbol_type": SYMBOL_TYPE,
            "silence_seconds": STREAM_SILENCE_SECONDS,
            "ahead_ms": STREAM_AHEAD_MS,
            "routes": {
                f"{environment} {line}": served_at[(environment, line)]["market_stream"]
                for environment in ENVIRONMENTS for line in LINES
            },
        },
        "cases": listed,
    }


def dump(document, path):
    with open(path, "w", encoding="utf-8") as handle:
        json.dump(document, handle, indent=2, ensure_ascii=False)
        handle.write("\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--write", metavar="PATH", help="write the cases to PATH")
    parser.add_argument("--record", metavar="PATH", help="ask the public hosts, and write what they answer to PATH")
    args = parser.parse_args()
    if args.record:
        recorded = record()
        dump(recorded, args.record)
        wrong = check_record(recorded)
        for line in wrong:
            print(f"contradicted: {line}", file=sys.stderr)
        if wrong:
            sys.exit(1)
        print(f"recorded {len(recorded['lines'])} lines to {args.record}")
        return
    recorded = load(RECORD)
    wrong = check_record(recorded)
    if wrong:
        fail("the recording does not bear out the cases: " + "; ".join(wrong))
    written = document(recorded)
    counts = {}
    for case in written["cases"]:
        counts[case["call"]] = counts.get(case["call"], 0) + 1
    if args.write:
        dump(written, args.write)
    print(f"{len(written['cases'])} cases: " + ", ".join(f"{count} {call}" for call, count in sorted(counts.items())))


if __name__ == "__main__":
    main()
