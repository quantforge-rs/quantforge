"""What the reader's tests share: stores the `quantforge` command line wrote,
on each backend, for the reader to read.

A store is written by the binary itself: `quantforge data sync` against an
exchange that answers on this machine with the candles a test gives it
(`Exchange`), into a SQLite file or into a database of its own on a
PostgreSQL server (`Server`). Nothing here writes a candle but that command,
unless a test says so in SQL of its own, for what no command writes yet: a
product line without an adapter, a candle without a trade count.

- **The binary** is the one `QUANTFORGE_PY_TEST_CLI` names, a relative
  path from where pytest runs, or the one `cargo build` leaves in the
  repository's `target/debug/`. A run that finds neither fails, and skips
  nothing.
- **The PostgreSQL server** is the one `QUANTFORGE_TEST_POSTGRES_URL` names,
  the variable the crate's own tests read: a user allowed to create
  databases, over plain TCP on this machine. Without it the PostgreSQL
  tests skip, unless `QUANTFORGE_TEST_POSTGRES_REQUIRED` is `1`, as in CI:
  then a test that would skip fails.

The server is spoken to in its wire protocol with the standard library
alone, so the tests need no driver: enough of it to log in with a password,
run a statement and read rows as text.
"""

import base64
import contextlib
import dataclasses
import decimal
import functools
import hashlib
import hmac
import http.server
import itertools
import json
import os
import pathlib
import secrets
import shlex
import socket
import sqlite3
import struct
import subprocess
import sys
import threading
import time
import urllib.parse

CLI = "QUANTFORGE_PY_TEST_CLI"
POSTGRES_URL = "QUANTFORGE_TEST_POSTGRES_URL"
POSTGRES_REQUIRED = "QUANTFORGE_TEST_POSTGRES_REQUIRED"

REPOSITORY = pathlib.Path(__file__).resolve().parents[2]

# Every variable the command line and the reader read for a setting: a
# test's process and the commands it runs start without any of them.
SETTINGS = [
    "QF_STORAGE",
    "QF_DB",
    "QF_POSTGRES_URL",
    "QF_POSTGRES_POOL_SIZE",
    "QF_POSTGRES_CONNECT_TIMEOUT_SECS",
]

MINUTE = 60_000
# 2026-01-01T12:00:00Z, the first minute of the candles the tests store.
NOON = 1_767_268_800_000


# Where pytest runs, as the tests start: a relative path in `CLI` names the
# binary from there, whatever directory a test moves to before it writes.
STARTED_IN = pathlib.Path.cwd()


def binary() -> pathlib.Path:
    """The `quantforge` binary the tests write stores with."""
    named = os.environ.get(CLI)
    built = (
        REPOSITORY / "target" / "debug" / ("quantforge.exe" if os.name == "nt" else "quantforge")
    )
    path = STARTED_IN / named if named else built
    if not path.is_file():
        how = f"{CLI} names {path}" if named else f"there is none at {path}"
        raise FileNotFoundError(
            f"the reader's tests read stores the quantforge command line wrote, and {how}: build "
            f"it with `cargo build` at the repository's root, or name one with {CLI}"
        )
    return path


def quantforge(*arguments, cwd, variables=None) -> subprocess.CompletedProcess:
    """Runs the command line in `cwd`, with no variable but the ones given,
    and holds it to succeeding."""
    environment = {name: os.environ[name] for name in ("PATH", "SYSTEMROOT") if name in os.environ}
    environment.update(variables or {})
    done = subprocess.run(
        [str(binary()), "--log-level", "error", *arguments],
        cwd=cwd,
        env=environment,
        capture_output=True,
        text=True,
        timeout=120,
    )
    assert done.returncode == 0, f"quantforge {' '.join(arguments)}: {done.stdout}{done.stderr}"
    return done


def shown(command: str, *, cwd) -> subprocess.CompletedProcess:
    """Runs a command line as a message shows it, split into words as a
    POSIX shell splits it, and holds it to succeeding: what a person who
    copies it into a shell runs, not a list the test made."""
    program, *arguments = shlex.split(command)
    assert program == "quantforge", command
    return quantforge(*arguments, cwd=cwd)


