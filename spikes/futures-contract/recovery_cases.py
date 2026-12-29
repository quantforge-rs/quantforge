#!/usr/bin/env python3
"""What Binance's futures push of an account and keep of its money, and what
the shared futures contract holds of each: an independent model of the
adapter's account stream and of its income records, of what a position cycle
made, and of a position that is read back after a restart.

It writes the cases the Rust adapter, the shared model and the store are held
to, and records what the hosts themselves say of the paths the cases use:

    python3 -I spikes/futures-contract/recovery_cases.py --write tests/fixtures/binance_futures_recovery_cases.json
    python3 -I spikes/futures-contract/recovery_cases.py --record spikes/futures-contract/recovery-YYYY-MM-DD.json

It writes five things. A ledger case is one call of a port: the requests it
must send, in order, each with the answer Binance gives, and what the call
must come to. An event case is one frame of an account's stream, and the
events it is. A stream case is the connections of one stream, each with the
frames Binance pushes on it and how it ends, and every event its reader is
handed. An accounting case is the fills and the ledger entries of one
position cycle, and what the cycle made. A scenario is one position's life,
step by step: what its stream tells, what happens while nothing runs, a
restart, and each reading back of the position, with the requests it must
send, what the store then holds, and whether entries may go.

Every answer follows the response examples of Binance's pages and the event
schemas of its own client, read on the day `READ` names, since no key was
used: the fields and their spellings are Binance's, and the figures are made
up to fit each other. Nothing here is a credential, and no row comes from
the Rust.

Standard library only. Run it with `python3 -I`, from the repository root.
"""

import argparse
import base64
import collections
import copy
import decimal
import json
import os
import re
import socket
import ssl
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

FIXTURE_FORMAT = 1

READ = "2026-12-29"

# What the other oracles of this directory say: what each error code means.
ERRORS = "tests/fixtures/binance_futures_errors.json"

CATALOG = "https://developers.binance.com/en/docs/catalog/"
USDM = CATALOG + "core-trading-derivatives-trading-usd-s-m-futures/api/"
COINM = CATALOG + "core-trading-derivatives-trading-coin-m-futures/api/"
PRODUCTS = "https://developers.binance.com/en/docs/products/"

# Each page that was read, what it gives here, and the day it says it was last
# modified, where it states one.
PAGES = [
    (PRODUCTS + "derivatives-trading-usds-futures/user-data-streams", "Connect: a listen key is valid for 60 "
     "minutes, a PUT keeps it for 60 more and is refused with -1125 where the key is gone, a POST answers the "
     "active key and keeps it, the stream is at /ws/<listenKey> under wss://fstream.binance.com/private, a "
     "connection lasts 24 hours, and events of one type are strictly ordered by T and E. The events: Margin Call, "
     "Balance and Position Update with its reason types, Order Update with its execution types, statuses and "
     "expiry reasons, Account Configuration Update, Trade Lite, Conditional Order Trigger Reject, Strategy "
     "Update, Grid Update, Algo Order Update with the seven statuses, and User Data Stream Expired", "2026-12-28"),
    (PRODUCTS + "derivatives-trading-coin-futures/user-data-streams", "the same of COIN-M, at /ws/<listenKey> "
     "under wss://dstream.binance.com. Its Balance and Position Update says all symbols are pushed. The page has "
     "no section for an algo order's event nor for a trigger reject", "2026-12-28"),
    (USDM + "ws-streams/~schemas", "the schema of each event of USD-M's account stream: its name and its top-level "
     "fields, an algo order's and a trigger reject's among them", None),
    (COINM + "ws-streams/~schemas", "the same of COIN-M: accountConfigUpdate, accountUpdate, algoUpdate, "
     "conditionalOrderTriggerReject, gridUpdate, listenKeyExpired, marginCall, orderTradeUpdate and "
     "strategyUpdate, and no tradeLite. Its accountUpdate, orderTradeUpdate and marginCall name the account, i",
     None),
    (USDM + "rest-api/user-data-streams", "Start, Keepalive and Close User Data Stream of USD-M: POST, PUT and "
     "DELETE /fapi/v1/listenKey, each of weight 1 and sent with the API key alone, and the response examples",
     None),
    (COINM + "rest-api/user-data-streams", "the same three of COIN-M, at /dapi/v1/listenKey", None),
    (USDM + "rest-api/account", "Get Income History of USD-M: GET /fapi/v1/income, weight 30, symbol, incomeType, "
     "startTime and endTime, both inclusive, limit 100 by default and 1000 at most, and no page. A tranId is unique "
     "in the same incomeType for a user, and the history holds the last three months. tranId is a number",
     None),
    (COINM + "rest-api/account", "Get Income History of COIN-M: GET /dapi/v1/income, weight 20, the same "
     "parameters, and no page. A tranId is unique in the same incomeType for a user. tranId is text", None),
    (PRODUCTS + "derivatives-trading-usds-futures/change-log", "2025-12-10: the trigger reject event is retired on "
     "2025-12-15, and an algo order's event carries the reason. 2026-03-05: the account stream's base path is "
     "/private. 2026-08-07: ACCOUNT_UPDATE names the symbol of a funding fee, a.S. 2026-08-26: userTrades covers "
     "three months. 2026-09-10: the income type SPECIAL_FUNDING_FEE. 2026-10-15, effective 2026-10-16: the income "
     "endpoints of both lines take no page, and a record is located by startTime and endTime", None),
    (PRODUCTS + "derivatives-trading-coin-futures/change-log", "2026-11-27: COIN-M's events ALGO_UPDATE and "
     "CONDITIONAL_ORDER_TRIGGER_REJECT", None),
    ("https://developers.binance.com/docs/derivatives/usds-margined-futures/general-info", "a USER_STREAM "
     "endpoint requires sending a valid API key, and no signature", "2026-12-28"),
    ("https://developers.binance.com/docs/derivatives/coin-margined-futures/general-info", "the same of COIN-M",
     "2026-12-28"),
]

# Binance's own client, whose endpoint definitions link the pages above, whose
# tests carry each page's response example and whose models carry the fields
# of every event with an example of each: they were taken from it, at this
# commit.
CONNECTOR = {
    "repository": "https://github.com/binance/binance-connector-python",
    "commit": "4a34b44f75c38919b5f0e01988727b61146e313b",
}

# What each line is asked, with the request weight its page states. A request
# for a key carries the API key and no signature.
REQUESTS = {
    "linear": {
        "income": {"method": "GET", "path": "fapi/v1/income", "weight": 30, "signed": True},
        "listen_key": {"method": "POST", "path": "fapi/v1/listenKey", "weight": 1, "signed": False},
        "keep_listen_key": {"method": "PUT", "path": "fapi/v1/listenKey", "weight": 1, "signed": False},
        "instruments": {"method": "GET", "path": "fapi/v1/exchangeInfo", "weight": 1, "signed": False},
        "positions": {"method": "GET", "path": "fapi/v3/positionRisk", "weight": 5, "signed": True},
        "symbol_config": {"method": "GET", "path": "fapi/v1/symbolConfig", "weight": 5, "signed": True},
        "open_orders": {"method": "GET", "path": "fapi/v1/openOrders", "weight": 1, "signed": True},
        "open_stops": {"method": "GET", "path": "fapi/v1/openAlgoOrders", "weight": 1, "signed": True},
        "order": {"method": "GET", "path": "fapi/v1/order", "weight": 1, "signed": True},
        "stop": {"method": "GET", "path": "fapi/v1/algoOrder", "weight": 1, "signed": True},
        "trades": {"method": "GET", "path": "fapi/v1/userTrades", "weight": 5, "signed": True},
        "forced_orders": {"method": "GET", "path": "fapi/v1/forceOrders", "weight": 20, "signed": True},
    },
    "inverse": {
        "income": {"method": "GET", "path": "dapi/v1/income", "weight": 20, "signed": True},
        "listen_key": {"method": "POST", "path": "dapi/v1/listenKey", "weight": 1, "signed": False},
        "keep_listen_key": {"method": "PUT", "path": "dapi/v1/listenKey", "weight": 1, "signed": False},
        "instruments": {"method": "GET", "path": "dapi/v1/exchangeInfo", "weight": 1, "signed": False},
        "positions": {"method": "GET", "path": "dapi/v1/positionRisk", "weight": 1, "signed": True},
        "account": {"method": "GET", "path": "dapi/v1/account", "weight": 5, "signed": True},
        "open_orders": {"method": "GET", "path": "dapi/v1/openOrders", "weight": 1, "signed": True},
        "open_stops": {"method": "GET", "path": "dapi/v1/openAlgoOrders", "weight": 1, "signed": True},
        "order": {"method": "GET", "path": "dapi/v1/order", "weight": 1, "signed": True},
        "stop": {"method": "GET", "path": "dapi/v1/algoOrder", "weight": 1, "signed": True},
        "trades": {"method": "GET", "path": "dapi/v1/userTrades", "weight": 5, "signed": True},
        "forced_orders": {"method": "GET", "path": "dapi/v1/forceOrders", "weight": 20, "signed": True},
    },
}

# The request that ends an account's key, which the adapter never sends: the
# key is the account's, and whoever else follows the account holds the same.
CLOSE_KEY = {"linear": "fapi/v1/listenKey", "inverse": "dapi/v1/listenKey"}

# Where each line's account stream is served under its stream host, before
# the key: USD-M's on its private route, and COIN-M's under the host itself.
STREAM_PATHS = {"linear": "private/ws/", "inverse": "ws/"}

# The hosts `--record` asks without a key, to learn from the refusal whether
# each serves the paths the cases use, and the stream hosts it opens a
# connection to under a key nobody was given.
HOSTS = {
    ("linear", "mainnet"): ("https://fapi.binance.com/", "wss://fstream.binance.com/"),
    ("linear", "demo"): ("https://demo-fapi.binance.com/", "wss://demo-fstream.binance.com/"),
    ("inverse", "mainnet"): ("https://dapi.binance.com/", "wss://dstream.binance.com/"),
    ("inverse", "demo"): ("https://demo-dapi.binance.com/", "wss://demo-dstream.binance.com/"),
}
PROBED = ("income", "listen_key", "keep_listen_key")

# What the pages say of a window of records: at most this many in one answer.
# A window is read a week at a time, as the account's trades are.
INCOME_PER_PAGE = 1000
TRADES_PER_PAGE = 1000
FORCED_ORDERS_PER_PAGE = 100
SPAN_MS = 7 * 86_400_000 - 1

# How far back an account's own records are relied on: three months are 89
# days at the least, and a day less is relied on.
HISTORY_KEPT_MS = 88 * 86_400_000

# How long after a trade or a funding time its income records are taken to be
# written, which no page says: a cycle's accounting is final only on a read
# later than that after its position closed.
LEDGER_SETTLE_MS = 60_000

# How far before a cycle's opening its history is read from, so that a fill
# dated by Binance's clock is not missed by a reader that goes by its own.
HISTORY_OVERLAP_MS = 300_000

# The key of an account's stream: how long Binance holds one that is not
# kept, how often it is kept, how long a connection lasts and how long it
# may stay quiet.
KEY_HELD_MS = 3_600_000
KEEP_EVERY_MS = 1_800_000
LIFETIME_MS = 23 * 3_600_000 + 30 * 60_000
QUIET_MS = 9 * 60_000

# Binance's income types that the shared contract has a kind for. One
# transaction ID names one record of its type alone, so every other type
# keeps its own name, and is never put under another's.
INCOME_KINDS = {"FUNDING_FEE": "Funding", "COMMISSION": "Fee", "REALIZED_PNL": "RealizedPnl", "TRANSFER": "Transfer"}

# The income types each line's page lists.
INCOME_TYPES = {
    "linear": ["TRANSFER", "WELCOME_BONUS", "REALIZED_PNL", "FUNDING_FEE", "COMMISSION", "INSURANCE_CLEAR",
               "REFERRAL_KICKBACK", "COMMISSION_REBATE", "API_REBATE", "CONTEST_REWARD",
               "CROSS_COLLATERAL_TRANSFER", "OPTIONS_PREMIUM_FEE", "OPTIONS_SETTLE_PROFIT", "INTERNAL_TRANSFER",
               "AUTO_EXCHANGE", "DELIVERED_SETTELMENT", "COIN_SWAP_DEPOSIT", "COIN_SWAP_WITHDRAW",
               "POSITION_LIMIT_INCREASE_FEE", "STRATEGY_UMFUTURES_TRANSFER", "FEE_RETURN", "BFUSD_REWARD",
               "SPECIAL_FUNDING_FEE"],
    "inverse": ["TRANSFER", "WELCOME_BONUS", "FUNDING_FEE", "REALIZED_PNL", "COMMISSION", "INSURANCE_CLEAR",
                "DELIVERED_SETTELMENT"],
}

# The events of an account's stream, by name: the ones that are read, and
# the ones that are passed over. COIN-M's schema catalog has no short form of
# a trade, and USD-M's alone has the multi-assets mode.
EVENTS = {
    "read": ["ORDER_TRADE_UPDATE", "ACCOUNT_UPDATE", "ACCOUNT_CONFIG_UPDATE", "ALGO_UPDATE",
             "CONDITIONAL_ORDER_TRIGGER_REJECT", "MARGIN_CALL", "listenKeyExpired"],
    "passed_over": ["TRADE_LITE", "STRATEGY_UPDATE", "GRID_UPDATE"],
}

# The statuses the page of an algo order's event lists, and what each is in
# the shared contract; and an ordinary order's.
STOP_STATUSES = {
    "NEW": "Active", "TRIGGERING": "Triggered", "TRIGGERED": "Triggered", "FINISHED": "Finished",
    "CANCELED": {"Canceled": "ByUser"}, "REJECTED": "Rejected", "EXPIRED": "Expired",
}
ORDER_STATUSES = {
    "NEW": "New", "PARTIALLY_FILLED": "PartiallyFilled", "FILLED": "Filled",
    "CANCELED": {"Canceled": "Unattributed"}, "REJECTED": "Rejected", "EXPIRED": "Expired",
    "EXPIRED_IN_MATCH": "Expired",
}
WORKING = {"MARK_PRICE": "Mark", "CONTRACT_PRICE": "Last"}
MARGIN_TYPES = {"ISOLATED": "Isolated", "CROSS": "Cross", "CROSSED": "Cross"}

EXCHANGE = {"linear": "BinanceLinear", "inverse": "BinanceInverse"}
PRODUCT = {"linear": "usd-m futures", "inverse": "coin-m futures"}

# The clock a ledger case is asked at: it reads this, and a second more for
# every answer its venue has given.
NOW_MS = 1800000020000
TICK_MS = 1000

# No request is sent more often than this.
MAX_SENDS = 3

NOTE = (
    "Written by an independent model of Binance's futures account stream, of its income records, of what a "
    "position cycle made and of a position read back after a restart. A ledger case is one call of a port: "
    "`venue` is every request it must send, in order, with its query as it is encoded and Binance's answer, and "
    "`expected` what the call comes to, in the shared contract's stored form. An event case is one frame, and a "
    "stream case the connections of one stream. An accounting case is one cycle's fills and ledger entries. A "
    "scenario is one position's life, step by step. Change one in the script, never here."
)

D = decimal.Decimal


class Unreadable(Exception):
    """An answer, or an event, the shared contract cannot hold."""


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


def price(value, what):
    exact = amount(value)
    if D(exact) <= 0:
        raise Unreadable(f"{what} of {exact}")
    return exact


def instrument_id(line, symbol, settle):
    return {"exchange": EXCHANGE[line], "symbol": symbol, "settle": asset(settle)}


def line_of_instrument(instrument):
    return {name: line for line, name in EXCHANGE.items()}[instrument["exchange"]]


SIDES = {"BUY": "Buy", "SELL": "Sell"}
OPENS = {"Long": "BUY", "Short": "SELL"}
CLOSES = {"Long": "SELL", "Short": "BUY"}
# The side of the position a conditional order closes.
CLOSED_BY = {"SELL": "Long", "BUY": "Short"}


def one_way(word):
    """Refuses what only an account in hedge mode has."""
    if word != "BOTH":
        raise Unreadable("an order, a stop or a position of one side: the account is in hedge mode")


def origin_of(client_id):
    """Who placed an order: Binance writes the client ID itself where it
    liquidates or deleverages a position."""
    if client_id.startswith("autoclose-"):
        return "Liquidation"
    if client_id.startswith("adl_autoclose"):
        return "Adl"
    return "Client"


# QuantForge's own client order IDs: layout 1.

DIGITS = "0123456789abcdefghijklmnopqrstuvwxyz"
OURS = re.compile(r"qf1-([a-z0-9]{6})-([0-9a-z]+)-([0-9a-z]+)-([ecsb])([0-9a-z]+)\Z")
OWNER = "k3x9p2"


def base36(value):
    digits = ""
    while True:
        value, digit = divmod(value, 36)
        digits = DIGITS[digit] + digits
        if value == 0:
            return digits


def client_order_id(operation, leg, attempt=1, epoch=1):
    return f"qf1-{OWNER}-{base36(epoch)}-{base36(operation)}-{leg}{base36(attempt)}"


def id_text(value):
    """An ID as Binance writes one: a whole number, or text. `None` where
    it states none."""
    if isinstance(value, str) and value:
        return value
    if isinstance(value, int) and not isinstance(value, bool):
        return str(value)
    return None


# --- What a query's row is, in the shared contract ------------------------

def read_trade(line, instrument, row, span=None, stream=None):
    """One trade of `instrument`: a row of the account's trades, or the trade
    an event of its stream reports, which names its order's client ID."""
    if not isinstance(row, dict) or text(row, "symbol") != instrument["symbol"]:
        raise Unreadable("a trade of another symbol")
    one_way(text(row, "positionSide"))
    settle = asset(text(row, "marginAsset"))
    if settle != instrument["settle"]:
        raise Refusal("invalid_request")
    made = whole(row.get("time"))
    if span is not None and not span[0] <= made <= span[1]:
        raise Unreadable("a trade outside its span")
    traded = quantity(line, row.get("qty"))
    if size_of(traded) == 0:
        raise Unreadable("a trade of nothing")
    return {
        "trade_id": str(whole(row.get("id"))),
        "venue_order_id": str(whole(row.get("orderId"))),
        "client_id": stream or None,
        "instrument": instrument,
        "origin": origin_of(stream) if stream is not None else "Client",
        "side": SIDES[text(row, "side")],
        "price": price(row.get("price"), "a price"),
        "quantity": traded,
        "fee": money(row.get("commission"), text(row, "commissionAsset")),
        "realized_pnl": money(row.get("realizedPnl"), settle),
        "time_ms": made,
        "source": "Query" if stream is None else "Stream",
    }


def read_order(line, instrument, row, source="Query"):
    if not isinstance(row, dict) or text(row, "symbol") != instrument["symbol"]:
        raise Unreadable("an order of another symbol")
    one_way(text(row, "positionSide"))
    word = text(row, "status")
    if word not in ORDER_STATUSES:
        raise Unreadable(f"the status {word}")
    filled = quantity(line, row.get("executedQty"))
    if word in ("PARTIALLY_FILLED", "FILLED") and size_of(filled) == 0:
        raise Unreadable(f"{word} with nothing filled")
    average = row.get("avgPrice")
    average = None if average is None or D(amount(average)) == 0 else price(average, "an average price")
    client_id = text(row, "clientOrderId")
    return {
        "instrument": instrument,
        "venue_order_id": str(whole(row.get("orderId"))),
        "client_id": client_id or None,
        "side": SIDES[text(row, "side")],
        "reduce_only": flag(row, "reduceOnly"),
        "origin": origin_of(client_id),
        "status": ORDER_STATUSES[word],
        "requested": quantity(line, row.get("origQty")),
        "filled": filled,
        "average_price": average,
        "source": source,
        "updated_at_ms": whole(row.get("updateTime")),
    }


def is_stop(row):
    """Whether a conditional order is a stop of its position: a stop-market
    order that can only close."""
    closes = flag(row, "closePosition") or flag(row, "reduceOnly")
    return text(row, "algoType") == "CONDITIONAL" and text(row, "orderType") == "STOP_MARKET" and closes


def read_stop(line, instrument, row):
    """A conditional order of `instrument`: the stop it is, or `None` where
    it is no stop of the position."""
    if not isinstance(row, dict) or text(row, "symbol") != instrument["symbol"]:
        raise Unreadable("a conditional order of another symbol")
    number, client_id = whole(row.get("algoId")), text(row, "clientAlgoId")
    if not is_stop(row):
        return None
    one_way(text(row, "positionSide"))
    side = text(row, "side")
    if side not in CLOSED_BY:
        raise Unreadable(f"the side {side}")
    working = row.get("workingType")
    if working is not None and working not in WORKING:
        raise Unreadable(f"the working type {working}")
    if flag(row, "closePosition"):
        scope = "WholePosition"
    else:
        reduces = quantity(line, row.get("quantity"))
        if size_of(reduces) == 0:
            raise Unreadable("a stop for a quantity of nothing")
        scope = {"Quantity": reduces}
    status = text(row, "algoStatus")
    if status not in STOP_STATUSES:
        raise Unreadable(f"the status {status}")
    became = row.get("actualOrderId")
    if became in (None, "", "0", 0):
        became = None
    elif id_text(became) is None or (isinstance(became, int) and became < 0):
        raise Unreadable(f"the order {became!r}")
    else:
        became = id_text(became)
    return {
        "stop": {"Algo": {"algo_id": str(number), "client_id": client_id or None}},
        "instrument": instrument,
        "position_side": CLOSED_BY[side],
        "trigger_price": price(row.get("triggerPrice"), "a trigger price"),
        "basis": None if working is None else WORKING[working],
        "price_protection": "Enabled" if flag(row, "priceProtect") else "Disabled",
        "scope": scope,
        "status": STOP_STATUSES[status],
        "triggered_order": became,
        "updated_at_ms": whole(row.get("updateTime")),
    }


