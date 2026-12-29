#!/usr/bin/env python3
"""What Binance's futures answer when a position's stop is placed, read back,
replaced or cancelled, and what the shared futures contract holds of each
answer: an independent model of the adapter's stops, of the orders Binance
places itself to liquidate or to deleverage a position, and of a position
whose protection is carried through the store on them.

It writes the cases the Rust adapter and the store are held to, and records
what the hosts themselves say of the paths the cases use:

    python3 -I spikes/futures-contract/stop_cases.py --write tests/fixtures/binance_futures_stop_cases.json
    python3 -I spikes/futures-contract/stop_cases.py --record spikes/futures-contract/stops-YYYY-MM-DD.json

A case is one call of a port: the requests it must send, in order, each with
the answer Binance gives, and what the call must come to. A scenario is one
position's life with its stop, step by step: the stop placed and read back,
replaced through a bridge, triggered, rejected, cancelled or moved by its
operator, and the position reduced, liquidated or deleveraged, each with the
requests it must send, what it comes to, and where the position's protection
then stands. The venue of a scenario is a small exchange of this script's
own, which holds a position in one-way mode and its conditional orders.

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
import tomllib
import urllib.error
import urllib.parse
import urllib.request

FIXTURE_FORMAT = 1

READ = "2026-12-29"

# What the other oracles of this directory say: what each error code means,
# and how a position's protection may move.
ERRORS = "tests/fixtures/binance_futures_errors.json"
MATRIX = "docs/parity/matrix.toml"

CATALOG = "https://developers.binance.com/en/docs/catalog/"
USDM = CATALOG + "core-trading-derivatives-trading-usd-s-m-futures/api/rest-api/"
COINM = CATALOG + "core-trading-derivatives-trading-coin-m-futures/api/rest-api/"
PRODUCTS = "https://developers.binance.com/en/docs/products/"

# Each page that was read, what it gives here, and the day it says it was last
# modified, where it states one.
PAGES = [
    (USDM + "trade", "New Algo Order, Query Algo Order, Cancel Algo Order, Cancel All Algo Open Orders, Current All "
     "Algo Open Orders and User's Force Orders of USD-M: paths, weights, parameters and response examples. A query "
     "and a cancel take `algoId` or `clientAlgoId`, and no symbol", None),
    (COINM + "trade", "the same six of COIN-M, whose quantity counts contracts, and Place Multiple Orders, which "
     "refuses a stop type with -4120 since the integration", None),
    (PRODUCTS + "derivatives-trading-usds-futures/user-data-streams", "Event: Algo Order Update, with the seven "
     "statuses of an algo order and what each means; Event: Conditional Order Trigger Reject; and how an order "
     "Binance places to liquidate (`autoclose-`) or to deleverage (`adl_autoclose`) a position is named",
     "2026-12-28"),
    (PRODUCTS + "derivatives-trading-coin-futures/user-data-streams", "the same naming of a liquidation's and a "
     "deleveraging's order. The page lists no algo order event, which the change log announces for COIN-M",
     "2026-12-28"),
    (PRODUCTS + "derivatives-trading-usds-futures/change-log", "2025-11-06, effective 2025-12-09: conditional orders "
     "move to the algo service, the ordinary order endpoints refuse them with -4120, no margin is checked before "
     "one triggers, and one that has not triggered cannot be modified. 2025-12-10: reject reasons come with "
     "ALGO_UPDATE. 2025-12-29: 200 conditional orders across all symbols. 2026-04-06: forced orders of the last 90 "
     "days alone. 2026-06-20: an algo order counts as one order in both windows, and weighs nothing by IP", None),
    (PRODUCTS + "derivatives-trading-coin-futures/change-log", "2026-11-27: COIN-M's algo order endpoints, on REST "
     "and on the order WebSocket API, and its events ALGO_UPDATE and CONDITIONAL_ORDER_TRIGGER_REJECT", None),
    (PRODUCTS + "derivatives-trading-coin-futures/Important-CM-UM-Integration-Notice", "C.5: COIN-M has the algo "
     "order endpoints USD-M has. C.6: COIN-M's ordinary order endpoints are to refuse a stop type with -4120 from a "
     "time still to be announced", "2026-12-28"),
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
        "place_stop": {"method": "POST", "path": "fapi/v1/algoOrder", "weight": 0, "orders": 1},
        "cancel_stop": {"method": "DELETE", "path": "fapi/v1/algoOrder", "weight": 1, "orders": 0},
        "stop": {"method": "GET", "path": "fapi/v1/algoOrder", "weight": 1, "orders": 0},
        "open_stops": {"method": "GET", "path": "fapi/v1/openAlgoOrders", "weight": 1, "orders": 0},
        "forced_orders": {"method": "GET", "path": "fapi/v1/forceOrders", "weight": 20, "orders": 0},
        "positions": {"method": "GET", "path": "fapi/v3/positionRisk", "weight": 5, "orders": 0},
        "symbol_config": {"method": "GET", "path": "fapi/v1/symbolConfig", "weight": 5, "orders": 0},
        "place": {"method": "POST", "path": "fapi/v1/order", "weight": 0, "orders": 1},
        "trades": {"method": "GET", "path": "fapi/v1/userTrades", "weight": 5, "orders": 0},
    },
    "inverse": {
        "place_stop": {"method": "POST", "path": "dapi/v1/algoOrder", "weight": 0, "orders": 1},
        "cancel_stop": {"method": "DELETE", "path": "dapi/v1/algoOrder", "weight": 1, "orders": 0},
        "stop": {"method": "GET", "path": "dapi/v1/algoOrder", "weight": 1, "orders": 0},
        "open_stops": {"method": "GET", "path": "dapi/v1/openAlgoOrders", "weight": 1, "orders": 0},
        "forced_orders": {"method": "GET", "path": "dapi/v1/forceOrders", "weight": 20, "orders": 0},
        "positions": {"method": "GET", "path": "dapi/v1/positionRisk", "weight": 1, "orders": 0},
        "account": {"method": "GET", "path": "dapi/v1/account", "weight": 5, "orders": 0},
        "place": {"method": "POST", "path": "dapi/v1/order", "weight": 0, "orders": 1},
        "trades": {"method": "GET", "path": "dapi/v1/userTrades", "weight": 5, "orders": 0},
    },
}

# The request Binance has for cancelling every conditional order of a symbol
# at once, which the adapter never sends: it would take the operator's too.
CANCEL_ALL = {"linear": "fapi/v1/algoOpenOrders", "inverse": "dapi/v1/algoOpenOrders"}

# The paths `--record` asks each host for without a key, to learn from the
# refusal whether the host serves them at all.
PROBED = ("place_stop", "open_stops", "forced_orders")
HOSTS = {
    ("linear", "mainnet"): "https://fapi.binance.com/",
    ("linear", "demo"): "https://demo-fapi.binance.com/",
    ("inverse", "mainnet"): "https://dapi.binance.com/",
    ("inverse", "demo"): "https://demo-dapi.binance.com/",
}

# What the pages say of the forced orders: at most this many in one answer.
# A window is read a week at a time, as the account's trades are.
FORCED_ORDERS_PER_PAGE = 100
SPAN_MS = 7 * 86_400_000 - 1
TRADES_PER_PAGE = 1000

# The statuses the page of an algo order's event lists, and what each is in
# the shared contract. A cancel the account asked for ends as CANCELED, and
# one Binance's system made as EXPIRED.
STATUSES = {
    "NEW": "Active",
    "TRIGGERING": "Triggered",
    "TRIGGERED": "Triggered",
    "FINISHED": "Finished",
    "CANCELED": {"Canceled": "ByUser"},
    "REJECTED": "Rejected",
    "EXPIRED": "Expired",
}
ORDER_STATUSES = {
    "NEW": "New",
    "PARTIALLY_FILLED": "PartiallyFilled",
    "FILLED": "Filled",
    "CANCELED": {"Canceled": "Unattributed"},
    "REJECTED": "Rejected",
    "EXPIRED": "Expired",
    "EXPIRED_IN_MATCH": "Expired",
}
WORKING = {"MARK_PRICE": "Mark", "CONTRACT_PRICE": "Last"}

# Binance's refusals of a stop that would trigger as it is placed, and of a
# new order whose client ID an open order already carries.
WOULD_TRIGGER = (-2021, -4142)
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

# How many times a request goes at most.
MAX_SENDS = 3

NOTE = (
    "What Binance's futures answer when a position's stop is placed, read back, replaced or cancelled, and when "
    "the orders Binance placed itself are listed, with what the shared contract holds of each, by "
    "spikes/futures-contract/stop_cases.py. Every answer follows the response examples of the pages read on the "
    "day `read` names, with made-up figures: no key was used. A case's clock reads `now_ms` before any answer and "
    "`tick_ms` more after each answer but a clock's. A scenario's clock reads each step's `at_ms`. Nothing here is "
    "a credential, and no row comes from the Rust."
)

D = decimal.Decimal


class Unreadable(Exception):
    """An answer the shared contract cannot hold."""


class Refusal(Exception):
    """What a call fails with, by the kind every exchange's errors share."""

    def __init__(self, kind):
        super().__init__(kind)
        self.kind = kind


class Ended(Exception):
    """A replacement that stopped part-way: the kind it failed with, and
    the stops it left in place."""

    def __init__(self, kind, remaining):
        super().__init__(kind)
        self.kind, self.remaining = kind, remaining


# Reading an amount. Binance writes one as a string of digits, with a sign
# and a fraction where it has them, and it is kept digit for digit.

DECIMAL = re.compile(r"-?[0-9]+(\.[0-9]+)?\Z")


def amount(value):
    if not isinstance(value, str) or not DECIMAL.match(value):
        raise Unreadable(f"{value!r} is no amount")
    exact = format(D(value), "f")
    return exact.lstrip("-") if D(value) == 0 else exact


def whole(value):
    """A whole JSON number at or above zero, as an order's IDs and times
    are."""
    if isinstance(value, bool) or not isinstance(value, int) or value < 0:
        raise Unreadable(f"{value!r} is no whole number")
    return value


def text(row, name):
    if not isinstance(row, dict) or not isinstance(row.get(name), str):
        raise Unreadable(f"no {name}")
    return row[name]


def flag(row, name):
    if not isinstance(row, dict) or not isinstance(row.get(name), bool):
        raise Unreadable(f"no {name}")
    return row[name]


def asset(code):
    if not isinstance(code, str) or not code.strip() or any(c.isspace() for c in code):
        raise Unreadable(f"{code!r} is no asset")
    return "".join(c.upper() if c.isascii() else c for c in code)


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


def instrument_id(line, symbol, settle):
    return {"exchange": EXCHANGE[line], "symbol": symbol, "settle": asset(settle)}


SIDES = {"BUY": "Buy", "SELL": "Sell"}
OPENS = {"Long": "BUY", "Short": "SELL"}
CLOSES = {"Long": "SELL", "Short": "BUY"}
# The side of the position a conditional order closes.
CLOSED_BY = {"SELL": "Long", "BUY": "Short"}


def one_way(row):
    """Refuses what only an account in hedge mode has."""
    if text(row, "positionSide") != "BOTH":
        raise Unreadable("an order, a stop or a position of one side: the account is in hedge mode")


def origin_of(client_id):
    """Who placed an order: Binance writes the client ID itself where it
    liquidates or deleverages a position."""
    if client_id.startswith("autoclose-"):
        return "Liquidation"
    if client_id.startswith("adl_autoclose"):
        return "Adl"
    return "Client"


DIGITS = "0123456789abcdefghijklmnopqrstuvwxyz"
LEGS = {"e": "entry", "c": "close", "s": "stop", "b": "bridge"}
OURS = re.compile(r"qf1-([a-z0-9]{6})-([0-9a-z]+)-([0-9a-z]+)-([ecsb])([0-9a-z]+)\Z")


def base36(value):
    digits = ""
    while True:
        digits = DIGITS[value % 36] + digits
        value //= 36
        if value == 0:
            return digits


def leg_of(client_id):
    """The leg a client order ID of QuantForge's names, or None for anyone
    else's: layout 1, written in one way alone."""
    found = OURS.match(client_id) if isinstance(client_id, str) and len(client_id) <= 36 else None
    if found is None:
        return None
    numbers = found.group(2), found.group(3), found.group(5)
    if any(len(number) > 1 and number.startswith("0") for number in numbers):
        return None
    if int(found.group(3), 36) == 0 or not 1 <= int(found.group(5), 36) <= 1295:
        return None
    return LEGS[found.group(4)]


# The model: what each answer is in the shared contract.


def algo_ref(number, client_id):
    return {"Algo": {"algo_id": str(number), "client_id": client_id or None}}


def placed_stop(answer, symbol, client_id):
    """The stop an acknowledgement names, which must be the one that was
    sent. Nothing else of it is read: its status least of all."""
    found = (text(answer, "symbol"), text(answer, "clientAlgoId"))
    number = whole(answer.get("algoId"))
    if found != (symbol, client_id):
        raise Unreadable(f"it names {found}")
    return algo_ref(number, client_id)


def cancelled_stop(answer, client_id, number):
    """Whether an answer acknowledges the cancel of the stop Binance holds
    as `number` under `client_id`."""
    named = (text(answer, "clientAlgoId"), str(whole(answer.get("algoId"))))
    said = answer.get("code")
    if said is not None and not (said == "200" or (said == 200 and not isinstance(said, bool))):
        raise Unreadable(f"it says {said!r} of the cancel")
    if named != (client_id, number):
        raise Unreadable(f"it names {named}")


def read_stop(line, instrument, row):
    """A conditional order as a query reports it: the stop it is, or None
    where it is no stop of its position."""
    if not isinstance(row, dict):
        raise Unreadable("no conditional order")
    number, client_id = whole(row.get("algoId")), text(row, "clientAlgoId")
    kind, order_kind, symbol = text(row, "algoType"), text(row, "orderType"), text(row, "symbol")
    closes_all, reduces = flag(row, "closePosition"), flag(row, "reduceOnly")
    if symbol != instrument["symbol"]:
        raise Unreadable(f"a conditional order of {symbol}")
    # Only a stop-market order that can only close protects a position.
    if kind != "CONDITIONAL" or order_kind != "STOP_MARKET" or not (closes_all or reduces):
        return None
    side_word, status_word = text(row, "side"), text(row, "algoStatus")
    updated, protect = whole(row.get("updateTime")), flag(row, "priceProtect")
    trigger = amount(row.get("triggerPrice"))
    working = row.get("workingType")
    if working is not None and not isinstance(working, str):
        raise Unreadable("a working type that is no text")
    one_way(row)
    if side_word not in CLOSED_BY:
        raise Unreadable(f"a side {side_word!r}")
    if D(trigger) <= 0:
        raise Unreadable(f"a trigger price of {trigger}")
    if working is not None and working not in WORKING:
        raise Unreadable(f"a working type {working!r}")
    if closes_all:
        # What a close-all states for a quantity is not read: it may state none.
        scope = "WholePosition"
    else:
        held = quantity(line, row.get("quantity"))
        if size_of(held) == 0:
            raise Unreadable("a stop that reduces by nothing")
        scope = {"Quantity": held}
    if status_word not in STATUSES:
        raise Unreadable(f"a status {status_word!r}")
    became = row.get("actualOrderId")
    if became is None or became in ("", "0") or (isinstance(became, int) and not isinstance(became, bool)
                                                 and became == 0):
        # No order has the number 0: a stop that states it became none.
        became = None
    elif isinstance(became, str):
        if any(c.isspace() for c in became):
            raise Unreadable("an order id with a space")
    elif isinstance(became, int) and not isinstance(became, bool) and became >= 0:
        became = str(became)
    else:
        raise Unreadable(f"an order id {became!r}")
    return {
        "stop": algo_ref(number, client_id),
        "instrument": instrument,
        "position_side": CLOSED_BY[side_word],
        "trigger_price": trigger,
        "basis": None if working is None else WORKING[working],
        "price_protection": "Enabled" if protect else "Disabled",
        "scope": scope,
        "status": STATUSES[status_word],
        "triggered_order": became,
        "updated_at_ms": updated,
    }