def kline(index: int, close: str, *, trades: int = 100, volume: str = "0.17235000") -> list:
    """The minute `index` after noon as Binance writes a kline, every price
    `close`: twelve values, the prices and the volume as text."""
    opened = NOON + index * MINUTE
    return [
        opened,
        close,
        close,
        close,
        close,
        volume,
        opened + MINUTE - 1,
        "0.00000000",
        trades,
        "0.00000000",
        "0.00000000",
        "0",
    ]


def trading_rules(symbol: str) -> dict:
    """A symbol's trading rules as Binance writes them in `exchangeInfo`:
    quantities in steps of 0.00001, and orders of 5 of the quote asset or
    more."""
    return {
        "timezone": "UTC",
        "serverTime": NOON,
        "rateLimits": [],
        "exchangeFilters": [],
        "symbols": [
            {
                "symbol": symbol,
                "status": "TRADING",
                "baseAsset": symbol[:3],
                "quoteAsset": symbol[3:],
                "orderTypes": ["LIMIT", "MARKET"],
                "quoteOrderQtyMarketAllowed": True,
                "isSpotTradingAllowed": True,
                "filters": [
                    {
                        "filterType": "PRICE_FILTER",
                        "minPrice": "0.01000000",
                        "maxPrice": "1000000.00000000",
                        "tickSize": "0.01000000",
                    },
                    {
                        "filterType": "LOT_SIZE",
                        "minQty": "0.00001000",
                        "maxQty": "9000.00000000",
                        "stepSize": "0.00001000",
                    },
                    {
                        "filterType": "MARKET_LOT_SIZE",
                        "minQty": "0.00000000",
                        "maxQty": "141.67845966",
                        "stepSize": "0.00000000",
                    },
                    {
                        "filterType": "NOTIONAL",
                        "minNotional": "5.00000000",
                        "applyMinToMarket": True,
                        "maxNotional": "9000000.00000000",
                        "applyMaxToMarket": False,
                        "avgPriceMins": 5,
                    },
                ],
            }
        ],
    }


def eight(amount) -> str:
    """An amount as Binance writes one: eight decimal places, cut and never
    rounded up."""
    places = decimal.Decimal("0.00000001")
    return format(decimal.Decimal(amount).quantize(places, rounding=decimal.ROUND_DOWN), "f")


