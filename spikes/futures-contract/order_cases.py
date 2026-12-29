#!/usr/bin/env python3
"""What Binance's futures answer when an order is placed, cancelled or read
back, and what the shared futures contract holds of each answer: an
independent model of the adapter's orders, and of an intent that is carried
through the ledger on them.

It writes the cases the Rust adapter and the ledger are held to:

    python3 -I spikes/futures-contract/order_cases.py --write tests/fixtures/binance_futures_order_cases.json

A case is one call of a port: the requests it must send, in order, each with
the answer Binance gives, and what the call must come to. A scenario is one
position's life, step by step: an entry, what the venue made of it, a close,
a cancel, an operator's own order in between, each with the requests it must
send, what it comes to, and where the signal's intent then stands. The venue
of a scenario is a small exchange of this script's own, which holds a
position in one-way mode and refuses whatever a reduce-only order may not do.

Every answer follows the response examples of Binance's pages, read on the
day `READ` names, since no key was used: the fields and their spellings are
the pages', and the figures are made up to fit each other. Nothing here is a
credential, and no row comes from the Rust.

Standard library only. Run it with `python3 -I`, from the repository root.
"""

import argparse
import collections
import decimal
import json
import re
import sys
import urllib.parse

FIXTURE_FORMAT = 1

READ = "2026-12-28"

# What the other oracle of this directory says each error code means.
ERRORS = "tests/fixtures/binance_futures_errors.json"

CATALOG = "https://developers.binance.com/en/docs/catalog/"
USDM = CATALOG + "core-trading-derivatives-trading-usd-s-m-futures/api/rest-api/"
COINM = CATALOG + "core-trading-derivatives-trading-coin-m-futures/api/rest-api/"
DOCS = "https://developers.binance.com/docs/derivatives/"

# Each page that was read, what it gives here, and the day it says it was last
# modified, where it states one.
PAGES = [
    (USDM + "trade", "New Order, Query Order, Cancel Order, Current All Open Orders and Account Trade List of "
     "USD-M: paths, weights, parameters and response examples", None),
    (COINM + "trade", "the same five of COIN-M, whose trade list weighs 5 since the integration", None),
    (DOCS + "usds-margined-futures/common-definition", "the seven order statuses of USD-M, and its response types",
     "2026-12-28"),
    (DOCS + "coin-margined-futures/common-definition", "the five order statuses COIN-M's page lists", "2026-12-28"),
    ("https://developers.binance.com/en/docs/products/derivatives-trading-coin-futures/"
     "Important-CM-UM-Integration-Notice", "C.1: an order's, a change's and a cancel's immediate answer carries no "
     "avgPrice and no cumQuote or cumBase on either line; fills are read from the order or from userTrades. C.8: "
     "COIN-M's userTrades weighs 5. A.2: self-trade prevention follows USD-M's on both lines", "2026-12-28"),
]

# Binance's own client, whose endpoint definitions link the pages above and
# whose tests carry each page's response example: the examples were taken
# from it, at this commit.
CONNECTOR = {
    "repository": "https://github.com/binance/binance-connector-python",
    "commit": "4a34b44f75c38919b5f0e01988727b61146e313b",
}

# What each line is sent or asked, with the request weight its page states,
# and how many new orders it counts as.
REQUESTS = {
    "linear": {
        "place": {"method": "POST", "path": "fapi/v1/order", "weight": 0, "orders": 1},
        "cancel": {"method": "DELETE", "path": "fapi/v1/order", "weight": 1, "orders": 0},
        "order": {"method": "GET", "path": "fapi/v1/order", "weight": 1, "orders": 0},
        "trades": {"method": "GET", "path": "fapi/v1/userTrades", "weight": 5, "orders": 0},
        "open_orders": {"method": "GET", "path": "fapi/v1/openOrders", "weight": 1, "orders": 0},
        "positions": {"method": "GET", "path": "fapi/v3/positionRisk", "weight": 5, "orders": 0},
        "symbol_config": {"method": "GET", "path": "fapi/v1/symbolConfig", "weight": 5, "orders": 0},
    },
    "inverse": {
        "place": {"method": "POST", "path": "dapi/v1/order", "weight": 0, "orders": 1},
        "cancel": {"method": "DELETE", "path": "dapi/v1/order", "weight": 1, "orders": 0},
        "order": {"method": "GET", "path": "dapi/v1/order", "weight": 1, "orders": 0},
        "trades": {"method": "GET", "path": "dapi/v1/userTrades", "weight": 5, "orders": 0},
        "open_orders": {"method": "GET", "path": "dapi/v1/openOrders", "weight": 1, "orders": 0},
        "positions": {"method": "GET", "path": "dapi/v1/positionRisk", "weight": 1, "orders": 0},
        "account": {"method": "GET", "path": "dapi/v1/account", "weight": 5, "orders": 0},
    },
}

# What the pages say of the account's trades: at most this many in one
# answer, of at most seven days, both ends of a span being part of it.
TRADES_PER_PAGE = 1000
TRADES_SPAN_MS = 7 * 86_400_000 - 1

# An order that ended without a fill is found for three days, and any other
# for ninety.
UNFILLED_ORDER_KEPT_MS = 3 * 86_400_000

# The statuses the two pages list, and what each is in the shared contract.
# COIN-M's page lists the first, second, third, fourth and sixth alone; one
# back end has served both lines since the integration, so every one is read
# on either.
STATUSES = {
    "NEW": "New",
    "PARTIALLY_FILLED": "PartiallyFilled",
    "FILLED": "Filled",
    "CANCELED": {"Canceled": "Unattributed"},
    "REJECTED": "Rejected",
    "EXPIRED": "Expired",
    "EXPIRED_IN_MATCH": "Expired",
}
LISTED = {
    "linear": list(STATUSES),
    "inverse": ["NEW", "PARTIALLY_FILLED", "FILLED", "CANCELED", "EXPIRED"],
}

# The refusal of a new order whose client ID an open order already carries.
DUPLICATE_CLIENT_ORDER_ID = -4116

# The kinds of failure that say the venue executed nothing. Every other kind
# leaves open whether an order stands.
NOTHING_EXECUTED = {"invalid_request", "missing_credentials", "unauthorized", "clock_skew", "rate_limited",
                    "unavailable", "unknown_symbol", "unknown_order", "insufficient_balance", "rule_violation",
                    "rejected"}

EXCHANGE = {"linear": "BinanceLinear", "inverse": "BinanceInverse"}

# What the clock of a case reads before any answer, and how far each answer
# moves it on: so that a time a call stamps says after which answer it was
# read.
NOW_MS = 1800000020000
TICK_MS = 1000

# How many times a request goes at most, and the pauses between its sends.
MAX_SENDS = 3

NOTE = (
    "What Binance's futures answer when an order is placed, cancelled or read back, and what the shared "
    "contract holds of it, by spikes/futures-contract/order_cases.py. Every answer follows the response examples "
    "of the pages read on the day `read` names, with made-up figures: no key was used. A case's clock reads "
    "`now_ms` before any answer and `tick_ms` more after each answer but a clock's. A scenario's clock reads "
    "each step's `at_ms`. Nothing here is a credential, and no row comes from the Rust."
)

D = decimal.Decimal


class Unreadable(Exception):
    """An answer the shared contract cannot hold."""


class Refusal(Exception):
    """What a call fails with, by the kind every exchange's errors share."""

    def __init__(self, kind):
        super().__init__(kind)
        self.kind = kind


# Reading an amount. Binance writes one as a string of digits, with a sign
# and a fraction where it has them, and it is kept digit for digit.

DECIMAL = re.compile(r"-?[0-9]+(\.[0-9]+)?\Z")


def amount(value):
    if not isinstance(value, str) or not DECIMAL.match(value):
        raise Unreadable(f"{value!r} is no amount")
    exact = format(D(value), "f")
    return exact.lstrip("-") if D(value) == 0 else exact


def whole(value):
    """A whole JSON number at or above zero, as an order's and a trade's IDs
    and times are."""
    if isinstance(value, bool) or not isinstance(value, int) or value < 0:
        raise Unreadable(f"{value!r} is no whole number")
    return value


def text(row, name):
    if not isinstance(row, dict) or not isinstance(row.get(name), str):
        raise Unreadable(f"no {name}")
    return row[name]


def asset(code):
    if not isinstance(code, str) or not code.strip() or any(c.isspace() for c in code):
        raise Unreadable(f"{code!r} is no asset")
    return "".join(c.upper() if c.isascii() else c for c in code)


def money(value, code):
    return {"amount": amount(value), "asset": asset(code)}


def quantity(line, value):
    """An amount in the unit its line trades in: base asset, or whole
    contracts."""
    exact = amount(value)
    if D(exact) < 0:
        raise Unreadable(f"a quantity of {exact}")
    if line == "inverse":
        if D(exact) != D(exact).to_integral_value():
            raise Unreadable(f"{exact} is no count of whole contracts")
        return {"Contracts": exact}
    return {"Base": exact}


def size_of(stored):
    """The number in a stored quantity."""
    return D(next(iter(stored.values())))


def positive(value, what):
    exact = amount(value)
    if D(exact) <= 0:
        raise Unreadable(f"{what} of {exact}")
    return exact


def instrument_id(line, symbol, settle):
    return {"exchange": EXCHANGE[line], "symbol": symbol, "settle": asset(settle)}


SIDES = {"BUY": "Buy", "SELL": "Sell"}
OPENS = {"Long": "BUY", "Short": "SELL"}
CLOSES = {"Long": "SELL", "Short": "BUY"}


def one_way(row):
    """Refuses what only an account in hedge mode has."""
    if text(row, "positionSide") != "BOTH":
        raise Unreadable("an order, a trade or a position of one side: the account is in hedge mode")


def origin_of(client_id):
    """Who placed an order: Binance writes the client ID itself where it
    liquidates or deleverages a position."""
    if client_id.startswith("autoclose-"):
        return "Liquidation"
    if client_id.startswith("adl_autoclose"):
        return "Adl"
    return "Client"


# The model: what each answer is in the shared contract.


def named(answer, symbol, client_id):
    """The order an acknowledgement names, which must be the one that was
    sent. Nothing else of it is read: neither a status nor a quantity."""
    found = (text(answer, "symbol"), text(answer, "clientOrderId"))
    order_id = whole(answer.get("orderId"))
    if found != (symbol, client_id):
        raise Unreadable(f"it names {found}")
    return str(order_id)