def read_income(line, instrument, row, span):
    """One income record of `instrument`, which must lie in `span`."""
    if not isinstance(row, dict) or text(row, "symbol") != instrument["symbol"]:
        raise Unreadable("an income record of another symbol")
    kind = text(row, "incomeType")
    if not kind:
        raise Unreadable("an income record of no type")
    number = id_text(row.get("tranId"))
    if number is None:
        raise Unreadable("an income record without a transaction id")
    booked = whole(row.get("time"))
    if not span[0] <= booked <= span[1]:
        raise Unreadable("an income record outside its span")
    trade = row.get("tradeId")
    if trade in (None, ""):
        trade = None
    elif id_text(trade) is None:
        raise Unreadable(f"the trade {trade!r}")
    else:
        trade = id_text(trade)
    return {
        "exchange": EXCHANGE[line],
        "id": number,
        "kind": INCOME_KINDS.get(kind, {"Other": kind}),
        "instrument": instrument,
        "amount": money(row.get("income"), text(row, "asset")),
        "trade_id": trade,
        "order_id": None,
        "time_ms": booked,
    }


def kind_word(kind):
    """A ledger kind's name in a key."""
    words = {"Funding": "funding", "Fee": "fee", "RealizedPnl": "realized_pnl", "Transfer": "transfer"}
    return words[kind] if isinstance(kind, str) else kind["Other"]


# --- The venue of a case: the answers it gives, and what was asked of it --

def encoded(params):
    return "&".join(f"{name}={urllib.parse.quote(str(value), safe='-._~')}" for name, value in params)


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
    if status == 408:
        # Binance's own servers waited in vain for the one behind them: the
        # status says so, whatever the body.
        kinds = {answer["kind"] for answer in errors["answers"] if answer["status"] == 408}
        assert kinds == {"outcome_unknown"}, "a 408 the errors' oracle reads otherwise"
        return "outcome_unknown"
    if status >= 500:
        kinds = [answer["kind"] for answer in errors["answers"]
                 if answer["status"] == status and says(answer["body"], body)]
        assert len(kinds) == 1, f"a {status} the errors' oracle does not model: {body}"
        return kinds[0]
    assert status in (400, 401), f"a refusal the cases do not model: {status}"
    for code, _, _, kind in errors["codes"][line]:
        if code == body["code"]:
            return kind
    # A code its line's page does not list is no refusal.
    return "other"


class Venue:
    """A line that answers what a case scripts, and keeps what it was asked."""

    def __init__(self, line, answers, errors, now_ms=NOW_MS, tick_ms=TICK_MS):
        self.line = line
        self.answers = list(answers)
        self.errors = errors
        self.asked = []
        self.now_ms, self.tick_ms = now_ms, tick_ms

    def clock(self):
        return self.now_ms + self.tick_ms * len(self.asked)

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
                           "signed": at["signed"], "keyed": role in ("listen_key", "keep_listen_key"),
                           "status": given["status"], "answer": given["answer"]})
        if given["status"] == 200:
            return given["answer"]
        raise Refusal(kind_of(self.errors, self.line, given["status"], given["answer"]))

    def ask(self, role, params):
        """A read, sent again where Binance says it did nothing or leaves
        open what it did, since a read changes nothing."""
        for sends in range(1, MAX_SENDS + 1):
            try:
                return self.send(role, params)
            except Refusal as refusal:
                if refusal.kind not in ("unavailable", "outcome_unknown") or sends == MAX_SENDS:
                    raise


def read_whole(ask, per_page, start, end):
    """Every row of a window, read whole: a week at a time, and a span whose
    answer comes full read again as two halves, since nothing says which
    rows a full answer leaves out. The spans come oldest first."""
    spans, span_start = collections.deque(), start
    while True:
        span_end = min(span_start + SPAN_MS, end)
        spans.append((span_start, span_end))
        if span_end >= end:
            break
        span_start = span_end + 1
    read = []
    while spans:
        low, high = spans.popleft()
        rows = ask(low, high)
        if not isinstance(rows, list):
            raise Unreadable("no list")
        if len(rows) > per_page:
            raise Unreadable("more rows than were asked for")
        if len(rows) == per_page:
            if low == high:
                raise Unreadable("a millisecond that fills an answer")
            middle = low + (high - low) // 2
            spans.appendleft((middle + 1, high))
            spans.appendleft((low, middle))
            continue
        read.append((low, high, rows))
    return read


def still_kept(venue, window):
    """Refuses, unasked, a window that starts before what Binance keeps."""
    if window["start_ms"] < venue.clock() - HISTORY_KEPT_MS:
        raise Refusal("invalid_request")


def numbered(entry_id):
    """A whole number, as Binance writes an ID, counts as one."""
    return (len(entry_id), entry_id)


def ledger(venue, instrument, window):
    """The account's ledger of `instrument` within `window`, oldest first,
    each entry once."""
    if instrument["exchange"] != EXCHANGE[venue.line]:
        raise Refusal("invalid_request")
    still_kept(venue, window)
    symbol = instrument["symbol"]

    def ask(low, high):
        return venue.ask("income", [("symbol", symbol), ("startTime", low), ("endTime", high),
                                    ("limit", INCOME_PER_PAGE)])

    entries, seen = [], {}
    for low, high, rows in read_whole(ask, INCOME_PER_PAGE, window["start_ms"], window["end_ms"]):
        for row in rows:
            entry = read_income(venue.line, instrument, row, (low, high))
            key = (kind_word(entry["kind"]), entry["id"])
            if key not in seen:
                seen[key] = entry
                entries.append(entry)
            elif seen[key] != entry:
                raise Unreadable("two income records under one type and id that differ")
    entries.sort(key=lambda entry: (entry["time_ms"], kind_word(entry["kind"]), numbered(entry["id"])))
    return [{"Entry": entry} for entry in entries]


def fills(venue, instrument, window):
    """The account's fills of `instrument` within `window`, oldest first."""
    if instrument["exchange"] != EXCHANGE[venue.line]:
        raise Refusal("invalid_request")
    still_kept(venue, window)
    symbol = instrument["symbol"]

    def ask(low, high):
        return venue.ask("trades", [("symbol", symbol), ("startTime", low), ("endTime", high),
                                    ("limit", TRADES_PER_PAGE)])

    read, seen = [], set()
    for low, high, rows in read_whole(ask, TRADES_PER_PAGE, window["start_ms"], window["end_ms"]):
        for row in rows:
            fill = read_trade(venue.line, instrument, row, (low, high))
            if fill["trade_id"] in seen:
                raise Unreadable("a trade listed twice")
            seen.add(fill["trade_id"])
            read.append(fill)
    read.sort(key=lambda fill: (fill["time_ms"], int(fill["trade_id"])))
    return read


def forced_orders(venue, instrument, window):
    """The orders Binance placed itself on `instrument` within `window`."""
    if instrument["exchange"] != EXCHANGE[venue.line]:
        raise Refusal("invalid_request")
    still_kept(venue, window)
    symbol = instrument["symbol"]

    def ask(low, high):
        return venue.ask("forced_orders", [("symbol", symbol), ("startTime", low), ("endTime", high),
                                           ("limit", FORCED_ORDERS_PER_PAGE)])

    read, seen = [], set()
    for _, _, rows in read_whole(ask, FORCED_ORDERS_PER_PAGE, window["start_ms"], window["end_ms"]):
        for row in rows:
            order = read_order(venue.line, instrument, row)
            if order["origin"] == "Client" or order["venue_order_id"] in seen:
                raise Unreadable("a forced order an account holder placed, or one listed twice")
            seen.add(order["venue_order_id"])
            read.append(order)
    read.sort(key=lambda order: (order["updated_at_ms"], numbered(order["venue_order_id"])))
    return read


def told_by(fill, orders):
    """The fill, told who placed its order by the orders Binance placed
    itself."""
    for order in orders:
        if order["instrument"] == fill["instrument"] and order["venue_order_id"] == fill["venue_order_id"]:
            return {**fill, "origin": order["origin"], "client_id": fill["client_id"] or order["client_id"]}
    return fill


CALLS = {
    "ledger": lambda venue, case: ledger(venue, case["instrument"], case["window"]),
    "fills": lambda venue, case: fills(venue, case["instrument"], case["window"]),
    "forced_orders": lambda venue, case: forced_orders(venue, case["instrument"], case["window"]),
}


# --- The instruments, the account and the rows of the cases ---------------

SOL = instrument_id("linear", "SOLUSDT", "USDT")
BTC = instrument_id("linear", "BTCUSDT", "USDT")
LIFE = instrument_id("linear", "币安人生USDT", "USDT")
BTC_COIN = instrument_id("inverse", "BTCUSD_PERP", "BTC")
ETH_COIN = instrument_id("inverse", "ETHUSD_PERP", "ETH")

# The account Binance's balances name: its alias, which COIN-M's events name
# as well.
ACCOUNT = "SfsR"

UNKNOWN = {"code": -1000, "msg": "Unknown error, please check your request or try again later."}
NOT_DONE = {"code": 0, "msg": "Service Unavailable."}
NO_KEY = {"code": -2015, "msg": "Invalid API-key, IP, or permissions for action."}
NO_SUCH_KEY = {"code": -1125, "msg": "This listenKey does not exist."}


def given(line, role, body, params=(), status=200):
    """One answer a case's venue gives."""
    at = REQUESTS[line][role]
    return {"method": at["method"], "path": at["path"], "query": encoded(params), "status": status, "answer": body}


def income(line, instrument, kind, value, booked, number, trade="", code=None):
    """One row of a line's income, as its page's example has one: USD-M
    writes the transaction ID as a number, and COIN-M as text."""
    return {
        "symbol": instrument["symbol"], "incomeType": kind, "income": value,
        "asset": code or instrument["settle"], "info": kind, "time": booked,
        "tranId": number if line == "linear" else str(number), "tradeId": trade,
    }


def income_window(instrument, start, end):
    return [("symbol", instrument["symbol"]), ("startTime", start), ("endTime", end), ("limit", INCOME_PER_PAGE)]


def window(start, end):
    return {"start_ms": start, "end_ms": end}


HOUR = 3_600_000
DAY = 24 * HOUR


def LEDGER_CASES():
    """The calls of the ledger, and of the two reads beside it that a window
    past what Binance keeps is refused of."""
    cases = []

    def case(name, line, call, instrument, span, answers, **more):
        cases.append({"name": name, "line": line, "environment": "demo", "call": call, "lane": "protective",
                      "account": ACCOUNT, "instrument": instrument, "window": span, "answers": answers, **more})

    start, end = NOW_MS - 2 * DAY, NOW_MS
    funded = NOW_MS - 16 * HOUR
    for line, instrument, fee, pnl, funding in (
        ("linear", SOL, "-0.51296370", "69.07260000", "-0.10259274"),
        ("inverse", BTC_COIN, "-0.00008024", "0.00496345", "0.00001605"),
    ):
        rows = [
            income(line, instrument, "COMMISSION", fee, funded - HOUR, 9689322392, trade="2059192"),
            income(line, instrument, "FUNDING_FEE", funding, funded, 9689322392),
            income(line, instrument, "FUNDING_FEE", funding, funded + 8 * HOUR, 9689322950),
            income(line, instrument, "REALIZED_PNL", pnl, NOW_MS - HOUR, 9689323001, trade="2059240"),
            income(line, instrument, "COMMISSION", fee, NOW_MS - HOUR, 9689323001, trade="2059240"),
        ]
        # One number names a commission and a funding payment, and a
        # commission and what its trade realized: each is a record of its own.
        case(f"{line}-income", line, "ledger", instrument, window(start, end),
             [given(line, "income", list(reversed(rows)), income_window(instrument, start, end))])
        case(f"{line}-no-income", line, "ledger", instrument, window(start, end),
             [given(line, "income", [], income_window(instrument, start, end))])

    rows = [
        income("linear", SOL, "COMMISSION", "-0.00004100", funded, 71, trade="2059192", code="BNB"),
        income("linear", SOL, "INSURANCE_CLEAR", "-1.23000000", funded + 1, 72),
        income("linear", SOL, "SPECIAL_FUNDING_FEE", "-0.02000000", funded + 2, 73),
        income("linear", SOL, "A_TYPE_NO_PAGE_LISTS", "0.50000000", funded + 3, 74),
    ]
    case("income-in-another-asset-and-of-types-the-contract-has-no-kind-for", "linear", "ledger", SOL,
         window(start, end), [given("linear", "income", rows, income_window(SOL, start, end))])

    life = [income("linear", LIFE, "FUNDING_FEE", "-0.00100000", funded, 81)]
    case("income-of-a-symbol-outside-ascii", "linear", "ledger", LIFE, window(start, end),
         [given("linear", "income", life, income_window(LIFE, start, end))])

    twice = [income("linear", SOL, "FUNDING_FEE", "-0.10259274", funded, 91)] * 2
    case("income-with-a-record-listed-twice", "linear", "ledger", SOL, window(start, end),
         [given("linear", "income", twice, income_window(SOL, start, end))])
    differ = [income("linear", SOL, "FUNDING_FEE", "-0.10259274", funded, 91),
              income("linear", SOL, "FUNDING_FEE", "-0.10259275", funded, 91)]
    case("income-with-two-records-under-one-type-and-id-that-differ", "linear", "ledger", SOL, window(start, end),
         [given("linear", "income", differ, income_window(SOL, start, end))])

    broken = {
        "of-another-symbol": income("linear", BTC, "FUNDING_FEE", "-0.1", funded, 92),
        "of-no-symbol": {**income("linear", SOL, "TRANSFER", "-0.375", funded, 93), "symbol": ""},
        "outside-the-window": income("linear", SOL, "FUNDING_FEE", "-0.1", start - 1, 94),
        "with-a-number-for-its-amount": {**income("linear", SOL, "FUNDING_FEE", "-0.1", funded, 95), "income": -0.1},
        "without-a-transaction-id": {**income("linear", SOL, "FUNDING_FEE", "-0.1", funded, 96), "tranId": ""},
        "with-a-fraction-for-its-transaction-id": {**income("linear", SOL, "FUNDING_FEE", "-0.1", funded, 97),
                                                   "tranId": 97.5},
        "of-no-type": {**income("linear", SOL, "FUNDING_FEE", "-0.1", funded, 98), "incomeType": ""},
        "with-a-trade-that-is-none": {**income("linear", SOL, "COMMISSION", "-0.1", funded, 99), "tradeId": [1]},
    }
    for name, row in broken.items():
        case(f"income-with-a-record-{name}", "linear", "ledger", SOL, window(start, end),
             [given("linear", "income", [row], income_window(SOL, start, end))])
    case("income-that-is-no-list", "linear", "ledger", SOL, window(start, end),
         [given("linear", "income", {"rows": []}, income_window(SOL, start, end))])

    # Eight days are two spans: a week, and what is left.
    start = NOW_MS - 8 * DAY
    early = [income("inverse", BTC_COIN, "FUNDING_FEE", "0.00001605", start + HOUR, 101)]
    late = [income("inverse", BTC_COIN, "FUNDING_FEE", "-0.00001590", NOW_MS - HOUR, 102)]
    case("income-of-a-window-of-eight-days", "inverse", "ledger", BTC_COIN, window(start, end), [
        given("inverse", "income", early, income_window(BTC_COIN, start, start + SPAN_MS)),
        given("inverse", "income", late, income_window(BTC_COIN, start + SPAN_MS + 1, end)),
    ])

    # A window is asked for whole, by its times alone: there is no page.
    start = NOW_MS - 2 * DAY
    again = [income("linear", SOL, "FUNDING_FEE", "-0.10259274", funded, 111)]
    case("income-binance-says-it-did-not-give-is-asked-again", "linear", "ledger", SOL, window(start, end), [
        given("linear", "income", NOT_DONE, income_window(SOL, start, end), status=503),
        given("linear", "income", UNKNOWN, income_window(SOL, start, end), status=503),
        given("linear", "income", again, income_window(SOL, start, end)),
    ])
    case("income-binance-does-not-give", "linear", "ledger", SOL, window(start, end),
         [given("linear", "income", NOT_DONE, income_window(SOL, start, end), status=503)] * MAX_SENDS)
    case("income-refused-for-its-key", "inverse", "ledger", BTC_COIN, window(start, end),
         [given("inverse", "income", NO_KEY, income_window(BTC_COIN, start, end), status=401)])
    case("income-of-another-lines-instrument", "linear", "ledger", BTC_COIN, window(start, end), [])

    # What Binance no longer keeps is not asked for: its answer would lack
    # what was dropped, and nothing in it would say so.
    kept_from = NOW_MS - HISTORY_KEPT_MS
    for call in ("ledger", "fills", "forced_orders"):
        role = {"ledger": "income", "fills": "trades", "forced_orders": "forced_orders"}[call]
        per_page = {"ledger": INCOME_PER_PAGE, "fills": TRADES_PER_PAGE, "forced_orders": FORCED_ORDERS_PER_PAGE}
        params = [("symbol", SOL["symbol"]), ("startTime", kept_from), ("endTime", kept_from + DAY),
                  ("limit", per_page[call])]
        case(f"{call}-from-the-edge-of-what-binance-keeps".replace("_", "-"), "linear", call, SOL,
             window(kept_from, kept_from + DAY), [given("linear", role, [], params)])
        case(f"{call}-from-before-what-binance-keeps".replace("_", "-"), "linear", call, SOL,
             window(kept_from - 1, end), [])
    return cases


def run_call(case, errors):
    """What a case's call asks its venue, and what it comes to."""
    venue = Venue(case["line"], case["answers"], errors)
    try:
        expected = {"ok": CALLS[case["call"]](venue, case)}
    except Unreadable:
        expected = {"error": "invalid_response"}
    except Refusal as refusal:
        expected = {"error": refusal.kind}
    assert not venue.answers, f"{case['name']}: an answer its call never asked for"
    done = {key: value for key, value in case.items() if key != "answers"}
    return {**done, "venue": venue.asked, "expected": expected}


# --- An account's stream: what one frame says -----------------------------

def frame_text(frame):
    """A frame as it comes on the wire."""
    return frame if isinstance(frame, str) else json.dumps(frame, ensure_ascii=False, separators=(",", ":"))


class Reading:
    """One frame being read: the line's listing, and the symbols the frame
    names that the listing does not hold."""

    def __init__(self, line, listing):
        self.line = line
        self.listing = {instrument["symbol"]: instrument for instrument in listing}
        self.unlisted = []

    def instrument(self, symbol):
        if not isinstance(symbol, str):
            raise Unreadable("no symbol")
        listed = self.listing.get(symbol)
        if listed is None and symbol not in self.unlisted:
            self.unlisted.append(symbol)
        return listed


def part(event, name, kind=dict):
    if not isinstance(event, dict) or not isinstance(event.get(name), kind) or isinstance(event.get(name), bool):
        raise Unreadable(f"no {name}")
    return event[name]


def optional(row, name, read):
    """A field an event may leave out, read where it is stated."""
    return None if row.get(name) is None else read(row[name])


def order_event(reading, event):
    """An order as it stands after the event, and before it the trade that
    moved it, where the event states all a fill has."""
    o = part(event, "o")
    symbol, client_id = text(o, "s"), text(o, "c")
    side, execution, status = text(o, "S"), text(o, "x"), text(o, "X")
    number, position_side, made = whole(o.get("i")), text(o, "ps"), whole(o.get("T"))
    asked, done, reduce_only = amount(o.get("q")), amount(o.get("z")), flag(o, "R")
    average = optional(o, "ap", amount)
    trade = optional(o, "t", whole)
    last = optional(o, "l", amount)
    last_price = optional(o, "L", amount)
    fee = optional(o, "n", amount)
    fee_asset = optional(o, "N", lambda value: text(o, "N"))
    realized = optional(o, "rp", amount)
    margin = optional(o, "ma", lambda value: text(o, "ma"))
    instrument = reading.instrument(symbol)
    if instrument is None:
        return []
    traded = trade not in (None, 0) and last is not None and last_price is not None and D(last) != 0
    if execution == "TRADE" and not traded:
        raise Unreadable("a trade that states none")
    events = []
    if traded and fee is not None and fee_asset is not None and realized is not None:
        row = {"symbol": symbol, "id": trade, "orderId": number, "side": side, "positionSide": position_side,
               "price": last_price, "qty": last, "commission": fee, "commissionAsset": fee_asset,
               "realizedPnl": realized, "marginAsset": margin or instrument["settle"], "time": made}
        events.append({"Fill": read_trade(reading.line, instrument, row, stream=client_id)})
    row = {"symbol": symbol, "orderId": number, "clientOrderId": client_id, "side": side,
           "positionSide": position_side, "status": status, "origQty": asked, "executedQty": done,
           "avgPrice": average, "reduceOnly": reduce_only, "updateTime": made}
    events.append({"Order": read_order(reading.line, instrument, row, source="Stream")})
    return events


