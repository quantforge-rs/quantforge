#!/usr/bin/env python3
"""What Binance's futures answer when asked for an instrument, a price, an
account, a position or a leverage, and what the shared futures contract
holds of each answer: an independent model of the adapter's reads.

It writes the cases the Rust adapter is held to:

    python3 -I spikes/futures-contract/account_cases.py --write tests/fixtures/binance_futures_account_cases.json

and, on its own, what Binance's public hosts answered on one day:

    python3 -I spikes/futures-contract/account_cases.py --record spikes/futures-contract/account-YYYY-MM-DD.json

A case is one call of a port: the requests it must send, in order, each with
the answer Binance gives, and what the call must come to. The answers to
public requests are the recording's, as the hosts gave them. The answers to
signed ones follow the response examples of Binance's pages, since no key
was used: the fields and their spellings are the pages', and the figures are
made up to fit each other. Nothing here is a credential, and no row comes
from the Rust.

`--record` asks for public data alone, unsigned and without an API key. It
also asks each host for the paths a key would be needed for, to learn from
the refusal whether the host serves them at all, and exits non-zero where a
host contradicts what the cases take for granted, or answers with what says
neither, as a rate limit does.

Standard library only. Run it with `python3 -I`, from the repository root.
"""

import argparse
import collections
import datetime
import decimal
import json
import re
import sys
import urllib.error
import urllib.parse
import urllib.request

FIXTURE_FORMAT = 1

READ = "2026-12-28"

# The recording the cases take their public answers from.
RECORD = "spikes/futures-contract/account-2026-12-28.json"

# What the other oracle of this directory says each error code means.
ERRORS = "tests/fixtures/binance_futures_errors.json"

CATALOG = "https://developers.binance.com/en/docs/catalog/"
USDM = CATALOG + "core-trading-derivatives-trading-usd-s-m-futures/api/rest-api/"
COINM = CATALOG + "core-trading-derivatives-trading-coin-m-futures/api/rest-api/"

# Each page that was read, and what it gives here. None states a day it was
# last modified.
PAGES = [
    (USDM + "market-data", "exchangeInfo, premiumIndex, ticker/bookTicker and assetIndex of USD-M"),
    (USDM + "account", "balance, account, accountConfig, symbolConfig, leverageBracket and commissionRate of USD-M"),
    (USDM + "trade", "positionRisk, leverage, openOrders and openAlgoOrders of USD-M"),
    (USDM + "portfolio-margin-endpoints", "pmAccountInfo, which names no answer for an account without portfolio margin"),
    (COINM + "market-data", "exchangeInfo, premiumIndex and ticker/bookTicker of COIN-M"),
    (COINM + "account", "balance, account, positionSide/dual, leverageBracket and commissionRate of COIN-M"),
    (COINM + "trade", "positionRisk, leverage, openOrders and openAlgoOrders of COIN-M"),
    (CATALOG + "core-trading-wallet/api/rest-api/account", "account/info, whose isPortfolioMarginRetailEnabled is the account's kind"),
    ("https://developers.binance.com/docs/wallet/general-info", "the wallet API's host, and its request weight of 12000 a minute by IP"),
]

# Binance's own client, whose endpoint definitions link the pages above and
# whose tests carry each page's response example: the examples were taken
# from it, at this commit.
CONNECTOR = {
    "repository": "https://github.com/binance/binance-connector-python",
    "commit": "4a34b44f75c38919b5f0e01988727b61146e313b",
}

# Where each line is asked, by what the adapter reads there, with the request
# weight its page states: for one symbol where the weight depends on it.
PATHS = {
    "linear": {
        "instruments": ("fapi/v1/exchangeInfo", 1),
        "mark": ("fapi/v1/premiumIndex", 1),
        "book": ("fapi/v1/ticker/bookTicker", 2),
        "usd_index": ("fapi/v1/assetIndex", 1),
        "balance": ("fapi/v3/balance", 5),
        "positions": ("fapi/v3/positionRisk", 5),
        "account": ("fapi/v3/account", 5),
        "modes": ("fapi/v1/accountConfig", 5),
        "symbol_config": ("fapi/v1/symbolConfig", 5),
        "brackets": ("fapi/v1/leverageBracket", 1),
        "fees": ("fapi/v1/commissionRate", 20),
        "leverage": ("fapi/v1/leverage", 1),
        "open_orders": ("fapi/v1/openOrders", 1),
        "open_stops": ("fapi/v1/openAlgoOrders", 1),
    },
    "inverse": {
        "instruments": ("dapi/v1/exchangeInfo", 1),
        "mark": ("dapi/v1/premiumIndex", 10),
        "book": ("dapi/v1/ticker/bookTicker", 2),
        "usd_index": ("dapi/v1/premiumIndex", 10),
        "balance": ("dapi/v1/balance", 1),
        "positions": ("dapi/v1/positionRisk", 1),
        "account": ("dapi/v1/account", 5),
        "modes": ("dapi/v1/positionSide/dual", 30),
        "symbol_config": None,
        "brackets": ("dapi/v2/leverageBracket", 1),
        "fees": ("dapi/v1/commissionRate", 20),
        "leverage": ("dapi/v1/leverage", 1),
        "open_orders": ("dapi/v1/openOrders", 1),
        "open_stops": ("dapi/v1/openAlgoOrders", 1),
    },
}

# The wallet API's read of an account's kind, and the host that serves it in
# each environment: the demo system has none.
ACCOUNT_INFO = {
    "path": "sapi/v1/account/info",
    "weight": 1,
    "hosts": {"mainnet": "https://api.binance.com/", "demo": None},
}

EXCHANGE = {"linear": "BinanceLinear", "inverse": "BinanceInverse"}
ENVIRONMENT = {"mainnet": "Mainnet", "demo": "Demo"}

# 2100-12-25T08:00:00Z: where Binance dates the delivery of a perpetual that
# is not to be delisted.
NO_DELIVERY_MS = 4133404800000

# What the clock of a case reads before any answer, and how far each answer
# moves it on: so that a time a call stamps says after which answer it was
# read.
NOW_MS = 1800000020000
TICK_MS = 1000

NOTE = (
    "What Binance's futures answer each read with, and what the shared contract holds of it, by "
    "spikes/futures-contract/account_cases.py. Public answers are the hosts' own, recorded unsigned on "
    "the day `recorded` names; signed ones follow the response examples of the pages read on the day "
    "`read` names, with made-up figures. A case's clock reads `now_ms` before any answer and "
    "`tick_ms` more after each answer but a clock's. Nothing here is a credential, and no row comes "
    "from the Rust."
)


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
    exact = format(decimal.Decimal(value), "f")
    return exact.lstrip("-") if decimal.Decimal(value) == 0 else exact


def magnitude(value):
    return amount(value).lstrip("-")


def is_zero(value):
    return decimal.Decimal(amount(value)) == 0


def is_negative(value):
    return decimal.Decimal(amount(value)) < 0


def whole(value):
    """A whole JSON number, as leverage, a contract size and a cap are."""
    if isinstance(value, bool) or not isinstance(value, int) or value < 0:
        raise Unreadable(f"{value!r} is no whole number")
    return str(value)


def price(value):
    """A price above zero, or none where Binance writes 0."""
    return None if is_zero(value) else amount(value)


def asset(code):
    if not isinstance(code, str) or not code.strip() or any(c.isspace() for c in code):
        raise Unreadable(f"{code!r} is no asset")
    return "".join(c.upper() if c.isascii() else c for c in code)


def money(value, code):
    return {"amount": amount(value), "asset": asset(code)}


def quantity(line, value):
    exact = amount(value)
    if is_negative(exact):
        raise Unreadable(f"a quantity of {exact}")
    if line == "inverse":
        if decimal.Decimal(exact) != decimal.Decimal(exact).to_integral_value():
            raise Unreadable(f"{exact} is no count of whole contracts")
        return {"Contracts": exact}
    return {"Base": exact}


def leverage(value):
    if decimal.Decimal(value) < 1:
        raise Unreadable(f"a leverage of {value}")
    return value


def instrument_id(line, symbol, settle):
    return {"exchange": EXCHANGE[line], "symbol": symbol, "settle": asset(settle)}


# The model: what each answer is in the shared contract.


def instrument(line, row, observed_at_ms):
    """One row of exchangeInfo as an instrument, or Unreadable."""
    kind = row["contractType"]
    perpetual = kind in ("PERPETUAL", "TRADIFI_PERPETUAL")
    contract = {"PERPETUAL": "Perpetual", "TRADIFI_PERPETUAL": "TradFiPerpetual"}.get(
        kind, {"Dated": {"delivery_ms": row["deliveryDate"]}})
    word = row.get("status") if line == "linear" else row.get("contractStatus")
    if word is None:
        raise Unreadable("no status")
    filters = {item["filterType"]: item for item in row["filters"]}
    lot, market = filters["LOT_SIZE"], filters["MARKET_LOT_SIZE"]
    tick = price(filters["PRICE_FILTER"]["tickSize"])
    if tick is None or is_negative(tick):
        raise Unreadable("a tick of zero")
    quote, base, settle = asset(row["quoteAsset"]), asset(row["baseAsset"]), asset(row["marginAsset"])
    spec = {
        "id": instrument_id(line, row["symbol"], settle),
        "base": base,
        "quote": quote,
        "contract": contract,
        "status": "Trading" if word == "TRADING" else {"Other": word},
        "delist_at_ms": row["deliveryDate"] if perpetual and row["deliveryDate"] < NO_DELIVERY_MS else None,
        "inverse": None,
        "tick": tick,
        "step": quantity(line, lot["stepSize"]),
        "market_step": quantity(line, market["stepSize"]),
        "min_qty": quantity(line, lot["minQty"]),
        "market_min_qty": quantity(line, market["minQty"]),
        "market_max_qty": quantity(line, market["maxQty"]),
        "min_notional": None,
        "leverage": None,
        "observed_at_ms": observed_at_ms,
    }
    if line == "inverse":
        face = whole(row["contractSize"])
        if face == "0" or settle != base:
            raise Unreadable("an inverse contract settles in its base coin, at a face value")
        spec["inverse"] = {"face_value": face, "source": "Metadata"}
    elif "MIN_NOTIONAL" in filters:
        spec["min_notional"] = money(filters["MIN_NOTIONAL"]["notional"], quote)
    unit = "Contracts" if line == "inverse" else "Base"
    steps = [decimal.Decimal(spec[name][unit]) for name in ("step", "market_step")]
    least, most = (decimal.Decimal(spec[name][unit]) for name in ("market_min_qty", "market_max_qty"))
    if min(steps) <= 0 or least > most:
        raise Unreadable("a step of zero, or a market minimum above the maximum")
    return spec


