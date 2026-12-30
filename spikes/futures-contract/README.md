# Futures contract evidence

The scripts here back the numbers in
[ADR 0002](../../docs/adr/0002-automation-architecture.md) and
[futures-venues.md](../../docs/futures-venues.md), and write what the Rust is
held to:

| Script | What it is | What it writes for the tests |
| --- | --- | --- |
| [`universe.py`](#universepy-the-product-universe) | which contracts rule 1 keeps | the parity matrix's dated list |
| [`endpoints.py`](#endpointspy-where-binances-futures-are-served) | where Binance's futures are served, their limits and what changed | `binance_futures_endpoints.json` |
| [`error_cases.py`](#error_casespy-what-binances-futures-refuse-with) | what each line's error codes and answers mean | `binance_futures_errors.json` |
| [`account_cases.py`](#account_casespy-what-a-futures-line-reads) | what each line answers a read with, and what the shared contract holds of it | `binance_futures_account_cases.json` |
| [`market_data_cases.py`](#market_data_casespy-a-futures-lines-candles) | what each line answers when asked for candles, over REST and on its streams, and what a sync stores of it | `binance_futures_market_data_cases.json` |
| [`order_cases.py`](#order_casespy-what-a-futures-line-sends) | what each line answers an order, a cancel and a lookup with, what the shared contract holds of it, and where an intent then stands | `binance_futures_order_cases.json` |
| [`stop_cases.py`](#stop_casespy-a-positions-stop) | what each line answers a stop placed, read, replaced or cancelled with, the orders Binance places itself, what the shared contract holds of each, and where a position's protection then stands | `binance_futures_stop_cases.json` |
| [`recovery_cases.py`](#recovery_casespy-an-accounts-stream-its-ledger-and-a-position-read-back) | what each line pushes on an account's stream and keeps of its income, what the shared contract holds of each, what a position cycle made, and a position that is read back after a restart | `binance_futures_recovery_cases.json` |
| [`conformance_cases.py`](#conformance_casespy-the-gates-plan-and-its-matched-lives) | which of the other scripts' cases are the evidence of each cell of the parity matrix, and one position's life on four contracts from the same economic inputs | `binance_futures_conformance_cases.json` |
| [`sizing.py`](#sizingpy-risk-sizing-and-accounting) | risk sizing and accounting | `sizing_cases.json` |
| [`policy_cases.py`](#policy_casespy-a-profiles-policy) | a profile's policy | `policy_cases.json` |
| [`signal_cases.py`](#signal_casespy-a-tradingview-alerts-payload) | a TradingView alert's payload | `signal_cases.json` |

All use the Python standard library only. Run them with `python3 -I`, which
ignores the environment and the current directory, from the repository root.

No script here is built, tested or shipped by the crate: `Cargo.toml`
excludes `spikes/` from the package.

QuantForge 0.3 trades on Binance only: scope change SC-3 in the
[parity matrix](../../docs/parity/README.md#keeping-the-matrix) moved Bybit
to a later release. The scripts keep Bybit's sources and cases, for rules
that are the same on every venue and for Bybit's return; none of them is
evidence for a 0.3 cell.

## `universe.py`: the product universe

```bash
python3 -I spikes/futures-contract/universe.py --out universe.json --list docs/parity/universe-v1-YYYY-MM-DD.json
```

It sends unauthenticated GET requests to the public instrument endpoints of:

- **Binance:** USDⓈ-M and COIN-M, on mainnet and on demo. Binance's futures
  testnet is the same backend as demo.
- **Bybit:** linear and inverse, on mainnet, testnet and demo.

Then it applies ADR 0002's rule: trading-status crypto perpetuals, USDT-settled
for linear and coin-settled for inverse. It reports, for each source:

- how many instruments it keeps, and how many it refuses, broken down by
  contract type, status and margin asset;
- the unit fields of a few reference instruments.

Bybit answers 403 to some regions.

- **`--out`** writes that summary.
  [`universe-2026-10-22.json`](universe-2026-10-22.json) is the run the docs
  quote.
- **`--list`** writes, for each source, the eligible symbols and the rule that
  selected them. ALG-756 froze one as
  [`universe-v1-2026-10-22.json`](../../docs/parity/universe-v1-2026-10-22.json)
  for the parity matrix.

The counts change as venues list and delist contracts. A later run is expected
to differ from the committed one; the rule is the contract, not the count.

## `endpoints.py`: where Binance's futures are served

```bash
python3 -I spikes/futures-contract/endpoints.py --write tests/fixtures/binance_futures_endpoints.json
python3 -I spikes/futures-contract/endpoints.py --probe spikes/futures-contract/endpoints-YYYY-MM-DD.json
```

Binance's documentation of its USDⓈ-M and COIN-M futures, transcribed on the
day `READ` names: every REST, stream and order API endpoint on mainnet and on
demo, the limits both lines share, the change log's entries an adapter has to
follow, and each page that was read with the day it says it was last
modified. `--write` checks the transcription against itself (each row whole,
no two rows sharing a URL that an account's requests or events go by, no
change after the day it was read) and writes it as the fixture. The Rust
adapter's tests hold its endpoints and limits to it, and
[futures-venues.md](../../docs/futures-venues.md#routes) as well.

`--probe` asks the hosts themselves, unsigned, without an API key and for
public data alone: whether the two lines count one request weight, how far
each clock is from this machine's, and so from the other line's, the limits
`exchangeInfo` states, and which streams each route and host serves. It
changes nothing in the fixture, and exits non-zero where a host contradicts
it, or where the two lines' clocks are more than half a second apart: the
adapter times both by one reading.
[`endpoints-2026-12-27.json`](endpoints-2026-12-27.json) is the run the docs
quote.

When Binance changes a page, read it again: correct the script, set `READ`,
write the fixture and probe again, and bring the adapter and the page to it in
the same change.

## `error_cases.py`: what Binance's futures refuse with

```bash
python3 -I spikes/futures-contract/error_cases.py --write tests/fixtures/binance_futures_errors.json
```

The error page of each line, transcribed code by code, 207 for USDⓈ-M and 155
for COIN-M, each with the kind it means to a caller; and the answers the
General Info pages describe by status and message, among them the 503 whose
outcome is unknown beside those that did nothing. The two pages give three
numbers different meanings, −4087, −4088 and −4202, so every code is held to
its own line's page. `src/exchange/binance/futures/errors.rs` is held to every
row.

## `account_cases.py`: what a futures line reads

```bash
python3 -I spikes/futures-contract/account_cases.py --write tests/fixtures/binance_futures_account_cases.json
python3 -I spikes/futures-contract/account_cases.py --record spikes/futures-contract/account-YYYY-MM-DD.json
```

An independent model of the reads of Binance's futures adapter
(`src/exchange/binance/futures/`), the contract of
[futures-venues.md](../../docs/futures-venues.md#what-a-line-reads). It
shares no code with the Rust. A case is one call of a port: the requests it
must send, in order, each on its own host, signed or not, with its query as
it is encoded; the answer Binance gives each; and what the call must come
to, in the shared model's stored form, digit for digit. The cases cover:

- each listing's reference contracts as Binance listed them, with what
  universe rule 1 says of each and which the model leaves out: the 100 USD
  and the 10 USD contract, mainnet's and the demo's rules for one symbol, a
  symbol outside ASCII, a TradFi perpetual, a dated and a delivering
  contract, and one with a tick of 0;
- prices and the index a USD pool is measured at, on mainnet and on demo;
- two accounts in two environments: wallets of several assets, a pool for
  each asset and the one USD pool of multi-assets mode, and the account's
  kind as the wallet API says it, portfolio margin among it;
- positions LONG and SHORT on both lines, isolated and cross, flat with and
  without a row, a liquidation price of 0, hedge-mode rows, and what COIN-M
  says in its account alone;
- an instrument's settings in either position mode, brackets in each line's
  unit, and fee rates;
- a leverage set and read back, each condition it is refused on, in the
  order they are asked, an answer that is lost or cannot be read, a reading
  back that fails, a change Binance says it did not make, which is sent
  once, and Binance's own refusal.

Where the answers come from:

- **Public requests** are answered as the hosts answered them. `--record`
  asks, unsigned and without an API key, for the four listings and one
  contract's prices, and keeps the reference contracts' rows whole with what
  the model makes of every row.
  [`account-2026-12-28.json`](account-2026-12-28.json) is the run the cases
  and the docs quote. It also asks each host for the paths a key is needed
  for, to learn from the refusal whether the host serves them at all, and
  exits non-zero where a host contradicts what the cases take for granted:
  that mainnet's wallet API says an account's kind, that the demo serves
  neither that path nor a portfolio-margin read, and that every path the
  adapter reads with a key is served on both lines of both systems. A
  refused key (-2014) is the evidence that a host serves a path and a 404
  that it has none; any other answer, a rate limit's or a server error's,
  settles neither, and fails the run as well.
- **Signed requests** follow the response examples of Binance's pages, read
  on the day `READ` names, since no key was used: the fields and their
  spellings are the pages', and the figures are made up to fit each other.
  Binance's own Python client, at the commit the fixture names, carries each
  example in its tests, and was where they were taken from.
- **Refusals** mean what [`error_cases.py`](#error_casespy-what-binances-futures-refuse-with)
  says the code means on that line, and a server error what it says that
  status and wording mean on both.

The script checks itself: every case's venue is asked for all it holds and
nothing else, no amount is a float, each time says after which answer it was
read, a liquidation price is on its side of the entry, the cases cover what
the story's acceptance list names, and the recording they rest on bears out
what they take of every route by that evidence alone. It exits non-zero
otherwise.

Change a case here, never in the fixture, and write the fixture again. When
Binance changes a page or a listing, read and record again: correct the
script, set `READ` and `RECORD`, and bring the adapter and the page to it in
the same change.

## `market_data_cases.py`: a futures line's candles

```bash
python3 -I spikes/futures-contract/market_data_cases.py --write tests/fixtures/binance_futures_market_data_cases.json
python3 -I spikes/futures-contract/market_data_cases.py --record spikes/futures-contract/market-data-YYYY-MM-DD.json
```

An independent model of the candles of Binance's futures lines
(`src/exchange/binance/futures/`, `src/exchange/futures/market.rs`) and of a
sync that stores them, the contract of
[futures-venues.md](../../docs/futures-venues.md#candles). It shares no code
with the Rust. A case is one call: the requests it must send, in order and
without a key, each with its query as it is encoded; the stream connections
it must open, each with the frames Binance pushes on it and whether it then
closes or breaks off; and what the call must come to, every decimal as its
text. The cases cover:

- what a listing says of a contract's candles: the asset of their prices,
  what their volume counts, the 100 USD and the 10 USD contract among it,
  and where a delisted contract's history ends; the other line's symbol,
  and a dated, a TradFi and a USDC-margined contract, each refused;
- one page: the recorded candles of each line's reference contracts, both
  ends of a window, an empty page, a limit above Binance's, weekly bars, a
  candle still forming, COIN-M's window of 200 days walked to a contract's
  first bar, and every page that is not what Binance says of one, out of
  order, with a bar twice, off the grid, outside the window, or with a
  number for an amount;
- a window walked a page at a time: each candle once, an overlapping
  window, a gap in the history, and a walk that ends at a delisting;
- one connection of a kline stream: the frames each line's stream sent,
  forming and closed candles, one that comes twice or late, a mark price's
  and an index's bars, another stream's events, a candle marked as the
  other line's, and a connection that breaks off;
- a sync into a store, over the pages and from the stream, on both lines:
  a window across a midnight beside Spot's candles of the same symbol,
  overlapping windows, a gap, the two inverse contracts, a delisted
  contract, a page out of order, a skipped candle filled from the pages, a
  connection that ends and one that breaks off, with what validation says
  of what was stored and how many windows it packed.

Where the answers come from:

- **The listings and the reference contracts' candles and frames** are the
  hosts' own. `--record` asks, unsigned and without an API key, for each
  line's listing and candles on mainnet and on the demo, how a window, a
  limit and a refusal are answered, the other line's symbol on each host,
  and a delisted contract's candles; it listens to each line's kline stream
  until a minute closes, to the other line's stream on the same route, to a
  stream nothing is called, and to a mark price for the field that marks
  its line; and it reads the pages again and again after a close, for how
  long they still serve another row than their last.
  [`market-data-2026-12-28.json`](market-data-2026-12-28.json) is the run
  the cases and the docs quote. It exits non-zero where a host contradicts
  what the cases take for granted: that each host answers for the other
  line's contract as that line's own does while each listing holds its own
  alone, that a window is inclusive and oldest first, that 1,500 candles
  come and 1,501 are refused, that a kline event states no line, that a
  delisted contract's later candles are flat, that the pages come to hold
  the candle the stream closed, and that they settle in less than half the
  time the adapter waits.
- **Every other candle** is made up to the shape the hosts gave: a gap, a
  delisting or a page out of order cannot be asked for.
- **Refusals** mean what [`error_cases.py`](#error_casespy-what-binances-futures-refuse-with)
  says the code means on that line.

The script checks itself: the cases cover what the story's acceptance list
names, on both lines and for every kind of call, no amount is a number, no
request goes to the other line's API, and the recording bears out what the
cases take for granted. It exits non-zero otherwise.

Change a case here, never in the fixture, and write the fixture again. When
Binance changes a page or a host answers otherwise, read and record again:
correct the script, set `READ` and `RECORD`, and bring the adapter and the
page to it in the same change.

## `order_cases.py`: what a futures line sends

```bash
python3 -I spikes/futures-contract/order_cases.py --write tests/fixtures/binance_futures_order_cases.json
```

An independent model of the orders of Binance's futures adapter
(`src/exchange/binance/futures/`), the contract of
[futures-venues.md](../../docs/futures-venues.md#what-a-line-sends), and of
an intent that the execution ledger carries on them. It shares no code with
the Rust. It writes two things:

- **Cases.** A case is one call of a port: the requests it must send, in
  order, signed, each with its query as it is encoded; the answer Binance
  gives each; and what the call must come to, in the shared model's stored
  form. They cover a market entry and a reduce-only close, LONG and SHORT,
  on both lines, in base asset and in whole contracts; an acknowledgement
  that still states the fields Binance removed; every answer that leaves an
  order's outcome open, and every refusal that is final; a close of more
  than is held, of nothing, and of the other side; what is refused before
  anything is sent; a cancel; an order read back in each of its statuses;
  the open orders; and the trades of a window.
- **Scenarios.** A scenario is one position's life, step by step, on a
  small exchange of the script's own, which holds a position in one-way
  mode and refuses what a reduce-only order may not do: an entry whose
  answer is lost, a partial fill followed by a cancel, a close sent twice, a
  close after its operator reduced the position by hand and one after it
  was closed whole, on both lines and both sides; and an order Binance does
  not know yet, one it ends unfilled, and one it ends partly filled. Each
  step states what is asked of the venue, what the call comes to, where each
  signal's intent then stands, which fills are recorded and what the account
  holds. `tests/execution/` sends them through a profile's own route and
  carries them through the ledger on SQLite and on PostgreSQL.

Where the answers come from: every one follows the response examples of
Binance's pages, read on the day `READ` names, with made-up figures, since
no key was used. Binance's own Python client, at the commit the fixture
names, carries each example in its tests, and was where they were taken
from. Refusals mean what
[`error_cases.py`](#error_casespy-what-binances-futures-refuse-with) says
the code means on that line, but for the one an order's placement reads
otherwise: a client ID that an open order already carries is no refusal of
the order sent, which is looked up.

The script checks itself: an entry is one request and never reduce-only, a
cancel is one request, a close is read before it is sent and is always
reduce-only, no more is sent than was asked, nothing but a placement places
and nothing but a cancel cancels, no amount is a float, every status both
pages list is read, the cases cover both lines and both sides, no
scenario's position is ever reversed and no entry is sent twice, and a
window of more trades than an answer holds is read whole whichever end of
it a full answer gives. It exits non-zero otherwise.

Change a case or a scenario here, never in the fixture, and write the
fixture again. When Binance changes a page, read it again: correct the
script, set `READ`, and bring the adapter and the page to it in the same
change.

## `stop_cases.py`: a position's stop

```bash
python3 -I spikes/futures-contract/stop_cases.py --write tests/fixtures/binance_futures_stop_cases.json
python3 -I spikes/futures-contract/stop_cases.py --record spikes/futures-contract/stops-YYYY-MM-DD.json
```

An independent model of the stops of Binance's futures adapter
(`src/exchange/binance/futures/`), the contract of
[futures-venues.md](../../docs/futures-venues.md#a-positions-stop), of the
orders Binance places itself to liquidate a position or to deleverage it,
and of a position whose protection is carried through the store on them. It
shares no code with the Rust. `--write` writes two things:

- **Cases.** A case is one call of a port: the requests it must send, in
  order, signed, each with its query as it is encoded; the answer Binance
  gives each; and what the call must come to, in the shared model's stored
  form. They cover a stop placed for a LONG and for a SHORT on both lines,
  one that closes the whole position and a bridge that closes a quantity; a
  placement whose price has crossed, one whose outcome stays open, and every
  refusal that is final; what is refused before anything is sent; the open
  stops, with the conditional orders that are none; a stop by its reference
  and by its client ID, in each of the seven statuses; a cancel that is
  sent, and each one that is not, because the stop is not QuantForge's or
  is a held position's last; a replacement that ends at each of its steps,
  with what it leaves in place; and the forced orders of a window.
- **Scenarios.** A scenario is one position's life with its stop, step by
  step, on a small exchange of the script's own, which holds a position in
  one-way mode and its conditional orders, triggers one as the mark price
  reaches it, and takes a position to liquidate or to deleverage it. Five
  run on both lines and both sides:
  a stop read back after a partial fill, one that triggers while QuantForge
  is away, an exit after the stop closed the position, a replacement
  through a bridge, and a liquidation. Eleven more run on a linear LONG and
  an inverse SHORT: a stop its operator cancels, and one moved; a stop
  Binance rejects as it triggers; a position changed by hand; a bridge
  sized before an addition; a deleveraging; a stop whose answer is lost; one
  the price has crossed; an exit that closes the position; a bridge left
  after the position closed; and a position closed by hand. Each step
  states what is asked of the venue, what the call comes to, what the store
  holds of each stop, the liquidation price Binance gave, where the
  position's protection then stands and, once it has closed, why.
  `tests/execution/` carries them through a profile's own route and the
  store on SQLite and on PostgreSQL.

`--record` asks each of the four hosts, without a key, for the paths the
cases use and for one that does not exist, and writes what each answered: a
refused key says a host serves the path, and a 404 that it has none.
[`stops-2026-12-29.json`](stops-2026-12-29.json) is the run the docs quote.
It exits non-zero where a host contradicts the transcription. Nothing it
sends is signed, and no stop was placed to write a case.

Where the answers come from: every one follows the response examples of
Binance's pages, read on the day `READ` names, with made-up figures, since
no key was used. Binance's own Python client, at the commit the fixture
names, carries each path, weight and example, and was where they were taken
from. A refusal means what
[`error_cases.py`](#error_casespy-what-binances-futures-refuse-with) says
its code means on that line, with two exceptions: a client ID that an open
algo order already carries leaves the stop's outcome open, and a stop that
would trigger at once is the price having crossed it. How a position's
protection may move is read from the
[parity matrix](../../docs/parity/matrix.toml).

The script checks itself: a stop goes to the algo order endpoint and to no
other, is a stop-market order on the mark price in one-way mode, and states
either that it closes the position or a quantity with reduce-only, never
both; no request cancels every stop of a symbol; a cancel names a stop or a
bridge of QuantForge's by its client ID, is the last request of its call,
and follows a read of the stop; a read places and cancels nothing; nothing
is placed or cancelled outside the protective lane; a replacement sends
nothing before the stop it replaces was read as waiting on the
replacement's own instrument; in it the old stop is cancelled only after
the bridge was read back with the position, the new stop is placed only
once the old one is gone, and the bridge is cancelled only after the new
stop was read back; a failed replacement says what it left; every status is
read, the cases cover both lines, both sides and both scopes, and no amount
is a float. Of
the scenarios: a position is called protected only on a stop read back
beside a read of the position, no cancel takes the last stop of a position
still held, its protection moves only as the matrix allows, no position is
reversed, a liquidation price is the one Binance gave and never a stop's
trigger, and every scenario ends where its name says. A window of more
forced orders than an answer holds is read whole whichever end of it a full
answer gives. It exits non-zero otherwise.

Change a case or a scenario here, never in the fixture, and write the
fixture again. When Binance changes a page, read it again: correct the
script, set `READ`, and bring the adapter and the page to it in the same
change.

## `recovery_cases.py`: an account's stream, its ledger and a position read back

```bash
python3 -I spikes/futures-contract/recovery_cases.py --write tests/fixtures/binance_futures_recovery_cases.json
python3 -I spikes/futures-contract/recovery_cases.py --record spikes/futures-contract/recovery-YYYY-MM-DD.json
```

An independent model of what Binance's futures adapter
(`src/exchange/binance/futures/`) reads of an account's stream and of its
income records, the contract of
[futures-venues.md](../../docs/futures-venues.md#an-accounts-stream-and-its-ledger),
of what a position cycle made (`CycleAccounting`), and of a position that
the ledger service reads back into the store (`ExecutionLedger::read_back`).
It shares no code with the Rust. `--write` writes four things:

- **Ledger cases.** One call of a port: the requests it must send, in
  order, signed, each with its query as it is encoded; the answer Binance
  gives each; and what the call must come to. They cover income on both
  lines, in another asset and of types the contract has no kind for, a
  symbol outside ASCII, a record listed twice and two that differ under one
  type and ID, records of another symbol, outside the window or that cannot
  be read, a window of eight days, an answer Binance did not give, and a
  window from the edge of what Binance keeps and from before it, for the
  ledger, the trades and the forced orders alike.
- **Event cases.** One frame of an account's stream, and the events it is:
  every event both lines' pages and schemas list, an order in each status
  and with each execution type, a trade that states all a fill has and one
  that does not, a liquidation's and a deleveraging's, each reason a wallet
  moved for, an algo order in each status, the events that are passed over,
  and each frame that cannot be read.
- **Accounting cases.** One cycle's fills and ledger entries, and what it
  made: the automation PRD's close to the digit, a stop-out, a position
  changed by hand, one sold through flat, one closed in the millisecond
  the next opened, a fee in another asset, a liquidation with Binance's
  clearance fee, a ledger read in the millisecond it settles and one read
  no further than the close, and each thing that keeps a figure from
  being known.
- **Scenarios.** One position's life, step by step, on a small exchange of
  the script's own, which holds a position in one-way mode, its orders and
  conditional orders, its trades and its income, lists an income record a
  while after what it is of, and pushes its events while a stream is
  connected. Funding across a restart and a stop that triggers while
  nothing runs go on both lines and both sides. On a linear LONG and an
  inverse SHORT: events that come twice and out of order, events that
  never came, a snapshot older than the trades, a position changed and
  closed by hand, a stop Binance refuses and one that triggers and trades
  nothing, a position added to ahead of its snapshot, a stop's report
  older than the store's own, a stop listed after it ended, a stop its
  operator moved, a liquidation and a deleveraging, readings cut short
  where Binance does not answer, and the protector's own close. Then a
  position sold through flat, one closed and opened again by hand, and
  one older than Binance keeps. Each step states what is asked of the
  venue, the frames its stream brings and the events they are, what each
  event asks for, what a reading comes to, what the store then holds, and
  whether entries may go. `tests/execution/` carries them through a
  profile's own route and the store on SQLite and on PostgreSQL.

`--record` asks each of the four hosts, without a key, for the paths of an
account's income and of its stream key, and for one that does not exist,
and opens each stream host's account route under a key nobody was given:
a refused key says a host serves the path, a 404 that it has none, and a
connection that opens and then brings nothing that a route takes any key.
[`recovery-2026-12-29.json`](recovery-2026-12-29.json) is the run the docs
quote. It exits non-zero where a host contradicts the transcription, a
stream host that does not take the connection among them.
Nothing it sends is signed, and no key was asked for to write a case.

Where the answers come from: every one follows the response examples of
Binance's pages and the event schemas of its own Python client, at the
commit the fixture names, read on the day `READ` names, with made-up
figures. COIN-M's page of user data streams lists no event of an algo
order; its schema catalog does, and the cases read it as USDⓈ-M's. A
listing row is the one
[`account-2026-12-28.json`](account-2026-12-28.json) recorded. How a
position's protection may move is read from the
[parity matrix](../../docs/parity/matrix.toml).

The script checks itself: no request names a `page`, and no window is
wider than a week; every event the pages list has a case; the PRD's close
comes to its figures to the digit, the same whether the ledger lists the
trades' own rows or not; a figure that is not known is none; a net is
gross less fees plus funding, and is given only where all three are known;
accounting is final only with no gap. Of the scenarios: nothing but reads
is sent, beside the request for an account's stream key; a reading that
fails writes nothing; nothing is ready while the stream is down, nor
before a reading that came after it was up; a cycle is closed exactly
where its protection is; each funding payment counts once across a
restart; a stop that triggered and traded nothing closes nothing, and
neither does a snapshot older than the trades; no protection is judged
where the snapshot and the trades differ in how much is held; a stop's
report older than the store's own changes nothing, the order the stop
became is still its stop's, and a stop listed as waiting after the store
recorded its end covers nothing; and **what a cycle made is what the
exchange's wallet gained**, to the digit, wherever nothing else moved it.
It exits non-zero otherwise.

Change a case or a scenario here, never in the fixture, and write the
fixture again. When Binance changes a page, read it again: correct the
script, set `READ`, and bring the adapter and the page to it in the same
change.

## `conformance_cases.py`: the gate's plan and its matched lives

```bash
python3 -I spikes/futures-contract/conformance_cases.py --write tests/fixtures/binance_futures_conformance_cases.json
```

What the futures conformance gate (`tests/futures_gate/`,
[futures-conformance.md](../../docs/futures-conformance.md)) holds
Binance's two lines to. It shares no code with the Rust, and the Rust
chooses none of what it is held to. `--write` writes two things:

- **The plan.** For every cell of the
  [parity matrix](../../docs/parity/cells.txt) whose evidence the matrix
  gives the gate's story, on the linear and the inverse family, the cases
  of the scripts above that show the cell's operation done: a read that
  came to an answer, an entry that filled, a stop read back as covering its
  position, a cycle whose accounting is final. A refusal, a fault and an
  unknown outcome are named beside them, run with them, and never counted
  as the evidence of an operation. It also says which cells a passing run
  is recorded for, what each of the others waits for, which cells the gate
  does not run and what holds them, the instruments, accounts and modes the
  adapter takes and refuses with the cases that show each, and, for every
  value the matrix says Binance does not give, the case that shows how it
  is represented and the case that reads the other source.
- **The matched lives.** One position on `BTCUSDT`, `SOLUSDT`,
  `BTCUSD_PERP` and `ETHUSD_PERP`, long and short, each sized from the same
  capital in USD at its entry price, the same risk, stop distance and
  leverage, filled two ticks worse than expected, held over one funding
  payment and closed after the same move. Each is written four ways, in
  the shapes of the scripts above so that their harnesses run it: a sizing
  case, the report of what its fill risked, a scenario of
  [`order_cases.py`](#order_casespy-what-a-futures-line-sends)'s shape for
  the ledger on both stores, with the fills the store must then hold, and
  an accounting case of
  [`recovery_cases.py`](#recovery_casespy-an-accounts-stream-its-ledger-and-a-position-read-back)'s.

Where its inputs come from: the cells from `docs/parity/cells.txt` and the
matrix, the other scripts' cases from their fixtures, which the plan names
by their hashes, and each contract's rules and brackets from the listing
[`sizing.py`](#sizingpy-risk-sizing-and-accounting) records. Every venue
answer of a matched life follows the shapes of `order_cases.py`'s, with
figures worked out here: no key was used.

The script checks itself. Of the plan: every cell of the story is planned
once; every promised operation has a case that shows it done on each
family, each side and each store its capability spans; no case is both
evidence and beside it; and both inverse contracts are carried through
each store on both sides. Of the matched lives: each entry is sized twice,
in exact fractions and again in decimals of sixty digits by other steps,
and the two agree; its risk is within the budget and one more step would
not be; the same inputs give each contract the exposure its own formula
makes of them, the two inverse contracts within one of the larger of each
other, in counts that differ; what was realized, valued at the closing
price, is the entry's worth times the move; and what a cycle made is what
its wallet gained. **It fails where an answer would also come of another
contract's face value, of the other family's formula, of a stop rounded
towards the entry or of a quantity rounded up**, for the quantity, the
realized amount and the fee alike: a case that a copied formula passes
tells nothing. It exits non-zero otherwise.

Change a rule or a life here, never in the fixture, and write the fixture
again. Write it again as well whenever one of the fixtures above changes:
the gate fails until the plan names them as they are.

## `sizing.py`: risk sizing and accounting

```bash
python3 -I spikes/futures-contract/sizing.py --write spikes/futures-contract/sizing-cases.json
python3 -I spikes/futures-contract/sizing.py --write tests/fixtures/sizing_cases.json
python3 -I spikes/futures-contract/sizing.py --doc docs/risk-sizing.md
```

It computes ADR 0002's sizing, refusal and accounting rules with `Decimal` at
60 digits, with every rounding mode explicit, and is the independent model
the Rust sizing is held to ([risk-sizing.md](../../docs/risk-sizing.md)). It
shares no code with the Rust. Each case hands sizing its inputs in the shared
model's stored form, what a venue's adapter makes of its instrument metadata,
its leverage tiers and an account, so the Rust reads the cases as they are.
The cases cover:

- linear and inverse, LONG and SHORT, on both venues: every cell of the
  parity matrix's `futures.sizing`, each sized and each refused;
- Binance's 100 USD and 10 USD contracts, and Bybit's 1 USD contracts;
- which stop an entry uses, and each stop rounded away from the entry;
- every limit met exactly and missed by one step: the minimum quantity and
  notional, the market-order maximum, the bracket's cap, the margin, the
  wallet and the drift limit;
- margin pools in the settlement asset and in USD, at the venue's index
  price;
- the submission guards, on linear and on inverse contracts;
- the order refusals are given in, and the order sizing looks for what it
  cannot trust: an input for something else, too old, missing, ambiguous or
  invalid;
- the risk an entry's fills took, beside the risk it was sized with;
- the PRD's p.9 and p.10 figures. Every p.9 figure but its risk line fits a
  150 USDT budget.

Each result is checked three ways:

- against the invariants the rules promise:
  - on the tick and the step;
  - within budget;
  - one more step would exceed the budget;
  - the stop on the protective side;
  - the position within its leverage bracket, and its margin within the pool;
- against the whole answer worked out again in exact rational arithmetic
  (`fractions`), with no arithmetic in common with the first computation: the
  two must agree on every refusal and every figure;
- for the stops, quantities and linear amounts, against values computed by
  hand.

The script exits non-zero if any check fails. Eighteen planted defects each
made it fail, among them a one-in-ten-million error in the inverse formula, a
stop rounded towards the entry, a fee allowance for one leg, a price exactly
at the stop not counted as crossed, a quantity rounded up, a USD pool left
unconverted, reservations ignored, an input at its freshness limit called
stale, the inputs looked at in another order, and a half rounded up instead
of to even.

It writes the same cases to two files. [`sizing-cases.json`](sizing-cases.json)
is the one ADR 0002 links;
[`tests/fixtures/sizing_cases.json`](../../tests/fixtures/sizing_cases.json) is
the one `tests/sizing/` replays, on the model and under a policy read back
from SQLite and PostgreSQL, since `spikes/` is not packaged with the crate. A
test holds the two to each other. Change a case here, never in a file, and
write both again; `--doc` then rewrites the lists of
[risk-sizing.md](../../docs/risk-sizing.md) that repeat the cases, which the
tests hold to the fixture as well. The file also holds the exact arithmetic a fraction helper
must answer, which the Rust helper's unit tests read.

The instrument rules in the cases are the 2026-10-22 values from `universe.py`.
The taker fees are illustrative. Bybit's leverage tiers are its public risk
limits on 2026-10-22. Binance serves its brackets per account, to signed
requests only, so the Binance tiers are illustrative too, and so are the names
of the indexes a USD pool is measured at, which each adapter records as it
reads them.

## `policy_cases.py`: a profile's policy

```bash
python3 -I spikes/futures-contract/policy_cases.py --write tests/fixtures/policy_cases.json
```

An independent model of an automation profile's policy, the contract of
[automation-policy.md](../../docs/automation-policy.md): the defaults and
what an asset inherits from them, each change with the revision it stamps,
the refusals, the snapshot an admitted entry carries and the stop it uses,
and what a venue's instrument list says about a policy. It shares no code
with the Rust model. Every case runs on each of the four futures product
lines, and two changes made from one revision are recorded in either order.

It writes [`tests/fixtures/policy_cases.json`](../../tests/fixtures/policy_cases.json),
which `tests/policy/` replays through the Rust model and through the policy
service on SQLite and PostgreSQL. Without `--write` it only runs the model
and prints the counts. Change a case here, never in the fixture, and write
the fixture again.

## `signal_cases.py`: a TradingView alert's payload

```bash
python3 -I spikes/futures-contract/signal_cases.py --write tests/fixtures/signal_cases.json
python3 -I spikes/futures-contract/signal_cases.py --doc docs/signal-payload.md
```

An independent model of the alert payload, the contract of
[signal-payload.md](../../docs/signal-payload.md). It shares no code with
the Rust. It knows:

- what a body must be to be a signal, and every problem with one that is
  not, each by its code and its member, in one order;
- a signal's ID, its canonical payload and its hash;
- what a signal resolves to for the profile its URL selects, on each of the
  four futures product lines: the profile and the assertions it is held to,
  an entry's age, the instrument its ticker names among what the venue
  lists, and the policy an entry is admitted under, from a small model of a
  profile's policy;
- which exit closes which entry's position, which delivery is a repeat and
  which a conflict, an entry against the side already held, and the
  receipts.

The cases cover valid and invalid payloads for Binance and Bybit, linear and
inverse, LONG and SHORT; an entry without a stop where the policy gives a
fallback and where it gives none; claims of another profile, exchange or
family; and the same signal ID under two profiles. Each resolution case
also records every rule its signal breaks, each asked on its own, so that a
signal that breaks two shows which is looked for first.

It also reads [`signal-schema.json`](../../docs/signal-schema.json) and runs
it against every case, with a validator of its own for the part of JSON
Schema that file uses: the schema must accept every signal, and each case
records what the schema alone says of it. The fixture holds the schema's
hash, so a test notices a schema the cases were not checked against.

The script exits non-zero if any check fails. It writes
[`tests/fixtures/signal_cases.json`](../../tests/fixtures/signal_cases.json),
which `tests/signals/` replays through the protocol, the model and the
signal service on SQLite and PostgreSQL, and `--doc` rewrites the templates
and the lists of the contract page that repeat the cases. Without either it
only runs the model and prints the counts. Change a case here, never in the
fixture, and write the fixture again. No placeholder was rendered by
TradingView itself: what its documentation leaves open is listed in
[futures-venues.md](../../docs/futures-venues.md#unverified-items).