def account_event(reading, event):
    """The wallets and the positions the event names, each as an update."""
    a = part(event, "a")
    reason = text(a, "m")
    if reason == "ORDER":
        cause = "Trade"
    elif reason == "FUNDING_FEE":
        named = a.get("S")
        cause = {"Funding": None if named is None else reading.instrument(text(a, "S"))}
    else:
        cause = {"Other": reason}
    events = []
    for balance in optional(a, "B", lambda rows: part(a, "B", list)) or []:
        code = asset(text(balance, "a"))
        events.append({"Wallet": {
            "balance": money(balance.get("wb"), code),
            "available": None,
            "change": optional(balance, "bc", lambda value: money(value, code)),
            "cause": cause,
        }})
    for held in optional(a, "P", lambda rows: part(a, "P", list)) or []:
        symbol, signed_amount, position_side = text(held, "s"), amount(held.get("pa")), text(held, "ps")
        entry = optional(held, "ep", amount)
        unrealized = optional(held, "up", amount)
        margin_type = optional(held, "mt", lambda value: text(held, "mt"))
        instrument = reading.instrument(symbol)
        if instrument is None:
            continue
        one_way(position_side)
        size = quantity(reading.line, format(abs(D(signed_amount)), "f"))
        side = None if D(signed_amount) == 0 else ("Short" if D(signed_amount) < 0 else "Long")
        if reason == "MARGIN_TYPE_CHANGE" and margin_type is not None:
            if margin_type.upper() not in MARGIN_TYPES:
                raise Unreadable(f"the margin type {margin_type}")
            events.append({"Config": {"instrument": instrument, "leverage": None,
                                      "margin_mode": MARGIN_TYPES[margin_type.upper()], "position_mode": None,
                                      "multi_asset_margin": None}})
        events.append({"Position": {
            "instrument": instrument,
            "side": side,
            "size": size,
            "entry_price": None if entry is None or D(entry) <= 0 else entry,
            "unrealized_pnl": None if unrealized is None else money(unrealized, instrument["settle"]),
        }})
    return events


def config_event(reading, event):
    """A leverage that changed, or the multi-assets mode."""
    events = []
    modes = optional(event, "ai", lambda value: part(event, "ai"))
    if modes is not None:
        events.append({"Config": {"instrument": None, "leverage": None, "margin_mode": None,
                                  "position_mode": None, "multi_asset_margin": flag(modes, "j")}})
    of = optional(event, "ac", lambda value: part(event, "ac"))
    if of is not None:
        symbol, leverage = text(of, "s"), whole(of.get("l"))
        instrument = reading.instrument(symbol)
        if instrument is not None:
            if leverage < 1:
                raise Unreadable("a leverage below 1")
            events.append({"Config": {"instrument": instrument, "leverage": str(leverage), "margin_mode": None,
                                      "position_mode": None, "multi_asset_margin": None}})
    return events


def algo_event(reading, event):
    """A conditional order as it stands: the stop it is, or nothing."""
    made, o = whole(event.get("T")), part(event, "o")
    kind = {"symbol": text(o, "s"), "algoId": whole(o.get("aid")), "clientAlgoId": text(o, "caid"),
            "algoType": text(o, "at"), "orderType": text(o, "o"), "closePosition": flag(o, "cp"),
            "reduceOnly": flag(o, "R")}
    instrument = reading.instrument(kind["symbol"])
    if instrument is None or not is_stop(kind):
        return []
    row = {**kind, "side": text(o, "S"), "positionSide": text(o, "ps"), "algoStatus": text(o, "X"),
           "quantity": o.get("q"), "triggerPrice": o.get("tp"), "workingType": o.get("wt"),
           "priceProtect": flag(o, "pP"), "actualOrderId": o.get("ai"), "updateTime": made}
    if row["workingType"] is not None and not isinstance(row["workingType"], str):
        raise Unreadable("a working type that is no text")
    return [{"Stop": read_stop(reading.line, instrument, row)}]


def rejected_event(reading, event):
    """Binance refused a conditional order as it triggered."""
    refused = part(event, "or")
    symbol, reason, number = text(refused, "s"), text(refused, "r"), refused.get("i")
    if not (isinstance(number, str) and number) and not (isinstance(number, int) and not isinstance(number, bool)
                                                         and number >= 0):
        raise Unreadable("no order id")
    instrument = reading.instrument(symbol)
    if instrument is None:
        return []
    return [{"TriggerRejected": {"instrument": instrument, "venue_id": str(number), "reason": reason}}]


def margin_call_event(reading, event):
    instruments = []
    for position in part(event, "p", list):
        instrument = reading.instrument(text(position, "s"))
        if instrument is not None and instrument not in instruments:
            instruments.append(instrument)
    return [{"MarginCall": {"instruments": instruments}}] if instruments else []


READERS = {
    "ORDER_TRADE_UPDATE": order_event,
    "ACCOUNT_UPDATE": account_event,
    "ACCOUNT_CONFIG_UPDATE": config_event,
    "ALGO_UPDATE": algo_event,
    "CONDITIONAL_ORDER_TRIGGER_REJECT": rejected_event,
    "MARGIN_CALL": margin_call_event,
}

# The events that name the account they are of, on COIN-M: other events use
# the letter for other things.
NAME_THE_ACCOUNT = ("ORDER_TRADE_UPDATE", "ACCOUNT_UPDATE", "MARGIN_CALL")


def read_frame(line, listing, owner, frame):
    """What one frame of an account's stream says: the events it is, or
    that the key has ended."""
    try:
        event = json.loads(frame_text(frame))
    except ValueError:
        raise Unreadable("no JSON") from None
    if not isinstance(event, dict) or not isinstance(event.get("e"), str):
        raise Unreadable("no event")
    name, at = event["e"], event.get("E")
    if at is not None and (isinstance(at, bool) or not isinstance(at, int)):
        raise Unreadable("no event time")
    reading = Reading(line, listing)
    if name in NAME_THE_ACCOUNT:
        told = event.get("i")
        if told is not None and not isinstance(told, str):
            raise Unreadable("no account")
        if owner is not None and told is not None and told != owner:
            raise Refusal("unauthorized")
    if name == "listenKeyExpired":
        return {"venue_time_ms": at, "key_expired": True, "unlisted": []}
    events = READERS[name](reading, event) if name in READERS else []
    return {"venue_time_ms": at, "events": events, "unlisted": reading.unlisted}


LISTING = {"linear": [SOL, BTC, LIFE], "inverse": [BTC_COIN, ETH_COIN]}


def order_frame(line, instrument, number, client_id, side, asked, status="NEW", execution="NEW", at=NOW_MS,
                done="0", average="0", reduce_only=False, **trade):
    """An order's event as Binance's schema gives one, in one-way mode.
    `trade` is what it states of the trade that moved it."""
    o = {"s": instrument["symbol"], "c": client_id, "S": side, "o": "MARKET", "f": "GTC", "q": asked, "p": "0",
         "ap": average, "sp": "0", "x": execution, "X": status, "i": number, "l": "0", "z": done, "L": "0",
         "T": at, "t": 0, "b": "0", "a": "0", "m": False, "R": reduce_only, "wt": "CONTRACT_PRICE",
         "ot": "MARKET", "ps": "BOTH", "cp": False, "pP": False, "rp": "0", "V": "EXPIRE_TAKER", "pm": "NONE",
         "er": "0"}
    if line == "linear":
        o.update({"si": 0, "ss": 0, "gtd": 0})
    else:
        o["ma"] = instrument["settle"]
    o.update(trade)
    event = {"e": "ORDER_TRADE_UPDATE", "E": at + 2, "T": at, "o": o}
    if line == "inverse":
        event["i"] = ACCOUNT
    return event


def fill_frame(line, instrument, number, client_id, side, asked, trade, amount_text, at_price, fee, realized, at,
               done=None, status="FILLED", execution="TRADE", fee_asset=None, reduce_only=False):
    """An order's event that reports a trade."""
    return order_frame(line, instrument, number, client_id, side, asked, status=status, execution=execution, at=at,
                       done=done or amount_text, average=at_price, reduce_only=reduce_only, t=trade, l=amount_text,
                       L=at_price, n=fee, N=fee_asset or instrument["settle"], rp=realized)


def account_frame(line, reason, balances, positions=None, at=NOW_MS, symbol=None):
    """A balance and position update: `balances` are (asset, balance,
    change), and `positions` (symbol, amount, entry, unrealized, margin
    type)."""
    a = {"m": reason, "B": [{"a": code, "wb": balance, "cw": balance, "bc": change}
                            for code, balance, change in balances]}
    if positions is not None:
        a["P"] = [{"s": name, "pa": held, "ep": entry, "bep": entry, "cr": "0", "up": unrealized, "mt": margin,
                   "iw": "0", "ps": "BOTH"} for name, held, entry, unrealized, margin in positions]
    if symbol is not None:
        a["S"] = symbol
    event = {"e": "ACCOUNT_UPDATE", "E": at + 3, "T": at, "a": a}
    if line == "inverse":
        event["i"] = ACCOUNT
    return event


def algo_frame(instrument, number, client_id, side, status, trigger, at=NOW_MS, kind="STOP_MARKET",
               closes_all=True, reduce_only=False, amount_text="0", became="", working="MARK_PRICE", reason=""):
    """An algo order's event as Binance's schema gives one."""
    return {"e": "ALGO_UPDATE", "T": at, "E": at + 6, "o": {
        "caid": client_id, "aid": number, "at": "CONDITIONAL", "o": kind, "s": instrument["symbol"], "S": side,
        "ps": "BOTH", "f": "GTC", "q": amount_text, "X": status, "ai": became, "ap": "0.00000", "aq": "0.00000",
        "act": "0", "tp": trigger, "p": "0", "V": "EXPIRE_MAKER", "wt": working, "pm": "NONE", "cp": closes_all,
        "pP": False, "R": reduce_only, "tt": 0, "gtd": 0, "rm": reason, "ia": False,
    }}


# A key as long as one of Binance's, in letters alone: no test's value is
# to look like a credential.
KEY = "pqiamnbvcxzlkjhgfdsapoiuytrewqmnbvcxzlkjhgfdsapoiuytrewqzxcvbnma"
EXPIRED = {"e": "listenKeyExpired", "E": 1736996475556, "listenKey": KEY}


def EVENT_CASES():
    """One frame each: what it is, on the line it came on."""
    cases = []

    def case(name, line, frame, owner=ACCOUNT, listing=None):
        cases.append({"name": name, "line": line, "owner": owner, "listing": listing or LISTING[line],
                      "frame": frame_text(frame)})

    for line, instrument, asked, at_price, fee, entry_id in (
        ("linear", SOL, "4.38", "234.2300", "0.51296370", client_order_id(7, "e")),
        ("inverse", BTC_COIN, "135", "84123.4", "0.00008024", client_order_id(7, "e")),
    ):
        case(f"{line}-order-taken", line, order_frame(line, instrument, 8886774, entry_id, "BUY", asked))
        case(f"{line}-order-filled-by-one-trade", line,
             fill_frame(line, instrument, 8886774, entry_id, "BUY", asked, 109100866, asked, at_price, fee, "0",
                        NOW_MS + 40))
        half = "2.19" if line == "linear" else "67"
        case(f"{line}-order-filled-in-part", line,
             fill_frame(line, instrument, 8886774, entry_id, "BUY", asked, 109100866, half, at_price, fee, "0",
                        NOW_MS + 40, status="PARTIALLY_FILLED"))
        case(f"{line}-order-cancelled-with-what-it-filled", line,
             order_frame(line, instrument, 8886774, entry_id, "BUY", asked, status="CANCELED",
                         execution="CANCELED", done=half, average=at_price))
        case(f"{line}-order-expired-in-match", line,
             order_frame(line, instrument, 8886774, entry_id, "BUY", asked, status="EXPIRED_IN_MATCH",
                         execution="EXPIRED"))
        realized = "-149.92740000" if line == "linear" else "-0.00496345"
        # Binance places the order itself where it liquidates or deleverages.
        for word, placed_as in (("liquidation", "autoclose-1783420892"), ("deleveraging", "adl_autoclose")):
            case(f"{line}-{word}-fill", line,
                 fill_frame(line, instrument, 8886999, placed_as, "SELL", asked, 109100999, asked, at_price, fee,
                            realized, NOW_MS + 90, execution="CALCULATED", reduce_only=True))
        # A trade that leaves out its fee, or what it realized, is read from
        # the account's trades, and is no fill here.
        bare = fill_frame(line, instrument, 8886774, entry_id, "BUY", asked, 109100866, asked, at_price, fee, "0",
                          NOW_MS + 40)
        for left_out in ("n", "N", "rp"):
            frame = copy.deepcopy(bare)
            del frame["o"][left_out]
            case(f"{line}-trade-without-its-{left_out}", line, frame)
        calculated = copy.deepcopy(bare)
        calculated["o"].update({"x": "CALCULATED", "t": 0, "l": "0", "L": "0"})
        case(f"{line}-calculated-execution-that-states-no-trade", line, calculated)

    # The account as it moved.
    case("linear-account-after-a-trade", "linear",
         account_frame("linear", "ORDER", [("USDT", "14999.48703630", "0")],
                       [("SOLUSDT", "4.38", "234.2300", "-0.21900000", "isolated")]))
    case("linear-account-with-a-short-and-a-position-of-nothing", "linear",
         account_frame("linear", "ORDER", [("USDT", "14999.48703630", "0")],
                       [("SOLUSDT", "-4.38", "234.2300", "0.43800000", "cross"),
                        ("BTCUSDT", "0", "0.00000", "0", "cross")]))
    # USD-M names changed positions alone, and COIN-M every symbol: either
    # is an update of what it names, and no list of what the account holds.
    case("inverse-account-with-every-symbol", "inverse",
         account_frame("inverse", "ORDER", [("BTC", "0.49991976", "0")],
                       [("BTCUSD_PERP", "135", "84123.4", "0.00002100", "cross"),
                        ("ETHUSD_PERP", "0", "0.0", "0", "cross")]))
    # Funding: the wallet alone under cross margin, with the position under
    # isolated margin, and since 2026-08-07 the symbol it was settled on.
    case("linear-funding-under-cross-margin", "linear",
         account_frame("linear", "FUNDING_FEE", [("USDT", "14999.38444356", "-0.10259274")], symbol="SOLUSDT"))
    case("linear-funding-under-isolated-margin", "linear",
         account_frame("linear", "FUNDING_FEE", [("USDT", "14999.38444356", "-0.10259274")],
                       [("SOLUSDT", "4.38", "234.2300", "1.20000000", "isolated")], symbol="SOLUSDT"))
    case("linear-funding-that-names-no-symbol", "linear",
         account_frame("linear", "FUNDING_FEE", [("USDT", "14999.38444356", "-0.10259274")]))
    case("inverse-funding-received", "inverse",
         account_frame("inverse", "FUNDING_FEE", [("BTC", "0.49993581", "0.00001605")], symbol="BTCUSD_PERP"))
    case("linear-a-deposit", "linear", account_frame("linear", "DEPOSIT", [("USDT", "15500.00000000", "500")]))
    case("linear-a-margin-type-changed", "linear",
         account_frame("linear", "MARGIN_TYPE_CHANGE", [], [("SOLUSDT", "0", "0", "0", "cross")]))
    without = account_frame("linear", "ORDER", [("BNB", "1.00000000", "0")])
    del without["a"]["B"][0]["bc"]
    case("linear-a-wallet-without-its-change", "linear", without)

    # A setting that changed.
    case("linear-leverage-changed", "linear",
         {"e": "ACCOUNT_CONFIG_UPDATE", "E": 1611646737479, "T": 1611646737476, "ac": {"s": "BTCUSDT", "l": 25}})
    case("inverse-leverage-changed", "inverse",
         {"e": "ACCOUNT_CONFIG_UPDATE", "E": 1611646737479, "T": 1611646737476,
          "ac": {"s": "BTCUSD_PERP", "l": 25}})
    case("linear-multi-assets-mode-changed", "linear",
         {"e": "ACCOUNT_CONFIG_UPDATE", "E": 1611646737479, "T": 1611646737476, "ai": {"j": True}})

    # A conditional order as it stands, in each of the seven statuses.
    for line, instrument, trigger in (("linear", SOL, "200.0000"), ("inverse", BTC_COIN, "81599.6")):
        stop_id = client_order_id(8, "s")
        for status in STOP_STATUSES:
            became = "8886999" if status in ("TRIGGERED", "FINISHED") else ""
            reason = "Margin is insufficient." if status == "REJECTED" else ""
            case(f"{line}-stop-{status.lower()}", line,
                 algo_frame(instrument, 2148719, stop_id, "SELL", status, trigger, became=became, reason=reason))
        bridge = "4.38" if line == "linear" else "135"
        case(f"{line}-bridge-for-a-quantity", line,
             algo_frame(instrument, 2148720, client_order_id(9, "b"), "BUY", "NEW", trigger, closes_all=False,
                        reduce_only=True, amount_text=bridge))
        case(f"{line}-stop-on-the-last-price", line,
             algo_frame(instrument, 2148721, "web_stop", "SELL", "NEW", trigger, working="CONTRACT_PRICE"))
        # What is no stop of a position is passed over.
        case(f"{line}-take-profit-is-no-stop", line,
             algo_frame(instrument, 2148722, "Q5xaq5EGKgXXa0fD7fs0Ip", "SELL", "CANCELED", "750",
                        kind="TAKE_PROFIT", closes_all=False, amount_text="0.01", working="CONTRACT_PRICE",
                        reason="Reduce Only reject"))
        case(f"{line}-stop-market-that-may-open-is-no-stop", line,
             algo_frame(instrument, 2148723, "web_open", "BUY", "NEW", trigger, closes_all=False,
                        amount_text=bridge))
        case(f"{line}-trigger-reject", line,
             {"e": "CONDITIONAL_ORDER_TRIGGER_REJECT", "E": 1685517224945, "T": 1685517224955,
              "or": {"s": instrument["symbol"], "i": 155618472834,
                     "r": "Due to the order could not be filled immediately, the FOK order has been rejected."}})
        call = {"e": "MARGIN_CALL", "E": 1587727187525, "cw": "3.16812045", "p": [
            {"s": instrument["symbol"], "ps": "BOTH", "pa": "1", "mt": "CROSSED", "iw": "0", "mp": "187.17127",
             "up": "-1.166074", "mm": "1.614445"}] * 2}
        if line == "inverse":
            call["i"] = ACCOUNT
        case(f"{line}-margin-call", line, call)
        case(f"{line}-key-expired", line, EXPIRED)

    # What is passed over: a trade's short form, which uses the letter i for
    # an order's number, Binance's own strategies, and an unknown event.
    case("linear-trade-lite", "linear",
         {"e": "TRADE_LITE", "E": 1721895408092, "T": 1721895408214, "s": "BTCUSDT", "q": "0.001", "p": "0",
          "m": False, "c": "z8hcUoOsqEdKMeKPSABslD", "S": "BUY", "L": "64089.20", "l": "0.040", "t": 109100866,
          "i": 8886774})
    for line in ("linear", "inverse"):
        case(f"{line}-strategy-update", line, {"e": "STRATEGY_UPDATE", "T": 1, "E": 2, "su": {"si": 176054594}})
        case(f"{line}-grid-update", line, {"e": "GRID_UPDATE", "T": 1, "E": 2, "gu": {"si": 176054594}})
        case(f"{line}-an-event-no-page-lists", line, {"e": "SOMETHING_NEW", "E": 2, "whatever": [1, 2]})
    case("linear-an-event-without-a-time", "linear", {"e": "SOMETHING_NEW"})

    # A symbol the listing does not hold: what is said of it is passed over.
    case("linear-order-of-an-unlisted-symbol", "linear",
         order_frame("linear", instrument_id("linear", "NEWUSDT", "USDT"), 1, "web_1", "BUY", "1"))
    case("linear-account-with-an-unlisted-symbol-among-others", "linear",
         account_frame("linear", "ORDER", [("USDT", "1.00000000", "0")],
                       [("NEWUSDT", "1", "1", "0", "cross"), ("SOLUSDT", "1", "1", "0", "cross"),
                        ("NEWUSDT", "1", "1", "0", "cross")]))
    case("linear-funding-on-an-unlisted-symbol", "linear",
         account_frame("linear", "FUNDING_FEE", [("USDT", "1.00000000", "-0.1")], symbol="NEWUSDT"))
    # Since the integration a host may bring the other line's events.
    case("linear-order-of-the-other-lines-symbol", "linear",
         order_frame("linear", BTC_COIN, 1, "web_1", "BUY", "1"))

    # An event of another account, where the event names one.
    case("inverse-order-of-another-account", "inverse",
         order_frame("inverse", BTC_COIN, 1, "web_1", "BUY", "1"), owner="FzFz")
    case("inverse-order-read-for-a-route-kept-by-its-keys-fingerprint", "inverse",
         order_frame("inverse", BTC_COIN, 1, "web_1", "BUY", "1"), owner=None)

    # What cannot be read.
    hedge = order_frame("linear", SOL, 1, "web_1", "BUY", "1")
    hedge["o"]["ps"] = "LONG"
    case("linear-order-of-a-hedge-mode-account", "linear", hedge)
    hedge = account_frame("linear", "ORDER", [], [("SOLUSDT", "1", "1", "0", "cross")])
    hedge["a"]["P"][0]["ps"] = "SHORT"
    case("linear-position-of-a-hedge-mode-account", "linear", hedge)
    number = fill_frame("linear", SOL, 1, "web_1", "BUY", "1", 5, "1", "234.2300", "0.1", "0", NOW_MS)
    number["o"]["L"] = 234.23
    case("linear-trade-with-a-number-for-its-price", "linear", number)
    nothing = order_frame("linear", SOL, 1, "web_1", "BUY", "1", execution="TRADE")
    case("linear-trade-that-states-none", "linear", nothing)
    filled = order_frame("linear", SOL, 1, "web_1", "BUY", "1", status="FILLED")
    case("linear-order-filled-with-nothing-filled", "linear", filled)
    unknown = order_frame("linear", SOL, 1, "web_1", "BUY", "1", status="PAUSED")
    case("linear-order-of-a-status-no-page-lists", "linear", unknown)
    margin = fill_frame("inverse", BTC_COIN, 1, "web_1", "BUY", "1", 5, "1", "84123.4", "0.00000059", "0", NOW_MS)
    margin["o"]["ma"] = "ETH"
    case("inverse-trade-margined-in-another-asset", "inverse", margin)
    fraction = account_frame("inverse", "ORDER", [], [("BTCUSD_PERP", "1.5", "84123.4", "0", "cross")])
    case("inverse-position-of-half-a-contract", "inverse", fraction)
    paused = algo_frame(SOL, 1, "web_stop", "SELL", "PAUSED", "200")
    case("linear-stop-of-a-status-no-page-lists", "linear", paused)
    case("linear-leverage-with-a-fraction", "linear",
         {"e": "ACCOUNT_CONFIG_UPDATE", "E": 1, "T": 1, "ac": {"s": "BTCUSDT", "l": 2.5}})
    for name, raw in (("no-json", "not an event"), ("a-list", "[]"), ("an-answer", '{"result":null,"id":1}'),
                      ("an-event-named-by-a-number", '{"e":7}'), ("an-empty-frame", "")):
        case(f"linear-frame-that-is-{name}", "linear", raw)
    return cases