def read_order(line, instrument, row):
    """An order as a query reports it."""
    if not isinstance(row, dict):
        raise Unreadable("no order")
    symbol, client_id = text(row, "symbol"), text(row, "clientOrderId")
    order_id, updated = whole(row.get("orderId")), whole(row.get("updateTime"))
    side_word, status_word = text(row, "side"), text(row, "status")
    one_way(row)
    if not isinstance(row.get("reduceOnly"), bool):
        raise Unreadable("no reduceOnly")
    requested, filled = quantity(line, row.get("origQty")), quantity(line, row.get("executedQty"))
    average = None
    if "avgPrice" in row and row["avgPrice"] is not None:
        average = amount(row["avgPrice"])
    if symbol != instrument["symbol"]:
        raise Unreadable(f"an order of {symbol}")
    if status_word not in STATUSES:
        raise Unreadable(f"a status {status_word!r}")
    if status_word in ("PARTIALLY_FILLED", "FILLED") and size_of(filled) == 0:
        raise Unreadable(f"{status_word} with nothing filled")
    if average is not None and D(average) < 0:
        raise Unreadable("an average price below zero")
    if side_word not in SIDES:
        raise Unreadable(f"a side {side_word!r}")
    return {
        "instrument": instrument,
        "venue_order_id": str(order_id),
        "client_id": client_id or None,
        "side": SIDES[side_word],
        "reduce_only": row["reduceOnly"],
        "origin": origin_of(client_id),
        "status": STATUSES[status_word],
        "requested": requested,
        "filled": filled,
        # Binance writes 0 until something fills: that is no price.
        "average_price": None if average is None or D(average) == 0 else average,
        "source": "Query",
        "updated_at_ms": updated,
    }


def read_trade(line, instrument, row):
    """One of the account's trades: when it was made, Binance's number for
    it, and the fill."""
    if not isinstance(row, dict):
        raise Unreadable("no trade")
    symbol, side_word = text(row, "symbol"), text(row, "side")
    trade_id, order_id, made = whole(row.get("id")), whole(row.get("orderId")), whole(row.get("time"))
    one_way(row)
    figures = {name: amount(row.get(name)) for name in ("price", "qty", "commission", "realizedPnl")}
    fee_asset, margin_asset = asset(row.get("commissionAsset")), asset(row.get("marginAsset"))
    if symbol != instrument["symbol"]:
        raise Unreadable(f"a trade of {symbol}")
    if margin_asset != instrument["settle"]:
        raise Refusal("invalid_request")
    held = quantity(line, figures["qty"])
    if size_of(held) == 0:
        raise Unreadable("a trade of nothing")
    if side_word not in SIDES:
        raise Unreadable(f"a side {side_word!r}")
    fill = {
        "trade_id": str(trade_id),
        "venue_order_id": str(order_id),
        # A trade names its order by Binance's ID alone.
        "client_id": None,
        "instrument": instrument,
        "origin": "Client",
        "side": SIDES[side_word],
        "price": positive(figures["price"], "a price"),
        "quantity": held,
        "fee": {"amount": figures["commission"], "asset": fee_asset},
        "realized_pnl": {"amount": figures["realizedPnl"], "asset": margin_asset},
        "time_ms": made,
        "source": "Query",
    }
    return made, trade_id, fill


def held_now(line, instrument, rows):
    """What a line's rows of positions say the account holds of
    `instrument`: its side and its size as Binance wrote it, or None where
    it is flat."""
    if not isinstance(rows, list):
        raise Unreadable("no list of positions")
    for row in rows:
        one_way(row)
        for name in ("positionAmt", "entryPrice", "markPrice", "unRealizedProfit", "liquidationPrice",
                     "isolatedMargin"):
            amount(row.get(name))
    row = next((row for row in rows if row["symbol"] == instrument["symbol"]), None)
    if line == "linear":
        if row is None:
            return None
        if asset(row.get("marginAsset")) != instrument["settle"]:
            raise Refusal("invalid_request")
    elif row is None:
        raise Refusal("unknown_symbol")
    held = amount(row["positionAmt"])
    if D(held) == 0:
        return None
    size = quantity(line, held.lstrip("-"))
    return ("Short" if D(held) < 0 else "Long"), size


# The venue of a case: the answers it gives, and what was asked of it.


class Venue:
    def __init__(self, line, answers, errors):
        self.line = line
        self.answers = list(answers)
        self.errors = errors
        self.asked = []

    def clock(self):
        return NOW_MS + TICK_MS * len(self.asked)

    def send(self, role, params):
        """One send of the request `role` names: its answer, or the kind it
        is refused with."""
        at = REQUESTS[self.line][role]
        query = "&".join(f"{name}={urllib.parse.quote(str(value), safe='-._~')}" for name, value in params)
        wanted = (at["method"], at["path"], query)
        for index, given in enumerate(self.answers):
            if (given["method"], given["path"], given["query"]) == wanted:
                del self.answers[index]
                break
        else:
            raise AssertionError(f"the case answers no {' '.join(wanted[:2])}?{query}")
        self.asked.append({"host": "rest", "method": at["method"], "path": "/" + at["path"], "query": query,
                           "signed": True, "status": given["status"], "answer": given["answer"]})
        if given["status"] == 200:
            return given["answer"]
        raise Refusal(kind_of(self.errors, self.line, given["status"], given["answer"]))

    def ask(self, role, params, effect="read", lane="ordinary"):
        """The request, sent again where Binance says it did nothing and what
        it does may go again: a read, and an order of the protective lane,
        which opens nothing. A cancel never does: it names its order by the
        client ID alone, which Binance holds unique among open orders only,
        so by the time it went again that ID could name a later order."""
        for sends in range(1, MAX_SENDS + 1):
            try:
                return self.send(role, params)
            except Refusal as refusal:
                again = refusal.kind == "unavailable" and effect != "cancel" \
                    and not (effect == "order" and lane != "protective")
                again = again or (effect == "read" and refusal.kind == "outcome_unknown")
                if not again or sends == MAX_SENDS:
                    raise


def says(body_text, body):
    """Whether `body_text`, an answer's body as it was sent, is the JSON `body`."""
    try:
        return json.loads(body_text) == body
    except ValueError:
        return False


def kind_of(errors, line, status, body):
    """What a refusal means: the kind its line's error page gives the code,
    and for a server error, which its status and wording decide on both
    lines, the kind the errors' own oracle gives that answer."""
    if status >= 500:
        kinds = [answer["kind"] for answer in errors["answers"]
                 if answer["status"] == status and says(answer["body"], body)]
        assert len(kinds) == 1, f"a {status} the errors' oracle does not model: {body}"
        return kinds[0]
    assert status in (400, 401), f"a refusal the cases do not model: {status}"
    if body["code"] == -2011 and "unknown order sent" in body["msg"].lower():
        return "unknown_order"
    for code, _, _, kind in errors["codes"][line]:
        if code == body["code"]:
            return kind
    # A code its line's page does not list is no refusal.
    return "other"


# The calls: what each asks, in order, and what it comes to.


def line_of(instrument, venue):
    if instrument["exchange"] != EXCHANGE[venue.line]:
        raise Refusal("invalid_request")
    return venue.line


def place(venue, lane, instrument, side_word, amount_text, client_id, reduce_only):
    """One market order of one-way mode, acknowledged: the order's own
    name is all that is read of the answer."""
    params = [("symbol", instrument["symbol"]), ("side", side_word), ("positionSide", "BOTH"),
              ("type", "MARKET"), ("quantity", amount_text)]
    if reduce_only:
        params.append(("reduceOnly", "true"))
    params += [("newClientOrderId", client_id), ("newOrderRespType", "ACK")]
    try:
        answer = venue.ask("place", params, effect="order", lane=lane)
        order_id = named(answer, instrument["symbol"], client_id)
    except Unreadable:
        # Binance answered, and not with a refusal: the order may stand.
        raise Refusal("outcome_unknown")
    except Refusal as refusal:
        refused = venue.asked[-1]["answer"]
        if isinstance(refused, dict) and refused.get("code") == DUPLICATE_CLIENT_ORDER_ID:
            # An order under the ID exists: it is looked up, never taken for
            # a refusal of this one.
            raise Refusal("outcome_unknown")
        raise refusal
    return {"client_order_id": client_id, "venue_order_id": order_id, "acknowledged_at_ms": venue.clock()}


def call_submit_entry(venue, case):
    instrument, order = case["instrument"], case["order"]
    line_of(instrument, venue)
    if case["lane"] != "ordinary" or order.get("attached_stop") is not None:
        raise Refusal("invalid_request")
    return {"ok": place(venue, case["lane"], instrument, OPENS[order["side"]], order["quantity"],
                        order["client_order_id"], False)}


def positions_of(venue, instrument, lane):
    line = line_of(instrument, venue)
    by = [("symbol", instrument["symbol"])] if line == "linear" else [("marginAsset", instrument["settle"])]
    return venue.ask("positions", by, lane=lane)


def call_submit_close(venue, case):
    instrument, order = case["instrument"], case["order"]
    line = line_of(instrument, venue)
    if case["lane"] != "protective":
        raise Refusal("invalid_request")
    try:
        held = held_now(line, instrument, positions_of(venue, instrument, case["lane"]))
    except Unreadable:
        # Nothing was sent, and what Binance answered is no one-way position.
        raise Refusal("rejected")
    except Refusal as refusal:
        # Nothing was sent: a kind that leaves that open is not passed on.
        raise Refusal(refusal.kind if refusal.kind in NOTHING_EXECUTED else "unavailable")
    if held is None or held[0] != order["closes"]:
        raise Refusal("rejected")
    still = next(iter(held[1].values()))
    # No more than is still held, as Binance wrote it.
    sent = still if D(order["quantity"]) > D(still) else order["quantity"]
    return {"ok": place(venue, case["lane"], instrument, CLOSES[order["closes"]], sent,
                        order["client_order_id"], True),
            "sent_quantity": sent}


def call_cancel_order(venue, case):
    instrument, client_id = case["instrument"], case["client_order_id"]
    line_of(instrument, venue)
    params = [("symbol", instrument["symbol"]), ("origClientOrderId", client_id)]
    try:
        named(venue.ask("cancel", params, effect="cancel", lane=case["lane"]), instrument["symbol"], client_id)
    except Unreadable:
        raise Refusal("outcome_unknown")
    return {"ok": "cancelled"}


def call_order(venue, case):
    instrument, client_id = case["instrument"], case["client_order_id"]
    line = line_of(instrument, venue)
    params = [("symbol", instrument["symbol"]), ("origClientOrderId", client_id)]
    try:
        row = venue.ask("order", params, lane=case["lane"])
    except Refusal as refusal:
        if refusal.kind != "unknown_order":
            raise
        return {"ok": {"NotFound": {"queried_at_ms": venue.clock()}}}
    order = read_order(line, instrument, row)
    if order["client_id"] != client_id:
        raise Unreadable("another order")
    return {"ok": {"Found": order}}


def call_open_orders(venue, case):
    instrument = case["instrument"]
    line = line_of(instrument, venue)
    rows = venue.ask("open_orders", [("symbol", instrument["symbol"])], lane=case["lane"])
    if not isinstance(rows, list):
        raise Unreadable("no list of orders")
    return {"ok": [read_order(line, instrument, row) for row in rows]}


def fills_of(ask, line, instrument, start, end):
    """Every trade of a window, oldest first. `ask(start, end)` is one
    request for a span of at most seven days, and an answer that comes full
    is read again as two halves: nothing says which trades a full answer
    leaves out."""
    spans = collections.deque()
    while True:
        last = min(start + TRADES_SPAN_MS, end)
        spans.append((start, last))
        if last >= end:
            break
        start = last + 1
    found, seen = [], set()
    while spans:
        first, last = spans.popleft()
        rows = ask(first, last)
        if not isinstance(rows, list) or len(rows) > TRADES_PER_PAGE:
            raise Unreadable("no list of trades, or more than were asked for")
        if len(rows) == TRADES_PER_PAGE:
            if first == last:
                raise Unreadable("a millisecond that fills an answer")
            middle = first + (last - first) // 2
            spans.appendleft((middle + 1, last))
            spans.appendleft((first, middle))
            continue
        for row in rows:
            made, trade_id, fill = read_trade(line, instrument, row)
            if not first <= made <= last:
                raise Unreadable("a trade outside the span")
            if trade_id in seen:
                raise Unreadable("a trade twice")
            seen.add(trade_id)
            found.append((made, trade_id, fill))
    return [fill for _, _, fill in sorted(found, key=lambda trade: trade[:2])]