def universe(spec):
    """Universe rule 1 (ADR 0002 section 3): kept, or why not."""
    if spec["contract"] == "TradFiPerpetual":
        return "tradfi"
    if spec["contract"] != "Perpetual":
        return "dated"
    if spec["status"] != "Trading":
        return "not_trading"
    if spec["id"]["exchange"] == EXCHANGE["linear"] and spec["id"]["settle"] != "USDT":
        return "not_usdt_settled"
    return "kept"


def margin_mode(word):
    modes = {"CROSSED": "Cross", "CROSS": "Cross", "ISOLATED": "Isolated"}
    if not isinstance(word, str) or word.upper() not in modes:
        raise Unreadable(f"a margin type {word!r}")
    return modes[word.upper()]


def position_mode(dual):
    if not isinstance(dual, bool):
        raise Unreadable("no dualSidePosition")
    return "Hedge" if dual else "OneWay"


def one_way(rows):
    """Refuses the rows of an account in hedge mode."""
    if any(row["positionSide"] != "BOTH" for row in rows):
        raise Unreadable("a row of one side: the account is in hedge mode")


def position(instrument, mode, figures, observed_at_ms):
    """A position snapshot. `figures` is None where Binance lists no row."""
    line = "inverse" if instrument["exchange"] == EXCHANGE["inverse"] else "linear"
    settle = instrument["settle"]
    held = figures is not None and not is_zero(figures["amount"])
    exposure = None
    if held:
        entry = price(figures["entry"])
        if entry is None:
            raise Unreadable("an open position without an entry price")
        exposure = {
            "side": "Short" if is_negative(figures["amount"]) else "Long",
            "size": quantity(line, magnitude(figures["amount"])),
            "entry_price": entry,
        }
    if not held:
        liquidation = {"Unavailable": "NoPosition"}
    elif price(figures["liquidation"]) is None:
        liquidation = {"Unavailable": "ReportedZero"}
    else:
        liquidation = {"Price": price(figures["liquidation"])}
    stated = lambda name: None if figures is None or figures[name] is None else money(figures[name], settle)
    notional = None if figures is None or figures["notional"] is None else money(magnitude(figures["notional"]), settle)
    return {
        "instrument": instrument,
        "exposure": exposure,
        "notional": notional,
        "leverage": mode["leverage"],
        "margin_mode": mode["margin_mode"],
        "mark_price": None if figures is None else price(figures["mark"]),
        "liquidation": liquidation,
        "unrealized_pnl": stated("unrealized"),
        "margin": stated("margin"),
        "observed_at_ms": observed_at_ms,
    }


def linear_figures(row, mode):
    return {
        "amount": row["positionAmt"],
        "entry": row["entryPrice"],
        "mark": row["markPrice"],
        "liquidation": row["liquidationPrice"],
        "unrealized": row["unRealizedProfit"],
        "notional": row["notional"],
        "margin": row["isolatedMargin"] if mode["margin_mode"] == "Isolated" else row["positionInitialMargin"],
    }


def inverse_figures(row, mode, held):
    """A COIN-M row, with what the account's own list says of the symbol."""
    notional = row.get("notionalValue", held["notionalValue"] if held else None)
    if mode["margin_mode"] == "Isolated":
        margin = row["isolatedMargin"]
    else:
        margin = held["positionInitialMargin"] if held else None
    return {
        "amount": row["positionAmt"],
        "entry": row["entryPrice"],
        "mark": row["markPrice"],
        "liquidation": row["liquidationPrice"],
        "unrealized": row["unRealizedProfit"],
        "notional": notional,
        "margin": margin,
    }


def inverse_mode(row):
    return {"leverage": leverage(amount(row["leverage"])), "margin_mode": margin_mode(row["marginType"])}


def linear_mode(configs, symbol):
    found = [config for config in configs if config["symbol"] == symbol]
    modes = [{"leverage": leverage(whole(config["leverage"])), "margin_mode": margin_mode(config["marginType"])}
             for config in configs]
    if not found:
        raise Refusal("unknown_symbol")
    return modes[configs.index(found[0])]


def arming(kind=None, position_mode=None):
    """What ADR 0002 section 4 refuses an account for before it arms."""
    if kind == "PortfolioMargin":
        return "portfolio_margin"
    if kind is not None and kind != "Standard":
        return "unsupported_account"
    if position_mode == "Hedge":
        return "hedge_mode"
    return None


# The venue of a case: the answers it gives, and what was asked of it.


class Venue:
    def __init__(self, line, environment, answers, errors):
        self.line, self.environment = line, environment
        self.answers = list(answers)
        self.errors = errors
        self.asked = []

    def clock(self):
        return NOW_MS + TICK_MS * len(self.asked)

    def ask(self, role, params=(), signed=True, method="GET"):
        if role == "account_info":
            host, path = "account_info", ACCOUNT_INFO["path"]
        else:
            host, path = "rest", PATHS[self.line][role][0]
        query = "&".join(f"{name}={urllib.parse.quote(value, safe='-._~')}" for name, value in params)
        for index, given in enumerate(self.answers):
            if (given["method"], given["path"], given["query"]) == (method, path, query):
                del self.answers[index]
                break
        else:
            raise AssertionError(f"the case answers no {method} {path}?{query}")
        self.asked.append({
            "host": host, "method": method, "path": "/" + path, "query": query, "signed": signed,
            "status": given["status"], "answer": given["answer"],
        })
        if given["status"] == 200:
            return given["answer"]
        raise Refusal(self.kind_of(host, given))

    def kind_of(self, host, given):
        """What a refusal means: the kind its line's error page gives the code,
        and for a server error, which its status and wording decide on both
        lines, the kind the errors' own oracle gives that answer. The wallet
        API refuses in Spot's codes, of which the cases use one."""
        body = given["answer"]
        if given["status"] >= 500:
            kinds = [answer["kind"] for answer in self.errors["answers"]
                     if answer["status"] == given["status"] and says(answer["body"], body)]
            assert len(kinds) == 1, "a 5xx the errors' oracle does not model"
            return kinds[0]
        assert given["status"] in (400, 401), "a refusal the cases do not model"
        if host == "account_info":
            assert (given["status"], body["code"]) == (401, -2015), "a wallet refusal the cases do not model"
            return "unauthorized"
        for code, _, _, kind in self.errors["codes"][self.line]:
            if code == body["code"]:
                return kind
        raise AssertionError(f"{self.line}'s page lists no {body['code']}")

    def public(self, role, params=()):
        return self.ask(role, params, signed=False)


def says(text, body):
    """Whether `text`, an answer's body as it was sent, is the JSON `body`."""
    try:
        return json.loads(text) == body
    except ValueError:
        return False


def by_symbol(instrument):
    return [("symbol", instrument["symbol"])]


def line_of(instrument, venue):
    if instrument["exchange"] != EXCHANGE[venue.line]:
        raise Refusal("invalid_request")
    return venue.line


# The calls: what each asks, in order, and what it comes to.


def call_instruments(venue):
    listing = venue.public("instruments")
    observed = venue.clock()
    kept, left_out = [], []
    for row in listing["symbols"]:
        try:
            kept.append(instrument(venue.line, row, observed))
        except Unreadable:
            left_out.append(row["symbol"])
    if left_out and not kept:
        raise Unreadable("no instrument of the listing can be read")
    return {"ok": kept, "left_out": left_out, "universe": {spec["id"]["symbol"]: universe(spec) for spec in kept}}


def one_of(rows, symbol):
    rows = rows if isinstance(rows, list) else [rows]
    found = [row for row in rows if row["symbol"] == symbol]
    if not found:
        raise Unreadable(f"no row of {symbol}")
    return found[0]


def call_prices(venue, instrument):
    line_of(instrument, venue)
    mark = venue.public("mark", by_symbol(instrument))
    book = venue.public("book", by_symbol(instrument))
    quoted = venue.clock()
    mark, book = one_of(mark, instrument["symbol"]), one_of(book, instrument["symbol"])
    if price(mark["markPrice"]) is None:
        raise Unreadable("a mark price of zero")
    return {"ok": {
        "instrument": instrument,
        "mark": price(mark["markPrice"]),
        "index": price(mark["indexPrice"]),
        "marked_at_ms": mark["time"],
        "bid": price(book["bidPrice"]),
        "ask": price(book["askPrice"]),
        "quoted_at_ms": quoted,
    }}


def call_usd_index(venue, code):
    name = asset(code) + "USD"
    if venue.line == "linear":
        rows = venue.public("usd_index", [("symbol", name)])
        rows = rows if isinstance(rows, list) else [rows]
        rows = [(row["time"], row["index"]) for row in rows if row["symbol"] == name]
        source = f"{name} asset index"
    else:
        rows = venue.public("usd_index", [("pair", name)])
        rows = [(row["time"], row["indexPrice"]) for row in rows if row.get("pair") == name]
        source = f"{name} index price"
    if not rows:
        raise Unreadable(f"no index {name}")
    newest = rows[0]
    for row in rows[1:]:
        if row[0] > newest[0]:
            newest = row
    if price(newest[1]) is None:
        raise Unreadable("an index of zero")
    return {"ok": {"asset": asset(code), "price": price(newest[1]), "source": source, "observed_at_ms": newest[0]}}


def owner(venue, balances, confirmed):
    aliases = sorted({row["accountAlias"] for row in balances if row["accountAlias"]})
    if len(aliases) != 1:
        # No case reads an account by the fingerprint of its key.
        raise Unreadable("the balances name no one account")
    if any(c.isspace() for c in aliases[0]):
        raise Unreadable("no account id")
    if aliases[0] != confirmed:
        raise Refusal("unauthorized")
    return {"venue": "Binance", "environment": ENVIRONMENT[venue.environment],
            "venue_account_id": {"Venue": aliases[0]}}