def read_order(line, instrument, row):
    """An order as a query, or the list of forced orders, reports it."""
    if not isinstance(row, dict):
        raise Unreadable("no order")
    symbol, client_id = text(row, "symbol"), text(row, "clientOrderId")
    order_id, updated = whole(row.get("orderId")), whole(row.get("updateTime"))
    side_word, status_word = text(row, "side"), text(row, "status")
    one_way(row)
    reduce_only = flag(row, "reduceOnly")
    requested, filled = quantity(line, row.get("origQty")), quantity(line, row.get("executedQty"))
    average = None
    if "avgPrice" in row and row["avgPrice"] is not None:
        average = amount(row["avgPrice"])
    if symbol != instrument["symbol"]:
        raise Unreadable(f"an order of {symbol}")
    if status_word not in ORDER_STATUSES:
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
        "reduce_only": reduce_only,
        "origin": origin_of(client_id),
        "status": ORDER_STATUSES[status_word],
        "requested": requested,
        "filled": filled,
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
    if size_of(held) == 0 or D(figures["price"]) <= 0 or side_word not in SIDES:
        raise Unreadable("no trade")
    fill = {
        "trade_id": str(trade_id),
        "venue_order_id": str(order_id),
        "client_id": None,
        "instrument": instrument,
        "origin": "Client",
        "side": SIDES[side_word],
        "price": figures["price"],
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


def liquidation_of(line, instrument, rows):
    """What a line's rows of positions say of `instrument`'s liquidation:
    Binance's own price, or why it gave none. It is never worked out."""
    row = next((row for row in rows if row["symbol"] == instrument["symbol"]), None)
    if row is None or D(amount(row["positionAmt"])) == 0:
        return {"Unavailable": "NoPosition"}
    stated = amount(row["liquidationPrice"])
    # Binance writes 0 where it has none.
    return {"Price": stated} if D(stated) > 0 else {"Unavailable": "ReportedZero"}


# The coverage check of the shared contract (ADR 0002 §7): what a stop read
# back must show to protect a position.


def gap_of(stop, instrument, held):
    """Why `stop` does not cover what the account holds, or None."""
    if stop["instrument"] != instrument:
        return "other_instrument"
    if held is None:
        return "flat"
    side, size = held
    if stop["position_side"] != side:
        return "wrong_side"
    if stop["status"] != "Active":
        return "not_active"
    if stop["scope"] != "WholePosition":
        covers = stop["scope"]["Quantity"]
        if list(covers) != list(size) or size_of(covers) < size_of(size):
            return "too_small"
    if stop["basis"] is None:
        return "basis_unreported"
    return None


def ours_gap(stop, instrument, held, recorded):
    """Why `stop` is not QuantForge's own stop covering the position as it
    was recorded: on the mark price, at the recorded trigger and price
    protection."""
    gap = gap_of(stop, instrument, held)
    if gap is not None:
        return gap
    as_recorded = (D(stop["trigger_price"]) == D(recorded["trigger_price"]) and stop["basis"] == "Mark"
                   and recorded["basis"] == "Mark" and stop["price_protection"] == recorded["price_protection"])
    return None if as_recorded else "not_as_recorded"


# The venue of a case: the answers it gives, and what was asked of it.


def encoded(params):
    return "&".join(f"{name}={urllib.parse.quote(str(value), safe='-._~')}" for name, value in params)


class Venue:
    def __init__(self, line, answers, errors):
        self.line = line
        self.answers = list(answers)
        self.errors = errors
        self.asked = []
        self.liquidation = None

    def clock(self):
        return NOW_MS + TICK_MS * len(self.asked)

    def send(self, role, params):
        """One send of the request `role` names: its answer, or the kind it
        is refused with."""
        at = REQUESTS[self.line][role]
        query = encoded(params)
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

    def ask(self, role, params, effect="read"):
        """The request, sent again where Binance says it did nothing and
        what it does may go again: a read, and an order of the protective
        lane, which opens nothing. A read goes again after an unknown
        outcome too, since it changes nothing. A cancel never does."""
        for sends in range(1, MAX_SENDS + 1):
            try:
                return self.send(role, params)
            except Refusal as refusal:
                again = refusal.kind == "unavailable" and effect != "cancel"
                again = again or (effect == "read" and refusal.kind == "outcome_unknown")
                if not again or sends == MAX_SENDS:
                    raise

    def refused_with(self):
        """Binance's own code for the refusal the last request met."""
        body = self.asked[-1]["answer"]
        return body.get("code") if isinstance(body, dict) else None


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


def nothing_done(kind):
    """The kind a step fails with where a reading it is decided on failed
    with `kind`, and nothing was sent: one that says nothing was done."""
    return "unavailable" if kind in ("transport", "outcome_unknown", "other") else kind


# The calls: what each asks, in order, and what it comes to.


def line_of(instrument, venue):
    if instrument["exchange"] != EXCHANGE[venue.line]:
        raise Refusal("invalid_request")
    return venue.line


def stop_params(stop):
    """What a stop is sent as: one of two things it closes, never both."""
    instrument = stop["instrument"]
    params = [("algoType", "CONDITIONAL"), ("symbol", instrument["symbol"]), ("side", CLOSES[stop["position_side"]]),
              ("positionSide", "BOTH"), ("type", "STOP_MARKET"), ("triggerPrice", stop["trigger_price"]),
              ("workingType", "MARK_PRICE"),
              ("priceProtect", {"Enabled": "true", "Disabled": "false"}[stop["price_protection"]])]
    if stop["scope"] == "WholePosition":
        params.append(("closePosition", "true"))
    else:
        params += [("quantity", next(iter(stop["scope"]["Quantity"].values()))), ("reduceOnly", "true")]
    return params + [("clientAlgoId", stop["client_order_id"]), ("newOrderRespType", "ACK")]


def placeable(lane, stop):
    """What a stop of QuantForge's must be before it is sent: one of the
    protective lane, on the mark price, that says whether Binance protects
    its trigger."""
    if lane != "protective" or stop["basis"] != "Mark" or stop["price_protection"] == "NotApplicable":
        raise Refusal("invalid_request")


def decided_on(read):
    """What a cancel or a replacement is decided on, read. Nothing is sent
    where the reading fails, so it fails with a kind that says nothing was
    done, whatever kind the reading failed with: an answer that cannot be
    read is a refusal, and never an outcome that is unknown."""
    try:
        return read()
    except Unreadable:
        raise Refusal("rejected")
    except Refusal as refusal:
        raise Refusal(nothing_done(refusal.kind))


def place_stop(venue, lane, stop):
    """A stop placed: the reference its acknowledgement names, or
    "PriceCrossed" where Binance says it would trigger at once."""
    instrument = stop["instrument"]
    line_of(instrument, venue)
    placeable(lane, stop)
    try:
        answer = venue.ask("place_stop", stop_params(stop), effect="order")
        return {"Placed": placed_stop(answer, instrument["symbol"], stop["client_order_id"])}
    except Unreadable:
        # Binance answered, and not with a refusal: the stop may stand.
        raise Refusal("outcome_unknown")
    except Refusal as refusal:
        code = venue.refused_with()
        if refusal.kind == "rejected" and code in WOULD_TRIGGER:
            return "PriceCrossed"
        if code == DUPLICATE_CLIENT_ORDER_ID:
            raise Refusal("outcome_unknown")
        raise


def open_stops(venue, instrument):
    line = line_of(instrument, venue)
    rows = venue.ask("open_stops", [("symbol", instrument["symbol"])])
    if not isinstance(rows, list):
        raise Unreadable("no list of conditional orders")
    stops = [read_stop(line, instrument, row) for row in rows]
    return [stop for stop in stops if stop is not None]


def held_stop(venue, instrument, by, named):
    """The stop Binance holds under a client ID or under its own number, or
    None where it knows no such order."""
    line = line_of(instrument, venue)
    try:
        row = venue.ask("stop", [(by, named)])
    except Refusal as refusal:
        if refusal.kind != "unknown_order":
            raise
        return None
    stop = read_stop(line, instrument, row)
    if stop is None:
        raise Unreadable("a conditional order that is no stop of a position")
    found = stop["stop"]["Algo"]
    if found["client_id" if by == "clientAlgoId" else "algo_id"] != named:
        raise Unreadable("another stop")
    return stop


def looked_up(venue, found):
    return {"NotFound": {"queried_at_ms": venue.clock()}} if found is None else {"Found": found}


def same_stop(found, asked):
    """Whether the stop Binance holds is the one a reference names: by
    Binance's number, and by the client ID where the reference states one."""
    held, named = found.get("Algo"), asked.get("Algo")
    if held is None or named is None or held["algo_id"] != named["algo_id"]:
        return False
    return named["client_id"] is None or named["client_id"] == held["client_id"]


def stop_sent_as(venue, instrument, client_id):
    return looked_up(venue, held_stop(venue, instrument, "clientAlgoId", client_id))


def stop_of(venue, instrument, ref):
    """One stop by its reference: asked by the client ID QuantForge wrote
    where it carries one, by Binance's number otherwise, and held to both."""
    line_of(instrument, venue)
    if "Algo" not in ref:
        raise Refusal("invalid_request")
    named = ref["Algo"]
    if leg_of(named["client_id"]) is not None:
        found = held_stop(venue, instrument, "clientAlgoId", named["client_id"])
    else:
        found = held_stop(venue, instrument, "algoId", named["algo_id"])
    if found is not None and not same_stop(found["stop"], ref):
        raise Unreadable("another stop")
    return looked_up(venue, found)


def position_of(venue, instrument):
    """What the account holds of `instrument`, as a position is read: its
    row, and then what its line says the leverage and the margin with."""
    line = line_of(instrument, venue)
    symbol = instrument["symbol"]
    if line == "linear":
        rows = venue.ask("positions", [("symbol", symbol)])
        held = held_now(line, instrument, rows)
        configs = venue.ask("symbol_config", [("symbol", symbol)])
        if not isinstance(configs, list) or not any(row.get("symbol") == symbol for row in configs):
            raise Unreadable("no configuration of the symbol")
    else:
        rows = venue.ask("positions", [("marginAsset", instrument["settle"])])
        held = held_now(line, instrument, rows)
        account = venue.ask("account", [])
        if not isinstance(account, dict) or not isinstance(account.get("positions"), list):
            raise Unreadable("no account")
    # What the position's own row says of its liquidation, for whoever reads it.
    venue.liquidation = liquidation_of(line, instrument, rows)
    return held


def own_stop(ref):
    """The client ID and the number of a stop QuantForge placed, which
    `ref` must be."""
    named = ref.get("Algo")
    if named is None or leg_of(named["client_id"]) not in ("stop", "bridge"):
        raise Refusal("invalid_request")
    return named["client_id"], named["algo_id"]


def cancel_named(venue, client_id, number):
    """The cancel itself, sent once."""
    try:
        cancelled_stop(venue.ask("cancel_stop", [("clientAlgoId", client_id)], effect="cancel"), client_id, number)
    except Unreadable:
        raise Refusal("outcome_unknown")


def another(stop, client_id, number):
    """Whether a stop of the open list is another than the one a cancel
    names: under another number and under another client ID. One that
    shares either covers nothing here, since the cancel names its stop by
    the client ID alone, and Binance says which stop it took only after."""
    named = stop.get("Algo")
    return named is not None and named["algo_id"] != number and named["client_id"] != client_id


def cancel_stop(venue, lane, instrument, ref):
    """A stop QuantForge placed, cancelled only where that takes no
    protection from what the account still holds."""
    line_of(instrument, venue)
    client_id, number = own_stop(ref)
    # What a cancel is decided on is read in the protective lane alone: a
    # monitor's read may be the answer another was given a moment before.
    if lane != "protective":
        raise Refusal("invalid_request")
    found = decided_on(lambda: held_stop(venue, instrument, "clientAlgoId", client_id))
    if found is None:
        raise Refusal("unknown_order")
    if not same_stop(found["stop"], ref):
        raise Refusal("rejected")
    if found["status"] != "Active":
        raise Refusal("unknown_order")
    held = decided_on(lambda: position_of(venue, instrument))
    if held is not None and held[0] == found["position_side"]:
        others = decided_on(lambda: open_stops(venue, instrument))
        covered = any(another(other["stop"], client_id, number) and gap_of(other, instrument, held) is None
                      for other in others)
        if not covered:
            raise Refusal("rejected")
    cancel_named(venue, client_id, number)


def verified(venue, asked, placed):
    """A stop read back with its position: it protects it, or the step
    fails."""
    instrument = asked["instrument"]
    looked = decided_on(lambda: stop_sent_as(venue, instrument, asked["client_order_id"]))
    if "Found" not in looked:
        raise Refusal("rejected")
    found = looked["Found"]
    if not same_stop(found["stop"], placed) or found["scope"] != asked["scope"]:
        raise Refusal("rejected")
    held = decided_on(lambda: position_of(venue, instrument))
    if ours_gap(found, instrument, held, asked) is not None:
        raise Refusal("rejected")


def placed_or_ended(venue, lane, stop):
    placement = place_stop(venue, lane, stop)
    if placement == "PriceCrossed":
        raise Refusal("rejected")
    return placement["Placed"]


def replace_stop(venue, lane, current, replacement, bridge):
    """A stop replaced through a bridge: one fixed sequence, in which a
    step that fails ends it and leaves what is in place."""
    def step(remaining, work):
        try:
            return work()
        except Unreadable:
            raise Ended("invalid_response", remaining)
        except Refusal as refusal:
            raise Ended(refusal.kind, remaining)

    old_id, old_number = step([current], lambda: own_stop(current))
    one = (replacement["instrument"] == bridge["instrument"]
           and replacement["position_side"] == bridge["position_side"]
           and replacement["scope"] == "WholePosition" and bridge["scope"] != "WholePosition"
           and old_id not in (replacement["client_order_id"], bridge["client_order_id"]))
    if not one:
        raise Ended("invalid_request", [current])
    # Each of the two stops has to be one that can be placed: no stop is
    # cancelled for one that could never take its place.
    step([current], lambda: [placeable(lane, bridge), placeable(lane, replacement)])
    # The stop to be replaced is read first. Its cancel names it by a client
    # ID alone, and the answer to a cancel names no symbol: only the stop
    # read back says that it is this position's own, and still waits.
    found = step([current], lambda: decided_on(
        lambda: held_stop(venue, replacement["instrument"], "clientAlgoId", old_id)))
    if found is None:
        # Binance may yet come to know it: it is listed, and looked up.
        raise Ended("unknown_order", [current])
    if not same_stop(found["stop"], current):
        raise Ended("rejected", [current])
    if found["position_side"] != replacement["position_side"]:
        raise Ended("invalid_request", [current])
    if found["status"] != "Active":
        # A stop that no longer waits is not replaced. One that has ended is
        # not in place; one that has triggered still works, through the order
        # it became, and stays listed.
        raise Ended("unknown_order", [current] if found["status"] == "Triggered" else [])
    bridged = step([current], lambda: placed_or_ended(venue, lane, bridge))
    step([current, bridged], lambda: verified(venue, bridge, bridged))
    try:
        cancel_named(venue, old_id, old_number)
    except Refusal as refusal:
        # A stop that is no longer open is not in place: any other may be.
        raise Ended(refusal.kind, [bridged] if refusal.kind == "unknown_order" else [current, bridged])
    placed = step([bridged], lambda: placed_or_ended(venue, lane, replacement))
    step([bridged, placed], lambda: verified(venue, replacement, placed))
    try:
        cancel_named(venue, bridge["client_order_id"], bridged["Algo"]["algo_id"])
    except Refusal as refusal:
        raise Ended(refusal.kind, [placed] if refusal.kind == "unknown_order" else [placed, bridged])
    return placed


def read_whole(ask, per_page, start, end):
    """Every row of a window: `ask(start, end)` is one request for a span of
    at most seven days, and an answer that comes full is read again as two
    halves, since nothing says which rows a full answer leaves out. Each
    span comes with the rows of its own answer."""
    spans = collections.deque()
    while True:
        last = min(start + SPAN_MS, end)
        spans.append((start, last))
        if last >= end:
            break
        start = last + 1
    read = []
    while spans:
        first, last = spans.popleft()
        rows = ask(first, last)
        if not isinstance(rows, list) or len(rows) > per_page:
            raise Unreadable("no list, or more than were asked for")
        if len(rows) == per_page:
            if first == last:
                raise Unreadable("a millisecond that fills an answer")
            middle = first + (last - first) // 2
            spans.appendleft((middle + 1, last))
            spans.appendleft((first, middle))
            continue
        read.append((first, last, rows))
    return read


def forced_orders(venue, instrument, window):
    """The orders Binance itself placed on the instrument, oldest first."""
    line = line_of(instrument, venue)

    def ask(first, last):
        return venue.ask("forced_orders", [("symbol", instrument["symbol"]), ("startTime", first), ("endTime", last),
                                           ("limit", FORCED_ORDERS_PER_PAGE)])

    return forced_of(ask, line, instrument, window["start_ms"], window["end_ms"])


def forced_of(ask, line, instrument, start, end):
    found, seen = [], set()
    for _, _, rows in read_whole(ask, FORCED_ORDERS_PER_PAGE, start, end):
        for row in rows:
            order = read_order(line, instrument, row)
            if order["origin"] == "Client":
                raise Unreadable("an order an account holder placed among those Binance placed itself")
            if order["venue_order_id"] in seen:
                raise Unreadable("a forced order twice")
            seen.add(order["venue_order_id"])
            found.append(order)
    return sorted(found, key=lambda order: (order["updated_at_ms"], int(order["venue_order_id"])))


def fills_of(venue, instrument, window):
    """Every trade of a window, oldest first."""
    line = line_of(instrument, venue)

    def ask(first, last):
        return venue.ask("trades", [("symbol", instrument["symbol"]), ("startTime", first), ("endTime", last),
                                    ("limit", TRADES_PER_PAGE)])

    found, seen = [], set()
    for first, last, rows in read_whole(ask, TRADES_PER_PAGE, window["start_ms"], window["end_ms"]):
        for row in rows:
            made, trade_id, fill = read_trade(line, instrument, row)
            if not first <= made <= last or trade_id in seen:
                raise Unreadable("a trade outside the span, or twice")
            seen.add(trade_id)
            found.append((made, trade_id, fill))
    return [fill for _, _, fill in sorted(found, key=lambda trade: trade[:2])]


def told_by(fill, orders):
    """A fill, told who placed its order by orders read back: its own order
    is the one of its instrument under Binance's ID for it."""
    for order in orders:
        if order["instrument"] == fill["instrument"] and order["venue_order_id"] == fill["venue_order_id"]:
            return dict(fill, origin=order["origin"], client_id=fill["client_id"] or order["client_id"])
    return fill


def call_place_stop(venue, case):
    return {"ok": place_stop(venue, case["lane"], case["stop"])}


def call_stops(venue, case):
    return {"ok": open_stops(venue, case["instrument"])}


def call_stop(venue, case):
    return {"ok": stop_of(venue, case["instrument"], case["ref"])}


def call_stop_sent_as(venue, case):
    line_of(case["instrument"], venue)
    return {"ok": stop_sent_as(venue, case["instrument"], case["client_order_id"])}


def call_cancel_stop(venue, case):
    cancel_stop(venue, case["lane"], case["instrument"], case["ref"])
    return {"ok": "cancelled"}


def call_replace_stop(venue, case):
    return {"ok": replace_stop(venue, case["lane"], case["current"], case["replacement"], case["bridge"])}


def call_forced_orders(venue, case):
    return {"ok": forced_orders(venue, case["instrument"], case["window"])}


CALLS = {
    "place_stop": call_place_stop,
    "stops": call_stops,
    "stop": call_stop,
    "stop_sent_as": call_stop_sent_as,
    "cancel_stop": call_cancel_stop,
    "replace_stop": call_replace_stop,
    "forced_orders": call_forced_orders,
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


def client_order_id(operation, leg, attempt=1, epoch=1):
    """Layout 1 of QuantForge's client order IDs."""
    return f"qf1-{OWNER}-{base36(epoch)}-{base36(operation)}-{leg}{base36(attempt)}"


UNKNOWN = {"code": -1000, "msg": "Unknown error, please check your request or try again later."}
NOT_DONE = {"code": 0, "msg": "Service Unavailable."}
NO_KEY = {"code": -2015, "msg": "Invalid API-key, IP, or permissions for action."}
NO_SUCH_ORDER = {"code": -2013, "msg": "Order does not exist."}
NOT_OPEN = {"code": -2011, "msg": "Unknown order sent."}
WOULD_TRIGGER_NOW = {"code": -2021, "msg": "Order would immediately trigger."}


def given(line, role, body, params=(), status=200):
    """One answer of a case's venue, to the request `role` names on `line`."""
    at = REQUESTS[line][role]
    return {"method": at["method"], "path": at["path"], "query": encoded(params), "status": status, "answer": body}


def places(value, count=8):
    return format(D(value).quantize(D(1).scaleb(-count), rounding=decimal.ROUND_HALF_EVEN), "f")


def pair_of(symbol):
    return symbol.split("_")[0] if "_" in symbol else symbol


# What each endpoint answers, as its page's example has it.


def algo(instrument, number, client_id, side_word, status, trigger, kind="STOP_MARKET", closes_all=True,
         reduces=False, held="0", working="MARK_PRICE", protect=False, became="", filled_at="0.00000",
         created=1750485492076, updated=None, triggered_at=0):
    """A conditional order as a query reports it. A close-all states a
    quantity of 0, and an order that has not triggered an empty order ID."""
    row = {"algoId": number, "clientAlgoId": client_id, "algoType": "CONDITIONAL", "orderType": kind,
           "symbol": instrument["symbol"], "side": side_word, "positionSide": "BOTH",
           "timeInForce": "GTE_GTC" if closes_all else "GTC", "quantity": held, "algoStatus": status,
           "actualOrderId": became, "actualPrice": filled_at, "triggerPrice": trigger, "price": "0",
           "icebergQuantity": None, "tpOrderType": "", "selfTradePreventionMode": "EXPIRE_MAKER",
           "workingType": working, "priceMatch": "NONE", "closePosition": closes_all, "priceProtect": protect,
           "reduceOnly": reduces, "createTime": created, "updateTime": updated or created,
           "triggerTime": triggered_at, "goodTillDate": 0}
    if became:
        row.update({"actualType": "MARKET", "actualQty": held})
    return row


def acknowledged(instrument, number, stop):
    """The immediate answer to a new stop, as its page's example has one."""
    row = algo(instrument, number, stop["client_order_id"], CLOSES[stop["position_side"]], "NEW",
               stop["trigger_price"], closes_all=stop["scope"] == "WholePosition",
               reduces=stop["scope"] != "WholePosition",
               held="0" if stop["scope"] == "WholePosition" else next(iter(stop["scope"]["Quantity"].values())),
               protect=stop["price_protection"] == "Enabled")
    for name in ("actualOrderId", "actualPrice", "tpOrderType"):
        del row[name]
    row.update({"activatePrice": "", "callbackRate": ""})
    return row


def cancel_ack(number, client_id, code="200"):
    return {"algoId": number, "clientAlgoId": client_id, "code": code, "msg": "success"}


def forced(line, instrument, order_id, client_id, side_word, amount_text, average, made, status="FILLED",
           filled=None):
    """A row of the account's forced orders."""
    filled = amount_text if filled is None else filled
    row = {"orderId": order_id, "symbol": instrument["symbol"], "pair": pair_of(instrument["symbol"]),
           "status": status, "clientOrderId": client_id, "price": average, "avgPrice": average,
           "origQty": amount_text, "executedQty": filled, "timeInForce": "IOC", "type": "LIMIT",
           "reduceOnly": False, "closePosition": False, "side": side_word, "positionSide": "BOTH",
           "stopPrice": "0", "workingType": "CONTRACT_PRICE", "origType": "LIMIT", "time": made,
           "updateTime": made + 43}
    if line == "linear":
        row.update({"cumQuote": places(D(filled) * D(average), 5), "cumBase": filled})
    else:
        row.update({"cumQuote": filled, "cumBase": "0", "priceProtect": False, "goodTillDate": 0})
    return row


def um_position(instrument, held, entry, mark, side="BOTH", margin_asset=None, liquidation="0"):
    notional = D(held) * D(mark)
    unrealized = D(held) * (D(mark) - D(entry))
    initial = abs(notional) / 5
    return {"symbol": instrument["symbol"], "positionSide": side, "positionAmt": held, "entryPrice": entry,
            "breakEvenPrice": entry, "markPrice": places(mark), "unRealizedProfit": places(unrealized),
            "liquidationPrice": liquidation, "isolatedMargin": "0", "notional": places(notional),
            "marginAsset": margin_asset or instrument["settle"], "isolatedWallet": "0",
            "initialMargin": places(initial), "maintMargin": places(abs(notional) * D("0.004")),
            "positionInitialMargin": places(initial), "openOrderInitialMargin": "0", "adl": 2,
            "bidNotional": "0", "askNotional": "0", "updateTime": 1720736417660}


def cm_position(instrument, held, entry, mark, face, side="BOTH", liquidation="0"):
    flat = D(held) == 0
    unrealized = D(0) if flat else D(held) * face * (1 / D(entry) - 1 / D(mark))
    return {"symbol": instrument["symbol"], "positionAmt": held, "entryPrice": entry, "breakEvenPrice": entry,
            "markPrice": places(mark), "unRealizedProfit": places(unrealized), "liquidationPrice": liquidation,
            "leverage": "20", "maxQty": "50", "marginType": "cross", "isolatedMargin": "0.00000000",
            "isAutoAddMargin": "false", "positionSide": side, "updateTime": 0}


def symbol_config(instrument):
    return [{"symbol": instrument["symbol"], "marginType": "CROSSED", "isAutoAddMargin": False, "leverage": 5,
             "maxNotionalValue": "1000000"}]


CM_ACCOUNT = {"positions": [], "assets": [], "canTrade": True}

# What each line's reference contracts hold in the cases: the side, the
# size, the entry and the mark prices, the stop, and the face value.
HELD = {
    "SOLUSDT": ("linear", SOL, "Long", "4.38", "234.2300", "236.10", "200.00", None),
    "BTCUSDT": ("linear", BTC, "Short", "0.039", "84123.40", "83990.10", "86647.20", None),
    "BTCUSD_PERP": ("inverse", BTC_COIN, "Long", "135", "84123.4", "84500.00", "81599.6", D(100)),
    "ETHUSD_PERP": ("inverse", ETH_COIN, "Short", "100", "3012.34", "2998.10", "3105.56", D(10)),
}


def position_read(instrument, size=None, side=None, status=200, broken=None):
    """What a read of `instrument`'s position is answered with: its line's
    two requests, for `size` held on `side`, or the contract's own figures."""
    line, _, held_side, held_size, entry, mark, _, face = HELD[instrument["symbol"]]
    side, size = side or held_side, held_size if size is None else size
    signed = "0" if size == "none" else size if side == "Long" else "-" + size
    if line == "linear":
        rows = [] if size == "none" else [um_position(instrument, signed, entry, mark)]
        by = [("symbol", instrument["symbol"])]
        if broken is not None:
            return [given(line, "positions", broken, by, status)]
        return [given(line, "positions", rows, by), given(line, "symbol_config", symbol_config(instrument), by)]
    rows = [cm_position(instrument, signed, entry, mark, face)]
    by = [("marginAsset", instrument["settle"])]
    if broken is not None:
        return [given(line, "positions", broken, by, status)]
    return [given(line, "positions", rows, by), given(line, "account", CM_ACCOUNT)]


def stop_request(instrument, side, trigger, operation, leg="s", scope="WholePosition", attempt=1, basis="Mark",
                 protect="Disabled"):
    return {"instrument": instrument, "position_side": side, "trigger_price": trigger, "basis": basis,
            "price_protection": protect, "scope": scope, "client_order_id": client_order_id(operation, leg, attempt)}


def reduce_by(line, size):
    return {"Quantity": quantity(line, size)}


def held_as(instrument, number, stop, status="NEW", **more):
    """A stop QuantForge placed, as Binance reports it."""
    whole_position = stop["scope"] == "WholePosition"
    return algo(instrument, number, stop["client_order_id"], CLOSES[stop["position_side"]], status,
                stop["trigger_price"], closes_all=whole_position, reduces=not whole_position,
                held="0" if whole_position else next(iter(stop["scope"]["Quantity"].values())),
                protect=stop["price_protection"] == "Enabled", **more)


def CASES():
    """Every case, before it is run: its call, and the answers of its venue."""
    cases = []

    def case(name, what, line, call, venue, lane="protective", **arguments):
        cases.append({"name": name, "what": what, "line": line, "environment": "demo", "call": call, "lane": lane,
                      "account": ACCOUNT, "venue": venue, **arguments})

    by_client = lambda client_id: [("clientAlgoId", client_id)]
    by_number = lambda number: [("algoId", number)]
    by_symbol = lambda held: [("symbol", held["symbol"])]

    # A position's stop, LONG and SHORT, on each line: a close-all on the mark price.
    for number, (symbol, (line, held, side, size, _, _, trigger, _)) in enumerate(HELD.items()):
        stop = stop_request(held, side, trigger, 20 + number)
        word = f"{line}-stop-of-a-{side.lower()}"
        case(word, f"The stop of a {side.upper()} is a stop-market order on the closing side, {CLOSES[side]}, that "
             "closes all of its position as the mark price reaches it: no quantity, and no reduceOnly beside "
             "closePosition. Its answer is an acknowledgement, which names the stop and proves no protection",
             line, "place_stop", [given(line, "place_stop", acknowledged(held, 2146760 + number, stop),
                                        stop_params(stop))], stop=stop)
        bridge = stop_request(held, side, trigger, 20 + number, "b", reduce_by(line, size))
        case(f"{line}-bridge-of-a-{side.lower()}", "A bridge is the same stop for a quantity, in its line's unit, "
             "reduce-only: no closePosition beside them", line, "place_stop",
             [given(line, "place_stop", acknowledged(held, 2146770 + number, bridge), stop_params(bridge))],
             stop=bridge)
    sol = stop_request(SOL, "Long", "200.00", 20)
    sol_sent = stop_params(sol)
    eth = stop_request(ETH_COIN, "Short", "3105.56", 23)
    eth_sent = stop_params(eth)
    protected = stop_request(SOL, "Long", "200.00", 20, protect="Enabled")
    case("stop-with-price-protection", "A stop says whether Binance protects its trigger, by name: with it, a "
         "trigger waits while the mark and the last price are further apart than the symbol's threshold", "linear",
         "place_stop", [given("linear", "place_stop", acknowledged(SOL, 2146760, protected),
                              stop_params(protected))], stop=protected)
    life = stop_request(LIFE, "Long", "0.01120", 24)
    case("stop-of-a-symbol-outside-ascii", "A symbol outside ASCII is percent-encoded once, as UTF-8, in the query "
         "that is signed and sent", "linear", "place_stop",
         [given("linear", "place_stop", acknowledged(LIFE, 31, life), stop_params(life))], stop=life)

    # A price that has crossed the trigger is final, and no error.
    case("stop-the-price-has-crossed", "Binance refuses a stop that would trigger as it is placed: the price has "
         "crossed it, which is final, and sends the position to its protective close", "linear", "place_stop",
         [given("linear", "place_stop", WOULD_TRIGGER_NOW, sol_sent, 400)], stop=sol)
    case("inverse-stop-the-price-has-crossed", "COIN-M refuses it in the same words, and in those of a stop that "
         "\"will be triggered immediately\"", "inverse", "place_stop",
         [given("inverse", "place_stop", {"code": -4142, "msg": "REJECT: take profit or stop order will be "
                                          "triggered immediately."}, eth_sent, 400)], stop=eth)

    # A stop whose outcome is not known is never told as a refusal.
    for line, stop, sent in (("linear", sol, sol_sent), ("inverse", eth, eth_sent)):
        case(f"{line}-stop-whose-answer-is-lost", "An answer that leaves open whether Binance took the stop is an "
             "unknown outcome: the stop is looked up by its client ID before another is placed", line, "place_stop",
             [given(line, "place_stop", UNKNOWN, sent, 503)], stop=stop)
    case("stop-that-times-out-behind-binance", "A timeout behind Binance's own servers leaves the send and the "
         "execution unknown", "linear", "place_stop",
         [given("linear", "place_stop", {"code": -1007, "msg": "Timeout waiting for response from backend server. "
                                         "Send status unknown; execution status unknown."}, sol_sent, 400)],
         stop=sol)
    case("stop-under-a-client-id-an-open-order-carries", "Binance refuses a client ID an open order already "
         "carries: a stop stands under it, so this is no refusal, and the stop is looked up", "linear", "place_stop",
         [given("linear", "place_stop", {"code": DUPLICATE_CLIENT_ORDER_ID, "msg": "clientOrderId is duplicated"},
                sol_sent, 400)], stop=sol)
    other = stop_request(SOL, "Long", "200.00", 19)
    case("stop-whose-acknowledgement-names-another", "Binance answered that it took a stop, and names another: "
         "what became of this one is unknown", "linear", "place_stop",
         [given("linear", "place_stop", acknowledged(SOL, 2146760, other), sol_sent)], stop=sol)
    case("stop-whose-acknowledgement-is-of-another-symbol", "Nor is an acknowledgement of another symbol this "
         "stop's", "linear", "place_stop",
         [given("linear", "place_stop", dict(acknowledged(SOL, 2146760, sol), symbol="BTCUSDT"), sol_sent)],
         stop=sol)
    case("stop-whose-acknowledgement-cannot-be-read", "A number that is text where a whole number belongs is an "
         "answer that cannot be read, and no refusal: the stop may stand", "linear", "place_stop",
         [given("linear", "place_stop", dict(acknowledged(SOL, 2146760, sol), algoId="2146760"), sol_sent)],
         stop=sol)
    case("stop-binance-says-it-did-not-take", "A stop Binance answers as not taken goes again, under the same "
         "client ID: it can only close, whenever it arrives", "linear", "place_stop",
         [given("linear", "place_stop", NOT_DONE, sol_sent, 503),
          given("linear", "place_stop", acknowledged(SOL, 2146760, sol), sol_sent)], stop=sol)

    # What Binance refuses is refused, and sent once.
    refusals = [
        ("for-too-many-conditional-orders", -4045, "Reach max stop order limit.", "An account holds 200 "
         "conditional orders at most across all symbols"),
        ("off-the-tick", -4014, "Price not increased by tick size.", "A trigger price off the tick is Binance's to "
         "refuse"),
        ("of-an-account-in-hedge-mode", -4061, "Order's position side does not match user's setting.",
         "An account in hedge mode takes no stop of one-way mode"),
        ("with-a-parameter-it-does-not-take", -1106, "Parameter 'reduceonly' sent when not required.",
         "A parameter Binance does not take beside another is its to refuse"),
    ]
    for word, code, message, what in refusals:
        case(f"stop-binance-refuses-{word}", f"{what}: its refusal is a protection failure for its caller to "
             "answer, and the stop is not sent again", "linear", "place_stop",
             [given("linear", "place_stop", {"code": code, "msg": message}, sol_sent, 400)], stop=sol)
    case("stop-the-key-may-not-place", "A refused key places nothing", "inverse", "place_stop",
         [given("inverse", "place_stop", NO_KEY, eth_sent, 401)], stop=eth)

    # What is refused before anything is sent.
    for lane in ("ordinary", "monitoring"):
        case(f"stop-in-the-{lane}-lane", "A stop goes in the protective lane alone: an order of any other lane is "
             "counted as one that may open exposure", "linear", "place_stop", [], lane=lane, stop=sol)
    for basis in ("Last", "Index"):
        case(f"stop-on-the-{basis.lower()}-price", "A stop of QuantForge's triggers on the mark price, which is "
             "what liquidates a position: any other is not sent", "linear", "place_stop", [],
             stop=stop_request(SOL, "Long", "200.00", 20, basis=basis))
    case("stop-that-does-not-say-its-price-protection", "Binance protects a stop's trigger or does not, and its "
         "own default is not relied on: a stop that says neither is not sent", "linear", "place_stop", [],
         stop=stop_request(SOL, "Long", "200.00", 20, protect="NotApplicable"))
    case("stop-of-another-lines-instrument", "A line is sent no stop of the other's instrument", "linear",
         "place_stop", [], stop=eth)

    # The stop inventory: what protects a position, anyone's.
    ours = held_as(SOL, 2146760, sol)
    operators = algo(SOL, 2148627, "web_Zr8pQ1x7", "SELL", "NEW", "210.50", closes_all=False, reduces=True,
                     held="4.38", working="CONTRACT_PRICE", protect=True)
    others = [
        algo(SOL, 2148630, "web_tp", "SELL", "NEW", "260.00", kind="TAKE_PROFIT_MARKET"),
        algo(SOL, 2148631, "web_limit", "SELL", "NEW", "205.00", kind="STOP", closes_all=False, reduces=True,
             held="4.38"),
        algo(SOL, 2148632, "web_trail", "SELL", "NEW", "0", kind="TRAILING_STOP_MARKET", closes_all=False,
             reduces=True, held="4.38"),
        algo(SOL, 2148633, "web_entry", "BUY", "NEW", "250.00", closes_all=False, reduces=False, held="2.00"),
    ]
    case("linear-stops", "Every stop of the instrument, QuantForge's own and an operator's, each with what "
         "triggers it and what it closes. A take-profit, a stop with a limit price, a trailing stop and a "
         "stop-market that may open exposure protect no position, and are no stop", "linear", "stops",
         [given("linear", "open_stops", [ours, operators] + others, by_symbol(SOL))], instrument=SOL)
    eth_bridge = stop_request(ETH_COIN, "Short", "3105.56", 23, "b", reduce_by("inverse", "100"))
    case("inverse-stops", "COIN-M's stops, a close-all and one for a count of contracts", "inverse", "stops",
         [given("inverse", "open_stops", [held_as(ETH_COIN, 2146763, eth), held_as(ETH_COIN, 2146773, eth_bridge)],
                by_symbol(ETH_COIN))], instrument=ETH_COIN)
    case("no-stops", "With no conditional order open, an empty inventory", "linear", "stops",
         [given("linear", "open_stops", [], by_symbol(SOL))], instrument=SOL)
    case("no-stop-among-other-conditional-orders", "Conditional orders that are no stop leave the inventory empty: "
         "a position they are on is not protected by them", "linear", "stops",
         [given("linear", "open_stops", others, by_symbol(SOL))], instrument=SOL)
    unstated = [dict(ours, quantity=said) for said in ("", "0.000", None)]
    del unstated[2]["quantity"]
    for row, number in zip(unstated, (2146761, 2146762, 2146764)):
        row["algoId"] = number
    case("stops-whose-close-all-states-no-quantity", "What a close-all states for a quantity is not read: it "
         "closes whatever is held, and may state nothing", "linear", "stops",
         [given("linear", "open_stops", unstated, by_symbol(SOL))], instrument=SOL)
    silent = dict(ours)
    del silent["workingType"]
    case("stop-that-does-not-say-what-triggers-it", "A stop that states no working type reports no trigger basis, "
         "and covers nothing", "linear", "stops", [given("linear", "open_stops", [silent], by_symbol(SOL))],
         instrument=SOL)
    case("stops-with-one-that-has-triggered", "A stop that has met its trigger is on its way to the book, with or "
         "without the order it became", "linear", "stops",
         [given("linear", "open_stops",
                [dict(ours, algoStatus="TRIGGERING"),
                 dict(held_as(SOL, 2146765, stop_request(SOL, "Long", "201.00", 21)), algoStatus="TRIGGERED",
                      actualOrderId="8389765620")], by_symbol(SOL))], instrument=SOL)

    def unread(name, what, rows, line="linear", held=SOL):
        case(name, what, line, "stops", [given(line, "open_stops", rows, by_symbol(held))], instrument=held)

    unread("stops-with-one-of-another-symbol", "Both lines' data may come from either host: a row of another "
           "symbol than was asked is no answer, stop or not", [ours, dict(others[0], symbol="BTCUSDT")])
    unread("stops-of-one-position-side", "A stop of one position side is a hedge-mode account's",
           [dict(ours, positionSide="LONG")])
    unread("stops-with-a-status-its-page-does-not-list", "A status its page does not list is not guessed at",
           [dict(ours, algoStatus="PENDING_CANCEL")])
    unread("stops-with-a-working-type-its-page-does-not-list", "Nor a working type", [dict(ours,
           workingType="INDEX_PRICE")])
    unread("stops-with-one-that-reduces-by-nothing", "A stop that is no close-all states what it reduces by",
           [dict(operators, quantity="0")])
    unread("stops-with-a-quantity-that-is-a-number", "An amount written as a JSON number is not read",
           [dict(operators, quantity=4.38)])
    unread("stops-with-a-trigger-price-of-zero", "A stop triggers at a price above zero",
           [dict(ours, triggerPrice="0")])
    unread("stops-with-a-side-that-is-none", "A side is BUY or SELL", [dict(ours, side="BOTH")])
    unread("stops-that-are-no-list", "One object where a list belongs is no answer", ours)
    unread("inverse-stops-of-half-a-contract", "A line that counts whole contracts holds no half of one",
           [dict(held_as(ETH_COIN, 2146773, eth_bridge), quantity="0.5")], "inverse", ETH_COIN)
    case("stops-the-key-may-not-read", "A refused key fails the read", "linear", "stops",
         [given("linear", "open_stops", NO_KEY, by_symbol(SOL), 401)], instrument=SOL)
    case("stops-of-another-lines-instrument", "A line is asked for no stop of the other's instrument", "inverse",
         "stops", [], instrument=SOL)

    # One stop, by its reference or by the client ID it was sent under.
    sol_id, sol_ref = sol["client_order_id"], algo_ref(2146760, sol["client_order_id"])
    ended = [
        ("new", "A stop that waits for its trigger", {}),
        ("triggering", "A stop that has met its trigger, forwarded to the book: no order names it yet",
         {"triggered_at": 1750514941540}),
        ("triggered", "A stop whose order is in the book, named by Binance's ID for it",
         {"became": "8389765620", "triggered_at": 1750514941540}),
        ("finished", "A stop whose order has ended, filled or not: what it filled is read from the order and the "
         "account's trades, by that order's ID", {"became": "8389765620", "filled_at": "199.8700",
                                                   "triggered_at": 1750514941540}),
        ("canceled", "A stop cancelled at the account's own request, by whichever interface: QuantForge's own "
         "cancels end so too, and which was whose is its ledger's to say", {}),
        ("rejected", "A stop Binance refused as it triggered, which is a protection failure",
         {"triggered_at": 1750514941540}),
        ("expired", "A stop Binance's system ended itself, as after its position closed", {}),
    ]
    for word, what, more in ended:
        row = held_as(SOL, 2146760, sol, word.upper(), updated=1750514941560, **more)
        case(f"linear-stop-that-is-{word}", what, "linear", "stop_sent_as",
             [given("linear", "stop", row, by_client(sol_id))], instrument=SOL, client_order_id=sol_id)
    eth_id = eth["client_order_id"]
    case("inverse-stop-that-is-finished", "COIN-M's stop, read back the same way", "inverse", "stop_sent_as",
         [given("inverse", "stop", held_as(ETH_COIN, 2146763, eth, "FINISHED", became="8389765630",
                                           filled_at="3106.10", updated=1750514941560), by_client(eth_id))],
         instrument=ETH_COIN, client_order_id=eth_id)
    case("stop-whose-order-id-is-a-number", "The order a stop became is named by text on its page, and by a whole "
         "number wherever else Binance names an order: either is read", "linear", "stop_sent_as",
         [given("linear", "stop", dict(held_as(SOL, 2146760, sol, "FINISHED"), actualOrderId=8389765620),
                by_client(sol_id))], instrument=SOL, client_order_id=sol_id)
    for name, zero in (("text", "0"), ("number", 0)):
        case(f"stop-whose-order-id-is-a-zero-as-{name}", "No order has the number 0: a stop that states it for the "
             "order it became has become none", "linear", "stop_sent_as",
             [given("linear", "stop", dict(ours, actualOrderId=zero), by_client(sol_id))], instrument=SOL,
             client_order_id=sol_id)
    for line, held, client_id in (("linear", SOL, sol_id), ("inverse", ETH_COIN, eth_id)):
        case(f"{line}-stop-binance-does-not-know", "Not found, stamped with the time the answer came: it proves "
             "as little as it does of an order", line, "stop_sent_as",
             [given(line, "stop", NO_SUCH_ORDER, by_client(client_id), 400)], instrument=held,
             client_order_id=client_id)
    case("stop-by-the-client-id-quantforge-wrote", "A stop QuantForge placed is asked for by the client ID it "
         "wrote, which names one stop for good, and the answer is held to Binance's number", "linear", "stop",
         [given("linear", "stop", ours, by_client(sol_id))], instrument=SOL, ref=sol_ref)
    case("inverse-stop-by-the-client-id-quantforge-wrote", "COIN-M's query takes the same two names, and no "
         "symbol either", "inverse", "stop",
         [given("inverse", "stop", held_as(ETH_COIN, 2146763, eth), by_client(eth_id))], instrument=ETH_COIN,
         ref=algo_ref(2146763, eth_id))
    theirs = algo_ref(2148627, "web_Zr8pQ1x7")
    case("stop-of-an-operator-by-binances-number", "Anyone else's stop is asked for by Binance's own number, and "
         "the answer is held to the client ID its reference names", "linear", "stop",
         [given("linear", "stop", operators, by_number("2148627"))], instrument=SOL, ref=theirs)
    case("stop-whose-reference-names-no-client-id", "A reference without a client ID is asked for by number, and "
         "held to that alone", "linear", "stop",
         [given("linear", "stop", operators, by_number("2148627"))], instrument=SOL, ref=algo_ref(2148627, None))
    case("stop-by-reference-binance-does-not-know", "Not found by reference", "linear", "stop",
         [given("linear", "stop", NO_SUCH_ORDER, by_number("2148627"), 400)], instrument=SOL, ref=theirs)

    def unfound(name, what, row, ref=None, status=200):
        if ref is None:
            case(name, what, "linear", "stop_sent_as", [given("linear", "stop", row, by_client(sol_id), status)],
                 instrument=SOL, client_order_id=sol_id)
        else:
            named = ref["Algo"]
            by = by_client(named["client_id"]) if leg_of(named["client_id"]) else by_number(named["algo_id"])
            case(name, what, "linear", "stop", [given("linear", "stop", row, by, status)], instrument=SOL, ref=ref)

    unfound("stop-under-another-number", "A query takes no symbol, and each page says the number counts up for "
            "each symbol: an answer under another number than the reference names is not that stop",
            dict(ours, algoId=2146999), sol_ref)
    unfound("stop-under-another-client-id", "Nor is one under another client ID", dict(ours,
            clientAlgoId=client_order_id(19, "s")))
    unfound("operators-stop-under-another-client-id", "An operator's stop found under another client ID than its "
            "reference names is another order of that number", dict(operators, clientAlgoId="web_other"), theirs)
    unfound("stop-of-another-symbol", "A stop of another symbol is no answer", dict(ours, symbol="BTCUSDT"))
    unfound("stop-that-is-a-take-profit", "A conditional order under the ID that is no stop of a position cannot "
            "be read as one", dict(others[0], clientAlgoId=sol_id))
    unfound("stop-the-key-may-not-read", "A refused key is no \"not found\"", NO_KEY, status=401)
    case("stop-held-among-ordinary-orders", "Binance holds a position's stop as an algo order: a reference to an "
         "ordinary order names none, and nothing is asked", "linear", "stop", [], instrument=SOL,
         ref={"Order": {"order_id": "8389765519", "client_id": sol_id}})
    case("stop-of-another-lines-instrument-by-client-id", "A line is asked for no stop of the other's instrument",
         "inverse", "stop_sent_as", [], instrument=SOL, client_order_id=sol_id)

    # A cancel takes no protection from what remains.
    def cancel(name, what, venue, ref=sol_ref, held=SOL, line="linear", lane="protective"):
        case(name, what, line, "cancel_stop", venue, lane=lane, instrument=held, ref=ref)

    read = given("linear", "stop", ours, by_client(sol_id))
    gone = given("linear", "cancel_stop", cancel_ack(2146760, sol_id), by_client(sol_id))
    listed = lambda rows: given("linear", "open_stops", rows, by_symbol(SOL))
    bridge = stop_request(SOL, "Long", "200.00", 20, "b", reduce_by("linear", "4.38"))
    bridged = held_as(SOL, 2146770, bridge)
    cancel("cancel-of-a-stop-whose-position-is-flat", "USD-M lists no row for a symbol that holds nothing: the "
           "stop protects nothing, and is cancelled, by the client ID QuantForge wrote for it",
           [read] + position_read(SOL, "none") + [gone])
    cancel("cancel-of-a-stop-whose-position-is-held-on-the-other-side", "A position reversed by hand is not the "
           "one the stop closes", [read] + position_read(SOL, "4.38", "Short") + [gone])
    cancel("cancel-of-a-stop-another-covers", "While the position is held, a stop is cancelled only where another "
           "stays that covers all of it: here an operator's, for the whole quantity",
           [read] + position_read(SOL) + [listed([ours, operators]), gone])
    cancel("cancel-of-a-stop-its-bridge-covers", "Or QuantForge's own bridge",
           [read] + position_read(SOL) + [listed([ours, bridged]), gone])
    cancel("cancel-of-the-only-stop-of-a-position", "The only stop of a position still held is not cancelled: "
           "nothing is sent, and the position stays protected",
           [read] + position_read(SOL) + [listed([ours])])
    cancel("cancel-of-a-stop-beside-one-that-covers-less", "A stop for less than is held covers nothing",
           [read] + position_read(SOL) + [listed([ours, dict(operators, quantity="4.00")])])
    cancel("cancel-of-a-stop-beside-a-take-profit", "Nor does a take-profit, or a stop of the other side",
           [read] + position_read(SOL) + [listed([ours, others[0], dict(operators, side="BUY")])])
    cancel("cancel-of-a-stop-listed-under-another-client-id", "A row of the open list under the number of the "
           "stop to be cancelled is that stop, whatever client ID it states: it covers nothing once it is gone",
           [read] + position_read(SOL) + [listed([dict(ours, clientAlgoId="web_Zr8pQ1x7")])])
    cancel("cancel-of-a-stop-beside-one-under-its-own-client-id", "Nor does a second stop under the client ID the "
           "cancel names: the cancel names its stop by that ID alone, and may take either",
           [read] + position_read(SOL) + [listed([ours, dict(ours, algoId=2146999)])])
    cancel("cancel-of-a-stop-beside-one-that-has-triggered", "Nor one that is no longer waiting",
           [read] + position_read(SOL) + [listed([ours, dict(bridged, algoStatus="TRIGGERED")])])
    cancel("cancel-of-a-stop-binance-does-not-know", "A stop Binance does not hold is no stop to cancel",
           [given("linear", "stop", NO_SUCH_ORDER, by_client(sol_id), 400)])
    for word in ("finished", "canceled", "expired", "triggered"):
        cancel(f"cancel-of-a-stop-that-is-{word}", "A stop that is no longer waiting is no stop to cancel: nothing "
               "is sent for it", [given("linear", "stop", dict(ours, algoStatus=word.upper()), by_client(sol_id))])
    cancel("cancel-of-a-stop-held-under-another-number", "Binance holds the client ID under another number than "
           "the reference names: that is not the stop that was to be cancelled, and nothing is sent",
           [given("linear", "stop", dict(ours, algoId=2146999), by_client(sol_id))])
    cancel("cancel-of-an-operators-stop", "A stop under a client ID QuantForge did not write is not QuantForge's "
           "to cancel: nothing is asked", [], theirs)
    cancel("cancel-of-a-stop-without-a-client-id", "Nor one whose reference names none", [],
           algo_ref(2146760, None))
    cancel("cancel-of-an-entrys-id", "Nor an ID QuantForge wrote for an entry", [],
           algo_ref(2146760, client_order_id(20, "e")))
    cancel("cancel-of-an-ordinary-order", "Nor an ordinary order", [],
           {"Order": {"order_id": "8389765519", "client_id": sol_id}})
    cancel("cancel-whose-position-the-key-may-not-read", "Where the position cannot be read, nothing is sent",
           [read] + position_read(SOL, broken=NO_KEY, status=401))
    cancel("cancel-whose-position-read-has-an-unknown-outcome", "A reading whose own outcome is unknown says "
           "nothing of a cancel that was never sent: the cancel fails as one that did nothing",
           [read] + position_read(SOL, broken=UNKNOWN, status=503) * 3)
    cancel("cancel-whose-stop-read-has-an-unknown-outcome", "So does the first reading, of the stop itself",
           [given("linear", "stop", UNKNOWN, by_client(sol_id), 503)] * 3)
    cancel("cancel-whose-inventory-the-key-may-not-read", "Nor is anything sent where the other stops cannot be "
           "read", [read] + position_read(SOL) + [given("linear", "open_stops", NO_KEY, by_symbol(SOL), 401)])
    flat = [read] + position_read(SOL, "none")
    cancel("cancel-binance-refuses-as-no-longer-open", "A stop that ended between the reading and the cancel",
           flat + [given("linear", "cancel_stop", NOT_OPEN, by_client(sol_id), 400)])
    cancel("cancel-whose-answer-is-lost", "A cancel whose answer is lost may stand",
           flat + [given("linear", "cancel_stop", UNKNOWN, by_client(sol_id), 503)])
    cancel("cancel-binance-says-it-did-not-take", "A cancel Binance answers as not taken is sent once: whoever "
           "still wants it asks again, and the stop is read again first",
           flat + [given("linear", "cancel_stop", NOT_DONE, by_client(sol_id), 503)])
    cancel("cancel-whose-answer-names-another-stop", "An answer that names another stop says nothing of this one",
           flat + [given("linear", "cancel_stop", cancel_ack(2146999, sol_id), by_client(sol_id))])
    cancel("cancel-whose-answer-says-a-number", "The word a cancel's answer says of it is read as text or as a "
           "number", flat + [given("linear", "cancel_stop", cancel_ack(2146760, sol_id, 200), by_client(sol_id))])
    cancel("cancel-whose-answer-says-it-failed", "An answer that says anything but 200 of the cancel is none that "
           "acknowledges it", flat + [given("linear", "cancel_stop", cancel_ack(2146760, sol_id, "400"),
                                            by_client(sol_id))])
    eth_ref = algo_ref(2146763, eth_id)
    eth_row = held_as(ETH_COIN, 2146763, eth)
    eth_read = given("inverse", "stop", eth_row, by_client(eth_id))
    eth_gone = given("inverse", "cancel_stop", cancel_ack(2146763, eth_id), by_client(eth_id))
    cancel("inverse-cancel-of-a-stop-whose-position-is-flat", "COIN-M lists a flat symbol's row: nothing is held",
           [eth_read] + position_read(ETH_COIN, "none") + [eth_gone], eth_ref, ETH_COIN, "inverse")
    cancel("inverse-cancel-of-a-stop-its-bridge-covers", "The same in contracts",
           [eth_read] + position_read(ETH_COIN)
           + [given("inverse", "open_stops", [eth_row, held_as(ETH_COIN, 2146773, eth_bridge)],
                    by_symbol(ETH_COIN)), eth_gone], eth_ref, ETH_COIN, "inverse")
    cancel("inverse-cancel-of-the-only-stop-of-a-position", "And the only stop of a SHORT stays",
           [eth_read] + position_read(ETH_COIN)
           + [given("inverse", "open_stops", [eth_row], by_symbol(ETH_COIN))], eth_ref, ETH_COIN, "inverse")
    cancel("cancel-of-another-lines-instrument", "A line cancels no stop of the other's instrument", [], sol_ref,
           SOL, "inverse")
    for lane in ("ordinary", "monitoring"):
        cancel(f"cancel-in-the-{lane}-lane", "A stop is cancelled in the protective lane alone, where the position "
               "and the stops it is decided on are read from Binance each time: nothing is asked", [], lane=lane)
    return cases


def REPLACEMENTS():
    """The cases of a replacement, and of the orders Binance placed itself."""
    cases = []

    def case(name, what, line, call, venue, lane="protective", **arguments):
        cases.append({"name": name, "what": what, "line": line, "environment": "demo", "call": call, "lane": lane,
                      "account": ACCOUNT, "venue": venue, **arguments})

    by_client = lambda client_id: [("clientAlgoId", client_id)]

    def moved(symbol, new_trigger, size=None):
        """One replacement on a contract: the stop there is, the bridge and
        the new stop, each as Binance holds it once placed."""
        line, held, side, held_size, _, _, trigger, _ = HELD[symbol]
        old = stop_request(held, side, trigger, 20)
        bridge = stop_request(held, side, new_trigger, 30, "b", reduce_by(line, size or held_size))
        new = stop_request(held, side, new_trigger, 30)
        refs = {"old": algo_ref(2146760, old["client_order_id"]),
                "bridge": algo_ref(2146770, bridge["client_order_id"]),
                "new": algo_ref(2146780, new["client_order_id"])}
        return line, held, old, bridge, new, refs

    def steps(symbol, new_trigger, size=None):
        """What a replacement that goes through asks, in order, with each
        answer, by the name of its step."""
        line, held, old, bridge, new, refs = moved(symbol, new_trigger, size)
        asked = collections.OrderedDict()
        asked["old read"] = [given(line, "stop", held_as(held, 2146760, old), by_client(old["client_order_id"]))]
        asked["bridge"] = [given(line, "place_stop", acknowledged(held, 2146770, bridge), stop_params(bridge))]
        asked["bridge read"] = [given(line, "stop", held_as(held, 2146770, bridge),
                                      by_client(bridge["client_order_id"]))]
        asked["position"] = position_read(held)
        asked["old cancel"] = [given(line, "cancel_stop", cancel_ack(2146760, old["client_order_id"]),
                                     by_client(old["client_order_id"]))]
        asked["new"] = [given(line, "place_stop", acknowledged(held, 2146780, new), stop_params(new))]
        asked["new read"] = [given(line, "stop", held_as(held, 2146780, new), by_client(new["client_order_id"]))]
        asked["position again"] = position_read(held)
        asked["bridge cancel"] = [given(line, "cancel_stop", cancel_ack(2146770, bridge["client_order_id"]),
                                        by_client(bridge["client_order_id"]))]
        return line, held, old, bridge, new, refs, asked

    def replaced(name, what, symbol, new_trigger, until=None, instead=None, size=None, lane="protective",
                 **changed):
        """A replacement whose venue answers every step up to `until`, and
        `instead` at that step."""
        line, held, old, bridge, new, refs, asked = steps(symbol, new_trigger, size)
        venue = []
        for step, answers in asked.items():
            if step == until:
                venue += instead
                break
            venue += answers
        arguments = {"current": refs["old"], "replacement": new, "bridge": bridge}
        arguments.update(changed)
        case(name, what, line, "replace_stop", venue, lane=lane, **arguments)

    for symbol, new_trigger in (("SOLUSDT", "215.50"), ("BTCUSDT", "85210.00"), ("BTCUSD_PERP", "82850.0"),
                                ("ETHUSD_PERP", "3060.25")):
        line, _, side = HELD[symbol][:3]
        replaced(f"{line}-stop-of-a-{side.lower()}-replaced", "An algo order that has not triggered cannot be "
                 "changed, so a stop is replaced through a bridge: the stop there is is read, the bridge is placed "
                 "and read back with the position, which it must cover, and only then is the old stop cancelled; "
                 "the new stop is placed and read back the same way, and only then is the bridge cancelled",
                 symbol, new_trigger)

    line, held, old, bridge, new, refs, asked = steps("SOLUSDT", "215.50")
    bridge_sent, new_sent = stop_params(bridge), stop_params(new)
    bridge_id, new_id, old_id = bridge["client_order_id"], new["client_order_id"], old["client_order_id"]
    bridge_row, new_row = held_as(SOL, 2146770, bridge), held_as(SOL, 2146780, new)
    old_row = held_as(SOL, 2146760, old)

    def sol(name, what, until, instead, **changed):
        replaced(name, what, "SOLUSDT", "215.50", until, instead, **changed)

    # The stop to be replaced: until it is read as this position's own, and waiting, nothing is placed.
    def unread_old(name, what, answer, status=200, times=1):
        sol(name, what, "old read", [given("linear", "stop", answer, by_client(old_id), status)] * times)

    unread_old("replacement-of-a-stop-binance-does-not-know", "A stop Binance does not know is not replaced: no "
               "bridge is placed for it, and it is listed still, since Binance may yet come to know it",
               NO_SUCH_ORDER, 400)
    for word in ("finished", "canceled", "expired", "rejected"):
        unread_old(f"replacement-of-a-stop-that-is-{word}", "A stop that has ended is not in place, and is not "
                   "replaced: nothing is placed, and nothing is listed as left",
                   dict(old_row, algoStatus=word.upper()))
    for word in ("triggering", "triggered"):
        unread_old(f"replacement-of-a-stop-that-is-{word}", "A stop that has triggered is not replaced either, "
                   "and nothing is placed. It still works, through the order it became, so it stays listed",
                   dict(old_row, algoStatus=word.upper(), actualOrderId="8389765620"))
    unread_old("replacement-of-a-stop-of-another-instrument", "A cancel names its stop by a client ID alone, and "
               "its answer names no symbol, so the stop is read first: one Binance holds on another instrument is "
               "not this position's, and nothing is placed or cancelled for it",
               held_as(BTC, 2146760, dict(old, instrument=BTC)))
    unread_old("replacement-of-a-stop-held-under-another-number", "Nor one Binance holds under another number than "
               "the reference names", dict(old_row, algoId=2146999))
    unread_old("replacement-of-a-stop-of-the-other-side", "Nor one that closes the other side than its replacement "
               "does", dict(old_row, side="BUY"))
    unread_old("replacement-of-a-conditional-order-that-is-no-stop", "Nor a conditional order that is no stop of "
               "a position", dict(old_row, orderType="TAKE_PROFIT_MARKET"))
    unread_old("replacement-whose-old-stop-the-key-may-not-read", "Where the stop cannot be read, nothing is "
               "placed", NO_KEY, 401)
    unread_old("replacement-whose-old-stop-read-has-an-unknown-outcome", "A reading whose own outcome is unknown "
               "says nothing of a stop: the replacement fails as one that did nothing", UNKNOWN, 503, 3)

    # The bridge: until it is read back as covering the position, the old stop stays, uncancelled.
    sol("replacement-whose-bridge-the-price-has-crossed", "A bridge the price has already crossed is not placed: "
        "nothing else is sent, and the stop there was stays", "bridge",
        [given("linear", "place_stop", WOULD_TRIGGER_NOW, bridge_sent, 400)])
    sol("replacement-whose-bridge-binance-refuses", "Nor after any other refusal of the bridge", "bridge",
        [given("linear", "place_stop", {"code": -4045, "msg": "Reach max stop order limit."}, bridge_sent, 400)])
    sol("replacement-whose-bridges-answer-is-lost", "A bridge whose answer is lost may stand, and no number names "
        "it: the failure's kind says so, the old stop stays, and the bridge is looked up by its client ID",
        "bridge", [given("linear", "place_stop", UNKNOWN, bridge_sent, 503)])
    sol("replacement-whose-bridge-is-not-found-when-read-back", "An acknowledgement proves no protection: a bridge "
        "Binance does not hold when it is read back covers nothing, and the old stop is not cancelled",
        "bridge read", [given("linear", "stop", NO_SUCH_ORDER, by_client(bridge_id), 400)])
    sol("replacement-whose-bridge-has-triggered", "Nor does a bridge that is no longer waiting", "bridge read",
        [given("linear", "stop", dict(bridge_row, algoStatus="TRIGGERED", actualOrderId="8389765620"),
               by_client(bridge_id))] + position_read(SOL))
    sol("replacement-whose-bridge-is-held-at-another-trigger", "Nor one Binance holds at another trigger price than "
        "was asked for", "bridge read",
        [given("linear", "stop", dict(bridge_row, triggerPrice="215.00"), by_client(bridge_id))]
        + position_read(SOL))
    sol("replacement-whose-bridge-is-held-on-the-last-price", "Nor one held on another price than the mark",
        "bridge read", [given("linear", "stop", dict(bridge_row, workingType="CONTRACT_PRICE"),
                              by_client(bridge_id))] + position_read(SOL))
    sol("replacement-whose-bridge-is-held-for-another-quantity", "Nor one held for another quantity than was asked "
        "for, which is not read against the position at all", "bridge read",
        [given("linear", "stop", dict(bridge_row, quantity="4.00"), by_client(bridge_id))])
    sol("replacement-whose-bridge-is-held-under-another-number", "Nor one held under another number than Binance "
        "acknowledged", "bridge read", [given("linear", "stop", dict(bridge_row, algoId=2146999),
                                              by_client(bridge_id))])
    sol("replacement-whose-position-grew-past-its-bridge", "A position its operator added to since the bridge was "
        "sized is not covered by it: the old stop, which closes all of it, is not cancelled", "position",
        position_read(SOL, "6.38"))
    sol("replacement-whose-position-is-flat", "A position that closed meanwhile has nothing to protect: the "
        "replacement ends, and what was placed is cleaned up by its caller", "position", position_read(SOL, "none"))
    sol("replacement-whose-position-the-key-may-not-read", "Where the position cannot be read, the bridge is not "
        "verified, and the old stop is not cancelled", "position", position_read(SOL, broken=NO_KEY, status=401))
    sol("replacement-whose-bridge-read-has-an-unknown-outcome", "A reading whose own outcome is unknown says "
        "nothing of a stop: the step fails as one that did nothing", "bridge read",
        [given("linear", "stop", UNKNOWN, by_client(bridge_id), 503)] * 3)

    # The old stop's cancel.
    sol("replacement-whose-old-stop-is-no-longer-open", "The old stop ended before its cancel: it triggered, "
        "expired or was cancelled by hand. The bridge is in place alone, and nothing more is sent", "old cancel",
        [given("linear", "cancel_stop", NOT_OPEN, by_client(old_id), 400)])
    sol("replacement-whose-old-cancel-is-lost", "A cancel whose answer is lost may stand: the old stop is listed "
        "among what may be in place, beside the bridge", "old cancel",
        [given("linear", "cancel_stop", UNKNOWN, by_client(old_id), 503)])
    sol("replacement-whose-old-cancel-binance-did-not-take", "A cancel Binance answers as not taken is sent once: "
        "the old stop stands, beside the bridge", "old cancel",
        [given("linear", "cancel_stop", NOT_DONE, by_client(old_id), 503)])

    # The new stop: until it is read back as covering the position, the bridge stays, uncancelled.
    sol("replacement-whose-new-stop-the-price-has-crossed", "The price has crossed the new stop's trigger: it is "
        "not placed, and the bridge alone protects the position, for its caller's protective close", "new",
        [given("linear", "place_stop", WOULD_TRIGGER_NOW, new_sent, 400)])
    sol("replacement-whose-new-stop-binance-refuses", "A refused new stop leaves the bridge in place", "new",
        [given("linear", "place_stop", {"code": -4014, "msg": "Price not increased by tick size."}, new_sent, 400)])
    sol("replacement-whose-new-stops-answer-is-lost", "A new stop whose answer is lost may stand beside the "
        "bridge, and is looked up by its client ID", "new", [given("linear", "place_stop", UNKNOWN, new_sent, 503)])
    sol("replacement-whose-new-stop-is-not-found-when-read-back", "A new stop that is not found when it is read "
        "back covers nothing yet: the bridge is not cancelled", "new read",
        [given("linear", "stop", NO_SUCH_ORDER, by_client(new_id), 400)])
    sol("replacement-whose-new-stop-is-held-for-a-quantity", "Nor one Binance holds for a quantity, where all of "
        "the position was asked for", "new read",
        [given("linear", "stop", dict(new_row, closePosition=False, reduceOnly=True, quantity="4.38"),
               by_client(new_id))])
    sol("replacement-whose-position-closed-under-the-new-stop", "The position closed between the two readings: "
        "the new stop protects nothing, and the bridge is left for its caller to clean up", "position again",
        position_read(SOL, "none"))

    # The bridge's cancel.
    sol("replacement-whose-bridge-is-no-longer-open", "The bridge ended before its cancel: the new stop is in "
        "place alone, and its caller reads back why", "bridge cancel",
        [given("linear", "cancel_stop", NOT_OPEN, by_client(bridge_id), 400)])
    sol("replacement-whose-bridge-cancel-is-lost", "A bridge whose cancel is lost may stand beside the new stop",
        "bridge cancel", [given("linear", "cancel_stop", UNKNOWN, by_client(bridge_id), 503)])

    # What is refused before anything is sent.
    theirs = algo_ref(2148627, "web_Zr8pQ1x7")
    sol("replacement-of-an-operators-stop", "A stop under a client ID QuantForge did not write is not "
        "QuantForge's to replace: nothing is sent", "old read", [], current=theirs)
    sol("replacement-by-a-stop-for-a-quantity", "A stop is replaced by a stop of the whole position: a replacement "
        "that is itself for a quantity is not one", "old read", [],
        replacement=dict(bridge, client_order_id=client_order_id(31, "b")))
    sol("replacement-bridged-by-a-close-all", "And bridged by a stop for a quantity: no page says whether Binance "
        "takes a second close-all beside the first", "old read", [],
        bridge=dict(new, client_order_id=client_order_id(31, "s")))
    sol("replacement-bridged-on-another-instrument", "The bridge is of the position the stop is of", "old read", [],
        bridge=stop_request(BTC, "Long", "215.50", 30, "b", reduce_by("linear", "4.38")))
    sol("replacement-bridged-on-the-other-side", "And of its side", "old read", [],
        bridge=stop_request(SOL, "Short", "215.50", 30, "b", reduce_by("linear", "4.38")))
    sol("replacement-under-the-client-id-it-replaces", "A replacement carries a client ID of its own", "old read", [],
        replacement=dict(new, client_order_id=old_id))
    left_bridge = client_order_id(20, "b")
    sol("replacement-of-a-bridge-bridged-under-its-client-id", "And so does its bridge, where the stop to be "
        "replaced is a bridge an earlier replacement left", "old read", [],
        current=algo_ref(2146760, left_bridge), bridge=dict(bridge, client_order_id=left_bridge))
    sol("replacement-by-a-stop-on-the-last-price", "A new stop that could never be placed is refused before "
        "anything is asked: no stop is cancelled for one that could not take its place", "old read", [],
        replacement=dict(new, basis="Last"))
    sol("replacement-by-a-stop-that-does-not-say-its-price-protection", "So is one that does not say whether "
        "Binance protects its trigger", "old read", [], replacement=dict(new, price_protection="NotApplicable"))
    sol("replacement-bridged-on-the-last-price", "And a bridge that could not be placed", "old read", [],
        bridge=dict(bridge, basis="Last"))
    for lane in ("ordinary", "monitoring"):
        sol(f"replacement-in-the-{lane}-lane", "A replacement is of the protective lane, as each of its stops is: "
            "nothing is asked", "old read", [], lane=lane)
    replaced("replacement-of-another-lines-instrument", "A line replaces no stop of the other's instrument",
             "ETHUSD_PERP", "3060.25", "old read", [], current=refs["old"], replacement=new, bridge=bridge)

    # The orders Binance placed itself, to liquidate or to deleverage a position.
    start = NOW_MS - 3_600_000
    window = {"start_ms": start, "end_ms": NOW_MS}

    def listed(held, first, last):
        return [("symbol", held["symbol"]), ("startTime", first), ("endTime", last),
                ("limit", FORCED_ORDERS_PER_PAGE)]

    sol_forced = [
        forced("linear", SOL, 8389765541, "adl_autoclose", "SELL", "1.38", "190.4100", start + 900_300),
        forced("linear", SOL, 8389765540, "autoclose-1729584000000", "SELL", "3.00", "190.5200", start + 900_000),
    ]
    case("linear-forced-orders", "The orders Binance placed itself, oldest first: one that liquidated part of a "
         "position, under a client ID that begins `autoclose-`, and one that deleveraged the rest, under "
         "`adl_autoclose`. Each is read as an order is, and its origin says which it is", "linear",
         "forced_orders", [given("linear", "forced_orders", sol_forced, listed(SOL, start, NOW_MS))],
         instrument=SOL, window=window)
    eth_forced = [forced("inverse", ETH_COIN, 165123080, "autoclose-1596542005017000006", "BUY", "100", "3190.55",
                         start + 60_000)]
    case("inverse-forced-orders", "COIN-M's forced orders count whole contracts", "inverse", "forced_orders",
         [given("inverse", "forced_orders", eth_forced, listed(ETH_COIN, start, NOW_MS))], instrument=ETH_COIN,
         window=window)
    case("no-forced-orders", "An account Binance never liquidated or deleveraged on the instrument lists none",
         "linear", "forced_orders", [given("linear", "forced_orders", [], listed(SOL, start, NOW_MS))],
         instrument=SOL, window=window)
    early = NOW_MS - 8 * 86_400_000
    case("forced-orders-of-a-window-of-eight-days", "A window is read a week at a time, both ends of each part "
         "included", "linear", "forced_orders",
         [given("linear", "forced_orders",
                [forced("linear", SOL, 8389760001, "autoclose-1728990000000", "SELL", "1.00", "188.1000",
                        early + 5_000)], listed(SOL, early, early + SPAN_MS)),
          given("linear", "forced_orders", sol_forced, listed(SOL, early + SPAN_MS + 1, NOW_MS))],
         instrument=SOL, window={"start_ms": early, "end_ms": NOW_MS})
    # Placed before the two above, under a lower number, and filled after them.
    slow = dict(forced("linear", SOL, 8389765539, "autoclose-1729583990000", "SELL", "1.00", "190.6000",
                       start + 899_000), updateTime=start + 902_000)
    case("forced-orders-by-when-each-last-changed", "The orders come oldest first by when each last changed, which "
         "Binance's numbers need not follow: one placed first that filled last comes last", "linear",
         "forced_orders", [given("linear", "forced_orders", [slow] + sol_forced, listed(SOL, start, NOW_MS))],
         instrument=SOL, window=window)
    partly = forced("linear", SOL, 8389765542, "autoclose-1729584000900", "SELL", "4.38", "190.3000",
                    start + 901_000, "PARTIALLY_FILLED", "2.00")
    case("forced-order-that-is-partly-filled", "A liquidation's order that has filled in part is still working",
         "linear", "forced_orders", [given("linear", "forced_orders", [partly], listed(SOL, start, NOW_MS))],
         instrument=SOL, window=window)

    def unlisted(name, what, rows, line="linear", held=SOL, status=200):
        case(name, what, line, "forced_orders",
             [given(line, "forced_orders", rows, listed(held, start, NOW_MS), status)], instrument=held,
             window=window)

    unlisted("forced-orders-with-one-an-account-holder-placed", "An order whose client ID says an account holder "
             "placed it is no order Binance placed itself: the list cannot be read",
             [sol_forced[0], dict(sol_forced[1], clientOrderId="web_Zr8pQ1x7")])
    unlisted("forced-orders-with-one-of-another-symbol", "Both lines' forced orders come from either host: a row "
             "of another symbol than was asked is no answer", [dict(sol_forced[0], symbol="ETHUSD_PERP")])
    unlisted("forced-orders-with-one-listed-twice", "Nor an order listed twice", [sol_forced[0], sol_forced[0]])
    unlisted("forced-orders-of-one-position-side", "A forced order of one position side is a hedge-mode "
             "account's", [dict(sol_forced[0], positionSide="LONG")])
    unlisted("forced-orders-that-are-no-list", "One object where a list belongs is no answer", sol_forced[0])
    unlisted("forced-orders-the-key-may-not-read", "A refused key fails the read", NO_KEY, status=401)
    case("forced-orders-of-another-lines-instrument", "A line is asked for no order of the other's instrument",
         "inverse", "forced_orders", [], instrument=SOL, window=window)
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
    except Ended as ended:
        expected = {"error": ended.kind, "remaining": ended.remaining}
    assert not venue.answers, f"{case['name']}: {len(venue.answers)} answers were never asked for"
    out = {key: case[key] for key in ("name", "what", "line", "environment", "call", "lane", "account")}
    out.update({key: case[key] for key in ("instrument", "stop", "ref", "client_order_id", "current",
                                           "replacement", "bridge", "window") if key in case})
    out["venue"] = venue.asked
    out["expected"] = expected
    return out


# The scenarios: one position's life with its stop, on a small exchange.


def traded(line, instrument, face, trade_id, order_id, side_word, price_text, amount_text, fee, realized, made):
    """A row of the account's trades. `face` is what one contract of an
    inverse instrument is worth in USD, and None on the linear line."""
    settle = instrument["settle"]
    row = {"symbol": instrument["symbol"], "id": trade_id, "orderId": order_id,
           "pair": pair_of(instrument["symbol"]), "side": side_word, "price": price_text, "qty": amount_text,
           "realizedPnl": realized, "marginAsset": settle, "commission": fee, "commissionAsset": settle,
           "time": made, "positionSide": "BOTH", "buyer": side_word == "BUY", "maker": False}
    if line == "linear":
        row.update({"quoteQty": places(D(price_text) * D(amount_text), 5), "baseQty": "0"})
    else:
        row.update({"quoteQty": "0", "baseQty": places(D(amount_text) * face / D(price_text))})
    return row


def order_ack(line, instrument, order_id, client_id, side_word, amount_text, at_ms):
    """The immediate answer to a reduce-only market order."""
    body = {"clientOrderId": client_id, "cumQty": "0", "executedQty": "0", "orderId": order_id,
            "origQty": amount_text, "price": "0", "reduceOnly": True, "side": side_word, "positionSide": "BOTH",
            "status": "NEW", "stopPrice": "0", "closePosition": False, "symbol": instrument["symbol"],
            "timeInForce": "GTC", "type": "MARKET", "origType": "MARKET", "updateTime": at_ms,
            "workingType": "CONTRACT_PRICE", "priceProtect": False, "priceMatch": "NONE",
            "selfTradePreventionMode": "EXPIRE_MAKER"}
    body.update({"goodTillDate": 0} if line == "linear" else {"pair": pair_of(instrument["symbol"])})
    return body


class Exchange:
    """One account of a line in one-way mode: the position it holds of one
    instrument, its conditional orders, its ordinary orders and its trades.
    A conditional order triggers as the mark price reaches it, and becomes a
    market order that can only reduce. A close-all ends as the position
    closes; a stop for a quantity is left waiting, since no page says what
    Binance does with one."""

    def __init__(self, line, instrument, face, mark, price_places, size_places):
        self.line, self.instrument, self.face = line, instrument, face
        self.mark, self.price_places, self.size_places = mark, price_places, size_places
        self.held, self.entry = D(0), None
        self.algos, self.trades, self.forced = [], [], []
        self.algo_id, self.order_id, self.trade_id = 2146759, 8389765519, 698759
        self.placed = 0
        # Binance's own figure for where it liquidates what is held: 0 for none.
        self.liquidation = "0"

    def size(self, value):
        return places(value, self.size_places)

    def price(self, value):
        return places(value, self.price_places)

    def position(self):
        """What the account holds, as a scenario's step states it."""
        if self.held == 0:
            return None
        return {"side": "Short" if self.held < 0 else "Long", "size": self.size(abs(self.held))}

    def fill(self, side_word, size, price, at_ms):
        """One market order filled whole: the position moves, and what it
        closes is realized in the settlement asset. Answers the order's ID."""
        size, buying = D(size), side_word == "BUY"
        closing = self.held != 0 and (self.held > 0) != buying
        realized = D(0)
        if closing:
            closed, way = min(size, abs(self.held)), 1 if self.held > 0 else -1
            if self.line == "linear":
                realized = closed * (D(price) - D(self.entry)) * way
            else:
                realized = closed * self.face * (1 / D(self.entry) - 1 / D(price)) * way
        elif self.held == 0:
            self.entry = price
        else:
            total = abs(self.held) + size
            self.entry = self.price((abs(self.held) * D(self.entry) + size * D(price)) / total)
        self.held += size if buying else -size
        worth = size * D(price) if self.line == "linear" else size * self.face / D(price)
        self.order_id += 1
        self.trade_id += 1
        self.trades.append(traded(self.line, self.instrument, self.face, self.trade_id, self.order_id, side_word,
                                  price, self.size(size), places(worth * D("0.0005")),
                                  places(realized) if closing else "0", at_ms))
        if self.held == 0:
            # Binance's system ends a close-all as its position closes.
            for held in self.algos:
                if held["status"] == "NEW" and held["closes_all"]:
                    held["status"], held["updated"] = "EXPIRED", at_ms
        return self.order_id

    def waiting(self):
        return [held for held in self.algos if held["status"] == "NEW"]

    def place_algo(self, params, at_ms):
        params = dict(params)
        assert (params["algoType"], params["type"], params["positionSide"]) == ("CONDITIONAL", "STOP_MARKET", "BOTH")
        selling, trigger = params["side"] == "SELL", D(params["triggerPrice"])
        assert params["clientAlgoId"] not in [held["client_id"] for held in self.algos], "a client id is sent once"
        if (selling and D(self.mark) <= trigger) or (not selling and D(self.mark) >= trigger):
            return 400, WOULD_TRIGGER_NOW
        closes_all = params.get("closePosition") == "true"
        assert closes_all != (params.get("reduceOnly") == "true"), "a stop closes one of two things"
        assert not closes_all or not any(held["closes_all"] and held["side"] == params["side"]
                                         for held in self.waiting()), "a second close-all beside the first"
        self.algo_id += 1
        self.placed += 1
        self.algos.append({"id": self.algo_id, "client_id": params["clientAlgoId"], "side": params["side"],
                           "trigger": params["triggerPrice"], "working": params["workingType"],
                           "protect": params["priceProtect"] == "true", "closes_all": closes_all,
                           "amount": "0" if closes_all else params["quantity"], "status": "NEW", "became": "",
                           "filled_at": self.price(0), "created": at_ms, "updated": at_ms, "triggered_at": 0})
        return 200, self.row(self.algos[-1], acknowledgement=True)

    def by_hand(self, trigger, working, at_ms):
        """A stop its operator places elsewhere, for all that is held."""
        self.algo_id += 1
        side_word = "SELL" if self.held > 0 else "BUY"
        self.algos.append({"id": self.algo_id, "client_id": f"web_{self.algo_id}", "side": side_word,
                           "trigger": trigger, "working": working, "protect": False, "closes_all": True,
                           "amount": "0", "status": "NEW", "became": "", "filled_at": self.price(0),
                           "created": at_ms, "updated": at_ms, "triggered_at": 0})

    def row(self, held, acknowledgement=False):
        row = algo(self.instrument, held["id"], held["client_id"], held["side"], held["status"], held["trigger"],
                   closes_all=held["closes_all"], reduces=not held["closes_all"], held=held["amount"],
                   working=held["working"], protect=held["protect"], became=held["became"],
                   filled_at=held["filled_at"], created=held["created"], updated=held["updated"],
                   triggered_at=held["triggered_at"])
        if acknowledgement:
            for name in ("actualOrderId", "actualPrice", "tpOrderType"):
                del row[name]
            row.update({"activatePrice": "", "callbackRate": ""})
        return row

    def mark_to(self, price, at_ms, rejects=False):
        """The mark price moves: every stop it reaches triggers, and becomes
        a market order for what it may close, or is refused."""
        self.mark = price
        for held in self.waiting():
            selling, trigger = held["side"] == "SELL", D(held["trigger"])
            if (selling and D(price) > trigger) or (not selling and D(price) < trigger):
                continue
            held["updated"] = held["triggered_at"] = at_ms
            reduces = self.held != 0 and (self.held > 0) == selling
            if rejects or not reduces:
                held["status"] = "REJECTED"
                continue
            size = abs(self.held) if held["closes_all"] else min(D(held["amount"]), abs(self.held))
            held["status"], held["filled_at"] = "FINISHED", self.price(price)
            held["became"] = str(self.fill(held["side"], size, self.price(price), at_ms))
            if not held["closes_all"]:
                held["amount"] = self.size(size)

    def taken(self, client_id, size, price, at_ms):
        """An order Binance places itself, to liquidate or to deleverage."""
        side_word = "SELL" if self.held > 0 else "BUY"
        order_id = self.fill(side_word, size, price, at_ms)
        self.forced.append(forced(self.line, self.instrument, order_id, client_id, side_word,
                                  self.size(D(size)), price, at_ms))

    def rows(self):
        held = self.size(self.held)
        entry = self.entry if self.held != 0 else "0.0"
        stated = self.liquidation if self.held != 0 else "0"
        if self.line == "linear":
            return [] if self.held == 0 else [um_position(self.instrument, held, entry, self.mark,
                                                          liquidation=stated)]
        return [cm_position(self.instrument, held, entry, self.mark, self.face, liquidation=stated)]

    def answer(self, role, params, at_ms, directive):
        """What the exchange answers one request with, and what it does."""
        named = dict(params)
        if role == "place_stop":
            status, body = self.place_algo(params, at_ms)
            if directive.get("answer") == "lost" and status == 200:
                return 503, UNKNOWN
            return status, body
        if role == "stop":
            key, value = ("client_id", named["clientAlgoId"]) if "clientAlgoId" in named \
                else ("id", int(named["algoId"]))
            found = [held for held in self.algos if held[key] == value]
            return (200, self.row(found[-1])) if found else (400, NO_SUCH_ORDER)
        if role == "cancel_stop":
            found = [held for held in self.waiting() if held["client_id"] == named["clientAlgoId"]]
            if not found:
                return 400, NOT_OPEN
            found[0]["status"], found[0]["updated"] = "CANCELED", at_ms
            return 200, cancel_ack(found[0]["id"], found[0]["client_id"])
        if role == "open_stops":
            return 200, [self.row(held) for held in self.waiting()]
        if role == "positions":
            return 200, self.rows()
        if role == "symbol_config":
            return 200, symbol_config(self.instrument)
        if role == "account":
            return 200, CM_ACCOUNT
        if role == "place":
            assert named["type"] == "MARKET" and named["reduceOnly"] == "true", "a close alone is sent here"
            buying, size = named["side"] == "BUY", D(named["quantity"])
            if self.held == 0 or (self.held > 0) == buying:
                return 400, {"code": -2022, "msg": "ReduceOnly Order is rejected."}
            assert size <= abs(self.held), "a reduce-only order beyond what is held"
            order_id = self.fill(named["side"], size, self.price(self.mark), at_ms)
            return 200, order_ack(self.line, self.instrument, order_id, named["newClientOrderId"], named["side"],
                                  self.size(size), at_ms)
        if role == "trades":
            return 200, [row for row in self.trades if named["startTime"] <= row["time"] <= named["endTime"]]
        if role == "forced_orders":
            return 200, [row for row in self.forced if named["startTime"] <= row["time"] <= named["endTime"]]
        raise AssertionError(f"the exchange is asked no {role}")


class Wire:
    """A scenario step's venue: the exchange behind it, and what the step
    asked of it, in order."""

    def __init__(self, exchange, errors, at_ms, directive):
        self.line, self.exchange, self.errors = exchange.line, exchange, errors
        self.at_ms, self.directive = at_ms, directive
        self.asked = []
        self.liquidation = None

    def clock(self):
        return self.at_ms

    def ask(self, role, params, effect="read"):
        at = REQUESTS[self.line][role]
        status, body = self.exchange.answer(role, params, self.at_ms, self.directive)
        self.asked.append({"host": "rest", "method": at["method"], "path": "/" + at["path"],
                           "query": encoded(params), "signed": True, "status": status, "answer": body})
        if status == 200:
            return body
        raise Refusal(kind_of(self.errors, self.line, status, body))

    def refused_with(self):
        body = self.asked[-1]["answer"]
        return body.get("code") if isinstance(body, dict) else None


def submit_close(wire, instrument, side, amount_text, client_id):
    """A reduce-only market close, held to what the account still holds:
    Binance's ID for the order it acknowledged."""
    line = wire.line
    by = [("symbol", instrument["symbol"])] if line == "linear" else [("marginAsset", instrument["settle"])]
    held = held_now(line, instrument, wire.ask("positions", by))
    if held is None or held[0] != side:
        raise Refusal("rejected")
    still = next(iter(held[1].values()))
    sent = still if D(amount_text) > D(still) else amount_text
    params = [("symbol", instrument["symbol"]), ("side", CLOSES[side]), ("positionSide", "BOTH"),
              ("type", "MARKET"), ("quantity", sent), ("reduceOnly", "true"), ("newClientOrderId", client_id),
              ("newOrderRespType", "ACK")]
    answer = wire.ask("place", params, effect="order")
    return {"client_order_id": client_id, "venue_order_id": str(whole(answer.get("orderId"))),
            "acknowledged_at_ms": wire.clock()}


# What plays the protector in a scenario does the least one does: it records
# a stop's identity before its request, calls a position protected only on a
# stop read back with the position, and says why a position closed by the
# fill that ended it. Whatever it decides, it decides on what the ports
# answered.


class Protector:
    def __init__(self, instrument, side, opened_at_ms):
        self.instrument, self.side, self.opened_at_ms = instrument, side, opened_at_ms
        self.state, self.close_reason = "protection_pending", None
        self.recorded = None
        self.stops = collections.OrderedDict()
        self.asked_to_cancel, self.closes = set(), {}
        self.operation = 1
        self.moves = []
        self.liquidation = None

    def position(self, wire):
        """The position as the protector itself reads it, with what its row
        says of its liquidation."""
        held = position_of(wire, self.instrument)
        self.liquidation = wire.liquidation
        return held

    def next_operation(self):
        self.operation += 1
        return self.operation

    def move(self, to):
        if to != self.state:
            self.moves.append((self.state, to))
            self.state = to

    def record(self, client_id):
        self.stops[client_id] = {"ref": None, "unknown": False, "refusal": None, "evidence": None}

    def acknowledge(self, client_id, ref):
        self.stops[client_id]["ref"] = ref

    def report(self, client_id, stop):
        held = self.stops[client_id]
        final = lambda evidence: evidence["status"] not in ("Active", "Triggered")
        if held["evidence"] is not None and final(held["evidence"]) and not final(stop):
            return
        held["ref"], held["evidence"] = stop["stop"], stop

    def stored(self):
        """What the store holds of each stop, by the client ID it was
        recorded under."""
        out = collections.OrderedDict()
        for client_id, held in self.stops.items():
            evidence = held["evidence"]
            phase = ("reported" if evidence is not None else "refused" if held["refusal"] is not None
                     else "acknowledged" if held["ref"] is not None
                     else "outcome_unknown" if held["unknown"] else "recorded")
            out[client_id] = {
                "phase": phase,
                "venue_order_id": None if held["ref"] is None else held["ref"]["Algo"]["algo_id"],
                "refusal": held["refusal"],
                "status": None if evidence is None else evidence["status"],
                "triggered_order": None if evidence is None else evidence["triggered_order"],
            }
        return out

    def request(self, trigger, client_id, scope="WholePosition"):
        return {"instrument": self.instrument, "position_side": self.side, "trigger_price": trigger,
                "basis": "Mark", "price_protection": "Disabled", "scope": scope, "client_order_id": client_id}

    def read_back(self, wire, request, found=None):
        """A stop read back with its position: it protects it, or why not."""
        if found is None:
            looked = stop_sent_as(wire, self.instrument, request["client_order_id"])
            found = looked.get("Found")
        held = self.position(wire)
        if found is None:
            return "not_found"
        self.report(request["client_order_id"], found)
        gap = ours_gap(found, self.instrument, held, request)
        if gap is None:
            self.recorded = {"ref": found["stop"], "request": request}
            self.move("protected")
            return "ours"
        return gap

    def protect(self, wire, trigger):
        client_id = client_order_id(self.next_operation(), "s")
        request = self.request(trigger, client_id)
        self.record(client_id)
        step = {"trigger": trigger, "client_order_id": client_id, "coverage": None}
        try:
            placement = place_stop(wire, "protective", request)
        except Refusal as refusal:
            step["outcome"] = {"error": refusal.kind}
            if refusal.kind in NOTHING_EXECUTED:
                self.stops[client_id]["refusal"] = refusal.kind
                return step
            # It may stand: it is looked up before anything else is placed.
            self.stops[client_id]["unknown"] = True
            looked = stop_sent_as(wire, self.instrument, client_id)
            if "Found" not in looked:
                self.move("protection_unknown")
                step["coverage"] = "not_found"
                return step
            self.acknowledge(client_id, looked["Found"]["stop"])
            step["coverage"] = self.read_back(wire, request, looked["Found"])
            return step
        step["outcome"] = {"ok": placement}
        if placement == "PriceCrossed":
            # Final: the position goes to its protective close.
            self.stops[client_id]["refusal"] = "price_crossed"
            self.move("closing")
            return step
        self.acknowledge(client_id, placement["Placed"])
        step["coverage"] = self.read_back(wire, request)
        return step

    def check(self, wire):
        held = self.position(wire)
        if held is None or held[0] != self.side:
            return self.closure(wire)
        listed = open_stops(wire, self.instrument)
        if self.recorded is None:
            return {"coverage": self.operators(listed, held)}
        ref, request = self.recorded["ref"], self.recorded["request"]
        client_id = request["client_order_id"]
        mine = [stop for stop in listed if same_stop(stop["stop"], ref)]
        if mine:
            self.report(client_id, mine[0])
            gap = ours_gap(mine[0], self.instrument, held, request)
            self.move("protected" if gap is None else "protection_pending")
            return {"coverage": gap or "ours"}
        looked = stop_of(wire, self.instrument, ref)
        if "Found" not in looked:
            self.move("protection_unknown")
            return {"coverage": "not_found"}
        found = looked["Found"]
        self.report(client_id, found)
        if found["status"] == "Triggered":
            self.move("closing")
            return {"coverage": "not_active"}
        self.recorded = None
        if found["status"] == {"Canceled": "ByUser"} and client_id not in self.asked_to_cancel:
            # The operator's intent: the stop is not restored.
            coverage = self.operators(listed, held)
            if coverage != "operators":
                self.move("unprotected_by_operator")
                coverage = "removed_by_operator"
            return {"coverage": coverage}
        self.move("protection_pending")
        return {"coverage": "not_active"}

    def operators(self, listed, held):
        """Whether a stop that is not QuantForge's covers the position."""
        for stop in listed:
            if stop["stop"]["Algo"]["client_id"] not in self.stops and gap_of(stop, self.instrument, held) is None:
                self.move("protected_by_operator")
                return "operators"
        return "none"

    def closure(self, wire):
        """The position is gone: every stop of QuantForge's is read back,
        the fill that ended the position says why, and what still waits of
        QuantForge's stops is cancelled."""
        for client_id, held in self.stops.items():
            evidence = held["evidence"]
            if held["ref"] is not None and (evidence is None or evidence["status"] in ("Active", "Triggered")):
                looked = stop_of(wire, self.instrument, held["ref"])
                if "Found" in looked:
                    self.report(client_id, looked["Found"])
        window = {"start_ms": self.opened_at_ms, "end_ms": wire.clock()}
        fills = fills_of(wire, self.instrument, window)
        placed_by_binance = forced_orders(wire, self.instrument, window)
        closing = [told_by(fill, placed_by_binance) for fill in fills
                   if fill["side"] == SIDES[CLOSES[self.side]]]
        became = {held["evidence"]["triggered_order"] for held in self.stops.values()
                  if held["evidence"] is not None} - {None}
        if not closing:
            reason = "unknown"
        elif closing[-1]["origin"] != "Client":
            reason = {"Liquidation": "liquidation", "Adl": "adl"}[closing[-1]["origin"]]
        elif closing[-1]["venue_order_id"] in became:
            reason = "stop_loss"
        else:
            reason = self.closes.get(closing[-1]["venue_order_id"], "manual")
        self.move("closed")
        self.close_reason, self.recorded = reason, None
        cancelled = []
        for client_id, held in self.stops.items():
            if held["evidence"] is not None and held["evidence"]["status"] == "Active":
                self.asked_to_cancel.add(client_id)
                cancel_stop(wire, "protective", self.instrument, held["ref"])
                self.report(client_id, stop_of(wire, self.instrument, held["ref"])["Found"])
                cancelled.append(client_id)
        return {"coverage": "flat", "cancelled": cancelled}

    def replace(self, wire, trigger, bridge_quantity=None):
        held = self.position(wire)
        size = bridge_quantity or next(iter(held[1].values()))
        operation = self.next_operation()
        new_id, bridge_id = client_order_id(operation, "s"), client_order_id(operation, "b")
        old_id = self.recorded["request"]["client_order_id"]
        replacement = self.request(trigger, new_id)
        bridge = self.request(trigger, bridge_id, reduce_by(wire.line, size))
        self.record(new_id)
        self.record(bridge_id)
        self.asked_to_cancel.update((old_id, bridge_id))
        step = {"trigger": trigger, "bridge_quantity": size, "client_order_id": new_id,
                "bridge_client_order_id": bridge_id, "coverage": None}
        try:
            placed = replace_stop(wire, "protective", self.recorded["ref"], replacement, bridge)
            step["outcome"] = {"ok": placed}
        except Ended as ended:
            placed = None
            step["outcome"] = {"error": ended.kind, "remaining": ended.remaining}
        # What the replacement left of each of its three stops is read back.
        for client_id in (bridge_id, new_id, old_id):
            looked = stop_sent_as(wire, self.instrument, client_id)
            if "Found" in looked:
                self.report(client_id, looked["Found"])
        if placed is not None:
            step["coverage"] = self.read_back(wire, replacement, self.stops[new_id]["evidence"])
        return step

    def cancel(self, wire, client_id):
        self.asked_to_cancel.add(client_id)
        ref = self.stops[client_id]["ref"]
        try:
            cancel_stop(wire, "protective", self.instrument, ref)
            outcome = {"ok": "cancelled"}
        except Refusal as refusal:
            outcome = {"error": refusal.kind}
        looked = stop_of(wire, self.instrument, ref)
        if "Found" in looked:
            self.report(client_id, looked["Found"])
        return {"client_order_id": client_id, "outcome": outcome}

    def close(self, wire, amount_text, reason):
        client_id = client_order_id(self.next_operation(), "c")
        step = {"quantity": amount_text, "reason": reason, "client_order_id": client_id}
        try:
            ack = submit_close(wire, self.instrument, self.side, amount_text, client_id)
        except Refusal as refusal:
            step["outcome"] = {"error": refusal.kind}
            return step
        self.closes[ack["venue_order_id"]] = reason
        self.move("closing")
        step["outcome"] = {"ok": ack}
        return step


# When a scenario's clock starts: 2026-10-20T00:00:05Z, the moment its
# entry's alert fired.
SCENARIO_MS = 1_792_454_405_000

# What each side of each line trades in the scenarios: the contract, its
# face value, the places of its prices and of its sizes; the size, and the
# part of it that fills first; where it was entered and where its mark
# stands; its stop, the stop it is moved to, and a mark price beyond the
# first; and where it is liquidated.
MARKETS = {
    ("linear", "Long"): (SOL, None, 4, 2, "4.38", "2.00", "234.2500", "236.10", "200.00", "215.50", "199.8700",
                         "190.5200"),
    ("linear", "Short"): (BTC, None, 2, 3, "0.039", "0.015", "84120.10", "83990.10", "86647.20", "85210.00",
                          "86650.00", "88100.00"),
    ("inverse", "Long"): (BTC_COIN, D(100), 1, 0, "135", "60", "84125.0", "84500.0", "81599.6", "82850.0",
                          "81590.0", "80100.0"),
    ("inverse", "Short"): (ETH_COIN, D(10), 2, 0, "100", "40", "3012.30", "2998.10", "3105.56", "3060.25",
                           "3106.10", "3190.55"),
}

# The liquidation price Binance reports for each of them while it is held:
# its own figure, made up here so that no leverage gives it, and on the far
# side of the stop from the entry.
LIQUIDATES_AT = {
    ("linear", "Long"): "187.43120000",
    ("linear", "Short"): "100944.07000000",
    ("inverse", "Long"): "67301.40",
    ("inverse", "Short"): "3614.72",
}


def scenario(name, what, line, side, steps, errors):
    """One scenario, run: each step with what it asked, what it came to and
    where the position's protection then stands."""
    held, face, price_places, size_places = MARKETS[(line, side)][:4]
    mark = MARKETS[(line, side)][7]
    exchange = Exchange(line, held, face, mark, price_places, size_places)
    exchange.liquidation = LIQUIDATES_AT[(line, side)]
    protector = Protector(held, side, SCENARIO_MS)
    out, at_ms = [], SCENARIO_MS
    for step in steps:
        at_ms += step.get("after_ms", 1_000)
        do = step["do"]
        wire = Wire(exchange, errors, at_ms, step)
        protector.liquidation = None
        result = {"do": do, "at_ms": at_ms}
        if do == "fill":
            exchange.fill(OPENS[side], step["quantity"], step["price"], at_ms)
        elif do == "operator":
            exchange.fill(step["side"], step["quantity"], step["price"], at_ms)
            # What is left may be past liquidating at any price above zero.
            exchange.liquidation = step.get("liquidation", exchange.liquidation)
        elif do == "operator_cancels":
            waiting = exchange.waiting()
            waiting[0]["status"], waiting[0]["updated"] = "CANCELED", at_ms
        elif do == "operator_places":
            exchange.by_hand(step["trigger"], step["working"], at_ms)
        elif do == "mark":
            exchange.mark_to(step["price"], at_ms, step.get("rejects", False))
        elif do == "liquidation":
            exchange.taken(f"autoclose-{at_ms}", abs(exchange.held), step["price"], at_ms)
        elif do == "adl":
            exchange.taken("adl_autoclose", D(step["quantity"]), step["price"], at_ms)
        elif do == "away":
            pass
        elif do == "protect":
            result.update(protector.protect(wire, step["trigger"]))
        elif do == "check":
            result.update(protector.check(wire))
        elif do == "replace":
            result.update(protector.replace(wire, step["trigger"], step.get("bridge_quantity")))
        elif do == "cancel":
            bridges = [client_id for client_id in protector.stops if leg_of(client_id) == "bridge"]
            result.update(protector.cancel(wire, bridges[-1]))
        elif do == "close":
            result.update(protector.close(wire, step["quantity"], step["reason"]))
        else:
            raise AssertionError(f"no step does {do}")
        result.update({key: step[key] for key in ("quantity", "price", "side", "trigger", "working", "rejects")
                       if key in step and key not in result})
        result["asked"] = wire.asked
        if exchange.held != 0 and any((asked["method"], asked["status"]) == ("DELETE", 200) for asked in wire.asked):
            closing = "SELL" if exchange.held > 0 else "BUY"
            assert any(waits["side"] == closing and (waits["closes_all"] or D(waits["amount"]) >= abs(exchange.held))
                       for waits in exchange.waiting()), f"{name}: a cancel took the last stop of a position held"
        # What the step's last read of the position said of its liquidation.
        result["liquidation"] = protector.liquidation
        result["protection"] = protector.state
        result["close_reason"] = protector.close_reason
        result["stops"] = protector.stored()
        result["position"] = exchange.position()
        result["stops_placed"] = exchange.placed
        out.append(result)
    return {"name": name, "what": what, "line": line, "environment": "demo", "account": ACCOUNT,
            "instrument": held, "side": side, "steps": out, "moves": protector.moves}


def SCENARIOS(errors):
    out = []
    for (line, side), market in MARKETS.items():
        _, _, _, _, size, first, entered, mark, stop, moved_to, beyond, liquidated_at = market
        rest = format(D(size) - D(first), "f")
        word = f"{line}-{side.lower()}"
        held = [{"do": "fill", "quantity": size, "price": entered}]
        protected = held + [{"do": "protect", "trigger": stop}]
        closes = CLOSES[side]

        def told(name, what, steps):
            out.append(scenario(f"{word}-{name}", what, line, side, steps, errors))

        told("stop-read-back-after-a-partial-fill",
             "Part of the entry fills, and the position is protected at once: its stop is placed, and read back "
             "with the position before it counts as protected. The rest fills, and the same stop still covers all "
             "of it, since it closes whatever is held. Each reading of the position states Binance's own "
             "liquidation price beside it, which is neither the stop nor anything worked out",
             [{"do": "fill", "quantity": first, "price": entered}, {"do": "protect", "trigger": stop},
              {"do": "fill", "quantity": rest, "price": entered}, {"do": "check"}])
        told("stop-triggers-while-quantforge-is-away",
             "The stop is Binance's to hold: with nothing running, the mark price reaches it, it becomes a market "
             "order and closes the position. Back an hour later, the position is read to be gone, the stop to "
             "have finished, and the trades of the order it became say why the position closed",
             protected + [{"do": "away", "after_ms": 3_600_000}, {"do": "mark", "price": beyond},
                          {"do": "away", "after_ms": 3_600_000}, {"do": "check"}])
        told("exit-after-the-stop-closed-the-position",
             "An exit arrives after the stop closed the position: its close finds nothing held and is not sent, "
             "so nothing is closed twice, opened or reversed, and the stop's own trades say why the position "
             "closed",
             protected + [{"do": "mark", "price": beyond},
                          {"do": "close", "quantity": size, "reason": "exit_signal"}, {"do": "check"}])
        told("stop-replaced-through-a-bridge",
             "The stop is moved: a bridge for what is held is placed and read back before the old stop is "
             "cancelled, and the new stop is placed and read back before the bridge is. The position is never "
             "without a stop that covers it",
             protected + [{"do": "replace", "trigger": moved_to}, {"do": "check"}])
        told("liquidated",
             "Binance liquidates the position, with an order of its own. The position is read to be gone, its "
             "stop to have been ended by Binance, and the liquidation's order, listed among those Binance placed "
             "itself, says whose its trades are",
             protected + [{"do": "liquidation", "price": liquidated_at}, {"do": "check"}])
        if (line, side) not in (("linear", "Long"), ("inverse", "Short")):
            continue
        more = format(D(first), "f")
        grown = format(D(size) + D(more), "f")
        told("stop-cancelled-by-its-operator",
             "The operator cancels the stop by hand, and places no other. Binance reports it cancelled at the "
             "account's request, and QuantForge asked for no cancel: that is the operator's intent, so the stop "
             "is not put back, and the position is unprotected by its operator's choice",
             protected + [{"do": "operator_cancels"}, {"do": "check"}])
        told("stop-moved-by-its-operator",
             "An algo order cannot be changed, so an operator moves a stop by cancelling it and placing another. "
             "The one found in its place covers all of the position, on the last price: the position is "
             "protected by its operator",
             protected + [{"do": "operator_cancels"},
                          {"do": "operator_places", "trigger": moved_to, "working": "CONTRACT_PRICE"},
                          {"do": "check"}])
        told("stop-rejected-as-it-triggers",
             "The mark price reaches the stop, and Binance refuses it as it triggers: no margin is checked before "
             "then. The position is still held and nothing covers it, which is a protection failure for its "
             "orchestrator to answer",
             protected + [{"do": "mark", "price": beyond, "rejects": True}, {"do": "check"}])
        told("position-changed-by-hand",
             "The operator reduces the position by hand, and then adds to it. The stop closes whatever is held, "
             "so it covers the position each time it is read back. What is left after the reduction Binance "
             "gives no liquidation price for, and writes 0: that is read as none, with its reason, and no price "
             "is worked out in its place",
             protected + [{"do": "operator", "side": closes, "quantity": more, "price": mark, "liquidation": "0"},
                          {"do": "check"},
                          {"do": "operator", "side": OPENS[side], "quantity": size, "price": mark,
                           "liquidation": LIQUIDATES_AT[(line, side)]},
                          {"do": "check"}])
        told("bridge-sized-before-an-addition",
             "A bridge is for a quantity, and the position grew since it was sized. Read back with the position, "
             "it covers less than is held: the old stop, which covers all of it, is not cancelled. The bridge is "
             "then cancelled as a spare, which takes no protection away, and the position is still protected",
             protected + [{"do": "operator", "side": OPENS[side], "quantity": more, "price": mark},
                          {"do": "replace", "trigger": moved_to, "bridge_quantity": size}, {"do": "cancel"},
                          {"do": "check"}])
        told("deleveraged",
             "Binance deleverages part of the position, and later the rest, with orders of its own. After the "
             "first the stop still covers what is left; after the second the position is gone, and the order "
             "that took the last of it says why",
             protected + [{"do": "adl", "quantity": more, "price": mark}, {"do": "check"},
                          {"do": "adl", "quantity": format(D(size) - D(more), "f"), "price": mark},
                          {"do": "check"}])
        told("stop-whose-answer-is-lost",
             "Binance takes the stop, and its answer never comes. The stop may stand, so it is looked up by the "
             "client ID recorded before it was sent, found, and read back with the position. One stop was placed",
             held + [{"do": "protect", "trigger": stop, "answer": "lost"}, {"do": "check"}])
        told("stop-the-price-has-crossed",
             "The mark price has passed the stop before it could be placed: Binance refuses it, which is final. "
             "The position goes to its protective close, reduce-only, and is read to be gone",
             held + [{"do": "mark", "price": beyond}, {"do": "protect", "trigger": stop},
                     {"do": "close", "quantity": size, "reason": "protective"}, {"do": "check"}])
        told("exit-closes-the-position",
             "An exit closes the position, reduce-only. Binance ends the stop itself as the position closes, so "
             "nothing is left to cancel",
             protected + [{"do": "close", "quantity": size, "reason": "exit_signal"}, {"do": "check"}])
        told("bridge-left-after-the-position-closed",
             "A replacement stopped part-way and left its bridge beside the old stop, and an exit then closed the "
             "position. Binance ends the old stop itself. The bridge still waits, and is cancelled only now that "
             "the position is read to be gone",
             protected + [{"do": "operator", "side": OPENS[side], "quantity": more, "price": mark},
                          {"do": "replace", "trigger": moved_to, "bridge_quantity": size},
                          {"do": "close", "quantity": grown, "reason": "exit_signal"}, {"do": "check"}])
        told("closed-by-hand",
             "The operator closes the position by hand: no order of QuantForge's or of Binance's took the last of "
             "it",
             protected + [{"do": "operator", "side": closes, "quantity": size, "price": mark}, {"do": "check"}])
    return out


def allowed_moves():
    """How a position's protection may move, as the parity matrix has it."""
    with open(MATRIX, "rb") as handle:
        machine = tomllib.load(handle)["states"]["futures_position"]
    return machine["initial"], {tuple(move.split(" -> ")) for move in machine["transitions"]}


def check_scenarios(scenarios):
    """What must hold of every scenario: a position is called protected
    only on a stop read back with it, no cancel takes its last stop while
    it is held, nothing of an operator's is cancelled, and its protection
    moves as the parity matrix allows."""
    initial, allowed = allowed_moves()
    ends = {}
    for told in scenarios:
        name, state, last = told["name"], initial, None
        for move in told["moves"]:
            assert tuple(move) in allowed and move[0] == state, f"{name}: {move} is no move of the matrix"
            state = move[1]
        for step in told["steps"]:
            last = step
            for asked in step["asked"]:
                sent = dict(urllib.parse.parse_qsl(asked["query"]))
                assert not asked["path"].endswith("/algoOpenOrders"), name
                if asked["method"] == "DELETE":
                    assert leg_of(sent["clientAlgoId"]) in ("stop", "bridge"), f"{name}: an operator's stop cancelled"
                if asked["method"] == "POST" and asked["path"].endswith("/order"):
                    assert sent["reduceOnly"] == "true", f"{name}: an order that may open"
            if step["protection"] in ("protected", "protected_by_operator") and step["do"] in ("protect", "check"):
                assert step["coverage"] in ("ours", "operators"), f"{name}: protected without a stop read back"
                reads = [asked for asked in step["asked"] if asked["method"] == "GET" and asked["status"] == 200]
                assert any("positionRisk" in asked["path"] for asked in reads), f"{name}: no position read"
            if step["position"] is not None:
                assert step["position"]["side"] == told["side"], f"{name}: the position reversed"
            read = step["liquidation"]
            if read is not None and "Price" in read:
                market = MARKETS[(told["line"], told["side"])]
                assert read["Price"] == LIQUIDATES_AT[(told["line"], told["side"])], \
                    f"{name}: a liquidation price Binance did not give"
                assert D(read["Price"]) not in (D(market[8]), D(market[9])), f"{name}: a stop read as a liquidation"
            if read is not None and step["position"] is None:
                assert read == {"Unavailable": "NoPosition"}, f"{name}: {read}"
            if step["protection"] == "closed":
                assert step["position"] is None and step["close_reason"] is not None, name
            floats(step, name)
        assert state == last["protection"], name
        ends[name] = last
    for (line, side) in MARKETS:
        word = f"{line}-{side.lower()}"
        first = ends[f"{word}-stop-read-back-after-a-partial-fill"]
        assert first["liquidation"] == {"Price": LIQUIDATES_AT[(line, side)]}, f"{word}: {first['liquidation']}"
        for each, protection, reason in (("stop-read-back-after-a-partial-fill", "protected", None),
                                         ("stop-triggers-while-quantforge-is-away", "closed", "stop_loss"),
                                         ("exit-after-the-stop-closed-the-position", "closed", "stop_loss"),
                                         ("stop-replaced-through-a-bridge", "protected", None),
                                         ("liquidated", "closed", "liquidation")):
            step = ends[f"{word}-{each}"]
            assert (step["protection"], step["close_reason"]) == (protection, reason), f"{word}-{each}: {step}"
    expected = {
        "stop-cancelled-by-its-operator": ("unprotected_by_operator", None),
        "stop-moved-by-its-operator": ("protected_by_operator", None),
        "stop-rejected-as-it-triggers": ("protection_pending", None),
        "position-changed-by-hand": ("protected", None),
        "bridge-sized-before-an-addition": ("protected", None),
        "deleveraged": ("closed", "adl"),
        "stop-whose-answer-is-lost": ("protected", None),
        "stop-the-price-has-crossed": ("closed", "protective"),
        "exit-closes-the-position": ("closed", "exit_signal"),
        "bridge-left-after-the-position-closed": ("closed", "exit_signal"),
        "closed-by-hand": ("closed", "manual"),
    }
    for word in ("linear-long", "inverse-short"):
        for each, (protection, reason) in expected.items():
            step = ends[f"{word}-{each}"]
            assert (step["protection"], step["close_reason"]) == (protection, reason), f"{word}-{each}: {step}"
        assert ends[f"{word}-stop-whose-answer-is-lost"]["stops_placed"] == 1, word
        left = ends[f"{word}-bridge-left-after-the-position-closed"]
        assert len(left["cancelled"]) == 1 and leg_of(left["cancelled"][0]) == "bridge", left["cancelled"]
        assert not ends[f"{word}-exit-closes-the-position"]["cancelled"], word
        by_hand = next(told for told in scenarios if told["name"] == f"{word}-position-changed-by-hand")
        said = [step["liquidation"] for step in by_hand["steps"] if step["do"] == "check"]
        assert said[0] == {"Unavailable": "ReportedZero"} and "Price" in said[1], f"{word}: {said}"


# How a probe names itself, and how long it waits for an answer.
AGENT = "stop-probe/1"
TIMEOUT_SECONDS = 20


def record(path):
    """Asks each host, without a key and for nothing but a refusal, whether
    it serves the paths the cases use. A refused key is the evidence that a
    host serves a path, and a 404 that it has none."""
    said, wrong = [], []
    for (line, environment), host in HOSTS.items():
        asked = [REQUESTS[line][role]["path"] for role in PROBED] + [CANCEL_ALL[line].replace("algoOpenOrders",
                                                                                               "noSuchPath")]
        for at in asked:
            request = urllib.request.Request(host + at, headers={"User-Agent": AGENT})
            try:
                with urllib.request.urlopen(request, timeout=TIMEOUT_SECONDS) as answer:
                    status, body = answer.status, answer.read(400)
            except urllib.error.HTTPError as refusal:
                status, body = refusal.code, refusal.read(400)
            try:
                code = json.loads(body).get("code")
            except ValueError:
                code = None
            served = status == 401 and code == -2014
            said.append({"line": line, "environment": environment, "host": host, "path": at, "status": status,
                         "code": code, "served": served})
            if served != (not at.endswith("noSuchPath")) or (not served and status != 404):
                wrong.append(f"{host}{at} answered {status} {code}")
    with open(path, "w", encoding="utf-8", newline="\n") as handle:
        json.dump({"read": READ, "note": "What each futures host answers, without a key, at the paths of its algo "
                   "orders and of its forced orders, and at a path it does not have: a refused key (401, -2014) "
                   "says the host serves the path, and a 404 that it has none.", "asked": said}, handle, indent=1)
        handle.write("\n")
    for line in wrong:
        print(f"contradicted: {line}", file=sys.stderr)
    return 1 if wrong else 0


def check_cases(cases):
    """What must hold of every case, whatever the venue said."""
    for case in cases:
        name, expected, call = case["name"], case["expected"], case["call"]
        assert ("ok" in expected) != ("error" in expected), name
        posts = [asked for asked in case["venue"] if asked["method"] == "POST"]
        deletes = [asked for asked in case["venue"] if asked["method"] == "DELETE"]
        for asked in case["venue"]:
            # A stop is an order of the algo order API, and of no other.
            assert asked["method"] == "GET" or asked["path"].endswith("/algoOrder"), \
                f"{name}: {asked['method']} {asked['path']}"
            assert not asked["path"].endswith("/algoOpenOrders"), f"{name}: every stop of a symbol cancelled at once"
        for asked in posts:
            sent = dict(urllib.parse.parse_qsl(asked["query"]))
            assert (sent["algoType"], sent["type"], sent["positionSide"]) == ("CONDITIONAL", "STOP_MARKET", "BOTH"), name
            assert sent["workingType"] == "MARK_PRICE" and sent["priceProtect"] in ("true", "false"), name
            assert sent["newOrderRespType"] == "ACK" and leg_of(sent["clientAlgoId"]) in ("stop", "bridge"), name
            # What a stop closes is one of two things, never both.
            if leg_of(sent["clientAlgoId"]) == "stop":
                assert sent.get("closePosition") == "true" and "quantity" not in sent and "reduceOnly" not in sent, name
            else:
                assert sent.get("reduceOnly") == "true" and D(sent["quantity"]) > 0 and "closePosition" not in sent, name
        for asked in deletes:
            sent = dict(urllib.parse.parse_qsl(asked["query"]))
            assert list(sent) == ["clientAlgoId"] and leg_of(sent["clientAlgoId"]) in ("stop", "bridge"), \
                f"{name}: a cancel of what QuantForge did not place"
        if call in ("stops", "stop", "stop_sent_as", "forced_orders"):
            assert not posts and not deletes, f"{name}: a read that places or cancels"
        if call == "place_stop":
            assert not deletes and len(case["venue"]) == len(posts), f"{name}: a placement is its own request"
        if call == "cancel_stop":
            assert not posts and len(deletes) <= 1, name
            if deletes:
                assert case["venue"][-1]["method"] == "DELETE", f"{name}: a cancel is the last request"
                assert case["venue"][0]["method"] == "GET", f"{name}: a cancel sent before the stop was read"
        if call == "replace_stop":
            check_replacement(case, posts, deletes)
        if call in ("place_stop", "cancel_stop", "replace_stop") and case["lane"] != "protective":
            assert not case["venue"] and expected.get("error") == "invalid_request", \
                f"{name}: a stop placed or cancelled outside the protective lane"
        floats(expected, name)


def check_replacement(case, posts, deletes):
    """A replacement never leaves its position bare: the old stop is
    cancelled only after the bridge was read back with the position, and
    the bridge only after the new stop was."""
    name, asked = case["name"], case["venue"]
    assert len(posts) <= 2 + 2 and len(deletes) <= 2, name
    old = case["current"].get("Algo", {}).get("client_id")
    bridge, new = case["bridge"]["client_order_id"], case["replacement"]["client_order_id"]

    def at(method, client_id):
        """Where the first request of `method` for `client_id` stands."""
        for index, request in enumerate(asked):
            sent = dict(urllib.parse.parse_qsl(request["query"]))
            if request["method"] == method and sent.get("clientAlgoId") == client_id:
                return index
        return None

    def read_back(client_id, before):
        """Whether the stop `client_id` was read back as waiting, and the
        position after it, before the request at `before`."""
        seen = at("GET", client_id)
        if seen is None or seen > before or asked[seen]["status"] != 200:
            return False
        positions = [index for index, request in enumerate(asked)
                     if seen < index < before and "positionRisk" in request["path"] and request["status"] == 200]
        return asked[seen]["answer"].get("algoStatus") == "NEW" and bool(positions)

    old_cancel, bridge_cancel = at("DELETE", old), at("DELETE", bridge)
    if posts or deletes:
        first = asked[0]
        assert (first["method"], dict(urllib.parse.parse_qsl(first["query"]))) == ("GET", {"clientAlgoId": old}), \
            f"{name}: a replacement that sends before the stop it replaces was read"
        assert first["status"] == 200 and first["answer"].get("algoStatus") == "NEW", \
            f"{name}: a replacement of a stop that was not read as waiting"
        assert first["answer"]["symbol"] == case["replacement"]["instrument"]["symbol"], \
            f"{name}: a replacement of another instrument's stop"
    if old_cancel is not None:
        assert read_back(bridge, old_cancel), f"{name}: the old stop was cancelled before its bridge was read back"
    if bridge_cancel is not None:
        assert old_cancel is not None and old_cancel < bridge_cancel, name
        assert read_back(new, bridge_cancel), f"{name}: the bridge was cancelled before the new stop was read back"
    if at("POST", new) is not None:
        assert old_cancel is not None and asked[old_cancel]["status"] == 200, \
            f"{name}: a new stop placed beside the old one"
    if "ok" in case["expected"]:
        assert bridge_cancel is not None and asked[bridge_cancel]["status"] == 200, name
        assert case["expected"]["ok"]["Algo"]["client_id"] == new, name
    else:
        assert "remaining" in case["expected"], f"{name}: a failed replacement says what it left"


def floats(value, path):
    if isinstance(value, float):
        raise AssertionError(f"a float at {path}")
    if isinstance(value, dict):
        for name, inner in value.items():
            floats(inner, f"{path}.{name}")
    elif isinstance(value, list):
        for index, inner in enumerate(value):
            floats(inner, f"{path}[{index}]")


def check_coverage(cases):
    """What the story's acceptance list asks the cases to cover."""
    for call in CALLS:
        for line in REQUESTS:
            assert any((case["call"], case["line"]) == (call, line) for case in cases), f"no {line} {call}"
    placed = {(case["line"], case["stop"]["position_side"], case["stop"]["scope"] == "WholePosition")
              for case in cases if case["call"] == "place_stop" and "ok" in case["expected"]}
    for line in REQUESTS:
        for side in ("Long", "Short"):
            for whole_position in (True, False):
                assert (line, side, whole_position) in placed, f"no {line} stop of a {side}, whole: {whole_position}"
    seen = set()
    for case in cases:
        found = case["expected"].get("ok")
        if case["call"] in ("stop", "stop_sent_as") and isinstance(found, dict) and "Found" in found:
            seen.add(json.dumps(found["Found"]["status"]))
    assert {json.dumps(status) for status in STATUSES.values()} <= seen, "a status no case reads"
    kinds = {case["expected"].get("error") for case in cases} - {None}
    assert {"invalid_response", "invalid_request", "outcome_unknown", "unavailable", "rejected", "rule_violation",
            "unknown_order", "unauthorized"} <= kinds, f"the errors cover {sorted(kinds)}"
    assert any(case["expected"].get("ok") == "PriceCrossed" for case in cases), "no price that has crossed"
    origins = {order["origin"] for case in cases if case["call"] == "forced_orders"
               for order in case["expected"].get("ok", [])}
    assert origins == {"Liquidation", "Adl"}, origins


def check_pages():
    """A window with more forced orders than an answer holds is read whole,
    whichever of them a full answer gives: the oldest or the newest."""
    line, held = "linear", SOL
    first, count = NOW_MS - 86_400_000, 260
    rows = [forced(line, held, 10_000 + index, f"autoclose-{index}", "SELL", "0.01", "190.5200",
                   first + (index // 3) * 7) for index in range(count)]
    for newest in (False, True):
        asked = []

        def ask(start, end):
            asked.append((start, end))
            inside = [row for row in rows if start <= row["time"] <= end]
            return inside[-FORCED_ORDERS_PER_PAGE:] if newest else inside[:FORCED_ORDERS_PER_PAGE]

        found = forced_of(ask, line, held, first, NOW_MS)
        assert [order["venue_order_id"] for order in found] == [str(10_000 + index) for index in range(count)], \
            "a window read in part"
        assert len(asked) < 64, f"{len(asked)} requests for {count} forced orders"


def document(errors):
    cases = [run(case, errors) for case in CASES() + REPLACEMENTS()]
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
        "written_by": "spikes/futures-contract/stop_cases.py",
        "note": NOTE,
        "read": READ,
        "pages": [{"page": page, "gives": gives, "last_modified": modified} for page, gives, modified in PAGES],
        "connector": CONNECTOR,
        "now_ms": NOW_MS,
        "tick_ms": TICK_MS,
        "requests": REQUESTS,
        "never_sent": CANCEL_ALL,
        "forced_orders": {"per_page": FORCED_ORDERS_PER_PAGE, "span_ms": SPAN_MS},
        "statuses": STATUSES,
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
    parser.add_argument("--record", help="ask the hosts which paths they serve, and write what they said here")
    args = parser.parse_args()
    fixture = document(load(ERRORS))
    if args.write:
        dump(fixture, args.write)
    calls = collections.Counter(case["call"] for case in fixture["cases"])
    print(f"{len(fixture['cases'])} cases: " + ", ".join(f"{count} {call}" for call, count in sorted(calls.items()))
          + f"; {len(fixture['scenarios'])} scenarios")
    if args.record:
        return record(args.record)
    return 0


if __name__ == "__main__":
    sys.exit(main())
