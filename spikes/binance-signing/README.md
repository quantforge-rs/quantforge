# Binance signing cases

`signing_cases.py` is an independent model of how Binance Spot signs a REST
request and a WebSocket API call, and writes the shared cases the Rust
signer, `src/exchange/binance/signing.rs`, is held to. It uses the Python
standard library only and shares no code with the Rust one. Run it with
`python3 -I`, which ignores the environment and the current directory, from
the repository root:

```bash
python3 -I spikes/binance-signing/signing_cases.py --write tests/fixtures/binance_signing_cases.json
```

Regenerate the fixture with the script alone, never from the Rust code under
test. Nothing here is built, tested or shipped by the crate: `Cargo.toml`
excludes `spikes/` from the package.

## The sequence

Since 2026-01-15, Binance computes a signature over the payload as it is
percent-encoded, and refuses one computed over the raw values with -1022:

1. Each parameter is written `name=value`, in the order it is sent, and the
   pairs are joined with `&`; `recvWindow` and then `timestamp` come last.
2. Each name and value is percent-encoded as RFC 3986 encodes a component:
   the unreserved `A-Z a-z 0-9 - . _ ~` stay as they are, and every other
   byte of the UTF-8 text becomes `%XX` in uppercase hex, a space `%20`.
3. The signature is the hex HMAC-SHA-256 of that encoded string under the
   secret, and the request sends the string, then `&signature=` and the
   signature: encoded once, never encoded again.

A WebSocket API call carries its parameters as JSON, and is signed over
another string: every parameter but `signature`, sorted by name, written
`name=value` with the value's own text and joined with `&`. Nothing of it is
percent-encoded: the signature is over its UTF-8 bytes.

## The cases

Two cases of each kind are Binance's own worked examples, an ASCII order and
a Unicode symbol, and the script checks itself against their documented
signatures before it writes anything. The rest hold the signer to what the
examples leave open. For a REST request, under `cases`: spaces, reserved
characters, the unreserved ones, a literal `%`, text of every UTF-8 length,
the testnet's own Unicode symbol, and the order the parameters are given in.
For a call, under `calls`: the subscription to the user data stream, a value
of reserved characters, which stays as it is, and names that share a
beginning.

## Sources

Read on 2026-12-14:

- [Spot API changelog](https://developers.binance.com/en/docs/products/spot/CHANGELOG),
  page last updated 2026-12-03: the entry of 2025-12-17, effective
  2026-01-15 07:00 UTC, that percent-encodes the payload before it is
  signed; and the entry of 2025-12-18 that lists the testnet's Unicode
  symbol.
- [General REST API Information](https://developers.binance.com/docs/binance-spot-api-docs/rest-api/request-security),
  page last modified 2026-12-11: its "SIGNED Endpoint security" section and
  its "SIGNED Endpoint Examples for POST /api/v3/order" with HMAC, whose
  signing key is published there and is no account's.

Read on 2026-12-21:

- [Public WebSocket API for Binance](https://developers.binance.com/docs/binance-spot-api-docs/websocket-api/request-security),
  from the documentation's repository, its changelog last updated
  2026-12-03: "SIGNED request example (HMAC)", whose keys are published
  there and are no account's.