def call_account(venue, confirmed):
    balances = venue.ask("balance")
    observed = venue.clock()
    if not isinstance(balances, list) or any("accountAlias" not in row for row in balances):
        raise Unreadable("no balances")
    account = owner(venue, balances, confirmed)
    wallets = [{"balance": money(row["balance"], row["asset"]),
                "available": money(row["availableBalance"], row["asset"])} for row in balances]
    per_asset = [{"scope": {"Asset": wallet["available"]["asset"]}, "available": wallet["available"]}
                 for wallet in wallets]
    if venue.line == "inverse":
        pooled, pools = None, per_asset
    else:
        modes = venue.ask("modes")
        position_mode(modes.get("dualSidePosition"))
        pooled = modes.get("multiAssetsMargin")
        if not isinstance(pooled, bool):
            raise Unreadable("no multiAssetsMargin")
        pools = per_asset
        if pooled:
            pools = [{"scope": "AccountUsd", "available": money(venue.ask("account")["availableBalance"], "USD")}]
    kind = "Standard"
    if ACCOUNT_INFO["hosts"][venue.environment] is not None:
        flag = venue.ask("account_info").get("isPortfolioMarginRetailEnabled")
        if not isinstance(flag, bool):
            raise Unreadable("the wallet api does not say the kind")
        kind = "PortfolioMargin" if flag else "Standard"
    return {"ok": {"account": account, "kind": kind, "multi_asset_margin": pooled, "wallets": wallets,
                   "pools": pools, "observed_at_ms": observed}, "arming": arming(kind=kind)}


def by_margin_asset(instrument):
    return [("marginAsset", instrument["settle"])]


def call_position(venue, instrument):
    symbol = instrument["symbol"]
    if line_of(instrument, venue) == "linear":
        rows = venue.ask("positions", by_symbol(instrument))
        one_way(rows)
        observed = venue.clock()
        mode = linear_mode(venue.ask("symbol_config", by_symbol(instrument)), symbol)
        row = next((row for row in rows if row["symbol"] == symbol), None)
        if row is not None and asset(row["marginAsset"]) != instrument["settle"]:
            raise Refusal("invalid_request")
        figures = None if row is None else linear_figures(row, mode)
        return {"ok": position(instrument, mode, figures, observed)}
    rows = venue.ask("positions", by_margin_asset(instrument))
    one_way(rows)
    observed = venue.clock()
    row = next((row for row in rows if row["symbol"] == symbol), None)
    if row is None:
        raise Refusal("unknown_symbol")
    held = next((held for held in venue.ask("account")["positions"]
                 if (held["symbol"], held["positionSide"]) == (symbol, "BOTH")), None)
    mode = inverse_mode(row)
    return {"ok": position(instrument, mode, inverse_figures(row, mode, held), observed)}


def call_positions(venue):
    rows = venue.ask("positions")
    one_way(rows)
    observed = venue.clock()
    open_rows = [row for row in rows if not is_zero(row["positionAmt"])]
    if not open_rows:
        return {"ok": []}
    out = []
    if venue.line == "linear":
        configs = venue.ask("symbol_config")
        for row in open_rows:
            mode = linear_mode(configs, row["symbol"])
            listed = instrument_id("linear", row["symbol"], row["marginAsset"])
            out.append(position(listed, mode, linear_figures(row, mode), observed))
        return {"ok": out}
    account = venue.ask("account")["positions"]
    settles = {row["symbol"]: row["marginAsset"] for row in venue.public("instruments")["symbols"]}
    for row in open_rows:
        if row["symbol"] not in settles:
            raise Unreadable(f"{row['symbol']} is not listed")
        held = next((held for held in account
                     if (held["symbol"], held["positionSide"]) == (row["symbol"], "BOTH")), None)
        mode = inverse_mode(row)
        listed = instrument_id("inverse", row["symbol"], settles[row["symbol"]])
        out.append(position(listed, mode, inverse_figures(row, mode, held), observed))
    return {"ok": out}


def mode_of(venue, instrument):
    """An instrument's leverage and margin type, in either position mode."""
    if line_of(instrument, venue) == "linear":
        return linear_mode(venue.ask("symbol_config", by_symbol(instrument)), instrument["symbol"])
    rows = venue.ask("positions", by_margin_asset(instrument))
    rows = [row for row in rows if row["symbol"] == instrument["symbol"]]
    if not rows:
        raise Refusal("unknown_symbol")
    return inverse_mode(rows[0])


def call_instrument_settings(venue, instrument):
    mode = mode_of(venue, instrument)
    mode_now = position_mode(venue.ask("modes").get("dualSidePosition"))
    settings = {"instrument": instrument, "position_mode": mode_now, **mode}
    return {"ok": settings, "arming": arming(position_mode=mode_now)}


def call_leverage_brackets(venue, instrument):
    line = line_of(instrument, venue)
    listed = venue.ask("brackets", by_symbol(instrument))
    listed = one_of(listed, instrument["symbol"])
    cap = "qtyCap" if line == "inverse" else "notionalCap"
    return {"ok": [{"max_leverage": leverage(whole(tier["initialLeverage"])),
                    "cap": {"amount": whole(tier.get(cap)), "asset": instrument["settle"]}}
                   for tier in listed["brackets"]]}


def call_fee_rates(venue, instrument):
    line_of(instrument, venue)
    rates = venue.ask("fees", by_symbol(instrument))
    if rates["symbol"] != instrument["symbol"]:
        raise Unreadable("another symbol's rates")
    return {"ok": {"maker": amount(rates["makerCommissionRate"]), "taker": amount(rates["takerCommissionRate"])}}


def call_set_leverage(venue, instrument, asked):
    line_of(instrument, venue)
    if decimal.Decimal(asked) != decimal.Decimal(asked).to_integral_value():
        raise Refusal("invalid_request")
    tiers = call_leverage_brackets(venue, instrument)["ok"]
    if not tiers:
        raise Unreadable("no bracket")
    if decimal.Decimal(asked) > max(decimal.Decimal(tier["max_leverage"]) for tier in tiers):
        raise Refusal("invalid_request")
    # A conditional order can only become an order, and an order a position.
    # Asked for in that order, one that moves on between two answers is met
    # by the later answer, so the three say that the symbol is flat with no
    # order open as the last one comes, unless an order was placed meanwhile.
    for role in ("open_stops", "open_orders"):
        listed = venue.ask(role, by_symbol(instrument))
        if not isinstance(listed, list):
            raise Unreadable("no list of orders")
        if listed:
            raise Refusal("invalid_request")
    if call_position(venue, instrument)["ok"]["exposure"] is not None:
        raise Refusal("invalid_request")
    change = by_symbol(instrument) + [("leverage", str(int(decimal.Decimal(asked))))]
    unknown = None
    try:
        answer = venue.ask("leverage", change, method="POST")
        if not isinstance(answer, dict) or answer.get("symbol") != instrument["symbol"]:
            raise Unreadable("another symbol's leverage, or none")
        if decimal.Decimal(whole(answer.get("leverage"))) != decimal.Decimal(asked):
            raise Refusal("rejected")
    except Unreadable:
        # Binance answered, and not with a refusal: the change may stand.
        unknown = Refusal("outcome_unknown")
    except Refusal as refusal:
        if refusal.kind != "outcome_unknown":
            raise
        unknown = refusal
    try:
        held = mode_of(venue, instrument)["leverage"]
    except (Refusal, Unreadable):
        # The change may stand, whatever its answer was: a reading that failed
        # says nothing of it, and its own kind would say that nothing was done.
        raise Refusal("outcome_unknown")
    if decimal.Decimal(held) == decimal.Decimal(asked):
        return {"ok": held}
    raise unknown if unknown else Refusal("rejected")


CALLS = {
    "instruments": lambda venue, case: call_instruments(venue),
    "prices": lambda venue, case: call_prices(venue, case["instrument"]),
    "usd_index": lambda venue, case: call_usd_index(venue, case["asset"]),
    "account": lambda venue, case: call_account(venue, case["account"]),
    "position": lambda venue, case: call_position(venue, case["instrument"]),
    "positions": lambda venue, case: call_positions(venue),
    "instrument_settings": lambda venue, case: call_instrument_settings(venue, case["instrument"]),
    "leverage_brackets": lambda venue, case: call_leverage_brackets(venue, case["instrument"]),
    "fee_rates": lambda venue, case: call_fee_rates(venue, case["instrument"]),
    "set_leverage": lambda venue, case: call_set_leverage(venue, case["instrument"], case["leverage"]),
}

# The cases.

# The instruments of each listing the recording keeps whole: the reference
# contracts, one of each kind rule 1 refuses, and the ones that read oddly.
RECORDED_SYMBOLS = {
    "linear mainnet": ["BTCUSDT", "SOLUSDT", "币安人生USDT", "TSLAUSDT", "XAUUSDT", "OMGUSDT", "BTCUSDC",
                       "ETHBTC", "GAIBUSDT", "BTCDOMUSDT", "BTCUSDT_270326"],
    "linear demo": ["BTCUSDT", "ELSAUSDT", "FLMUSDT", "BTCUSDT_250627", "BSBUSDT_260618", "EPICUSDT",
                    "EFGUSDT"],
    "inverse mainnet": ["BTCUSD_PERP", "ETHUSD_PERP", "BTCUSD_270326"],
    "inverse demo": ["BTCUSD_PERP", "ETHUSD_PERP", "ALGOUSD_PERP", "BTCUSD_260626"],
}

D = decimal.Decimal

# The accounts of the cases, by the alias Binance gives each.
FIRST, SECOND = "SgsR", "FzFz"

UNKNOWN = {"code": -1000, "msg": "Unknown error, please check your request or try again later."}

# A 503 Binance's pages call a failure: nothing was done.
NOT_DONE = {"code": 0, "msg": "Service Unavailable."}

# A key Binance no longer takes.
NO_KEY = {"code": -2015, "msg": "Invalid API-key, IP, or permissions for action."}


def places(value, count=8):
    return format(D(value).quantize(D(1).scaleb(-count), rounding=decimal.ROUND_HALF_EVEN), "f")


def given(line, role, body, params=(), status=200, method="GET"):
    """One answer of a case's venue, to the request `role` names on `line`."""
    path = ACCOUNT_INFO["path"] if role == "account_info" else PATHS[line][role][0]
    query = "&".join(f"{name}={urllib.parse.quote(value, safe='-._~')}" for name, value in params)
    return {"method": method, "path": path, "query": query, "status": status, "answer": body}