def run_event(case):
    try:
        told = read_frame(case["line"], case["listing"], case["owner"], case["frame"])
        return {**case, "expected": {"ok": told}}
    except Unreadable:
        return {**case, "expected": {"error": "invalid_response"}}
    except Refusal as refusal:
        return {**case, "expected": {"error": refusal.kind}}


# --- What a position cycle made --------------------------------------------

# Why a cycle's accounting is not final, in the order they are looked for.
GAPS = ("no_fills", "does_not_open", "history_expired", "open", "fills_unbalanced", "pnl_unreported",
        "fill_missing", "mismatch", "ledger_unread", "ledger_unsettled")


def canon(value):
    """A decimal as a store keeps it: its digits, and no sign on a zero."""
    exact = format(value, "f")
    return exact.lstrip("-") if value == 0 else exact


def figure(value, settle, source):
    return {"amount": {"amount": canon(value), "asset": settle}, "source": source}


def trade_order(fill):
    """Fills come oldest first, by time and then by the venue's own number."""
    return (fill["time_ms"], len(fill["trade_id"]), fill["trade_id"])


def walk(side, fills):
    """The fills of one cycle among `fills`, which start at its first: every
    one until the position is back at nothing, or through it. Answers them
    with what is held after the last of them, which is below nothing where
    a fill took the position through to the other side, and the fill that
    took the last of it."""
    opens = SIDES[OPENS[side]]
    held, taken = D(0), []
    for fill in sorted(fills, key=trade_order):
        size = size_of(fill["quantity"])
        held += size if fill["side"] == opens else -size
        taken.append(fill)
        if held <= 0:
            return taken, held, fill
    return taken, held, None


def counted(entry, by_trade, opened_ms, last, settle_ms):
    """How a ledger entry counts to a cycle that opened at `opened_ms` and
    whose position `last` took the last of, or `None` where it is not the
    cycle's: `trade` where it says again what a fill of the cycle states,
    `missing` where it names a trade the cycle lacks while the cycle was
    open, `funding`, or `other` for whatever else the venue booked against
    the instrument until a little after the cycle closed, since a charge
    for a close is booked after it. A transfer is no position's.

    The cycle was open until its last fill, as fills are ordered: a trade
    made in that fill's own millisecond and numbered after it is the next
    position's, and no fill the cycle lacks."""
    kind, at = entry["kind"], entry["time_ms"]
    if opened_ms is None or kind == "Transfer" or at < opened_ms:
        return None
    closed_ms = None if last is None else last["time_ms"]
    within = lambda late: closed_ms is None or at <= closed_ms + late
    if kind in ("Fee", "RealizedPnl"):
        trade = entry["trade_id"]
        if trade in by_trade:
            return "trade"
        later = last is not None and trade is not None and (at, len(trade), trade) > trade_order(last)
        return "missing" if within(0) and not later else None
    if kind == "Funding":
        return "funding" if within(0) else None
    return "other" if within(settle_ms) else None


def account_cycle(instrument, side, fills, entries, closed, read, settle_ms):
    """What a cycle made, from its fills and its ledger entries: gross,
    fees, funding and net in the settlement asset, each with its source,
    and why it is not final where it is not. `fills` start at the cycle's
    first; `closed` says whether its position was read to be gone; and
    `read` what of the venue's ledger was read whole, and when."""
    settle, gaps = instrument["settle"], set()
    ordered = sorted(fills, key=trade_order)
    if not ordered:
        gaps.add("no_fills")
    elif ordered[0]["side"] != SIDES[OPENS[side]]:
        gaps.add("does_not_open")
    if read is not None and not read["whole"]:
        gaps.add("history_expired")
    taken, held, last = ([], D(0), None) if gaps & {"no_fills", "does_not_open"} else walk(side, ordered)
    opened_ms = taken[0]["time_ms"] if taken else None
    closed_ms = None if last is None else last["time_ms"]
    if not closed:
        gaps.add("open")
    elif taken and last is None:
        gaps.add("fills_unbalanced")
    by_trade = {fill["trade_id"]: fill for fill in taken}
    mine = [(entry, counted(entry, by_trade, opened_ms, last, settle_ms)) for entry in entries]

    # What the ledger says of the cycle's own trades is the same money as
    # the trades' rows: it is held against them, and never added to them.
    booked = {entry["trade_id"]: entry for entry, how in mine if how == "trade" and entry["kind"] == "RealizedPnl"}
    gross, fees, apart = D(0), D(0), {}
    gross_from, unreported = "Fills", False
    for fill in taken:
        if fill["realized_pnl"] is not None:
            gross += D(fill["realized_pnl"]["amount"])
        elif fill["trade_id"] in booked:
            gross += D(booked[fill["trade_id"]]["amount"]["amount"])
            gross_from = "IncomeRecords"
        else:
            unreported = True
        if fill["fee"]["asset"] == settle:
            fees += D(fill["fee"]["amount"])
        else:
            apart[fill["fee"]["asset"]] = apart.get(fill["fee"]["asset"], D(0)) + D(fill["fee"]["amount"])
    missing = pnl_differs = fee_differs = False
    funding, adjustments = D(0), []
    by_time = sorted(mine, key=lambda one: (one[0]["time_ms"], kind_word(one[0]["kind"]), numbered(one[0]["id"])))
    for entry, how in by_time:
        kind, value, of = entry["kind"], D(entry["amount"]["amount"]), entry["amount"]["asset"]
        if how is None:
            continue
        if how == "missing":
            missing = True
        elif how == "trade":
            fill = by_trade[entry["trade_id"]]
            if kind == "Fee":
                fee_differs = fee_differs or (-value, of) != (D(fill["fee"]["amount"]), fill["fee"]["asset"])
            elif fill["realized_pnl"] is not None:
                stated = fill["realized_pnl"]
                pnl_differs = pnl_differs or (value, of) != (D(stated["amount"]), stated["asset"])
        elif of != settle:
            # Money in another asset is listed apart, as a cost, and is no
            # part of the net.
            apart[of] = apart.get(of, D(0)) - value
        elif how == "funding":
            funding += value
        else:
            # Whatever else the venue booked against the instrument is a
            # charge or a credit, and counts with the fees.
            fees -= value
            adjustments.append(f"{kind_word(kind)} {entry['id']}")
    if unreported:
        gaps.add("pnl_unreported")
    if missing:
        gaps.add("fill_missing")
    if pnl_differs or fee_differs:
        gaps.add("mismatch")
    # The ledger is known where it was read from the cycle's first fill
    # on, and for a cycle that closed until a charge for the close no
    # longer counts, or until the reading itself where that was sooner.
    ledger_known = read is not None and read["whole"] and opened_ms is not None
    ledger_known = ledger_known and read["window"]["start_ms"] <= opened_ms
    ledger_known = ledger_known and (closed_ms is None or read["window"]["end_ms"]
                                     >= min(closed_ms + settle_ms, read["at_ms"]))
    if opened_ms is not None and not ledger_known:
        gaps.add("ledger_unread")
    # Settled is later than the venue may still be writing: a reading in
    # the last millisecond an entry counts in may not hold that entry yet.
    if ledger_known and closed and closed_ms is not None and read["at_ms"] <= closed_ms + settle_ms:
        gaps.add("ledger_unsettled")
    whole = bool(taken) and not gaps & {"history_expired", "fills_unbalanced", "fill_missing"}
    figures = {
        "gross": figure(gross, settle, gross_from) if whole and not unreported and not pnl_differs else None,
        "fees": figure(fees, settle, "Derived" if adjustments else "Fills") if whole and not fee_differs else None,
        "funding": figure(funding, settle, "IncomeRecords") if ledger_known else None,
    }
    known = all(value is not None for value in figures.values())
    pnl = {
        "settle": settle, **figures,
        "net": figure(gross - fees + funding, settle, "Derived") if known else None,
        "other_fees": [{"amount": canon(value), "asset": code} for code, value in sorted(apart.items())
                       if value != 0],
        "status": "Provisional" if gaps else "Final",
    }
    return {
        "pnl": pnl,
        "gaps": [gap for gap in GAPS if gap in gaps],
        "trades": [fill["trade_id"] for fill in taken],
        "closing_trade": None if last is None else last["trade_id"],
        "held": None if not taken else canon(held),
        "adjustments": adjustments,
    }


# Who made a fill of an owned cycle, and why a cycle closed, by the fill
# that took the last of its position.
CLOSE_REASONS = {"exit": "ExitSignal", "protective": "Protective", "stop": "StopLoss",
                 "liquidation": "Liquidation", "adl": "Adl", "operator": "Manual", "entry": "Unknown"}


def places(value, count=8):
    return format(D(value).quantize(D(1).scaleb(-count)), "f")


def trade_row(line, instrument, face, trade_id, order_id, side_word, price_text, amount_text, fee, realized, made,
              fee_asset=None):
    """A row of the account's trades, as its page's example has one. `face`
    is what one contract of an inverse instrument is worth in USD."""
    settle = instrument["settle"]
    row = {"symbol": instrument["symbol"], "id": trade_id, "orderId": order_id, "side": side_word,
           "price": price_text, "qty": amount_text, "realizedPnl": realized, "marginAsset": settle,
           "commission": fee, "commissionAsset": fee_asset or settle, "time": made, "positionSide": "BOTH",
           "buyer": side_word == "BUY", "maker": False}
    if line == "linear":
        row.update({"quoteQty": places(D(price_text) * D(amount_text), 5), "baseQty": "0"})
    else:
        row.update({"pair": instrument["symbol"].split("_")[0], "quoteQty": "0",
                    "baseQty": places(D(amount_text) * face / D(price_text))})
    return row


def stored_fill(line, instrument, face, trade_id, order_id, side_word, price_text, amount_text, fee, realized,
                made, fee_asset=None):
    return read_trade(line, instrument, trade_row(line, instrument, face, trade_id, order_id, side_word,
                                                  price_text, amount_text, fee, realized, made, fee_asset))


def stored_entry(line, instrument, kind, value, booked, number, trade="", code=None):
    return read_income(line, instrument, income(line, instrument, kind, value, booked, number, trade, code),
                       (0, 10 ** 15))


def ACCOUNTING_CASES():
    """One cycle each: its fills and its ledger entries, and what it made."""
    cases = []
    t0 = 1_792_454_405_000

    def case(name, instrument, side, fills, entries, closed, read, **more):
        cases.append({"name": name, "instrument": instrument, "side": side, "fills": fills, "ledger": entries,
                      "closed": closed, "read": read, "settle_ms": LEDGER_SETTLE_MS, **more})

    def read_at(at_ms, start=t0 - HISTORY_OVERLAP_MS, whole=True):
        return {"window": window(start, at_ms), "at_ms": at_ms, "whole": whole}

    # The automation PRD's p.10 close: 4.38 SOL bought at 234.23 and sold at
    # 250.00, a taker fee of 0.05 % on each leg, and two funding payments.
    sol = lambda *row, **more: stored_fill("linear", SOL, None, *row, **more)
    led = lambda *row, **more: stored_entry("linear", SOL, *row, **more)
    entry = sol(7001, 9001, "BUY", "234.2300", "4.38", "0.51296370", "0", t0)
    exit_ = sol(7002, 9002, "SELL", "250.0000", "4.38", "0.54750000", "69.07260000", t0 + 20 * HOUR)
    paid = [led("FUNDING_FEE", "-0.10259274", t0 + 4 * HOUR, 501), led("FUNDING_FEE", "0.05129637", t0 + 12 * HOUR, 502)]
    booked = [led("COMMISSION", "-0.51296370", t0, 601, trade="7001"),
              led("COMMISSION", "-0.54750000", t0 + 20 * HOUR, 602, trade="7002"),
              led("REALIZED_PNL", "69.07260000", t0 + 20 * HOUR, 602, trade="7002")]
    # A ledger has settled on a reading later than a minute after the
    # close: the first millisecond that is, and the one before it.
    settles = t0 + 20 * HOUR + LEDGER_SETTLE_MS
    after = settles + 1
    case("linear-long-closed-at-a-profit", SOL, "Long", [entry, exit_], paid + booked, True, read_at(after))
    # The same money is in the trades' rows and in the ledger: it counts once.
    case("linear-long-whose-ledger-lists-no-trade", SOL, "Long", [entry, exit_], paid, True, read_at(after))
    case("linear-long-read-before-its-ledger-settled", SOL, "Long", [entry, exit_], paid + booked, True,
         read_at(settles - 1))
    case("linear-long-read-in-the-millisecond-its-ledger-settles", SOL, "Long", [entry, exit_], paid + booked,
         True, read_at(settles))
    case("linear-long-whose-ledger-was-not-read", SOL, "Long", [entry, exit_], [], True, None)
    case("linear-long-whose-ledger-was-read-from-after-its-opening", SOL, "Long", [entry, exit_], paid, True,
         read_at(after, start=t0 + 1))
    case("linear-long-whose-ledger-was-read-short-of-its-close", SOL, "Long", [entry, exit_], paid, True,
         {"window": window(t0 - 1, t0 + 19 * HOUR), "at_ms": after, "whole": True})
    # A charge for the close counts until a minute after it: a ledger read
    # to the close alone, on a reading later than that, is not read whole.
    case("linear-long-whose-ledger-was-read-to-its-close-and-no-further", SOL, "Long", [entry, exit_], paid,
         True, {"window": window(t0 - 1, t0 + 20 * HOUR), "at_ms": after, "whole": True})
    case("linear-long-past-what-the-venue-keeps", SOL, "Long", [entry, exit_], paid, True,
         read_at(after, whole=False))
    case("linear-long-still-held", SOL, "Long", [entry], paid[:1], False, read_at(t0 + 5 * HOUR))
    # The PRD's stop-loss close, at 200.00.
    stopped = sol(7003, 9003, "SELL", "200.0000", "4.38", "0.43800000", "-149.92740000", t0 + 6 * HOUR)
    case("linear-long-stopped-out", SOL, "Long", [entry, stopped], paid[:1], True,
         read_at(t0 + 6 * HOUR + LEDGER_SETTLE_MS + 1))
    # Added to and reduced by hand: every fill of the position is the cycle's.
    added = sol(7004, 9004, "BUY", "240.0000", "1.00", "0.12000000", "0", t0 + HOUR)
    reduced = sol(7005, 9005, "SELL", "245.0000", "2.38", "0.29155000", "23.08921933", t0 + 2 * HOUR)
    rest = sol(7006, 9006, "SELL", "250.0000", "3.00", "0.37500000", "44.10381300", t0 + 20 * HOUR)
    case("linear-long-added-to-and-reduced-by-hand", SOL, "Long", [entry, added, reduced, rest], paid, True,
         read_at(after))
    case("linear-long-reduced-and-still-held", SOL, "Long", [entry, added, reduced], paid[:1], False,
         read_at(t0 + 5 * HOUR))
    # A sale through flat: the fill that takes the last of it is the cycle's
    # last, and what came after it is none of the cycle's.
    through = sol(7007, 9007, "SELL", "250.0000", "6.00", "0.75000000", "69.07260000", t0 + 20 * HOUR)
    later = sol(7008, 9008, "BUY", "251.0000", "1.62", "0.20331000", "-1.62000000", t0 + 21 * HOUR)
    case("linear-long-sold-through-flat", SOL, "Long", [entry, through, later],
         paid + [led("FUNDING_FEE", "0.01000000", t0 + 20 * HOUR + 1, 503)], True, read_at(t0 + 22 * HOUR))
    # A commission taken in BNB is kept apart, and is no part of the net.
    in_bnb = sol(7001, 9001, "BUY", "234.2300", "4.38", "0.00081200", "0", t0, fee_asset="BNB")
    case("linear-long-with-a-fee-in-another-asset", SOL, "Long", [in_bnb, exit_], paid, True, read_at(after))
    # A liquidation: Binance's clearance fee is a charge of the cycle's.
    taken = sol(7009, 9009, "SELL", "190.0000", "4.38", "0.41610000", "-193.72740000", t0 + 6 * HOUR)
    clear = led("INSURANCE_CLEAR", "-8.32200000", t0 + 6 * HOUR + 40, 701)
    case("linear-long-liquidated", SOL, "Long", [entry, taken], paid[:1] + [clear], True,
         read_at(t0 + 6 * HOUR + LEDGER_SETTLE_MS + 1))
    # What the ledger and the trades disagree on is not taken from either.
    off = led("REALIZED_PNL", "69.07260001", t0 + 20 * HOUR, 602, trade="7002")
    case("linear-long-whose-ledger-states-another-pnl", SOL, "Long", [entry, exit_], paid + [off], True,
         read_at(after))
    off = led("COMMISSION", "-0.54750001", t0 + 20 * HOUR, 602, trade="7002")
    case("linear-long-whose-ledger-states-another-fee", SOL, "Long", [entry, exit_], paid + [off], True,
         read_at(after))
    # The ledger books a trade the fills do not show: a fill is missing.
    unseen = led("COMMISSION", "-0.10000000", t0 + 3 * HOUR, 603, trade="7999")
    case("linear-long-whose-ledger-books-a-trade-the-fills-lack", SOL, "Long", [entry, exit_], paid + [unseen],
         True, read_at(after))
    # The next position opens in the millisecond this one closed, by a
    # trade numbered after the close: its commission is not this cycle's
    # to miss. A trade of that millisecond numbered before the close is.
    reopened = sol(7010, 9010, "BUY", "250.0000", "1.00", "0.12500000", "0", t0 + 20 * HOUR)
    next_fee = led("COMMISSION", "-0.12500000", t0 + 20 * HOUR, 604, trade="7010")
    case("linear-long-closed-in-the-millisecond-the-next-position-opened", SOL, "Long",
         [entry, exit_, reopened], paid + booked + [next_fee], True, read_at(after))
    before = led("COMMISSION", "-0.10000000", t0 + 20 * HOUR, 605, trade="6999")
    case("linear-long-whose-ledger-books-a-trade-before-its-close-in-the-same-millisecond", SOL, "Long",
         [entry, exit_], paid + [before], True, read_at(after))
    # Read to be gone, and the fills do not say how.
    case("linear-long-gone-and-its-closing-fill-not-read", SOL, "Long", [entry], paid[:1], True, read_at(after))
    case("linear-long-without-a-fill", SOL, "Long", [], [], True, read_at(after))
    case("linear-long-whose-fills-start-with-a-sale", SOL, "Long", [exit_], [], True, read_at(after))
    # A trade's PnL the fill does not state is the ledger's entry of it.
    unstated = {**exit_, "realized_pnl": None}
    case("linear-long-whose-fill-states-no-pnl-and-the-ledger-does", SOL, "Long", [entry, unstated],
         paid + booked, True, read_at(after))
    case("linear-long-whose-fill-states-no-pnl-and-nothing-does", SOL, "Long", [entry, unstated], paid, True,
         read_at(after))
    # A transfer is no part of what a position made.
    moved = led("TRANSFER", "-100.00000000", t0 + HOUR, 801)
    case("linear-long-beside-a-transfer", SOL, "Long", [entry, exit_], paid + [moved], True, read_at(after))

    # A linear SHORT that receives funding.
    btc = lambda *row: stored_fill("linear", BTC, None, *row)
    sold = btc(7101, 9101, "SELL", "84123.40", "0.039", "1.64040630", "0", t0)
    bought = btc(7102, 9102, "BUY", "86647.20", "0.039", "1.68962040", "-98.42820000", t0 + 9 * HOUR)
    received = [stored_entry("linear", BTC, "FUNDING_FEE", "0.32808126", t0 + 8 * HOUR, 511)]
    case("linear-short-stopped-out", BTC, "Short", [sold, bought], received, True,
         read_at(t0 + 9 * HOUR + LEDGER_SETTLE_MS + 1))

    # COIN-M: contracts, and money in the coin.
    coin = lambda *row: stored_fill("inverse", BTC_COIN, D(100), *row)
    cled = lambda *row, **more: stored_entry("inverse", BTC_COIN, *row, **more)
    long_in = coin(7201, 9201, "BUY", "84123.4", "135", "0.00008024", "0", t0)
    long_out = coin(7202, 9202, "SELL", "86647.2", "135", "0.00007790", "0.00467421", t0 + 20 * HOUR)
    coin_paid = [cled("FUNDING_FEE", "-0.00001605", t0 + 8 * HOUR, 521),
                 cled("FUNDING_FEE", "0.00001590", t0 + 16 * HOUR, 522)]
    case("inverse-long-closed-at-a-profit", BTC_COIN, "Long", [long_in, long_out], coin_paid, True, read_at(after))
    short_in = coin(7203, 9203, "SELL", "84123.4", "135", "0.00008024", "0", t0)
    short_out = coin(7204, 9204, "BUY", "86647.2", "135", "0.00007790", "-0.00467421", t0 + 6 * HOUR)
    case("inverse-short-stopped-out", BTC_COIN, "Short", [short_in, short_out], [], True,
         read_at(t0 + 6 * HOUR + LEDGER_SETTLE_MS + 1))
    case("inverse-short-still-held", BTC_COIN, "Short", [short_in], coin_paid[:1], False, read_at(t0 + 9 * HOUR))
    return cases


