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

Facts here were checked on 2026-10-22 against:
- Binance's current documentation and changelog;
- the public endpoints probed by
  [`universe.py`](../spikes/futures-contract/universe.py).

None were checked with signed requests.

The [TradingView section](#tradingview-webhooks) was read again on 2026-11-12,
for the alert payload of [signal-payload.md](signal-payload.md). Nothing in it
was tried against a live alert.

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

## Routes

| | Binance USDⓈ-M | Binance COIN-M |
| --- | --- | --- |
| REST, mainnet | `https://fapi.binance.com` | `https://dapi.binance.com` |
| REST, test | demo: `https://demo-fapi.binance.com` (alias `https://testnet.binancefuture.com`) | demo: `https://demo-dapi.binance.com` (alias `https://testnet.binancefuture.com`) |
| Public streams, mainnet | `wss://fstream.binance.com/public/…` (depth, book ticker); `/market/…` (mark price, klines, trades) | `wss://dstream.binance.com/ws/<stream>` |
| Public streams, test | `wss://demo-fstream.binance.com` | `wss://demo-dstream.binance.com` |
| Private streams | `wss://fstream.binance.com/private/ws/<listenKey>` | `wss://dstream.binance.com/ws/<listenKey>` |
| Order WebSocket API | `wss://ws-fapi.binance.com/ws-fapi/v1` | `wss://ws-dapi.binance.com/ws-dapi/v1` |

**Binance's futures testnet is its demo trading.** The `testnet.binancefuture.com`
and `demo-*` hosts return the same data and share one request-weight counter,
and their keys are created on demo.binance.com. QuantForge calls this
environment `demo`.

**Signed requests go only to the hosts listed for the profile's environment.**
The Spot adapter's `binance.com` suffix check would call `demo-fapi.binance.com`
production, so the futures adapters do not use it.

| Operation | Binance USDⓈ-M | Binance COIN-M |
| --- | --- | --- |
| Instruments | `GET /fapi/v1/exchangeInfo` | `GET /dapi/v1/exchangeInfo` |
| Position mode | `GET/POST /fapi/v1/positionSide/dual` (shared with COIN-M) | `GET/POST /dapi/v1/positionSide/dual` (shared with USDⓈ-M) |
| Account and margin mode | `GET /fapi/v1/multiAssetsMargin`; per-symbol `marginType` in `GET /fapi/v1/symbolConfig` | `marginType` in `GET /dapi/v1/positionRisk` |
| Leverage | `POST /fapi/v1/leverage`; brackets `GET /fapi/v1/leverageBracket`, signed and per account, cap the notional in USDT (`notionalCap`) | `POST /dapi/v1/leverage`; brackets `GET /dapi/v2/leverageBracket`, signed and per account, cap the quantity in the coin (`qtyCap`) |
| Market entry | `POST /fapi/v1/order` | `POST /dapi/v1/order` |
| Order query | `GET /fapi/v1/order` (by client id) | `GET /dapi/v1/order` |
| Native stop | `POST /fapi/v1/algoOrder`: `CONDITIONAL`, `STOP_MARKET`, `closePosition`, `workingType=MARK_PRICE`, `priceProtect` | `POST /dapi/v1/algoOrder` (partly documented); stops never go to the ordinary order endpoint |
| Stop read-back | `GET /fapi/v1/algoOrder`, `GET /fapi/v1/openAlgoOrders` | `GET /dapi/v1/openAlgoOrders` |
| Positions and liquidation | `GET /fapi/v3/positionRisk` | `GET /dapi/v1/positionRisk` |
| Balances | `GET /fapi/v3/balance` (`accountAlias`) | `GET /dapi/v1/balance` |
| Fills, fees, PnL | `GET /fapi/v1/userTrades` (`realizedPnl`, `commission`); `GET /fapi/v1/income` (`REALIZED_PNL`, `COMMISSION`, `FUNDING_FEE`) | `GET /dapi/v1/userTrades`; `GET /dapi/v1/income` |
| Private events | `ORDER_TRADE_UPDATE`, `ACCOUNT_UPDATE`, `ALGO_UPDATE` | `ORDER_TRADE_UPDATE`, `ACCOUNT_UPDATE` |
| Account identity | `accountAlias`; spot `GET /api/v3/account` has `uid` | `accountAlias` |

## Changes the adapters must follow

**Binance:**

| Date | Change |
| --- | --- |
| 2025-12-09 | USDⓈ-M conditional orders (`STOP_MARKET` and the rest) moved to the algo API. `POST /fapi/v1/order` refuses them with −4120 `STOP_ORDER_SWITCH_ALGO`. Algo orders have no margin check until they trigger, so a stop can be `REJECTED` when it fires. An untriggered algo order cannot be modified, only cancelled and placed again. |
| 2025-12-29 | At most 200 open conditional orders across all symbols. |
| 2026-04-23 | USDⓈ-M WebSocket routes split into `/public`, `/market` and `/private`. An unrouted connection receives only public data. |
| 2026-06-30 | USDⓈ-M and COIN-M integrated. They share one position mode: changing it on either host changes both, and it fails with −4067/−4068 while either side has orders or positions. They share one request-weight budget per IP and one order budget per account. Acknowledgements no longer carry `avgPrice`, `cumQuote` or `cumBase`, so fills come from order queries, `userTrades` or the user stream. COIN-M gained `POST /dapi/v1/algoOrder`. |
| 2026-08-26 | `userTrades` covers only the last three months. |
| 2026-10-16 | The income endpoints dropped `page`; page by `startTime` and `endTime`. |

## Accounts and modes

**Binance:**
- **Position mode:** one setting for USDⓈ-M and COIN-M.
- **Multi-assets mode:** USDⓈ-M only; it requires cross margin.
- **Margin type:** set per symbol.
- **Portfolio margin:**
  - PM accounts trade through `papi` only.
  - Classic PM accounts keep using `fapi`/`dapi`, but with a separate user stream.
  - They are detected through `/sapi/v1/account/info` and
    `/sapi/v1/portfolio/account`.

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
adapters measure it on demo (unverified item 15).

## Stops and liquidation

**Binance:**
- **Algo stop statuses:** `NEW`, `CANCELED`, `TRIGGERING`, `TRIGGERED`,
  `FINISHED`, `REJECTED` and `EXPIRED`.
  - `EXPIRED` is a system cancel, for example after the position closed.
- **Defaults:** `workingType` is `CONTRACT_PRICE` and `priceProtect` is `false`,
  so ADR 0002 sets both explicitly.
- **Liquidation price:** `liquidationPrice` in `positionRisk`. It is `0` when
  there is none, and `ACCOUNT_UPDATE` does not carry it.
- **Order events:** a liquidation's order has client ID `autoclose-…`; an ADL
  order has `adl_autoclose`.
- **Throttling:** reduce-only and close-position orders are exempt from −1008
  throttling.

## TradingView webhooks

**Requests:**
- **Body:** a `POST` whose body is the alert's message, whole.
- **Content type:** `application/json` when the alert message is valid JSON,
  `text/plain` otherwise.
- **Limits:** a request is cancelled after 3 seconds. Only ports 80 and 443,
  IPv4 only, and only for accounts with two-factor authentication.
- **Retries:** an HTTP 5xx response other than 504 is resent after 5 s, up to 3
  times, so a receiver can see 4 deliveries. The documentation does not say
  whether a resend carries the first send's text (item 16).

**Authentication:**
- TradingView presents a TLS client certificate with subject CN
  `webhook-server@tradingview.com`, which the receiver verifies.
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
| 1 | COIN-M algo orders: their full lifecycle, `ALGO_UPDATE` on COIN-M, `clientAlgoId`, and when `/dapi/v1/order` starts refusing stops with −4120 | ALG-763 proves the algo API on demo. If it cannot carry the whole lifecycle, the Binance inverse cells block the release until Marko decides. Stops never go to the ordinary order endpoint | ALG-763 |
| 2 | Whether Binance refuses a second `closePosition` algo stop in the same direction (−4130) | A replacement bridges with a reduce-only stop for the current quantity (ADR 0002 §7). If a second `closePosition` stop is accepted, the bridge may be one | ALG-763 |
| 3 | Whether Binance's `accountAlias` is stable and the same for USDⓈ-M and COIN-M; spot `uid` with a futures-only or demo key | Mainnet arming needs a venue account ID. Elsewhere a key fingerprint stands in | ALG-759 |
| 8 | Binance `liquidationPrice` of `0` on an open position | Shown as N/A, with a reason | ALG-760 |
| 9 | Whether `userTrades` and `allOrders` return the other family's data since the integration (reports conflict) | Every query filters by symbol | ALG-764 |
| 11 | Binance `/private` user stream on demo | ALG-764 records the working route. Without one, the Binance monitoring cells block the release | ALG-764 |
| 12 | The error a portfolio-margin key gets from `fapi` | Portfolio margin is detected up front and refused | ALG-759 |
| 14 | Whether `newOrderRespType=RESULT` still returns fills on Binance | Acknowledgements are never read as fills | ALG-762 |
| 15 | How long an accepted order can stay invisible to a query by client ID, on each venue, family and environment | ADR 0002 §9's bounds apply, and the ADR says what changes if a venue exceeds them | ALG-762 |
| 16 | Whether TradingView renders an alert's placeholders again when it resends a delivery: `{{timenow}}`, `{{close}}`, and `{{time}}` at a bar's edge | A signal's ID and payload hash leave the fire time out, so a resend that renders only that again is the same delivery. One that renders a price again is a conflict and is refused, the first standing. One whose bar time moved is a new signal: an entry meets the age limit and the position already held, and an exit can close a position of its side entered since the first send, which errs toward flat | ALG-754 |
| 17 | The `{{ticker}}` and `{{exchange}}` TradingView renders on each venue's perpetual charts, linear and inverse: the `.P` suffix, `BINANCE` | A ticker is the venue's symbol of an asset the profile has settings for, or a listed perpetual's base asset, quote asset and `.P`; anything else is `unknown_ticker`. An `exchange` is optional, and one that is not the venue's name in capitals is `ambiguous_selection`. Nothing is matched loosely | ALG-754 |
| 18 | What `{{plot_0}}` or `{{plot("name")}}` renders on a bar where the plot has no value | A stop that is not a price above zero refuses the alert as `invalid_value`. Nothing is read as "no stop", which would put the profile's fallback percentage in its place | ALG-754 |
| 19 | Whether a strategy script can render a payload's ticker, times and prices exactly as the placeholders do, in the text it passes as `alert_message` | The payload is the same and is held to the same rules: a text that differs in any character is refused, or names nothing | ALG-754 |
| 20 | That `{{time}}` is a bar's opening time on every chart type, and so never later than `{{timenow}}` | A payload whose bar time is after its fire time is refused as `bar_after_fire`: nothing is executed on times that are out of order | ALG-754 |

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

**Binance:**
- [derivatives change log](https://developers.binance.com/docs/derivatives/change-log)
- [CM-UM integration notice](https://developers.binance.com/en/docs/products/derivatives-trading-coin-futures/Important-CM-UM-Integration-Notice)
- [USDⓈ-M WebSocket change notice](https://developers.binance.com/en/docs/products/derivatives-trading-usds-futures/websocket-market-streams/Important-WebSocket-Change-Notice)
- [new algo order](https://developers.binance.com/docs/derivatives/usds-margined-futures/trade/rest-api/New-Algo-Order)
- [USDⓈ-M general info](https://developers.binance.com/docs/derivatives/usds-margined-futures/general-info)
- [USDⓈ-M query order](https://developers.binance.com/docs/derivatives/usds-margined-futures/trade/rest-api/Query-Order)
- [COIN-M query order](https://developers.binance.com/docs/derivatives/coin-margined-futures/trade/rest-api/Query-Order)
- [USDⓈ-M error codes](https://developers.binance.com/docs/derivatives/usds-margined-futures/error-code)
- [USDⓈ-M leverage brackets](https://developers.binance.com/docs/derivatives/usds-margined-futures/account/rest-api/Notional-and-Leverage-Brackets)
- [COIN-M leverage brackets](https://developers.binance.com/docs/derivatives/coin-margined-futures/account/rest-api/Notional-Bracket-for-Pair)

**TradingView:**
- [webhook alerts](https://www.tradingview.com/support/solutions/43000529348-how-to-configure-webhook-alerts/)
- [webhook authentication](https://www.tradingview.com/support/solutions/43000680459-webhook-authentication/)
- [resubmission](https://www.tradingview.com/support/solutions/43000735201-webhook-resubmission/)
- [alert variables](https://www.tradingview.com/support/solutions/43000531021)