def call_fills(venue, case):
    instrument, window = case["instrument"], case["window"]
    line = line_of(instrument, venue)

    def ask(first, last):
        params = [("symbol", instrument["symbol"]), ("startTime", first), ("endTime", last),
                  ("limit", TRADES_PER_PAGE)]
        return venue.ask("trades", params, lane=case["lane"])

    return {"ok": fills_of(ask, line, instrument, window["start_ms"], window["end_ms"])}


CALLS = {
    "submit_entry": call_submit_entry,
    "submit_close": call_submit_close,
    "cancel_order": call_cancel_order,
    "order": call_order,
    "open_orders": call_open_orders,
    "fills": call_fills,
}

# The instruments of the cases, and what each trades in.
SOL = instrument_id("linear", "SOLUSDT", "USDT")
BTC = instrument_id("linear", "BTCUSDT", "USDT")
LIFE = instrument_id("linear", "币安人生USDT", "USDT")
BTC_COIN = instrument_id("inverse", "BTCUSD_PERP", "BTC")
ETH_COIN = instrument_id("inverse", "ETHUSD_PERP", "ETH")

# The account the cases' route was opened for, and the tag of its profile,
# which every client order ID of the cases carries.
ACCOUNT = "9001234"
OWNER = "k3x9p2"

DIGITS = "0123456789abcdefghijklmnopqrstuvwxyz"


def base36(value):
    digits = ""
    while True:
        digits = DIGITS[value % 36] + digits
        value //= 36
        if value == 0:
            return digits


def client_order_id(operation, leg, attempt=1, epoch=1):
    """Layout 1 of QuantForge's client order IDs."""
    return f"qf1-{OWNER}-{base36(epoch)}-{base36(operation)}-{leg}{base36(attempt)}"


UNKNOWN = {"code": -1000, "msg": "Unknown error, please check your request or try again later."}
NOT_DONE = {"code": 0, "msg": "Service Unavailable."}
NO_KEY = {"code": -2015, "msg": "Invalid API-key, IP, or permissions for action."}
NO_SUCH_ORDER = {"code": -2013, "msg": "Order does not exist."}


def given(line, role, body, params=(), status=200):
    """One answer of a case's venue, to the request `role` names on `line`."""
    at = REQUESTS[line][role]
    query = "&".join(f"{name}={urllib.parse.quote(str(value), safe='-._~')}" for name, value in params)
    return {"method": at["method"], "path": at["path"], "query": query, "status": status, "answer": body}


def order_params(instrument, side_word, amount_text, client_id, reduce_only=False):
    params = [("symbol", instrument["symbol"]), ("side", side_word), ("positionSide", "BOTH"),
              ("type", "MARKET"), ("quantity", amount_text)]
    if reduce_only:
        params.append(("reduceOnly", "true"))
    return params + [("newClientOrderId", client_id), ("newOrderRespType", "ACK")]


def by_id(instrument, client_id):
    return [("symbol", instrument["symbol"]), ("origClientOrderId", client_id)]


def window_params(instrument, start, end):
    return [("symbol", instrument["symbol"]), ("startTime", start), ("endTime", end), ("limit", TRADES_PER_PAGE)]


# What each endpoint answers, as its page's example has it.


def pair_of(symbol):
    return symbol.split("_")[0] if "_" in symbol else symbol


def acknowledged(line, instrument, order_id, client_id, side_word, amount_text, reduce_only=False,
                 status="NEW", updated=1566818724722):
    """The immediate answer to a new order or to a cancel, which since the
    integration carries no average price and no cumulative value."""
    body = {"clientOrderId": client_id, "cumQty": "0", "executedQty": "0", "orderId": order_id,
            "origQty": amount_text, "price": "0", "reduceOnly": reduce_only, "side": side_word,
            "positionSide": "BOTH", "status": status, "stopPrice": "0", "closePosition": False,
            "symbol": instrument["symbol"], "timeInForce": "GTC", "type": "MARKET", "origType": "MARKET",
            "updateTime": updated, "workingType": "CONTRACT_PRICE", "priceProtect": False, "priceMatch": "NONE",
            "selfTradePreventionMode": "EXPIRE_MAKER"}
    if line == "linear":
        body["goodTillDate"] = 0
    else:
        body["pair"] = pair_of(instrument["symbol"])
    return body


def reported(line, instrument, order_id, client_id, side_word, asked, filled, status, average,
             reduce_only=False, created=1579276756075, updated=1579276756075, kind="MARKET"):
    """An order as a query reports it, with the average price and the
    cumulative value an acknowledgement no longer has."""
    body = {"avgPrice": average, "clientOrderId": client_id, "executedQty": filled, "orderId": order_id,
            "origQty": asked, "origType": kind, "price": "0", "reduceOnly": reduce_only, "side": side_word,
            "positionSide": "BOTH", "status": status, "stopPrice": "0", "closePosition": False,
            "symbol": instrument["symbol"], "time": created, "timeInForce": "GTC", "type": kind,
            "updateTime": updated, "workingType": "CONTRACT_PRICE", "priceProtect": False, "priceMatch": "NONE",
            "selfTradePreventionMode": "EXPIRE_MAKER"}
    if line == "linear":
        body.update({"cumQuote": "0" if average is None else places(D(filled) * D(average), 5),
                     "goodTillDate": 0})
    else:
        body.update({"cumBase": "0", "pair": pair_of(instrument["symbol"])})
    if average is None:
        del body["avgPrice"]
    return body


def places(value, count=8):
    return format(D(value).quantize(D(1).scaleb(-count), rounding=decimal.ROUND_HALF_EVEN), "f")


def traded(line, instrument, trade_id, order_id, side_word, price_text, amount_text, fee, realized, made,
           position_side="BOTH", margin_asset=None, fee_asset=None):
    """A row of the account's trades."""
    settle = instrument["settle"]
    row = {"symbol": instrument["symbol"], "id": trade_id, "orderId": order_id,
           "pair": pair_of(instrument["symbol"]), "side": side_word, "price": price_text, "qty": amount_text,
           "realizedPnl": realized, "marginAsset": margin_asset or settle, "commission": fee,
           "commissionAsset": fee_asset or settle, "time": made, "positionSide": position_side,
           "buyer": side_word == "BUY", "maker": False}
    if line == "linear":
        row.update({"quoteQty": places(D(price_text) * D(amount_text), 5), "baseQty": "0"})
    else:
        row.update({"quoteQty": "0", "baseQty": places(D(amount_text) * 100 / D(price_text))})
    return row


def um_position(instrument, held, entry, mark, side="BOTH", margin_asset=None):
    notional = D(held) * D(mark)
    unrealized = D(held) * (D(mark) - D(entry))
    initial = abs(notional) / 5
    return {"symbol": instrument["symbol"], "positionSide": side, "positionAmt": held, "entryPrice": entry,
            "breakEvenPrice": entry, "markPrice": places(mark), "unRealizedProfit": places(unrealized),
            "liquidationPrice": "0", "isolatedMargin": "0", "notional": places(notional),
            "marginAsset": margin_asset or instrument["settle"], "isolatedWallet": "0",
            "initialMargin": places(initial), "maintMargin": places(abs(notional) * D("0.004")),
            "positionInitialMargin": places(initial), "openOrderInitialMargin": "0", "adl": 2,
            "bidNotional": "0", "askNotional": "0", "updateTime": 1720736417660}


def cm_position(instrument, held, entry, mark, face, side="BOTH"):
    flat = D(held) == 0
    unrealized = D(0) if flat else D(held) * face * (1 / D(entry) - 1 / D(mark))
    return {"symbol": instrument["symbol"], "positionAmt": held, "entryPrice": entry, "breakEvenPrice": entry,
            "markPrice": places(mark), "unRealizedProfit": places(unrealized), "liquidationPrice": "0",
            "leverage": "20", "maxQty": "50", "marginType": "cross", "isolatedMargin": "0.00000000",
            "isAutoAddMargin": "false", "positionSide": side, "updateTime": 0}