class Account:
    """The account behind an API key at an `Exchange` that answers on this
    machine: its key and its secret, what it holds of the two assets of its
    market, and every market order it filled.

    A signed request is held to both, as Binance holds one: to the key in
    its `X-MBX-APIKEY` header, and to its `signature`, the HMAC-SHA-256 of
    the rest of its query under the secret. One that fails either is
    answered as Binance answers it, and kept in `refused`.

    A market order fills whole and at once, at the close of the newest
    kline the exchange shows of its market, and is answered in full, as
    Binance answers `newOrderRespType=FULL`: a buy of the quote amount
    asked, in whole steps of the symbol's rules (`trading_rules`), charged
    a fee in the base asset; a sell of the quantity asked, charged a fee in
    the quote asset. Nothing is ever left open, so the account has no open
    order to list."""

    FEE = decimal.Decimal("0.001")
    STEP = decimal.Decimal("0.00001")

    def __init__(self, key: str, secret: str, *, base: str = "0", quote: str = "10000"):
        self.key, self.secret = key, secret
        self.base, self.quote = decimal.Decimal(base), decimal.Decimal(quote)
        # Every order it filled, as it answered it.
        self.orders = []
        # The method and path of every signed request it refused.
        self.refused = []

    def refusal(self, key: str | None, query: str):
        """Why a signed request is not this account's, as the status and
        the body Binance answers one with, or `None` where it is."""
        if key != self.key:
            return 401, {"code": -2015, "msg": "Invalid API-key, IP, or permissions for action."}
        payload, found, signature = query.rpartition("&signature=")
        signed = hmac.new(self.secret.encode(), payload.encode(), hashlib.sha256).hexdigest()
        if not found or not hmac.compare_digest(signature, signed):
            return 400, {"code": -1022, "msg": "Signature for this request is not valid."}
        return None

    def read(self, path: str, asked: dict):
        """What the account answers a signed read with."""
        if path == "/api/v3/account":
            balances = [("BTC", self.base), ("USDT", self.quote)]
            if asked.get("omitZeroBalances") == "true":
                balances = [(asset, held) for asset, held in balances if held]
            return {
                "makerCommission": 10,
                "takerCommission": 10,
                "canTrade": True,
                "balances": [
                    {"asset": asset, "free": eight(held), "locked": eight(0)}
                    for asset, held in balances
                ],
            }
        if path == "/api/v3/openOrders":
            return []
        # `myTrades`: each fill as the trade it was, the oldest first.
        trades = [
            {
                "symbol": order["symbol"],
                "id": fill["tradeId"],
                "orderId": order["orderId"],
                "orderListId": -1,
                "price": fill["price"],
                "qty": fill["qty"],
                "quoteQty": order["cummulativeQuoteQty"],
                "commission": fill["commission"],
                "commissionAsset": fill["commissionAsset"],
                "time": order["transactTime"],
                "isBuyer": order["side"] == "BUY",
                "isMaker": False,
                "isBestMatch": True,
            }
            for order in self.orders
            for fill in order["fills"]
        ]
        return trades[-int(asked.get("limit", 500)) :]

    def order(self, asked: dict):
        """One of the orders it filled, by the ID a request names or by the
        client's, as the status and the body Binance answers a lookup with,
        which holds none of the order's fills; or that it knows no such
        order."""
        order_id, client_id = asked.get("orderId"), asked.get("origClientOrderId")
        for order in self.orders:
            if str(order["orderId"]) == order_id or order["clientOrderId"] == client_id:
                at = order["transactTime"]
                found = {**order, "time": at, "updateTime": at, "isWorking": True}
                del found["transactTime"], found["fills"]
                return 200, found
        return 400, {"code": -2013, "msg": "Order does not exist."}

    def fill(self, asked: dict, kline: list):
        """Fills the market order a request asks for at the close of
        `kline`, and answers the status and the body Binance answers it
        with: the order in full, or why the account cannot fill it."""
        price = decimal.Decimal(kline[4])
        if asked["side"] == "BUY":
            spent = decimal.Decimal(asked["quoteOrderQty"])
            steps = (spent / price / self.STEP).to_integral_value(rounding=decimal.ROUND_DOWN)
            qty = steps * self.STEP
            fee, charged = decimal.Decimal(eight(qty * self.FEE)), "BTC"
            base, quote = self.base + qty - fee, self.quote - qty * price
        else:
            spent = decimal.Decimal(0)
            qty = decimal.Decimal(asked["quantity"])
            fee, charged = decimal.Decimal(eight(qty * price * self.FEE)), "USDT"
            base, quote = self.base - qty, self.quote + qty * price - fee
        if qty <= 0 or base < 0 or quote < 0:
            return 400, {
                "code": -2010,
                "msg": "Account has insufficient balance for requested action.",
            }
        self.base, self.quote = base, quote
        number = len(self.orders) + 1
        order = {
            "symbol": asked["symbol"],
            "orderId": number,
            "orderListId": -1,
            "clientOrderId": asked.get("newClientOrderId", f"filled-{number}"),
            # The market's own time: the close of the kline it stood at.
            "transactTime": kline[6],
            "price": eight(0),
            "origQty": eight(qty),
            "executedQty": eight(qty),
            "origQuoteOrderQty": eight(spent),
            "cummulativeQuoteQty": eight(qty * price),
            "status": "FILLED",
            "timeInForce": "GTC",
            "type": "MARKET",
            "side": asked["side"],
            "workingTime": kline[6],
            "fills": [
                {
                    "price": eight(price),
                    "qty": eight(qty),
                    "commission": eight(fee),
                    "commissionAsset": charged,
                    "tradeId": number * 100,
                }
            ],
        }
        self.orders.append(order)
        return 200, order


