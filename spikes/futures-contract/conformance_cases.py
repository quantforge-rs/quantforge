#!/usr/bin/env python3
"""What the futures conformance gate holds Binance's two lines to: which of
the other models' cases are the positive evidence of each cell of the parity
matrix, and one position's life on four contracts from the same economic
inputs.

It writes what `tests/futures_gate/` runs:

    python3 -I spikes/futures-contract/conformance_cases.py --write tests/fixtures/binance_futures_conformance_cases.json

Two things are written.

The plan. For every cell of `docs/parity/cells.txt` whose evidence the
matrix gives to this gate's story, on the linear and the inverse family, it
names the cases of this directory's other models that show the cell's
operation done: a read that came to an answer, an entry that filled, a stop
read back as covering its position. A refusal, a fault and an unknown outcome
are run beside them, and are never the evidence that an operation works. A
cell whose promised operation has no such case fails this script, so that a
gate cannot pass on what was skipped, refused or never written. The Rust
chooses none of it.

The matched lives. One position on each of four contracts, long and short:
`BTCUSDT` and `SOLUSDT` of USDⓈ-M, and of COIN-M `BTCUSD_PERP`, whose
contract is worth 100 USD, and `ETHUSD_PERP`, whose contract is worth 10.
Every life is sized from the same capital in USD at its entry price, the
same risk, stop distance and leverage, filled, held over one funding time
and closed after the same move. What each comes to is worked out here per
contract: a quantity in base asset or in whole contracts, and money in the
contract's own settlement asset. Nothing is compared across contracts but
what the economics make equal, so a quantity formula copied from one
contract to another cannot pass: this script fails where a face value, a
formula or a rounding taken from another contract would give the same
answer.

Every venue answer follows the shapes of `order_cases.py`'s, which follow
the response examples of Binance's pages, with figures made to fit each
other: no key was used. Nothing here is a credential, and no row comes from
the Rust.

Standard library only. Run it with `python3 -I`, from the repository root.
"""

import argparse
import collections
import decimal
import hashlib
import json
import math
import sys
import tomllib
from fractions import Fraction

FIXTURE_FORMAT = 1

# The story the matrix gives this gate's evidence to.
STORY = "ALG-765"

MATRIX = "docs/parity/matrix.toml"
CELLS = "docs/parity/cells.txt"

# The other models' fixtures, by the name of the suite that runs them.
SOURCES = {
    "reads": "tests/fixtures/binance_futures_account_cases.json",
    "orders": "tests/fixtures/binance_futures_order_cases.json",
    "stops": "tests/fixtures/binance_futures_stop_cases.json",
    "recovery": "tests/fixtures/binance_futures_recovery_cases.json",
    "sizing": "tests/fixtures/sizing_cases.json",
}
ENDPOINTS = "tests/fixtures/binance_futures_endpoints.json"

FAMILIES = ("linear", "inverse")
SIDES = ("long", "short")
BACKENDS = ("sqlite", "postgres")

# What a suite's run is evidence of. A suite that carries a position through
# a store is a replay and a real store at once, of the backend it ran on.
SUITES = {
    "reads": ["replay"],
    "sizing": ["replay"],
    "accounting": ["replay"],
    "orders": ["replay", "real_store"],
    "stops": ["replay", "real_store"],
    "recovery": ["replay", "real_store"],
    "matched_sizing": ["replay"],
    "matched_fills": ["replay"],
    "matched_accounting": ["replay"],
    "matched_policy": ["replay", "real_store"],
    "matched_lives": ["replay", "real_store"],
    "identity": ["real_store"],
}

# Every operation the story promises, and the capability of the matrix whose
# cells it is evidence for. `per` says what a cell of it is told apart by.
OPERATIONS = [
    ("metadata", "data.instruments", "family",
     "A line's instruments read from its listing: kind, status, assets, face value, tick, steps and limits"),
    ("universe", "futures.universe", "family",
     "Universe rule 1 over that listing: what is kept, and what is refused with its reason"),
    ("prices", "data.prices", "family",
     "The mark, the index and the book of a contract, each with its source and time, and the index a USD pool is "
     "measured at"),
    ("account", "futures.account_checks", "family",
     "The account's kind, wallets and pools, and an instrument's position mode and margin mode: one-way passes, and "
     "hedge mode is refused by name"),
    ("leverage", "futures.leverage", "family",
     "A leverage set within the account's brackets on a flat instrument, and read back"),
    ("position", "futures.position", "side",
     "A position read with its side, size, entry, mark, margin and leverage, in its line's unit"),
    ("liquidation", "futures.position", "side",
     "The liquidation price as the venue gives it, or none with the reason, and the order the venue placed to "
     "liquidate a position"),
    ("sizing", "futures.sizing", "side",
     "An entry sized from risk, every refusal included"),
    ("entry", "futures.entry", "backend",
     "A market entry sent once, read back and filled, its intent carried through the ledger"),
    ("close", "futures.exit", "backend",
     "A reduce-only market close held to what is still held, read back and filled"),
    ("stop_inspect", "futures.native_stop", "backend",
     "A stop placed on the venue and read back as covering the position before it counts as protected"),
    ("stop_replace", "futures.native_stop", "backend",
     "A stop replaced through a bridge, the position never bare"),
    ("stop_recover", "futures.native_stop", "backend",
     "A stop that triggered while nothing ran, found by reading the venue back"),
    ("private_recovery", "futures.monitoring", "backend",
     "A position followed on its account's stream and read back into the store after a restart"),
    ("accounting", "futures.accounting", "backend",
     "What a closed cycle made: gross, fees, funding and net in the settlement asset, provisional and then final"),
    ("matched_life", "futures.venue_equivalence", "backend",
     "One position's life from the same economic inputs on each contract of the family: sized from a policy the "
     "store hands back, carried through the ledger, its fills and what it made normalized exactly"),
    ("identity", "futures.backend_identity", "side",
     "The same lives leave the same rows in SQLite and in PostgreSQL"),
]

# Whether a cell's passing run is recorded in `docs/parity/evidence.jsonl`.
# A cell passes on the whole of its capability's statement, and the gate
# records only where its cases are the whole of it: where the statement also
# holds a part that is not written yet, the result is adapter conformance,
# which the page shows and no record claims.
RECORDS = {
    "data.instruments": None,
    "data.prices": None,
    "futures.universe": None,
    "futures.leverage": None,
    "futures.position": None,
    "futures.sizing": None,
    "futures.venue_equivalence": None,
    "futures.backend_identity": None,
    "futures.account_checks": "portfolio margin is told by mainnet's wallet API, which no stand-in may play: the "
                              "adapter's own tests hold those cases, and ALG-767's routing is not written",
    "futures.entry": "ALG-745's executor is not written: what plays it in these lives does the least an executor "
                     "does",
    "futures.exit": "ALG-747's exits are not written: what plays the executor in these lives does the least one does",
    "futures.native_stop": "ALG-746's protector is not written: what plays it in these lives does the least one does",
    "futures.monitoring": "ALG-744's monitor is not written: these lives call the stream, the readings and the "
                          "readiness one at a time",
    "futures.accounting": "ALG-747's exits are not written: a cycle's accounting is derived here from fills and "
                          "income that these lives read themselves",
}

# The cells of the story that this gate does not run, and what holds each
# until it does. None of them is passed by anything here.
NOT_RUN = {
    "config.select": ("tests/policy/routes.rs, tests/futures_data/command.rs",
                      "selecting a profile by flag, variable and stored profile is ALG-750's and ALG-767's, which "
                      "are not written"),
    "futures.routing": ("tests/policy/routes.rs",
                        "routing every request by its persisted profile is ALG-767's, which is not written"),
    "transport.rate_budget": ("src/exchange/binance/transport/tests/",
                              "the budget is held on a paused clock inside the crate, where a transcript states no "
                              "weight"),
    "errors.taxonomy": ("src/exchange/binance/futures/tests.rs",
                        "every code of both lines' error pages is held to its kind inside the crate"),
    "data.sync": ("tests/futures_data/sync.rs", "the sync cases of market_data_cases.py run on both stores there"),
    "data.validate": ("tests/futures_data/sync.rs", "the sync cases of market_data_cases.py run on both stores there"),
    "data.live": ("tests/futures_data/sync.rs, tests/futures_data/live.rs",
                  "the stream cases of market_data_cases.py run on both stores there"),
}