def CASES():
    """Every case, before it is run: its call, and the answers of its venue."""
    cases = []

    def case(name, what, line, call, venue, instrument, lane=None, **arguments):
        lane = lane or {"submit_entry": "ordinary", "submit_close": "protective",
                        "cancel_order": "protective"}.get(call, "ordinary")
        cases.append({"name": name, "what": what, "line": line, "environment": "demo", "call": call,
                      "lane": lane, "account": ACCOUNT, "instrument": instrument, "venue": venue, **arguments})

    def entry(side, amount_text, operation, stop=None):
        order = {"side": side, "quantity": amount_text, "client_order_id": client_order_id(operation, "e")}
        if stop is not None:
            order["attached_stop"] = stop
        return order

    def close(closes, amount_text, operation, attempt=1):
        return {"closes": closes, "quantity": amount_text,
                "client_order_id": client_order_id(operation, "c", attempt)}

    # A market entry, LONG and SHORT, in each line's own unit.
    opened = [
        ("linear", "long", SOL, "Long", "4.38", "base asset: 4.38 SOL, on its step of 0.01"),
        ("linear", "short", BTC, "Short", "0.039", "base asset: 0.039 BTC, on its step of 0.001"),
        ("inverse", "long", BTC_COIN, "Long", "135", "whole contracts: 135, each worth 100 USD"),
        ("inverse", "short", ETH_COIN, "Short", "100", "whole contracts: 100, each worth 10 USD"),
    ]
    for number, (line, word, held, side, size, unit) in enumerate(opened):
        order = entry(side, size, 7 + number)
        sent = order_params(held, OPENS[side], size, order["client_order_id"])
        case(f"{line}-{word}-entry", f"A {side.upper()} entry is one market order of one-way mode, in {unit}: its "
             "answer is an acknowledgement, which names the order and says nothing of a fill",
             line, "submit_entry",
             [given(line, "place", acknowledged(line, held, 8389765519 + number, order["client_order_id"],
                                                OPENS[side], size), sent)], held, order=order)
    order = entry("Long", "4.38", 7)
    sol_sent = order_params(SOL, "BUY", "4.38", order["client_order_id"])
    as_before = acknowledged("linear", SOL, 8389765519, order["client_order_id"], "BUY", "4.38", status="FILLED")
    as_before.update({"avgPrice": "0.00000", "cumQuote": "0", "cumQty": "4.38", "executedQty": "4.38"})
    case("entry-acknowledged-with-the-fields-binance-removed", "An acknowledgement that still states an average "
         "price of 0, a cumulative value and a filled quantity is the same acknowledgement: none of them is read, "
         "so none is a fill at a price of zero", "linear", "submit_entry",
         [given("linear", "place", as_before, sol_sent)], SOL, order=order)
    life = entry("Long", "1200", 9)
    case("entry-of-a-symbol-outside-ascii", "A symbol outside ASCII is percent-encoded once, as UTF-8, in the query "
         "that is signed and sent", "linear", "submit_entry",
         [given("linear", "place", acknowledged("linear", LIFE, 31, life["client_order_id"], "BUY", "1200"),
                order_params(LIFE, "BUY", "1200", life["client_order_id"]))], LIFE, order=life)

    # An entry whose outcome is not known is never told as a refusal.
    coin = entry("Short", "100", 10)
    coin_sent = order_params(ETH_COIN, "SELL", "100", coin["client_order_id"])
    for line, held, order, sent in (("linear", SOL, entry("Long", "4.38", 7), sol_sent),
                                    ("inverse", ETH_COIN, coin, coin_sent)):
        case(f"{line}-entry-whose-answer-is-lost", "An answer that leaves open whether Binance took the order is "
             "an unknown outcome: the order is looked up, and never sent again", line, "submit_entry",
             [given(line, "place", UNKNOWN, sent, 503)], held, order=order)
        case(f"{line}-entry-under-a-client-id-an-open-order-carries", "Binance refuses a client ID an open order "
             "already carries: an order stands under it, so this is no refusal of the entry, and the order is "
             "looked up" + ("" if line == "linear" else ". COIN-M's page lists no such code: one its page does "
                            "not list is no refusal either"), line, "submit_entry",
             [given(line, "place", {"code": DUPLICATE_CLIENT_ORDER_ID, "msg": "clientOrderId is duplicated"},
                    sent, 400)], held, order=order)
    order = entry("Long", "4.38", 7)
    case("entry-that-times-out-behind-binance", "A timeout behind Binance's own servers leaves the send and the "
         "execution unknown", "linear", "submit_entry",
         [given("linear", "place", {"code": -1007, "msg": "Timeout waiting for response from backend server. "
                                    "Send status unknown; execution status unknown."}, sol_sent, 400)],
         SOL, order=order)
    another = acknowledged("linear", SOL, 8389765519, client_order_id(6, "e"), "BUY", "4.38")
    case("entry-whose-acknowledgement-names-another-order", "Binance answered that it took an order, and names "
         "another: what became of this one is unknown", "linear", "submit_entry",
         [given("linear", "place", another, sol_sent)], SOL, order=order)
    unnamed = acknowledged("linear", SOL, "8389765519", order["client_order_id"], "BUY", "4.38")
    case("entry-whose-acknowledgement-cannot-be-read", "An order ID that is text where a whole number belongs is "
         "an answer that cannot be read, and no refusal: the order may stand", "linear", "submit_entry",
         [given("linear", "place", unnamed, sol_sent)], SOL, order=order)

    # What Binance refuses is refused for good, and sent once.
    refusals = [
        ("for-want-of-margin", -2019, "Margin is insufficient.", "The account's margin is Binance's to hold as "
         "the order arrives"),
        ("below-the-minimum-notional", -4164, "Order's notional must be no smaller than 5.0 (unless you choose "
         "reduce only)", "So is the minimum notional, at the price of that moment"),
        ("above-the-market-maximum", -4005, "Quantity greater than max quantity.", "And the market-order maximum, "
         "which changes"),
        ("above-the-leverage-bracket", -2027, "Exceeded the maximum allowable position at current leverage.",
         "And the position the leverage allows"),
        ("of-an-account-in-hedge-mode", -4061, "Order's position side does not match user's setting.",
         "An account in hedge mode takes no order of one-way mode, so nothing opens on it"),
    ]
    for word, code, message, what in refusals:
        case(f"entry-binance-refuses-{word}", f"{what}: its refusal is final, and the entry is not sent again",
             "linear", "submit_entry", [given("linear", "place", {"code": code, "msg": message}, sol_sent, 400)],
             SOL, order=order)
    case("entry-binance-says-it-did-not-take", "An entry Binance answers as not taken fails with that answer, "
         "once: the prices and the age it was decided on are its caller's to check again", "linear",
         "submit_entry", [given("linear", "place", NOT_DONE, sol_sent, 503)], SOL, order=order)
    case("inverse-entry-binance-refuses-for-want-of-margin", "COIN-M refuses in its own page's codes", "inverse",
         "submit_entry", [given("inverse", "place", {"code": -2019, "msg": "Margin is insufficient."}, coin_sent,
                                400)], ETH_COIN, order=coin)

    # What is refused before anything is sent.
    for lane in ("protective", "monitoring"):
        case(f"entry-in-the-{lane}-lane", "An entry goes in the ordinary lane alone: the protective lane's "
             "orders are taken to open nothing, and are held back by nothing of QuantForge's own", "linear",
             "submit_entry", [], SOL, lane=lane, order=order)
    case("entry-with-a-stop-attached", "Binance attaches no stop to an entry: one that asks for it is not sent",
         "linear", "submit_entry", [], SOL,
         order=entry("Long", "4.38", 7, stop={"trigger_price": "200.00", "basis": "Mark"}))
    case("entry-of-another-lines-instrument", "A line is sent no order of the other's instrument", "linear",
         "submit_entry", [], BTC_COIN, order=entry("Long", "135", 9))

    # A reduce-only close, held to what is still held.
    held_rows = {
        "linear long": [um_position(SOL, "4.38", "234.2300", "236.10")],
        "linear short": [um_position(BTC, "-0.039", "84123.40", "83990.10")],
        "inverse long": [cm_position(BTC_COIN, "135", "84123.4", "84500.00", 100),
                         cm_position(instrument_id("inverse", "BTCUSD_260626", "BTC"), "0", "0.0", "0", 100)],
        "inverse short": [cm_position(ETH_COIN, "-100", "3012.34", "2998.10", 10)],
    }

    def read_first(line, held, rows, status=200):
        by = [("symbol", held["symbol"])] if line == "linear" else [("marginAsset", held["settle"])]
        return given(line, "positions", rows, by, status)

    for number, (line, word, held, side, size, _) in enumerate(opened):
        order = close(side, size, 11 + number)
        sent = order_params(held, CLOSES[side], size, order["client_order_id"], True)
        case(f"{line}-close-of-a-{word}", f"A close of a {side.upper()} is the opposite order, reduce-only, sent "
             "once the position is read to be held on that side", line, "submit_close",
             [read_first(line, held, held_rows[f"{line} {word}"]),
              given(line, "place", acknowledged(line, held, 8389765600 + number, order["client_order_id"],
                                                CLOSES[side], size, True), sent)], held, order=order)
    order = close("Long", "4.38", 11)
    close_sent = order_params(SOL, "SELL", "4.38", order["client_order_id"], True)
    reduced = order_params(SOL, "SELL", "2.00", order["client_order_id"], True)
    case("close-of-more-than-is-still-held", "A position an operator reduced by hand is closed for what is left "
         "of it, as Binance wrote it, and for no more", "linear", "submit_close",
         [read_first("linear", SOL, [um_position(SOL, "2.00", "234.2300", "236.10")]),
          given("linear", "place", acknowledged("linear", SOL, 8389765610, order["client_order_id"], "SELL",
                                                "2.00", True), reduced)], SOL, order=order)
    coin_close = close("Short", "100", 14)
    case("inverse-close-of-more-than-is-still-held", "The same in contracts: 60 are left of 100", "inverse",
         "submit_close",
         [read_first("inverse", ETH_COIN, [cm_position(ETH_COIN, "-60", "3012.34", "2998.10", 10)]),
          given("inverse", "place", acknowledged("inverse", ETH_COIN, 8389765611, coin_close["client_order_id"],
                                                 "BUY", "60", True),
                order_params(ETH_COIN, "BUY", "60", coin_close["client_order_id"], True))],
         ETH_COIN, order=coin_close)
    case("close-of-less-than-is-held", "A close of part of a position is sent as it was asked", "linear",
         "submit_close",
         [read_first("linear", SOL, held_rows["linear long"]),
          given("linear", "place", acknowledged("linear", SOL, 8389765612, order["client_order_id"], "SELL",
                                                "2.19", True),
                order_params(SOL, "SELL", "2.19", order["client_order_id"], True))],
         SOL, order=close("Long", "2.19", 11))
    case("close-of-a-position-binance-lists-no-row-for", "USD-M lists no row for a symbol with neither a position "
         "nor an order: nothing is held, and nothing is sent", "linear", "submit_close",
         [read_first("linear", SOL, [])], SOL, order=order)
    case("close-of-a-position-that-is-flat", "A row with nothing held, as a symbol with an open order alone has: "
         "nothing is sent", "linear", "submit_close",
         [read_first("linear", SOL, [um_position(SOL, "0.00", "0.0", "236.10")])], SOL, order=order)
    case("inverse-close-of-a-position-that-is-flat", "COIN-M lists a flat symbol too", "inverse", "submit_close",
         [read_first("inverse", ETH_COIN, [cm_position(ETH_COIN, "0", "0.0", "2998.10", 10)])],
         ETH_COIN, order=coin_close)
    case("close-of-a-position-held-on-the-other-side", "A position that is short is not the long one this close "
         "is of: nothing is sent, so nothing is added to it", "linear", "submit_close",
         [read_first("linear", SOL, [um_position(SOL, "-4.38", "234.2300", "236.10")])], SOL, order=order)
    case("close-binance-refuses-as-reducing-nothing", "A position that was closed between the reading and the "
         "order: Binance holds a reduce-only order to what is held as it arrives, and refuses it", "linear",
         "submit_close",
         [read_first("linear", SOL, held_rows["linear long"]),
          given("linear", "place", {"code": -2022, "msg": "ReduceOnly Order is rejected."}, close_sent, 400)],
         SOL, order=order)
    case("close-whose-answer-is-lost", "A close whose answer is lost has an unknown outcome too: it is looked up "
         "before another attempt is sent", "linear", "submit_close",
         [read_first("linear", SOL, held_rows["linear long"]),
          given("linear", "place", UNKNOWN, close_sent, 503)], SOL, order=order)
    case("close-binance-says-it-did-not-take", "A close Binance answers as not taken goes again: it can only "
         "reduce, whenever it arrives", "linear", "submit_close",
         [read_first("linear", SOL, held_rows["linear long"]),
          given("linear", "place", NOT_DONE, close_sent, 503),
          given("linear", "place", acknowledged("linear", SOL, 8389765613, order["client_order_id"], "SELL",
                                                "4.38", True), close_sent)], SOL, order=order)
    case("close-whose-position-the-key-may-not-read", "Where the position cannot be read, nothing is sent", "linear",
         "submit_close", [read_first("linear", SOL, NO_KEY, 401)], SOL, order=order)
    case("close-of-a-position-in-hedge-mode", "Rows of one side are a hedge-mode account's: no one-way close is "
         "made of them, and nothing is sent", "linear", "submit_close",
         [read_first("linear", SOL, [um_position(SOL, "4.38", "234.2300", "236.10", side="LONG"),
                                     um_position(SOL, "0", "0.0", "236.10", side="SHORT")])], SOL, order=order)
    case("close-of-a-position-margined-in-another-asset", "An instrument held as settled in USDT, which Binance "
         "margins in USDC, is not this close's", "linear", "submit_close",
         [read_first("linear", SOL, [um_position(SOL, "4.38", "234.2300", "236.10", margin_asset="USDC")])],
         SOL, order=order)
    case("inverse-close-of-a-symbol-binance-lists-no-row-for", "COIN-M lists every symbol it trades: one without a "
         "row among those margined in its coin is unknown", "inverse", "submit_close",
         [read_first("inverse", ETH_COIN, [])], ETH_COIN, order=coin_close)
    case("close-whose-position-is-a-number", "A position written as a JSON number is not read, and nothing is "
         "sent", "linear", "submit_close",
         [read_first("linear", SOL, [dict(um_position(SOL, "4.38", "234.2300", "236.10"), positionAmt=4.38)])],
         SOL, order=order)
    for lane in ("ordinary", "monitoring"):
        case(f"close-in-the-{lane}-lane", "A close goes in the protective lane alone, where no limit of "
             "QuantForge's own holds it back", "linear", "submit_close", [], SOL, lane=lane, order=order)
    case("close-of-another-lines-instrument", "A line is sent no order of the other's instrument", "inverse",
         "submit_close", [], SOL, order=order)

    # A cancel of what is still open of an order QuantForge sent.
    for line, held, side_word, size, operation in (("linear", SOL, "BUY", "4.38", 7),
                                                   ("inverse", ETH_COIN, "SELL", "100", 10)):
        mine = client_order_id(operation, "e")
        case(f"{line}-cancel", "A cancel names the order by the client ID it was sent under, and its answer is an "
             "acknowledgement too: what the order had filled is read back", line, "cancel_order",
             [given(line, "cancel", acknowledged(line, held, 8389765519, mine, side_word, size, status="CANCELED"),
                    by_id(held, mine))], held, client_order_id=mine)
    mine = client_order_id(7, "e")
    case("cancel-of-an-order-that-is-no-longer-open", "An order that has ended, or was never placed, is no order "
         "to cancel: how it ended is read back", "linear", "cancel_order",
         [given("linear", "cancel", {"code": -2011, "msg": "Unknown order sent."}, by_id(SOL, mine), 400)],
         SOL, client_order_id=mine)
    case("cancel-binance-refuses", "Any other refused cancel is a refusal", "linear", "cancel_order",
         [given("linear", "cancel", {"code": -2011, "msg": "CANCEL_REJECTED"}, by_id(SOL, mine), 400)],
         SOL, client_order_id=mine)
    case("cancel-whose-answer-is-lost", "A cancel whose answer is lost may stand", "linear", "cancel_order",
         [given("linear", "cancel", UNKNOWN, by_id(SOL, mine), 503)], SOL, client_order_id=mine)
    case("cancel-whose-answer-names-another-order", "An answer that names another order says nothing of this one",
         "linear", "cancel_order",
         [given("linear", "cancel", acknowledged("linear", SOL, 8389765519, client_order_id(6, "e"), "BUY", "4.38",
                                                 status="CANCELED"), by_id(SOL, mine))],
         SOL, client_order_id=mine)
    case("cancel-binance-says-it-did-not-take", "A cancel Binance answers as not taken is not sent again: by "
         "then its client ID could name a later order, so whoever still wants the cancel asks anew", "linear",
         "cancel_order", [given("linear", "cancel", NOT_DONE, by_id(SOL, mine), 503)], SOL, client_order_id=mine)

    # An order read back by its client ID.
    def looked_up(name, what, line, held, row, client_id, status=200):
        case(name, what, line, "order", [given(line, "order", row, by_id(held, client_id), status)], held,
             client_order_id=client_id)

    looked_up("linear-order-that-is-new", "An order Binance has taken and not filled yet: nothing is filled, and "
              "there is no average price", "linear", SOL,
              reported("linear", SOL, 8389765519, mine, "BUY", "4.38", "0", "NEW", "0.00000"), mine)
    looked_up("linear-order-partly-filled", "Part of it filled: the order can still fill", "linear", SOL,
              reported("linear", SOL, 8389765519, mine, "BUY", "4.38", "2.00", "PARTIALLY_FILLED", "234.2300"), mine)
    looked_up("linear-order-filled", "Filled whole, at Binance's own average price", "linear", SOL,
              reported("linear", SOL, 8389765519, mine, "BUY", "4.38", "4.38", "FILLED", "234.2512"), mine)
    looked_up("linear-order-cancelled-after-a-partial-fill", "A partial fill followed by a cancel: the order is "
              "final, and what it filled stands. Binance does not say who cancelled it", "linear", SOL,
              reported("linear", SOL, 8389765519, mine, "BUY", "4.38", "2.00", "CANCELED", "234.2300"), mine)
    looked_up("linear-order-expired-unfilled", "A market order Binance ended with nothing filled", "linear", SOL,
              reported("linear", SOL, 8389765519, mine, "BUY", "4.38", "0", "EXPIRED", "0.00000"), mine)
    looked_up("linear-order-expired-after-a-partial-fill", "A market order whose rest Binance ended: final, with "
              "what it filled", "linear", SOL,
              reported("linear", SOL, 8389765519, mine, "BUY", "4.38", "1.10", "EXPIRED", "234.2300"), mine)
    looked_up("linear-order-ended-by-self-trade-prevention", "An order that self-trade prevention ended is "
              "expired", "linear", SOL,
              reported("linear", SOL, 8389765519, mine, "BUY", "4.38", "0", "EXPIRED_IN_MATCH", "0.00000"), mine)
    looked_up("linear-order-rejected", "An order Binance took and then rejected", "linear", SOL,
              reported("linear", SOL, 8389765519, mine, "BUY", "4.38", "0", "REJECTED", "0.00000"), mine)
    closing = client_order_id(11, "c")
    looked_up("linear-reduce-only-order-filled", "A close read back: reduce-only, on the selling side", "linear",
              SOL, reported("linear", SOL, 8389765600, closing, "SELL", "4.38", "4.38", "FILLED", "240.1000",
                            reduce_only=True), closing)
    theirs = client_order_id(10, "e")
    looked_up("inverse-order-filled", "COIN-M counts whole contracts, and states a cumulative value in the coin",
              "inverse", ETH_COIN,
              reported("inverse", ETH_COIN, 8389765522, theirs, "SELL", "100", "100", "FILLED", "3012.34"), theirs)
    looked_up("inverse-order-ended-by-self-trade-prevention", "COIN-M's page lists five statuses: the other two "
              "are read on it too, since one back end serves both lines", "inverse", ETH_COIN,
              reported("inverse", ETH_COIN, 8389765522, theirs, "SELL", "100", "0", "EXPIRED_IN_MATCH", "0.0"),
              theirs)
    looked_up("order-filled-at-an-average-price-of-zero", "A filled order whose average price Binance writes as 0 "
              "reports none: the fills say the prices, and nothing filled at zero", "linear", SOL,
              reported("linear", SOL, 8389765519, mine, "BUY", "4.38", "4.38", "FILLED", "0.00000"), mine)
    looked_up("order-without-an-average-price", "A query that states no average price reports none", "linear", SOL,
              reported("linear", SOL, 8389765519, mine, "BUY", "4.38", "4.38", "FILLED", None), mine)
    looked_up("order-binance-does-not-know", "Not found, stamped with the time the answer came: it proves nothing "
              "by itself", "linear", SOL, NO_SUCH_ORDER, mine, 400)
    looked_up("inverse-order-binance-does-not-know", "The same on COIN-M", "inverse", ETH_COIN, NO_SUCH_ORDER,
              theirs, 400)
    looked_up("order-the-key-may-not-read", "A refused key is no \"not found\"", "linear", SOL, NO_KEY, mine, 401)
    filled = reported("linear", SOL, 8389765519, mine, "BUY", "4.38", "4.38", "FILLED", "234.2512")
    looked_up("order-of-another-symbol", "An order of another symbol is no answer", "linear", SOL,
              dict(filled, symbol="BTCUSDT"), mine)
    looked_up("order-under-another-client-id", "Nor is one under another client ID", "linear", SOL,
              dict(filled, clientOrderId=client_order_id(6, "e")), mine)
    looked_up("order-with-a-status-no-page-lists", "A status neither page lists is not guessed at", "linear", SOL,
              dict(filled, status="PENDING_CANCEL"), mine)
    looked_up("order-filled-with-nothing-filled", "A status that says the order filled, beside a filled quantity "
              "of zero, cannot be read: it is taken for neither", "linear", SOL,
              dict(filled, executedQty="0"), mine)
    looked_up("order-of-one-position-side", "An order of one position side is a hedge-mode account's", "linear",
              SOL, dict(filled, positionSide="LONG"), mine)
    looked_up("order-with-a-quantity-that-is-a-number", "An amount written as a JSON number is not read",
              "linear", SOL, dict(filled, executedQty=4.38), mine)
    looked_up("order-with-an-average-price-below-zero", "Nor is a price below zero", "linear", SOL,
              dict(filled, avgPrice="-234.25"), mine)
    looked_up("inverse-order-of-half-a-contract", "A line that counts whole contracts holds no half of one",
              "inverse", ETH_COIN,
              reported("inverse", ETH_COIN, 8389765522, theirs, "SELL", "100", "0.5", "PARTIALLY_FILLED",
                       "3012.34"), theirs)
    looked_up("order-of-another-lines-instrument", "A line is asked for no order of the other's instrument",
              "inverse", SOL, filled, mine)
    del cases[-1]["venue"][:]

    # An instrument's open orders, anyone's.
    resting = reported("linear", SOL, 8389765519, mine, "BUY", "4.38", "2.00", "PARTIALLY_FILLED", "234.2300")
    operators = reported("linear", SOL, 8389765530, "web_Zr8pQ1x7", "SELL", "1.00", "0", "NEW", "0.00000",
                         kind="LIMIT")
    case("linear-open-orders", "Every open order of the instrument, QuantForge's own and an operator's: a client "
         "ID that is not QuantForge's stays as Binance wrote it", "linear", "open_orders",
         [given("linear", "open_orders", [resting, operators], [("symbol", "SOLUSDT")])], SOL)
    case("inverse-open-orders", "COIN-M's open orders, in contracts", "inverse", "open_orders",
         [given("inverse", "open_orders",
                [reported("inverse", ETH_COIN, 8389765522, theirs, "SELL", "100", "40", "PARTIALLY_FILLED",
                          "3012.34")], [("symbol", "ETHUSD_PERP")])], ETH_COIN)
    case("no-open-orders", "With no order open, an empty list", "linear", "open_orders",
         [given("linear", "open_orders", [], [("symbol", "SOLUSDT")])], SOL)
    forced = [reported("linear", SOL, 8389765540, "autoclose-1729584000000", "SELL", "4.38", "1.00",
                       "PARTIALLY_FILLED", "190.5200", reduce_only=True),
              reported("linear", SOL, 8389765541, "adl_autoclose", "SELL", "4.38", "0", "NEW", "0.00000",
                       reduce_only=True)]
    case("open-orders-binance-placed-itself", "Binance writes the client ID of an order it places to liquidate or "
         "to deleverage a position: that is who placed it", "linear", "open_orders",
         [given("linear", "open_orders", forced, [("symbol", "SOLUSDT")])], SOL)
    case("open-orders-of-another-symbol", "A row of another symbol is no answer", "linear", "open_orders",
         [given("linear", "open_orders", [resting, dict(operators, symbol="BTCUSDT")], [("symbol", "SOLUSDT")])],
         SOL)
    case("open-orders-that-are-no-list", "Nor is one object where a list belongs", "linear", "open_orders",
         [given("linear", "open_orders", resting, [("symbol", "SOLUSDT")])], SOL)

    # The account's trades of an instrument, in a window.
    start = NOW_MS - 3_600_000
    window = {"start_ms": start, "end_ms": NOW_MS}
    sol_trades = [
        traded("linear", SOL, 698761, 8389765519, "BUY", "234.2600", "1.38", "0.16163940", "0", start + 60_250),
        traded("linear", SOL, 698759, 8389765519, "BUY", "234.2300", "2.00", "0.23423000", "0", start + 60_000),
        traded("linear", SOL, 698760, 8389765519, "BUY", "234.2500", "1.00", "0.11712500", "0", start + 60_000),
        traded("linear", SOL, 698790, 8389765600, "SELL", "240.1000", "4.38", "0.52581900", "25.63037400",
               start + 900_000),
    ]
    case("linear-fills", "The trades of a window, oldest first, by time and then by Binance's number: each names "
         "its order by Binance's ID, its fee in the asset it was paid in, and its realized PnL in the settlement "
         "asset", "linear", "fills",
         [given("linear", "trades", sol_trades, window_params(SOL, start, NOW_MS))], SOL, window=window)
    eth_trades = [
        traded("inverse", ETH_COIN, 71, 8389765522, "SELL", "3012.34", "60", "0.00009959", "0", start + 60_000),
        traded("inverse", ETH_COIN, 72, 8389765522, "SELL", "3012.30", "40", "0.00006640", "0", start + 60_010),
        traded("inverse", ETH_COIN, 90, 8389765611, "BUY", "2998.10", "100", "0.00016677", "0.00157676",
               start + 900_000),
    ]
    case("inverse-fills", "COIN-M's trades count whole contracts, and are paid and settled in the coin",
         "inverse", "fills",
         [given("inverse", "trades", eth_trades, window_params(ETH_COIN, start, NOW_MS))], ETH_COIN,
         window=window)
    case("fills-of-a-window-with-no-trade", "No trade, no fill", "linear", "fills",
         [given("linear", "trades", [], window_params(SOL, start, NOW_MS))], SOL, window=window)
    week = TRADES_SPAN_MS + 1
    early = NOW_MS - 8 * 86_400_000
    case("fills-of-a-window-of-eight-days", "Binance gives the trades of seven days at most, so a longer window is "
         "read a week at a time, both ends of each part included", "linear", "fills",
         [given("linear", "trades",
                [traded("linear", SOL, 698001, 8389760001, "BUY", "229.1000", "1.00", "0.11455000", "0",
                        early + 5_000)], window_params(SOL, early, early + week - 1)),
          given("linear", "trades", sol_trades, window_params(SOL, early + week, NOW_MS))],
         SOL, window={"start_ms": early, "end_ms": NOW_MS})
    instant = {"start_ms": start + 60_000, "end_ms": start + 60_000}
    case("fills-of-one-millisecond", "A window may be one millisecond", "linear", "fills",
         [given("linear", "trades", sol_trades[1:3], window_params(SOL, start + 60_000, start + 60_000))],
         SOL, window=instant)

    def broken(name, what, rows, line="linear", held=SOL):
        case(name, what, line, "fills", [given(line, "trades", rows, window_params(held, start, NOW_MS))], held,
             window=window)

    broken("fills-with-a-trade-of-another-symbol", "Both lines' trades come from either host since 2026-08-05: a "
           "row of another symbol than was asked is no answer", [dict(sol_trades[0], symbol="ETHUSD_PERP")])
    broken("fills-with-a-trade-outside-the-window", "Nor is a trade made outside the span that was asked for",
           [dict(sol_trades[0], time=start - 1)])
    broken("fills-with-a-trade-listed-twice", "Nor a trade listed twice", [sol_trades[0], dict(sol_trades[0])])
    broken("fills-of-one-position-side", "A trade of one position side is a hedge-mode account's",
           [dict(sol_trades[0], positionSide="LONG")])
    broken("fills-margined-in-another-asset", "A trade margined in another asset than the instrument is held as "
           "settled in is not that instrument's", [dict(sol_trades[0], marginAsset="USDC")])
    broken("fills-with-a-price-that-is-a-number", "An amount written as a JSON number is not read",
           [dict(sol_trades[0], price=234.26)])
    broken("fills-with-a-trade-of-nothing", "A trade of nothing is no trade", [dict(sol_trades[0], qty="0.00")])
    broken("fills-with-a-price-of-zero", "Nor one at a price of zero", [dict(sol_trades[0], price="0")])
    broken("fills-that-are-no-list", "One object where a list belongs is no answer", sol_trades[0])
    broken("inverse-fills-of-half-a-contract", "A line that counts whole contracts trades no half of one",
           [dict(eth_trades[0], qty="0.5")], "inverse", ETH_COIN)
    case("fills-the-key-may-not-read", "A refused key fails the read", "linear", "fills",
         [given("linear", "trades", NO_KEY, window_params(SOL, start, NOW_MS), 401)], SOL, window=window)
    case("fills-of-another-lines-instrument", "A line is asked for no trade of the other's instrument", "inverse",
         "fills", [], SOL, window=window)
    return cases


