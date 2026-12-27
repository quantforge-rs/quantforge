#!/usr/bin/env python3
"""An independent model of how Binance's requests are signed: Spot's REST
requests, as they stand since 2026-01-15, its futures' REST requests, and
Spot's WebSocket API's calls.

It writes the shared cases the Rust signer is held to:

    python3 -I spikes/binance-signing/signing_cases.py --write tests/fixtures/binance_signing_cases.json

The model shares no code with the Rust one. It knows the signing sequence of
Binance's "SIGNED Endpoint security" section and of the Spot API changelog's
entry of 2025-12-17, effective 2026-01-15 07:00 UTC: the parameters are
written `name=value` and joined with `&`, in the order they are sent, with
`recvWindow` and then `timestamp` last; each name and value is
percent-encoded before the signature is computed, as RFC 3986 encodes a
component (the unreserved `A-Z a-z 0-9 - . _ ~` left as they are, every other
byte of the UTF-8 text written `%XX` in uppercase hex, a space `%20`); the
signature is the hex HMAC-SHA-256 of that encoded string under the secret;
and the request sends that string, then `&signature=` and the signature.

Two cases are Binance's own worked examples, and the model checks itself
against their documented signatures before it writes anything. The rest
hold the encoder to what the examples leave open: spaces, reserved
characters, the unreserved ones, a literal `%`, text of every UTF-8 length,
the testnet's own Unicode symbol, and the order the parameters are given in.

The futures' two APIs, USDⓈ-M and COIN-M, state the same signature over the
query string and say nothing of an encoding, so their cases follow the same
sequence: what is signed is what is sent. USDⓈ-M's worked example is a case,
checked as Spot's are. COIN-M's are not: README.md says why.

A WebSocket API call is signed otherwise, as the "SIGNED request example
(HMAC)" of the WebSocket API's page has it: every parameter but `signature`,
sorted by name, written `name=value` with the value's own text and joined
with `&`; the signature is the hex HMAC-SHA-256 of that string's UTF-8 bytes,
which nothing percent-encodes. Its two worked examples are cases as well,
checked the same way.

Standard library only. Run it with `python3 -I`, from the repository root.
"""

import argparse
import hashlib
import hmac
import json
import sys
import urllib.parse

FIXTURE_FORMAT = 1

# The signing key of Binance's worked examples, published in its Spot API
# documentation; not a key of any account.
DOCUMENTED_SIGNER = "NhqPtmdSJYdKjVHjA7PZj4Mge3R5YNiP1e3UZjInClVN65XAbvqqM6A7H5fATj0j"
# The model's own signing key: plain text, so that no secret scanner takes a
# fixture for a credential.
MODEL_SIGNER = "quantforge-signing-model"

# The order of Binance's worked examples, before recvWindow and timestamp.
DOCUMENTED_ORDER = [
    ("side", "BUY"),
    ("type", "LIMIT"),
    ("timeInForce", "GTC"),
    ("quantity", "1"),
    ("price", "0.1"),
]
DOCUMENTED_RECV_WINDOW_MS = 5000
DOCUMENTED_TIMESTAMP_MS = 1499827319559

# Binance's documented signatures for its examples, which the model must
# reproduce before it writes a case.
DOCUMENTED = {
    "binance_documented_ascii": "c8db56825ae71d6d79447849e617115f4a920fa2acdcab2b053c4b2838bd6b71",
    "binance_documented_unicode": "e1353ec6b14d888f1164ae9af8228a3dbd508bc82eb867db8ab6046442f33ef3",
    "binance_documented_linear": "3c661234138461fcc7a7d8746c6558c9842d4e10870d2ecbedf7777cad694af9",
}

SOURCE_DOCS = (
    "Binance Spot API docs, General REST API Information, SIGNED Endpoint Examples "
    "for POST /api/v3/order, HMAC; read 2026-12-14"
)