# Where the live evidence of each held capability comes from, on Binance's
# futures demo. `keys` says whether it needs an account's.
LIVE = {
    "data.instruments": ("tests/futures_gate/live.rs", False),
    "data.prices": ("tests/futures_gate/live.rs", False),
    "futures.universe": ("tests/futures_gate/live.rs", False),
    "futures.account_checks": ("tests/policy/account.rs", True),
    "futures.leverage": ("tests/policy/account.rs", True),
    "futures.position": ("tests/policy/account.rs, tests/policy/orders.rs", True),
    "futures.entry": ("tests/policy/orders.rs", True),
    "futures.exit": ("tests/policy/orders.rs", True),
    "futures.native_stop": ("tests/policy/stops.rs", True),
    "futures.monitoring": ("tests/policy/stream.rs", True),
    "futures.accounting": ("tests/policy/stream.rs", True),
}

# ---------------------------------------------------------------------------
# Exact arithmetic


def frac(text):
    return Fraction(str(text))


def places(text):
    """How many decimal places `text` is written with."""
    return len(text.partition(".")[2])


def half_even(value, at):
    """`value` as a whole number of units of 10^-at, half to even."""
    scaled = abs(value) * 10 ** at
    whole = scaled.numerator // scaled.denominator
    rest = scaled - whole
    if rest > Fraction(1, 2) or (rest == Fraction(1, 2) and whole % 2 == 1):
        whole += 1
    return -whole if value < 0 else whole


def text_at(units, at):
    """A whole number of units of 10^-at as decimal text of that scale."""
    sign = "-" if units < 0 else ""
    digits = str(abs(units)).rjust(at + 1, "0")
    return sign + (digits if at == 0 else digits[:-at] + "." + digits[-at:])


def fixed(value, at):
    """`value` at exactly `at` places, which must hold it."""
    scaled = value * 10 ** at
    assert scaled.denominator == 1, f"{value} has more than {at} places"
    return text_at(scaled.numerator, at)


def bare(text):
    """Decimal text without its trailing zeros."""
    if "." in text:
        text = text.rstrip("0").rstrip(".")
    return "0" if text in ("", "-0") else text


AMOUNT_PLACES = 12


def amount(value):
    """An amount as sizing reports one: exact where it has no more places
    than twelve, half to even at twelve where it has more, zeros dropped."""
    return bare(text_at(half_even(value, AMOUNT_PLACES), AMOUNT_PLACES))


WIRE_PLACES = 8


def wire(value):
    """An amount as Binance writes one in an answer: eight places."""
    return text_at(half_even(value, WIRE_PLACES), WIRE_PLACES)


def floor_to(value, grid):
    return math.floor(value / grid) * grid


def ceil_to(value, grid):
    return math.ceil(value / grid) * grid


# ---------------------------------------------------------------------------
# The contracts, and the inputs every life shares

OWNER = "k3x9p2"
ACCOUNT = "9001234"
PROFILE = "main"

# 2026-10-20T00:00:00Z, the day of the other models' scenarios.
T = 1_792_454_400_000
SCENARIO_MS = T + 5_000

# What sizing is handed, as sizing.py's cases date their inputs.
NOW_MS = T
RULES_AT_MS = T - 60_000
BRACKETS_AT_MS = T - 90_000
FEES_AT_MS = T - 120_000
ACCOUNT_AT_MS = T - 2_000

# The same for every life, whatever its contract.
INPUTS = {
    "capital_usd": "15000",
    "risk_percent": "1",
    "stop_percent": "3",
    "leverage": "5",
    "taker_fee": "0.0005",
    "maker_fee": "0.0002",
    "slip_ticks": 2,
    "exit_move_percent": "2",
    "funding_rate": "0.0001",
    "capital_places": 8,
}

# The contracts: the line, the symbol, its coin and what it settles in, the
# price an alert expects, and the face value this model holds each inverse
# contract to. The tick, the steps and the limits are read from the listing
# sizing.py records, and held to these.
CONTRACTS = [
    {"line": "linear", "symbol": "BTCUSDT", "base": "BTC", "settle": "USDT", "price": "84123.4", "face": None},
    {"line": "linear", "symbol": "SOLUSDT", "base": "SOL", "settle": "USDT", "price": "234.23", "face": None},
    {"line": "inverse", "symbol": "BTCUSD_PERP", "base": "BTC", "settle": "BTC", "price": "84123.4", "face": "100"},
    {"line": "inverse", "symbol": "ETHUSD_PERP", "base": "ETH", "settle": "ETH", "price": "3012.34", "face": "10"},
]

EXCHANGE = {"linear": "BinanceLinear", "inverse": "BinanceInverse"}
CATEGORY = {"linear": "Linear", "inverse": "Inverse"}
API = {"linear": "/fapi", "inverse": "/dapi"}


def instrument_id(contract):
    return {"exchange": EXCHANGE[contract["line"]], "symbol": contract["symbol"], "settle": contract["settle"]}


def account_ref():
    return {"venue": "Binance", "environment": "Demo", "venue_account_id": {"Venue": ACCOUNT}}


def rules_of(contract, sizing):
    """A contract's rules as the listing gives them, held to what this model
    takes each contract for."""
    key = f"binance {contract['line']} {contract['symbol']}"
    listed = sizing["instruments"][key]
    assert listed["id"] == instrument_id(contract), key
    unit = "Base" if contract["line"] == "linear" else "Contracts"
    face = listed["inverse"]["face_value"] if listed["inverse"] else None
    assert face == contract["face"], f"{key}: the listing's face value is {face}"
    assert set(listed["market_step"]) == {unit}, f"{key}: its quantity is not in {unit}"
    return {
        "key": key,
        "unit": unit,
        "tick": listed["tick"],
        "step": listed["market_step"][unit],
        "min": listed["market_min_qty"][unit],
        "max": listed["market_max_qty"][unit],
        "min_notional": listed["min_notional"]["amount"] if listed["min_notional"] else None,
        "tiers": sizing["tiers"][key],
    }


# ---------------------------------------------------------------------------
# Sizing (ADR 0002 §6), worked out twice


def unit_loss(line, face, entry, stop):
    """What one unit loses between two prices, in the settlement asset."""
    if line == "linear":
        return abs(entry - stop)
    return face * abs(1 / entry - 1 / stop)


def sized(contract, rules, side, capital):
    """An entry sized in exact rational arithmetic: every figure a sized
    entry carries, as text."""
    line, face = contract["line"], frac(contract["face"]) if contract["face"] else None
    entry, tick, step = frac(contract["price"]), frac(rules["tick"]), frac(rules["step"])
    budget = capital * frac(INPUTS["risk_percent"]) / 100
    fallback = frac(INPUTS["stop_percent"]) / 100
    # Away from the entry: down for a long, up for a short.
    stop = floor_to(entry * (1 - fallback), tick) if side == "long" else ceil_to(entry * (1 + fallback), tick)
    loss = unit_loss(line, face, entry, stop)
    quantity = floor_to(budget / loss, step)
    assert frac(rules["min"]) <= quantity <= frac(rules["max"]), "a matched life is one the contract takes"
    notional = quantity * entry if line == "linear" else quantity * face
    in_settle = notional if line == "linear" else notional / entry
    if rules["min_notional"] is not None:
        assert notional >= frac(rules["min_notional"])
    leverage, taker = frac(INPUTS["leverage"]), frac(INPUTS["taker_fee"])
    margin, fees = in_settle / leverage, in_settle * taker * 2
    allowed = [frac(tier["cap"]["amount"]) for tier in rules["tiers"] if frac(tier["max_leverage"]) >= leverage]
    cap = max(allowed)
    assert in_settle <= cap and margin + fees <= capital and budget <= capital
    return {
        "budget": budget, "stop": stop, "quantity": quantity, "unit_loss": loss, "risk": quantity * loss,
        "notional": notional, "in_settle": in_settle, "margin": margin, "fees": fees, "cap": cap,
    }


