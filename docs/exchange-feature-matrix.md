# Exchange feature matrix

What each registered exchange supports, and how its connector fares
against the conformance suite in
[`src/exchange/conformance/`](../src/exchange/conformance/mod.rs), whose
module docs state the contract. The results below replay each exchange's
committed fixtures. The scheduled `conformance` workflow also runs the
16 checks marked `testnet` live against each testnet every day; the
6 marked `fixtures only` script faults no testnet produces on
demand, so they run against hand-written fixtures alone.

This page is generated: refresh it with
`UPDATE_SNAPSHOTS=1 cargo test --test conformance`, never by hand. To add
an exchange, see [adding-an-exchange.md](adding-an-exchange.md).

## Capabilities

| Capability | binance |
| --- | --- |
| market orders sized by base quantity | yes |
| market orders sized by quote quantity | yes |
| client order ids | yes |
| limit orders | yes |
| limit orders good till cancelled (GTC) | yes |
| limit orders immediate or cancel (IOC) | yes |
| limit orders fill or kill (FOK) | yes |
| cancel-replace, each half answered | yes |
| candles per request, at most | 1000 |
| symbol rules | yes |
| server time | yes |
| best bid and ask | yes |
| a closed candle's row may still change for | no time |
| candle stream | yes |
| account and order stream | yes |

## Conformance

| Check | Verified live | binance |
| --- | --- | --- |
| `market_data.server_time`: the exchange clock reads UTC milliseconds and never runs backwards | testnet | pass |
| `market_data.candle_normalization`: candles sit on the interval grid with `close = open + step - 1`, ascending and unique, with consistent prices on the tick grid | testnet | pass |
| `market_data.closed_bars`: only the newest candle may still be forming, and it keeps its full-interval close time | testnet | pass |
| `market_data.kline_bounds`: both window bounds are inclusive on open time, `limit` is honored, and a limit above the maximum is capped | testnet | pass |
| `market_data.kline_paging`: paging by last open + step reproduces a window exactly, decimals included | testnet | pass |
| `market_data.kline_gaps`: a window without bars is empty, and one opening before the first bar skips to the oldest | testnet | pass |
| `market_data.symbol_rules`: rule limits are positive, minimums stay within maximums, a quantity step and a price tick are present, and the smallest market quantity the rules name passes them | testnet | pass |
| `orders.lifecycle`: a market buy fills with its fills reported, reads back by both ids, is not open, refuses a cancel, shows in trades and balances, and sells back rounded to the step | testnet | pass |
| `orders.limit`: a limit buy below the market rests unfilled, reads back by both ids, is listed open, cancels by its client id and reads back cancelled; an immediate-or-cancel and a fill-or-kill buy there expire unfilled | testnet | pass |
| `orders.cancel_replace`: a resting limit order cancel-replaced answers each half: the old order cancelled and the new one resting under its client id; replacing a cancelled order fails its cancel and never tries its new order | testnet | pass |
| `orders.partial_fill`: a limit buy at the best ask for more than it offers fills in part and rests, reads back so, cancels keeping every fill, and averages no higher than its limit | testnet | pass |
| `orders.rule_violations`: an order below the minimum notional or off the quantity step fails as `rule_violation`, and the symbol rules refuse it before it is sent | testnet | pass |
| `errors.insufficient_balance`: an order beyond the free balance fails as `insufficient_balance` | testnet | pass |
| `errors.unknown_symbol`: an unlisted symbol fails as `unknown_symbol` | testnet | pass |
| `errors.unknown_order`: looking up or cancelling an order that never existed fails as `unknown_order` | testnet | pass |
| `errors.unauthorized`: credentials the exchange never issued fail as `unauthorized` | testnet | pass |
| `errors.clock_skew`: a request outside the exchange's time window is sent once more after the clock is read again, and refused again fails as `clock_skew` | fixtures only | pass |
| `errors.rate_limited`: rate-limit and ban responses fail as `rate_limited` | fixtures only | pass |
| `errors.rate_limit_backoff`: a pause the exchange asks for is waited out and a read sent again, an order answered with one fails and is never sent again, and a ban refuses every request until it ends, sending none | fixtures only | pass |
| `errors.unavailable`: an exchange refusing work it did not start is sent the request again, an order too, and refusing each time fails as `unavailable` | fixtures only | pass |
| `errors.outcome_unknown`: an exchange failing mid-request fails as `outcome_unknown`, even when its code asks for a retry, and an order is never sent again, a read at most three times | fixtures only | pass |
| `errors.malformed_response`: a response that cannot be read fails as `invalid_response` | fixtures only | pass |

## Fixtures

| Exchange | Recorded | Hand-written | Recorded from | Last recorded |
| --- | --- | --- | --- | --- |
| binance | 16 | 6 | `https://testnet.binance.vision/` | 2026-12-20 |

A recorded fixture is the transcript of a passing live run against the
testnet, replayed request for request. A hand-written one scripts a fault
no testnet produces on demand — clock skew, rate limits, outages, garbled
responses — from the exchange's documented error responses, so those
checks run against fixtures only.

## Not covered yet

- Applying the price tick to orders: the connectors place market orders
  only, so no order carries a price. The tick is checked against candle
  prices instead.
- The request-weight budget: a read that waits for the next minute once
  the minute has used 90% of the exchange's weight. A transcript states no
  weight, so the transport's own tests hold it.
- The candle stream and the account's: a transcript of requests holds no
  WebSocket connection, so the connector's own tests hold its streams to a
  local server, `data sync --transport ws` is held to the rows a sync over
  the pages stores, and a live run to what `tests/live_stream/` has an
  account's stream bring it, or not.