# The account's public half in the WebSocket API's worked examples, published
# beside the signing key above; not a key of any account.
DOCUMENTED_CALLER = "vmPUZE6mv9SD5VNHk4HlWFsOr6aKE2zvsw0MuIgwCIPy6utIco14y7Ju91duEh8A"
MODEL_CALLER = "quantforge-signing-caller"

# The parameters of the WebSocket API's worked examples, in the order its
# requests carry them.
DOCUMENTED_CALLS = {
    "binance_documented_call_ascii": [
        ("symbol", "BTCUSDT"),
        ("side", "SELL"),
        ("type", "LIMIT"),
        ("timeInForce", "GTC"),
        ("quantity", "0.01000000"),
        ("price", "52000.00"),
        ("recvWindow", "100"),
        ("timestamp", "1645423376532"),
        ("apiKey", DOCUMENTED_CALLER),
    ],
    "binance_documented_call_unicode": [
        ("symbol", "１２３４５６"),
        ("side", "BUY"),
        ("type", "LIMIT"),
        ("timeInForce", "GTC"),
        ("quantity", "1.00000000"),
        ("price", "0.10000000"),
        ("recvWindow", "5000"),
        ("timestamp", "1645423376532"),
        ("apiKey", DOCUMENTED_CALLER),
    ],
}
DOCUMENTED_CALL_SIGNATURES = {
    "binance_documented_call_ascii": "aa1b5712c094bc4e57c05a1a5c1fd8d88dcd628338ea863fec7b88e59fe2db24",
    "binance_documented_call_unicode": "b33892ae8e687c939f4468c6268ddd4c40ac1af18ad19a064864c47bae0752cd",
}

SOURCE_CALL_DOCS = (
    "Binance Spot API docs, Public WebSocket API for Binance, SIGNED request example "
    "(HMAC); read 2026-12-21"
)
SOURCE_MODEL = "this model, from the signing sequence above"

# The signing key of the futures' worked examples, published in their General
# Info pages; not a key of any account.
DOCUMENTED_FUTURES_SIGNER = "2b5eb11e18796d12d88f13dc27dbbd02c2cc51ff7059765ed9821957d82bb4d9"
SOURCE_FUTURES_DOCS = (
    "Binance USDⓈ-M futures docs, General Info, SIGNED Endpoint Examples for "
    "POST /fapi/v1/order, as a query string; read 2026-12-27"
)


def encode(text):
    """`text` percent-encoded as an RFC 3986 component: Python's `quote`
    with nothing marked safe leaves exactly the unreserved characters."""
    return urllib.parse.quote(text, safe="", encoding="utf-8", errors="strict")


def payload(params, recv_window_ms, timestamp_ms):
    """The string a request signs and sends, before its signature."""
    pairs = list(params) + [("recvWindow", str(recv_window_ms)), ("timestamp", str(timestamp_ms))]
    return "&".join(encode(name) + "=" + encode(value) for name, value in pairs)


def signature(signer, signed):
    return hmac.new(signer.encode("utf-8"), signed.encode("ascii"), hashlib.sha256).hexdigest()


def call_case(name, what, source, signer, params):
    """A WebSocket API call with `params`, all of its parameters but the
    signature, as the request carries them."""
    signed = "&".join(key + "=" + value for key, value in sorted(params))
    digest = hmac.new(signer.encode("utf-8"), signed.encode("utf-8"), hashlib.sha256)
    return {
        "name": name,
        "what": what,
        "source": source,
        "signer": signer,
        "params": [[key, value] for key, value in params],
        "payload": signed,
        "signature": digest.hexdigest(),
    }


def case(name, what, source, signer, params, recv_window_ms, timestamp_ms):
    signed = payload(params, recv_window_ms, timestamp_ms)
    return {
        "name": name,
        "what": what,
        "source": source,
        "signer": signer,
        "params": [[key, value] for key, value in params],
        "recv_window_ms": recv_window_ms,
        "timestamp_ms": timestamp_ms,
        "payload": signed,
        "signature": signature(signer, signed),
    }