def sized_again(contract, rules, side, capital):
    """The stop and the quantity once more, in decimals of sixty digits and
    by other steps: a quotient taken first, and only then put on the grid."""
    with decimal.localcontext() as context:
        context.prec = 60
        def number(value):
            return decimal.Decimal(str(value))

        entry, tick, step = number(contract["price"]), number(rules["tick"]), number(rules["step"])
        budget = number(fixed(capital, INPUTS["capital_places"])) * number(INPUTS["risk_percent"]) / 100
        fallback = number(INPUTS["stop_percent"]) / 100
        if side == "long":
            stop = (entry * (1 - fallback) / tick).to_integral_value(decimal.ROUND_FLOOR) * tick
        else:
            stop = (entry * (1 + fallback) / tick).to_integral_value(decimal.ROUND_CEILING) * tick
        if contract["line"] == "linear":
            raw = budget / abs(entry - stop)
        else:
            # R ÷ (F × |1/E − 1/S|) as R × E × S ÷ (F × |E − S|).
            raw = budget * entry * stop / (number(contract["face"]) * abs(entry - stop))
        quantity = (raw / step).to_integral_value(decimal.ROUND_FLOOR) * step
        return stop, quantity


def sizing_case(contract, rules, side, capital, figures):
    settle, line = contract["settle"], contract["line"]
    stop_text = fixed(figures["stop"], places(rules["tick"]))
    quantity_text = fixed(figures["quantity"], places(rules["step"]))
    capital_money = {"amount": bare(fixed(capital, INPUTS["capital_places"])), "asset": settle}

    def setting(value):
        return {"value": value, "source": "Asset"}

    name = f"matched-{line}-{contract['symbol']}-{side}"
    return {
        "id": name,
        "note": f"{INPUTS['capital_usd']} USD of capital at {contract['price']}, {INPUTS['risk_percent']} % at risk, "
                f"a stop {INPUTS['stop_percent']} % away and leverage {INPUTS['leverage']}, on {contract['symbol']}",
        "cell": f"futures.sizing/binance/{line}/{side}",
        "inputs": {
            "profile": {"id": PROFILE, "account_ref": account_ref(), "category": CATEGORY[line], "owner_tag": OWNER},
            "policy": {"capital": capital_money, "risk_percent": INPUTS["risk_percent"],
                       "stop_percent": INPUTS["stop_percent"], "leverage": INPUTS["leverage"]},
            "snapshot": {
                "format": 1, "profile": PROFILE, "account": account_ref(), "revision": 3,
                "instrument": instrument_id(contract),
                "risk_percent": setting(INPUTS["risk_percent"]),
                "stop_percent": setting(INPUTS["stop_percent"]),
                "leverage": setting(INPUTS["leverage"]),
                "capital": capital_money, "capital_revision": 2,
            },
            "side": side.capitalize(),
            "expected_price": contract["price"],
            "signal_stop": None,
            "instrument": rules["key"],
            "rules_at_ms": RULES_AT_MS,
            "brackets": rules["key"],
            "brackets_at_ms": BRACKETS_AT_MS,
            "fees": {"maker": INPUTS["maker_fee"], "taker": INPUTS["taker_fee"]},
            "fees_at_ms": FEES_AT_MS,
            "account": {
                "account": account_ref(), "kind": "Standard",
                "multi_asset_margin": False if line == "linear" else None,
                "wallets": [{"balance": capital_money, "available": capital_money}],
                "pools": [{"scope": {"Asset": settle}, "available": capital_money}],
                "observed_at_ms": ACCOUNT_AT_MS,
            },
            "reserved": {"amount": "0", "asset": settle},
            "usd_index": None,
            "prices": None,
            "now_ms": NOW_MS,
        },
        "expect": {"status": "sized", "stop": stop_text, "qty": quantity_text},
        "result": {
            "settle": settle,
            "warnings": [],
            "budget": amount(figures["budget"]),
            "stop": stop_text,
            "qty": quantity_text,
            "unit_loss": amount(figures["unit_loss"]),
            "risk": amount(figures["risk"]),
            "notional": amount(figures["notional"]),
            "notional_settle": amount(figures["in_settle"]),
            "initial_margin": amount(figures["margin"]),
            "fee_allowance": amount(figures["fees"]),
            "required_margin": amount(figures["margin"] + figures["fees"]),
            "bracket_cap": amount(figures["cap"]),
            "pool": settle,
            "required_in_pool": amount(figures["margin"] + figures["fees"]),
            "free_margin": amount(capital),
            "status": "sized",
        },
    }


# ---------------------------------------------------------------------------
# One life: the fills, the funding, and what the venue reports of each


def moved(price, tick, by, favourable, side):
    """`price` moved `by` of itself, in the position's favour or against it,
    on the tick."""
    up = (side == "long") == favourable
    return floor_to(price * (1 + by if up else 1 - by), tick)


def life_figures(contract, rules, side, figures):
    """What a position of the sized quantity does: where it fills, what it
    pays and is paid, and what closing it realizes, each as the venue would
    write it."""
    line, face = contract["line"], frac(contract["face"]) if contract["face"] else None
    tick, quantity = frac(rules["tick"]), figures["quantity"]
    entry = frac(contract["price"])
    direction = 1 if side == "long" else -1
    # A market entry fills a little worse than the alert expected.
    filled_at = entry + direction * INPUTS["slip_ticks"] * tick
    closed_at = moved(entry, tick, frac(INPUTS["exit_move_percent"]) / 100, True, side)
    taker, rate = frac(INPUTS["taker_fee"]), frac(INPUTS["funding_rate"])

    def worth(price):
        """The position's value at `price`, in the settlement asset."""
        return quantity * price if line == "linear" else quantity * face / price

    if line == "linear":
        gross = quantity * (closed_at - filled_at) * direction
    else:
        gross = quantity * face * (1 / filled_at - 1 / closed_at) * direction
    return {
        "filled_at": filled_at,
        "closed_at": closed_at,
        "mark": entry,
        "entry_fee": worth(filled_at) * taker,
        "close_fee": worth(closed_at) * taker,
        # A long pays a positive rate, and a short is paid it.
        "funding": -direction * worth(entry) * rate,
        "gross": gross,
        "entry_worth": worth(filled_at),
        "close_worth": worth(closed_at),
        "unrealized": gross,
    }


def fill_risk_case(contract, rules, side, figures, life, entry_case):
    """What the entry's one fill risked, beside what was sized."""
    line, face = contract["line"], frac(contract["face"]) if contract["face"] else None
    entry, quantity = frac(contract["price"]), figures["quantity"]
    expected = quantity * unit_loss(line, face, entry, figures["stop"])
    actual = quantity * unit_loss(line, face, life["filled_at"], figures["stop"])
    past = (life["filled_at"] <= figures["stop"]) if side == "long" else (life["filled_at"] >= figures["stop"])
    assert not past and actual > expected, "the fill was worse than the alert's price, and short of the stop"
    quantity_text = fixed(quantity, places(rules["step"]))
    result = {
        "status": "reported",
        "filled": quantity_text,
        "expected": amount(expected),
        "actual": amount(actual),
        "deviation": amount(actual - expected),
        "budget": amount(figures["budget"]),
        "exceeds_budget": actual > figures["budget"],
        "past_stop": False,
    }
    return {
        "id": f"{entry_case['id']}-fill",
        "note": f"Filled whole {INPUTS['slip_ticks']} ticks worse than the alert expected",
        "entry": entry_case["id"],
        "fills": [{"price": fixed(life["filled_at"], places(rules["tick"])),
                   "quantity": {rules["unit"]: quantity_text}}],
        "expect": {"filled": quantity_text, "exceeds_budget": result["exceeds_budget"]},
        "result": result,
    }


ENTRY_ORDER = 8_389_765_520
ENTRY_TRADE = 698_760


def order_answer(contract, client_id, order_id, side, quantity, reduce_only, at_ms, filled_at=None):
    """An order as Binance answers it: an acknowledgement, or the order read
    back once it has filled."""
    answer = {
        "clientOrderId": client_id,
        "executedQty": quantity if filled_at else "0",
        "orderId": order_id,
        "origQty": quantity,
        "origType": "MARKET",
        "price": "0",
        "reduceOnly": reduce_only,
        "side": side,
        "positionSide": "BOTH",
        "status": "FILLED" if filled_at else "NEW",
        "stopPrice": "0",
        "closePosition": False,
        "symbol": contract["symbol"],
        "timeInForce": "GTC",
        "type": "MARKET",
        "updateTime": at_ms,
        "workingType": "CONTRACT_PRICE",
        "priceProtect": False,
        "priceMatch": "NONE",
        "selfTradePreventionMode": "EXPIRE_MAKER",
    }
    if filled_at:
        answer["avgPrice"] = filled_at
        answer["time"] = at_ms
    else:
        answer["cumQty"] = "0"
    if contract["line"] == "linear":
        answer["goodTillDate"] = 0
        if filled_at:
            answer["cumQuote"] = bare(fixed(frac(quantity) * frac(filled_at), places(quantity) + places(filled_at)))
    else:
        answer["pair"] = contract["symbol"].split("_")[0]
        if filled_at:
            answer["cumBase"] = "0"
    return answer