def held(line, symbol, settle):
    return instrument_id(line, symbol, settle)


def symbol_of(name):
    return [("symbol", name)]


# What each signed endpoint answers, as its page's example has it.


def um_balance(alias, code, balance, available, margin_available=True):
    return {"accountAlias": alias, "asset": code, "balance": balance, "crossWalletBalance": balance,
            "crossUnPnl": "0.00000000", "availableBalance": available, "maxWithdrawAmount": available,
            "marginAvailable": margin_available, "updateTime": 1617939110373}


def cm_balance(alias, code, balance, available):
    return {"accountAlias": alias, "asset": code, "balance": balance, "withdrawAvailable": available,
            "crossWalletBalance": balance, "crossUnPnl": "0.00000000", "availableBalance": available,
            "updateTime": 1592468353979}


def um_config(dual, pooled):
    return {"feeTier": 0, "canTrade": True, "canDeposit": True, "canWithdraw": True, "dualSidePosition": dual,
            "updateTime": 0, "multiAssetsMargin": pooled, "tradeGroupId": -1}


def um_account(available_usd):
    return {"totalInitialMargin": "205.18548000", "totalMaintMargin": "4.10370960",
            "totalWalletBalance": "15217.49259950", "totalUnrealizedProfit": "8.19060000",
            "totalMarginBalance": "15225.68319950", "totalPositionInitialMargin": "205.18548000",
            "totalOpenOrderInitialMargin": "0.00000000", "totalCrossWalletBalance": "15217.49259950",
            "totalCrossUnPnl": "8.19060000", "availableBalance": available_usd,
            "maxWithdrawAmount": available_usd, "assets": [], "positions": []}


def symbol_config(name, margin_type, times):
    return {"symbol": name, "marginType": margin_type, "isAutoAddMargin": False, "leverage": times,
            "maxNotionalValue": "1000000"}


def um_position(name, amt, entry, mark, liquidation, times, isolated, margin_asset="USDT", side="BOTH"):
    notional = D(amt) * D(mark)
    unrealized = D(amt) * (D(mark) - D(entry))
    wallet = abs(D(amt)) * D(entry) / times
    initial = abs(notional) / times
    return {"symbol": name, "positionSide": side, "positionAmt": amt, "entryPrice": entry,
            "breakEvenPrice": entry, "markPrice": places(mark), "unRealizedProfit": places(unrealized),
            "liquidationPrice": liquidation,
            "isolatedMargin": places(wallet + unrealized) if isolated else "0",
            "notional": places(notional), "marginAsset": margin_asset,
            "isolatedWallet": places(wallet) if isolated else "0", "initialMargin": places(initial),
            "maintMargin": places(abs(notional) * D("0.004")), "positionInitialMargin": places(initial),
            "openOrderInitialMargin": "0", "adl": 2, "bidNotional": "0", "askNotional": "0",
            "updateTime": 1720736417660}


def cm_position(name, amt, entry, mark, liquidation, times, margin_type, face, side="BOTH"):
    flat = D(amt) == 0
    unrealized = D(0) if flat else D(amt) * face * (1 / D(entry) - 1 / D(mark))
    wallet = D(0) if flat else abs(D(amt)) * face / D(entry) / times
    return {"symbol": name, "positionAmt": amt, "entryPrice": entry, "breakEvenPrice": entry,
            "markPrice": places(mark), "unRealizedProfit": places(unrealized), "liquidationPrice": liquidation,
            "leverage": str(times), "maxQty": "50", "marginType": margin_type,
            "isolatedMargin": places(wallet + unrealized) if margin_type == "isolated" else "0.00000000",
            "isAutoAddMargin": "false", "positionSide": side, "updateTime": 0}


def cm_held(name, amt, entry, mark, times, isolated, face, side="BOTH"):
    notional = D(0) if D(amt) == 0 else D(amt) * face / D(mark)
    unrealized = D(0) if D(amt) == 0 else D(amt) * face * (1 / D(entry) - 1 / D(mark))
    return {"symbol": name, "positionAmt": amt, "initialMargin": places(abs(notional) / times),
            "maintMargin": places(abs(notional) * D("0.004")), "unrealizedProfit": places(unrealized),
            "positionInitialMargin": places(abs(notional) / times), "openOrderInitialMargin": "0",
            "leverage": str(times), "isolated": isolated, "positionSide": side, "entryPrice": entry,
            "breakEvenPrice": entry, "maxQty": "50", "updateTime": 0, "notionalValue": places(notional)}


def cm_account(positions):
    return {"assets": [{"asset": "BTC", "walletBalance": "0.50000000", "unrealizedProfit": "0.00000000",
                        "marginBalance": "0.50000000", "maintMargin": "0.00000000",
                        "initialMargin": "0.00000000", "positionInitialMargin": "0.00000000",
                        "openOrderInitialMargin": "0.00000000", "maxWithdrawAmount": "0.48750000",
                        "crossWalletBalance": "0.50000000", "crossUnPnl": "0.00000000",
                        "availableBalance": "0.48750000", "updateTime": 1625474304765}],
            "positions": positions, "canDeposit": True, "canTrade": True, "canWithdraw": True, "feeTier": 2,
            "updateTime": 0}


def account_info(portfolio_margin):
    return {"vipLevel": 0, "isMarginEnabled": True, "isFutureEnabled": True, "isOptionsEnabled": True,
            "isPortfolioMarginRetailEnabled": portfolio_margin}


def um_brackets(name, tiers, coefficient=None):
    listed = {"symbol": name}
    if coefficient is not None:
        listed["notionalCoef"] = coefficient
    listed["brackets"] = [{"bracket": index + 1, "initialLeverage": times, "notionalCap": cap,
                           "notionalFloor": floor, "maintMarginRatio": ratio, "cum": cum}
                          for index, (times, floor, cap, ratio, cum) in enumerate(tiers)]
    return listed


def cm_brackets(name, tiers):
    return {"symbol": name, "brackets": [{"bracket": index + 1, "initialLeverage": times, "qtyCap": cap,
                                          "qtylFloor": floor, "maintMarginRatio": ratio, "cum": cum}
                                         for index, (times, floor, cap, ratio, cum) in enumerate(tiers)]}


ETH_TIERS = [(75, 0, 10000, 0.0065, 0), (50, 10000, 50000, 0.01, 35), (25, 50000, 250000, 0.02, 535)]
SOL_TIERS = [(100, 0, 5000, 0.005, 0), (75, 5000, 10000, 0.0065, 7.5), (50, 10000, 50000, 0.01, 42.5)]
BTC_COIN_TIERS = [(125, 0, 50, 0.004, 0), (100, 50, 250, 0.005, 0.05), (50, 250, 1000, 0.01, 1.3)]

# A row of the open orders, cut down to a few of its fields: the adapter
# counts the rows, and reads none.
OPEN_ORDER = {"orderId": 1917641, "symbol": "SOLUSDT", "status": "NEW", "type": "LIMIT", "side": "BUY",
              "positionSide": "BOTH", "price": "210.00", "origQty": "1.00", "executedQty": "0",
              "reduceOnly": False, "closePosition": False, "time": 1579276756075}
OPEN_STOP = {"algoId": 2146760, "symbol": "SOLUSDT", "algoType": "CONDITIONAL", "orderType": "STOP_MARKET",
             "algoStatus": "NEW", "side": "SELL", "positionSide": "BOTH", "triggerPrice": "200.00",
             "closePosition": True, "workingType": "MARK_PRICE", "priceProtect": False}

SOL = held("linear", "SOLUSDT", "USDT")
BTC = held("linear", "BTCUSDT", "USDT")
ADA = held("linear", "ADAUSDT", "USDT")
ETH = held("linear", "ETHUSDT", "USDT")
LIFE = held("linear", "币安人生USDT", "USDT")
BTC_COIN = held("inverse", "BTCUSD_PERP", "BTC")
ETH_COIN = held("inverse", "ETHUSD_PERP", "ETH")