def cases():
    documented = [
        case(
            "binance_documented_ascii",
            "Binance's worked example, whose every value is ASCII and needs no encoding",
            SOURCE_DOCS,
            DOCUMENTED_SIGNER,
            [("symbol", "LTCBTC")] + DOCUMENTED_ORDER,
            DOCUMENTED_RECV_WINDOW_MS,
            DOCUMENTED_TIMESTAMP_MS,
        ),
        case(
            "binance_documented_unicode",
            "Binance's worked example for a symbol of fullwidth digits, U+FF11 to U+FF16: "
            "its UTF-8 bytes in uppercase hex",
            SOURCE_DOCS,
            DOCUMENTED_SIGNER,
            [("symbol", "１２３４５６")] + DOCUMENTED_ORDER,
            DOCUMENTED_RECV_WINDOW_MS,
            DOCUMENTED_TIMESTAMP_MS,
        ),
        case(
            "binance_documented_linear",
            "Binance's worked example of a USDⓈ-M order",
            SOURCE_FUTURES_DOCS,
            DOCUMENTED_FUTURES_SIGNER,
            [
                ("symbol", "BTCUSDT"),
                ("side", "BUY"),
                ("type", "LIMIT"),
                ("quantity", "1"),
                ("price", "9000"),
                ("timeInForce", "GTC"),
            ],
            DOCUMENTED_RECV_WINDOW_MS,
            1591702613943,
        ),
    ]
    for found in documented:
        expected = DOCUMENTED[found["name"]]
        if found["signature"] != expected:
            sys.exit(
                f"{found['name']}: the model signs {found['signature']}, but Binance documents "
                f"{expected}; the model is wrong, so no case was written"
            )

    modelled = [
        case(
            "testnet_unicode_symbol",
            "the Unicode symbol the Spot testnet lists for such tests (changelog, 2025-12-18): "
            "Chinese characters and ASCII digits",
            SOURCE_MODEL,
            MODEL_SIGNER,
            [("symbol", "这是测试币456")],
            5000,
            1765000000000,
        ),
        case(
            "space",
            "a space is %20, never +, so the value reads back the same however + is decoded",
            SOURCE_MODEL,
            MODEL_SIGNER,
            [("symbol", "BTCUSDT"), ("newClientOrderId", "qf entry 1")],
            5000,
            1765000000001,
        ),
        case(
            "reserved",
            "every reserved character of RFC 3986, the delimiters of a query among them, is "
            "encoded inside a value",
            SOURCE_MODEL,
            MODEL_SIGNER,
            [("symbol", "BTCUSDT"), ("newClientOrderId", ":/?#[]@!$&'()*+,;=")],
            5000,
            1765000000002,
        ),
        case(
            "unreserved",
            "the unreserved characters stay as they are, ~ among them",
            SOURCE_MODEL,
            MODEL_SIGNER,
            [("symbol", "BTCUSDT"), ("newClientOrderId", "AZaz09-._~")],
            5000,
            1765000000003,
        ),
        case(
            "percent",
            "a literal % is encoded as %25, so text that looks encoded is never decoded",
            SOURCE_MODEL,
            MODEL_SIGNER,
            [("symbol", "BTCUSDT"), ("newClientOrderId", "%41%20")],
            5000,
            1765000000004,
        ),
        case(
            "utf8_lengths",
            "text of two, three and four UTF-8 bytes a character",
            SOURCE_MODEL,
            MODEL_SIGNER,
            [("symbol", "BTCUSDT"), ("newClientOrderId", "é€\U0001f680")],
            5000,
            1765000000005,
        ),
        case(
            "order",
            "the parameters are written in the order they are given, never sorted",
            SOURCE_MODEL,
            MODEL_SIGNER,
            [("type", "MARKET"), ("symbol", "BTCUSDT"), ("side", "SELL"), ("quantity", "0.001")],
            5000,
            1765000000006,
        ),
        case(
            "unicode_name",
            "a name is encoded as a value is",
            SOURCE_MODEL,
            MODEL_SIGNER,
            [("sýmbol", "BTCUSDT")],
            5000,
            1765000000007,
        ),
        case(
            "linear_unicode_symbol",
            "a USDⓈ-M perpetual whose symbol is Chinese, listed on mainnet and on demo "
            "(universe-2026-10-22.json): signed over the bytes that are sent",
            SOURCE_MODEL,
            MODEL_SIGNER,
            [("symbol", "币安人生USDT"), ("side", "BUY"), ("type", "MARKET"), ("quantity", "10")],
            5000,
            1765000000011,
        ),
        case(
            "inverse_order",
            "a COIN-M order, whose symbol holds an underscore and whose quantity is in "
            "contracts",
            SOURCE_MODEL,
            MODEL_SIGNER,
            [
                ("symbol", "BTCUSD_PERP"),
                ("side", "SELL"),
                ("type", "MARKET"),
                ("quantity", "1"),
                ("reduceOnly", "true"),
                ("newClientOrderId", "qf-close-1"),
            ],
            5000,
            1765000000012,
        ),
    ]
    return documented + modelled