def run(case, errors):
    """One case as the fixture holds it: what was asked, and what came of it."""
    venue = Venue(case["line"], case["venue"], errors)
    try:
        expected = CALLS[case["call"]](venue, case)
    except Unreadable:
        expected = {"error": "invalid_response"}
    except Refusal as refusal:
        expected = {"error": refusal.kind}
    assert not venue.answers, f"{case['name']}: {len(venue.answers)} answers were never asked for"
    out = {key: case[key] for key in ("name", "what", "line", "environment", "call", "lane", "account",
                                      "instrument")}
    out.update({key: case[key] for key in ("order", "client_order_id", "window") if key in case})
    out["venue"] = venue.asked
    out["expected"] = expected
    return out


# The scenarios: one position's life on a small exchange, carried through
# the ledger.


class Exchange:
    """One account of a line in one-way mode: the position it holds of one
    instrument, its orders by client ID, and its trades. It fills a market
    order at the price it is told, and holds a reduce-only order to what is
    held as the order arrives."""

    def __init__(self, line, instrument, face, mark, price_places, size_places, fee_rate="0.0005"):
        self.line, self.instrument, self.face = line, instrument, face
        self.mark, self.price_places, self.size_places = mark, price_places, size_places
        self.fee_rate = D(fee_rate)
        self.held, self.entry = D(0), None
        self.orders, self.trades = {}, []
        self.order_id, self.trade_id = 8389765519, 698759
        self.sent = 0

    def size(self, value):
        return places(value, self.size_places)

    def price(self, value):
        return places(value, self.price_places)

    def position(self):
        """What the account holds, as a scenario's step states it."""
        if self.held == 0:
            return None
        return {"side": "Short" if self.held < 0 else "Long", "size": self.size(abs(self.held))}

    def trade(self, order, size, price, at_ms):
        """One fill of `order`: the position moves, and what it closes is
        realized in the settlement asset."""
        buying = order["side"] == "BUY"
        signed = size if buying else -size
        closing = self.held != 0 and (self.held > 0) != buying
        realized = D(0)
        if closing:
            closed = min(size, abs(self.held))
            way = 1 if self.held > 0 else -1
            if self.line == "linear":
                realized = closed * (D(price) - D(self.entry)) * way
            else:
                realized = closed * self.face * (1 / D(self.entry) - 1 / D(price)) * way
        elif self.held == 0:
            self.entry = price
        else:
            total = abs(self.held) + size
            self.entry = self.price((abs(self.held) * D(self.entry) + size * D(price)) / total)
        self.held += signed
        worth = size * D(price) if self.line == "linear" else size * self.face / D(price)
        self.trade_id += 1
        row = traded(self.line, self.instrument, self.trade_id, order["id"], order["side"], price,
                     self.size(size), places(worth * self.fee_rate), places(realized) if closing else "0", at_ms)
        self.trades.append(row)
        order["filled"] += size
        order["worth"] += size * D(price)

    def place(self, params, at_ms, fill, price, rest="expires"):
        """Takes a market order: `fill` is how much of it trades at once,
        None for all of it, and `rest` what becomes of what does not."""
        params = dict(params)
        assert params["positionSide"] == "BOTH" and params["type"] == "MARKET"
        size, reduce_only = D(params["quantity"]), params.get("reduceOnly") == "true"
        client_id = params["newClientOrderId"]
        assert client_id not in self.orders, "a client order id is sent once"
        buying = params["side"] == "BUY"
        if reduce_only:
            reduces = self.held != 0 and (self.held > 0) != buying
            if not reduces:
                return 400, {"code": -2022, "msg": "ReduceOnly Order is rejected."}
            assert size <= abs(self.held), "a reduce-only order beyond what is held"
        self.order_id += 1
        order = {"id": self.order_id, "client_id": client_id, "side": params["side"], "asked": size,
                 "filled": D(0), "worth": D(0), "reduce_only": reduce_only, "status": "NEW", "created": at_ms,
                 "updated": at_ms}
        self.orders[client_id] = order
        self.sent += 1
        trading = size if fill is None else D(fill)
        if trading > 0:
            self.trade(order, trading, price, at_ms)
        if order["filled"] == size:
            order["status"] = "FILLED"
        elif rest == "rests":
            order["status"] = "PARTIALLY_FILLED" if order["filled"] > 0 else "NEW"
        else:
            order["status"] = "EXPIRED"
        return 200, acknowledged(self.line, self.instrument, order["id"], client_id, order["side"],
                                 self.size(size), reduce_only, updated=at_ms)

    def by_hand(self, side_word, size, price, at_ms):
        """An order the account's operator places elsewhere, filled whole."""
        self.order_id += 1
        order = {"id": self.order_id, "client_id": f"web_{self.order_id}", "side": side_word, "asked": D(size),
                 "filled": D(0), "worth": D(0), "reduce_only": False, "status": "FILLED", "created": at_ms,
                 "updated": at_ms}
        self.orders[order["client_id"]] = order
        self.trade(order, D(size), price, at_ms)

    def report(self, client_id):
        order = self.orders.get(client_id)
        if order is None:
            return 400, NO_SUCH_ORDER
        average = self.price(order["worth"] / order["filled"]) if order["filled"] > 0 else self.price(0)
        return 200, reported(self.line, self.instrument, order["id"], client_id, order["side"],
                             self.size(order["asked"]), self.size(order["filled"]), order["status"], average,
                             order["reduce_only"], order["created"], order["updated"])

    def cancel(self, client_id, at_ms):
        order = self.orders.get(client_id)
        if order is None or order["status"] not in ("NEW", "PARTIALLY_FILLED"):
            return 400, {"code": -2011, "msg": "Unknown order sent."}
        order["status"], order["updated"] = "CANCELED", at_ms
        return 200, acknowledged(self.line, self.instrument, order["id"], client_id, order["side"],
                                 self.size(order["asked"]), order["reduce_only"], "CANCELED", at_ms)

    def rows(self):
        """What positionRisk lists: USD-M a symbol with something held or
        an order open alone, COIN-M every symbol."""
        held = self.size(self.held)
        entry = self.entry if self.held != 0 else "0.0"
        if self.line == "linear":
            resting = any(order["status"] in ("NEW", "PARTIALLY_FILLED") for order in self.orders.values())
            if self.held == 0 and not resting:
                return []
            return [um_position(self.instrument, held, entry, self.mark)]
        return [cm_position(self.instrument, held, entry, self.mark, self.face)]

    def answer(self, role, params, at_ms, directive):
        """What the exchange answers one request with, and what it does."""
        named_by = dict(params)
        if role == "place":
            status, body = self.place(params, at_ms, directive.get("fill"), directive["price"],
                                      directive.get("rest", "expires"))
            if directive.get("answer") == "lost" and status == 200:
                return 503, UNKNOWN
            return status, body
        if role == "order":
            if directive.get("visible") is False:
                return 400, NO_SUCH_ORDER
            return self.report(named_by["origClientOrderId"])
        if role == "cancel":
            return self.cancel(named_by["origClientOrderId"], at_ms)
        if role == "trades":
            first, last = named_by["startTime"], named_by["endTime"]
            return 200, [row for row in self.trades if first <= row["time"] <= last]
        if role == "positions":
            return 200, self.rows()
        if role == "symbol_config":
            return 200, [{"symbol": self.instrument["symbol"], "marginType": "CROSSED", "isAutoAddMargin": False,
                          "leverage": 5, "maxNotionalValue": "1000000"}]
        if role == "account":
            return 200, {"positions": [], "assets": [], "canTrade": True}
        raise AssertionError(f"the exchange is asked no {role}")