def CASES(record):
    """Every case, before it is run: its call, and the answers of its venue."""
    cases = []

    def case(name, what, line, environment, call, venue, account=FIRST, **arguments):
        cases.append({"name": name, "what": what, "line": line, "environment": environment, "call": call,
                      "account": account, "venue": venue, **arguments})

    # Instruments, as each listing has them.
    for line, environment in REST:
        listing = record["listings"][f"{line} {environment}"]
        rows = [listing["rows"][symbol] for symbol in RECORDED_SYMBOLS[f"{line} {environment}"]]
        case(f"{line}-{environment}-instruments",
             f"The {line} contracts the recording keeps of {environment}'s listing, each as Binance listed it",
             line, environment, "instruments", [given(line, "instruments", {"symbols": rows})])
    case("instruments-none-of-which-can-be-read", "A listing whose every contract has a tick of zero is no listing",
         "linear", "demo", "instruments",
         [given("linear", "instruments", {"symbols": [record["listings"]["linear demo"]["rows"]["ELSAUSDT"]]})])
    with_notional = dict(record["listings"]["inverse mainnet"]["rows"]["BTCUSD_PERP"])
    with_notional["filters"] = with_notional["filters"] + [{"filterType": "MIN_NOTIONAL", "notional": "5"}]
    case("inverse-instrument-with-a-minimum-notional", "COIN-M's pages document no minimum notional: a filter "
         "of that name, whose unit no page states, is not read as one", "inverse", "mainnet", "instruments",
         [given("inverse", "instruments", {"symbols": [with_notional]})])
    case("instruments-of-an-empty-listing", "A listing of nothing is an empty list, and no error",
         "inverse", "demo", "instruments", [given("inverse", "instruments", {"symbols": []})])

    # Prices and the index a USD pool is measured at.
    for line, environment in REST:
        priced = record["prices"][f"{line} {environment}"]
        listed = held(line, PRICED[line], "USDT" if line == "linear" else "BTC")
        case(f"{line}-{environment}-prices",
             f"{PRICED[line]}'s mark, index and book as {environment} gave them", line, environment, "prices",
             [given(line, "mark", priced["mark"], symbol_of(PRICED[line])),
              given(line, "book", priced["book"], symbol_of(PRICED[line]))], instrument=listed)
        code, by = ("USDT", "symbol") if line == "linear" else ("BTC", "pair")
        case(f"{line}-{environment}-usd-index",
             f"What {code} is worth in USD by {environment}'s own index", line, environment, "usd_index",
             [given(line, "usd_index", priced["usd_index"], [(by, code + "USD")])], asset=code)
    quiet_mark = {"symbol": "ADAUSDT", "markPrice": "0.41047590", "indexPrice": "0", "estimatedSettlePrice": "0",
                  "lastFundingRate": "0.00010000", "interestRate": "0.00010000",
                  "nextFundingTime": 1798444800000, "time": 1798422775000}
    quiet_book = {"symbol": "ADAUSDT", "bidPrice": "0", "bidQty": "0", "askPrice": "0.4105", "askQty": "120",
                  "time": 1798422000000, "lastUpdateId": 12561399964399}
    case("linear-prices-with-an-empty-side",
         "A book with no bid, and an index Binance does not compute: each is none, and never a price of zero",
         "linear", "demo", "prices",
         [given("linear", "mark", quiet_mark, symbol_of("ADAUSDT")),
          given("linear", "book", quiet_book, symbol_of("ADAUSDT"))], instrument=ADA)
    case("prices-with-a-mark-of-zero", "A mark price of zero is no mark price", "linear", "demo", "prices",
         [given("linear", "mark", dict(quiet_mark, markPrice="0.00000000"), symbol_of("ADAUSDT")),
          given("linear", "book", quiet_book, symbol_of("ADAUSDT"))], instrument=ADA)
    case("prices-of-another-lines-instrument", "A line is asked for no instrument of the other, and sends nothing",
         "linear", "demo", "prices", [], instrument=BTC_COIN)
    case("usd-index-binance-does-not-compute", "An asset Binance has no index of is an unknown symbol",
         "linear", "demo", "usd_index",
         [given("linear", "usd_index", {"code": -1121, "msg": "Invalid symbol."}, symbol_of("XYZUSD"), 400)],
         asset="XYZ")

    # The account: its wallets, its pools and its kind.
    um_wallets = [um_balance(FIRST, "USDT", "15000.00000000", "14794.81452000"),
                  um_balance(FIRST, "USDC", "250.50000000", "250.50000000"),
                  um_balance(FIRST, "BNB", "1.25000000", "1.25000000"),
                  um_balance(FIRST, "BTC", "0.00000000", "0.00000000")]
    case("linear-demo-account", "Single-asset mode on the demo: each asset is a wallet and a pool of its own, and "
         "nothing is asked of the account's kind, which the demo has no way to say", "linear", "demo", "account",
         [given("linear", "balance", um_wallets), given("linear", "modes", um_config(False, False))])
    case("linear-demo-account-in-multi-assets-mode", "Multi-assets mode: the account has one pool, stated in USD",
         "linear", "demo", "account",
         [given("linear", "balance", um_wallets), given("linear", "modes", um_config(False, True)),
          given("linear", "account", um_account("15012.30711950"))])
    second = [um_balance(SECOND, "USDT", "2500.00000000", "2500.00000000")]
    case("linear-mainnet-account", "On mainnet the wallet API says the account's kind: a standard one",
         "linear", "mainnet", "account",
         [given("linear", "balance", second), given("linear", "modes", um_config(False, False)),
          given("linear", "account_info", account_info(False))], account=SECOND)
    case("linear-mainnet-account-with-portfolio-margin", "An account with portfolio margin is told as one, and "
         "may not arm", "linear", "mainnet", "account",
         [given("linear", "balance", second), given("linear", "modes", um_config(False, False)),
          given("linear", "account_info", account_info(True))], account=SECOND)
    cm_wallets = [cm_balance(SECOND, "BTC", "0.50000000", "0.48750000"),
                  cm_balance(SECOND, "ETH", "2.00000000", "2.00000000"),
                  cm_balance(SECOND, "SOL", "0.00000000", "0.00000000")]
    case("inverse-demo-account", "COIN-M: each coin margins its own contracts, and there is no multi-assets mode "
         "to report", "inverse", "demo", "account", [given("inverse", "balance", cm_wallets)], account=SECOND)
    case("inverse-mainnet-account", "COIN-M on mainnet, with the kind the wallet API gives", "inverse", "mainnet",
         "account", [given("inverse", "balance", [cm_balance(FIRST, "BTC", "0.01000000", "0.01000000")]),
                     given("inverse", "account_info", account_info(False))])
    case("account-of-other-credentials", "Balances that name another account than the route was opened for are "
         "refused before anything is made of them", "linear", "demo", "account",
         [given("linear", "balance", second)])
    case("account-whose-balances-name-two", "Balances of two accounts name neither", "inverse", "demo", "account",
         [given("inverse", "balance", [cm_wallets[0], cm_balance(FIRST, "ETH", "1", "1")])], account=SECOND)
    case("account-whose-kind-the-wallet-api-does-not-say", "An answer without the flag says nothing: no account "
         "is taken for standard on a guess", "linear", "mainnet", "account",
         [given("linear", "balance", second), given("linear", "modes", um_config(False, False)),
          given("linear", "account_info", {"vipLevel": 0, "isFutureEnabled": True})], account=SECOND)
    case("account-whose-key-the-wallet-api-refuses", "A key the wallet API refuses opens no snapshot at all",
         "inverse", "mainnet", "account",
         [given("inverse", "balance", [cm_balance(FIRST, "BTC", "0.01000000", "0.01000000")]),
          given("inverse", "account_info", {"code": -2015, "msg": "Invalid API-key, IP, or permissions for action."},
                status=401)])
    case("account-with-a-balance-that-is-a-number", "An amount written as a JSON number is not read",
         "linear", "demo", "account",
         [given("linear", "balance", [dict(um_wallets[0], balance=15000.5)])])

    # Positions, on both sides of both lines.
    sol_long = um_position("SOLUSDT", "4.38", "234.2300", "236.10", "190.5200", 5, True)
    btc_short = um_position("BTCUSDT", "-0.039", "84123.40", "83990.10", "0", 10, False)
    case("linear-long-isolated", "A LONG of base asset under isolated margin, with the venue's liquidation price",
         "linear", "demo", "position",
         [given("linear", "positions", [sol_long], symbol_of("SOLUSDT")),
          given("linear", "symbol_config", [symbol_config("SOLUSDT", "ISOLATED", 5)], symbol_of("SOLUSDT"))],
         instrument=SOL)
    case("linear-short-cross-without-a-liquidation-price", "A SHORT under cross margin whose liquidation price "
         "Binance reports as 0: none, with the reason", "linear", "demo", "position",
         [given("linear", "positions", [btc_short], symbol_of("BTCUSDT")),
          given("linear", "symbol_config", [symbol_config("BTCUSDT", "CROSSED", 10)], symbol_of("BTCUSDT"))],
         instrument=BTC)
    case("linear-flat-without-a-row", "USD-M lists no row for a symbol with neither a position nor an order: it is "
         "flat, at the leverage and margin type its configuration states", "linear", "demo", "position",
         [given("linear", "positions", [], symbol_of("ADAUSDT")),
          given("linear", "symbol_config", [symbol_config("ADAUSDT", "CROSSED", 7)], symbol_of("ADAUSDT"))],
         instrument=ADA)
    case("linear-flat-with-an-order-open", "A row with nothing held, as a symbol with an open order alone has",
         "linear", "demo", "position",
         [given("linear", "positions", [um_position("ADAUSDT", "0", "0.0", "0.41047590", "0", 7, False)],
                symbol_of("ADAUSDT")),
          given("linear", "symbol_config", [symbol_config("ADAUSDT", "CROSSED", 7)], symbol_of("ADAUSDT"))],
         instrument=ADA)
    case("linear-position-of-a-symbol-outside-ascii", "A symbol outside ASCII is percent-encoded once, as UTF-8, "
         "in the query that is signed and sent", "linear", "demo", "position",
         [given("linear", "positions", [um_position("币安人生USDT", "1200", "0.1432000", "0.1450000", "0.1190000",
                                                   3, True)], symbol_of("币安人生USDT")),
          given("linear", "symbol_config", [symbol_config("币安人生USDT", "ISOLATED", 3)],
                symbol_of("币安人生USDT"))], instrument=LIFE)
    case("linear-position-in-hedge-mode", "A row of one side is a hedge-mode account's: no one-way position is "
         "made of it", "linear", "demo", "position",
         [given("linear", "positions", [dict(sol_long, positionSide="LONG"),
                                        dict(sol_long, positionSide="SHORT", positionAmt="0")],
                symbol_of("SOLUSDT"))], instrument=SOL)
    case("linear-position-settled-in-another-asset", "An instrument held as settled in USDT, which Binance margins "
         "in USDC, is refused", "linear", "demo", "position",
         [given("linear", "positions", [um_position("BTCUSDC", "0.010", "84000.0", "84100.0", "0", 10, False,
                                                    margin_asset="USDC")], symbol_of("BTCUSDC")),
          given("linear", "symbol_config", [symbol_config("BTCUSDC", "CROSSED", 10)], symbol_of("BTCUSDC"))],
         instrument=held("linear", "BTCUSDC", "USDT"))
    case("linear-position-of-a-symbol-without-a-configuration", "A symbol Binance configures nothing for is unknown",
         "linear", "demo", "position",
         [given("linear", "positions", [], symbol_of("ADAUSDT")),
          given("linear", "symbol_config", [], symbol_of("ADAUSDT"))], instrument=ADA)
    case("linear-position-with-an-unknown-margin-type", "A margin type that is neither cross nor isolated is not "
         "read", "linear", "demo", "position",
         [given("linear", "positions", [sol_long], symbol_of("SOLUSDT")),
          given("linear", "symbol_config", [symbol_config("SOLUSDT", "PORTFOLIO", 5)], symbol_of("SOLUSDT"))],
         instrument=SOL)
    case("linear-open-position-without-an-entry-price", "An open position with an entry price of 0 is no position",
         "linear", "demo", "position",
         [given("linear", "positions", [dict(sol_long, entryPrice="0.0")], symbol_of("SOLUSDT")),
          given("linear", "symbol_config", [symbol_config("SOLUSDT", "ISOLATED", 5)], symbol_of("SOLUSDT"))],
         instrument=SOL)

    btc_long = ("BTCUSD_PERP", "135", "84123.4", "84500.00", 20)
    eth_short = ("ETHUSD_PERP", "-100", "3012.34", "2998.10", 10)
    btc_row = cm_position(*btc_long[:4], "71250.3", btc_long[4], "cross", 100)
    eth_row = cm_position(*eth_short[:4], "3520.75", eth_short[4], "isolated", 10)
    btc_held = cm_held(*btc_long, False, 100)
    eth_held = cm_held(*eth_short, True, 10)
    btc_flat = cm_position("BTCUSD_PERP", "0", "0.0", "84500.00", "0", 20, "cross", 100)
    quarterly_flat = cm_position("BTCUSD_260626", "0", "0.0", "0", "0", 20, "cross", 100)
    case("inverse-long-cross", "A LONG of whole 100 USD contracts under cross margin: the notional and the margin "
         "come from the account's own list, in the coin", "inverse", "demo", "position",
         [given("inverse", "positions", [btc_row, quarterly_flat], [("marginAsset", "BTC")]),
          given("inverse", "account", cm_account([btc_held, eth_held]))], account=SECOND, instrument=BTC_COIN)
    case("inverse-short-isolated", "A SHORT of 10 USD contracts under isolated margin, settled in ETH",
         "inverse", "mainnet", "position",
         [given("inverse", "positions", [eth_row], [("marginAsset", "ETH")]),
          given("inverse", "account", cm_account([btc_held, eth_held]))], instrument=ETH_COIN)
    case("inverse-flat", "COIN-M lists a flat symbol too: nothing is held, and no liquidation price applies",
         "inverse", "demo", "position",
         [given("inverse", "positions", [btc_flat, quarterly_flat], [("marginAsset", "BTC")]),
          given("inverse", "account", cm_account([cm_held("BTCUSD_PERP", "0", "0.0", "84500.00", 20, False, 100)]))],
         account=SECOND, instrument=BTC_COIN)
    case("inverse-position-with-its-notional-in-the-row", "Where the row itself states notionalValue, which its "
         "page does not list, that is the notional", "inverse", "demo", "position",
         [given("inverse", "positions", [dict(eth_row, notionalValue="-0.33354458")], [("marginAsset", "ETH")]),
          given("inverse", "account", cm_account([]))], account=SECOND, instrument=ETH_COIN)
    case("inverse-position-the-account-does-not-list", "What only the account's list says stays unreported where "
         "it lists no such position: nothing is worked out in its place", "inverse", "demo", "position",
         [given("inverse", "positions", [btc_row], [("marginAsset", "BTC")]),
          given("inverse", "account", cm_account([eth_held]))], account=SECOND, instrument=BTC_COIN)
    case("inverse-position-binance-does-not-list", "A symbol with no row among those margined in its coin is "
         "unknown", "inverse", "demo", "position",
         [given("inverse", "positions", [quarterly_flat], [("marginAsset", "BTC")])],
         account=SECOND, instrument=BTC_COIN)
    case("inverse-position-in-hedge-mode", "COIN-M's rows of a hedge-mode account", "inverse", "demo", "position",
         [given("inverse", "positions", [btc_flat, dict(btc_row, positionSide="LONG"),
                                         dict(btc_flat, positionSide="SHORT")], [("marginAsset", "BTC")])],
         account=SECOND, instrument=BTC_COIN)
    case("inverse-position-of-half-a-contract", "A line that counts whole contracts holds no half of one",
         "inverse", "demo", "position",
         [given("inverse", "positions", [dict(btc_row, positionAmt="0.5")], [("marginAsset", "BTC")]),
          given("inverse", "account", cm_account([btc_held]))], account=SECOND, instrument=BTC_COIN)

    eth_idle = um_position("ETHUSDT", "0.000", "0.0", "3012.34", "0", 20, False)
    case("linear-every-open-position", "Every position that holds something, each in its own margin asset; a row "
         "with an order alone is none", "linear", "demo", "positions",
         [given("linear", "positions", [sol_long, eth_idle, btc_short]),
          given("linear", "symbol_config", [symbol_config("BTCUSDT", "CROSSED", 10),
                                            symbol_config("ETHUSDT", "CROSSED", 20),
                                            symbol_config("SOLUSDT", "ISOLATED", 5)])])
    case("linear-no-open-position", "With nothing held, nothing more is asked", "linear", "demo", "positions",
         [given("linear", "positions", [eth_idle])])
    demo_rows = record["listings"]["inverse demo"]["rows"]
    demo_listing = {"symbols": [demo_rows[symbol] for symbol in RECORDED_SYMBOLS["inverse demo"]]}
    case("inverse-every-open-position", "COIN-M's rows do not say what they settle in: the listing does",
         "inverse", "demo", "positions",
         [given("inverse", "positions", [btc_row, quarterly_flat, eth_row]),
          given("inverse", "account", cm_account([btc_held, eth_held])),
          given("inverse", "instruments", demo_listing)], account=SECOND)
    case("inverse-no-open-position", "Every row flat: no position, and nothing more is asked", "inverse", "demo",
         "positions", [given("inverse", "positions", [btc_flat, quarterly_flat])], account=SECOND)
    case("inverse-position-of-a-symbol-the-listing-lacks", "A position of a symbol the listing does not hold has "
         "no settlement asset to be read in", "inverse", "demo", "positions",
         [given("inverse", "positions", [dict(btc_row, symbol="XYZUSD_PERP")]),
          given("inverse", "account", cm_account([])),
          given("inverse", "instruments", demo_listing)], account=SECOND)

    # An instrument's settings.
    case("linear-settings", "One-way mode, isolated margin and a leverage of 5", "linear", "demo",
         "instrument_settings",
         [given("linear", "symbol_config", [symbol_config("SOLUSDT", "ISOLATED", 5)], symbol_of("SOLUSDT")),
          given("linear", "modes", um_config(False, False))], instrument=SOL)
    case("linear-settings-in-hedge-mode", "Hedge mode is reported, so that the account is refused with what to "
         "change", "linear", "demo", "instrument_settings",
         [given("linear", "symbol_config", [symbol_config("SOLUSDT", "CROSSED", 20)], symbol_of("SOLUSDT")),
          given("linear", "modes", um_config(True, False))], instrument=SOL)
    case("inverse-settings", "COIN-M states the leverage and the margin type with its positions", "inverse", "demo",
         "instrument_settings",
         [given("inverse", "positions", [btc_flat, quarterly_flat], [("marginAsset", "BTC")]),
          given("inverse", "modes", {"dualSidePosition": False})], account=SECOND, instrument=BTC_COIN)
    case("inverse-settings-in-hedge-mode", "A hedge-mode account's rows still say the symbol's one leverage",
         "inverse", "demo", "instrument_settings",
         [given("inverse", "positions", [dict(eth_row, positionSide="LONG", positionAmt="100"),
                                         dict(eth_row, positionSide="SHORT")], [("marginAsset", "ETH")]),
          given("inverse", "modes", {"dualSidePosition": True})], account=SECOND, instrument=ETH_COIN)
    case("inverse-settings-of-a-symbol-binance-does-not-list", "No row, no settings", "inverse", "demo",
         "instrument_settings", [given("inverse", "positions", [], [("marginAsset", "ETH")])],
         account=SECOND, instrument=ETH_COIN)
    case("settings-without-a-position-mode", "An answer that does not say the position mode is not read as "
         "one-way", "inverse", "demo", "instrument_settings",
         [given("inverse", "positions", [btc_flat], [("marginAsset", "BTC")]),
          given("inverse", "modes", {})], account=SECOND, instrument=BTC_COIN)

    # Brackets and fees.
    case("linear-brackets", "USD-M caps the notional, in USDT; the multiplier of an adjusted account is not applied",
         "linear", "demo", "leverage_brackets",
         [given("linear", "brackets", [um_brackets("ETHUSDT", ETH_TIERS, 1.5)], symbol_of("ETHUSDT"))],
         instrument=ETH)
    case("linear-brackets-as-one-object", "One symbol's brackets come as an object too", "linear", "mainnet",
         "leverage_brackets", [given("linear", "brackets", um_brackets("SOLUSDT", SOL_TIERS), symbol_of("SOLUSDT"))],
         instrument=SOL)
    case("inverse-brackets", "COIN-M caps the quantity, in the coin", "inverse", "demo", "leverage_brackets",
         [given("inverse", "brackets", [cm_brackets("BTCUSD_PERP", BTC_COIN_TIERS)], symbol_of("BTCUSD_PERP"))],
         account=SECOND, instrument=BTC_COIN)
    case("brackets-of-another-symbol", "Brackets of another symbol are no answer", "linear", "demo",
         "leverage_brackets", [given("linear", "brackets", [um_brackets("SOLUSDT", SOL_TIERS)], symbol_of("ETHUSDT"))],
         instrument=ETH)
    case("brackets-in-the-other-lines-unit", "A cap on the quantity is no cap on a USD-M notional", "linear", "demo",
         "leverage_brackets", [given("linear", "brackets", [cm_brackets("ETHUSDT", BTC_COIN_TIERS)],
                                     symbol_of("ETHUSDT"))], instrument=ETH)
    case("linear-fee-rates", "The account's maker and taker rates, as fractions", "linear", "demo", "fee_rates",
         [given("linear", "fees", {"symbol": "SOLUSDT", "makerCommissionRate": "0.000200",
                                   "takerCommissionRate": "0.000500", "rpiCommissionRate": "0.00005"},
                symbol_of("SOLUSDT"))], instrument=SOL)
    case("fee-rates-of-another-symbol", "Rates of another symbol are no answer", "linear", "demo", "fee_rates",
         [given("linear", "fees", {"symbol": "ETHUSDT", "makerCommissionRate": "0.000200",
                                   "takerCommissionRate": "0.000500"}, symbol_of("SOLUSDT"))], instrument=SOL)
    case("inverse-fee-rates", "COIN-M's rates", "inverse", "mainnet", "fee_rates",
         [given("inverse", "fees", {"symbol": "BTCUSD_PERP", "makerCommissionRate": "0.00015",
                                    "takerCommissionRate": "0.00040"}, symbol_of("BTCUSD_PERP"))],
         instrument=BTC_COIN)

    # Setting a leverage.
    sol_brackets = given("linear", "brackets", [um_brackets("SOLUSDT", SOL_TIERS)], symbol_of("SOLUSDT"))
    sol_flat = [given("linear", "positions", [], symbol_of("SOLUSDT")),
                given("linear", "symbol_config", [symbol_config("SOLUSDT", "ISOLATED", 5)], symbol_of("SOLUSDT"))]
    no_orders = [given("linear", "open_orders", [], symbol_of("SOLUSDT")),
                 given("linear", "open_stops", [], symbol_of("SOLUSDT"))]
    change = symbol_of("SOLUSDT") + [("leverage", "20")]
    changed = given("linear", "leverage", {"leverage": 20, "maxNotionalValue": "250000", "symbol": "SOLUSDT"},
                    change, method="POST")
    reads_back = lambda times: given("linear", "symbol_config", [symbol_config("SOLUSDT", "ISOLATED", times)],
                                     symbol_of("SOLUSDT"))
    case("linear-set-leverage", "Within the account's brackets, flat and with no order open: set, then read back",
         "linear", "demo", "set_leverage", [sol_brackets, *sol_flat, *no_orders, changed, reads_back(20)],
         instrument=SOL, leverage="20")
    case("set-leverage-written-with-a-zero-fraction", "20.0 is the whole leverage 20", "linear", "demo",
         "set_leverage", [sol_brackets, *sol_flat, *no_orders, changed, reads_back(20)],
         instrument=SOL, leverage="20.0")
    coin_brackets = given("inverse", "brackets", [cm_brackets("BTCUSD_PERP", BTC_COIN_TIERS)],
                          symbol_of("BTCUSD_PERP"))
    coin_at = lambda times: given("inverse", "positions",
                                  [cm_position("BTCUSD_PERP", "0", "0.0", "84500.00", "0", times, "cross", 100)],
                                  [("marginAsset", "BTC")])
    case("inverse-set-leverage", "The same on COIN-M, whose leverage is read back from its positions",
         "inverse", "demo", "set_leverage",
         [coin_brackets, coin_at(20), given("inverse", "account", cm_account([])),
          given("inverse", "open_orders", [], symbol_of("BTCUSD_PERP")),
          given("inverse", "open_stops", [], symbol_of("BTCUSD_PERP")),
          given("inverse", "leverage", {"leverage": 50, "maxQty": "250", "symbol": "BTCUSD_PERP"},
                symbol_of("BTCUSD_PERP") + [("leverage", "50")], method="POST"),
          coin_at(50)], account=SECOND, instrument=BTC_COIN, leverage="50")
    case("set-leverage-with-a-fraction", "Binance takes a whole leverage: nothing is asked for 2.5",
         "linear", "demo", "set_leverage", [], instrument=SOL, leverage="2.5")
    case("set-leverage-above-the-accounts-brackets", "Above the highest leverage of the account's own brackets, "
         "nothing more is asked", "linear", "demo", "set_leverage", [sol_brackets], instrument=SOL, leverage="125")
    case("set-leverage-at-the-top-of-the-accounts-brackets", "The highest leverage of the brackets is allowed",
         "linear", "demo", "set_leverage",
         [sol_brackets, *sol_flat, *no_orders,
          given("linear", "leverage", {"leverage": 100, "maxNotionalValue": "5000", "symbol": "SOLUSDT"},
                symbol_of("SOLUSDT") + [("leverage", "100")], method="POST"), reads_back(100)],
         instrument=SOL, leverage="100")
    case("set-leverage-without-a-bracket", "An account Binance gives no bracket is given no leverage",
         "linear", "demo", "set_leverage",
         [given("linear", "brackets", [um_brackets("SOLUSDT", [])], symbol_of("SOLUSDT"))],
         instrument=SOL, leverage="20")
    case("set-leverage-while-a-stop-is-open", "A symbol with a conditional order open keeps its leverage: that "
         "is asked first, since such an order can become an order, and an order a position",
         "linear", "demo", "set_leverage",
         [sol_brackets, given("linear", "open_stops", [OPEN_STOP], symbol_of("SOLUSDT"))],
         instrument=SOL, leverage="20")
    case("set-leverage-while-an-order-is-open", "So does one with an order open, asked next", "linear", "demo",
         "set_leverage",
         [sol_brackets, no_orders[1], given("linear", "open_orders", [OPEN_ORDER], symbol_of("SOLUSDT"))],
         instrument=SOL, leverage="20")
    case("set-leverage-while-a-position-is-open", "And a position that holds something, asked last: an order "
         "that was filled before the orders were listed is met here", "linear", "demo", "set_leverage",
         [sol_brackets, *no_orders, given("linear", "positions", [sol_long], symbol_of("SOLUSDT")), sol_flat[1]],
         instrument=SOL, leverage="20")
    lost = given("linear", "leverage", UNKNOWN, change, status=503, method="POST")
    case("set-leverage-whose-answer-is-lost-and-was-made", "An answer that leaves the outcome unknown is settled "
         "by reading the leverage back, and the change is never sent again", "linear", "demo", "set_leverage",
         [sol_brackets, *sol_flat, *no_orders, lost, reads_back(20)], instrument=SOL, leverage="20")
    case("set-leverage-whose-answer-is-lost-and-was-not-made", "Read back unchanged, the outcome stays unknown",
         "linear", "demo", "set_leverage", [sol_brackets, *sol_flat, *no_orders, lost, reads_back(5)],
         instrument=SOL, leverage="20")
    unread = given("linear", "symbol_config", NO_KEY, symbol_of("SOLUSDT"), status=401)
    case("set-leverage-whose-answer-is-lost-and-cannot-be-read-back", "Where the reading fails too, the outcome "
         "stays unknown: the failed reading's own kind would say that nothing was done", "linear", "demo",
         "set_leverage", [sol_brackets, *sol_flat, *no_orders, lost, unread], instrument=SOL, leverage="20")
    case("set-leverage-that-cannot-be-read-back", "Answered as set, and not read back: the change stands "
         "unverified, which is an unknown outcome and no refusal", "linear", "demo", "set_leverage",
         [sol_brackets, *sol_flat, *no_orders, changed, unread], instrument=SOL, leverage="20")
    another = given("linear", "leverage", {"leverage": 20, "maxNotionalValue": "250000", "symbol": "ETHUSDT"},
                    change, method="POST")
    case("set-leverage-whose-answer-cannot-be-read-and-was-made", "Binance took the change, and its answer is "
         "another symbol's: no refusal, so the leverage is read back, and is the answer", "linear", "demo",
         "set_leverage", [sol_brackets, *sol_flat, *no_orders, another, reads_back(20)],
         instrument=SOL, leverage="20")
    case("set-leverage-whose-answer-cannot-be-read-and-was-not-made", "Read back unchanged after such an answer, "
         "the outcome is unknown, and the call does not fail as an answer that could not be read",
         "linear", "demo", "set_leverage",
         [sol_brackets, *sol_flat, *no_orders,
          given("linear", "leverage", {"leverage": "20", "maxNotionalValue": "250000", "symbol": "SOLUSDT"},
                change, method="POST"), reads_back(5)],
         instrument=SOL, leverage="20")
    case("set-leverage-binance-says-it-did-not-make", "A change Binance answers as not made fails with that "
         "answer, once: it is not sent again on checks a backoff has left stale, and nothing is read back",
         "linear", "demo", "set_leverage",
         [sol_brackets, *sol_flat, *no_orders, given("linear", "leverage", NOT_DONE, change, 503, "POST")],
         instrument=SOL, leverage="20")
    case("set-leverage-binance-refuses", "Binance's own refusal is the answer, and nothing is read back",
         "linear", "demo", "set_leverage",
         [sol_brackets, *sol_flat, *no_orders,
          given("linear", "leverage", {"code": -4028, "msg": "Leverage 20 is not valid"}, change, 400, "POST")],
         instrument=SOL, leverage="20")
    case("set-leverage-binance-answers-with-another", "An answer that states another leverage than was asked is no "
         "success", "linear", "demo", "set_leverage",
         [sol_brackets, *sol_flat, *no_orders,
          given("linear", "leverage", {"leverage": 10, "maxNotionalValue": "250000", "symbol": "SOLUSDT"}, change,
                method="POST")], instrument=SOL, leverage="20")
    case("set-leverage-that-does-not-hold", "Answered as set and read back as it was: not set", "linear", "demo",
         "set_leverage", [sol_brackets, *sol_flat, *no_orders, changed, reads_back(5)],
         instrument=SOL, leverage="20")
    return cases