@dataclasses.dataclass
class Call:
    """One request an `Exchange` was sent: its method, its path, what its
    query asked, and the API key in its header, if it carried one."""

    method: str
    path: str
    asked: dict
    key: str | None


class Exchange:
    """A Binance Spot that answers on this machine: `GET /api/v3/klines`
    with the klines it was given for a symbol and an interval, as the real
    one pages them, `GET /api/v3/exchangeInfo` with a symbol's trading
    rules where it was made with `rules`, `GET /api/v3/time` with this
    machine's clock, which a client reads before its first signed request,
    and, where it was made with an `account`, the signed requests a live
    run and the commands beside it send: `GET /api/v3/account`,
    `POST /api/v3/order` for a market order, `GET /api/v3/order` for one it
    filled, `GET /api/v3/openOrders` and `GET /api/v3/myTrades`. Nothing
    else: it has no WebSocket API, so a live run that asks to follow its
    account there goes by its polls.

    It shows every kline it has, unless `shows` says how many of a market's
    oldest it shows: an exchange in whose time the rest have not closed yet.
    Each time a request finds none, it then shows as many as the next of
    `reveals` says, so that a command that polls it finds more bars at each
    poll, the same ones on every run."""

    SIGNED_READS = ("/api/v3/account", "/api/v3/openOrders", "/api/v3/myTrades")

    def __init__(
        self,
        klines: dict[tuple[str, str], list[list]],
        *,
        rules: bool = False,
        account: Account | None = None,
    ):
        self.klines = klines
        self.rules = rules
        self.account = account
        # How many klines each answer held, in the order they were asked for.
        self.answers = []
        # The path of every request, in the order they came, and each
        # request with what it asked.
        self.requests = []
        self.calls = []
        self.shows = None
        self.reveals = []
        exchange = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def taken(self):
                """The request's URL and what its query asked, noted."""
                url = urllib.parse.urlsplit(self.path)
                asked = dict(urllib.parse.parse_qsl(url.query))
                exchange.requests.append(url.path)
                key = self.headers.get("X-MBX-APIKEY")
                exchange.calls.append(Call(self.command, url.path, asked, key))
                return url, asked

            def own(self, url) -> bool:
                """Whether a signed request is the account's own; one that
                is not is answered here."""
                refusal = exchange.account.refusal(self.headers.get("X-MBX-APIKEY"), url.query)
                if refusal is None:
                    return True
                exchange.account.refused.append((self.command, url.path))
                self.answer(refusal[1], refusal[0])
                return False

            def do_POST(self):
                url, asked = self.taken()
                if url.path != "/api/v3/order" or exchange.account is None:
                    self.send_error(404)
                    return
                if self.own(url):
                    status, body = exchange.account.fill(asked, exchange.newest(asked["symbol"]))
                    self.answer(body, status)

            def do_GET(self):
                url, asked = self.taken()
                if url.path == "/api/v3/exchangeInfo" and exchange.rules:
                    self.answer(trading_rules(asked["symbol"]))
                    return
                if url.path == "/api/v3/time":
                    self.answer({"serverTime": time.time_ns() // 1_000_000})
                    return
                if url.path in exchange.SIGNED_READS and exchange.account is not None:
                    if self.own(url):
                        self.answer(exchange.account.read(url.path, asked))
                    return
                if url.path == "/api/v3/order" and exchange.account is not None:
                    if self.own(url):
                        status, body = exchange.account.order(asked)
                        self.answer(body, status)
                    return
                if url.path != "/api/v3/klines":
                    self.send_error(404)
                    return
                rows = sorted(exchange.klines.get((asked["symbol"], asked["interval"]), []))
                if exchange.shows is not None:
                    rows = rows[: exchange.shows]
                first = int(asked.get("startTime", -(2**63)))
                last = int(asked.get("endTime", 2**63 - 1))
                page = [row for row in rows if first <= row[0] <= last]
                page = page[: int(asked.get("limit", 500))]
                exchange.answers.append(len(page))
                if not page and exchange.reveals:
                    exchange.shows = exchange.reveals.pop(0)
                self.answer(page)

            def answer(self, value, status=200):
                body = json.dumps(value).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *arguments):
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        # It looks often for the call that stops it: a test waits for that.
        self.thread = threading.Thread(
            target=self.server.serve_forever, kwargs={"poll_interval": 0.01}, daemon=True
        )
        self.thread.start()

    @property
    def base_url(self) -> str:
        return f"http://127.0.0.1:{self.server.server_address[1]}/"

    def newest(self, symbol: str) -> list:
        """The newest kline the exchange shows of the symbol's market:
        where its market stands."""
        (rows,) = [rows for (named, _), rows in self.klines.items() if named == symbol]
        rows = sorted(rows)
        return (rows if self.shows is None else rows[: self.shows])[-1]

    def close(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join()

    def __enter__(self):
        return self

    def __exit__(self, *raised):
        self.close()


def rfc3339(ms: int) -> str:
    """A whole second since the epoch as the command line's `--start` and
    `--end` take it."""
    import datetime

    assert ms % 1000 == 0, ms
    moment = datetime.datetime.fromtimestamp(ms // 1000, datetime.timezone.utc)
    return moment.strftime("%Y-%m-%dT%H:%M:%SZ")


def sync(exchange: Exchange, symbol: str, interval: str, *, cwd, variables=None, settings=()):
    """`quantforge data sync` of every kline the exchange has for a market,
    into the store the settings and the variables select."""
    rows = exchange.klines[(symbol, interval)]
    opened = [row[0] for row in rows]
    return quantforge(
        *settings,
        "--base-url",
        exchange.base_url,
        "data",
        "sync",
        "--symbol",
        symbol,
        "--interval",
        interval,
        "--start",
        rfc3339(min(opened)),
        "--end",
        rfc3339(max(opened)),
        cwd=cwd,
        variables=variables,
    )


class ServerError(Exception):
    """What a PostgreSQL server refused a statement with."""


class Server:
    """A PostgreSQL server, by the URL of one of its databases: statements
    run on a connection of their own, over plain TCP, and rows come back as
    text, a NULL as `None`."""

    def __init__(self, url: str):
        parts = urllib.parse.urlsplit(url)
        assert parts.scheme in ("postgres", "postgresql"), "a PostgreSQL URL"
        self.url = url
        self.host = parts.hostname
        self.port = parts.port or 5432
        self.user = urllib.parse.unquote(parts.username)
        self.secret = urllib.parse.unquote(parts.password or "")
        self.database = urllib.parse.unquote(parts.path.removeprefix("/"))
        self.parts = parts

    def of(self, database: str) -> "Server":
        """The same server, by the URL of another of its databases."""
        return Server(self.parts._replace(path=f"/{database}").geturl())

    def query(self, sql: str) -> list[list[str | None]]:
        with socket.create_connection((self.host, self.port), timeout=30) as connection:
            wire = _Wire(connection)
            wire.start(self.user, self.database, self.secret)
            return wire.run(sql)

    def value(self, sql: str) -> str | None:
        ((value,),) = self.query(sql)
        return value

    @contextlib.contextmanager
    def session(self):
        """One connection kept open, for what has to outlast a statement,
        such as a lock: `session.run(sql)` runs on it."""
        with socket.create_connection((self.host, self.port), timeout=30) as connection:
            wire = _Wire(connection)
            wire.start(self.user, self.database, self.secret)
            yield wire


class _Wire:
    """One connection's messages, in PostgreSQL's protocol 3."""

    def __init__(self, connection: socket.socket):
        self.connection = connection

    def send(self, kind: bytes, body: bytes):
        self.connection.sendall(kind + struct.pack("!I", len(body) + 4) + body)

    def read(self, count: int) -> bytes:
        data = b""
        while len(data) < count:
            more = self.connection.recv(count - len(data))
            assert more, "the server closed the connection"
            data += more
        return data

    def message(self) -> tuple[bytes, bytes]:
        kind = self.read(1)
        (length,) = struct.unpack("!I", self.read(4))
        body = self.read(length - 4)
        if kind == b"E":
            fields = dict((field[:1], field[1:].decode()) for field in body.split(b"\0") if field)
            raise ServerError(f"{fields.get(b'C')}: {fields.get(b'M')}")
        return kind, body

    def start(self, user: str, database: str, secret: str):
        named = b"user\0" + user.encode() + b"\0database\0" + database.encode() + b"\0\0"
        self.send(b"", struct.pack("!I", 196608) + named)
        while True:
            kind, body = self.message()
            if kind == b"R":
                (asked,) = struct.unpack("!I", body[:4])
                if asked == 10:
                    self.scram(secret, body[4:])
                else:
                    assert asked == 0, f"an authentication these tests speak, not {asked}"
            elif kind == b"Z":
                return

    def scram(self, secret: str, mechanisms: bytes):
        """SCRAM-SHA-256, as RFC 5802 and PostgreSQL's SASL messages have it."""
        assert b"SCRAM-SHA-256" in mechanisms.split(b"\0")
        nonce = base64.b64encode(secrets.token_bytes(18)).decode()
        first = f"n=,r={nonce}"
        opening = b"n,," + first.encode()
        self.send(b"p", b"SCRAM-SHA-256\0" + struct.pack("!I", len(opening)) + opening)
        kind, body = self.message()
        assert kind == b"R" and struct.unpack("!I", body[:4]) == (11,)
        challenge = body[4:].decode()
        given = dict(part.split("=", 1) for part in challenge.split(","))
        assert given["r"].startswith(nonce)
        salted = _salted(secret.encode(), base64.b64decode(given["s"]), int(given["i"]))
        client_key = hmac.digest(salted, b"Client Key", "sha256")
        final = f"c=biws,r={given['r']}"
        signed = f"{first},{challenge},{final}".encode()
        signature = hmac.digest(hashlib.sha256(client_key).digest(), signed, "sha256")
        proof = bytes(a ^ b for a, b in zip(client_key, signature))
        self.send(b"p", f"{final},p={base64.b64encode(proof).decode()}".encode())
        kind, body = self.message()
        assert kind == b"R" and struct.unpack("!I", body[:4]) == (12,)
        server_key = hmac.digest(salted, b"Server Key", "sha256")
        expected = base64.b64encode(hmac.digest(server_key, signed, "sha256")).decode()
        assert body[4:].decode() == f"v={expected}", "the server proved it knows the password"

    def run(self, sql: str) -> list[list[str | None]]:
        self.send(b"Q", sql.encode() + b"\0")
        rows, refused = [], None
        while True:
            try:
                kind, body = self.message()
            except ServerError as error:
                # The server still says when it is ready for the next.
                refused = error
                continue
            if kind == b"D":
                (count,) = struct.unpack("!H", body[:2])
                row, at = [], 2
                for _ in range(count):
                    (length,) = struct.unpack("!i", body[at : at + 4])
                    at += 4
                    if length < 0:
                        row.append(None)
                    else:
                        row.append(body[at : at + length].decode())
                        at += length
                rows.append(row)
            elif kind == b"Z":
                if refused is not None:
                    raise refused
                return rows


@functools.cache
def _salted(secret: bytes, salt: bytes, rounds: int) -> bytes:
    """PBKDF2 with HMAC-SHA-256, one block: a password as SCRAM salts it.
    Written out, since a Python built without OpenSSL has no fast one, and
    kept, since a server salts a password the same way every time."""
    block = last = hmac.digest(secret, salt + b"\x00\x00\x00\x01", "sha256")
    for _ in range(rounds - 1):
        last = hmac.digest(secret, last, "sha256")
        block = (int.from_bytes(block, "big") ^ int.from_bytes(last, "big")).to_bytes(32, "big")
    return block


_databases = itertools.count()


class Database:
    """A database of its own on the test server, dropped as the block that
    made it ends: `server` is the server by its URL."""

    def __init__(self, server: Server):
        name = f"qf_python_{os.getpid()}_{next(_databases)}"
        server.query(f"CREATE DATABASE {name}")
        self.admin = server
        self.name = name
        self.server = server.of(name)

    @property
    def url(self) -> str:
        return self.server.url

    def drop(self):
        self.admin.query(f"DROP DATABASE IF EXISTS {self.name} WITH (FORCE)")

    def __enter__(self):
        return self

    def __exit__(self, *raised):
        self.drop()


def server() -> Server | None:
    """The PostgreSQL server the tests run on, or `None` to skip: never
    where the run was told that PostgreSQL has to be tested."""
    url = os.environ.get(POSTGRES_URL)
    if url:
        return Server(url)
    if os.environ.get(POSTGRES_REQUIRED) == "1":
        raise AssertionError(
            f"{POSTGRES_URL} is unset, and {POSTGRES_REQUIRED} says PostgreSQL must be tested"
        )
    return None


class Place:
    """Where a store lives, on one backend: what selects it, for the command
    line and for a reader, and its tables in SQL.

    - `arguments` open a reader on it: `CandleReader(**place.arguments)`.
    - `variables` select it for a command, and for a reader left to its
      variables.
    - `directory` is where its commands run, and holds nothing else.
    """

    def __init__(
        self, backend: str, directory: pathlib.Path, arguments: dict, variables: dict, sql
    ):
        self.backend = backend
        self.directory = directory
        self.arguments = arguments
        self.variables = variables
        self._sql = sql

    @classmethod
    def sqlite(cls, directory: pathlib.Path) -> "Place":
        """A file in `directory`, which is not there until a command writes
        it."""
        path = directory / "market.sqlite"

        def sql(statement):
            connection = sqlite3.connect(path, isolation_level=None)
            try:
                return connection.execute(statement).fetchall()
            finally:
                connection.close()

        place = cls("sqlite", directory, {"db": str(path)}, {"QF_DB": str(path)}, sql)
        place.path = path
        place.location = str(path)
        return place

    @classmethod
    def postgres(cls, database: "Database", directory: pathlib.Path) -> "Place":
        """A database of its own, with no table until a command makes
        them."""
        arguments = {"storage": "postgres", "postgres_url": database.url}
        variables = {"QF_STORAGE": "postgres", "QF_POSTGRES_URL": database.url}
        place = cls("postgres", directory, arguments, variables, database.server.query)
        server = database.server
        place.location = f"postgres://{server.host}:{server.port}/{database.name}"
        return place

    def sql(self, statement: str) -> list[list[str | None]]:
        """Every row of a statement run behind the store's back, each value
        as its text.

        A SQLite file is opened here with Python's own sqlite3, a second
        copy of SQLite in the process beside the one the package carries. Two
        copies in one process each drop the other's locks on a file as they
        close it (`docs/python-reader.md`), which is safe here only because
        the connection lives within this call, a reader holds none between
        its calls, and no other process writes the file meanwhile. A test
        that needs another process at the file uses `Holder` or
        `die_writing`."""
        return [
            [None if value is None else str(value) for value in row] for row in self._sql(statement)
        ]

    def value(self, statement: str) -> str | None:
        ((value,),) = self.sql(statement)
        return value

    def sync(self, exchange: Exchange, symbol: str = "BTCUSDT", interval: str = "1m"):
        """`quantforge data sync` of the exchange's klines for a market,
        into this place: the command creates the store where there is
        none."""
        return sync(exchange, symbol, interval, cwd=self.directory, variables=self.variables)

    def store(self, klines: list[list], symbol: str = "BTCUSDT", interval: str = "1m"):
        """The same, from an exchange that has `klines` for the market and
        answers for as long as the command runs."""
        with Exchange({(symbol, interval): klines}) as exchange:
            return self.sync(exchange, symbol, interval)

    def tables(self) -> int:
        """How many tables the database holds, by its own catalog."""
        if self.backend == "sqlite":
            counted = "SELECT count(*) FROM sqlite_master WHERE type = 'table'"
        else:
            counted = "SELECT count(*) FROM pg_tables WHERE schemaname = current_schema()"
        return int(self.value(counted))


# Another process's part, each run by `python -c` with the path of a
# store's file: Python's own sqlite3 in a process of its own, never in the
# one under test, which carries another copy of SQLite (see `Place.sql`).
HOLD = """
import sqlite3, sys
connection = sqlite3.connect(sys.argv[1], isolation_level=None, timeout=30)
# A rollback journal, under which a writer's lock keeps readers out.
connection.execute("PRAGMA journal_mode=DELETE")
connection.execute("BEGIN EXCLUSIVE")
print("held", flush=True)
sys.stdin.readline()
connection.execute("COMMIT")
connection.close()
"""

DIE_WRITING = """
import json, os, sqlite3, sys
connection = sqlite3.connect(sys.argv[1], isolation_level=None)
mode, statements = sys.argv[2], json.load(sys.stdin)
if mode == "wal":
    # Frames the writer commits stay in the log, and nothing moves them
    # into the database: it is killed before it closes.
    connection.execute("PRAGMA wal_autocheckpoint=0")
    for statement in statements:
        connection.execute(statement)
else:
    # A rollback journal, and a write that spills pages into the database
    # before it commits: the journal it leaves holds what they were.
    connection.execute("PRAGMA journal_mode=DELETE")
    connection.execute("PRAGMA cache_size=1")
    connection.execute("BEGIN")
    for statement in statements:
        connection.execute(statement)
print("written", flush=True)
os._exit(0)
"""


class Holder:
    """Another process holding a SQLite store's file under an exclusive lock,
    after switching it to a rollback journal, until it is let go."""

    def __init__(self, path: pathlib.Path):
        self.process = subprocess.Popen(
            [sys.executable, "-I", "-c", HOLD, str(path)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            text=True,
        )
        assert self.process.stdout.readline() == "held\n"

    def release(self):
        if self.process.poll() is None:
            self.process.stdin.write("\n")
            self.process.stdin.flush()
            assert self.process.wait(30) == 0

    def __enter__(self):
        return self

    def __exit__(self, *raised):
        self.release()


def die_writing(path: pathlib.Path, mode: str, statements: list[str]):
    """Another process writes the statements to a store's file and is
    killed: in `wal` mode after it committed them, so that its frames stay in
    the log; in `journal` mode before it committed, so that its journal
    stays beside the database.

    The statements reach it on its standard input, never its command line:
    on Windows a command line holds at most 32,767 characters, and the
    journal's test writes 300 candles, about 70,000."""
    done = subprocess.run(
        [sys.executable, "-I", "-c", DIE_WRITING, str(path), mode],
        input=json.dumps(statements),
        capture_output=True,
        text=True,
        timeout=120,
    )
    assert (done.returncode, done.stdout) == (0, "written\n"), done.stderr


def candle_row(
    exchange: str, symbol: str, index: int, close: str, trades="NULL", late: int = 0
) -> str:
    """A candle written in SQL behind a store's back, for what no command
    writes yet: the minute `index` after noon of `symbol` on the product
    line `exchange`, every price `close`, opened `late` milliseconds into
    its minute."""
    opened = NOON + index * MINUTE + late
    return (
        "INSERT INTO candles (exchange, symbol, interval, open_time_ms, close_time_ms, open, "
        "high, low, close, volume, trades) "
        f"VALUES ('{exchange}', '{symbol}', '1m', {opened}, {opened + MINUTE - 1}, '{close}', "
        f"'{close}', '{close}', '{close}', '1', {trades})"
    )


if __name__ == "__main__":
    # `python stores.py <sql>` runs a statement on the test server: a quick
    # look at what a test left.
    for row in Server(os.environ[POSTGRES_URL]).query(sys.argv[1]):
        print(row)