class Wire:
    """A scenario step's venue: the exchange behind it, and what the step
    asked of it, in order."""

    def __init__(self, exchange, errors, at_ms, directive):
        self.line, self.exchange, self.errors = exchange.line, exchange, errors
        self.at_ms, self.directive = at_ms, directive
        self.asked = []

    def clock(self):
        return self.at_ms

    def ask(self, role, params, effect="read", lane="ordinary"):
        at = REQUESTS[self.line][role]
        query = "&".join(f"{name}={urllib.parse.quote(str(value), safe='-._~')}" for name, value in params)
        status, body = self.exchange.answer(role, params, self.at_ms, self.directive)
        self.asked.append({"host": "rest", "method": at["method"], "path": "/" + at["path"], "query": query,
                           "signed": True, "status": status, "answer": body})
        if status == 200:
            return body
        raise Refusal(kind_of(self.errors, self.line, status, body))


# How an intent moves on what the venue reports of its order (the parity
# matrix's `signal_intent` machine, as far as an order's evidence moves it).


def on_report(state, order, new_fills):
    """Where an intent stands once `order`, read back, and the fills not
    recorded before are applied."""
    if new_fills and state not in ("partially_filled", "filled"):
        state = "partially_filled"
    final = order["status"] not in ("New", "PartiallyFilled")
    filled = size_of(order["filled"]) > 0
    if order["status"] == "Rejected" and not filled:
        return "rejected"
    if final:
        return "filled" if filled else "unfilled"
    return "partially_filled" if filled else state


