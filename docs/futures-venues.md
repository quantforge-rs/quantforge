# Futures venues

This page is the living reference behind
[ADR 0002](adr/0002-automation-architecture.md). It records what Binance
offers for the v0.3 futures families: which instruments qualify, where each
API lives, what changed recently, and what is still unverified. QuantForge
0.3 trades on Binance only; Bybit is reserved for a later release
([Bybit, after 0.3](#bybit-after-03)).

ADR 0002 holds the decisions and stays as accepted. This page holds facts that
change, so update it in the same change as the adapter story that finds a
difference.

Facts here come from Binance's current documentation and change log, and
from its public endpoints:
- the product universe and its units, accounts and modes, order identity,
  and stops were checked on 2026-10-22, with the endpoints probed by
  [`universe.py`](../spikes/futures-contract/universe.py);
- the [routes](#routes), the [limits](#limits) and the
  [changes](#changes-the-adapters-must-follow) were read again on 2026-12-27.
  [`endpoints.py`](../spikes/futures-contract/endpoints.py) transcribes them,
  with the date each page states, into
  [`binance_futures_endpoints.json`](../tests/fixtures/binance_futures_endpoints.json),
  to which a test holds the tables below and the adapter alike.
  [`endpoints-2026-12-27.json`](../spikes/futures-contract/endpoints-2026-12-27.json)
  is what every host answered the same day, to an unsigned probe;
- [what a line reads](#what-a-line-reads), with the account's kind, was read
  on 2026-12-28. [`account_cases.py`](../spikes/futures-contract/account_cases.py)
  transcribes each read's path, weight and answer, and models what the shared
  contract holds of it, into
  [`binance_futures_account_cases.json`](../tests/fixtures/binance_futures_account_cases.json),
  to which a test holds the adapter and the table of reads below.
  [`account-2026-12-28.json`](../spikes/futures-contract/account-2026-12-28.json)
  is what the public hosts answered that day: the four listings, a
  contract's prices, and whether each host serves the paths a key is needed
  for;
- [what a line sends](#what-a-line-sends), an order's placement, its
  cancel, its lookup and the account's trades, was read on 2026-12-28.
  [`order_cases.py`](../spikes/futures-contract/order_cases.py) transcribes
  each request's path and weight and what Binance answers it with, and
  models what the shared contract holds of the answer and where an intent
  then stands, into
  [`binance_futures_order_cases.json`](../tests/fixtures/binance_futures_order_cases.json),
  to which tests hold the adapter, the ledger on both stores, and the table
  of that section;
- [a position's stop](#a-positions-stop), its placement, its read-back, its
  replacement and its cancel, with the orders Binance places itself, was
  read on 2026-12-29.
  [`stop_cases.py`](../spikes/futures-contract/stop_cases.py) transcribes
  each request's path and weight and what Binance answers it with, and
  models what the shared contract holds of the answer and where a
  position's protection then stands, into
  [`binance_futures_stop_cases.json`](../tests/fixtures/binance_futures_stop_cases.json),
  to which tests hold the adapter, the store on both backends, and the
  table of that section.
  [`stops-2026-12-29.json`](../spikes/futures-contract/stops-2026-12-29.json)
  is what each host answered that day, without a key, at the paths of its
  algo orders and of its forced orders;
- [an account's stream and its ledger](#an-accounts-stream-and-its-ledger),
  the key a stream is opened by, the events it brings and the income
  records, were read on 2026-12-29.
  [`recovery_cases.py`](../spikes/futures-contract/recovery_cases.py)
  transcribes each request's path and weight and what Binance answers and
  pushes, and models what the shared contract holds of each, what a
  position cycle made and a position that is read back, into
  [`binance_futures_recovery_cases.json`](../tests/fixtures/binance_futures_recovery_cases.json),
  to which tests hold the adapter, the accounting, the ledger service on
  both stores, and the tables of that section.
  [`recovery-2026-12-29.json`](../spikes/futures-contract/recovery-2026-12-29.json)
  is what each host answered that day, without a key, at those paths, and
  what each stream host did with a connection under a key nobody was given;
- [a line's candles](#candles) were read on 2026-12-28.
  [`market_data_cases.py`](../spikes/futures-contract/market_data_cases.py)
  transcribes the paths, the weights and the limits of their pages, and
  models what a line's market data makes of each answer and what a sync
  stores of it, into
  [`binance_futures_market_data_cases.json`](../tests/fixtures/binance_futures_market_data_cases.json),
  to which tests hold the adapter, a sync on both stores, and the tables of
  that section.
  [`market-data-2026-12-28.json`](../spikes/futures-contract/market-data-2026-12-28.json)
  is what the public hosts and their streams answered that day.

None were checked with signed requests. What the demo's two lines said
without a key on 2026-12-29, asked through the gateway itself, is kept by
the conformance gate ([futures-conformance.md](futures-conformance.md#evidence)).

The [TradingView section](#tradingview-webhooks) was read again on 2026-11-12,
for the alert payload of [signal-payload.md](signal-payload.md), and on
2027-01-02, for [webhook admission](webhook-admission.md), when its
certificate's description and its resends were found to say more. Nothing in
it was tried against a live alert.

## Product universe

The rule is ADR 0002 §3, rule version 1. The universe is computed from venue
metadata each time, never from a fixed list.

| Venue | Family | Kept |
| --- | --- | --- |
| Binance | linear (USDⓈ-M) | `contractType` `PERPETUAL`, `marginAsset` `USDT`, `status` `TRADING` |
| Binance | inverse (COIN-M) | `contractType` `PERPETUAL`, `contractStatus` `TRADING` |

Counts from [`universe-2026-10-22.json`](../spikes/futures-contract/universe-2026-10-22.json):

| Venue | Family | Environment | Instruments | Kept | Refused |
| --- | --- | --- | --- | --- | --- |
| Binance | linear | mainnet | 931 | 524 | 407 |
| Binance | inverse | mainnet | 30 | 20 | 10 |
| Binance | linear | demo | 742 | 528 | 214 |
| Binance | inverse | demo | 51 | 20 | 31 |

Every family has trading perpetuals on mainnet and on demo, so no required
family is missing.

The parity matrix keeps a dated record of what rule 1 selected, symbol by
symbol: [parity/universe-v1-2026-10-22.json](parity/universe-v1-2026-10-22.json),
written by `universe.py --list` later the same day. Its counts differ slightly
from the table above because listings change.

On 2026-12-28 rule 1, as the adapter reads a listing, kept 517 of 983 and 20
of 30 on mainnet, and 528 of 746 and 20 of 56 on demo
([`account-2026-12-28.json`](../spikes/futures-contract/account-2026-12-28.json)).
Rule 1 goes by the contract type, the margin asset and the status alone, so it
keeps a perpetual on an index, such as `BTCDOMUSDT`, and the demo's
pre-market perpetuals.

**Symbols are Unicode text.** Binance lists USDⓈ-M perpetuals whose symbols are
not ASCII, such as `币安人生USDT`: five on mainnet and four on demo on
2026-10-22. Compare symbols by code point; never assume ASCII.

**What mainnet refuses:**
- **Binance USDⓈ-M:**
  - 225 TradFi perpetuals (`TRADIFI_PERPETUAL`: stocks, commodities, FX);
  - 134 perpetuals in `SETTLING`;
  - 38 USDC-margined, 2 USD1-margined, 2 U-margined and 1 BTC-margined
    perpetual;
  - 4 quarterlies;
  - 1 pending listing.
- **Binance COIN-M:** 10 quarterlies.

**What differs between environments:**
- **Listings differ.** Binance demo carries stale delivering quarterlies and
  weekly contracts.
- **Instrument rules differ too.** Binance BTCUSDT steps 0.001 on mainnet but
  0.0001 on demo, and the market-order maximums differ.
- **Read the rules from the environment that is being traded,** never from
  mainnet.

### Units

| Venue | Family | Quantity unit | Face value F | Source of F |
| --- | --- | --- | --- | --- |
| Binance | linear | base asset (BTCUSDT steps 0.001 BTC) | — | — |
| Binance | inverse | contracts | BTC 100 USD; every other coin 10 USD | `contractSize` in `exchangeInfo` |

Reference instruments on mainnet:

| Venue | Symbol | Tick | Step | Min qty | Market max | Min notional |
| --- | --- | --- | --- | --- | --- | --- |
| Binance | BTCUSDT | 0.10 | 0.001 | 0.001 | 120 | 50 USDT |
| Binance | SOLUSDT | 0.0100 | 0.01 | 0.01 | 80000 | 5 USDT |
| Binance | BTCUSD_PERP | 0.1 | 1 | 1 | 60000 | none |
| Binance | ETHUSD_PERP | 0.01 | 1 | 1 | 500000 | none |

On Binance, use `PRICE_FILTER` and `LOT_SIZE`/`MARKET_LOT_SIZE` for the grid,
never `pricePrecision` or `quantityPrecision`. Maximum quantities change, so
they must not be cached indefinitely.

**What a listing says of a contract,** as the adapter reads it:
- **Its kind** is `contractType`: `PERPETUAL`, `TRADIFI_PERPETUAL`, or a
  contract that delivers on its `deliveryDate`, by any other name. Beside the
  quarters, the demo lists `CURRENT_WEEK`, `NEXT_WEEK` and `CURRENT_QUARTER
  DELIVERING`.
- **Its status** is `status` on USDⓈ-M and `contractStatus` on COIN-M. Only
  `TRADING` trades; `PENDING_TRADING`, `PRE_SETTLE`, `SETTLING`, `DELIVERING`
  and `TRADING_HALT` were all listed that day.
- **A perpetual's `deliveryDate`** is the day it is delisted, and
  2100-12-25T08:00:00Z while none is scheduled. The demo dates two of its
  perpetuals later than that, `BTCUSDT` by two seconds and `FETUSDT` by an
  hour, so any date from there on is none.
- **Its settlement asset** is `marginAsset`, which is the quote asset of
  every USDⓈ-M contract listed and the base coin of every COIN-M one.
- **No leverage range** is listed: the brackets are an account's own.
- **One that cannot be read is left out,** with a warning, and the rest are
  listed: the demo lists `ELSAUSDT` with a tick of 0. A policy that names
  such a contract is told the venue does not list it.

## Routes

A profile's product line and environment name its hosts, and nothing else
does: neither a URL, a symbol nor an alert. `exchange::FuturesGateway` binds
each line to its column here, whole, for the one environment it is made for.

<!-- begin: endpoints -->
| | Binance USDⓈ-M | Binance COIN-M |
| --- | --- | --- |
| REST, mainnet | `https://fapi.binance.com/` | `https://dapi.binance.com/` |
| REST, demo | `https://demo-fapi.binance.com/` | `https://demo-dapi.binance.com/` |
| Public streams, mainnet | `wss://fstream.binance.com/public/` | `wss://dstream.binance.com/` |
| Public streams, demo | `wss://demo-fstream.binance.com/public/` | `wss://demo-dstream.binance.com/` |
| Market streams, mainnet | `wss://fstream.binance.com/market/` | `wss://dstream.binance.com/` |
| Market streams, demo | `wss://demo-fstream.binance.com/market/` | `wss://demo-dstream.binance.com/` |
| Private streams, mainnet | `wss://fstream.binance.com/private/` | `wss://dstream.binance.com/` |
| Private streams, demo | `wss://demo-fstream.binance.com/private/` | `wss://demo-dstream.binance.com/` |
| Order WebSocket API, mainnet | `wss://ws-fapi.binance.com/ws-fapi/v1` | `wss://ws-dapi.binance.com/ws-dapi/v1` |
| Order WebSocket API, demo | `wss://testnet.binancefuture.com/ws-fapi/v1` | `wss://testnet.binancefuture.com/ws-dapi/v1` |
<!-- end: endpoints -->

**Binance's futures testnet is its demo trading.** The `testnet.binancefuture.com`
and `demo-*` hosts return the same data and share one request-weight counter,
and their keys are created on demo.binance.com. QuantForge calls this
environment `demo`, and refuses `testnet` for Binance's futures.

**Signed requests go only to the hosts listed for the profile's environment.**
The Spot adapter's `binance.com` suffix check would call `demo-fapi.binance.com`
production, so the futures adapters do not use it. For tests,
`FuturesGateway::at_stand_in` puts a server on this machine in the place of a
test environment's hosts, never of mainnet's: at a loopback address alone, and
through no proxy, so that nothing signed leaves the machine.

**A USDⓈ-M stream has one route.** A stream's path follows its route, as
`ws/<stream>` or `stream?streams=<stream>/<stream>`:
- **public:** quotes and order books (`<symbol>@bookTicker`, `<symbol>@depth`);
- **market:** trades, mark prices, candles, tickers and liquidations;
- **private:** an account's own events, by listen key: `ws/<listenKey>`.

Asked of another route, a mainnet stream opens and then stays silent, and so
does a market stream asked of no route. The demo serves any stream on any
route, so a wrong one shows on mainnet only. COIN-M's documentation names no
route. Nor does any page name the URL its private stream is served at: the
table takes the host of its other streams for it (item 11).

**A host does not tell the lines apart.** Since the integration both stream
hosts of an environment serve both lines' public streams. Many of them say
which line a message is of, `st`: `1` for USDⓈ-M, `2` for COIN-M. An adapter
goes by the symbol it asked for and by that field, never by the host. Nor
does a REST host for [candles](#candles), whose rows and events say no line
at all: there a symbol is held to the line's own listing.

| Operation | Binance USDⓈ-M | Binance COIN-M |
| --- | --- | --- |
| Instruments | `GET /fapi/v1/exchangeInfo` | `GET /dapi/v1/exchangeInfo` |
| Position mode | `dualSidePosition` in `GET /fapi/v1/accountConfig`; changed, never by QuantForge, at `POST /fapi/v1/positionSide/dual` (shared with COIN-M) | `GET /dapi/v1/positionSide/dual`; `POST` there changes USDⓈ-M's too |
| Account and margin mode | `multiAssetsMargin` in `GET /fapi/v1/accountConfig`; per-symbol `marginType` in `GET /fapi/v1/symbolConfig` | `marginType` in `GET /dapi/v1/positionRisk` |
| Leverage | `POST /fapi/v1/leverage`, read back from `symbolConfig`; brackets `GET /fapi/v1/leverageBracket`, signed and per account, cap the notional in USDT (`notionalCap`) | `POST /dapi/v1/leverage`, read back from `positionRisk`; brackets `GET /dapi/v2/leverageBracket`, signed and per account, cap the quantity in the coin (`qtyCap`) |
| Market entry | `POST /fapi/v1/order` | `POST /dapi/v1/order` |
| Order query | `GET /fapi/v1/order` (by client id) | `GET /dapi/v1/order` |
| Native stop | `POST /fapi/v1/algoOrder`: `CONDITIONAL`, `STOP_MARKET`, `closePosition`, `workingType=MARK_PRICE`, `priceProtect` | `POST /dapi/v1/algoOrder`; stops never go to the ordinary order endpoint |
| Stop read-back | `GET /fapi/v1/algoOrder`, `GET /fapi/v1/openAlgoOrders` | `GET /dapi/v1/algoOrder`, `GET /dapi/v1/openAlgoOrders` |
| Positions and liquidation | `GET /fapi/v3/positionRisk`, with the leverage and margin type of `symbolConfig` | `GET /dapi/v1/positionRisk`, with the notional and cross margin of `GET /dapi/v1/account` |
| Balances | `GET /fapi/v3/balance` (`accountAlias`); the USD pool of multi-assets mode in `GET /fapi/v3/account` | `GET /dapi/v1/balance` (`accountAlias`) |
| Prices | `GET /fapi/v1/premiumIndex`, `GET /fapi/v1/ticker/bookTicker`; an asset's USD index in `GET /fapi/v1/assetIndex` | `GET /dapi/v1/premiumIndex`, by symbol and by pair; `GET /dapi/v1/ticker/bookTicker` |
| Fee rates | `GET /fapi/v1/commissionRate` | `GET /dapi/v1/commissionRate` |
| Account kind | `GET /sapi/v1/account/info` of the wallet API, on mainnet alone | the same |
| Fills, fees, PnL | `GET /fapi/v1/userTrades` (`realizedPnl`, `commission`); `GET /fapi/v1/income` (`REALIZED_PNL`, `COMMISSION`, `FUNDING_FEE`) | `GET /dapi/v1/userTrades`; `GET /dapi/v1/income` |
| Liquidation and deleveraging | `GET /fapi/v1/forceOrders` | `GET /dapi/v1/forceOrders` |
| Private events | by listen key (`POST`, `PUT /fapi/v1/listenKey`): `ORDER_TRADE_UPDATE`, `ACCOUNT_UPDATE`, `ACCOUNT_CONFIG_UPDATE`, `ALGO_UPDATE`, `MARGIN_CALL` | by listen key (`POST`, `PUT /dapi/v1/listenKey`): the same, and `CONDITIONAL_ORDER_TRIGGER_REJECT` |
| Account identity | `accountAlias`; spot `GET /api/v3/account` has `uid` | `accountAlias` |

## What a line reads

`exchange::FuturesGateway` gives a line's instruments and prices to anyone,
unsigned, and a profile's route the account behind its credentials. Each read
is the requests below, in one fixed order, and what the shared contract
(`model::futures`) holds of their answers. The weights are each line's own
pages', for one symbol where they depend on it:

<!-- begin: reads -->
| What is asked | USDⓈ-M | Weight | COIN-M | Weight |
| --- | --- | --- | --- | --- |
| The instruments | `GET /fapi/v1/exchangeInfo` | 1 | `GET /dapi/v1/exchangeInfo` | 1 |
| The mark and index prices | `GET /fapi/v1/premiumIndex` | 1 | `GET /dapi/v1/premiumIndex` | 10 |
| The best bid and ask | `GET /fapi/v1/ticker/bookTicker` | 2 | `GET /dapi/v1/ticker/bookTicker` | 2 |
| An asset's USD index | `GET /fapi/v1/assetIndex` | 1 | `GET /dapi/v1/premiumIndex` | 10 |
| The wallets, and whose they are | `GET /fapi/v3/balance` | 5 | `GET /dapi/v1/balance` | 1 |
| The positions | `GET /fapi/v3/positionRisk` | 5 | `GET /dapi/v1/positionRisk` | 1 |
| The whole account | `GET /fapi/v3/account` | 5 | `GET /dapi/v1/account` | 5 |
| The position mode | `GET /fapi/v1/accountConfig` | 5 | `GET /dapi/v1/positionSide/dual` | 30 |
| A symbol's margin type and leverage | `GET /fapi/v1/symbolConfig` | 5 | with its positions | — |
| The leverage brackets | `GET /fapi/v1/leverageBracket` | 1 | `GET /dapi/v2/leverageBracket` | 1 |
| The fee rates | `GET /fapi/v1/commissionRate` | 20 | `GET /dapi/v1/commissionRate` | 20 |
| A leverage, set | `POST /fapi/v1/leverage` | 1 | `POST /dapi/v1/leverage` | 1 |
| The open orders | `GET /fapi/v1/openOrders` | 1 | `GET /dapi/v1/openOrders` | 1 |
| The open conditional orders | `GET /fapi/v1/openAlgoOrders` | 1 | `GET /dapi/v1/openAlgoOrders` | 1 |
<!-- end: reads -->

Every path of the table that is read with a key is served on mainnet and on
demo, on both lines: asked without a key, each refuses the key and not the
path ([`account-2026-12-28.json`](../spikes/futures-contract/account-2026-12-28.json)).
The one that sets a leverage was not asked.

**No one endpoint says all of a thing, so fields are joined.** A field one
endpoint leaves out is looked for in another before it is called unreported:

| Read | USDⓈ-M asks | COIN-M asks |
| --- | --- | --- |
| Prices | the mark and index, then the book | the same |
| The account | the wallets, the position mode, and the whole account where it is in multi-assets mode | the wallets |
| One position | its row, then the symbol's margin type and leverage | the rows margined in its coin, then the whole account |
| Every open position | every row, and every symbol's margin type and leverage where one holds something | every row, and the whole account and the instruments where one holds something |
| An instrument's settings | the symbol's margin type and leverage, then the position mode | the rows margined in its coin, then the position mode |

On mainnet the account's kind is asked last, of the wallet API.

**Amounts are exact.** Binance writes an amount as a string, and it is kept
digit for digit, scale included. A leverage, a contract size and a bracket's
cap are whole JSON numbers, and are read as integers. A number with a
fraction where a string or a whole number belongs is an answer that cannot
be read: nothing is ever a float.

**Units and assets stay apart.** A USDⓈ-M quantity is base asset and a COIN-M
one a count of whole contracts, each worth the listing's `contractSize` in
USD: 100 for BTC and 10 for every other coin. Money is in the settlement
asset, the margin asset on USDⓈ-M and the coin on COIN-M, and the USD pool
of multi-assets mode is in USD. Nothing is converted or added across assets.

**A position:**
- **Its side** is the sign of `positionAmt` and its size the magnitude.
  `positionSide` stays in the adapter: `BOTH` is one-way mode, and a row of
  `LONG` or `SHORT` is a hedge-mode account's, of which no one-way position
  is made.
- **Its notional** is stated without a sign, since the side says which way.
  COIN-M's is `notionalValue`, which the page of `positionRisk` does not
  list: it is read there where it is given, and in the account's own list
  of positions otherwise.
- **Its margin** is `isolatedMargin` under isolated margin, and the
  position's initial margin under cross.
- **A flat one** is a symbol USDⓈ-M lists no row for, or a row with nothing
  held. It still has the leverage and the margin type the symbol is
  configured with.
- **Its stop** is no part of it: the protection port reads that.

**Times.** A snapshot is dated by the gateway's clock, as the first of its
answers comes. The mark and the index are dated by Binance, with the `time`
of their row, so that a mark price Binance has stopped computing grows old.
The book is dated by when it was read: its own `time` is when it last
changed, which on a quiet market is long ago though the quote stands.

**The leverage** is the one setting QuantForge changes (ADR 0002 §4), and
only once three things hold, each checked before Binance is asked:
- it is a whole number, no higher than the highest leverage of the brackets
  Binance gives this account for this symbol;
- the symbol is flat, with no ordinary and no conditional order open. The
  conditional orders are read first, then the orders, then the position:
  each can only become the next, so one that triggers or fills between two
  reads is met by the later one;
- the account behind the credentials is the profile's own, as for an order.

What Binance then holds is read back, and is the answer. A change whose own
answer is lost, or cannot be read, is settled by that reading, and never
sent again. Where the reading fails as well, the change may stand, so the
call fails as an unknown outcome, never with the kind of the failed reading,
which would say that nothing was done.

It goes at once or fails. It never waits for a rate limit to pass, and is
not sent again after a refusal that asks to be retried, since the checks
would be stale by then: it goes a second time only where Binance refused
its timestamp, with the clock read again. In the monitoring lane it is
refused before anything is asked: a read there may be an answer of a second
ago, so the checks could miss a position opened since, and the reading back
could be the answer the checks were given, from before the change.

**The checks and the change are separate requests.** Binance has no request
that sets a leverage only while a symbol is flat, and changes that of an
open position as readily. The checks hold against what QuantForge itself
sends, whose writers take turns by the position's lease (ADR 0002 §2), which
whoever sets a leverage holds: with no order placed since the first read,
the symbol is flat with no order open when the change goes. An order that
reaches the account from elsewhere after that read, by hand or from another
program, is not seen.

**The book ticker's weight header counts that read alone,** on both lines,
where every other answer counts the minute: USDⓈ-M's page says to ignore it
there. The budget keeps the highest count of a minute, so it changes
nothing.

## What a line sends

A profile's route sends its own profile's orders, and reads them back,
through three ports. `FuturesRoute::entry` sends a market entry, the one
order that opens exposure. `FuturesRoute::protection` sends a reduce-only
market close, cancels what is still open of an order QuantForge sent, and
holds the position's stop ([A position's stop](#a-positions-stop)).
`FuturesRoute::orders` reads an order back by its client ID, an
instrument's open orders, and the account's trades of an instrument. The
weights are each line's own pages':

<!-- begin: orders -->
| What is sent or asked | USDⓈ-M | Weight | COIN-M | Weight |
| --- | --- | --- | --- | --- |
| A market order, placed | `POST /fapi/v1/order` | 0, and one order | `POST /dapi/v1/order` | 0, and one order |
| An order, cancelled | `DELETE /fapi/v1/order` | 1 | `DELETE /dapi/v1/order` | 1 |
| An order, by its client ID | `GET /fapi/v1/order` | 1 | `GET /dapi/v1/order` | 1 |
| The account's trades | `GET /fapi/v1/userTrades` | 5 | `GET /dapi/v1/userTrades` | 5 |
<!-- end: orders -->

The open orders and the positions are in the table of
[reads](#what-a-line-reads). COIN-M's page of a new order names the minute's
order count alone, and its trades weighed 20 until the integration: both
lines now count an order in both windows ([Limits](#limits)), and the
[integration notice](#sources) gives the trades a weight of 5.

**One order of one-way mode.** An order is `symbol`, `side`,
`positionSide=BOTH`, `type=MARKET`, `quantity`, `newClientOrderId` and
`newOrderRespType=ACK`, in that order, and a close has `reduceOnly=true`
before its client ID. A LONG is entered with `BUY` and closed with `SELL`,
a SHORT the other way. The quantity goes digit for digit, scale included,
in the line's unit: base asset on USDⓈ-M, whole contracts on COIN-M. An
account in hedge mode takes no such order (−4061), so nothing opens on one.
Binance attaches no stop to an entry: an entry that asks for one is
refused, unsent.

**An answer is an acknowledgement.** `ACK` is asked for by name, so that
Binance answers as it takes the order and not once the order has ended
(item 14). Since the integration that answer, and a cancel's, carries no
`avgPrice` and no `cumQuote` or `cumBase`, and the quantities it still
states are those of the moment the order was taken. It is read for the
order's own name and nothing else: its symbol, its client ID and Binance's
ID. An answer that still states an average price of 0 beside a filled
quantity is the same acknowledgement, and never a fill at a price of zero.
What an order filled is read back: from the order, and from the account's
trades.

**An entry is one request, in the ordinary [lane](#limits).** Binance
holds the order to its rules, the account's margin and the leverage as it
arrives, and what it refuses is refused for good: nothing is sized again
and sent a second time. Before that, `EntryOrder::new` holds the quantity
to the market-order step, minimum and maximum of the listing its caller
holds, and sizing holds the notional, the bracket and the margin
([risk-sizing.md](risk-sizing.md)). The entry goes a second time only where
Binance refused its timestamp. In the protective lane it is refused,
unsent: an order of that lane is taken to open nothing, and is held back by
none of QuantForge's own limits.

**A close is held to what is still held, in the protective lane.** The
position is read first, and then:
- nothing is sent where it is flat, or held on the other side;
- no more than is still held is sent: a position its operator reduced by
  hand is closed for what is left of it, as Binance wrote that;
- what is sent is `reduceOnly=true`, which Binance holds to the position as
  the order arrives, where the position moved since it was read (−2022).
  Such an order opens and reverses nothing.

Where the position cannot be read, nothing is sent, and the failure says
that nothing executed, whatever kind the reading failed with. A close
Binance answers as not taken goes again, as any order of the protective
lane does: it can only reduce, whenever it arrives.

**A cancel** names the order by the client ID it was sent under, and is
sent once. Binance holds a client ID unique among open orders alone
([Order identity and retention](#order-identity-and-retention)), so by the
time a cancel went again that ID could name a later order: one Binance
answers as not taken, or refuses for its timestamp, fails with that
refusal, and whoever still wants the cancel asks anew. Its answer is an
acknowledgement too: how the order ended, and what it had filled, is read
back. An order that is no longer open is no order to cancel (−2011,
"Unknown order sent."): it ended, or was never placed.

**An outcome that is not known is told as that.** Three answers leave open
whether an order stands, and none of them is told as a refusal, which
would end the order's intent as rejected while the order may live:
- an answer that is lost, or that Binance's pages call an unknown execution
  status (a 503 "Unknown error", −1007, a 408);
- an answer of success that cannot be read, or that names another order;
- −4116, Binance's refusal of a client ID that an open order already
  carries: an order stands under the ID, so it is looked up. COIN-M's page
  lists no such code, and a code its page does not list is no refusal
  either (item 28).

Each fails as an unknown outcome, and the order is looked up by its client
ID before anything else is sent ([Unknown outcomes](#unknown-outcomes)).
QuantForge writes a client ID for one attempt and sends no other order
under it, so a lookup or a cancel meets the order it was written for. A
cancel does not rest on that alone, which is why it goes once.

**An order read back** states what was asked and what was filled, in the
line's unit, and Binance's own average price where something filled:
`avgPrice` is 0 until then, and a 0, or none at all, is no price. Its
status is one of the seven USDⓈ-M's page lists, of which COIN-M's lists
five; all seven are read on either line, since one back end serves both.
`EXPIRED_IN_MATCH`, an order that self-trade prevention ended, is expired.
Binance does not say who cancelled an order. A status neither page lists,
and one that says something filled beside a filled quantity of zero, is an
answer that cannot be read. `positionSide` stays in the adapter, as a
position's does: an order of one side is a hedge-mode account's, and is
refused. A lookup is answered for its caller alone, in whichever lane:
what is decided on it is decided on what Binance says now.

**The trades of a window are read whole.** Binance gives the trades of at
most seven days, and at most 1,000 of them, in one answer, and no page says
which it gives where a span holds more (item 29). So a window is read a
week at a time, and a span whose answer comes full is read again as two
halves: only an answer with room left is taken for all of its span,
whichever end of it Binance would have given. A millisecond that still
fills an answer cannot be read whole, and fails the call. The fills come
out oldest first, by time and then by Binance's number for the trade. Each
row is held to the symbol that was asked, since both lines' trades come
from either host (item 9), and to its span.

**A trade names its order by Binance's ID alone.** It carries no client
ID, so a fill is its order's by that ID, and does not say who placed the
order. The order does, by its client ID, which Binance writes itself where
it liquidates (`autoclose-…`) or deleverages (`adl_autoclose`) a position:
an order read back says so, and a trade is read as an account holder's.
Those orders are listed apart, and a liquidation's trades are told from
them ([the orders Binance places itself](#the-orders-binance-places-itself)).
A fee is in the
asset the row names, and the realized PnL in the row's `marginAsset`, which
must be the instrument's settlement asset. A window that starts more than
88 days back, short of the three months Binance keeps trades for, is
refused, unasked: what it was answered with could not be told from a whole
history ([Income](#income)).

**A route sends its own profile's orders.** Every client ID carries the
owner tag of the profile it was recorded for ([Order identity and
retention](#order-identity-and-retention)), and a route holds each order,
close and cancel to its profile's tag before the line is asked anything:
one recorded for another profile is refused, unsent.

## A position's stop

Every owned position has one stop, which Binance holds (ADR 0002 §7).
`FuturesRoute::protection` places it, reads it back, replaces it and
cancels it, and `FuturesRoute::orders` lists the orders Binance placed
itself. A stop is a conditional order of the algo order API on both lines,
and never an ordinary order: `POST /fapi/v1/order` refuses one (−4120), and
`POST /dapi/v1/order` is to. The weights are each line's own pages':

<!-- begin: stops -->
| What is sent or asked | USDⓈ-M | Weight | COIN-M | Weight |
| --- | --- | --- | --- | --- |
| A stop, placed | `POST /fapi/v1/algoOrder` | 0, and one order | `POST /dapi/v1/algoOrder` | 0, and one order |
| A stop, cancelled | `DELETE /fapi/v1/algoOrder` | 1 | `DELETE /dapi/v1/algoOrder` | 1 |
| A stop, by either of its names | `GET /fapi/v1/algoOrder` | 1 | `GET /dapi/v1/algoOrder` | 1 |
| The orders Binance placed itself | `GET /fapi/v1/forceOrders` | 20 | `GET /dapi/v1/forceOrders` | 20 |
<!-- end: stops -->

The open conditional orders, a stop's inventory, are in the table of
[reads](#what-a-line-reads). Every one of these paths is served on mainnet
and on demo, on both lines: asked without a key on 2026-12-29, each refused
the key and not the path
([`stops-2026-12-29.json`](../spikes/futures-contract/stops-2026-12-29.json)).
`DELETE …/algoOpenOrders`, which cancels every conditional order of a
symbol at once, is never sent: it would take the operator's stops as well.

**One kind of stop.** A stop is `algoType=CONDITIONAL`, `symbol`, `side`,
`positionSide=BOTH`, `type=STOP_MARKET`, `triggerPrice`,
`workingType=MARK_PRICE`, `priceProtect`, what it closes, `clientAlgoId` and
`newOrderRespType=ACK`, in that order. It is on the side that closes its
position: `SELL` under a LONG, and `BUY` over a SHORT. The trigger price
goes digit for digit, scale included. An account in hedge mode takes no
such stop (−4061).

**What it closes is one of two things, never both.** The position's stop is
`closePosition=true`: it closes whatever is held as it triggers, so it
covers a position its operator added to, and one a later fill of the entry
grew. It carries neither a quantity nor `reduceOnly`, each of which Binance
refuses beside `closePosition`. A bridge, which covers a position while its
stop is replaced, is `quantity` with `reduceOnly=true`, in the line's unit,
and no `closePosition`.

**The trigger is the mark price, and price protection is stated.** Binance's
own defaults are the last traded price (`CONTRACT_PRICE`) and no price
protection, and neither is relied on: both parameters are sent by name. A
stop of QuantForge's is on the mark price, which is what liquidates a
position, and one asked for on any other price is refused, unsent. ADR 0002
§7 sends `priceProtect=false`: with it set, Binance holds a trigger back
while the mark and the last price are further apart than the symbol's
`triggerProtect`, which the listing states, so a stop could wait through
the very move it is there for. A stop read back states both as Binance
holds them, an operator's included.

**An answer is an acknowledgement.** It is read for the stop's name alone:
its symbol, the client ID it was sent under and Binance's own number for
it. The status it states is not read. A position counts as protected only
once the stop is read back, waiting, with the trigger price, the basis and
the price protection that were asked for, and covering all that the
account holds then (`CoveredStop::ours`).

**A stop goes in the protective [lane](#limits)**, as a close does, and is
refused in any other, unsent: an order of any other lane is counted as one
that may open exposure. One Binance answers as not taken goes again, under
the same client ID: it can only close, whenever it arrives. An algo order
counts as one order in both windows, and weighs nothing by IP.

**A price that has crossed the trigger is final.** Binance refuses a stop
that would trigger as it is placed (−2021, "Order would immediately
trigger.", and −4142 in its other words for it). That is told as
`StopPlacement::PriceCrossed`, and not as an error: the position goes to its
protective close. Within a replacement it ends the sequence as a refusal
does, with the stops in place listed: the repair that follows places the
stop again, and is told so.

**An outcome that is not known is told as that**, as an order's is: an
answer that is lost or cannot be read, one that names another stop, and
−4116, Binance's refusal of a client ID that an open order already carries.
The stop is looked up by its client ID (`stop_sent_as`) before another is
placed. Any other refusal is a protection failure for its caller to answer
(ADR 0002 §8): the 200 conditional orders an account may hold across all
symbols (−4045) among them. Binance checks no margin before a stop
triggers, so placing one fails for none.

**What is a stop.** Of the conditional orders an account holds, a position's
stops are the stop-market orders that can only close: `STOP_MARKET` with
`closePosition` or with `reduceOnly`. A take-profit, a stop with a limit
price, a trailing stop and a stop-market that may open exposure protect no
position. None is listed as a stop, so none is ever taken for protection,
and none is QuantForge's to cancel. The inventory lists anyone's stops,
QuantForge's own and its operator's, and a client ID that is not
QuantForge's stays as Binance wrote it.

**A stop read back** states the side of the position it closes, its trigger
price, what triggers it (`MARK_PRICE` the mark, `CONTRACT_PRICE` the last
price; one that states neither reports none, and covers nothing), its price
protection, and what it closes. What a close-all states for a quantity is
not read. `positionSide` stays in the adapter: a stop of one side is a
hedge-mode account's, and is refused. Its status is one of the seven its
page lists, and any other word is an answer that cannot be read:

| Binance | In the shared contract | What it says |
| --- | --- | --- |
| `NEW` | active | The stop waits for its trigger |
| `TRIGGERING`, `TRIGGERED` | triggered | It met its trigger, and its order is on its way to the book or in it |
| `FINISHED` | finished | That order ended, filled or not: what it filled is read from the order and the account's trades |
| `CANCELED` | cancelled by the user | The account had it cancelled, by whichever interface: QuantForge's own cancels end so too |
| `EXPIRED` | expired | Binance's system ended it, as after its position closed |
| `REJECTED` | rejected | Binance refused it as it triggered: a protection failure |

`actualOrderId` is the order a triggered stop became, by which its trades
are found among the account's: it is empty until then. Which cancel was
QuantForge's own and which its operator's is the ledger's to say (ADR 0002
§10): a `CANCELED` that QuantForge did not ask for is the operator's
intent, and the stop is not put back.

**Which name a stop is asked by.** A query and a cancel take `algoId` or
`clientAlgoId`, and no symbol, and each line's page says that the number
"is self-increment for each specific symbol": whether it names one order
of an account is not said (item 31). So a stop QuantForge placed is asked
for by the client ID QuantForge wrote for it, which names one stop for
good, since a store records a client order ID once. Anyone else's is asked
for by Binance's number. Every answer is held to the symbol, the number and
the client ID, as far as the reference states them: one of another order is
an answer that cannot be read, never the stop.

**A replacement bridges.** An algo order that has not triggered cannot be
changed, and no page says whether Binance takes a second close-all stop
beside the first (item 2). So `replace_stop` is one fixed sequence of
seven steps, each taken once, in the protective lane alone. Nothing is
asked before the three are known to be one replacement: a close-all and a
bridge for a quantity, of one instrument and side, each under a client ID
other than the old stop's, and each a stop that can be placed at all, on
the mark price and saying its price protection. A new stop that could never
be placed would otherwise be found out only once the old one was cancelled.

1. the stop to be replaced is read. A cancel names its stop by a client ID
   alone, and its answer names no symbol, so only the stop read back says
   whose it is: it has to be one of the replacement's own instrument and
   side, and still wait. One that no longer waits is not replaced, and
   nothing is placed for it: one that has ended is not listed as left, and
   one that has triggered is, since the order it became still works;
2. the bridge is placed, for the quantity its caller read the position to
   hold;
3. the bridge is read back, and so is the position. The bridge has to be
   waiting, as it was asked for, and cover all that is held by then: a
   position that grew meanwhile is not covered;
4. the old stop is cancelled, only now;
5. the new stop is placed;
6. the new stop is read back with the position, as the bridge was;
7. the bridge is cancelled, only now.

A stop stands at every moment of the sequence, which is what "never bare"
means here. It is not one step at Binance, and each reading is of its own
moment: a position that grows after the bridge was read back is covered for
the bridge's quantity alone until the new stop, which closes all of it, is
in place.

A step that fails ends the sequence. Nothing more is sent, a cancel least
of all, and the failure lists the stops known to be in place. A reading
that fails, or cannot be read, says that nothing was done, whatever kind it
failed with. So a failure that is no rejection (`ExchangeError::rejection`)
is of a request that may have been carried out: a stop whose cancel has
such an outcome is listed, since it may stand, and one whose placement has
it is not, since no number names it. It is looked up by the client ID its
request carried. No step is taken again and none waits on another, so a
replacement is eleven requests where Binance answers each: the old stop
read, two placements, two cancels, and twice a stop read back with its
position, which is three reads. A placement or a read that Binance says it
did not carry out goes again as any other does, three times at most, and a
cancel is sent once.

**A cancel takes no protection from what remains** (ADR 0002 §8).
`cancel_stop` is of a stop QuantForge placed, by its client ID: a reference
that carries none, or anyone else's, is refused, unsent. It works in the
protective lane alone, as a placement does, since what it is decided on is
read from Binance each time, and a monitor's read may be the answer another
was given a moment before. The stop is read first, and one that is no
longer waiting is no stop to cancel. Then the position is read. Where it is
flat, or held on the other side, the stop protects nothing and is
cancelled. Where it is still held on the side the stop closes, the open
stops are read, and the stop is cancelled only while another of them,
anyone's, waits and covers all that is held. Another is one under another
number and under another client ID: a row that shares either with the stop
to be cancelled covers nothing, since the cancel names its stop by the
client ID alone. The only stop of a position stays. The checks and the
cancel are separate requests: Binance has none that makes them one, so a
stop that is cancelled between the two, by its operator or by another
cancel of QuantForge's own, is not seen: a caller takes one cancel of a
position's stops at a time. The cancel itself is sent once. A cancel that
finds no open stop fails as `unknown_order` whether the stop has ended or
Binance does not know it: the stop is taken for gone only once it is read
back as ended.

**Nothing here needs QuantForge to be running.** A stop is Binance's to
hold from the moment it is taken, and QuantForge cancels one only on a
position read to be gone, or beside another stop that covers it. A process
that stops, or loses its connection, leaves every stop where it is. What
happened meanwhile is read back: the position, the open stops, each stop
QuantForge placed by its client ID, the account's trades, and the orders
Binance placed itself.

### The orders Binance places itself

Where Binance liquidates a position, or deleverages it, it places the order
itself, under a client ID of its own: one that begins `autoclose-` for a
liquidation, and `adl_autoclose` for a deleveraging. `forced_orders` lists
those of an instrument within a window, oldest first, each read as an order
is, with its origin. Binance gives 100 of them in one answer at most, and
those of the last 90 days alone; a window is read a week at a time, and a
span whose answer comes full is read again as two halves, as a window of
trades is. An order listed there whose client ID says an account holder
placed it is an answer that cannot be read.

A trade names its order by Binance's ID and says nothing of who placed it,
so `fills` reads every trade as an account holder's. `FuturesFill::told_by`
tells a fill by its own order: given the forced orders of the same window,
a liquidation's and a deleveraging's trades take their origin and their
client ID from them.

### Why a position closed

A position that is read to be gone closed for one of the reasons a cycle
records, and the fill that took the last of it says which. Each is told by
Binance's ID for the fill's order:

- **the stop:** the order a stop of QuantForge's became, which the stop
  read back names once it has triggered;
- **an exit, or the protective close:** the order of a close QuantForge
  sent, which its acknowledgement named;
- **a liquidation or a deleveraging:** an order Binance placed itself;
- **by hand:** any other order.

So an exit that arrives after the stop closed the position sends nothing,
since nothing is held, and the stop's own trades say why the position
closed. A stop Binance refused as it triggered leaves the position held and
bare, which the stop read back as rejected and the position read as held
show together. A position its operator reduced or added to is covered by
the same close-all stop, and one its operator closed is told by an order
that is none of the above. The scenarios of
[`binance_futures_stop_cases.json`](../tests/fixtures/binance_futures_stop_cases.json)
go through each on both stores; what plays the protector in them does the
least one does, and the orchestration that acts on each is ALG-746's.
`ExecutionLedger::read_back` records the reason with the cycle it closes
([a position read back](#a-position-read-back)).

## An account's stream and its ledger

`FuturesRoute::events` follows the account's own events on a line, and
`FuturesRoute::orders` reads its ledger, Binance's income records. Neither
sends an order. The weights are each line's own pages':

<!-- begin: account-history -->
| What is sent or asked | USDⓈ-M | Weight | COIN-M | Weight |
| --- | --- | --- | --- | --- |
| The key of an account's stream | `POST /fapi/v1/listenKey` | 1 | `POST /dapi/v1/listenKey` | 1 |
| The key, kept for an hour more | `PUT /fapi/v1/listenKey` | 1 | `PUT /dapi/v1/listenKey` | 1 |
| An account's income | `GET /fapi/v1/income` | 30 | `GET /dapi/v1/income` | 20 |
<!-- end: account-history -->

Both pages of user data streams, and both of income, were read on
2026-12-29, with the event schemas of Binance's own client.
[`recovery_cases.py`](../spikes/futures-contract/recovery_cases.py)
transcribes each request's path and weight and what Binance answers and
pushes, and models what the shared contract holds of each, what a position
cycle made, and a position that is read back, into
[`binance_futures_recovery_cases.json`](../tests/fixtures/binance_futures_recovery_cases.json),
to which tests hold the adapter, the accounting, the ledger service on both
stores, and the tables of this section. Every one of these paths is served
on mainnet and on demo, on both lines: asked without a key that day, each
refused the key and not the path
([`recovery-2026-12-29.json`](../spikes/futures-contract/recovery-2026-12-29.json)).

### The key and the connection

**A key is the account's, and is never ended.** A request for it carries
the API key and no signature. Binance gives the key an account already has,
and holds it for 60 minutes from when it was asked for or last kept: it is
kept every 30, though frames keep coming meanwhile, and a renewal that
fails is tried again each minute.
`DELETE …/listenKey`, which ends it, is never sent: whoever else follows the
account holds the same key. A key Binance no longer holds, by its refusal
of a renewal (−1125) or by its `listenKeyExpired`, loses the connection,
and so does one that could not be kept before its hour ended. The key opens
the account's events to whoever holds it, so neither it nor the stream's
URL is ever logged.

**The stream is served at `ws/<listenKey>`** under the line's private
route: `/private/ws/<listenKey>` on USDⓈ-M's stream host, and
`/ws/<listenKey>` on COIN-M's, whose pages name no route. Each of the four
hosts took a connection there under a key nobody was given, and then
brought nothing: **a connection that opens proves no key**. So a stream is
never taken for alive on its connection alone. Binance pings a futures
connection every three minutes, and one on which nothing has come for
three of them is given up for lost, counted from when something last came
on it, whichever read was waiting then; `StreamHealth` says when the last
frame and the last event came, and until when the key is held. An event is
dated by when its frame came, though a later call reads it.

**A connection is rotated before Binance ends it.** Binance ends one at
the 24-hour mark, so one open half an hour less is closed and the next
opened at once. After a connection that could not be opened, or that did
not last a minute, the next waits: a second, then two, four, eight,
sixteen, and thirty from then on. One call makes one attempt.

**Every end is a loss, and the next connection a restoration.** Binance
numbers no event, and its pages order only the events of one type among
themselves, by their times. So nothing is taken up where a connection left
off: its caller is told `Lost` and then `Restored`, after a rotation too,
and reads the account back as after any other loss.

### What an event is read as

<!-- begin: account-events -->
| Event | Read as |
| --- | --- |
| `ORDER_TRADE_UPDATE` | an order as it stands and, before it, the fill that moved it |
| `ACCOUNT_UPDATE` | each wallet and each position the event names, as an update |
| `ACCOUNT_CONFIG_UPDATE` | a leverage, or the multi-assets mode, that changed |
| `ALGO_UPDATE` | a stop as it stands |
| `CONDITIONAL_ORDER_TRIGGER_REJECT` | a conditional order Binance refused as it triggered |
| `MARGIN_CALL` | the positions near liquidation |
| `listenKeyExpired` | the end of the key, which loses the connection |
| `TRADE_LITE` | passed over |
| `STRATEGY_UPDATE` | passed over |
| `GRID_UPDATE` | passed over |
<!-- end: account-events -->

An event of a name this build does not know is passed over as well. One
that cannot be read, a frame that is no event or a field that is not as
Binance documents it, fails the call and loses the connection: what it
said may have been a fill, and the account is read back after the next
connection opens.

**A fill is handed on only whole.** A trade of `ORDER_TRADE_UPDATE` is a
fill where the event states all a fill has: its trade ID, its quantity and
price, its commission with the asset, and what it realized. One that leaves
any of that out is read from the account's trades, and no fee or PnL of
zero is made up for it. A liquidation's and a deleveraging's order say so
by their client ID, as a query's do.

**A position in an event is an update.** USDⓈ-M's page has "only symbols
of changed positions", and COIN-M's "all symbols". Neither is taken for a
list of what the account holds, and a position stated with nothing held is
an update like any other: **what an event does not name has not been said
to change, and nothing an event says closes a position.** A funding payment
is a wallet's change, on the symbol the event names since 2026-08-07; the
payment itself is an entry of the ledger.

**A stop that triggered is not a position that closed.** An algo order's
event is read for the stop it is, and for the order it became once it
triggered:

<!-- begin: algo-statuses -->
| Binance's status | The stop is |
| --- | --- |
| `NEW` | active |
| `TRIGGERING` | triggered |
| `TRIGGERED` | triggered |
| `FINISHED` | finished |
| `CANCELED` | cancelled, by the account's user |
| `REJECTED` | rejected |
| `EXPIRED` | expired |
<!-- end: algo-statuses -->

`FINISHED` says the order a stop became was "filled or canceled in the
matching engine", so it says nothing of a fill either: what that order did
is the order's own events and trades to tell, and a position closes on its
fills alone ([below](#a-position-read-back)).

**COIN-M's events of an algo order.** Its page of user data streams lists
neither `ALGO_UPDATE` nor `CONDITIONAL_ORDER_TRIGGER_REJECT`, which its
change log announced for 2026-11-27 and its schema catalog holds; USDⓈ-M's
change log retired the latter on 2025-12-15, for the reason an algo order's
own event carries. Each is read the same on either line (item 38), and
neither is needed to know what a stop is: a stop is read back by its query
and from the open list.

**An event names its account on COIN-M alone.** `ORDER_TRADE_UPDATE`,
`ACCOUNT_UPDATE` and `MARGIN_CALL` carry the account's alias there, `i`,
which is held to the account the route was opened for: an event of another
account fails the call. A symbol is held to the line's own listing, read as
the connection opens and every fifteen minutes; an event of a symbol the
listing lacks is passed over, and the listing read once more. An event of
one position side is a hedge-mode account's, and cannot be read.

### An event prompts, a query records

Nothing an event says is written to the store. Streams have no order
across each other or against a query, an event can come twice or late, and
one that never came leaves no trace. So an event says only what is to be
read back (`automation::prompt_of`): the position of the instrument it
names; every position of the account, where the stream came up or funding
was paid on no symbol it names; or the account itself, where its modes
changed. An event that comes again asks for the same read again, which
finds nothing new.

`automation::Readiness` holds a position's entries back while the stream is
down, until the position was read back after the stream came up and after
the last event that asked for it, and while that reading found the account
and the store out of step. A reading that an event overtook is no reading
of what the event told of.

### Income

**A window is read by its times alone.** `GET …/income` takes a symbol, a
start and an end, both included, and a limit of 1,000. It has had no `page`
since 2026-10-16, on either line. No page says which records an answer
gives where a span holds more than its limit, nor in which order they come
(item 39): a window is read a week at a time, and a span whose answer comes
full is read again as two halves, as a window of trades is. The records
come out oldest first.

**A record is known by its type and its transaction ID, both.** Binance
says a `tranId` "is unique in the same incomeType for a user", so one
number can name a commission and a funding payment. An entry is told from
another by its product line, its kind and its ID together, and each kind is
one of Binance's types alone:

<!-- begin: income-kinds -->
| Binance's type | The entry's kind |
| --- | --- |
| `FUNDING_FEE` | funding |
| `COMMISSION` | a fee |
| `REALIZED_PNL` | realized PnL |
| `TRANSFER` | a transfer |
| any other | its own name, as Binance writes it |
<!-- end: income-kinds -->

A record Binance lists twice is one entry, and two that differ under one
type and ID are an answer that cannot be read. USDⓈ-M writes a transaction
ID as a number and COIN-M as text; either is kept as text. An amount is a
signed cash flow in the asset its row names, digit for digit: what the
account was paid is positive, and what it paid negative. A commission and a
trade's realized PnL name their trade, by which they are the same money as
that trade's row among the account's trades.

**History is read while Binance still has it.** Binance keeps an account's
trades and its USDⓈ-M income for three months. A window that starts more
than 88 days back is refused, unasked, on `fills`, `forced_orders` and
`ledger` alike: an answer for days Binance no longer keeps could not be
told from a whole one. What was read in time is in the store for good
(`execution_ledger_entries`, `execution_fills`).

### A position read back

`ExecutionLedger::read_back` reads one position of a profile back, and
records what Binance holds of it in one write. It sends and cancels
nothing. It asks, in this order: the position; the ordinary orders open on
the symbol; **apart from them, the open algo orders**, since no ordinary
order is a stop and a stop is in no list of ordinary orders; and, of an
open cycle, each stop of the cycle's that is not among the open ones, by
the client ID it was recorded under, the account's trades, the orders
Binance placed itself and the income, each since five minutes before the
cycle's first fill. A read that fails anywhere writes nothing.

**A cycle moves only where the snapshot and the trades agree.** The
cycle's fills are the store's and those read that it lacks, from its first
until the position is back at nothing. Where they bring it to nothing and
the account holds what they leave, the cycle closes, by the fill that took
the last of it:

<!-- begin: close-reasons -->
| The fill that took the last of it is of | The cycle closed as |
| --- | --- |
| a close a signal asked for | `exit_signal` |
| a close no signal asked for, the protector's own | `protective` |
| the order a stop of the store's became | `stop_loss` |
| an order Binance placed to liquidate | `liquidation` |
| an order Binance placed to deleverage | `adl` |
| any other order | `manual` |
<!-- end: close-reasons -->

Where the snapshot and the trades differ, one of them is the older: the
cycle stays as it is, the difference is named (`position_mismatch`), and
its entries stay held back until a reading finds them in step. So a
snapshot from before a close closes nothing, trades not listed yet close
nothing, and a position that reads flat a moment after its entry is not
taken for gone (item 40). A fill of an order the store did not record that
is not the cycle's last is a change by hand, which the cycle keeps
(`manual_increase`, `manual_reduction`). A position sold through to the
other side closes its cycle by that fill, whose fee is the fill's whole,
and what the account then holds is no cycle's (`unowned_position`).

**A cycle's protection is the stops read back with it.** A position the
snapshot and the trades agree is held, and how much of it, is protected by
the store's own stop where that is waiting as it was recorded, else by any
other that covers all of it. Where none does, a cycle that was called
protected is called so no longer: whether its stop is placed again is the
protector's to decide, on how the stop ended, which its record now says
(ALG-746). Where the two differ in how much is held, nothing is judged: a
stop for a quantity covers one of the two sizes and not the other, so the
cycle's protection stays as it was recorded, a stop that ended meanwhile
has its record say so, and the next reading that finds them in step
judges it.

**A stop's report is taken by its time.** One that is older than what the
store holds of the stop replaces nothing, and says nothing of which order
the stop became: Binance may answer for a stop as it was a moment ago, in a
lookup and in the list of the open ones alike, and the fill of the order it
became is still its stop's. A stop such a list shows waiting covers
nothing either: the store holds a later word of it, and a cycle is not
called protected again on the older one. The order a stop became, while it
works, is the cycle's own, and not an order nobody of the store's placed.

**An executor's orders stay its own.** A position with an intent whose
attempt is not settled is not read back, and nothing is asked: its fills
are recorded as the intent is settled, by `resume` after a restart.

**It is read through what answers for now.** Reconciling an account is the
protective lane's ([Limits](#limits)). A read of the monitoring lane may be
an answer another was given up to a second before, which a pass would take
for a snapshot of now.

### What a cycle made

A cycle's realized PnL is derived from the fills and the ledger entries
the store holds for it (`CycleAccounting::derive`), in the instrument's
settlement asset: net is gross − fees + funding.

- **Gross and fees are the fills' own**, from the account's trades. What
  the income records say again of a trade of the cycle, its `COMMISSION`
  and its `REALIZED_PNL`, is held against the trade and never added to it:
  **the same money counts once.**
- **Funding is the income's**, each `FUNDING_FEE` between the cycle's
  first fill and its last.
- **Whatever else Binance booked against the symbol** until a minute after
  the close, a liquidation's `INSURANCE_CLEAR` among it, counts with the
  fees, so that net is what the wallet gained. A transfer is no
  position's, and money in another asset, a commission taken in BNB, is
  listed apart and is no part of net.

A figure that is not known is none, never nothing, and a cycle's
accounting is final only with no gap:

<!-- begin: accounting-gaps -->
| Gap | What is missing |
| --- | --- |
| `no_fills` | the cycle has no fill |
| `does_not_open` | its first fill does not open a position of its side |
| `history_expired` | Binance no longer keeps the days the cycle began in |
| `open` | the position has not been read to be gone |
| `fills_unbalanced` | the position is gone, and the fills do not bring it to nothing |
| `pnl_unreported` | a fill states no realized PnL, and the income has no record of it |
| `fill_missing` | the income books a trade, made while the cycle was open, that is none of its fills: no later than its last fill, as trades are ordered by their time and then their number |
| `mismatch` | the income and a trade state different money for one trade |
| `ledger_unread` | the income was not read whole from the cycle's first fill to a minute after its last, or to the reading itself where that was sooner |
| `ledger_unsettled` | the income was read no later than a minute after the close |
<!-- end: accounting-gaps -->

No page says how long after a trade or a funding time its income record is
written (item 41): a minute is relied on, and a closed cycle's income is
read again (`ExecutionLedger::account`) until a reading later than that
finds no gap. A cycle held for longer than Binance keeps its history, and
never read while its first days could still be, stays provisional with
`history_expired`, and no figure stands in for what was lost.

The scenarios of
[`binance_futures_recovery_cases.json`](../tests/fixtures/binance_futures_recovery_cases.json)
go through each of these on both stores: funding across a restart, a stop
that triggers while nothing runs, events that come twice and out of order,
events that never came, a snapshot older than the trades, a position
changed and closed by hand, a stop Binance refuses and one that triggers
and trades nothing, a position added to ahead of its snapshot, a stop's
report older than the store's own, a stop listed after it ended, a stop
its operator moved, a liquidation and a deleveraging, readings cut short
where Binance does not answer, the protector's own close, a position sold
through flat, one closed and opened again by hand, and one older than
Binance keeps. Each is carried through the monitor that runs the stream,
the readings and the readiness together
([futures-monitor.md](futures-monitor.md)).

## Candles

`exchange::FuturesGateway::market_data` gives a line's candles to anyone,
unsigned: the pages of a contract's klines and its kline stream, behind the
port data sync reads Spot's candles by (`ports::MarketDataConnector`). They
are read in the `Monitoring` [lane](#limits), and a caller chooses no
other: a history is read by the thousand pages, and the room kept for
reconciling an account, repairing a stop and closing a position is never a
backfill's to take. The line's clock, read through the same port, is a
monitor's read as well, and waits with the pages once half of the weight is
used: only the reading a signed request is timed by waits for no weight. So
`data sync --category linear` and `--category inverse` store a futures
line's candles as they store Spot's, on SQLite and on PostgreSQL, and the
server and the Python reader serve them under the same key: product line,
symbol and interval.

<!-- begin: candles -->
| What is asked | USDⓈ-M | COIN-M |
| --- | --- | --- |
| The candles of a contract's trades | `GET /fapi/v1/klines` | `GET /dapi/v1/klines` |
| The line's clock | `GET /fapi/v1/time` | `GET /dapi/v1/time` |
| The contract's listing | `GET /fapi/v1/exchangeInfo` | `GET /dapi/v1/exchangeInfo` |
<!-- end: candles -->

A page weighs by how many candles it asks for, the same on both lines, and
at most 1,500 come: a request for more is refused (−1130), so a limit is
capped before it is sent.

<!-- begin: kline weights -->
| Candles asked for | Weight |
| --- | --- |
| 1 to 99 | 1 |
| 100 to 499 | 2 |
| 500 to 1000 | 5 |
| 1001 to 1500 | 10 |
<!-- end: kline weights -->

**A line answers for its own contracts alone.** Since the integration
either line's REST host answers a klines request for a symbol of the other
line, and either stream host brings its kline stream: both pages say their
symbol "accepts both UM and CM symbols", and on 2026-12-28 `dapi` served
`BTCUSDT`'s candles and `fapi` `BTCUSD_PERP`'s, row for row what the
symbol's own host served, on mainnet and on demo. Each `exchangeInfo` still
lists its own line alone. So the listing says whose a symbol is:
- a symbol is looked up in the line's own listing before a candle is asked
  for or a stream opened, and one the line does not list is refused as an
  unknown symbol, whatever its host would have answered;
- nothing is taken from how a symbol is spelt. `BTCUSDT` is a Spot market
  and a USDⓈ-M contract: two series, `binance_spot` and `binance_linear`,
  which a store, a segment and a job keep apart. A sync whose source is of
  another product line than its market key is refused before it asks, so
  that neither is ever written under the other's;
- a kline row and a kline event name no line. The `st` of
  [Routes](#routes) marks trades, quotes and mark prices, and is on no
  kline stream; an event that carries one all the same is held to its
  line's, and one marked as the other line's is refused;
- a contract Binance has taken off its listing is refused, though its hosts
  still serve its candles, as they did `SRMUSDT`'s that day: nothing says
  which line they are of.

**Which contracts.** Universe rule 1 by a contract's kind and settlement
asset: a crypto perpetual, settled in USDT on USDⓈ-M. A dated or a TradFi
contract, and a USDⓈ-M one margined in another asset, are refused. Its
status is not asked: a perpetual that stopped trading keeps the history it
had.

**Where a contract's history ends.** Binance goes on serving candles of a
delisted perpetual, flat at its settlement price and without a trade:
`OMGUSDT`, delisted on 2025-01-31, had one for every day since. So no
candle that opens at or after a contract's delisting, its `deliveryDate`,
is asked for or stored, whatever the listing says of its status: a
delisting is announced ahead, while the contract trades, and on 2026-12-28
none of the 1,433 perpetuals the four listings held traded past the date
its listing stated. A listing is kept for fifteen minutes and then read
again, by a page and by a stream's next candle alike, so a delisting
announced and carried out within that time, with no word ahead, is learnt
of only then.

**What a candle is measured in.** A row is an array of twelve, and an event
names the same figures by letters:

| | Spot | USDⓈ-M | COIN-M |
| --- | --- | --- | --- |
| Prices, `[1]` to `[4]` | quote asset | quote asset | quote asset, USD for a coin |
| Volume, `[5]` and `v` | base asset | base asset | contracts, each worth the listing's `contractSize` in USD |
| Turnover, `[7]` and `q`, not stored | quote asset | quote asset | base asset |

- **A stored candle's volume is the line's own figure,** and is never
  converted: base asset on USDⓈ-M, and on COIN-M a count of whole
  contracts, never the base-asset turnover beside it. A `BTCUSD_PERP`
  contract is worth 100 USD and every other coin's 10, so two COIN-M series
  count in different units, which `FuturesInstrument::candle_units` states
  and `data sync` prints as it starts.
- **The prices are of trades.** Bars of the mark price, of an index and of
  a continuous contract are other series, at other paths and under other
  stream and event names (`markPriceKlines`, `markPriceKline`,
  `indexPriceKline`, `continuousKline`): none is read as a candle, and a
  candle store holds none. The mark and the index reach a caller as a
  [price snapshot](#what-a-line-reads), each with its own time.
- **Every amount is exact:** a string, read digit for digit, scale
  included.

**A window** is inclusive on open time at both ends, and its rows come
oldest first; one that opens before a contract's first bar skips to it.
- COIN-M's page allows a window of 200 days, and says that "the most recent
  `limit` data from `endTime`" is returned. On 2026-12-28 its hosts
  answered a window of 300 days whole, oldest first, as USDⓈ-M's do
  (item 24). The adapter asks COIN-M for 200 days at a time all the same,
  and where a part holds no bar asks the next, so that a start before a
  contract's first bar still skips to it. The walk ends with the part
  that holds the line's clock: no bar opens after now.
- **`1s` candles are refused** before a candle is asked for. Neither line
  serves them (−1120), though USDⓈ-M's page of definitions lists the
  interval.
- **A page is held to what Binance says of one:** every row a whole bar of
  the interval, ascending and unique, on one grid, inside the window, and
  no more of them than were asked for. One that is not is an answer that
  cannot be read, and nothing of it is stored. Where a grid starts is the
  contract's own: a week opens on a Monday, and three-day bars of two
  contracts opened on different days.
- **A page is asked of Binance each time,** in whichever
  [lane](#limits): never answered with what another read like it was told
  a moment before, as a monitor's read is.

**When a page's row is final.** No page of Binance's says. On 2026-12-28
Spot's pages held a candle's last row as it closed. Each futures line's
went on serving other rows of a minute that had closed, with fewer trades
than the stream's closed candle and sometimes another close, and now one
row and now the other: for up to 7 seconds after the close on mainnet and
up to 12 on the demo, over seven closes of each line
([`market-data-2026-12-28.json`](../spikes/futures-contract/market-data-2026-12-28.json)).
So a futures line says its pages may still change a row for a minute
(`MarketDataCapabilities::klines_settle_ms`), and a sync stores no candle
of the pages sooner after its close, where Spot's wait a second (item 25).
A minute is five times the longest lag seen, and the shortest interval a
line serves, which is what lets the wait hold on both of a sync's paths:
- a pass over the pages waits it;
- the candles before one the stream closes are read from the pages on the
  stream's word, and closed at least an interval, so a minute or more,
  before the stream closed the later one.

The stream's closed candle was the pages' last row every time, so a candle
the stream closes is stored at once.

**The stream** of a contract's candles is `<symbol>@kline_<interval>`, its
symbol in lowercase, at `stream?streams=<name>` on the line's market route
of [Routes](#routes). A frame is Spot's: the candle as it forms, with
`"x": false`, and once more as it closes, with `"x": true`. Only those are
handed on, and each is held to what a page's row is: a whole bar of the
interval, which has closed by the line's clock, a minute allowed for a
clock that runs behind Binance's. A sync stores a candle on the stream's
word and fills the pages up to it, so a candle from an hour ahead would
close candles still forming: it is an answer that cannot be read.
- A connection lasts 24 hours, and the adapter ends its own half an hour
  sooner. Binance pings one every 3 minutes and drops it after 10 without
  an answer, so one on which nothing came for three pings, 9 minutes, is
  given up for lost and opened again.
- A name Binance has no stream for opens and stays silent, as a wrong route
  does: nothing refuses it. A symbol's listing is read first, so a
  misspelt one is refused before a connection is opened.
- A symbol outside ASCII goes percent-encoded in the stream's name, as
  Spot's page says Binance reads one; no futures page says (item 27).

## Limits

Binance counts the two lines together, since 2026-06-30:

<!-- begin: limits -->
| What | Counted for | Window | Limit | Reported in |
| --- | --- | --- | --- | --- |
| Request weight | an IP | 60 s | 2400 | `x-mbx-used-weight-1m` |
| New orders | an account | 10 s | 300 | `x-mbx-order-count-10s` |
| New orders | an account | 60 s | 1200 | `x-mbx-order-count-1m` |
<!-- end: limits -->

- The demo's `exchangeInfo` allows a weight of 6000. QuantForge holds the demo
  to mainnet's limit, so that a run that fits there fits on mainnet.
- A USDⓈ-M algo order counts as one order in both windows, and weighs nothing
  by IP.
- The answer to a rejected order need not carry the order counts.
- A 429 calls for a pause, and a 418 announces a ban, of 2 minutes to 3 days.
  Neither line's General Info names a header that says how long it lasts.

**One count for a process.** A process keeps one `FuturesGateway` for an
environment, and every profile's connector, of either line, draws on that
gateway's one count. The count is Binance's own, from the headers of each
answer, so what another process on the IP or the account has used shows with
the next answer. An order is counted from the moment it is sent, beside what
the answers report, until its own answer reports a count: entries sent at once
see each other, and an answer that shows another process's orders hides none
that is on its way. One whose answer states no count, or never comes, is
counted until its window ends, since Binance may have taken it.

**One clock for both lines.** Both sign, and tell when a window ends, by one
reading of Binance's clock, which the first signed request takes from its own
line's host. The two hosts keep the same time: the probe found their clocks
within 10 ms of each other, and fails where they are more than half a second
apart.

**Whose orders count together.** The count knows an account by the
`accountAlias` its route was opened for, and by the API key that signs. Two
keys of one account share it, and a −1015's pause holds both, where Binance
gives them the same alias. Where it gives none, as it may outside mainnet, or
gives each line its own (item 3), each key counts its own orders, and learns
of the other's from the next answer that reports the counts.

**What cannot wait keeps its room.** A request goes in a `Lane`, by what it is
for, and what matters less stops sooner:

<!-- begin: lanes -->
| Lane | For | A read waits once | A new order is refused once |
| --- | --- | --- | --- |
| `Monitoring` | watching an account | 50 % of the weight is used | 80 % of either window is |
| `Ordinary` | entries, and what is read to decide one | 90 % of the weight is used | 80 % of either window is |
| `Protective` | reconciling an account, repairing a stop, closing a position | Binance itself refuses it | Binance itself refuses it |
<!-- end: lanes -->

- **Monitoring reads are shared.** One that asks what another with the same
  credentials is asking, or has asked within the last second, takes that
  answer. No other lane does: an entry or a close is decided on what Binance
  says now. So is a leverage, which is not set in the monitoring lane at
  all.
- **An order or a cancel never waits,** in any lane. One that a pause or a ban
  holds back is refused at once, unsent, and its caller decides again on what
  stands then (ADR 0002 §8). A read waits out a pause of up to a minute.
- **A 429 holds back both lines:** every request where the IP's weight is
  spent, and the account's new orders alone where they are (−1015). Only its
  body says which. While that is on its way, a read waits for it, and an order
  or a cancel is refused. One whose body never comes, because it was lost or
  because the request was given up before it, holds back every request:
  sending on past the IP's limit ends in a ban.
- **A 429 that names no pause** lasts until the window it was answered in
  ends. For new orders that is the minute where a count shows it full, or else
  the window whose limit Binance's message names. Where neither tells, an
  order that protects a position is refused only until the ten seconds end:
  Binance may refuse it once more, but no guess holds it back for longer. An
  entry is refused until the minute ends, unless the answer itself shows room
  left in the minute alone. The counts are taken as they stood when the
  answer's headers came, however late its body is.
- **A 418 refuses every request** until the ban ends.

## Changes the adapters must follow

By the day each took effect:

<!-- begin: changes -->
| Date | Line | Change |
| --- | --- | --- |
| 2025-12-09 | USDⓈ-M | Conditional orders (`STOP_MARKET` and the rest) moved to the algo API. `POST /fapi/v1/order` refuses them with −4120 `STOP_ORDER_SWITCH_ALGO`. Algo orders have no margin check until they trigger, so a stop can be `REJECTED` when it fires. An untriggered algo order cannot be modified, only cancelled and placed again. |
| 2025-12-29 | USDⓈ-M | At most 200 open conditional orders across all symbols. |
| 2026-04-14 | COIN-M | COIN-M's position mode has to stay USDⓈ-M's: a change away from it is refused. |
| 2026-04-23 | USDⓈ-M | WebSocket routes split into `/public`, `/market` and `/private`. An unrouted connection receives only public data. |
| 2026-06-20 | USDⓈ-M | An algo order counts as one order in both order windows, and still weighs nothing by IP. |
| 2026-06-30 | both | The lines integrated. They share one position mode: changing it on either host changes both, and it fails with −4067/−4068 while either side has orders or positions. They share one request-weight budget per IP and one order budget per account. Acknowledgements no longer carry `avgPrice`, `cumQuote` or `cumBase`, so fills come from order queries, `userTrades` or the user stream. COIN-M gained `POST /dapi/v1/algoOrder`. |
| 2026-07-29 | both | `historicalTrades` weighs 200, no longer 20. |
| 2026-08-05 | both | `forceOrders`, `allOrders` and `userTrades` return both lines' data on either host. |
| 2026-08-26 | both | `userTrades` covers only the last three months. |
| 2026-10-16 | both | The income endpoints dropped `page`; page by `startTime` and `endTime`. |
| 2026-11-27 | COIN-M | The algo API is documented whole: placing and cancelling, on REST and on the order WebSocket API, querying, and the events `ALGO_UPDATE` and `CONDITIONAL_ORDER_TRIGGER_REJECT`. `POST /dapi/v1/order` is to refuse stops with −4120 from a day still to be announced. |
<!-- end: changes -->

## Accounts and modes

**Binance:**
- **Account ID:** the `accountAlias` that every balance of a line carries. A
  profile is created from it, and its route opens only while the profile's own
  line still gives it
  ([automation-policy.md](automation-policy.md#the-way-to-an-account)). Each
  read of the account names it again: balances that name another account
  than the route was opened for are refused, and nothing is made of them.
- **Position mode:** one setting for USDⓈ-M and COIN-M. Hedge mode is
  reported as it is, so that the account is refused with what to change, and
  QuantForge never switches it.
- **Multi-assets mode:** USDⓈ-M only; it requires cross margin. The account
  then has one margin pool, stated in USD: the `availableBalance` of
  `GET /fapi/v3/account`. Otherwise, and on COIN-M, each asset is a pool of
  its own, with the `availableBalance` of its wallet.
- **Margin type:** set per symbol: `CROSSED` or `ISOLATED` on USDⓈ-M,
  `cross` or `isolated` on COIN-M. Both are accepted.
- **Portfolio margin:**
  - PM accounts trade through `papi` only.
  - Classic PM accounts keep using `fapi`/`dapi`, but with a separate user stream.
  - **On mainnet** the account's kind is `isPortfolioMarginRetailEnabled` of
    `GET /sapi/v1/account/info`, which the wallet API serves at
    `https://api.binance.com/`, beside Spot. A mainnet gateway binds both
    lines to that host for this one signed read, with the profile's own key,
    and a line's transport for it sends nothing but reads. An answer that
    does not say, or a key the wallet API refuses, fails the read of the
    account: nothing is taken for standard on a guess.
  - **The demo has none.** Its hosts serve neither that path nor
    `/fapi/v1/pmAccountInfo`, mainnet's read of a classic portfolio-margin
    account (asked unsigned on 2026-12-28). So nothing is asked there, and an
    account on demo is a standard one.
  - No page says what `/sapi/v1/portfolio/account` or `/fapi/v1/pmAccountInfo`
    answer an account without portfolio margin, so neither is used to tell
    (item 22).

## Order identity and retention

**Client order IDs:**

| Venue | Format | Uniqueness |
| --- | --- | --- |
| Binance (`newClientOrderId`, `clientAlgoId`) | `^[.A-Z:/a-z0-9_-]{1,36}$` | Only among open orders, so an ID can be reused once an order ends |

**Retention on Binance:**
- An order that was cancelled or expired unfilled, including an algo order, can't
  be queried after 3 days.
- No order can be queried after 90 days.
- `userTrades` reaches back 3 months.

**Acknowledgements are not fills:** Binance's acknowledgements carry no fills
since 2026-06-30.

### Unknown outcomes

ADR 0002 §9 settles an unknown outcome within two bounds, timed from when the
request was sent and the same on every row below:
- **Propagation delay, 30 seconds:** before it, "not found" proves nothing.
- **Settle window, 60 seconds:** an entry still unsettled then raises an
  incident.

A "not found" also counts only inside the retention windows above.

| Venue | Families | Environments | Query by client ID | "Not found" | Stated visibility delay |
| --- | --- | --- | --- | --- | --- |
| Binance | linear, inverse | mainnet, demo | `GET /fapi/v1/order` or `GET /dapi/v1/order` with `origClientOrderId` | −2013 `NO_SUCH_ORDER` | None. After −1007 or a 503 "Unknown error", the order may have executed, and Binance says to check the user stream or query the order before resending |

Binance does not state how long an accepted order can stay invisible, so the
adapter measures it on demo (unverified item 15). Until it has, both lines
say that a lookup is not verified (`OrderLookupGuarantee`), and a "not
found" settles no entry as never placed: the entry stays unresolved,
blocking its position, until its order, an event or a fill appears, or the
operator clears the incident its settle window raised (ADR 0002's rule for
a venue that exceeds the bounds).

## Stops and liquidation

**Binance:**
- **Algo stop statuses:** `NEW`, `CANCELED`, `TRIGGERING`, `TRIGGERED`,
  `FINISHED`, `REJECTED` and `EXPIRED`, as the page of the algo order's
  event lists them. [A position's stop](#a-positions-stop) has what each
  means.
  - `CANCELED` is a cancel the account asked for, and `EXPIRED` one that
    Binance's system made, for example after the position closed.
  - `FINISHED` says the order a stop became has ended, "filled or canceled
    in the matching engine": it does not say that it filled.
- **Defaults:** `workingType` is `CONTRACT_PRICE` and `priceProtect` is `false`,
  so ADR 0002 sets both explicitly.
- **No margin check before a trigger:** a stop can be `REJECTED` as it
  fires, and its reason comes with the algo order's event.
- **How many:** an account holds 200 conditional orders at most, across all
  symbols.
- **Liquidation price:** `liquidationPrice` in `positionRisk`. It is `0` when
  there is none, and `ACCOUNT_UPDATE` does not carry it. A `0` on an open
  position is read as none, reported as zero; a flat position has none
  because nothing is held, which is its own reason. A figure that is no
  price, such as a negative one, is read as a `0` is: no page says Binance
  gives one. It is the venue's own figure or none: nothing estimates one
  from a leverage, and a stop's trigger price is never shown in its place.
- **Order events:** a liquidation's order has client ID `autoclose-…`; an ADL
  order has `adl_autoclose`. Both are listed among the account's forced
  orders, of the last 90 days.
- **Throttling:** reduce-only and close-position orders are exempt from −1008
  throttling.

## TradingView webhooks

**Requests:**
- **Body:** a `POST` whose body is the alert's message, whole.
- **Content type:** `application/json` when the alert message is valid JSON,
  `text/plain` otherwise.
- **Limits:** a request is cancelled after 3 seconds, its connection and its
  answer included. Only ports 80 and 443, IPv4 only, and only for accounts
  with two-factor authentication. An alert that fires more than 15 times in
  3 minutes is stopped.
- **Resends:** an HTTP 5xx response other than 504 is resent after 5 s, up to 3
  times, so a receiver can see 4 deliveries. Nothing is resent after a 2xx, a
  3xx, a 4xx (429 among them) or a 504, after a request that got no answer
  within the 3 seconds, or after a dropped connection, and a failed delivery
  is not sent later. A connection that cannot be set up in time is tried
  twice more at once. The documentation does not say whether a resend carries
  the first send's text (item 16).

**Authentication:**
- TradingView presents a TLS client certificate, which the receiver verifies
  ([webhook-admission.md](webhook-admission.md#the-edge)). It is the same for
  every user's webhooks: it says a delivery came from TradingView, and not
  from which account or alert.
- As its documentation described the certificate on 2027-01-02: subject
  `C = US, ST = Ohio, L = Westerville, O = TradingView, Inc., CN = TradingView
  Webhooks`; subject alternative name `email:webhook-server@tradingview.com`;
  issuer `DigiCert Assured G2 SMIME RSA4096 SHA384 2024 CA1`, under the root
  `DigiCert Assured ID Root G2`; extended key usage `Email Protection`, and no
  other; valid until 17 February 2027. ADR 0002 §15 has the address as the
  subject's common name, which it was when that record was written.
- The documentation says to check that the certificate is issued by a trusted
  authority, and to rely on `O = TradingView, Inc.` beyond that: the common
  name, the alternative name, the issuer and the chain may change when the
  certificate is renewed. It gives no place to download the certificate or its
  authorities from.
- The certificate is sent in the first handshake alone: TradingView supports
  neither renegotiation nor authentication after the handshake.
- There is no signature or custom header, and the documentation tells users to
  keep credentials out of the message. So the alert payload carries no secret:
  the webhook URL does (ADR 0002 §15).
- Requests come from 52.89.214.238, 34.212.75.30, 54.218.53.128 and 52.32.178.7.

**Placeholders** the alert templates of
[signal-payload.md](signal-payload.md#the-alert-templates) use, which any alert
may:

| Placeholder | Value |
| --- | --- |
| `{{timenow}}` | The fire time, UTC, to the second: `yyyy-MM-ddTHH:mm:ssZ` |
| `{{time}}` | The bar's time, in the same form |
| `{{ticker}}` | The chart symbol, e.g. `BTCUSDT.P` for a perpetual |
| `{{exchange}}` | The chart's exchange, e.g. `BINANCE` |
| `{{close}}` and the other prices | Fixed-point numbers |
| `{{plot_0}}` to `{{plot_19}}`, `{{plot("name")}}` | A plot's value on the bar, a fixed-point number |

**Placeholders no template uses:** a strategy alert's own, such as
`{{strategy.order.action}}` (`buy` or `sell`) and
`{{strategy.market_position}}` (`long`, `flat` or `short`). A payload states
its kind and its side as constants instead, since an order's action does not
say whether it opens or closes. A strategy sends its payloads through
`{{strategy.order.alert_message}}` (item 19).

Messages built with `alert()` do not expand placeholders.

## Unverified items

Each item has a rule for whichever way it resolves: in ADR 0002 where the
outcome changes a decision, otherwise below. The story named here records the
answer, in this table and in its own evidence. Items 4, 5, 6, 7, 10 and 13
were Bybit's; they return with it ([Bybit, after 0.3](#bybit-after-03)), and
their numbers are not reused.

| # | Item | Until verified | Owner |
| --- | --- | --- | --- |
| 1 | COIN-M algo orders: their full lifecycle on demo, `clientAlgoId`, and when `/dapi/v1/order` starts refusing stops with −4120, which is still to be announced. Its trade page documents the six algo order requests as USDⓈ-M's, and each of its hosts serves their paths, on mainnet and on demo (asked without a key on 2026-12-29). Its page of user data streams lists no `ALGO_UPDATE`, which the change log announced for 2026-11-27 | The adapter places, reads back, replaces and cancels a COIN-M stop through the algo API alone, and reads its state from the algo order's own query and the open list, so no event is needed to know what a stop is. Its demo test ([CONTRIBUTING.md](../CONTRIBUTING.md#running-the-e2e-tiers)) creates, lists, replaces, triggers and cancels one on each line, and has not run. If the demo cannot carry the whole lifecycle, the Binance inverse cells block the release until Marko decides. Stops never go to the ordinary order endpoint | ALG-763 |
| 2 | Whether Binance refuses a second `closePosition` algo stop in the same direction: no page says, and neither error page lists the −4130 it was expected to answer with | A replacement bridges with a reduce-only stop for the current quantity (ADR 0002 §7), so no second close-all is ever sent. If one is accepted, the bridge may be one | ALG-763 |
| 3 | Whether Binance's `accountAlias` is stable and the same for USDⓈ-M and COIN-M, whose pages call it the account's unique code; spot `uid` with a futures-only or demo key | A profile holds the alias its own line gave, and its route opens only while that line still gives it, so an alias that changes stops the profile, and two lines that differ do not. Mainnet takes no profile without one. Elsewhere a key fingerprint stands in. One test asks the demo with an account's keys ([CONTRIBUTING.md](../CONTRIBUTING.md#running-the-e2e-tiers)); nothing reads the spot `uid` yet | ALG-759 |
| 8 | Binance `liquidationPrice` of `0` on an open position | Shown as N/A, with a reason: `the venue reports none` on an open position, and `no position is open` on a flat one, which the adapter tells apart since ALG-760. Its demo test ([CONTRIBUTING.md](../CONTRIBUTING.md#running-the-e2e-tiers)) reads a flat position; an open one whose price is `0` is still to be seen on the demo | ALG-760 |
| 9 | That `userTrades`, `allOrders` and `income` return both lines' data, as the change log has it since 2026-08-05 | Every query asks for one symbol, and every row is held to that symbol and to its span: a row of another is an answer that cannot be read. It needs an account that trades on both lines | ALG-764 |
| 11 | Binance's private user stream with an account's own key: each line's route, `/private/ws/<listenKey>` on USDⓈ-M's stream host and `/ws/<listenKey>` on COIN-M's, which no page names, took a connection under a made-up key on mainnet and on demo on 2026-12-29, and then stayed silent | The adapter follows the stream at those routes, keeps its key, and takes no connection for alive that brings nothing for nine minutes. Its demo test ([CONTRIBUTING.md](../CONTRIBUTING.md#running-the-e2e-tiers)) opens each line's stream with an account's keys, places an order and waits for its events, and has not run. Until it has, the Binance monitoring cells are not evidenced live | ALG-764 |
| 12 | The error a portfolio-margin key gets from `fapi`: no page says | Whatever it is, a key whose balances cannot be read creates no profile and opens no route. A classic portfolio-margin account keeps `fapi`, so it may do both: a route proves whose account it opens, not what kind. Since ALG-760 the account's kind is read, on mainnet from the wallet API ([Accounts and modes](#accounts-and-modes)), and portfolio margin is refused before a profile arms (ADR 0002 §4). The error itself is still not known: it needs a portfolio-margin key | ALG-760 |
| 14 | Whether `newOrderRespType=RESULT` still returns fills on Binance | Not asked: the adapter asks for `ACK` by name, so that the answer comes as the order is taken, and reads it for the order's name alone. Both lines' pages still say `RESULT` returns a market order's final result, and the integration notice says of neither response type what it carries. Acknowledgements are never read as fills | ALG-762 |
| 15 | How long an accepted order can stay invisible to a query by client ID, on each venue, family and environment | Not measured yet: it needs orders on the demo, with an account's keys ([CONTRIBUTING.md](../CONTRIBUTING.md#running-the-e2e-tiers) has the test, which prints how long after it was sent each order was first found). Until then neither line says its lookups are verified, so a "not found" settles no entry as never placed on Binance, however long after the order was sent | ALG-762 |
| 16 | Whether TradingView renders an alert's placeholders again when it resends a delivery: `{{timenow}}`, `{{close}}`, and `{{time}}` at a bar's edge | A signal's ID and payload hash leave the fire time out, so a resend that renders only that again is the same delivery. One that renders a price again is a conflict and is refused, the first standing. One whose bar time moved is a new signal: an entry meets the age limit and the position already held, and an exit can close a position of its side entered since the first send, which errs toward flat | ALG-754 |
| 17 | The `{{ticker}}` and `{{exchange}}` TradingView renders on each venue's perpetual charts, linear and inverse: the `.P` suffix, `BINANCE` | A ticker is the venue's symbol of an asset the profile has settings for, or a listed perpetual's base asset, quote asset and `.P`; anything else is `unknown_ticker`. An `exchange` is optional, and one that is not the venue's name in capitals is `ambiguous_selection`. Nothing is matched loosely | ALG-754 |
| 18 | What `{{plot_0}}` or `{{plot("name")}}` renders on a bar where the plot has no value | A stop that is not a price above zero refuses the alert as `invalid_value`. Nothing is read as "no stop", which would put the profile's fallback percentage in its place | ALG-754 |
| 19 | Whether a strategy script can render a payload's ticker, times and prices exactly as the placeholders do, in the text it passes as `alert_message` | The payload is the same and is held to the same rules: a text that differs in any character is refused, or names nothing | ALG-754 |
| 20 | That `{{time}}` is a bar's opening time on every chart type, and so never later than `{{timenow}}` | A payload whose bar time is after its fire time is refused as `bar_after_fire`: nothing is executed on times that are out of order | ALG-754 |
| 21 | How a symbol outside ASCII is signed on the futures APIs, such as `币安人生USDT`: neither line's General Info says whether a parameter is percent-encoded before it is signed, as Spot's does | Both lines sign the encoded query they send, as Spot does ([the signing cases](../spikes/binance-signing/README.md)): a case of [`binance_futures_account_cases.json`](../tests/fixtures/binance_futures_account_cases.json) holds the adapter to `symbol=%E5%B8%81%E5%AE%89%E4%BA%BA%E7%94%9FUSDT`. A refused signature is an error, and nothing is executed on it. ALG-760's demo test reads a position by such a symbol, signed, and has not run yet | ALG-760 |
| 22 | Whether `isPortfolioMarginRetailEnabled` is set for every account with portfolio margin: `GET /sapi/v1/portfolio/account` tells a Portfolio Margin Pro account (`accountType` `PM_1`, `PM_3`) from a Portfolio Margin one (`PM_2`), and no page says which of them the wallet API's flag covers, nor what either portfolio read answers an account without portfolio margin | What the wallet API flags is refused, and nothing else is. A read that cannot tell "none" from a refusal is not used to tell. It needs a mainnet account of each kind | ALG-760 |
| 23 | Whether the caps of `leverageBracket` already include an account's `notionalCoef`, the multiplier Binance lists where it adjusted an account's brackets: neither line's page says | The caps are taken as listed, and the multiplier is not applied. Where it is above 1 and not included, an entry Binance would take is refused as `above_leverage_bracket`; where a listed cap is too large, Binance's own refusal stands. It needs an account with adjusted brackets | ALG-760 |
| 24 | How COIN-M answers a window: its klines page allows 200 days between `startTime` and `endTime`, and says the most recent `limit` rows before `endTime` are returned | Its hosts answered a window of 300 days whole and oldest first on 2026-12-28, on mainnet and on demo. The adapter asks for 200 days at a time, and relies on oldest first, as a walk over pages has to: `market_data_cases.py --record` fails where a host answers otherwise, and the conformance gate walks a window live | ALG-765 |
| 25 | How long after its close a futures page may still change a candle's row: no page says | Measured on 2026-12-28 as up to 7 seconds on mainnet and 12 on the demo, over seven closes of one contract of each line. A sync waits a minute before it stores a candle of the pages, on a pass and before a stream's candle alike, and stores at once one the stream closed, which was the pages' last row every time. A longer lag than the wait would store a row short of its last trades: the recording fails where it sees more than half the wait | ALG-765 |
| 26 | Whether a kline stream closes a candle for an interval in which nothing traded, on either line | A candle the stream does not bring is filled from the pages before the next one it does bring is stored, so nothing is lost either way; a contract that does not trade for nine minutes may have its connection taken for lost and opened again | ALG-765 |
| 27 | How a stream is named for a symbol outside ASCII, such as `币安人生USDT`: Spot's page says Binance reads the name percent-encoded since 2025-12-02, and neither futures page says | The name goes percent-encoded, as the URL library writes it. A name Binance does not know opens and stays silent, so such a contract's stream would bring nothing, and its candles would come from the pages alone | ALG-765 |
| 28 | What COIN-M answers a new order whose client ID an open order already carries: USDⓈ-M's error page lists −4116, and COIN-M's lists no such code | −4116 is read on both lines as "an order stands under this ID: look it up". Any other code COIN-M may give is read by its own page, and one the page does not list is no refusal. No attempt is ever sent twice under one ID, so the answer is met only where something else used the ID | ALG-762 |
| 29 | Which trades `userTrades` gives where a span holds more than its `limit`: neither page says whether the oldest or the newest come | No answer that comes full is taken for the whole of its span: the span is read again as two halves, so the trades are read whole whichever end Binance gives. The demo test reads its own orders' trades, which are few | ALG-762 |
| 30 | What Binance does with a reduce-only market order for more than is held: no page says whether it is refused (−2022) or cut down to the position | The adapter reads the position first and sends no more than is held, so the question arises only where the position shrinks between that reading and the order. Either answer closes no more than is held and opens nothing | ALG-762 |
| 31 | Whether an `algoId` names one order of an account: a query and a cancel take `algoId` or `clientAlgoId` and no symbol, and both lines' pages say the number "is self-increment for each specific symbol" | A stop QuantForge placed is asked for, and cancelled, by the client ID QuantForge wrote, which names one stop for good. Anyone else's is asked for by number, and no stop is ever cancelled by number. Every answer is held to the symbol, the number and the client ID: one of another order cannot be read | ALG-763 |
| 32 | How soon after its acknowledgement a stop is found by its query and in the open list, and what Binance answers a query for one it does not know: no page says, and −2013 is the code both error pages have for an order that does not exist | A stop is read back once, right after it is acknowledged. One not found then is not verified: within a replacement the old stop is not cancelled, and the position is not called protected. A stop that is not found when it is to be replaced is not replaced, and stays listed as one that may stand. −2013 is read as "not found", and any other refusal as that refusal. The demo test prints how long each stop took to be found | ALG-763 |
| 33 | Whether Binance ends an algo order as `CANCELED` for anything but a cancel the account asked for: its page says of `EXPIRED` that the system cancelled the order, and of `CANCELED` only that it was cancelled | `CANCELED` is read as a cancel by the account's user, as ADR 0002 §10 takes it, and one QuantForge did not ask for as its operator's intent: the stop is not put back, the position is unprotected by its operator, and alerts repeat. A system cancel reported so would be taken for one | ALG-763 |
| 34 | What a close-all stop states for `quantity`, and whether `actualOrderId` is text or a number once a stop has triggered: every example of both pages is of a take-profit that never triggered | A close-all's quantity is not read. The order a stop became is read as text or as a whole number, and a `0` as none, since no order has that number. Its absence on a stop that is `FINISHED` is no error: the stop reports no order, and the close is then told from the trades alone | ALG-763 |
| 35 | What Binance does with a reduce-only stop for a quantity once its position has closed: its page gives a close-all (`GTE_GTC`) as what the system ends then | A bridge is left in place only by a replacement that stopped part-way. It is cancelled, by its client ID, once its position is read to be gone, and a stop that is no longer waiting by then is no stop to cancel | ALG-763 |
| 36 | Which code refuses a stop whose trigger the price has crossed, and which a `clientAlgoId` that an open algo order already carries: the pages give −2021 for a trailing stop that would trigger at once, both error pages list −4142 for a stop that "will be triggered immediately", and −4116 is of an ordinary order's client ID | −2021 and −4142 are both read as the price having crossed, which sends the position to its protective close. −4116 is read as an unknown outcome, and the stop is looked up. Any other code is read by its own line's page: a refusal ends the placement, and one the page does not list is no refusal | ALG-763 |
| 37 | Whether the forced orders list a liquidation's order as soon as the account's trades show its fills, and whether its window is of when an order was placed or last changed | A fill is read as an account holder's unless its order is among the forced orders of the same window, so a liquidation whose order is listed late is first told as a close by hand. Each forced order is read once, whichever of its times the window is of: one that two parts of a window both list fails the read, which is asked again | ALG-763 |
| 38 | COIN-M's `ALGO_UPDATE` and `CONDITIONAL_ORDER_TRIGGER_REJECT`: its page of user data streams lists neither, its change log announced both for 2026-11-27, and its schema catalog holds both. USDⓈ-M's change log retired the latter on 2025-12-15 | Each is read the same on either line, wherever it comes. Neither is needed: a stop is what its query and the open list say, and a position is read back after any event of its symbol | ALG-764 |
| 39 | In which order `income` lists its records, and which of them an answer gives where a span holds more than its `limit`: neither page says | No answer that comes full is taken for the whole of its span: the span is read again as two halves, and the records are put in order by their times here. A test reads 2,600 records of one day whole, whichever end a full answer gives | ALG-764 |
| 40 | Whether `positionRisk` and `userTrades` say the same at one moment: nothing says a position's row and the trade that moved it are written together | A cycle closes only where the snapshot and the trades agree, and neither alone closes it or opens anything: a pass that finds them apart records the trades, leaves the cycle as it is, and holds its entries back until a reading finds them in step | ALG-764 |
| 41 | How long after a trade, or a funding time, its income record is written: no page says | A minute is relied on. A closed cycle's accounting is final only on income read later than that after its last fill, and its window starts five minutes before its first; a record written later than that is missed, and a cycle's net is then short of it | ALG-764 |
| 42 | Whether an account's stream brings both lines' events, as the REST hosts serve both lines' rows since the integration | An event is held to the line's own listing: one of a symbol it lacks is passed over, named to the caller, and the listing read once more. So a line's stream writes nothing of the other line's positions, whichever host brings it | ALG-764 |
| 43 | Whether Binance ends a close-all stop where one fill takes its position through to the other side: its page says the system ends one as its position closes | A cycle its fills ended is closed whatever became of its stop, and a stop of the store's that is still open then is named (`stop_left_open`) and holds entries back until it is gone. Cancelling it is the protector's (ALG-746) | ALG-764 |
| 44 | That the client certificate TradingView presents is as its documentation describes it: the subject's organization `TradingView, Inc.`, and email protection as its one extended key usage, under DigiCert's S/MIME intermediate and the `Assured ID Root G2` | The reference edge verifies the chain against the authorities its operator names, passes over the one error of a purpose other than client authentication, and holds the subject to the organization alone; the listener holds the forwarded subject to the same ([webhook-admission.md](webhook-admission.md#the-edge)). A look-alike chain with that usage was verified through it; TradingView's own was not. A certificate that also carries client authentication passes the same way | ALG-754 |
| 45 | Whether TradingView sends its intermediate with its certificate in the handshake | The edge's file of authorities holds the root and the intermediate, so the chain verifies either way | ALG-754 |
| 46 | What the certificate is once it is renewed, due by 17 February 2027: its issuer, its chain and its names | The operator replaces the edge's file of authorities when the issuer changes. The organization is the one name TradingView says will stay; if it changes, `EdgeRule::new` names what a subject must hold | ALG-754 |

## Bybit, after 0.3

QuantForge 0.3 ships with Binance only: scope change SC-3, decided on
2026-12-04, moved Bybit to a later release
([parity matrix](parity/README.md#keeping-the-matrix)). Its names stay
reserved in the model and in stored data, without an adapter. `--exchange`
refuses `bybit`, and the policy service refuses a Bybit profile where it
would be created, changed or checked before arming
([automation-policy.md](automation-policy.md#the-service)). A Bybit profile
that a store already holds is still read, by signal resolution and entry
admission too, and never passes that check.

Its facts were checked on 2026-10-22 with Binance's: its universe rule and
counts, units, routes, account modes, order identity and retention, stops
and liquidation, and unverified items 4, 5, 6, 7, 10 and 13. They are kept
as this page stood before the change (`git show
277ecf3:docs/futures-venues.md`), and the dated
[universe list](parity/universe-v1-2026-10-22.json) still holds what rule 1
selected on Bybit that day. Its adapter checks them again before they return
here, and maps its own position field, `positionIdx`, onto the model inside
the adapter, as Binance's maps `positionSide`.

## Sources

**Binance**, beside the pages that
[`binance_futures_endpoints.json`](../tests/fixtures/binance_futures_endpoints.json)
lists with their dates:
- [change log](https://developers.binance.com/en/docs/products/derivatives-trading-usds-futures/change-log)
- [CM-UM integration notice](https://developers.binance.com/en/docs/products/derivatives-trading-coin-futures/Important-CM-UM-Integration-Notice)
- [USDⓈ-M WebSocket change notice](https://developers.binance.com/en/docs/products/derivatives-trading-usds-futures/websocket-market-streams/Important-WebSocket-Change-Notice)
- [new algo order](https://developers.binance.com/docs/derivatives/usds-margined-futures/trade/rest-api/New-Algo-Order)
- [USDⓈ-M general info](https://developers.binance.com/docs/derivatives/usds-margined-futures/general-info)
- [COIN-M general info](https://developers.binance.com/docs/derivatives/coin-margined-futures/general-info)
- [USDⓈ-M query order](https://developers.binance.com/docs/derivatives/usds-margined-futures/trade/rest-api/Query-Order)
- [COIN-M query order](https://developers.binance.com/docs/derivatives/coin-margined-futures/trade/rest-api/Query-Order)
- [USDⓈ-M error codes](https://developers.binance.com/docs/derivatives/usds-margined-futures/error-code)
- [COIN-M error codes](https://developers.binance.com/docs/derivatives/coin-margined-futures/error-code)
- [USDⓈ-M leverage brackets](https://developers.binance.com/docs/derivatives/usds-margined-futures/account/rest-api/Notional-and-Leverage-Brackets)
- [COIN-M leverage brackets](https://developers.binance.com/docs/derivatives/coin-margined-futures/account/rest-api/Notional-Bracket-for-Pair)
- the market data, account and trade pages of each line, the wallet API's
  account page and its general info, which
  [`binance_futures_account_cases.json`](../tests/fixtures/binance_futures_account_cases.json)
  lists: none states a day it was last modified
- the trade page of each line for an order's placement, its cancel, its
  lookup and the account's trades, and the two pages of definitions for an
  order's statuses, which
  [`binance_futures_order_cases.json`](../tests/fixtures/binance_futures_order_cases.json)
  lists with the day each says it was last modified
- the algo order requests and the forced orders of each line's trade page,
  each line's page of user data streams, both change logs and the
  integration notice, which
  [`binance_futures_stop_cases.json`](../tests/fixtures/binance_futures_stop_cases.json)
  lists with the day each says it was last modified
- each line's page of user data streams, its income history and its
  account's trades, both change logs, and the event schemas of each line's
  catalog, which
  [`binance_futures_recovery_cases.json`](../tests/fixtures/binance_futures_recovery_cases.json)
  lists with the day each says it was last modified
- the klines of each line's market data page, the two pages of definitions,
  the stream pages and the two notices, which
  [`binance_futures_market_data_cases.json`](../tests/fixtures/binance_futures_market_data_cases.json)
  lists with the day each says it was last modified
- [Binance's Python connector](https://github.com/binance/binance-connector-python),
  whose tests carry each page's response example

**TradingView:**
- [webhook alerts](https://www.tradingview.com/support/solutions/43000529348-how-to-configure-webhook-alerts/)
- [webhook authentication](https://www.tradingview.com/support/solutions/43000680459-webhook-authentication/)
- [resubmission](https://www.tradingview.com/support/solutions/43000735201-webhook-resubmission/)
- [alert variables](https://www.tradingview.com/support/solutions/43000531021)