MONEY = re.compile(r"-?(0|[1-9][0-9]*)(\.[0-9]+)?\Z")


def check_figures(cases):
    """What must hold of every answer the model gives, whatever the venue said."""
    def amounts(value, path=""):
        if isinstance(value, float):
            raise AssertionError(f"a float at {path}")
        if isinstance(value, dict):
            for name, inner in value.items():
                if name in ("amount", "tick", "entry_price", "mark", "index", "bid", "ask", "price", "mark_price",
                            "Price", "leverage", "max_leverage", "maker", "taker", "Base", "Contracts",
                            "face_value") and inner is not None and not isinstance(inner, dict):
                    assert isinstance(inner, str) and MONEY.match(inner), f"{path}.{name}: {inner!r}"
                amounts(inner, f"{path}.{name}")
        elif isinstance(value, list):
            for index, inner in enumerate(value):
                amounts(inner, f"{path}[{index}]")

    for case in cases:
        expected, name = case["expected"], case["name"]
        if "ok" not in expected:
            continue
        amounts(expected["ok"], name)
        first = NOW_MS + TICK_MS
        if case["call"] in ("account", "position"):
            assert expected["ok"]["observed_at_ms"] == first, name
        if case["call"] in ("positions", "instruments"):
            assert all(item.get("observed_at_ms", item.get("spec", {}).get("observed_at_ms")) == first
                       for item in expected["ok"]), name
        if case["call"] == "prices":
            assert expected["ok"]["quoted_at_ms"] == first + TICK_MS, name
        positions = expected["ok"] if case["call"] == "positions" else [expected["ok"]]
        for held_now in positions if case["call"] in ("position", "positions") else []:
            flat = held_now["exposure"] is None
            assert flat == (held_now["liquidation"] == {"Unavailable": "NoPosition"}), name
            if held_now["notional"] is not None:
                assert not held_now["notional"]["amount"].startswith("-"), name
            liquidation = held_now["liquidation"].get("Price")
            if liquidation is not None:
                below = D(liquidation) < D(held_now["exposure"]["entry_price"])
                assert below == (held_now["exposure"]["side"] == "Long"), f"{name}: a liquidation on the wrong side"