def asked(method, path, query, answer):
    return {"host": "rest", "method": method, "path": path, "query": query, "signed": True, "status": 200,
            "answer": answer}


def life(contract, rules, side, figures, moves):
    """One position's life as a scenario of `order_cases.py`'s shape, which
    `tests/execution/binance.rs` carries through a route and the ledger; the
    fills the store must then hold; and what the cycle made."""
    line, symbol, settle = contract["line"], contract["symbol"], contract["settle"]
    api, unit = API[line], rules["unit"]
    price_places, quantity = places(rules["tick"]), fixed(figures["quantity"], places(rules["step"]))
    filled_at, closed_at = fixed(moves["filled_at"], price_places), fixed(moves["closed_at"], price_places)
    opens, closes = ("BUY", "SELL") if side == "long" else ("SELL", "BUY")
    entry_id, close_id = f"qf1-{OWNER}-1-1-e1", f"qf1-{OWNER}-1-2-c1"
    entry_order, close_order = ENTRY_ORDER, ENTRY_ORDER + 1
    entry_trade, close_trade = ENTRY_TRADE, ENTRY_TRADE + 1
    at = [SCENARIO_MS + 1_000 * step for step in range(1, 5)]
    signed = quantity if side == "long" else "-" + quantity
    pair = symbol.split("_")[0]

    def trade(trade_id, order_id, way, price, fee, realized, worth, at_ms):
        return {
            "symbol": symbol, "id": trade_id, "orderId": order_id, "pair": pair if line == "inverse" else symbol,
            "side": way, "price": price, "qty": quantity, "realizedPnl": realized, "marginAsset": settle,
            "commission": wire(fee), "commissionAsset": settle, "time": at_ms, "positionSide": "BOTH",
            "buyer": way == "BUY", "maker": False,
            "quoteQty": bare(fixed(worth, places(quantity) + price_places)) if line == "linear" else "0",
            "baseQty": "0" if line == "linear" else wire(worth),
        }

    def stored(trade_id, order_id, way, price, fee, realized, at_ms):
        return {
            "trade_id": str(trade_id), "venue_order_id": str(order_id), "client_id": None,
            "instrument": instrument_id(contract), "origin": "Client", "side": way.capitalize(), "price": price,
            "quantity": {unit: quantity}, "fee": {"amount": wire(fee), "asset": settle},
            "realized_pnl": {"amount": realized, "asset": settle}, "time_ms": at_ms, "source": "Query",
        }

    mark = fixed(moves["closed_at"], price_places) + "0" * (8 - price_places)
    if line == "linear":
        held = [{
            "symbol": symbol, "positionSide": "BOTH", "positionAmt": signed, "entryPrice": filled_at,
            "breakEvenPrice": filled_at, "markPrice": mark, "unRealizedProfit": wire(moves["unrealized"]),
            "liquidationPrice": "0", "isolatedMargin": "0",
            "notional": wire(moves["close_worth"] * (1 if side == "long" else -1)), "marginAsset": settle,
            "isolatedWallet": "0", "initialMargin": wire(moves["close_worth"] / frac(INPUTS["leverage"])),
            "maintMargin": wire(moves["close_worth"] * Fraction(4, 1000)),
            "positionInitialMargin": wire(moves["close_worth"] / frac(INPUTS["leverage"])),
            "openOrderInitialMargin": "0", "adl": 2, "bidNotional": "0", "askNotional": "0", "updateTime": at[1],
        }]
        position_query = f"symbol={symbol}"
        position_path = f"{api}/v3/positionRisk"
    else:
        held = [{
            "symbol": symbol, "positionAmt": signed, "entryPrice": filled_at, "breakEvenPrice": filled_at,
            "markPrice": mark, "unRealizedProfit": wire(moves["unrealized"]), "liquidationPrice": "0",
            "leverage": INPUTS["leverage"], "maxQty": "50", "marginType": "cross", "isolatedMargin": "0.00000000",
            "isAutoAddMargin": "false", "positionSide": "BOTH", "updateTime": 0,
        }]
        position_query = f"marginAsset={settle}"
        position_path = f"{api}/v1/positionRisk"

    def place(way, client_id, reduce_only):
        reduce = "&reduceOnly=true" if reduce_only else ""
        return (f"symbol={symbol}&side={way}&positionSide=BOTH&type=MARKET&quantity={quantity}{reduce}"
                f"&newClientOrderId={client_id}&newOrderRespType=ACK")

    def read_back(client_id, sent_ms, now_ms):
        return (f"symbol={symbol}&origClientOrderId={client_id}",
                f"symbol={symbol}&startTime={sent_ms}&endTime={now_ms}&limit=1000")

    def stands(state, order):
        return {"state": state, "order": order, "attempts": 1}

    realized = wire(moves["gross"])
    entry_trade_row = trade(entry_trade, entry_order, opens, filled_at, moves["entry_fee"], "0",
                            moves["entry_worth"], at[0])
    close_trade_row = trade(close_trade, close_order, closes, closed_at, moves["close_fee"], realized,
                            moves["close_worth"], at[2])
    entry_read, entry_trades = read_back(entry_id, at[0], at[1])
    close_read, close_trades = read_back(close_id, at[2], at[3])
    open_position = {"side": side.capitalize(), "size": quantity}
    steps = [
        {
            "do": "entry", "at_ms": at[0], "intent": "entry", "quantity": quantity, "client_order_id": entry_id,
            "outcome": {"ok": {"client_order_id": entry_id, "venue_order_id": str(entry_order),
                               "acknowledged_at_ms": at[0]}},
            "asked": [asked("POST", f"{api}/v1/order", place(opens, entry_id, False),
                            order_answer(contract, entry_id, entry_order, opens, quantity, False, at[0]))],
            "states": {"entry": stands("submitting", "recorded")},
            "fills": [], "position": open_position, "orders_sent": 1,
        },
        {
            "do": "resume", "at_ms": at[1], "intent": "entry", "client_order_id": entry_id, "resumed": "settled",
            "asked": [
                asked("GET", f"{api}/v1/order", entry_read,
                      order_answer(contract, entry_id, entry_order, opens, quantity, False, at[0], filled_at)),
                asked("GET", f"{api}/v1/userTrades", entry_trades, [entry_trade_row]),
            ],
            "states": {"entry": stands("filled", "reported")},
            "fills": [str(entry_trade)], "position": open_position, "orders_sent": 1,
        },
        {
            "do": "close", "at_ms": at[2], "intent": "exit", "quantity": quantity, "client_order_id": close_id,
            "outcome": {"ok": {"client_order_id": close_id, "venue_order_id": str(close_order),
                               "acknowledged_at_ms": at[2]}},
            "asked": [
                asked("GET", position_path, position_query, held),
                asked("POST", f"{api}/v1/order", place(closes, close_id, True),
                      order_answer(contract, close_id, close_order, closes, quantity, True, at[2])),
            ],
            "states": {"entry": stands("filled", "reported"), "exit": stands("submitting", "recorded")},
            "fills": [str(entry_trade)], "position": None, "orders_sent": 2,
        },
        {
            "do": "resume", "at_ms": at[3], "intent": "exit", "client_order_id": close_id, "resumed": "settled",
            "asked": [
                asked("GET", f"{api}/v1/order", close_read,
                      order_answer(contract, close_id, close_order, closes, quantity, True, at[2], closed_at)),
                asked("GET", f"{api}/v1/userTrades", close_trades, [close_trade_row]),
            ],
            "states": {"entry": stands("filled", "reported"), "exit": stands("filled", "reported")},
            "fills": [str(entry_trade), str(close_trade)], "position": None, "orders_sent": 2,
        },
    ]
    name = f"matched-{line}-{symbol}-{side}"
    stop_text = fixed(figures["stop"], price_places)
    scenario = {
        "name": name,
        "what": f"{symbol} {side}: an entry of {quantity} sized from the shared inputs, filled, and closed after a "
                f"move of {INPUTS['exit_move_percent']} % in its favour",
        "line": line, "environment": "demo", "account": ACCOUNT, "instrument": instrument_id(contract),
        "side": side.capitalize(),
        "signal": {"price": fixed(frac(contract["price"]), price_places), "stop": stop_text},
        "steps": steps,
    }
    fills = [
        stored(entry_trade, entry_order, opens, filled_at, moves["entry_fee"], "0", at[0]),
        stored(close_trade, close_order, closes, closed_at, moves["close_fee"], realized, at[2]),
    ]
    # Funding is booked while the position is held, between its two fills.
    funding_ms = at[1]
    ledger = [{
        "exchange": EXCHANGE[line], "id": "521", "kind": "Funding", "instrument": instrument_id(contract),
        "amount": {"amount": wire(moves["funding"]), "asset": settle}, "trade_id": None, "order_id": None,
        "time_ms": funding_ms,
    }]
    number = decimal.Decimal
    gross = number("0") + number(realized)
    fees = number(wire(moves["entry_fee"])) + number(wire(moves["close_fee"]))
    funding = number(wire(moves["funding"]))
    net = gross - fees + funding

    def money(value, source):
        return {"amount": {"amount": str(value), "asset": settle}, "source": source}

    settle_ms = 60_000
    read_at = at[2] + settle_ms + 1
    accounting = {
        "name": name,
        "instrument": instrument_id(contract),
        "side": side.capitalize(),
        "fills": fills,
        "ledger": ledger,
        "closed": True,
        "read": {"window": {"start_ms": at[0] - 300_000, "end_ms": read_at}, "at_ms": read_at, "whole": True},
        "settle_ms": settle_ms,
        "expected": {
            "pnl": {
                "settle": settle,
                "gross": money(gross, "Fills"),
                "fees": money(fees, "Fills"),
                "funding": money(funding, "IncomeRecords"),
                "net": money(net, "Derived"),
                "other_fees": [],
                "status": "Final",
            },
            "gaps": [],
            "trades": [str(entry_trade), str(close_trade)],
            "closing_trade": str(close_trade),
            # What is left of the position: nothing, in the step's own scale.
            "held": str(number(quantity) - number(quantity)),
            "adjustments": [],
        },
    }
    return scenario, fills, accounting, {"gross": gross, "fees": fees, "funding": funding, "net": net}


