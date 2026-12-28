#!/usr/bin/env python3
"""Where Binance serves its two futures lines, what it counts against a
caller, and what changed: its documentation, transcribed as it stood on one
day, and an unsigned probe of what the hosts answer.

It writes the endpoints and limits the Rust adapter is held to:

    python3 -I spikes/futures-contract/endpoints.py --write tests/fixtures/binance_futures_endpoints.json

and, on its own, what the hosts themselves said that day:

    python3 -I spikes/futures-contract/endpoints.py --probe spikes/futures-contract/endpoints-YYYY-MM-DD.json

The fixture is the documentation's: nothing the probe finds changes it. The
probe exits non-zero where the two disagree, so that a difference is looked
into rather than written down. It asks for public data alone, unsigned and
without an API key, and opens each WebSocket connection for a few seconds.

Standard library only. Run it with `python3 -I`, from the repository root.
"""

import argparse
import base64
import concurrent.futures
import datetime
import http.client
import json
import os
import socket
import ssl
import struct
import sys
import time
import urllib.parse
import urllib.request

FIXTURE_FORMAT = 1

READ = "2026-12-27"

DOCS = "https://developers.binance.com/docs/derivatives/"
PRODUCTS = "https://developers.binance.com/en/docs/products/"

# Each page that was read, what it gives here, and the day it says it was
# last modified: None where the page states none.
PAGES = [
    (DOCS + "usds-margined-futures/general-info", "2026-12-25", "USD-M REST and demo hosts, headers, statuses"),
    (DOCS + "coin-margined-futures/general-info", "2026-12-25", "COIN-M REST and demo hosts, headers, statuses"),
    (PRODUCTS + "derivatives-trading-coin-futures/Important-CM-UM-Integration-Notice", "2026-12-25", "the limits both lines share"),
    (PRODUCTS + "derivatives-trading-usds-futures/websocket-market-streams/Important-WebSocket-Change-Notice", "2026-12-25", "which USD-M stream is on which route"),
    (DOCS + "usds-margined-futures/websocket-market-streams/Connect", "2026-12-25", "USD-M stream routes"),
    (DOCS + "coin-margined-futures/websocket-market-streams/Connect", "2026-12-25", "COIN-M stream host, which has no routes"),
    (PRODUCTS + "derivatives-trading-usds-futures/user-data-streams", "2026-12-25", "the private route"),
    (DOCS + "coin-margined-futures/user-data-streams", None, "COIN-M listen keys; it names no WebSocket URL, so the stream host is taken for theirs"),
    (DOCS + "usds-margined-futures/websocket-api-general-info", "2026-12-25", "USD-M order API hosts"),
    (DOCS + "coin-margined-futures/websocket-api-general-info", "2026-12-25", "COIN-M order API hosts"),
    (DOCS + "usds-margined-futures/account/rest-api/Futures-Account-Balance-V3", None, "accountAlias"),
    (DOCS + "coin-margined-futures/account/rest-api/Futures-Account-Balance", None, "accountAlias"),
    (PRODUCTS + "derivatives-trading-usds-futures/change-log", None, "the changes below; its newest entry is of 2026-12-03"),
]

# One row a line and environment. `mainnet` and `demo` are QuantForge's names
# for the systems: Binance's pages call the second one the testnet.
ENDPOINTS = [
    {
        "line": "linear",
        "environment": "mainnet",
        "rest": "https://fapi.binance.com/",
        "public_stream": "wss://fstream.binance.com/public/",
        "market_stream": "wss://fstream.binance.com/market/",
        "private_stream": "wss://fstream.binance.com/private/",
        "order_api": "wss://ws-fapi.binance.com/ws-fapi/v1",
    },
    {
        "line": "inverse",
        "environment": "mainnet",
        "rest": "https://dapi.binance.com/",
        "public_stream": "wss://dstream.binance.com/",
        "market_stream": "wss://dstream.binance.com/",
        "private_stream": "wss://dstream.binance.com/",
        "order_api": "wss://ws-dapi.binance.com/ws-dapi/v1",
    },
    {
        "line": "linear",
        "environment": "demo",
        "rest": "https://demo-fapi.binance.com/",
        "public_stream": "wss://demo-fstream.binance.com/public/",
        "market_stream": "wss://demo-fstream.binance.com/market/",
        "private_stream": "wss://demo-fstream.binance.com/private/",
        "order_api": "wss://testnet.binancefuture.com/ws-fapi/v1",
    },
    {
        "line": "inverse",
        "environment": "demo",
        "rest": "https://demo-dapi.binance.com/",
        "public_stream": "wss://demo-dstream.binance.com/",
        "market_stream": "wss://demo-dstream.binance.com/",
        "private_stream": "wss://demo-dstream.binance.com/",
        "order_api": "wss://testnet.binancefuture.com/ws-dapi/v1",
    },
]

