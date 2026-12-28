# Adding an exchange

An exchange joins QuantForge as one adapter module behind the `ports`
connector traits, one registry entry, and a set of fixtures it passes the
conformance suite with. Nothing outside `src/exchange/` changes: the engines
and the CLI reach every exchange through the traits, and `--exchange` lists
whatever the registry holds.

The contract the adapter meets is written down once, in the module docs of
[`src/exchange/conformance/`](../src/exchange/conformance/mod.rs), and
checked by the suite. Where the exchange behaves differently, the adapter
normalizes it to the contract; the engines are never taught an exchange's
quirks.

## 1. Name the exchange

An exchange is a `Venue` in `src/model/market.rs`, and each product it
sells is a product line in `ExchangeId`: the venue with a category, `spot`,
`linear` or `inverse`. The venue's `as_str` is the name operators select it
by, and each line's `as_str` is the storage name its candles and runs are
kept under, such as `binance_spot`. Neither changes once released.

Bybit's lines already exist as names reserved for a release after 0.3
(scope change SC-3 in the
[parity matrix](parity/README.md#keeping-the-matrix)), with no adapter
behind them. A new venue adds a `Venue` variant and its lines to the one
table in `ExchangeId::parts`; the compiler then lists every exhaustive match
that needs them, the registry's among them, and `Venue::supported`, which
decides whether the release trades on the venue: a venue it refuses has no
automation profile saved or armed on it.

## 2. Write the adapter

Create `src/exchange/<name>/`, mirroring `src/exchange/binance/`: a client
for the transport and signing, the wire DTOs and their conversion, and the
connector implementations. One type, or several, implements:

- `ExchangeConnector`: the `ExchangeId`, the capabilities, and whether the
  endpoint trades real funds (`is_production`, which the order checks and
  the live CLI's `(PRODUCTION)` marker rely on);
- `MarketDataConnector`: klines, symbol rules, and the exchange clock;
  where the exchange reports them and declares `top_of_book`, a market's
  best bid and best ask with what each offers (`top_of_book`), which the
  partial-fill check prices its buy by; and, where the exchange pushes
  candles and declares `streams.klines`, a `KlineStream` of one market's
  candles as they close (`stream_klines`), which `data sync --transport ws`
  follows;
- `TradingConnector`: market orders, cancels, lookups, and open orders,
  and, where the exchange has them and declares them, limit orders with
  each time in force it takes (`submit_limit_order`) and a cancel-replace
  in one request (`cancel_replace_order`); the defaults refuse both as an
  invalid request, so an exchange without them declares neither;
- `AccountConnector`: balances and the account's trades; and, where the
  exchange pushes an account's orders and balances and declares
  `streams.user_data`, a `UserDataStream` of them (`stream_user_data`),
  which a live run follows in the place of its polls. The default refuses
  it as an invalid request.

The contract asks a few things most exchanges need help with:

- candles ascending by open time, both window bounds inclusive, and a window
  that opens before the exchange's first bar answered with its oldest bars,
  whatever order and paging the exchange uses;
- `close_time_ms` as the bar's last millisecond, `open + step - 1`, even for
  a bar still forming;
- every decimal parsed from the exchange's text, never through a float;
- a market order answered as filled, with its executed quantity, quote
  amount, fills and their trade ids, both order ids, and the transaction
  time; fetch the fills after placing the order if the exchange does not
  return them;
- an order found by the client's ID as by the exchange's own, whatever has
  become of it since, and one the exchange does not know reported as
  `UnknownOrder` and as nothing else; and every order open on a market
  listed, whoever placed it, with the client's ID it was placed under. A
  live run goes by these as it starts: what they say it takes for what
  happened to an order whose record it lacks
  ([reconciliation.md](reconciliation.md));
- every trading rule mapped onto its `SymbolRules` field: the quantity step,
  minimum and maximum, the market-order ones where the exchange sets them
  apart, the minimum notional, and the price tick, minimum and maximum, with
  "no limit" reported as absent, never as zero. `fetch_symbol_rules` reads
  them from the exchange on every call: `connect` keeps what it reads for a
  while (`RulesCache`), and `SymbolRules` fits every order's amounts to them,
  so the adapter neither caches nor rounds;
- a cancel-replace answered half by half, as a `CancelReplaceOutcome`: the
  cancel and the new order each done, refused or never tried, as the
  exchange reported it, and a new order never placed where its cancel
  failed. An answer that carries both halves is that outcome even where
  the exchange sends it as an error, as Binance does with a 400 or a 409;
- an account's stream that says how things stand, not how they changed:
  each report of an order whole, with the trade that moved it beside it and
  its fee, and each balance as it is after the change; where the exchange
  sends a difference alone, the adapter names the asset
  (`UserDataEvent::Moved`), and the run asks for its balances again. The
  stream names its end where the exchange ends it in the ordinary way
  (`StreamEnd`), fails otherwise, and never takes itself up again: the run
  opens the next one, and reads back what it missed. No error of it, and no
  event, shows the API key or a signature.

Declare the capabilities as one full struct literal, and pin it in a test as
`declared_capabilities_are_pinned` does in `src/exchange/binance/venue.rs`,
so that a capability added later makes the adapter decide its value. Callers
branch on capabilities, never on the `ExchangeId`.

Map every error the exchange documents onto an `ExchangeErrorKind`, in a
table test like the one in `src/exchange/binance/errors.rs`. The kinds that
matter most to a caller are `Unavailable`, a request the exchange refused
before processing it and so safe to resend, and `OutcomeUnknown`, a request
that may have taken effect, so an order is looked up before it is sent
again. Where the exchange's documentation leaves doubt — a server error,
say, whatever its code says — report `OutcomeUnknown`. So too for an order
or a cancel that no answer came back to, a timeout or a connection lost
once it was sent: only one whose connection was never made is a `Transport`
failure. A cancel that names its order by the client's ID alone goes once,
even where the exchange proves it unprocessed: by the time it went again,
that ID could name a later order.

## 3. Register it

In the adapter's `mod.rs`, declare its `REGISTRATION`: its production base
URL and its connector factory. Operators select it with `--exchange` by its
venue's name. In `src/exchange/registry.rs`, turn the line's `None` arm in
`adapter()` into `Adapter::Spot` of the adapter's `REGISTRATION`, and add the
line to `EXCHANGES`. The registry's tests check that the two agree, and that
the lines `--exchange` lists are Spot lines of distinct venues.

A venue's two futures lines register together, since a venue may count their
requests as one: the adapter declares a `FUTURES_REGISTRATION`, with the
endpoints of both lines in each environment and the factory that builds them
on one quota; the registry holds it as `Adapter::Futures`, and lists both
lines in `FUTURES`. They are never built from a base URL. A caller names the
venue, the environment and the category (`exchange::lookup_line` finds a line
by the venue's name and its category), and a `FuturesGateway` connects them,
as [automation-policy.md](automation-policy.md#the-way-to-an-account)
describes. For tests a server on this machine stands in for the venue, over
`http`: the lines reach it through no proxy, which would read what they sign.
An environment the venue does not have is refused by the adapter,
never replaced by another. Write each host out whole, and hold the endpoints,
the limits and the error codes to a transcription of the venue's
documentation with the day it was read, as
`src/exchange/binance/futures/tests.rs` does.

`tests/exchange_boundary.rs` keeps every other module from naming an
adapter. Give the new exchange the same scan Binance has, so that nothing
outside its module names it either.

## 4. Provide fixtures

Add the exchange's profile to `tests/conformance/profiles.rs`: its testnet
URL, the market the checks trade (liquid on the testnet), the market the
partial-fill check trades instead (one whose best ask the testnet account
can buy whole, which a liquid market's seldom is), the query
parameters that change on every request, the headers that carry credentials
or must be forwarded, the response headers a recording keeps, such as the
pause a rate limit asks for, and the response fields that identify the
account. The
match there is exhaustive, so the harness does not compile without it.

Record the fixtures from a live testnet run, with that testnet's keys:

```bash
CONFORMANCE_MODE=record CONFORMANCE_EXCHANGE=<name> \
  QF_API_KEY=... QF_API_SECRET=... \
  cargo test --locked --test conformance live:: -- --nocapture
```

Record mode writes the fixture of every check that passes live and then
replays exactly as it ran. A check that fails, or depends on anything but
the exchange's responses, writes nothing. `CONFORMANCE_CHECK=<id>` re-records
a single check.

The checks that run against fixtures only (`errors.clock_skew`,
`errors.rate_limited`, `errors.rate_limit_backoff`, `errors.unavailable`,
`errors.outcome_unknown`, `errors.malformed_response`) script faults no
testnet produces on demand. Write their fixtures by hand, from the error
responses the exchange documents, with `"source": "authored"` and a `note`
saying where the responses come from; the Binance ones in
`tests/conformance/fixtures/binance/` are the template. A hand-written
request names only its method and path, and a response can carry
`headers`, such as `retry-after`. A transcript holds every request the
adapter sends, in order: each one it sends again, and each reading of its
clock, such as Binance's before its first signed request.

Before committing, make sure no fixture holds the keys, then refresh the
matrix and review both diffs:

```bash
UPDATE_SNAPSHOTS=1 cargo test --test conformance
```

The fixtures tests then hold the adapter to the contract on every pull
request, and the controls test proves each check can still fail against it.

## 5. Run it live every day

Add the exchange to the matrix in `.github/workflows/conformance.yml`, with
its own GitHub environment, `testnet-<name>`, holding the testnet keys as
`TESTNET_API_KEY` and `TESTNET_API_SECRET`. Each job sees only its own
environment's secrets, and the job never runs on pull requests.

Finally, add `CHANGELOG.md` entries for the new exchange and its name on
`--exchange`, and list its files in `docs/architecture.md`.