class Carried:
    """One signal's intent as the ledger carries it: its attempts, where it
    stands, and what the store holds of its latest order."""

    def __init__(self, kind, operation):
        self.kind, self.operation = kind, operation
        self.state, self.attempts, self.phase = "admitted", [], None

    def attempt(self, at_ms):
        leg = "e" if self.kind == "entry" else "c"
        client_id = client_order_id(self.operation, leg, len(self.attempts) + 1)
        self.attempts.append((client_id, at_ms))
        self.state, self.phase = "submitting", "recorded"
        return client_id

    def sent(self, error):
        """What the answer to the attempt's request settles: a refusal that
        executed nothing ends it, any other failure leaves it unknown, and
        an acknowledgement settles nothing."""
        if error is None:
            return
        if error in NOTHING_EXECUTED:
            self.state, self.phase = "rejected", "refused"
        else:
            self.state, self.phase = "outcome_unknown", "outcome_unknown"


def scenario(name, what, line, side, steps, errors):
    """One scenario, run: each step with what it asked, what it came to and
    where everything then stands."""
    held, face, mark, price_places, size_places = MARKETS[(line, side)][:5]
    exchange = Exchange(line, held, face, mark, price_places, size_places)
    intents, recorded, out = {}, set(), []
    at_ms = SCENARIO_MS
    for step in steps:
        at_ms += step.get("after_ms", 1_000)
        do, directive = step["do"], step
        wire = Wire(exchange, errors, at_ms, directive)
        case = {"instrument": held}
        result = {"do": do, "at_ms": at_ms}
        if do == "operator":
            exchange.by_hand(step["side"], step["quantity"], step["price"], at_ms)
            result.update({"side": step["side"], "quantity": step["quantity"]})
        elif do in ("entry", "close"):
            name_of = step.get("intent", do)
            if name_of not in intents:
                intents[name_of] = Carried(do, len(intents) + 1)
            intent = intents[name_of]
            client_id = intent.attempt(at_ms)
            asked = step["quantity"]
            try:
                if do == "entry":
                    case.update({"lane": "ordinary",
                                 "order": {"side": side, "quantity": asked, "client_order_id": client_id}})
                    answer = call_submit_entry(wire, case)
                else:
                    case.update({"lane": "protective",
                                 "order": {"closes": side, "quantity": asked, "client_order_id": client_id}})
                    answer = call_submit_close(wire, case)
                outcome, error = {"ok": answer["ok"]}, None
            except Refusal as refusal:
                outcome, error = {"error": refusal.kind}, refusal.kind
            intent.sent(error)
            result.update({"intent": name_of, "quantity": asked, "client_order_id": client_id,
                           "outcome": outcome})
        elif do == "cancel":
            intent = intents[step.get("intent", "entry")]
            case.update({"lane": "protective", "client_order_id": intent.attempts[-1][0]})
            try:
                outcome = {"ok": call_cancel_order(wire, case)["ok"]}
            except Refusal as refusal:
                outcome = {"error": refusal.kind}
            result.update({"intent": step.get("intent", "entry"), "client_order_id": intent.attempts[-1][0],
                           "outcome": outcome})
        elif do == "resume":
            name_of = step.get("intent", "entry")
            intent = intents[name_of]
            client_id, sent_at = intent.attempts[-1]
            case.update({"lane": "protective", "client_order_id": client_id})
            looked = call_order(wire, case)["ok"]
            if "Found" in looked:
                order = looked["Found"]
                case["window"] = {"start_ms": sent_at, "end_ms": max(at_ms, sent_at)}
                fills = [fill for fill in call_fills(wire, case)["ok"]
                         if fill["venue_order_id"] == order["venue_order_id"]]
                fresh = [fill for fill in fills if fill["trade_id"] not in recorded]
                recorded.update(fill["trade_id"] for fill in fresh)
                intent.state, intent.phase = on_report(intent.state, order, fresh), "reported"
                resumed = "unknown" if intent.state in ("submitting", "outcome_unknown") else "settled"
            elif intent.state == "partially_filled":
                resumed = "unknown"
            else:
                if intent.state == "submitting":
                    intent.state, intent.phase = "outcome_unknown", "outcome_unknown"
                if intent.kind == "close":
                    resumed = "may_retry"
                else:
                    # An entry is never placed only on proof, which a venue
                    # whose lookups are not verified never gives: the
                    # position is read all the same, and the entry stays
                    # unknown.
                    positions_of(wire, held, "protective")
                    wire.ask("symbol_config" if line == "linear" else "account",
                             [("symbol", held["symbol"])] if line == "linear" else [])
                    resumed = "unknown"
            result.update({"intent": name_of, "client_order_id": client_id, "resumed": resumed})
        else:
            raise AssertionError(f"no step does {do}")
        result["asked"] = wire.asked
        result["states"] = {word: {"state": intent.state, "order": intent.phase,
                                   "attempts": len(intent.attempts)} for word, intent in intents.items()}
        result["fills"] = sorted(recorded, key=int)
        result["position"] = exchange.position()
        result["orders_sent"] = exchange.sent
        out.append(result)
    return {"name": name, "what": what, "line": line, "environment": "demo", "account": ACCOUNT,
            "instrument": held, "side": side, "signal": MARKETS[(line, side)][5], "steps": out}


# When a scenario's clock starts: 2026-10-20T00:00:05Z, the moment its
# entry's alert fired.
SCENARIO_MS = 1_792_454_405_000

# The instrument each line trades on each side, with its face value, a mark
# price, the places of its prices and of its sizes, and the alert that
# enters it: the price it expects and its stop.
MARKETS = {
    ("linear", "Long"): (SOL, None, "236.10", 4, 2, {"price": "234.23", "stop": "200.00"}),
    ("linear", "Short"): (BTC, None, "83990.10", 2, 3, {"price": "84123.40", "stop": "86647.20"}),
    ("inverse", "Long"): (BTC_COIN, D(100), "84500.00", 1, 0, {"price": "84123.4", "stop": "81599.6"}),
    ("inverse", "Short"): (ETH_COIN, D(10), "2998.10", 2, 0, {"price": "3012.34", "stop": "3105.56"}),
}

# What each side of each line enters with, fills at, and is left with after
# an operator's own reduction: the size, the entry's and the exit's fill
# prices, the part that fills first, and what the operator takes off.
SIZES = {
    ("linear", "Long"): ("4.38", "234.2500", "240.1000", "2.00", "2.38"),
    ("linear", "Short"): ("0.039", "84120.10", "83410.50", "0.015", "0.020"),
    ("inverse", "Long"): ("135", "84125.0", "85210.5", "60", "75"),
    ("inverse", "Short"): ("100", "3012.30", "2950.75", "40", "45"),
}