# ---------------------------------------------------------------------------
# The matched lives, and what would pass if a formula were copied


def capital_of(contract):
    """15,000 USD of capital in the contract's settlement asset: itself for
    a contract settled in USDT, and that many coins at the entry price for a
    coin-settled one, to the coin's eight places."""
    usd = frac(INPUTS["capital_usd"])
    if contract["line"] == "linear":
        return usd
    at = INPUTS["capital_places"]
    return Fraction(half_even(usd / frac(contract["price"]), at), 10 ** at)


def check_copied_formulas(contract, rules, side, capital, figures, moves, others):
    """Fails where an answer of this contract would also come of another
    contract's face value, of the other family's formula, or of another
    rounding: such a case could not tell a copied formula from a right one."""
    name = f"{contract['symbol']} {side}"
    entry, tick, step = frac(contract["price"]), frac(rules["tick"]), frac(rules["step"])
    budget, stop, quantity = figures["budget"], figures["stop"], figures["quantity"]
    fallback = frac(INPUTS["stop_percent"]) / 100
    toward = ceil_to(entry * (1 - fallback), tick) if side == "long" else floor_to(entry * (1 + fallback), tick)
    assert toward != stop, f"{name}: a stop rounded towards the entry is the same stop"
    up = ceil_to(budget / figures["unit_loss"], step)
    assert up != quantity and up * figures["unit_loss"] > budget, f"{name}: a quantity rounded up fits the budget"
    if contract["line"] == "linear":
        as_inverse = floor_to(budget / (abs(1 / entry - 1 / stop)), step)
        assert as_inverse != quantity, f"{name}: the inverse formula gives the linear quantity"
        return
    face = frac(contract["face"])
    as_linear = floor_to(budget / abs(entry - stop), step)
    assert as_linear != quantity, f"{name}: the linear formula gives the contract count"
    direction = 1 if side == "long" else -1
    for other in others:
        copied = floor_to(budget / unit_loss("inverse", frac(other), entry, stop), step)
        assert copied != quantity, f"{name}: a face value of {other} gives the same contract count"
        gross = quantity * frac(other) * (1 / moves["filled_at"] - 1 / moves["closed_at"]) * direction
        assert wire(gross) != wire(moves["gross"]), f"{name}: a face value of {other} realizes the same"
        fee = quantity * frac(other) / moves["filled_at"] * frac(INPUTS["taker_fee"])
        assert wire(fee) != wire(moves["entry_fee"]), f"{name}: a face value of {other} pays the same fee"
    as_linear_gross = quantity * (moves["closed_at"] - moves["filled_at"]) * direction
    assert wire(as_linear_gross) != wire(moves["gross"]), f"{name}: the linear formula realizes the same"
    # The one identity both families share: what was realized, valued at the
    # closing price, is the entry's worth in USD times the move.
    in_usd = quantity * face * (moves["closed_at"] - moves["filled_at"]) / moves["filled_at"] * direction
    assert moves["gross"] * moves["closed_at"] == in_usd, f"{name}: the realized amount is not the move's worth"


def matched(sizing):
    faces = sorted({contract["face"] for contract in CONTRACTS if contract["face"]}, key=int)
    assert faces == ["10", "100"], "two inverse contracts of different worth"
    cases, fills, scenarios, expected_fills, accounting, economics = [], [], [], {}, [], []
    for contract in CONTRACTS:
        rules = rules_of(contract, sizing)
        capital = capital_of(contract)
        for side in SIDES:
            figures = sized(contract, rules, side, capital)
            stop_again, quantity_again = sized_again(contract, rules, side, capital)
            name = f"{contract['symbol']} {side}"
            assert frac(stop_again) == figures["stop"], f"{name}: the two workings differ on the stop"
            assert frac(quantity_again) == figures["quantity"], f"{name}: the two workings differ on the quantity"
            # Within the budget, and one more step would not be.
            assert figures["risk"] <= figures["budget"] < figures["risk"] + frac(rules["step"]) * figures["unit_loss"]
            moves = life_figures(contract, rules, side, figures)
            others = [face for face in faces if face != contract["face"]] + ["1"]
            check_copied_formulas(contract, rules, side, capital, figures, moves, others)
            case = sizing_case(contract, rules, side, capital, figures)
            scenario, stored, cycle, made = life(contract, rules, side, figures, moves)
            # What the cycle made is what the wallet gained.
            wallet = decimal.Decimal(0)
            for row in stored:
                wallet += decimal.Decimal(row["realized_pnl"]["amount"]) - decimal.Decimal(row["fee"]["amount"])
            wallet += made["funding"]
            assert wallet == made["net"], f"{name}: the cycle's net is not what its wallet gained"
            assert made["gross"] > 0 and made["fees"] > 0, f"{name}: the move was in the position's favour"
            assert (made["funding"] < 0) == (side == "long"), f"{name}: a long pays a positive funding rate"
            cases.append(case)
            fills.append(fill_risk_case(contract, rules, side, figures, moves, case))
            scenarios.append(scenario)
            expected_fills[scenario["name"]] = stored
            accounting.append(cycle)
            # What one step of the contract is worth, in USD.
            step = frac(rules["step"])
            step_usd = step * frac(contract["price"]) if contract["line"] == "linear" else step * frac(contract["face"])
            economics.append({
                "life": scenario["name"], "line": contract["line"], "symbol": contract["symbol"], "side": side,
                "face_value": contract["face"], "quantity": {rules["unit"]: case["result"]["qty"]},
                "notional_usd": amount(figures["notional"]), "step_usd": amount(step_usd),
                "capital": case["inputs"]["policy"]["capital"],
                "net": {"amount": str(made["net"]), "asset": contract["settle"]},
            })
    check_matched(economics)
    return {
        "inputs": INPUTS,
        "contracts": CONTRACTS,
        "economics": economics,
        "sizing": cases,
        "fills": fills,
        "lives": {"format": 1, "scenario_ms": SCENARIO_MS, "scenarios": scenarios},
        "stored_fills": expected_fills,
        "accounting": accounting,
    }