def run_accounting(case):
    made = account_cycle(case["instrument"], case["side"], case["fills"], case["ledger"], case["closed"],
                         case["read"], case["settle_ms"])
    return {**case, "expected": made}


# --- One position's life: the exchange ------------------------------------

# 2026-10-20T00:00:05Z, when every scenario's position was opened.
SCENARIO_MS = 1_792_454_405_000

# The account every scenario's profile was created for, as the policy cases
# name it: the one its key opens, and the one COIN-M's events are of.
SCENARIO_ACCOUNT = "9001234"

RECORDED = "spikes/futures-contract/account-2026-12-28.json"

# The contract each line's scenarios trade: what one contract is worth in
# USD on COIN-M, its prices as its market wrote them, the stop a position of
# either side is given, and what the wallet held at first.
MARKETS = {
    "linear": {"instrument": SOL, "face": None, "entry": "234.2300", "size": "4.38", "price_places": 4,
               "size_places": 2, "wallet": "15000.00000000",
               "stop": {"Long": "200.0000", "Short": "268.0000"}, "up": "250.0000", "down": "220.0000"},
    "inverse": {"instrument": BTC_COIN, "face": D(100), "entry": "84123.4", "size": "135", "price_places": 1,
                "size_places": 0, "wallet": "0.50000000",
                "stop": {"Long": "81599.6", "Short": "86647.2"}, "up": "85500.0", "down": "82800.0"},
}

TAKER = D("0.0005")
NO_SUCH_ORDER = {"code": -2013, "msg": "Order does not exist."}


def listing_of(line, recorded):
    """What the line's listing answers for its scenarios' contract: the row
    the demo's host gave, and for SOLUSDT, which that recording does not
    hold, the row of BTCUSDT with SOLUSDT's own name and rules."""
    if line == "inverse":
        return {"symbols": [recorded["listings"]["inverse demo"]["rows"]["BTCUSD_PERP"]]}
    row = copy.deepcopy(recorded["listings"]["linear demo"]["rows"]["BTCUSDT"])
    row.update({"symbol": "SOLUSDT", "pair": "SOLUSDT", "baseAsset": "SOL", "pricePrecision": 4,
                "quantityPrecision": 2})
    rules = {"PRICE_FILTER": {"tickSize": "0.0100", "minPrice": "0.4200", "maxPrice": "6857"},
             "LOT_SIZE": {"stepSize": "0.01", "minQty": "0.01", "maxQty": "1000000"},
             "MARKET_LOT_SIZE": {"stepSize": "0.01", "minQty": "0.01", "maxQty": "80000"},
             "MIN_NOTIONAL": {"notional": "5"}}
    for rule in row["filters"]:
        rule.update(rules.get(rule["filterType"], {}))
    return {"symbols": [row]}


def order_row(line, instrument, order_id, client_id, side_word, asked, filled, status, average, reduce_only,
              created, updated, kind="MARKET"):
    """An order as a query reports it."""
    body = {"avgPrice": average, "clientOrderId": client_id, "executedQty": filled, "orderId": order_id,
            "origQty": asked, "origType": kind, "price": "0", "reduceOnly": reduce_only, "side": side_word,
            "positionSide": "BOTH", "status": status, "stopPrice": "0", "closePosition": False,
            "symbol": instrument["symbol"], "time": created, "timeInForce": "GTC", "type": kind,
            "updateTime": updated, "workingType": "CONTRACT_PRICE", "priceProtect": False, "priceMatch": "NONE",
            "selfTradePreventionMode": "EXPIRE_MAKER"}
    if line == "linear":
        body.update({"cumQuote": places(D(filled) * D(average), 5), "goodTillDate": 0})
    else:
        body.update({"cumBase": "0", "pair": instrument["symbol"].split("_")[0]})
    return body


def algo_row(instrument, held):
    """A conditional order as a query reports it."""
    row = {"algoId": held["id"], "clientAlgoId": held["client_id"], "algoType": "CONDITIONAL",
           "orderType": "STOP_MARKET", "symbol": instrument["symbol"], "side": held["side"], "positionSide": "BOTH",
           "timeInForce": "GTE_GTC", "quantity": "0", "algoStatus": held["status"],
           "actualOrderId": held["became"], "actualPrice": "0.00000", "triggerPrice": held["trigger"], "price": "0",
           "icebergQuantity": None, "tpOrderType": "", "selfTradePreventionMode": "EXPIRE_MAKER",
           "workingType": held["working"], "priceMatch": "NONE", "closePosition": True, "priceProtect": False,
           "reduceOnly": False, "createTime": held["created"], "updateTime": held["updated"],
           "triggerTime": held["triggered_at"], "goodTillDate": 0}
    if held["became"]:
        row.update({"actualType": "MARKET", "actualQty": "0"})
    return row


class Exchange:
    """One account of a line in one-way mode: the position it holds of one
    instrument, its orders and conditional orders, its trades, its income
    records and its wallet, and the events it pushes of each while a stream
    of the account is connected."""

    def __init__(self, line, lag_ms=2_000):
        market = MARKETS[line]
        self.line, self.instrument, self.face = line, market["instrument"], market["face"]
        self.price_places, self.size_places = market["price_places"], market["size_places"]
        self.mark = market["entry"]
        self.held, self.entry = D(0), None
        self.wallet = D(market["wallet"])
        self.orders, self.algos, self.trades, self.forced, self.income = {}, [], [], [], []
        self.order_id, self.trade_id, self.algo_id, self.tran_id = 8389765519, 698759, 2146759, 9689322391
        # How long after a trade, or a funding time, its income is listed.
        self.lag_ms = lag_ms
        # Whether a stream of the account is connected, and what it was
        # pushed since it was last read.
        self.connected, self.pushed = False, []
        # A snapshot of the position that the next read of it is answered
        # with, in the place of how it stands.
        self.stale = None
        # Each stop as it was placed, by its client ID, and whether the next
        # lookup of one, or the next listing of the open ones, answers it
        # so, whatever became of it since.
        self.placed, self.stale_stop, self.stale_stops = {}, False, False

    def lag_stop(self):
        """The next lookup of a stop answers it as it was placed."""
        self.stale_stop = True

    def lag_stops(self):
        """The next listing of the open stops answers each as it was
        placed, one that has ended since among them."""
        self.stale_stops = True

    def lag(self):
        """The next snapshot of the position is as it stands now, whatever
        happens before it is read."""
        self.stale = copy.deepcopy(self.rows())

    def size(self, value):
        return places(value, self.size_places)

    def price(self, value):
        return places(value, self.price_places)

    def push(self, frame):
        if self.connected:
            if frame.get("e") in NAME_THE_ACCOUNT and "i" in frame:
                frame = {**frame, "i": SCENARIO_ACCOUNT}
            self.pushed.append(frame_text(frame))

    def booked(self, kind, value, at_ms, trade=""):
        self.tran_id += 1
        row = income(self.line, self.instrument, kind, places(value), at_ms, self.tran_id, trade)
        self.income.append({"row": row, "listed_ms": at_ms + self.lag_ms})
        self.wallet += D(places(value))

    def position_frame(self, reason, at_ms, change="0", funded=False):
        """The account as it stands, as an event states it."""
        code = self.instrument["settle"]
        held = [(self.instrument["symbol"], self.size(self.held), self.entry if self.held != 0 else self.price(0),
                 "0", "cross")]
        return account_frame(self.line, reason, [(code, places(self.wallet), change)],
                             None if funded else held, at=at_ms,
                             symbol=self.instrument["symbol"] if funded else None)

    def fill(self, order_id, client_id, side_word, size, price, at_ms, asked=None, reduce_only=False,
             execution="TRADE"):
        """One trade of an order: the position moves, what it closes is
        realized in the settlement asset, and its fee and its PnL are booked."""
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
        before = self.held
        self.held += size if buying else -size
        if self.held != 0 and (self.held > 0) != (before > 0) and before != 0:
            # Through to the other side: what is left was opened by this
            # fill, at its price.
            self.entry = price
        worth = size * D(price) if self.line == "linear" else size * self.face / D(price)
        fee = places(worth * TAKER)
        self.trade_id += 1
        row = trade_row(self.line, self.instrument, self.face, self.trade_id, order_id, side_word, price,
                        self.size(size), fee, places(realized) if closing else "0", at_ms)
        self.trades.append(row)
        asked = self.size(size) if asked is None else asked
        known = self.orders.get(client_id)
        done = self.size(size + (D(known["executedQty"]) if known else D(0)))
        status = "FILLED" if D(done) >= D(asked) else "PARTIALLY_FILLED"
        self.orders[client_id] = order_row(self.line, self.instrument, order_id, client_id, side_word, asked, done,
                                           status, price, reduce_only, known["time"] if known else at_ms, at_ms)
        self.booked("COMMISSION", -D(fee), at_ms, trade=str(self.trade_id))
        if closing:
            self.booked("REALIZED_PNL", realized, at_ms, trade=str(self.trade_id))
        self.push(fill_frame(self.line, self.instrument, order_id, client_id, side_word, asked, self.trade_id,
                             self.size(size), price, fee, row["realizedPnl"], at_ms, done=done, status=status,
                             execution=execution, reduce_only=reduce_only))
        self.push(self.position_frame("ORDER", at_ms))
        if self.held == 0:
            # Binance's system ends a close-all as its position closes.
            for held in self.algos:
                if held["status"] == "NEW":
                    held["status"], held["updated"] = "EXPIRED", at_ms
                    self.push(self.algo_frame(held, at_ms))
        return row

    def order(self, client_id, side_word, size, price, at_ms, reduce_only=False, parts=1):
        """A market order filled whole, in `parts` trades. Answers its ID."""
        self.order_id += 1
        each = (D(size) / parts).quantize(D(1).scaleb(-self.size_places), rounding=decimal.ROUND_DOWN)
        for part_number in range(parts):
            part_size = each if part_number < parts - 1 else D(size) - each * (parts - 1)
            self.fill(self.order_id, client_id, side_word, part_size, price, at_ms + part_number,
                      asked=self.size(size), reduce_only=reduce_only)
        return self.order_id

    def fund(self, rate, at_ms):
        """Funding is settled: a LONG pays where the rate is above zero."""
        if self.held == 0:
            return
        worth = abs(self.held) * D(self.mark) if self.line == "linear" else abs(self.held) * self.face / D(self.mark)
        paid = -worth * D(rate) * (1 if self.held > 0 else -1)
        self.booked("FUNDING_FEE", paid, at_ms)
        self.push(self.position_frame("FUNDING_FEE", at_ms, change=places(paid), funded=True))

    def algo_frame(self, held, at_ms, reason=""):
        return algo_frame(self.instrument, held["id"], held["client_id"], held["side"], held["status"],
                          held["trigger"], at=at_ms, became=held["became"], working=held["working"], reason=reason)

    def place_stop(self, client_id, trigger, at_ms, working="MARK_PRICE"):
        self.algo_id += 1
        held = {"id": self.algo_id, "client_id": client_id, "side": "SELL" if self.held > 0 else "BUY",
                "trigger": trigger, "working": working, "status": "NEW", "became": "", "created": at_ms,
                "updated": at_ms, "triggered_at": 0}
        self.algos.append(held)
        self.placed[client_id] = copy.deepcopy(held)
        self.push(self.algo_frame(held, at_ms))
        return held

    def waiting(self):
        return [held for held in self.algos if held["status"] == "NEW"]

    def trigger(self, at_ms, rejects=None, fills=True, works=False):
        """The mark price reaches the stop that waits: it becomes a market
        order for all that is held, which trades or does not, or Binance
        refuses it. Where the order `works`, it has not traded yet, and
        `traded` has it trade."""
        held = self.waiting()[0]
        self.mark = held["trigger"]
        held["updated"] = held["triggered_at"] = at_ms
        if rejects is not None:
            held["status"] = "REJECTED"
            self.push(self.algo_frame(held, at_ms, reason=rejects))
            return held
        self.order_id += 1
        held["status"], held["became"] = "TRIGGERED", str(self.order_id)
        self.push(self.algo_frame(held, at_ms))
        if works:
            client_id = f"algo_{held['id']}"
            self.orders[client_id] = order_row(self.line, self.instrument, self.order_id, client_id, held["side"],
                                               self.size(abs(self.held)), self.size(0), "NEW", self.price(0),
                                               True, at_ms + 3, at_ms + 3)
            self.push(order_frame(self.line, self.instrument, self.order_id, client_id, held["side"],
                                  self.size(abs(self.held)), at=at_ms + 3, reduce_only=True))
            return held
        if fills:
            self.fill(self.order_id, f"algo_{held['id']}", held["side"], abs(self.held), held["trigger"],
                      at_ms + 3, reduce_only=True)
        else:
            # The order it became ends in the matching engine with nothing
            # traded: the algo order is finished all the same.
            client_id = f"algo_{held['id']}"
            self.orders[client_id] = order_row(self.line, self.instrument, self.order_id, client_id, held["side"],
                                               self.size(abs(self.held)), self.size(0), "EXPIRED", self.price(0),
                                               True, at_ms + 3, at_ms + 3)
            self.push(order_frame(self.line, self.instrument, self.order_id, client_id, held["side"],
                                  self.size(abs(self.held)), status="EXPIRED", execution="EXPIRED", at=at_ms + 3,
                                  reduce_only=True))
        held["status"], held["updated"] = "FINISHED", at_ms + 4
        self.push(self.algo_frame(held, at_ms + 4))
        return held

    def traded(self, at_ms):
        """The order a triggered stop became trades all that is held, and
        the stop is finished."""
        held = next(held for held in self.algos if held["status"] == "TRIGGERED")
        self.fill(int(held["became"]), f"algo_{held['id']}", held["side"], abs(self.held), held["trigger"], at_ms,
                  reduce_only=True)
        held["status"], held["updated"] = "FINISHED", at_ms + 1
        self.push(self.algo_frame(held, at_ms + 1))

    def cancel_stop(self, at_ms):
        held = self.waiting()[0]
        held["status"], held["updated"] = "CANCELED", at_ms
        self.push(self.algo_frame(held, at_ms))

    def taken(self, client_id, price, at_ms, clearance=None):
        """An order Binance places itself, to liquidate or to deleverage
        all that is held."""
        side_word, size = ("SELL" if self.held > 0 else "BUY"), abs(self.held)
        self.order_id += 1
        self.mark = price
        self.fill(self.order_id, client_id, side_word, size, price, at_ms, reduce_only=True, execution="CALCULATED")
        row = self.orders[client_id]
        self.forced.append({**row, "time": at_ms, "updateTime": at_ms + 43, "type": "LIMIT", "origType": "LIMIT",
                            "timeInForce": "IOC"})
        if clearance is not None:
            self.booked("INSURANCE_CLEAR", -D(clearance), at_ms + 40)
        return self.order_id

    def rows(self):
        held = self.size(self.held)
        if self.line == "linear":
            if self.held == 0:
                return []
            notional = self.held * D(self.mark)
            return [{"symbol": self.instrument["symbol"], "positionSide": "BOTH", "positionAmt": held,
                     "entryPrice": self.entry, "breakEvenPrice": self.entry, "markPrice": places(self.mark),
                     "unRealizedProfit": places(self.held * (D(self.mark) - D(self.entry))),
                     "liquidationPrice": "0", "isolatedMargin": "0", "notional": places(notional),
                     "marginAsset": self.instrument["settle"], "isolatedWallet": "0",
                     "initialMargin": places(abs(notional) / 5), "maintMargin": places(abs(notional) * D("0.004")),
                     "positionInitialMargin": places(abs(notional) / 5), "openOrderInitialMargin": "0", "adl": 2,
                     "bidNotional": "0", "askNotional": "0", "updateTime": 1720736417660}]
        flat = self.held == 0
        unrealized = D(0) if flat else self.held * self.face * (1 / D(self.entry) - 1 / D(self.mark))
        return [{"symbol": self.instrument["symbol"], "positionAmt": held,
                 "entryPrice": "0.0" if flat else self.entry, "breakEvenPrice": "0.0" if flat else self.entry,
                 "markPrice": places(self.mark), "unRealizedProfit": places(unrealized), "liquidationPrice": "0",
                 "leverage": "20", "maxQty": "50", "marginType": "cross", "isolatedMargin": "0.00000000",
                 "isAutoAddMargin": "false", "positionSide": "BOTH", "updateTime": 0}]

    def answer(self, role, params, at_ms):
        """What the exchange answers one read with."""
        named = dict(params)
        between = lambda made: named["startTime"] <= made <= named["endTime"]
        if role == "positions":
            if self.stale is not None:
                # A snapshot from before what happened last, once.
                rows, self.stale = self.stale, None
                return 200, rows
            return 200, self.rows()
        if role == "symbol_config":
            return 200, [{"symbol": self.instrument["symbol"], "marginType": "CROSSED", "isAutoAddMargin": False,
                          "leverage": 5, "maxNotionalValue": "1000000"}]
        if role == "account":
            return 200, {"positions": [], "assets": [], "canTrade": True}
        if role == "open_orders":
            return 200, [row for row in self.orders.values() if row["status"] in ("NEW", "PARTIALLY_FILLED")]
        if role == "open_stops":
            if self.stale_stops:
                self.stale_stops = False
                return 200, [algo_row(self.instrument, held) for held in self.placed.values()]
            return 200, [algo_row(self.instrument, held) for held in self.waiting()]
        if role == "order":
            found = self.orders.get(named["origClientOrderId"])
            return (200, found) if found else (400, NO_SUCH_ORDER)
        if role == "stop":
            found = [held for held in self.algos if held["client_id"] == named["clientAlgoId"]]
            if found and self.stale_stop:
                self.stale_stop = False
                return 200, algo_row(self.instrument, self.placed[named["clientAlgoId"]])
            return (200, algo_row(self.instrument, found[-1])) if found else (400, NO_SUCH_ORDER)
        if role == "trades":
            return 200, [row for row in self.trades if between(row["time"])]
        if role == "forced_orders":
            return 200, [row for row in self.forced if between(row["time"])]
        if role == "income":
            return 200, [booked["row"] for booked in self.income
                         if between(booked["row"]["time"]) and booked["listed_ms"] <= at_ms]
        raise AssertionError(f"the exchange is asked no {role}")