def run(case, errors):
    """One case as the fixture holds it: what was asked, and what came of it."""
    venue = Venue(case["line"], case["environment"], case["venue"], errors)
    try:
        expected = CALLS[case["call"]](venue, case)
    except Unreadable:
        expected = {"error": "invalid_response"}
    except Refusal as refusal:
        expected = {"error": refusal.kind}
    assert not venue.answers, f"{case['name']}: {len(venue.answers)} answers were never asked for"
    out = {key: case[key] for key in ("name", "what", "line", "environment", "call")}
    out.update({key: case[key] for key in ("instrument", "asset", "leverage") if key in case})
    out["account"] = case["account"]
    out["venue"] = venue.asked
    out["expected"] = expected
    return out


def document(record, errors):
    cases = [run(case, errors) for case in CASES(record)]
    names = [case["name"] for case in cases]
    assert len(set(names)) == len(names), "two cases share a name"
    check_figures(cases)
    check_coverage(cases)
    return {
        "format": FIXTURE_FORMAT,
        "written_by": "spikes/futures-contract/account_cases.py",
        "note": NOTE,
        "read": READ,
        "recorded": record["recorded_at"],
        "pages": [{"page": page, "gives": gives} for page, gives in PAGES],
        "connector": CONNECTOR,
        "now_ms": NOW_MS,
        "tick_ms": TICK_MS,
        "paths": {line: {role: (None if at is None else {"path": at[0], "weight": at[1]})
                         for role, at in roles.items()} for line, roles in PATHS.items()},
        "account_info": ACCOUNT_INFO,
        "cases": cases,
    }