def check_matched(economics):
    """The same inputs give each contract the same exposure in USD, as near
    as its own formula and its own grid allow, in quantities that have
    nothing in common."""
    budget = frac(INPUTS["capital_usd"]) * frac(INPUTS["risk_percent"]) / 100
    away = frac(INPUTS["stop_percent"]) / 100
    for row in economics:
        value, step = frac(row["notional_usd"]), frac(row["step_usd"])
        # A linear position loses its stop distance of what it is worth. An
        # inverse one loses its coin faster to a fall than to a rise, so a
        # long is sized that much smaller and a short that much larger.
        if row["line"] == "linear":
            target = budget / away
        elif row["side"] == "long":
            target = budget * (1 - away) / away
        else:
            target = budget * (1 + away) / away
        # Floored to the contract's step, less what the tick moved the stop
        # and what the capital's eight places left out.
        assert target - step - target / 1000 <= value <= target, \
            f"{row['life']}: {value} USD is not the exposure of {target} USD"
    for side in SIDES:
        quantities = [next(iter(row["quantity"].values())) for row in economics if row["side"] == side]
        assert len(set(quantities)) == len(CONTRACTS), f"{side}: two contracts are sized to the same raw quantity"
    by_side = collections.defaultdict(dict)
    for row in economics:
        if row["line"] == "inverse":
            by_side[row["side"]][row["face_value"]] = row
    for side, held in by_side.items():
        assert set(held) == {"10", "100"}, side
        small, large = held["10"], held["100"]
        # Within one of the larger contract: the same exposure, floored on
        # each contract's own grid, in counts that differ.
        assert abs(frac(small["notional_usd"]) - frac(large["notional_usd"])) < frac(large["step_usd"]), \
            f"{side}: the two inverse contracts carry different exposure"
        assert small["quantity"] != large["quantity"], f"{side}: the two inverse contracts count the same"


# ---------------------------------------------------------------------------
# The plan


def load(path):
    with open(path, encoding="utf-8") as handle:
        return json.load(handle)


def digest(path):
    with open(path, "rb") as handle:
        return "sha256:" + hashlib.sha256(handle.read()).hexdigest()


def owners(keyed, values):
    """The stories a keyed table gives a cell: under `all`, and under every
    key whose parts are all among the cell's values."""
    found = set()
    for key, stories in keyed.items():
        if key == "all" or all(part in values for part in key.split(".")):
            found.update(stories)
    return found


def cells_of_the_story():
    """Every required cell on a futures family whose evidence is this
    story's, with its capability."""
    with open(MATRIX, "rb") as handle:
        matrix = tomllib.load(handle)
    capabilities = {capability["id"]: capability for capability in matrix["capability"]}
    axes = ["artifact", "surface", "venue", "backend", "family", "side"]
    found = []
    with open(CELLS, encoding="utf-8") as handle:
        lines = handle.read().splitlines()
    assert lines[0] == f"revision {matrix['revision']}", "the cell ledger is of another revision"
    for line in lines[1:]:
        if not line or " " in line:
            continue
        name, *values = line.split("/")
        capability = capabilities[name]
        spanned = [axis for axis in axes if axis in capability["axes"]]
        assert len(spanned) == len(values), line
        by_axis = dict(zip(spanned, values))
        if by_axis.get("family") not in FAMILIES or STORY not in owners(capability["evidence"], values):
            continue
        found.append({"cell": line, "capability": name, "values": by_axis, "requires": capability["requires"]})
    return matrix, found


class Cases:
    """The other models' fixtures, and what of them is evidence of what."""

    def __init__(self):
        self.fixtures = {suite: load(path) for suite, path in SOURCES.items()}
        self.reads = [case for case in self.fixtures["reads"]["cases"] if case["environment"] == "demo"]
        self.orders = self.fixtures["orders"]["scenarios"]
        self.stops = self.fixtures["stops"]["scenarios"]
        self.recovery = self.fixtures["recovery"]["scenarios"]
        self.accounting = self.fixtures["recovery"]["accounting_cases"]
        self.sizing = self.fixtures["sizing"]["sizing"]

    def read(self, family, calls, positive):
        """The demo cases of `calls` on a line: those `positive` takes for
        the operation done, and the rest."""
        of = [case for case in self.reads if case["line"] == family and case["call"] in calls]
        done = [case["name"] for case in of if positive(case)]
        return done, [case["name"] for case in of if case["name"] not in done]

    @staticmethod
    def of(scenarios, family, side, positive):
        of = [told for told in scenarios if told["line"] == family and told["side"].lower() == side]
        done = [told["name"] for told in of if positive(told)]
        return done, [told["name"] for told in of if told["name"] not in done]


def ok(case):
    return case["expected"].get("ok") is not None


def does(told, action):
    return any(step["do"] == action for step in told["steps"])


def reached(told, intent, state):
    return any(step["states"].get(intent, {}).get("state") == state for step in told["steps"])


def came_to(step):
    return (step.get("outcome") or {}).get("ok")


def checks_of(cell, cases, lives):
    """The checks of one cell: each an operation, the suite that runs its
    cases, the cases that show it done, and the others run beside them."""
    values, capability = cell["values"], cell["capability"]
    family, side = values["family"], values.get("side")

    def check(operation, suite, found):
        positive, edges = found
        return {"operation": operation, "suite": suite, "positive": sorted(positive), "edges": sorted(edges)}

    def matched_of(names, tail=""):
        return [name for name in names
                if name.startswith(f"matched-{family}-") and name.endswith(f"-{side}{tail}")]

    if capability == "data.instruments":
        return [check("metadata", "reads",
                      cases.read(family, {"instruments"}, lambda case: ok(case) and case["expected"]["ok"]))]
    if capability == "futures.universe":
        def judged(case):
            verdicts = set((case["expected"].get("universe") or {}).values())
            return "kept" in verdicts and len(verdicts) > 1
        return [check("universe", "reads", cases.read(family, {"instruments"}, judged))]
    if capability == "data.prices":
        return [check("prices", "reads", cases.read(family, {"prices", "usd_index"}, ok))]
    if capability == "futures.account_checks":
        def passes(case):
            return ok(case) and case["expected"].get("arming") in (None, "hedge_mode")
        return [check("account", "reads", cases.read(family, {"account", "instrument_settings"}, passes))]
    if capability == "futures.leverage":
        return [check("leverage", "reads", cases.read(family, {"set_leverage", "leverage_brackets"}, ok))]
    if capability == "futures.position":
        def held(case):
            exposure = ok(case) and case["expected"]["ok"].get("exposure")
            return bool(exposure) and exposure["side"].lower() == side

        def told(case):
            return held(case) and set(case["expected"]["ok"]["liquidation"]) <= {"Price", "Unavailable"}
        position = cases.read(family, {"position"}, held)
        # A flat position and a refused one are neither side's.
        liquidation = (cases.read(family, {"position"}, told)[0], [])
        forced = Cases.of(cases.stops, family, side, lambda told: does(told, "liquidation"))
        return [check("position", "reads", position), check("liquidation", "reads", liquidation),
                check("liquidation", "stops", (forced[0], []))]
    if capability == "futures.sizing":
        of = [case for case in cases.sizing if case["cell"] == cell["cell"]]
        done = [case["id"] for case in of if case["result"]["status"] == "sized"]
        rest = [case["id"] for case in of if case["id"] not in done]
        return [check("sizing", "sizing", (done, rest)),
                check("sizing", "matched_sizing", (matched_of(lives["sizing"]), [])),
                check("sizing", "matched_fills", (matched_of(lives["fills"], "-fill"), []))]
    if capability == "futures.entry":
        return [check("entry", "orders", Cases.of(cases.orders, family, side,
                                                  lambda told: reached(told, "entry", "filled"))),
                check("entry", "matched_lives", (matched_of(lives["lives"]), []))]
    if capability == "futures.exit":
        def closed(told):
            return any(step["do"] == "close" and came_to(step) for step in told["steps"])
        # Of the stops' lives, a close that Binance took shows a close done.
        # One that was refused, as an exit is once the stop has closed the
        # position, is run beside them and shows none: where a side has no
        # other, the stops' lives are no evidence of its close at all, and
        # its refused one runs with the stop's own cells.
        with_a_close = Cases.of(cases.stops, family, side, lambda told: does(told, "close"))[0]
        by_name = {told["name"]: told for told in cases.stops}
        taken = [name for name in with_a_close if closed(by_name[name])]
        refused = [name for name in with_a_close if name not in taken]
        checks = [check("close", "orders", Cases.of(cases.orders, family, side,
                                                    lambda told: reached(told, "exit", "filled")))]
        if taken:
            checks.append(check("close", "stops", (taken, refused)))
        checks.append(check("close", "matched_lives", (matched_of(lives["lives"]), [])))
        return checks
    if capability == "futures.native_stop":
        def inspected(told):
            return any(step["do"] == "check" and step.get("coverage") == "ours" and step["protection"] == "protected"
                       for step in told["steps"])
        every = Cases.of(cases.stops, family, side, inspected)
        replaced = Cases.of(cases.stops, family, side,
                            lambda told: any(step["do"] == "replace" and came_to(step) for step in told["steps"]))
        recovered = Cases.of(cases.stops, family, side, lambda told: does(told, "away"))
        return [check("stop_inspect", "stops", every), check("stop_replace", "stops", (replaced[0], [])),
                check("stop_recover", "stops", (recovered[0], []))]
    if capability == "futures.monitoring":
        def restarted(told):
            at = [number for number, step in enumerate(told["steps"]) if step["do"] == "restart"]
            return bool(at) and any(step["do"] == "reconcile" and came_to(step) for step in told["steps"][at[0]:])
        return [check("private_recovery", "recovery", Cases.of(cases.recovery, family, side, restarted))]
    if capability == "futures.accounting":
        def final(told):
            return any(step["do"] == "account" and (came_to(step) or {}).get("accounting", {}).get("status") == "Final"
                       for step in told["steps"])
        exchange = EXCHANGE[family]
        of = [case for case in cases.accounting
              if case["instrument"]["exchange"] == exchange and case["side"].lower() == side]
        done = [case["name"] for case in of
                if case["expected"]["pnl"] and case["expected"]["pnl"]["status"] == "Final"]
        rest = [case["name"] for case in of if case["name"] not in done]
        return [check("accounting", "recovery", (Cases.of(cases.recovery, family, side, final)[0], [])),
                check("accounting", "accounting", (done, rest)),
                check("accounting", "matched_accounting", (matched_of(lives["accounting"]), []))]
    if capability == "futures.venue_equivalence":
        # Sized from a policy the store hands back, carried through the
        # ledger on that store, and accounted from the fills it then holds.
        return [check("matched_life", "matched_policy", (matched_of(lives["sizing"]), [])),
                check("matched_life", "matched_lives", (matched_of(lives["lives"]), [])),
                check("matched_life", "matched_accounting", (matched_of(lives["accounting"]), []))]
    if capability == "futures.backend_identity":
        every = []
        for suite, told in (("orders", cases.orders), ("stops", cases.stops), ("recovery", cases.recovery)):
            every += [f"{suite}:{name}" for name in sum(Cases.of(told, family, side, lambda told: True), [])]
        every += [f"matched_lives:{name}" for name in matched_of(lives["lives"])]
        return [check("identity", "identity", (every, []))]
    raise AssertionError(f"no plan for {capability}")