def SCENARIOS(errors):
    out = []
    for (line, side), (size, entered, exited, first, taken) in SIZES.items():
        word = f"{line}-{side.lower()}"
        opening = [{"do": "entry", "quantity": size, "price": entered},
                   {"do": "resume"}]
        left = format(D(size) - D(taken), "f")
        out.append(scenario(
            f"{word}-entry-accepted-and-its-answer-lost",
            "Binance takes the entry and fills it, and its answer never comes: the entry's outcome is unknown, it "
            "is looked up by the client ID recorded before it was sent, and its fills are read back. One order "
            "was sent",
            line, side,
            [{"do": "entry", "quantity": size, "price": entered, "answer": "lost"}, {"do": "resume"}], errors))
        out.append(scenario(
            f"{word}-entry-partly-filled-then-cancelled",
            "Part of the entry fills and the rest stays open: the position is open from the first fill. The rest "
            "is cancelled, and the order read back is final with what it filled",
            line, side,
            [{"do": "entry", "quantity": size, "price": entered, "fill": first, "rest": "rests"},
             {"do": "resume"}, {"do": "cancel"}, {"do": "resume"}], errors))
        out.append(scenario(
            f"{word}-close-sent-twice",
            "A second close of a position the first has closed: nothing is held, so nothing is sent, and the "
            "position is neither reopened nor reversed",
            line, side,
            opening + [{"do": "close", "intent": "exit", "quantity": size, "price": exited},
                       {"do": "resume", "intent": "exit"},
                       {"do": "close", "intent": "second exit", "quantity": size, "price": exited}], errors))
        out.append(scenario(
            f"{word}-close-after-a-reduction-by-hand",
            "The operator takes part of the position off by hand: the close is sent for what is left, and for no "
            "more",
            line, side,
            opening + [{"do": "operator", "side": CLOSES[side], "quantity": taken, "price": exited},
                       {"do": "close", "intent": "exit", "quantity": size, "price": exited},
                       {"do": "resume", "intent": "exit"}], errors))
        out[-1]["left"] = left
        out.append(scenario(
            f"{word}-close-of-nothing-left",
            "The operator closes the whole position by hand: nothing is left for the close, which is not sent",
            line, side,
            opening + [{"do": "operator", "side": CLOSES[side], "quantity": size, "price": exited},
                       {"do": "close", "intent": "exit", "quantity": size, "price": exited}], errors))
    for line, side in (("linear", "Long"), ("inverse", "Short")):
        size, entered = SIZES[(line, side)][:2]
        word = f"{line}-{side.lower()}"
        out.append(scenario(
            f"{word}-entry-not-visible-at-first",
            "The entry's answer is lost, and Binance does not know the order yet: a lookup that finds nothing "
            "proves nothing, the entry stays unknown and is not sent again, and a later lookup finds it filled",
            line, side,
            [{"do": "entry", "quantity": size, "price": entered, "answer": "lost"},
             {"do": "resume", "visible": False}, {"do": "resume", "after_ms": 45_000}], errors))
        out.append(scenario(
            f"{word}-entry-expired-unfilled",
            "Binance takes the entry and ends it with nothing filled: the entry is unfilled, and no position is "
            "open",
            line, side,
            [{"do": "entry", "quantity": size, "price": entered, "fill": "0"}, {"do": "resume"}], errors))
        out.append(scenario(
            f"{word}-entry-partly-filled-then-expired",
            "Binance fills part of the entry and ends the rest: the entry is filled for that part",
            line, side,
            [{"do": "entry", "quantity": size, "price": entered, "fill": SIZES[(line, side)][3]},
             {"do": "resume"}], errors))
    return out


def check_cases(cases):
    """What must hold of every case, whatever the venue said."""
    for case in cases:
        name, expected = case["name"], case["expected"]
        assert ("ok" in expected) != ("error" in expected), name
        posts = [asked for asked in case["venue"] if asked["method"] == "POST"]
        deletes = [asked for asked in case["venue"] if asked["method"] == "DELETE"]
        if case["call"] == "submit_entry":
            assert len(posts) <= 1 and len(case["venue"]) == len(posts), f"{name}: an entry is one request"
            assert all("reduceOnly" not in asked["query"] for asked in posts), name
        if case["call"] == "submit_close":
            assert all("reduceOnly=true" in asked["query"] for asked in posts), f"{name}: a close that may open"
            assert not posts or case["venue"][0]["method"] == "GET", f"{name}: a close sent unread"
            sent = dict(urllib.parse.parse_qsl(posts[-1]["query"]))["quantity"] if posts else None
            if sent is not None:
                assert D(sent) <= D(case["order"]["quantity"]), f"{name}: more was sent than was asked"
        if case["call"] not in ("submit_entry", "submit_close"):
            assert not posts, f"{name}: a read or a cancel that places an order"
        if case["call"] != "cancel_order":
            assert not deletes, f"{name}: a cancel nobody asked for"
        else:
            assert len(deletes) <= 1 and len(case["venue"]) == len(deletes), f"{name}: a cancel is one request"
        for asked in posts:
            assert "positionSide=BOTH" in asked["query"] and "newOrderRespType=ACK" in asked["query"], name
        if "ok" in expected and case["call"] in ("submit_entry", "submit_close"):
            ack = expected["ok"]
            assert set(ack) == {"client_order_id", "venue_order_id", "acknowledged_at_ms"}, name
            assert ack["acknowledged_at_ms"] == NOW_MS + TICK_MS * len(case["venue"]), name
        floats(expected, name)


def floats(value, path):
    if isinstance(value, float):
        raise AssertionError(f"a float at {path}")
    if isinstance(value, dict):
        for name, inner in value.items():
            floats(inner, f"{path}.{name}")
    elif isinstance(value, list):
        for index, inner in enumerate(value):
            floats(inner, f"{path}[{index}]")


def check_scenarios(scenarios):
    """What must hold of every scenario: no close opens or reverses a
    position, an entry is one order, and the story's five are there for both
    lines and both sides."""
    for told in scenarios:
        name, side = told["name"], told["side"]
        entries = 0
        for step in told["steps"]:
            held = step["position"]
            assert held is None or held["side"] == side, f"{name}: the position reversed"
            posts = [asked for asked in step["asked"] if asked["method"] == "POST"]
            if step["do"] == "entry":
                entries += len(posts)
            if step["do"] == "close":
                assert all("reduceOnly=true" in asked["query"] for asked in posts), name
            if step["do"] in ("resume", "cancel", "operator"):
                assert not posts, f"{name}: a step that only asks placed an order"
            floats(step, name)
        assert entries == 1, f"{name}: {entries} entry orders"
        assert told["steps"][-1]["states"]["entry"]["attempts"] == 1, f"{name}: an entry sent again"
    for line in REQUESTS:
        for side in ("long", "short"):
            for word in ("entry-accepted-and-its-answer-lost", "entry-partly-filled-then-cancelled",
                         "close-sent-twice", "close-after-a-reduction-by-hand", "close-of-nothing-left"):
                assert any(told["name"] == f"{line}-{side}-{word}" for told in scenarios), f"no {line} {side} {word}"
    last = {told["name"]: told["steps"][-1] for told in scenarios}
    for name, step in last.items():
        if name.endswith("close-sent-twice") or name.endswith("close-of-nothing-left"):
            assert step["position"] is None and step["outcome"] == {"error": "rejected"}, name
            assert not step["asked"] or all(asked["method"] == "GET" for asked in step["asked"]), name
        if name.endswith("close-after-a-reduction-by-hand"):
            assert step["position"] is None and step["states"]["exit"]["state"] == "filled", name
        if name.endswith("entry-accepted-and-its-answer-lost"):
            assert step["states"]["entry"]["state"] == "filled" and step["orders_sent"] == 1, name


def check_coverage(cases):
    """What the story's acceptance list asks the cases to cover."""
    for call in CALLS:
        for line in REQUESTS:
            assert any((case["call"], case["line"]) == (call, line) for case in cases), f"no {line} {call}"
    sides = {(case["line"], case["call"], (case["order"].get("side") or case["order"].get("closes")))
             for case in cases if "order" in case and "ok" in case["expected"]}
    for line in REQUESTS:
        for call in ("submit_entry", "submit_close"):
            for side in ("Long", "Short"):
                assert (line, call, side) in sides, f"no {line} {call} of a {side}"
    kinds = {case["expected"].get("error") for case in cases} - {None}
    assert {"invalid_response", "invalid_request", "outcome_unknown", "unavailable", "rejected",
            "insufficient_balance", "rule_violation", "unknown_order", "unknown_symbol",
            "unauthorized"} <= kinds, f"the errors cover {sorted(kinds)}"
    seen = set()
    for case in cases:
        found = case["expected"].get("ok")
        if case["call"] == "order" and isinstance(found, dict) and "Found" in found:
            seen.add(json.dumps(found["Found"]["status"]))
    assert {json.dumps(status) for status in STATUSES.values()} <= seen, "a status no case reads"


def check_pages():
    """A window with more trades than an answer holds is read whole, whichever
    of them a full answer gives: the oldest or the newest."""
    line, held = "linear", SOL
    first, count = NOW_MS - 86_400_000, 2_600
    rows = [traded(line, held, 10_000 + index, 77, "BUY", "234.2300", "0.01", "0.00117115", "0",
                   first + (index // 3) * 7) for index in range(count)]
    for newest in (False, True):
        asked = []

        def ask(start, end):
            asked.append((start, end))
            inside = [row for row in rows if start <= row["time"] <= end]
            return inside[-TRADES_PER_PAGE:] if newest else inside[:TRADES_PER_PAGE]

        fills = fills_of(ask, line, held, first, NOW_MS)
        assert [fill["trade_id"] for fill in fills] == [str(10_000 + index) for index in range(count)], \
            "a window read in part"
        # A span is halved until its answer has room left, so the requests
        # grow with how closely the trades crowd together, never with their
        # number alone.
        assert len(asked) < 64, f"{len(asked)} requests for {count} trades"
    crowded = [traded(line, held, index, 77, "BUY", "234.2300", "0.01", "0.00117115", "0", first)
               for index in range(TRADES_PER_PAGE)]
    try:
        fills_of(lambda start, end: crowded, line, held, first, first)
    except Unreadable:
        pass
    else:
        raise AssertionError("a millisecond that fills an answer was read as whole")


def document(errors):
    cases = [run(case, errors) for case in CASES()]
    names = [case["name"] for case in cases]
    assert len(set(names)) == len(names), "two cases share a name"
    check_cases(cases)
    check_coverage(cases)
    check_pages()
    scenarios = SCENARIOS(errors)
    names = [told["name"] for told in scenarios]
    assert len(set(names)) == len(names), "two scenarios share a name"
    check_scenarios(scenarios)
    return {
        "format": FIXTURE_FORMAT,
        "written_by": "spikes/futures-contract/order_cases.py",
        "note": NOTE,
        "read": READ,
        "pages": [{"page": page, "gives": gives, "last_modified": modified} for page, gives, modified in PAGES],
        "connector": CONNECTOR,
        "now_ms": NOW_MS,
        "tick_ms": TICK_MS,
        "requests": REQUESTS,
        "trades": {"per_page": TRADES_PER_PAGE, "span_ms": TRADES_SPAN_MS},
        "unfilled_order_kept_ms": UNFILLED_ORDER_KEPT_MS,
        "statuses": {"contract": STATUSES, "listed": LISTED},
        "owner_tag": OWNER,
        "cases": cases,
        "scenario_ms": SCENARIO_MS,
        "scenarios": scenarios,
    }


def dump(document, path):
    with open(path, "w", encoding="utf-8", newline="\n") as handle:
        json.dump(document, handle, indent=1, ensure_ascii=False)
        handle.write("\n")


def load(path):
    with open(path, encoding="utf-8") as handle:
        return json.load(handle)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--write", help="write the fixture here")
    args = parser.parse_args()
    fixture = document(load(ERRORS))
    if args.write:
        dump(fixture, args.write)
    calls = collections.Counter(case["call"] for case in fixture["cases"])
    print(f"{len(fixture['cases'])} cases: " + ", ".join(f"{count} {call}" for call, count in sorted(calls.items()))
          + f"; {len(fixture['scenarios'])} scenarios")
    return 0


if __name__ == "__main__":
    sys.exit(main())