# The unsigned clock, and the signed read whose rows carry the account's
# alias, on each line.
PATHS = {
    "linear": {"time": "fapi/v1/time", "balance": "fapi/v3/balance"},
    "inverse": {"time": "dapi/v1/time", "balance": "dapi/v1/balance"},
}

# One budget a scope, on both lines together, as the integration notice has
# it: request weight by IP, new orders by account.
LIMITS = {
    "shared_by": ["linear", "inverse"],
    "weight": {"scope": "ip", "seconds": 60, "limit": 2400, "header": "x-mbx-used-weight-1m"},
    "orders": [
        {"scope": "account", "seconds": 10, "limit": 300, "header": "x-mbx-order-count-10s"},
        {"scope": "account", "seconds": 60, "limit": 1200, "header": "x-mbx-order-count-1m"},
    ],
}

# What changed since the futures families were planned, by the day it took
# effect: (announced, effective, lines, what).
CHANGES = [
    ("2025-11-06", "2025-12-09", ["linear"], "conditional orders move to /fapi/v1/algoOrder; /fapi/v1/order refuses them with -4120"),
    ("2025-12-29", "2025-12-29", ["linear"], "200 open conditional orders at most, across all symbols"),
    ("2026-04-10", "2026-04-14", ["inverse"], "COIN-M's dualSidePosition has to stay USD-M's"),
    ("2026-03-05", "2026-04-23", ["linear"], "streams are routed under /public, /market and /private; an unrouted connection gets public ones alone"),
    ("2026-06-20", "2026-06-20", ["linear"], "an algo order counts as one order in both windows, and weighs nothing by IP"),
    ("2026-06-10", "2026-06-30", ["linear", "inverse"], "one position mode, one weight budget by IP and one order budget by account for both lines; acknowledgements lose avgPrice, cumQuote and cumBase"),
    ("2026-07-29", "2026-07-29", ["linear", "inverse"], "historicalTrades weighs 200, no longer 20"),
    ("2026-08-05", "2026-08-05", ["linear", "inverse"], "forceOrders, allOrders and userTrades return both lines' data"),
    ("2026-08-26", "2026-08-26", ["linear", "inverse"], "userTrades reaches back three months"),
    ("2026-10-15", "2026-10-16", ["linear", "inverse"], "income drops page: startTime and endTime page it"),
    ("2026-11-27", "2026-11-27", ["inverse"], "COIN-M's algo orders are documented whole: place, cancel, query, ALGO_UPDATE; when /dapi/v1/order refuses stops is not announced"),
]

NOTE = (
    "Binance's documentation of its futures endpoints and limits, transcribed by "
    "spikes/futures-contract/endpoints.py on the day `read` names. No row comes from a probe, "
    "from the Rust, or from an account: nothing here is a credential."
)


def check():
    """What must hold of the transcription, whatever the pages said."""
    problems = []
    rows = {(row["line"], row["environment"]): row for row in ENDPOINTS}
    if len(rows) != 4 or len(ENDPOINTS) != 4:
        problems.append("a line and environment has two rows, or none")
    for key, row in rows.items():
        for name, url in row.items():
            if name in ("line", "environment"):
                continue
            parts = urllib.parse.urlsplit(url)
            if parts.scheme != ("https" if name == "rest" else "wss"):
                problems.append(f"{key}: {name} is {parts.scheme}")
            if name != "order_api" and not parts.path.endswith("/"):
                problems.append(f"{key}: {name} is no base to join a path to")
            if not parts.hostname.endswith((".binance.com", ".binancefuture.com")):
                problems.append(f"{key}: {name} is not Binance's: {parts.hostname}")
    # A signed request of one line or environment must never fit another's.
    for name in ("rest", "private_stream", "order_api"):
        urls = [row[name] for row in ENDPOINTS]
        if len(set(urls)) != len(urls):
            problems.append(f"two rows share a {name}")
    for announced, effective, lines, _ in CHANGES:
        if announced > effective or effective > READ or not lines:
            problems.append(f"the change effective {effective} is misdated or names no line")
    if [change[1] for change in CHANGES] != sorted(change[1] for change in CHANGES):
        problems.append("the changes are out of order")
    if any(modified and modified > READ for _, modified, _ in PAGES):
        problems.append("a page was modified after it was read")
    return problems