class Wire:
    """A scenario step's venue: the exchange behind it, what the step asked
    of it, in order, and the reads it fails where the step says so."""

    def __init__(self, exchange, errors, at_ms, fails=None):
        self.line, self.exchange, self.errors = exchange.line, exchange, errors
        self.at_ms = at_ms
        # A role, and the answers its sends are given first.
        self.fails = dict(fails or {})
        self.asked = []

    def clock(self):
        return self.at_ms

    def send(self, role, params):
        at = REQUESTS[self.line][role]
        failing = self.fails.get(role)
        if failing:
            status, body = failing.pop(0)
        else:
            status, body = self.exchange.answer(role, params, self.at_ms)
        self.asked.append({"host": "rest", "method": at["method"], "path": "/" + at["path"],
                           "query": encoded(params), "signed": at["signed"],
                           "keyed": role in ("listen_key", "keep_listen_key"), "status": status, "answer": body})
        if status == 200:
            return body
        raise Refusal(kind_of(self.errors, self.line, status, body))

    def ask(self, role, params):
        for sends in range(1, MAX_SENDS + 1):
            try:
                return self.send(role, params)
            except Refusal as refusal:
                if refusal.kind not in ("unavailable", "outcome_unknown") or sends == MAX_SENDS:
                    raise


# --- One position's life: what is read back, and what the store holds ------

def held_now(line, instrument, rows):
    """What the account holds of `instrument`: its side and its size, or
    `None` where it is flat."""
    if not isinstance(rows, list):
        raise Unreadable("no list of positions")
    for row in rows:
        if text(row, "symbol") != instrument["symbol"]:
            continue
        one_way(text(row, "positionSide"))
        signed_amount = amount(row.get("positionAmt"))
        if D(signed_amount) == 0:
            return None
        return {"side": "Short" if D(signed_amount) < 0 else "Long",
                "size": quantity(line, format(abs(D(signed_amount)), "f"))}
    if line == "inverse":
        raise Refusal("unknown_symbol")
    return None


def position_of(wire, instrument):
    """A position as it is read: its row, and then what its line says the
    leverage and the margin with."""
    line, symbol = wire.line, instrument["symbol"]
    if line == "linear":
        held = held_now(line, instrument, wire.ask("positions", [("symbol", symbol)]))
        wire.ask("symbol_config", [("symbol", symbol)])
    else:
        held = held_now(line, instrument, wire.ask("positions", [("marginAsset", instrument["settle"])]))
        wire.ask("account", [])
    return held


def covers(stop, held, recorded=None):
    """Why a stop read back does not cover what is held, or `None` where it
    does: QuantForge's own has to be as it was recorded as well."""
    if held is None:
        return "flat"
    if stop["position_side"] != held["side"]:
        return "wrong_side"
    if stop["status"] != "Active":
        return "not_active"
    if stop["scope"] != "WholePosition" and size_of(stop["scope"]["Quantity"]) < size_of(held["size"]):
        return "too_small"
    if stop["basis"] is None:
        return "basis_unreported"
    if recorded is not None:
        same = (stop["trigger_price"] == recorded["trigger_price"] and stop["basis"] == "Mark"
                and recorded["basis"] == "Mark" and stop["price_protection"] == recorded["price_protection"])
        if not same:
            return "not_as_recorded"
    return None


def stop_ended(stop):
    """Whether a stop's report is the last it has."""
    return stop["status"] not in ("Active", "Triggered")


class Store:
    """What the execution store holds of one position: its cycle, the
    orders recorded for the cycle's operations, its fills and its ledger
    entries, each as the store keeps it. An entry's and a close's order are
    settled by their executor, which records their fills with them; a stop's
    is its protector's, and what became of it since is read back."""

    def __init__(self, line, instrument, side, opened_at_ms):
        self.line, self.instrument = line, instrument
        self.cycle = {"id": 1, "side": side, "protection": "ProtectionPending", "recorded_stop": None,
                      "close_reason": None, "pnl": None, "opened_at_ms": opened_at_ms, "closed_at_ms": None}
        # By client order ID, in the order they were recorded.
        self.orders = collections.OrderedDict()
        self.fills = collections.OrderedDict()
        self.ledger = collections.OrderedDict()
        self.operations = 0

    def record_order(self, kind, client_id, recorded_at_ms, signal=None):
        self.operations += 1
        self.orders[client_id] = {"operation": self.operations, "kind": kind, "signal": signal,
                                  "recorded_at_ms": recorded_at_ms, "venue_order_id": None, "evidence": None}
        return self.operations

    def settle(self, client_id, order, trades):
        """An executor's own record of what its order came to."""
        held = self.orders[client_id]
        held["evidence"], held["venue_order_id"] = order, order["venue_order_id"]
        for fill in trades:
            self.fills[fill["trade_id"]] = {"fill": fill, "operation": held["operation"]}

    def operation_of(self, fill):
        """The operation whose order a fill is of, by the venue's own ID for
        that order; and who made the fill."""
        if fill["origin"] == "Liquidation":
            return None, "liquidation"
        if fill["origin"] == "Adl":
            return None, "adl"
        for order in self.orders.values():
            evidence = order["evidence"]
            if order["kind"] == "stop":
                if evidence is not None and evidence["triggered_order"] == fill["venue_order_id"]:
                    return order["operation"], "stop"
            elif order["venue_order_id"] == fill["venue_order_id"]:
                role = "entry" if order["kind"] == "entry" else "exit" if order["signal"] else "protective"
                return order["operation"], role
        return None, "operator"

    def cycle_fills(self):
        """The cycle's fills, oldest first."""
        return sorted((held["fill"] for held in self.fills.values()), key=trade_order)

    def holds(self):
        """What a scenario's step says the store holds."""
        orders = {}
        for client_id, order in self.orders.items():
            evidence = order["evidence"]
            orders[client_id] = {
                "operation": order["operation"],
                "status": None if evidence is None else evidence["status"],
                "triggered_order": None if evidence is None else evidence.get("triggered_order"),
            }
        return {
            "cycle": {key: self.cycle[key] for key in ("protection", "close_reason", "closed_at_ms", "pnl")},
            "orders": orders,
            "fills": [{"trade_id": trade, "operation": held["operation"], "origin": held["fill"]["origin"]}
                      for trade, held in self.fills.items()],
            "ledger": [{"kind": kind, "id": number} for kind, number in self.ledger],
        }


def current(known, stop):
    """Whether a stop read back is as new as what the store holds of it:
    it is not where the store's own is later, or is the stop's last."""
    if known is None:
        return True
    if known["updated_at_ms"] > stop["updated_at_ms"]:
        return False
    return not (stop_ended(known) and not stop_ended(stop))


def newer(known, stop):
    """Whether a stop read back says more than the store holds of it."""
    return known != stop and current(known, stop)


def signed(side, held):
    """What an account holds, counted in a cycle's own direction: above
    nothing on its side, below on the other."""
    if held is None:
        return D(0)
    return size_of(held["size"]) if held["side"] == side else -size_of(held["size"])


def history_of(store, now_ms):
    """The days of the venue's history a cycle is read over: from a little
    before it opened until now, or from as far back as the venue keeps."""
    stored = store.cycle_fills()
    if not stored:
        raise AssertionError("a cycle is opened by its entry's first fill, which the store holds")
    start, whole = min(store.cycle["opened_at_ms"], stored[0]["time_ms"]) - HISTORY_OVERLAP_MS, True
    # A read stays a little inside what the venue keeps: its clock and the
    # reader's are two.
    kept_from = now_ms - HISTORY_KEPT_MS + HISTORY_OVERLAP_MS
    if start < kept_from:
        start, whole = min(kept_from, now_ms), False
    return stored, window(start, now_ms), whole


def book(store, booked, taken, last, settle_ms):
    """Records the ledger entries that count to the cycle and that the
    store lacks, and answers how many."""
    by_trade = {fill["trade_id"]: fill for fill in taken}
    opened_ms = taken[0]["time_ms"]
    fresh = 0
    for entry in booked:
        key = (kind_word(entry["kind"]), entry["id"])
        if counted(entry, by_trade, opened_ms, last, settle_ms) is not None and key not in store.ledger:
            store.ledger[key] = entry
            fresh += 1
    return fresh


def reconcile(store, wire, settle_ms=LEDGER_SETTLE_MS):
    """Reads one position back, and records what the venue holds of it. It
    sends and cancels nothing, and writes only once it has read all it
    asks for.

    It reads the position, the ordinary orders that are open and, apart
    from them, the conditional orders that are open. Where the store holds
    no open cycle on the position, that is all: the account holds nothing
    there, or what it holds is no cycle's.

    Of an open cycle it then reads what became of each stop of the cycle's
    that is not among the open ones, and the account's trades, the orders
    the venue placed itself and its ledger since a little before the cycle
    opened. The cycle moves only where the snapshot and the trades agree:
    it closes where its fills bring it to nothing and the account holds
    what they leave, by the fill that took the last of it."""
    line, instrument, cycle = store.line, store.instrument, store.cycle
    now_ms, side = wire.clock(), cycle["side"]
    recorded = {"orders": 0, "fills": 0, "ledger": 0}
    differences = []
    outcome = {"held": None, "coverage": None, "closed": None, "differences": differences, "recorded": recorded,
               "unowned_orders": 0, "unowned_stops": 0, "accounting": None, "in_step": True}
    held = outcome["held"] = position_of(wire, instrument)
    open_orders = wire.ask("open_orders", [("symbol", instrument["symbol"])])
    rows = wire.ask("open_stops", [("symbol", instrument["symbol"])])
    listed = [stop for stop in (read_stop(line, instrument, row) for row in rows) if stop is not None]
    own = [client_id for client_id, order in store.orders.items() if order["kind"] == "stop"]
    outcome["unowned_stops"] = sum(1 for stop in listed if stop["stop"]["Algo"]["client_id"] not in own)
    left_open = any(stop["stop"]["Algo"]["client_id"] in own for stop in listed)

    def unowned(became):
        """The open orders that are none of the store's: neither recorded
        under their client ID, nor the order a stop of its own became."""
        return sum(1 for row in open_orders if text(row, "clientOrderId") not in store.orders
                   and str(whole(row.get("orderId"))) not in became)

    if cycle["close_reason"] is not None:
        outcome["unowned_orders"] = unowned(set())
        if held is not None:
            differences.append("unowned_position")
        if left_open:
            differences.append("stop_left_open")
        outcome["in_step"] = not differences
        return outcome
    stored, span, read_whole_history = history_of(store, now_ms)
    # What became of each stop of the cycle's that had not ended.
    found = []
    for client_id in own:
        order = store.orders[client_id]
        if order["evidence"] is not None and stop_ended(order["evidence"]):
            continue
        among = [stop for stop in listed if stop["stop"]["Algo"]["client_id"] == client_id]
        if not among:
            try:
                row = wire.ask("stop", [("clientAlgoId", client_id)])
            except Refusal as refusal:
                if refusal.kind != "unknown_order":
                    raise
                continue
            among = [read_stop(line, instrument, row)]
            if among[0] is None or among[0]["stop"]["Algo"]["client_id"] != client_id:
                raise Unreadable("another stop than was asked for")
        found.append((client_id, among[0]))
    read = fills(wire, instrument, span)
    forced = forced_orders(wire, instrument, span)
    booked = [entry["Entry"] for entry in ledger(wire, instrument, span)]

    # Everything is read: from here on the store is written.
    for client_id, stop in found:
        order = store.orders[client_id]
        if newer(order["evidence"], stop):
            order["evidence"], order["venue_order_id"] = stop, stop["stop"]["Algo"]["algo_id"]
            recorded["orders"] += 1
    outcome["unowned_orders"] = unowned({store.orders[client_id]["evidence"]["triggered_order"]
                                         for client_id in own if store.orders[client_id]["evidence"]})
    # The cycle's fills: the store's, and those read that it lacks, from
    # its first until the position is back at nothing.
    merged = {trade: kept["fill"] for trade, kept in store.fills.items()}
    for fill in read:
        if trade_order(fill) >= trade_order(stored[0]):
            merged.setdefault(fill["trade_id"], told_by(fill, forced))
    ordered = sorted(merged.values(), key=trade_order)
    taken, left, last = walk(side, ordered)
    opens = SIDES[OPENS[side]]
    after = left + sum(size_of(fill["quantity"]) * (1 if fill["side"] == opens else -1)
                       for fill in ordered[len(taken):])
    fresh = [fill for fill in taken if fill["trade_id"] not in store.fills]
    for fill in fresh:
        store.fills[fill["trade_id"]] = {"fill": fill, "operation": store.operation_of(fill)[0]}
        recorded["fills"] += 1
        if store.operation_of(fill)[1] == "operator" and fill is not last:
            word = "manual_increase" if fill["side"] == opens else "manual_reduction"
            if word not in differences:
                differences.append(word)
    recorded["ledger"] = book(store, booked, taken, last, settle_ms)
    if after != signed(side, held):
        # The snapshot is older than the trades, or the trades are: the
        # cycle stays as it is until they agree.
        differences.append("position_mismatch")
    elif last is not None and held is not None and held["side"] == side:
        # Its fills ended it, and a position of its side is held again: no
        # snapshot shows the cycle's own gone, so it is closed by none.
        differences.append("unowned_position")
    elif last is not None:
        reason = CLOSE_REASONS[store.operation_of(last)[1]]
        cycle.update({"protection": "Closed", "close_reason": reason, "closed_at_ms": now_ms})
        outcome["closed"] = reason
        if held is not None:
            differences.append("unowned_position")
        if left_open:
            differences.append("stop_left_open")
    if last is None and held is not None and after == signed(side, held):
        # Held, and the snapshot and the trades agree on how much: its
        # protection is judged on the stops read back with it. Where they
        # differ, one of them is the older, and nothing is judged on a
        # snapshot the trades contradict: a stop for a quantity covers one
        # size and not the other.
        outcome["coverage"] = protect(store, listed, held)
    made = account_cycle(instrument, side, store.cycle_fills(), list(store.ledger.values()),
                         cycle["close_reason"] is not None, {"window": span, "at_ms": now_ms, "whole": read_whole_history},
                         settle_ms)
    cycle["pnl"] = made["pnl"]
    outcome["accounting"] = {"status": made["pnl"]["status"], "gaps": made["gaps"]}
    outcome["in_step"] = not [word for word in differences if not word.startswith("manual_")]
    return outcome


def account(store, wire, settle_ms=LEDGER_SETTLE_MS):
    """Reads a closed cycle's ledger once more, and says what the cycle
    made: final once the ledger was read whole, later than a venue takes
    to list what it booked for the close. A cycle whose accounting is final
    is not read again."""
    cycle = store.cycle
    assert cycle["close_reason"] is not None, "an open cycle is read back with its position"
    if cycle["pnl"] is not None and cycle["pnl"]["status"] == "Final":
        return {"recorded": 0, "accounting": {"status": "Final", "gaps": []}}
    now_ms = wire.clock()
    stored, span, whole = history_of(store, now_ms)
    booked = [entry["Entry"] for entry in ledger(wire, store.instrument, span)]
    taken, _, last = walk(cycle["side"], stored)
    fresh = book(store, booked, taken, last, settle_ms)
    made = account_cycle(store.instrument, cycle["side"], stored, list(store.ledger.values()), True,
                         {"window": span, "at_ms": now_ms, "whole": whole}, settle_ms)
    cycle["pnl"] = made["pnl"]
    return {"recorded": fresh, "accounting": {"status": made["pnl"]["status"], "gaps": made["gaps"]}}


def protect(store, listed, held):
    """Where the cycle's protection stands on the stops read back with the
    position, and by which stop: QuantForge's own as it was recorded, where
    its listing is no older than what the store holds of it, else any
    other that covers all that is held. Where none does, a cycle that
    was called protected is called so no longer: its protection is unknown.
    Whether its stop is placed again is its protector's to decide, on how
    the stop ended and on who ended it, and one its operator removed on
    purpose is not restored."""
    cycle = store.cycle
    own = [client_id for client_id, order in store.orders.items() if order["kind"] == "stop"]
    recorded = cycle["recorded_stop"]
    gap = "none"
    for stop in listed:
        client_id = stop["stop"]["Algo"]["client_id"]
        # A listing older than what the store holds of a stop is no news
        # of it: the stop it shows waiting may have ended since.
        if client_id in own and recorded is not None and current(store.orders[client_id]["evidence"], stop):
            gap = covers(stop, held, recorded)
            if gap is None:
                return moved(cycle, "Protected", "ours")
    for stop in listed:
        if stop["stop"]["Algo"]["client_id"] not in own and covers(stop, held) is None:
            return moved(cycle, "ProtectedByOperator", "operators")
    if cycle["protection"] in ("Protected", "ProtectedByOperator"):
        cycle["protection"] = "ProtectionUnknown"
    return gap


def moved(cycle, to, word):
    """Moves the cycle's protection to `to` where its machine allows that
    from where it stands, and says by whose stop it is covered."""
    allowed = {
        "Protected": ("ProtectionPending", "ProtectionUnknown", "Unprotected", "Closing"),
        "ProtectedByOperator": ("ProtectionPending", "Protected", "ProtectionUnknown", "UnprotectedByOperator"),
    }
    if cycle["protection"] in allowed[to]:
        cycle["protection"] = to
    return word


def prompt_of(event):
    """What one event of an account's stream asks for. An event records
    nothing: it says which positions are to be read back, that all of the
    account's are, or that the account is to be proven again."""
    (kind, told), = event.items()
    if kind == "Connection":
        return None if told == "Lost" else "Account"
    if kind in ("Fill", "Order", "Position", "Stop", "TriggerRejected"):
        return {"Positions": [told["instrument"]]}
    if kind == "MarginCall":
        return {"Positions": told["instruments"]}
    if kind == "Wallet":
        cause = told["cause"]
        if isinstance(cause, dict) and "Funding" in cause:
            return "Account" if cause["Funding"] is None else {"Positions": [cause["Funding"]]}
        return None
    if kind == "Config":
        # A leverage or a margin mode is its instrument's; the modes of the
        # account are what it was proven with.
        if told["instrument"] is not None and told["position_mode"] is None and told["multi_asset_margin"] is None:
            return {"Positions": [told["instrument"]]}
        return "Settings"
    raise AssertionError(f"no event is a {kind}")


class Watch:
    """Whether entries may go on a position, as far as its account's stream
    and its last reading back say: the stream is up, nothing says the
    account's modes changed, the position was read back since the stream
    came up and since anything last asked for it, and that reading found
    the account and the store in step."""

    def __init__(self, instrument):
        self.instrument = instrument
        self.connected_ms = None
        self.prompted_ms = None
        self.read_ms = None
        self.in_step = False
        self.settings_changed = False

    def told(self, event, received_ms):
        (kind, told), = event.items()
        if kind == "Connection":
            self.connected_ms = None if told == "Lost" else received_ms
            return
        prompt = prompt_of(event)
        if prompt == "Settings":
            self.settings_changed = True
        elif prompt == "Account" or (prompt is not None and self.instrument in prompt["Positions"]):
            self.prompted_ms = received_ms

    def reconciled(self, read_ms, in_step):
        # Two readings of one position may end in either order: the one
        # that began later knows more, and is not replaced by the other.
        if self.read_ms is None or read_ms >= self.read_ms:
            self.read_ms, self.in_step = read_ms, in_step

    def ready(self):
        if self.connected_ms is None:
            return "stream_down"
        if self.settings_changed:
            return "settings_changed"
        if self.read_ms is None or self.read_ms < self.connected_ms:
            return "unreconciled"
        if self.prompted_ms is not None and self.read_ms <= self.prompted_ms:
            return "unreconciled"
        return True if self.in_step else "differs"


# --- One position's life: the scenarios ------------------------------------

TIMED_OUT = {"code": -1007, "msg": "Timeout waiting for response from backend server. Send status unknown; "
                                   "execution status unknown."}

# How long each step comes after the one before it, and a minute.
STEP_MS = 1_000
MINUTE = 60_000

ENTRY_SIGNAL = "trend:entry"
EXIT_SIGNAL = "trend:exit"