def plan(matrix, cells, cases, lives):
    held, not_run = [], []
    names = {
        "sizing": [case["id"] for case in lives["sizing"]],
        "fills": [case["id"] for case in lives["fills"]],
        "lives": [told["name"] for told in lives["lives"]["scenarios"]],
        "accounting": [case["name"] for case in lives["accounting"]],
    }
    for cell in cells:
        values, capability = cell["values"], cell["capability"]
        row = {"cell": cell["cell"], "capability": capability, "family": values["family"],
               "side": values.get("side"), "backend": values.get("backend"), "requires": cell["requires"]}
        if capability in NOT_RUN:
            held_by, why = NOT_RUN[capability]
            not_run.append({**row, "held_by": held_by, "why": why})
            continue
        assert capability in RECORDS, f"{capability} has cells of {STORY} and no plan"
        checks = checks_of(cell, cases, names)
        for check in checks:
            assert check["positive"], f"{cell['cell']}: no case shows {check['operation']} done ({check['suite']})"
            kinds = set(SUITES[check["suite"]])
            assert kinds & set(cell["requires"]), f"{cell['cell']}: {check['suite']} is no evidence it requires"
        waits = RECORDS[capability]
        live = LIVE.get(capability)
        assert ("live" in cell["requires"]) == (live is not None), f"{capability}: where its live evidence comes from"
        held.append({**row, "records": waits is None, "waits_for": waits, "checks": checks,
                     "live": {"by": live[0], "keys": live[1]} if live else None})
    return held, not_run


def check_plan(held, not_run, cells):
    """Every promised operation has a case that shows it done, on each
    family, each side and each store its capability spans."""
    assert len(held) + len(not_run) == len(cells)
    seen = collections.defaultdict(set)
    for row in held:
        for check in row["checks"]:
            seen[check["operation"]].add((row["family"], row["side"], row["backend"]))
            assert not set(check["positive"]) & set(check["edges"]), row["cell"]
    # No close that Binance refused, or that was never sent, is the evidence
    # of a close.
    stops = {told["name"]: told for told in load(SOURCES["stops"])["scenarios"]}
    for row in held:
        for check in row["checks"]:
            if (check["operation"], check["suite"]) == ("close", "stops"):
                for name in check["positive"]:
                    assert any(step["do"] == "close" and came_to(step) for step in stops[name]["steps"]), \
                        f"{row['cell']}: {name} has no close that was taken"
    for operation, capability, per, _ in OPERATIONS:
        sides = SIDES if per in ("side", "backend") else (None,)
        backends = BACKENDS if per == "backend" else (None,)
        if capability == "futures.backend_identity":
            backends = (None,)
        for family in FAMILIES:
            for side in sides:
                for backend in backends:
                    assert (family, side, backend) in seen[operation], \
                        f"no case shows {operation} done on {family} {side} {backend}"
    # Both inverse contracts are carried through a store on both sides.
    lives = collections.defaultdict(set)
    for row in held:
        if row["capability"] == "futures.venue_equivalence" and row["family"] == "inverse":
            for check in row["checks"]:
                if check["suite"] == "matched_lives":
                    lives[(row["backend"], row["side"])].update(check["positive"])
    for (backend, side), names in lives.items():
        assert names == {f"matched-inverse-{symbol}-{side}" for symbol in ("BTCUSD_PERP", "ETHUSD_PERP")}, \
            f"{backend} {side}: {names}"
    assert len(lives) == 4


# ---------------------------------------------------------------------------
# What is supported, and the values a venue does not give