def document():
    return {
        "format": FIXTURE_FORMAT,
        "written_by": "spikes/futures-contract/endpoints.py",
        "note": NOTE,
        "read": READ,
        "pages": [{"page": page, "modified": modified, "gives": gives} for page, modified, gives in PAGES],
        "endpoints": ENDPOINTS,
        "paths": PATHS,
        "limits": LIMITS,
        "changes": [
            {"announced": announced, "effective": effective, "lines": lines, "what": what}
            for announced, effective, lines, what in CHANGES
        ],
    }


# The probe.

AGENT = "endpoint-probe/1"
TIMEOUT_SECONDS = 15

# A stream of each route, and how many seconds one needs to speak: a quiet
# demo book moves seldom.
STREAMS = {
    "linear": {"public": "btcusdt@bookTicker", "market": "btcusdt@markPrice@1s"},
    "inverse": {"public": "btcusd_perp@bookTicker", "market": "btcusd_perp@markPrice@1s"},
}
LISTEN_SECONDS = {"mainnet": 8, "demo": 15}
SYMBOLS = {"linear": "BTCUSDT", "inverse": "BTCUSD_PERP"}

# The adapter times both lines by one reading of either's clock, and Binance
# refuses a timestamp a second ahead of its own.
CLOCKS_AGREE_WITHIN_MS = 500


def get(url):
    """A GET's headers and JSON body."""
    request = urllib.request.Request(url, headers={"User-Agent": AGENT})
    with urllib.request.urlopen(request, timeout=TIMEOUT_SECONDS) as response:
        return response.headers, json.loads(response.read())


def clock_offset(row):
    """How far a line's clock is ahead of this machine's, in ms: of ten
    readings, the one with the shortest round trip. They share a connection,
    since the time it takes to open one would count as a trip's."""
    connection = http.client.HTTPSConnection(urllib.parse.urlsplit(row["rest"]).hostname, timeout=TIMEOUT_SECONDS)
    readings = []
    for _ in range(10):
        sent = time.time()
        connection.request("GET", "/" + PATHS[row["line"]]["time"], headers={"User-Agent": AGENT})
        body = json.loads(connection.getresponse().read())
        answered = time.time()
        readings.append((answered - sent, body["serverTime"] - (sent + answered) * 500))
    connection.close()
    trip, offset = min(readings)
    return {"offset_ms": round(offset), "round_trip_ms": round(trip * 1000)}


def used_weights(environment):
    """The used-weight header of the two lines asked in turn: one counter
    counts on across them, and two would each count alone. A minute may turn
    over in between, so readings that fall start again, and the third ones
    stand as they are."""
    rows = [row for row in ENDPOINTS if row["environment"] == environment]
    for _ in range(3):
        counts = []
        for row in rows + rows:
            headers, _ = get(row["rest"] + PATHS[row["line"]]["time"])
            counts.append(int(headers.get(LIMITS["weight"]["header"])))
        if counts == sorted(counts):
            break
    return counts


def rate_limits(row):
    prefix = PATHS[row["line"]]["time"].split("/")[0]
    _, body = get(row["rest"] + prefix + "/v1/exchangeInfo")
    return [
        {
            "type": limit["rateLimitType"],
            "seconds": {"SECOND": 1, "MINUTE": 60}[limit["interval"]] * limit["intervalNum"],
            "limit": limit["limit"],
        }
        for limit in body["rateLimits"]
    ]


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


def listen(url, seconds, call=None):
    """Opens `url`, sends `call` if there is one, and says whether a text
    frame came within `seconds`, and the first."""
    parts = urllib.parse.urlsplit(url)
    path = parts.path + ("?" + parts.query if parts.query else "")
    key = base64.b64encode(os.urandom(16)).decode()
    head = (
        f"GET {path} HTTP/1.1\r\nHost: {parts.hostname}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
        f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nUser-Agent: {AGENT}\r\n\r\n"
    )
    raw = socket.create_connection((parts.hostname, parts.port or 443), timeout=TIMEOUT_SECONDS)
    with ssl.create_default_context().wrap_socket(raw, server_hostname=parts.hostname) as sock:
        sock.sendall(head.encode())
        answer = bytearray()
        while b"\r\n\r\n" not in answer:
            chunk = sock.recv(4096)
            if not chunk:
                return {"status": 0, "speaks": False}
            answer += chunk
        head, _, rest = bytes(answer).partition(b"\r\n\r\n")
        status = int(head.split()[1])
        if status != 101:
            return {"status": status, "speaks": False}
        if call:
            text = json.dumps(call).encode()
            mask = os.urandom(4)
            masked = bytes(byte ^ mask[index % 4] for index, byte in enumerate(text))
            sock.sendall(bytes([0x81, 0x80 | len(text)]) + mask + masked)
        reader = Reader(sock, rest)
        end = time.time() + seconds
        try:
            while time.time() < end:
                sock.settimeout(max(0.1, end - time.time()))
                kind, payload = reader.frame()
                if kind == 1:
                    return {"status": 101, "speaks": True, "first": payload.decode()}
        except (TimeoutError, Closed):
            pass
        return {"status": 101, "speaks": False}