class Life:
    """One owned position, from the entry its executor settled: the exchange
    it is held at, the store that records it, and the process that follows
    the account's stream, reads the position back, and stops and starts."""

    def __init__(self, name, what, line, side, errors, recorded, lag_ms=2_000):
        market = MARKETS[line]
        self.name, self.what, self.line, self.side = name, what, line, side
        self.errors, self.market = errors, market
        self.instrument = market["instrument"]
        self.exchange = Exchange(line, lag_ms)
        self.store = Store(line, self.instrument, side, SCENARIO_MS)
        self.listing = listing_of(line, recorded)
        self.now = SCENARIO_MS
        self.watch = None
        self.seed, self.steps = None, []
        self.first_wallet = self.exchange.wallet
        # Whether something beside the cycle moved the wallet: then what the
        # cycle made is not all that the wallet gained.
        self.apart = False

    # What the executor and the protector left in the store before the
    # scenario's first step, with what they did at the exchange.

    def entered(self, parts=1):
        """The entry was sent, filled in `parts` trades and settled: its
        order, its fills and the cycle they opened are in the store."""
        client_id = client_order_id(1, "e")
        self.store.record_order("entry", client_id, SCENARIO_MS - 400, signal=ENTRY_SIGNAL)
        self.exchange.order(client_id, OPENS[self.side], self.market["size"], self.market["entry"], SCENARIO_MS,
                            parts=parts)
        order = read_order(self.line, self.instrument, self.exchange.orders[client_id])
        trades = [read_trade(self.line, self.instrument, row) for row in self.exchange.trades]
        self.store.settle(client_id, order, trades)
        self.seed = {"opened_at_ms": SCENARIO_MS, "stop": None,
                     "entry": {"client_order_id": client_id, "signal": ENTRY_SIGNAL,
                               "recorded_at_ms": SCENARIO_MS - 400, "order": order, "fills": trades}}
        self.now = SCENARIO_MS + parts
        return self

    def protected(self):
        """The stop was placed and read back with the position, which is
        protected."""
        client_id = client_order_id(2, "s")
        self.store.record_order("stop", client_id, SCENARIO_MS + 500)
        placed = self.exchange.place_stop(client_id, self.market["stop"][self.side], SCENARIO_MS + 600)
        stop = read_stop(self.line, self.instrument, algo_row(self.instrument, placed))
        held = self.store.orders[client_id]
        held["evidence"], held["venue_order_id"] = stop, stop["stop"]["Algo"]["algo_id"]
        recorded = {"trigger_price": stop["trigger_price"], "basis": "Mark", "price_protection": "Disabled"}
        self.store.cycle.update({"recorded_stop": recorded, "protection": "Protected"})
        self.seed["stop"] = {"client_order_id": client_id, "recorded_at_ms": SCENARIO_MS + 500, "stop": stop,
                             "recorded": recorded,
                             "held": {"side": self.side, "size": quantity(self.line, self.market["size"]),
                                      "entry_price": self.market["entry"]}}
        self.now = SCENARIO_MS + 600
        return self

    # The steps.

    def step(self, does, what, **more):
        ready = "stream_down" if self.watch is None else self.watch.ready()
        self.steps.append({"do": does, "at_ms": self.now, "what": what, **more,
                           "holds": copy.deepcopy(self.store.holds()), "ready": ready})
        return self

    def later(self, by_ms=STEP_MS):
        self.now += by_ms
        return self

    def meanwhile(self, happens):
        """How the exchange answers changes, with nothing for a stream to
        bring: it is no step, and shows in what the next step is asked."""
        happens(self.exchange, self.now)
        return self

    def rest(self, role, body):
        at = REQUESTS[self.line][role]
        return {"host": "rest", "method": at["method"], "path": "/" + at["path"], "query": "",
                "signed": at["signed"], "keyed": role in ("listen_key", "keep_listen_key"), "status": 200,
                "answer": body}

    def taken(self):
        """What the exchange pushed since it was last asked."""
        frames, self.exchange.pushed = self.exchange.pushed, []
        return frames

    def heard(self, frames):
        """Every event the frames are, each with what it asks for."""
        events = []
        for frame in frames:
            told = read_frame(self.line, [self.instrument], SCENARIO_ACCOUNT, frame)
            events.extend(self.handed(event) for event in told["events"])
        return events

    def handed(self, event):
        self.watch.told(event, self.now)
        return {"event": event, "prompt": prompt_of(event)}

    def start(self, what="the process starts, and follows the account's stream", restart=False):
        """A process starts: it reads the line's listing, asks for the
        account's key and opens the stream."""
        self.later()
        self.watch = Watch(self.instrument)
        self.exchange.connected, self.exchange.pushed = True, []
        asked = [self.rest("instruments", self.listing), self.rest("listen_key", {"listenKey": KEY})]
        return self.step("restart" if restart else "start", what, asked=asked,
                         connection="/" + STREAM_PATHS[self.line] + KEY,
                         events=[self.handed({"Connection": "Connected"})])

    def restart(self, what="the process starts again"):
        return self.start(what, restart=True)

    def halt(self, what, happens=None):
        """The process stops, and what happens meanwhile comes on no stream."""
        self.later()
        self.watch = None
        self.exchange.connected = False
        if happens is not None:
            happens(self.exchange, self.now)
        return self.step("halt", what)

    def tell(self, what, happens):
        """Something happens at the exchange while the stream is up: every
        event of it is handed on."""
        self.later()
        happens(self.exchange, self.now)
        frames = self.taken()
        return self.step("tell", what, frames=frames, events=self.heard(frames))

    def again(self, what, order=reversed):
        """The frames the stream last brought come once more, in another
        order."""
        self.later()
        last = next(step["frames"] for step in reversed(self.steps) if step.get("frames"))
        frames = list(order(last))
        return self.step("tell", what, frames=frames, events=self.heard(frames))

    def lose(self, what="binance closes the stream's connection"):
        self.later()
        self.exchange.connected = False
        return self.step("lose", what, events=[self.handed({"Connection": "Lost"})])

    def unseen(self, what, happens):
        """Something happens while no connection is up, with the process
        running: no event of it ever comes."""
        self.later()
        happens(self.exchange, self.now)
        self.exchange.pushed = []
        return self.step("unseen", what)

    def restore(self, what="the stream is opened again, under the key the account still has"):
        self.later()
        self.exchange.connected, self.exchange.pushed = True, []
        return self.step("restore", what, asked=[self.rest("listen_key", {"listenKey": KEY})],
                         connection="/" + STREAM_PATHS[self.line] + KEY,
                         events=[self.handed({"Connection": "Restored"})])

    def exit(self, what, price, signal=EXIT_SIGNAL):
        """The executor records a close, sends it, and settles it with what
        Binance reports of it: its order and its fills are in the store. A
        close with no signal is the protector's own."""
        self.later()
        operation = self.store.operations + 1
        client_id = client_order_id(operation, "c")
        self.store.record_order("close", client_id, self.now, signal=signal)
        order_id = self.exchange.order(client_id, CLOSES[self.side], abs(self.exchange.held), price,
                                       self.now + 120, reduce_only=True)
        order = read_order(self.line, self.instrument, self.exchange.orders[client_id])
        trades = [read_trade(self.line, self.instrument, row) for row in self.exchange.trades
                  if row["orderId"] == order_id]
        self.store.settle(client_id, order, trades)
        frames = self.taken()
        close = {"client_order_id": client_id, "signal": signal, "recorded_at_ms": self.now, "order": order,
                 "fills": trades}
        if self.watch is None:
            return self.step("exit", what, exit=close, frames=[], events=[])
        return self.step("exit", what, exit=close, frames=frames, events=self.heard(frames))

    def read(self, does, what, fails, reading):
        self.later()
        wire = Wire(self.exchange, self.errors, self.now, fails)
        before = copy.deepcopy(self.store.holds())
        try:
            outcome = {"ok": reading(self.store, wire)}
        except Unreadable:
            outcome = {"error": "invalid_response"}
        except Refusal as refusal:
            outcome = {"error": refusal.kind}
        if "error" in outcome:
            assert self.store.holds() == before, "a reading that fails writes nothing"
        elif does == "reconcile" and self.watch is not None:
            self.watch.reconciled(self.now, outcome["ok"]["in_step"])
        return self.step(does, what, asked=wire.asked, outcome=outcome)

    def reconcile(self, what="the position is read back", fails=None):
        return self.read("reconcile", what, fails, reconcile)

    def account(self, what="the closed cycle's ledger is read once more", fails=None):
        return self.read("account", what, fails, account)

    def told(self):
        gained = self.exchange.wallet - self.first_wallet
        return {"name": self.name, "what": self.what, "line": self.line, "side": self.side,
                "account": SCENARIO_ACCOUNT,
                "instrument": self.instrument, "listing": self.listing, "seed": self.seed, "steps": self.steps,
                "wallet": {"gained": {"amount": canon(gained), "asset": self.instrument["settle"]},
                           "is_the_cycles": not self.apart}}


def SCENARIOS(errors, recorded):
    """Every scenario, on the lines and sides its name says."""
    told = []

    def life(name, what, line, side, **more):
        return Life(f"{name}-{line}-{side.lower()}", what, line, side, errors, recorded, **more)

    def keep(scenario):
        told.append(scenario.told())

    every = [(line, side) for line in ("linear", "inverse") for side in ("Long", "Short")]
    one_of_each = [("linear", "Long"), ("inverse", "Short")]

    # Funding paid while the process runs, and once more while it is away:
    # each payment counts once, and the cycle's accounting is final only on
    # a reading later than a minute after its close.
    for line, side in every:
        market = MARKETS[line]
        won = market["up"] if side == "Long" else market["down"]
        run = life("funding-across-a-restart", "funding is settled while the process runs and again while it is "
                   "away; a restart reads both back, an exit closes the position, and what it made is final only "
                   "once its ledger has settled", line, side).entered().protected()
        run.start().reconcile()
        run.later(8 * HOUR)
        run.tell("funding is settled", lambda exchange, at: exchange.fund("0.0001", at))
        run.reconcile("binance does not list the payment yet: nothing is recorded of it, and nothing is lost")
        run.later(5 * STEP_MS)
        run.reconcile("the payment is read from the ledger")
        run.halt("the process stops, and funding is settled once more",
                 lambda exchange, at: exchange.fund("-0.00005", at + 8 * HOUR))
        run.later(9 * HOUR)
        run.restart().reconcile("the restart reads the position back, with the payment it missed")
        run.exit("an exit signal closes the position, and its executor settles the close", won)
        run.reconcile("the position is read to be gone, before its ledger has settled")
        run.later(2 * MINUTE)
        run.account("the ledger has settled, and what the cycle made is final")
        run.account("a cycle whose accounting is final is not read again")
        run.reconcile("the position is read to be flat, with no stop left behind")
        keep(run)

    # The stop triggers while nothing runs.
    for line, side in every:
        run = life("stop-loss-while-away", "the stop triggers and closes the position while the process is "
                   "away; the restart reads the stop, the order it became and that order's fills back", line,
                   side).entered().protected()
        run.start().reconcile()
        run.halt("the process stops, and the mark price reaches the stop",
                 lambda exchange, at: exchange.trigger(at + HOUR))
        run.later(2 * HOUR)
        run.restart().reconcile("the position is read to be gone, closed by the stop")
        keep(run)

    for line, side in one_of_each:
        market = MARKETS[line]
        lost = market["down"] if side == "Long" else market["up"]
        won = market["up"] if side == "Long" else market["down"]
        half, rest = ("2.19", "2.19") if line == "linear" else ("67", "68")
        closes, opens = CLOSES[side], OPENS[side]

        # The same events twice, and an older word after a newer.
        run = life("duplicate-and-reordered-events", "its operator adds to the position by hand, and every event "
                   "of that comes twice, the second time the older after the newer: each asks for the position "
                   "to be read back, and the reading records each trade once", line, side).entered().protected()
        run.start().reconcile()
        run.tell("its operator adds to it by hand",
                 lambda exchange, at: exchange.order("web_add", opens, half, market["entry"], at))
        run.again("every event of it comes again, the older after the newer")
        run.reconcile("the addition is recorded once")
        run.again("and once more, after the position was read", order=list)
        run.reconcile("a reading over the same days finds nothing the store lacks")
        keep(run)

        # Private events that never came.
        run = life("missing-private-events", "the connection is lost while the position is reduced by hand and "
                   "funding is settled; nothing of either comes, and the reading back after the stream is up "
                   "again finds both", line, side).entered().protected()
        run.start().reconcile()
        run.lose()
        run.unseen("its operator sells a part of it by hand, and funding is settled", lambda exchange, at: (
            exchange.order("web_reduce", closes, half, won, at), exchange.fund("0.0001", at + 10)))
        run.restore()
        run.later(5 * STEP_MS)
        run.reconcile("the reduction and the payment are read back")
        keep(run)

        # A snapshot older than the trades.
        run = life("stale-snapshot", "the stop closes the position, and the snapshot read right after is from "
                   "before that: it still shows the position, where the trades bring it to nothing. Nothing "
                   "is closed on either alone, entries stay held back, and the next reading agrees", line,
                   side).entered().protected()
        run.start().reconcile()
        run.tell("the mark price reaches the stop, which closes the position",
                 lambda exchange, at: (exchange.lag(), exchange.trigger(at)))
        run.reconcile("the snapshot is from before the close: the cycle stays as it is")
        run.reconcile("the snapshot shows the position gone, as the trades do")
        run.account("its ledger is read before it has settled")
        run.later(2 * MINUTE)
        run.account("the ledger has settled", fails={"income": [(408, TIMED_OUT)] * 3})
        run.account("binance answers, and what the cycle made is final")
        keep(run)

        # Added to, reduced and closed by hand.
        run = life("changed-and-closed-by-hand", "its operator adds to the position, reduces it and closes it by "
                   "hand, each seen on the stream and read back; the cycle keeps every fill, and closes as "
                   "closed by hand", line, side).entered().protected()
        run.start().reconcile()
        run.tell("its operator adds to it",
                 lambda exchange, at: exchange.order("web_add", opens, half, market["entry"], at))
        run.reconcile()
        run.tell("its operator reduces it",
                 lambda exchange, at: exchange.order("web_reduce", closes, rest, won, at))
        run.reconcile()
        run.tell("its operator closes what is left",
                 lambda exchange, at: exchange.order("web_close", closes, abs(exchange.held), won, at))
        run.reconcile("the position is read to be gone, closed by hand")
        run.later(2 * MINUTE)
        run.account("the ledger has settled")
        keep(run)

        # Binance refuses the stop as it triggers.
        run = life("stop-rejected-as-it-triggers", "the mark price reaches the stop and Binance refuses it: the "
                   "position is still held, the stop is read back as rejected, and nothing covers the position",
                   line, side).entered().protected()
        run.start().reconcile()
        run.tell("the mark price reaches the stop, which Binance refuses",
                 lambda exchange, at: exchange.trigger(at, rejects="Margin is insufficient."))
        run.reconcile("the position is read back, held and bare")
        keep(run)

        # A snapshot older than an addition by hand: how much is held is
        # not agreed, so nothing of the cycle is judged, its protection
        # among it.
        run = life("addition-ahead-of-its-snapshot", "its operator adds to the position and cancels its stop, "
                   "and the snapshot read right after is from before the addition: the trades and the snapshot "
                   "differ in how much is held, so the cycle stays as it is, its protection too, and the next "
                   "reading judges both", line, side).entered().protected()
        run.start().reconcile()
        run.tell("its operator adds to it by hand, and cancels its stop", lambda exchange, at: (
            exchange.lag(), exchange.order("web_add", opens, half, market["entry"], at),
            exchange.cancel_stop(at + 5)))
        run.reconcile("the snapshot is from before the addition: the fill is recorded, and nothing is judged")
        run.reconcile("the snapshot holds what the trades do, and no stop covers it")
        keep(run)

        # A report of a stop that is older than the one the store holds.
        run = life("stop-report-older-than-the-stores", "the stop triggers, and its order works for a moment "
                   "before it trades; a lookup of the stop then answers as it was placed: the store keeps the "
                   "newer word it holds of the stop, with the order it became, and that order's fill closes "
                   "the cycle as its stop's", line, side).entered().protected()
        run.start().reconcile()
        run.tell("the mark price reaches the stop, whose order works",
                 lambda exchange, at: exchange.trigger(at, works=True))
        run.reconcile("the stop is read as triggered, with the order it became, and the position as held")
        run.tell("the order trades, and the stop is finished",
                 lambda exchange, at: (exchange.traded(at), exchange.lag_stop()))
        run.reconcile("binance answers for the stop as it was placed: what the store holds of it stands")
        run.later(2 * MINUTE)
        run.account("the ledger has settled")
        keep(run)

        # A listing of the open stops that is older than what the store
        # holds of one of them.
        run = life("stop-listed-after-it-ended", "its operator cancels the stop, which is read back as "
                   "cancelled; the next listing of the open stops then shows it as it was placed: a listing "
                   "older than what the store holds of the stop covers nothing, and the cycle is not called "
                   "protected again", line, side).entered().protected()
        run.start().reconcile()
        run.tell("its operator cancels the stop", lambda exchange, at: exchange.cancel_stop(at))
        run.reconcile("the stop is read as cancelled, and nothing covers the position")
        run.meanwhile(lambda exchange, at: exchange.lag_stops())
        run.reconcile("binance lists the stop as it was placed: the store knows it has ended since")
        run.reconcile("the listing shows no stop, as the store has it")
        keep(run)

        # A stop that triggered is not a position that closed.
        run = life("stop-triggered-without-a-fill", "the stop triggers, and the order it becomes ends with "
                   "nothing traded: the stop is finished, the position is still held, and the cycle stays open",
                   line, side).entered().protected()
        run.start().reconcile()
        run.tell("the mark price reaches the stop, whose order trades nothing",
                 lambda exchange, at: exchange.trigger(at, fills=False))
        run.reconcile("the stop is finished and the position is held: nothing is closed")
        keep(run)

        # Its operator cancels the stop, and places another.
        run = life("stop-moved-by-its-operator", "its operator cancels the stop and places one of their own: the "
                   "store's stop is read back as cancelled, and the position as covered by its operator's", line,
                   side).entered().protected()
        run.start().reconcile()
        run.tell("its operator cancels the stop and places another", lambda exchange, at: (
            exchange.cancel_stop(at), exchange.place_stop("web_moved", market["stop"][side], at + 5)))
        run.reconcile("the operator's stop is found among the open ones")
        keep(run)

        # A liquidation, and a deleveraging.
        for name, placed_as, clearance in (("liquidation", "autoclose-1783420892", "8.32200000"),
                                           ("deleveraging", "adl_autoclose", None)):
            if line == "inverse" and clearance:
                clearance = "0.00012000"
            run = life(name, f"Binance closes the position itself, by a {name}, while the process is away: the "
                       "restart reads the order Binance placed, its fills and what it charged", line,
                       side).entered().protected()
            run.start().reconcile()
            run.halt(f"the process stops, and a {name} takes the position",
                     lambda exchange, at, placed_as=placed_as, clearance=clearance:
                     exchange.taken(placed_as, lost, at + HOUR, clearance=clearance))
            run.later(2 * HOUR)
            run.restart().reconcile("the position is read to be gone")
            keep(run)

        # A reading back that fails part-way writes nothing, and entries
        # stay held back until one succeeds.
        run = life("timeout-during-reconciliation", "a reading back is cut short where Binance does not answer "
                   "in time, at the position, at the trades and at the income: each fails whole and writes "
                   "nothing, entries stay held back, and the next reading finds all of it", line,
                   side).entered().protected()
        run.start()
        run.reconcile("binance does not answer for the position", fails={"positions": [(408, TIMED_OUT)] * 3})
        run.reconcile("binance does not answer for the trades", fails={"trades": [(408, TIMED_OUT)] * 3})
        run.reconcile("binance says it did not read the income", fails={"income": [(503, NOT_DONE)] * 3})
        run.reconcile("binance answers on the third asking", fails={"income": [(408, TIMED_OUT)] * 2})
        keep(run)

        # The protector's own close.
        run = life("protective-close", "the protector closes the position after its stop could not be placed: "
                   "the cycle closes as protective, and its accounting is its own fills'", line,
                   side).entered()
        run.start().reconcile("the position is read back, held with no stop")
        run.exit("the protective close is sent, and fills", lost, signal=None)
        run.reconcile("the position is read to be gone")
        run.later(2 * MINUTE)
        run.account("the ledger has settled")
        keep(run)

    # Whatever the account holds that no cycle of the store's is of.
    run = life("sold-through-flat", "the position is sold through to the other side by hand while the process "
               "is away: the cycle closes by the fill that took the last of it, and what the account then "
               "holds is no cycle's", "linear", "Long")
    run.entered().protected()
    run.start().reconcile()
    run.halt("the process stops, and its operator sells more than is held",
             lambda exchange, at: exchange.order("web_through", "SELL", "6.00", MARKETS["linear"]["up"], at + HOUR))
    run.later(2 * HOUR)
    run.restart().reconcile("the cycle closes, and what is held is not its own")
    run.reconcile("the account still holds what no cycle is of, and the stop the cycle left")
    keep(run)

    run = life("closed-and-opened-again-by-hand", "the position is closed by hand and another of the same side "
               "opened by hand while the process is away: the cycle ended at the close, and the position the "
               "account holds is no cycle's", "inverse", "Short")
    run.entered().protected()
    run.apart = True
    run.start().reconcile()
    run.halt("the process stops; its operator closes the position, and opens another", lambda exchange, at: (
        exchange.order("web_close", "BUY", "135", MARKETS["inverse"]["down"], at + HOUR),
        exchange.order("web_again", "SELL", "40", MARKETS["inverse"]["entry"], at + 2 * HOUR)))
    run.later(3 * HOUR)
    run.restart().reconcile("its fills ended the cycle, and a position of its side is held: nothing shows it gone")
    run.tell("its operator closes the position they opened",
             lambda exchange, at: exchange.order("web_flat", "BUY", "40", MARKETS["inverse"]["down"], at))
    run.reconcile("the account is flat: the cycle closes by the fill that ended it")
    keep(run)

    # A cycle older than what Binance keeps.
    run = life("past-what-binance-keeps", "the position has been held for longer than Binance keeps an "
               "account's history: what can still be read is read, and what the cycle made stays provisional, "
               "with no figure in the place of what was lost", "linear", "Long")
    run.entered().protected()
    run.later(HISTORY_KEPT_MS + DAY)
    run.start().reconcile("the position is read back, its first days past what binance keeps")
    keep(run)
    return told