def supported(cases, endpoints):
    """The instruments, accounts and modes the adapter takes and refuses on
    each line, each row with the cases that show it."""
    rows = []

    def row(what, linear, inverse, shown):
        for suite, names in shown:
            assert names, f"{what}: no case of {suite}"
        rows.append({"what": what, "linear": linear, "inverse": inverse,
                     "cases": [{"suite": suite, "names": sorted(names)} for suite, names in shown]})

    def reads(predicate, every=False):
        of = cases.fixtures["reads"]["cases"] if every else cases.reads
        return [case["name"] for case in of if predicate(case)]

    listings = {family: next(case for case in cases.reads
                             if case["line"] == family and case["call"] == "instruments"
                             and "kept" in (case["expected"].get("universe") or {}).values())
                for family in FAMILIES}
    verdicts = {family: sorted(set(listings[family]["expected"]["universe"].values()) - {"kept"})
                for family in FAMILIES}
    row("Instruments that trade", "a crypto perpetual settled in USDT, while its status is `TRADING`",
        "a coin-settled perpetual, while its status is `TRADING`",
        [("reads", [listings[family]["name"] for family in FAMILIES])])
    row("Instruments refused by rule 1", ", ".join(f"`{verdict}`" for verdict in verdicts["linear"]),
        ", ".join(f"`{verdict}`" for verdict in verdicts["inverse"]),
        [("reads", [listings[family]["name"] for family in FAMILIES])])
    faces = {listed["id"]["symbol"]: listed["inverse"]["face_value"]
             for listed in listings["inverse"]["expected"]["ok"] if listed["inverse"]}
    assert (faces["BTCUSD_PERP"], faces["ETHUSD_PERP"]) == ("100", "10"), faces
    row("Quantity", "base asset, on the contract's market-order step",
        "whole contracts, each worth the listing's `contractSize`: 100 USD for `BTCUSD_PERP`, 10 USD for "
        "`ETHUSD_PERP`",
        [("reads", [listings["inverse"]["name"]]), ("matched_sizing", [f"matched-inverse-{symbol}-long"
                                                                       for symbol in ("BTCUSD_PERP", "ETHUSD_PERP")])])
    row("Money", "USDT", "the contract's coin",
        [("matched_accounting", [f"matched-{contract['line']}-{contract['symbol']}-long"
                                 for contract in CONTRACTS])])
    served = sorted({(entry["line"], entry["environment"]) for entry in endpoints["endpoints"]})
    assert served == [(family, environment) for family in ("inverse", "linear")
                      for environment in ("demo", "mainnet")], served
    row("Environments", "mainnet and demo; `testnet` is refused", "mainnet and demo; `testnet` is refused",
        [("reads", reads(lambda case: case["call"] == "instruments" and ok(case) and case["expected"]["ok"]))])
    row("Account kind", "a standard account", "a standard account",
        [("reads", reads(lambda case: case["call"] == "account" and ok(case)))])
    pm = reads(lambda case: case["expected"].get("arming") == "portfolio_margin", every=True)
    row("Portfolio margin", "refused before a profile arms, on mainnet, where the wallet API says an account's kind",
        "the same", [("adapter", pm)])
    row("Position mode: one-way", "supported", "supported",
        [("reads", reads(lambda case: case["call"] == "instrument_settings" and ok(case)
                         and case["expected"].get("arming") is None))])
    row("Position mode: hedge", "refused as `hedge_mode`; never switched", "refused as `hedge_mode`; never switched",
        [("reads", reads(lambda case: case["expected"].get("arming") == "hedge_mode"))])
    for mode in ("Isolated", "Cross"):
        shown = reads(lambda case, mode=mode: case["call"] == "position" and ok(case)
                      and case["expected"]["ok"].get("exposure") and case["expected"]["ok"]["margin_mode"] == mode)
        assert {name.split("-")[0] for name in shown} == set(FAMILIES), f"{mode}: {shown}"
        row(f"Margin mode: {mode.lower()}", "supported", "supported", [("reads", shown)])
    multi = reads(lambda case: case["call"] == "account" and ok(case)
                  and case["expected"]["ok"].get("multi_asset_margin") is True)
    row("Multi-assets mode", "supported: one margin pool in USD", "COIN-M has none: each coin is a pool of its own",
        [("reads", multi)])
    return rows


def optional_values(matrix, cases):
    """Each value the matrix says Binance does not give: how it is shown,
    and the case that reads the other source instead."""
    def reads(predicate):
        return [case["name"] for case in cases.fixtures["reads"]["cases"] if predicate(case)]

    zero = reads(lambda case: case["call"] == "position" and ok(case) and case["environment"] == "demo"
                 and case["expected"]["ok"]["liquidation"] == {"Unavailable": "ReportedZero"})
    flat = reads(lambda case: case["call"] == "position" and ok(case) and case["environment"] == "demo"
                 and case["expected"]["ok"]["liquidation"] == {"Unavailable": "NoPosition"})
    liquidated = [told["name"] for told in cases.stops if does(told, "liquidation")]
    inverse = next(case for case in cases.reads if case["line"] == "inverse" and case["call"] == "instruments"
                   and case["expected"].get("ok"))
    assert all(listed["min_notional"] is None for listed in inverse["expected"]["ok"]), "COIN-M has no minimum notional"
    below = [case["id"] for case in cases.sizing
             if case["cell"].startswith("futures.sizing/binance/inverse") and case["result"].get("reason") == "below_min_qty"]
    # One life of each line and side whose entry and exit were both answered
    # with an acknowledgement and then read back as filled.
    acknowledged = [
        sorted(told["name"] for told in cases.orders
               if told["line"] == family and told["side"].lower() == side
               and reached(told, "entry", "filled") and reached(told, "exit", "filled"))[0]
        for family in FAMILIES for side in SIDES
    ]
    fingerprint = [case["name"] for case in cases.reads if case["call"] == "account" and ok(case)]
    shown = {
        "liquidationPrice": {
            "shown_as": "`Unavailable`, with `ReportedZero` on an open position and `NoPosition` on a flat one",
            "cases": [("reads", zero + flat)],
            "other_source": "A liquidation itself is read from the orders Binance placed, never from a price",
            "other_cases": [("stops", liquidated)],
        },
        "COIN-M minimum notional": {
            "shown_as": "no `min_notional` on the instrument",
            "cases": [("reads", [inverse["name"]])],
            "other_source": "The market-order minimum quantity still refuses an entry of less than one contract",
            "other_cases": [("sizing", below)],
        },
        "acknowledgement fills": {
            "shown_as": "an acknowledgement holds the order's name alone",
            "cases": [("orders", acknowledged)],
            "other_source": "The fills are read from the order and the account's trades",
            "other_cases": [("matched_lives", [f"matched-{contract['line']}-{contract['symbol']}-long"
                                               for contract in CONTRACTS])],
        },
        "futures account ID": {
            "shown_as": "the `accountAlias` every balance carries, and none made up where a line gives none",
            "cases": [("reads", fingerprint)],
            "other_source": "Outside mainnet a key's fingerprint stands in; mainnet arms no profile without the alias",
            "other_cases": [],
        },
    }
    rows = []
    for value in matrix["optional_value"]:
        assert value["venue"] == "binance"
        told = shown.pop(value["field"])
        for _, names in told["cases"]:
            assert names, f"{value['field']}: no case shows it"
        rows.append({
            "field": value["field"], "absent_when": value["absent_when"], "representation": value["representation"],
            "shown_as": told["shown_as"],
            "cases": [{"suite": suite, "names": sorted(names)} for suite, names in told["cases"]],
            "other_source": told["other_source"],
            "other_cases": [{"suite": suite, "names": sorted(names)} for suite, names in told["other_cases"]],
        })
    assert not shown, f"values the matrix does not list: {sorted(shown)}"
    return rows


# ---------------------------------------------------------------------------


def document():
    cases = Cases()
    lives = matched(cases.fixtures["sizing"])
    matrix, cells = cells_of_the_story()
    held, not_run = plan(matrix, cells, cases, lives)
    check_plan(held, not_run, cells)
    return {
        "format": FIXTURE_FORMAT,
        "written_by": "spikes/futures-contract/conformance_cases.py",
        "note": "What the futures conformance gate (tests/futures_gate/) holds Binance's two lines to, by "
                "spikes/futures-contract/conformance_cases.py: the cases of this directory's other models that are "
                "the positive evidence of each cell of the parity matrix, and one position's life on four contracts "
                "from the same economic inputs. Change a rule or a life there, never here, and write this file again: "
                "it names the other fixtures by their hashes, so a change to one of them is a change to this plan.",
        "story": STORY,
        "matrix_revision": matrix["revision"],
        "sources": [{"suite": suite, "fixture": path, "sha256": digest(path)} for suite, path in SOURCES.items()],
        "suites": SUITES,
        "operations": [{"id": operation, "capability": capability, "per": per, "what": what}
                       for operation, capability, per, what in OPERATIONS],
        "held": held,
        "not_run": not_run,
        "supported": supported(cases, load(ENDPOINTS)),
        "optional_values": optional_values(matrix, cases),
        "matched": lives,
    }


def dump(fixture, path):
    with open(path, "w", encoding="utf-8", newline="\n") as handle:
        json.dump(fixture, handle, indent=1, ensure_ascii=False)
        handle.write("\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--write", help="write the fixture here")
    args = parser.parse_args()
    fixture = document()
    if args.write:
        dump(fixture, args.write)
    held, not_run = fixture["held"], fixture["not_run"]
    checks = sum(len(row["checks"]) for row in held)
    print(f"{len(held)} cells held by {checks} checks, {sum(row['records'] for row in held)} of them recorded; "
          f"{len(not_run)} cells not run here; {len(fixture['matched']['lives']['scenarios'])} matched lives")
    for row in fixture["matched"]["economics"]:
        quantity = next(iter(row["quantity"].items()))
        print(f"  {row['life']}: {quantity[1]} {quantity[0].lower()}, {row['notional_usd']} USD, "
              f"net {row['net']['amount']} {row['net']['asset']}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