def calls():
    documented = [
        call_case(
            "binance_documented_call_ascii",
            "Binance's worked example, whose every value is ASCII",
            SOURCE_CALL_DOCS,
            DOCUMENTED_SIGNER,
            DOCUMENTED_CALLS["binance_documented_call_ascii"],
        ),
        call_case(
            "binance_documented_call_unicode",
            "Binance's worked example for a symbol of fullwidth digits, U+FF11 to U+FF16: "
            "its UTF-8 bytes as they are, not percent-encoded",
            SOURCE_CALL_DOCS,
            DOCUMENTED_SIGNER,
            DOCUMENTED_CALLS["binance_documented_call_unicode"],
        ),
    ]
    for found in documented:
        expected = DOCUMENTED_CALL_SIGNATURES[found["name"]]
        if found["signature"] != expected:
            sys.exit(
                f"{found['name']}: the model signs {found['signature']}, but Binance documents "
                f"{expected}; the model is wrong, so no case was written"
            )

    modelled = [
        call_case(
            "user_data_subscription",
            "the parameters of userDataStream.subscribe.signature, given out of order",
            SOURCE_MODEL,
            MODEL_SIGNER,
            [
                ("timestamp", "1765000000008"),
                ("recvWindow", "5000"),
                ("apiKey", MODEL_CALLER),
            ],
        ),
        call_case(
            "call_raw_text",
            "reserved characters, a space and a literal % are signed as they are",
            SOURCE_MODEL,
            MODEL_SIGNER,
            [
                ("apiKey", MODEL_CALLER),
                ("newClientOrderId", ":/?#[]@!$&'()*+,;= %41"),
                ("timestamp", "1765000000009"),
            ],
        ),
        call_case(
            "call_sorted_names",
            "names that share a beginning are sorted letter by letter, a capital first",
            SOURCE_MODEL,
            MODEL_SIGNER,
            [
                ("timestamp", "1765000000010"),
                ("timeInForce", "GTC"),
                ("side", "SELL"),
                ("sideEffect", "NONE"),
                ("sideB", "x"),
                ("apiKey", MODEL_CALLER),
            ],
        ),
    ]
    return documented + modelled


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--write", metavar="PATH", help="write the cases to PATH")
    arguments = parser.parse_args()
    document = {
        "format": FIXTURE_FORMAT,
        "written_by": "spikes/binance-signing/signing_cases.py",
        "note": (
            "Binance's signing sequence, Spot's since 2026-01-15 and its futures': each name "
            "and value percent-encoded as an RFC 3986 component, joined in order with "
            "recvWindow and timestamp last, and signed as that string; and, under calls, "
            "Spot's WebSocket API's: the parameters sorted by name, their own text joined and "
            "signed. "
            "Regenerate with the script, never from the Rust code."
        ),
        "cases": cases(),
        "calls": calls(),
    }
    text = json.dumps(document, indent=2, ensure_ascii=False) + "\n"
    if arguments.write:
        with open(arguments.write, "w", encoding="utf-8", newline="\n") as out:
            out.write(text)
    else:
        sys.stdout.write(text)


if __name__ == "__main__":
    main()