# --- The fixture, held to itself -------------------------------------------

def document(errors, recorded):
    return {
        "format": FIXTURE_FORMAT, "read": READ, "note": NOTE, "now_ms": NOW_MS, "tick_ms": TICK_MS,
        "pages": PAGES, "connector": CONNECTOR, "requests": REQUESTS, "close_key": CLOSE_KEY,
        "stream": {"paths": STREAM_PATHS, "key_held_ms": KEY_HELD_MS, "keep_every_ms": KEEP_EVERY_MS,
                   "lifetime_ms": LIFETIME_MS, "quiet_ms": QUIET_MS, "events": EVENTS,
                   "stop_statuses": STOP_STATUSES},
        "history": {"income_per_page": INCOME_PER_PAGE, "span_ms": SPAN_MS, "kept_ms": HISTORY_KEPT_MS,
                    "settle_ms": LEDGER_SETTLE_MS, "overlap_ms": HISTORY_OVERLAP_MS, "kinds": INCOME_KINDS,
                    "types": INCOME_TYPES},
        "accounting": {"gaps": list(GAPS), "close_reasons": CLOSE_REASONS},
        "ledger_cases": [run_call(case, errors) for case in LEDGER_CASES()],
        "event_cases": [run_event(case) for case in EVENT_CASES()],
        "accounting_cases": [run_accounting(case) for case in ACCOUNTING_CASES()],
        "scenarios": SCENARIOS(errors, recorded),
    }


def figures(pnl):
    return {name: None if pnl[name] is None else D(pnl[name]["amount"]["amount"])
            for name in ("gross", "fees", "funding", "net")}


def check_pnl(where, pnl, gaps):
    """What a cycle made agrees with itself: a net only of three known
    figures, and none in the place of one that is not known."""
    made = figures(pnl)
    known = all(made[name] is not None for name in ("gross", "fees", "funding"))
    assert (made["net"] is not None) == known, f"{where}: a net of figures that are not all known"
    if known:
        assert made["net"] == made["gross"] - made["fees"] + made["funding"], f"{where}: the net is not its parts'"
    assert (pnl["status"] == "Final") == (not gaps), f"{where}: final with a gap, or provisional with none"
    if pnl["status"] == "Final":
        assert known, f"{where}: final with a figure unknown"


def check_accounting(cases):
    by_name = {case["name"]: case["expected"] for case in cases}
    for name, made in by_name.items():
        check_pnl(name, made["pnl"], made["gaps"])
    # The automation PRD's close, to the digit: 4.38 SOL from 234.23 to
    # 250.00 at 0.05 % a side, less the funding it paid.
    won = figures(by_name["linear-long-closed-at-a-profit"]["pnl"])
    assert won == {"gross": D("69.07260000"), "fees": D("1.06046370"), "funding": D("-0.05129637"),
                   "net": D("67.96083993")}, won
    assert by_name["linear-long-closed-at-a-profit"]["pnl"]["status"] == "Final"
    # The ledger's own rows of the trades change nothing: the same money
    # is never counted twice.
    assert figures(by_name["linear-long-whose-ledger-lists-no-trade"]["pnl"]) == won
    lost = figures(by_name["linear-long-stopped-out"]["pnl"])
    assert lost["gross"] == D("-149.92740000") and lost["net"] == lost["gross"] - lost["fees"] + lost["funding"]
    wanted = {
        "linear-long-read-before-its-ledger-settled": ["ledger_unsettled"],
        "linear-long-read-in-the-millisecond-its-ledger-settles": ["ledger_unsettled"],
        "linear-long-whose-ledger-was-not-read": ["ledger_unread"],
        "linear-long-whose-ledger-was-read-from-after-its-opening": ["ledger_unread"],
        "linear-long-whose-ledger-was-read-short-of-its-close": ["ledger_unread"],
        "linear-long-whose-ledger-was-read-to-its-close-and-no-further": ["ledger_unread"],
        "linear-long-past-what-the-venue-keeps": ["history_expired", "ledger_unread"],
        "linear-long-still-held": ["open"],
        "linear-long-whose-ledger-states-another-pnl": ["mismatch"],
        "linear-long-whose-ledger-states-another-fee": ["mismatch"],
        "linear-long-whose-ledger-books-a-trade-the-fills-lack": ["fill_missing"],
        "linear-long-whose-ledger-books-a-trade-before-its-close-in-the-same-millisecond": ["fill_missing"],
        "linear-long-closed-in-the-millisecond-the-next-position-opened": [],
        "linear-long-stopped-out": [],
        "linear-short-stopped-out": [],
        "inverse-short-stopped-out": [],
        "linear-long-gone-and-its-closing-fill-not-read": ["fills_unbalanced"],
        "linear-long-without-a-fill": ["no_fills"],
        "linear-long-whose-fills-start-with-a-sale": ["does_not_open"],
        "linear-long-whose-fill-states-no-pnl-and-nothing-does": ["pnl_unreported"],
        "linear-long-whose-fill-states-no-pnl-and-the-ledger-does": [],
        "linear-long-beside-a-transfer": [],
        "linear-long-liquidated": [],
        "linear-long-sold-through-flat": [],
    }
    for name, gaps in wanted.items():
        assert by_name[name]["gaps"] == gaps, f"{name}: {by_name[name]['gaps']}"
    # A figure that is not known is none, never nothing.
    for name in ("linear-long-whose-ledger-was-not-read", "linear-long-past-what-the-venue-keeps"):
        assert by_name[name]["pnl"]["funding"] is None and by_name[name]["pnl"]["net"] is None, name
    assert by_name["linear-long-whose-ledger-states-another-pnl"]["pnl"]["gross"] is None
    assert by_name["linear-long-whose-ledger-states-another-fee"]["pnl"]["fees"] is None
    assert by_name["linear-long-with-a-fee-in-another-asset"]["pnl"]["other_fees"] == [
        {"amount": "0.00081200", "asset": "BNB"}]
    assert by_name["linear-long-liquidated"]["adjustments"] == ["INSURANCE_CLEAR 701"]
    assert by_name["linear-long-sold-through-flat"]["trades"] == ["7001", "7007"]
    # The next position's trade is none of the cycle's, and changes
    # nothing of what the cycle made.
    reopened = by_name["linear-long-closed-in-the-millisecond-the-next-position-opened"]
    assert reopened["trades"] == ["7001", "7002"] and figures(reopened["pnl"]) == won, reopened


def check_ledger(cases):
    for case in cases:
        for asked in case["venue"]:
            sent = dict(urllib.parse.parse_qsl(asked["query"]))
            assert "page" not in sent, f"{case['name']}: a page was asked for"
            if "startTime" in sent:
                start, end = int(sent["startTime"]), int(sent["endTime"])
                assert 0 <= end - start <= SPAN_MS, f"{case['name']}: a window wider than a week"


def check_events(cases):
    names = set(EVENTS["read"]) | set(EVENTS["passed_over"])
    seen = set()
    for case in cases:
        try:
            seen.add(json.loads(frame_text(case["frame"])).get("e"))
        except (ValueError, AttributeError):
            continue
    assert names <= seen, f"no case of {sorted(names - seen)}"


def check_scenarios(scenarios):
    names = [scenario["name"] for scenario in scenarios]
    assert len(names) == len(set(names)), "two scenarios of one name"
    for scenario in scenarios:
        name, steps = scenario["name"], scenario["steps"]
        for step in steps:
            where = f"{name} at {step['at_ms']}"
            # Reading a position back sends nothing but reads: the one
            # request that is no GET asks for the account's stream key.
            for asked in step.get("asked", []):
                if asked["method"] != "GET":
                    assert (asked["method"], asked["keyed"]) == ("POST", True), f"{where}: {asked['method']}"
                    assert asked["path"].endswith("/listenKey"), where
                sent = dict(urllib.parse.parse_qsl(asked["query"]))
                assert "page" not in sent, f"{where}: a page was asked for"
            pnl = step["holds"]["cycle"]["pnl"]
            ok = step.get("outcome", {}).get("ok")
            if pnl is not None and ok is not None and ok.get("accounting") is not None:
                check_pnl(where, pnl, ok["accounting"]["gaps"])
            closed = step["holds"]["cycle"]["close_reason"] is not None
            assert closed == (step["holds"]["cycle"]["protection"] == "Closed"), where
            # Nothing is ready while the stream is down, or before a
            # reading that came after it was up.
            if step["do"] in ("halt", "lose", "unseen"):
                assert step["ready"] == "stream_down", where
            if step["do"] in ("start", "restart", "restore"):
                assert step["ready"] == "unreconciled", where
        last = steps[-1]["holds"]["cycle"]
        gained = D(scenario["wallet"]["gained"]["amount"])
        if last["pnl"] is not None and last["pnl"]["status"] == "Final" and scenario["wallet"]["is_the_cycles"]:
            # What the cycle made is what the wallet gained: every fee,
            # every payment and every trade's PnL once, and nothing twice.
            assert figures(last["pnl"])["net"] == gained, f"{name}: {last['pnl']['net']} of {gained} gained"
    by_name = {scenario["name"]: scenario for scenario in scenarios}

    def outcomes(name, does="reconcile"):
        return [step["outcome"] for step in by_name[name]["steps"] if step["do"] == does]

    for line, side in (("linear", "long"), ("linear", "short"), ("inverse", "long"), ("inverse", "short")):
        run = by_name[f"funding-across-a-restart-{line}-{side}"]
        booked = [entry["kind"] for entry in run["steps"][-1]["holds"]["ledger"]]
        assert booked.count("funding") == 2, f"{run['name']}: {booked}"
        assert run["steps"][-1]["holds"]["cycle"]["close_reason"] == "ExitSignal"
        assert outcomes(run["name"], "account")[-1]["ok"] == {"recorded": 0, "accounting": {"status": "Final",
                                                                                           "gaps": []}}
        away = by_name[f"stop-loss-while-away-{line}-{side}"]
        assert away["steps"][-1]["holds"]["cycle"]["close_reason"] == "StopLoss"
    for line, side in (("linear", "long"), ("inverse", "short")):
        tail = f"{line}-{side}"
        # A stop that triggered and traded nothing closes nothing.
        bare = outcomes(f"stop-triggered-without-a-fill-{tail}")[-1]["ok"]
        assert (bare["closed"], bare["coverage"], bare["in_step"]) == (None, "none", True), bare
        refused = outcomes(f"stop-rejected-as-it-triggers-{tail}")[-1]["ok"]
        assert (refused["closed"], refused["coverage"]) == (None, "none"), refused
        # A snapshot older than the trades closes nothing either.
        stale, fresh = outcomes(f"stale-snapshot-{tail}")[1:3]
        assert stale["ok"]["differences"] == ["position_mismatch"] and stale["ok"]["closed"] is None, stale
        assert fresh["ok"]["closed"] == "StopLoss" and fresh["ok"]["in_step"], fresh
        twice = by_name[f"duplicate-and-reordered-events-{tail}"]["steps"]
        recorded = [step["outcome"]["ok"]["recorded"]["fills"] for step in twice if step["do"] == "reconcile"]
        assert recorded == [0, 1, 0], recorded
        for name, reason in (("liquidation", "Liquidation"), ("deleveraging", "Adl"),
                             ("changed-and-closed-by-hand", "Manual"), ("protective-close", "Protective")):
            assert by_name[f"{name}-{tail}"]["steps"][-1]["holds"]["cycle"]["close_reason"] == reason, name
        cut = outcomes(f"timeout-during-reconciliation-{tail}")
        assert [list(outcome) for outcome in cut] == [["error"], ["error"], ["error"], ["ok"]], cut
        # Where the snapshot and the trades differ in how much is held,
        # nothing is judged on either: the stop that was cancelled leaves
        # the cycle's protection as it was until they agree.
        ahead, agreed = outcomes(f"addition-ahead-of-its-snapshot-{tail}")[1:3]
        assert ahead["ok"]["differences"] == ["manual_increase", "position_mismatch"], ahead
        assert (ahead["ok"]["coverage"], ahead["ok"]["recorded"]["orders"]) == (None, 1), ahead
        steps = by_name[f"addition-ahead-of-its-snapshot-{tail}"]["steps"]
        judged = [step["holds"]["cycle"]["protection"] for step in steps if step["do"] == "reconcile"]
        assert judged == ["Protected", "Protected", "ProtectionUnknown"], judged
        assert (agreed["ok"]["coverage"], agreed["ok"]["in_step"]) == ("none", True), agreed
        # A report of a stop older than the store's own changes nothing,
        # and the order the stop became still says whose its fill is.
        working, late = outcomes(f"stop-report-older-than-the-stores-{tail}")[1:3]
        assert (working["ok"]["unowned_orders"], working["ok"]["recorded"]["orders"]) == (0, 1), working
        assert (late["ok"]["closed"], late["ok"]["recorded"]["orders"]) == ("StopLoss", 0), late
        # A listing older than what the store holds of a stop covers
        # nothing: the cycle is not called protected again on it.
        gone, listed, bare = outcomes(f"stop-listed-after-it-ended-{tail}")[1:4]
        assert (gone["ok"]["coverage"], gone["ok"]["recorded"]["orders"]) == ("none", 1), gone
        assert (listed["ok"]["coverage"], listed["ok"]["recorded"]["orders"]) == ("none", 0), listed
        assert (listed["ok"]["unowned_stops"], listed["ok"]["in_step"]) == (0, True), listed
        assert listed["ok"] == bare["ok"], (listed, bare)
        steps = by_name[f"stop-listed-after-it-ended-{tail}"]["steps"]
        judged = [step["holds"]["cycle"]["protection"] for step in steps if step["do"] == "reconcile"]
        assert judged == ["Protected", "ProtectionUnknown", "ProtectionUnknown", "ProtectionUnknown"], judged
        stale = [step for step in steps if step["do"] == "reconcile"][2]
        shown = [asked["answer"] for asked in stale["asked"] if asked["path"].endswith("openAlgoOrders")]
        assert shown and shown[0] and shown[0][0]["algoStatus"] == "NEW", shown
        moved = outcomes(f"stop-moved-by-its-operator-{tail}")[-1]["ok"]
        assert (moved["coverage"], moved["unowned_stops"]) == ("operators", 1), moved
    through = outcomes("sold-through-flat-linear-long")
    assert through[-2]["ok"]["closed"] == "Manual" and not through[-1]["ok"]["in_step"], through[-2:]
    assert through[-1]["ok"]["differences"] == ["unowned_position", "stop_left_open"], through[-1]
    again = outcomes("closed-and-opened-again-by-hand-inverse-short")
    assert (again[-2]["ok"]["closed"], again[-2]["ok"]["differences"]) == (None, ["unowned_position"]), again[-2]
    assert again[-1]["ok"]["closed"] == "Manual" and again[-1]["ok"]["in_step"], again[-1]
    kept = outcomes("past-what-binance-keeps-linear-long")[-1]["ok"]
    assert kept["accounting"] == {"status": "Provisional", "gaps": ["history_expired", "open", "ledger_unread"]}


def check_document(fixture):
    check_ledger(fixture["ledger_cases"])
    check_events(fixture["event_cases"])
    check_accounting(fixture["accounting_cases"])
    check_scenarios(fixture["scenarios"])
    for line in ("linear", "inverse"):
        # A key outlives two of its renewals, and a connection is ended
        # before Binance would end it.
        assert 2 * KEEP_EVERY_MS <= KEY_HELD_MS and LIFETIME_MS < 24 * HOUR
        assert REQUESTS[line]["listen_key"]["path"] == CLOSE_KEY[line]


# --- What the hosts themselves say -----------------------------------------

# How a probe names itself, and how long it waits for an answer.
AGENT = "recovery-probe/1"
TIMEOUT_SECONDS = 20
# A key nobody was given: sixty-four characters, as a key has.
NO_KEY_AT_ALL = "x" * 64


def probe_stream(url):
    """Opens a WebSocket at `url` and answers the status of the handshake,
    and what came in the few seconds after it: a close with its code,
    `silence`, or what else."""
    parts = urllib.parse.urlsplit(url)
    key = base64.b64encode(os.urandom(16)).decode()
    request = (f"GET {parts.path} HTTP/1.1\r\nHost: {parts.hostname}\r\nUpgrade: websocket\r\n"
               f"Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n"
               f"User-Agent: {AGENT}\r\n\r\n")
    with socket.create_connection((parts.hostname, 443), timeout=TIMEOUT_SECONDS) as raw:
        with ssl.create_default_context().wrap_socket(raw, server_hostname=parts.hostname) as secure:
            secure.sendall(request.encode())
            head = b""
            while b"\r\n\r\n" not in head:
                more = secure.recv(4096)
                if not more:
                    break
                head += more
            status = int(head.split(b" ", 2)[1]) if head.startswith(b"HTTP/") else None
            if status != 101:
                return status, "refused"
            secure.settimeout(5)
            try:
                frame = head.split(b"\r\n\r\n", 1)[1] or secure.recv(4096)
            except (socket.timeout, TimeoutError):
                return status, "silence"
            if not frame:
                return status, "ended"
            if frame[0] & 0x0F == 0x8:
                code = int.from_bytes(frame[2:4], "big") if len(frame) >= 4 else None
                return status, f"close {code}"
            return status, {0x1: "text", 0x9: "ping"}.get(frame[0] & 0x0F, "other")


def record(path):
    """Asks each host, without a key and for nothing but a refusal, whether
    it serves the paths the cases use, and opens each stream host's account
    route under a key nobody was given. A refused key is the evidence that
    a host serves a path, and a 404 that it has none; a stream host that
    takes the connection serves the route, and one that does not
    contradicts the transcription as well."""
    said, streams, wrong = [], [], []
    for (line, environment), (host, stream) in HOSTS.items():
        asked = [(REQUESTS[line][role]["method"], REQUESTS[line][role]["path"]) for role in PROBED]
        asked += [("DELETE", CLOSE_KEY[line]), ("GET", REQUESTS[line]["income"]["path"].replace("income", "noSuchPath"))]
        for method, at in asked:
            request = urllib.request.Request(host + at, headers={"User-Agent": AGENT}, method=method)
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
            said.append({"line": line, "environment": environment, "host": host, "method": method, "path": at,
                         "status": status, "code": code, "served": served})
            if served != (not at.endswith("noSuchPath")) or (not served and status != 404):
                wrong.append(f"{method} {host}{at} answered {status} {code}")
        url = stream + STREAM_PATHS[line] + NO_KEY_AT_ALL
        try:
            status, then = probe_stream(url)
        except OSError as failure:
            status, then = None, type(failure).__name__
        streams.append({"line": line, "environment": environment, "url": url, "status": status, "then": then})
        if status != 101:
            wrong.append(f"{url} answered its handshake with {status}: {then}")
    with open(path, "w", encoding="utf-8", newline="\n") as handle:
        json.dump({"read": READ, "note": "What each futures host answers, without a key, at the paths of its "
                   "income records and of an account's stream key, and at a path it does not have: a refused key "
                   "(401, -2014) says the host serves the path, and a 404 that it has none. And what each stream "
                   "host does with a connection to its account route under a key nobody was given: the status "
                   "of the handshake, and what came in the five seconds after it.",
                   "asked": said, "streams": streams}, handle, indent=1)
        handle.write("\n")
    for line in wrong:
        print(f"contradicted: {line}", file=sys.stderr)
    return 1 if wrong else 0


def dump(fixture, path):
    with open(path, "w", encoding="utf-8", newline="\n") as handle:
        json.dump(fixture, handle, indent=1, ensure_ascii=False)
        handle.write("\n")


def load(path):
    with open(path, encoding="utf-8") as handle:
        return json.load(handle)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--write", help="write the fixture here")
    parser.add_argument("--record", help="ask the hosts which paths they serve, and write what they said here")
    args = parser.parse_args()
    fixture = document(load(ERRORS), load(RECORDED))
    check_document(fixture)
    if args.write:
        dump(fixture, args.write)
    print(f"{len(fixture['ledger_cases'])} ledger cases, {len(fixture['event_cases'])} event cases, "
          f"{len(fixture['accounting_cases'])} accounting cases, {len(fixture['scenarios'])} scenarios")
    if args.record:
        return record(args.record)
    return 0


if __name__ == "__main__":
    sys.exit(main())