def stream_probes():
    """Every route with a stream of its own, the same stream on the other
    route and on none, the other line's stream on this one's host, and each
    order API with a call for a price."""
    for row in ENDPOINTS:
        line, environment = row["line"], row["environment"]
        seconds = LISTEN_SECONDS[environment]
        streams = STREAMS[line]
        for route in ("public", "market"):
            yield row, route, f"{route} route", row[f"{route}_stream"] + "ws/" + streams[route], seconds, None
        if line == "linear":
            other = {"public": "market", "market": "public"}
            for route in ("public", "market"):
                wrong = row[f"{other[route]}_stream"] + "ws/" + streams[route]
                yield row, route, f"on the {other[route]} route", wrong, seconds, None
                host = urllib.parse.urlsplit(row[f"{route}_stream"])
                unrouted = f"wss://{host.hostname}/ws/{streams[route]}"
                yield row, route, "on no route", unrouted, seconds, None
        others = STREAMS["inverse" if line == "linear" else "linear"]["public"]
        yield row, "public", "the other line's stream", row["public_stream"] + "ws/" + others, seconds, None
        call = {"id": "1", "method": "ticker.price", "params": {"symbol": SYMBOLS[line]}}
        yield row, "order_api", "order api", row["order_api"], TIMEOUT_SECONDS, call


def probe():
    evidence = {
        "probed_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "by": "spikes/futures-contract/endpoints.py --probe, unsigned",
        "clocks": {},
        "used_weight_lines_in_turn": {},
        "rate_limits": {},
        "sockets": [],
    }
    problems = []
    for environment in ("mainnet", "demo"):
        evidence["used_weight_lines_in_turn"][environment] = used_weights(environment)
        counts = evidence["used_weight_lines_in_turn"][environment]
        if counts != sorted(set(counts)):
            problems.append(f"{environment}: the lines' weights do not count on across each other: {counts}")
    for row in ENDPOINTS:
        name = f"{row['line']} {row['environment']}"
        evidence["clocks"][name] = clock_offset(row)
        evidence["rate_limits"][name] = rate_limits(row)
        for limit in evidence["rate_limits"][name]:
            stated = LIMITS["weight"]["limit"] if limit["type"] == "REQUEST_WEIGHT" else {
                order["seconds"]: order["limit"] for order in LIMITS["orders"]
            }.get(limit["seconds"])
            if stated is None or limit["limit"] < stated:
                problems.append(f"{name}: exchangeInfo allows less than the documentation: {limit}")
    for environment in ("mainnet", "demo"):
        offsets = [evidence["clocks"][f"{line} {environment}"]["offset_ms"] for line in PATHS]
        if max(offsets) - min(offsets) > CLOCKS_AGREE_WITHIN_MS:
            problems.append(f"{environment}: the lines' clocks are too far apart to time both by one: {offsets}")
    with concurrent.futures.ThreadPoolExecutor(6) as pool:
        asked = [(row, route, what, url, pool.submit(listen, url, seconds, call))
                 for row, route, what, url, seconds, call in stream_probes()]
        for row, route, what, url, answer in asked:
            heard = answer.result()
            first = heard.pop("first", None)
            entry = {"line": row["line"], "environment": row["environment"], "what": what, "url": url, **heard}
            if route == "order_api" and first:
                entry["symbol"] = json.loads(first).get("result", {}).get("symbol")
                heard["speaks"] = entry["symbol"] == SYMBOLS[row["line"]]
            evidence["sockets"].append(entry)
            if what in ("public route", "market route", "order api") and not heard["speaks"]:
                problems.append(f"{url} is documented and did not answer")
    return evidence, problems


def dump(document, path):
    with open(path, "w", encoding="utf-8", newline="\n") as handle:
        json.dump(document, handle, indent=2, ensure_ascii=False)
        handle.write("\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--write", help="write the fixture here")
    parser.add_argument("--probe", help="ask the hosts, and write what they answered here")
    args = parser.parse_args()
    problems = check()
    if args.write and not problems:
        dump(document(), args.write)
    if args.probe and not problems:
        evidence, problems = probe()
        dump(evidence, args.probe)
    for problem in problems:
        print(problem, file=sys.stderr)
    if problems:
        return 1
    print(f"{len(ENDPOINTS)} rows of endpoints, {len(CHANGES)} changes and {len(PAGES)} pages, read on {READ}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