def check_coverage(cases):
    """What the story's acceptance list asks the cases to cover."""
    sides = collections.Counter()
    for case in cases:
        positions = case["expected"].get("ok")
        if case["call"] == "position":
            positions = [positions] if positions else []
        if case["call"] in ("position", "positions"):
            for held in positions or []:
                if held["exposure"]:
                    sides[(case["line"], held["exposure"]["side"])] += 1
    for line in PATHS:
        for side in ("Long", "Short"):
            assert sides[(line, side)], f"no {line} {side} position"
    accounts = {(case["environment"], case["account"]) for case in cases if case["call"] == "account"}
    assert len({account for _, account in accounts}) > 1, "one account alone"
    assert len({environment for environment, _ in accounts}) > 1, "one environment alone"
    faces = {spec["inverse"]["face_value"] for case in cases if case["call"] == "instruments"
             for spec in case["expected"].get("ok", []) if spec["inverse"]}
    assert {"100", "10"} <= faces, "both of binance's contract sizes"
    for call in CALLS:
        for line in PATHS:
            assert any((case["call"], case["line"]) == (call, line) for case in cases), f"no {line} {call}"
    kinds = {case["expected"].get("error") for case in cases} - {None}
    assert {"invalid_response", "invalid_request", "unknown_symbol", "unauthorized", "outcome_unknown",
            "unavailable", "rejected"} <= kinds, f"the errors cover {sorted(kinds)}"


def dump(document, path):
    with open(path, "w", encoding="utf-8", newline="\n") as handle:
        json.dump(document, handle, indent=1, ensure_ascii=False)
        handle.write("\n")


def load(path):
    with open(path, encoding="utf-8") as handle:
        return json.load(handle)


# The recording.

AGENT = "account-probe/1"
TIMEOUT_SECONDS = 40

REST = {
    ("linear", "mainnet"): "https://fapi.binance.com/",
    ("inverse", "mainnet"): "https://dapi.binance.com/",
    ("linear", "demo"): "https://demo-fapi.binance.com/",
    ("inverse", "demo"): "https://demo-dapi.binance.com/",
}

PRICED = {"linear": "BTCUSDT", "inverse": "BTCUSD_PERP"}

# Paths a key is needed for, asked without one: a host that serves the path
# refuses the key, with -2014, and one that does not has no such path, and
# answers 404. `serves` reads an answer for which it is.
ROUTES = [
    ("account info", "mainnet", "https://api.binance.com/sapi/v1/account/info", True),
    ("account info", "demo", "https://demo-api.binance.com/sapi/v1/account/info", False),
    ("classic portfolio margin", "mainnet", "https://fapi.binance.com/fapi/v1/pmAccountInfo", True),
    ("classic portfolio margin", "demo", "https://demo-fapi.binance.com/fapi/v1/pmAccountInfo", False),
] + [
    (f"{line} {role}", environment, REST[(line, environment)] + at[0], True)
    for line, roles in PATHS.items() for role, at in roles.items()
    if at and role not in ("instruments", "mark", "book", "usd_index", "leverage")
    for environment in ("mainnet", "demo")
]


def serves(status, code):
    """What the answer to a keyless request says of a path a key is needed
    for: True where the host refused the key, False where it has no such
    path, and None where it says neither, as a rate limit, a ban or a server
    error does. Only the first two are evidence."""
    if status in (400, 401) and code == -2014:
        return True
    if status == 404:
        return False
    return None


def contradiction(url, served, status, code):
    """What is wrong with an answer of a route the cases take to be `served`,
    and None where it bears them out."""
    found = serves(status, code)
    if found is None:
        return (f"{url} answered {status} {code}, which says neither that the host serves the path nor that "
                "it has none: ask again")
    if found != served:
        return (f"{url} answered {status} {code}: the cases take it to be "
                f"{'served' if served else 'no path of that host'}")
    return None


def check_routes(record):
    """The recording the cases rest on, held to what they take of each route,
    and the reading of an answer to the ones that settle nothing."""
    taken = {url: served for _, _, url, served in ROUTES}
    assert {route["url"] for route in record["routes"]} == set(taken), "the recording asked other routes"
    for route in record["routes"]:
        problem = contradiction(route["url"], taken[route["url"]], route["status"], route["code"])
        assert problem is None, problem
    for status, code in ((429, -1003), (418, -1003), (403, None), (503, None), (200, None), (400, -1102),
                         (401, -2015), (404, -2014)):
        expected = False if status == 404 else None
        assert serves(status, code) is expected, f"{status} {code} is no evidence"


def get(url):
    request = urllib.request.Request(url, headers={"User-Agent": AGENT})
    try:
        with urllib.request.urlopen(request, timeout=TIMEOUT_SECONDS) as response:
            return response.status, response.read()
    except urllib.error.HTTPError as refusal:
        return refusal.code, refusal.read()


def get_json(url):
    status, body = get(url)
    if status != 200:
        raise RuntimeError(f"{url} answered {status}")
    return json.loads(body)


def record():
    """What the public hosts answer now. Returns the recording and what in it
    contradicts the cases."""
    problems = []
    at = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    out = {"recorded_at": at, "by": "spikes/futures-contract/account_cases.py --record, unsigned",
           "listings": {}, "prices": {}, "routes": []}
    for (line, environment), rest in REST.items():
        name = f"{line} {environment}"
        url = rest + PATHS[line]["instruments"][0]
        symbols = get_json(url)["symbols"]
        by_symbol = {row["symbol"]: row for row in symbols}
        kinds, verdicts, left_out, far = collections.Counter(), collections.Counter(), [], []
        for row in symbols:
            status = row.get("status") if line == "linear" else row.get("contractStatus")
            kinds[f"{row['contractType']} | {status} | {row['marginAsset']}"] += 1
            if row["contractType"].endswith("PERPETUAL") and row["deliveryDate"] >= NO_DELIVERY_MS:
                far.append(row["deliveryDate"])
            try:
                verdicts[universe(instrument(line, row, 0))] += 1
            except Unreadable:
                left_out.append(row["symbol"])
        wanted = RECORDED_SYMBOLS[name]
        missing = [symbol for symbol in wanted if symbol not in by_symbol]
        if missing:
            problems.append(f"{name} no longer lists {missing}: choose other reference instruments")
        out["listings"][name] = {
            "url": url,
            "symbols": len(symbols),
            "by_kind": dict(sorted(kinds.items())),
            "universe": dict(sorted(verdicts.items())),
            "left_out": left_out,
            "undated_perpetuals": {"count": len(far), "dates": sorted(set(far))},
            "rows": {symbol: by_symbol[symbol] for symbol in wanted if symbol in by_symbol},
        }
        priced = urllib.parse.quote(PRICED[line])
        out["prices"][name] = {
            "mark": get_json(rest + PATHS[line]["mark"][0] + "?symbol=" + priced),
            "book": get_json(rest + PATHS[line]["book"][0] + "?symbol=" + priced),
        }
        if line == "linear":
            out["prices"][name]["usd_index"] = get_json(rest + PATHS[line]["usd_index"][0] + "?symbol=USDTUSD")
        else:
            out["prices"][name]["usd_index"] = get_json(rest + PATHS[line]["usd_index"][0] + "?pair=BTCUSD")
    for what, environment, url, served in ROUTES:
        status, body = get(url)
        try:
            code = json.loads(body).get("code")
        except ValueError:
            code = None
        out["routes"].append({"what": what, "environment": environment, "url": url, "status": status, "code": code})
        problem = contradiction(url, served, status, code)
        if problem:
            problems.append(problem)
    return out, problems


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--write", help="write the fixture here")
    parser.add_argument("--record", help="ask the public hosts, and write what they answered here")
    args = parser.parse_args()
    if args.record:
        recording, problems = record()
        dump(recording, args.record)
        for problem in problems:
            print(problem, file=sys.stderr)
        if problems:
            return 1
        print(f"recorded {len(recording['listings'])} listings and {len(recording['routes'])} routes at "
              f"{recording['recorded_at']}")
    check_routes(load(RECORD))
    fixture = document(load(RECORD), load(ERRORS))
    if args.write:
        dump(fixture, args.write)
    calls = collections.Counter(case["call"] for case in fixture["cases"])
    print(f"{len(fixture['cases'])} cases: " + ", ".join(f"{count} {call}" for call, count in sorted(calls.items())))
    return 0


if __name__ == "__main__":
    sys.exit(main())
