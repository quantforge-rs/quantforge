# The goldens

**One frozen day of candles, and what an SMA cross in Rust made of it,
digit for digit.** QuantForge shipped that strategy until Python became
the one way to write a candle strategy, and these files are what is left
of it. The same strategy written in Python and run through the same engine
has to make the same trades, the same final equity and the same drawdown,
each compared as the text of its decimal: with no tolerance, and never as a
float. That is what the Python package promises, and these files are what
it is held to.

They are in [`tests/fixtures/golden/`](../tests/fixtures/golden/):

<!-- begin: files -->
| File | What it holds |
| --- | --- |
| `candles.csv` | The dataset: one day of one-minute candles |
| `sma_cross.json` | What the Rust `SmaCrossStrategy` made of them: its decision on every bar, every trade, the equity at every bar, the final equity, the return and the drawdown |
| `sma_cross.py` | The same strategy written in Python, which is held to those results |
<!-- end: files -->

**The two data files are frozen.** They were written once, from the Rust
strategy while it existed, and are never edited or written again:
[the goldens are frozen](#the-goldens-are-frozen).

**Where the strategy runs changes nothing.** Run where it was written, by
the `quantforge` command line or as a QuantForge server's job, over candles
read out of SQLite or out of PostgreSQL, it brings these results, digit for
digit: [the parity contract](#the-parity-contract).

## Contents

- [The run](#the-run)
- [The result](#the-result)
- [The dataset](#the-dataset)
- [What the dataset is made to show](#what-the-dataset-is-made-to-show)
- [The strategy in Python](#the-strategy-in-python)
- [Decimals in the strategy](#decimals-in-the-strategy)
- [The two files](#the-two-files)
- [Where the results come from](#where-the-results-come-from)
- [The goldens are frozen](#the-goldens-are-frozen)
- [The parity contract](#the-parity-contract)
- [What holds them](#what-holds-them)
- [Running it yourself](#running-it-yourself)

## The run

One backtest, with the cash and the fee `quantforge backtest` starts from:

<!-- begin: run -->
| What | Value |
| --- | --- |
| Market | `binance_spot` `BTCUSDT` `1m` |
| Strategy | `sma_cross` |
| `fast` | `20` |
| `slow` | `50` |
| `initial_cash` | `10000` |
| `fee_bps` | `10` |
| `close_out_at_end` | `true` |
<!-- end: run -->

The strategy is long while the average of the last 20 closes is above that
of the last 50, and flat while it is below. The run is the engine's own,
`BacktestEngine::run`, under the execution model
[`src/engine/backtest.rs`](../src/engine/backtest.rs) states: a decision
made at a bar's close fills at the next bar's open, every fill pays the
fee, and a position still open after the last bar is sold at that bar's
close.

## The result

<!-- begin: result -->
| Figure | Value |
| --- | --- |
| `initial_cash` | `10000` |
| `final_equity` | `9921.202457428483046329087897` |
| `total_return_pct` | `-0.7879754257151695367091210300` |
| `trade_count` | `15` |
| `max_drawdown_pct` | `1.8091109103945370264444945700` |
<!-- end: result -->

Every trade, in order. A bar is named by its place among the candles,
counted from zero:

<!-- begin: trades -->
| Trade | Entry bar | Exit bar | Entry price | Exit price | Quantity | PnL |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | 50 | 55 | `82659.21000000` | `82565.63000000` | `0.1208577966086294559310451913` | `-31.278582714048888961521202` |
| 2 | 128 | 155 | `81969.80000000` | `81792.07000000` | `0.1214930700652108433989985527` | `-41.488895688609872856601173` |
| 3 | 194 | 270 | `81874.38000000` | `82341.45000000` | `0.1211284312185441927974780834` | `36.684250500094290118000202` |
| 4 | 346 | 453 | `81846.53000000` | `82154.47000000` | `0.1216174077176900154584312721` | `17.505488049476583135071139` |
| 5 | 530 | 569 | `81656.50000000` | `81525.58000000` | `0.1221145996869517373007421444` | `-35.914157766299854799761850` |
| 6 | 641 | 711 | `81137.69000000` | `81215.63000000` | `0.1224532338775082393292198369` | `-10.336684016336943809134019` |
| 7 | 746 | 810 | `81266.49000000` | `81487.75000000` | `0.1221320887882826393707474833` | `7.145430674945954911191503` |
| 8 | 815 | 818 | `81487.76000000` | `81487.75000000` | `0.1218880536730258215603929777` | `-19.865986590805486770189645` |
| 9 | 820 | 850 | `81487.76000000` | `81487.75000000` | `0.1216445061703044909993547175` | `-19.826291876865224320820238` |
| 10 | 855 | 856 | `81487.76000000` | `81487.63000000` | `0.1214014453058081083454414183` | `-19.801230083167500776845476` |
| 11 | 926 | 960 | `81355.01000000` | `81092.88000000` | `0.1213563908368800491954741441` | `-51.525240359537865470510609` |
| 12 | 992 | 1077 | `81393.47000000` | `82190.83000000` | `0.1206666409910443657279672473` | `76.475584860747836620298452` |
| 13 | 1164 | 1237 | `82195.57000000` | `82379.07000000` | `0.1204186041800113146536336729` | `2.278965434804218933893293` |
| 14 | 1299 | 1348 | `82245.42000000` | `82263.44000000` | `0.1203732985730569650586974021` | `-17.633347282406741526508415` |
| 15 | 1421 | 1439, at its close | `81851.46000000` | `82253.96000000` | `0.1207374525313979114060644115` | `28.783154286492541902525935` |
<!-- end: trades -->

A fill is at its bar's open, but for the last one: the fifteenth position
was still open after the last bar, and the run closed it out at that bar's
close. A trade's PnL is the change in cash over the trade, both fees taken
off.

**The run ends four fifths of a percent down.** Its trades made about 219
on the price, and thirty fills at ten basis points cost about 298. The
files pin what the engine computes, and say nothing for the strategy.

`sma_cross.json` holds the same figures, and with them the equity at each
of the 1,440 bars and the strategy's decision on each.

## The dataset

<!-- begin: dataset -->
| What | Value |
| --- | --- |
| Candles | `1440` |
| First open | `2026-01-01T12:00:00Z`, which is `1767268800000` |
| Last open | `2026-01-02T11:59:00Z`, which is `1767355140000` |
| On the first of the two days, UTC | `720` |
| Still hours | Bars `392` to `451`, and `1098` to `1157` |
| Quiet stretch | Bars `766` to `855` |
<!-- end: dataset -->

**No exchange's data is in it.** Every number comes from a generator
written out in [`tests/golden/dataset.rs`](../tests/golden/dataset.rs), so
the candles can be made again from that file alone, with no clock and no
random source. The crate's tests make them again on every run and hold the
file to them.

**The candles are shaped as Binance writes a Spot kline,** since that is
what a store holds after `data sync`:

- a price is a whole number of cents, the market's tick, written with
  eight decimal places: `82499.72000000`;
- a volume has eight decimal places, and a trade count is on every bar;
- a bar in which nothing traded stands at the close before it, with a
  volume of `0.00000000` and a trade count of `0`.

**The decimal places are part of the data.** A price read back as
`82499.72` is the same number written otherwise, and the engine hands a
price on as it is written: in the bar a strategy is handed, and as a
trade's entry or exit price. A store or a reader that dropped the trailing
zeros would show in the thirty prices the goldens' trades copy. It would
not show in the figures the engine computes, which come out the same on
this dataset, digit for digit.

**The price rises and falls by turns under noise of its own,** between
80,800 and 82,900. A turn lasts 20 to 79 bars and moves the price by 6.00
to 17.99 a bar; a bar opens within 1.00 of the close before it, closes its
turn's slope away from its open give or take 30.00, and has wicks of less
than 15.00.

**Three times the market does something else,** each for a reason
[the next section](#what-the-dataset-is-made-to-show) gives:

- **Twice it stands still for an hour.** Nothing trades, and every bar
  stands at the close before the hour.
- **Once it is quiet for an hour and a half.** Every bar opens where the
  one before it closed, and closes at one of two prices a tick apart, on
  little volume.

**It runs from noon to noon, across two days,** and that is deliberate. A
store keeps one-minute candles in windows of a UTC day
([segment-spec.md](segment-spec.md#windows)), so the first 720 candles are
a window a store packs into a segment, and the last 720 the bars it has
not packed yet. Whoever loads the dataset through a store reads both.

## What the dataset is made to show

The dataset is chosen so that a strategy which differs from the Rust one in
a small way does not reproduce it:

- **Nothing is decided before the slow average is full.** The price rises
  at first, and on bar 49, the first the slow average is full at, the fast
  one is still above it: the first decision is to go long there, and the
  first fill is at bar 50. A strategy that averaged the closes it had so
  far would decide to go long on bar 20.
- **The bar a decision is made on counts.** A strategy that decided from
  the bars before the one it is handed is one bar late throughout.
- **Equal averages decide nothing.** From the 49th bar of a still hour the
  slow average holds that one price alone, the two averages are equal, and
  the strategy keeps the position it has, for 12 bars each time: long
  through the first hour, and flat through the second. A strategy that took
  equal averages for a reason to be long, or to be flat, makes a sixteenth
  trade.
- **Averages a hair apart do decide.** From the 49th bar of the quiet
  stretch both averages hold its two prices alone, and for 42 bars they are
  never half a cent apart. The strategy is long or flat there by a few
  ten-thousandths, the least of them a hundredth of a tick, and makes three
  trades on them. A strategy that rounded its averages to the cent, the
  market's tick, finds them equal where they are not, and makes two trades
  fewer.
- **Averages can be equal where their bars are not.** On 8 of those bars
  the two averages are equal, and not because every bar is: each window
  holds both prices, in the same proportion. A float does not always find
  them equal. A strategy that averages floats trades differently if it
  keeps running sums, if it adds its closes up anew with Python's `sum`,
  and if it sums them exactly with `math.fsum`.
- **The decision on every bar is recorded, and compared.** One float
  strategy makes the goldens' trades all the same: taking each sum as the
  difference of two running totals, it decides to be long on 18 bars where
  the averages are equal, and is long already on every one of them. Its
  result is the goldens', and its decisions are not.
- **The run ends in a position,** so the close-out, its fee and the last
  point of the equity curve are part of the result.

The Python package's tests run each of those other strategies and show
that it does not reproduce the goldens. Python's own `sum` of floats is
caught on every version, at another bar: up to 3.11 it adds one float after
another, and already finds the averages of a still hour apart; from 3.12 on
it corrects its sum, and is caught in the quiet stretch.

## The strategy in Python

[`tests/fixtures/golden/sma_cross.py`](../tests/fixtures/golden/sma_cross.py),
in full:

<!-- begin: strategy -->
```python
"""The SMA crossover, written in Python: the strategy QuantForge's goldens
hold (docs/golden-parity.md).

It is QuantForge's built-in Rust `SmaCrossStrategy`, rule for rule. The Python
package's tests run it through `run_backtest` over the frozen candles beside
this file, `candles.csv`, and hold it to what the Rust strategy made of them,
`sma_cross.json`: every decision, every trade, the final equity and the
drawdown, digit for digit.

One file with one class, as a strategy bundle carries one
(`entry = "sma_cross.py:SmaCross"`); its two windows are the bundle's
parameters.
"""

from collections import deque

import quantforge_py as qf


class SmaCross(qf.Strategy):
    """Long while the fast average of closes is above the slow one, and flat
    while it is below.

    It compares the two averages on every bar, not their crossing: while the
    fast one stays above the slow one it asks for the long position again,
    which an engine takes as nothing to do. Equal averages decide nothing, so
    the position held is kept. Nothing is decided before `slow` bars have
    closed.

    The averages are sums and divisions of `Decimal`s, in the decimal context
    of the thread the run is on. At Python's default precision the sums of an
    exchange's prices are exact, and two averages of them that differ at all
    differ by far more than a division rounds away, so the comparison comes
    out as it does in the engine's own decimal.
    """

    name = "sma_cross"

    def __init__(self, fast: int, slow: int):
        if type(fast) is not int or type(slow) is not int:
            raise TypeError("fast and slow windows must be whole numbers of bars")
        if fast < 1 or slow < 1:
            raise ValueError("fast and slow windows must be greater than zero")
        if fast >= slow:
            raise ValueError("fast window must be smaller than slow window")
        self.fast, self.slow = fast, slow
        # The closes of the last `slow` bars, the newest last.
        self.closes = deque(maxlen=slow)

    def on_bar(self, ctx, bar):
        self.closes.append(bar.close)
        if len(self.closes) < self.slow:
            return None
        closes = list(self.closes)
        fast = sum(closes[-self.fast :]) / self.fast
        slow = sum(closes) / self.slow
        if fast > slow:
            return qf.TargetPosition.LONG_ALL_IN
        if fast < slow:
            return qf.TargetPosition.FLAT
        return None
```
<!-- end: strategy -->

It is a strategy as anyone writes one: a class derived from `Strategy`
that defines `on_bar` ([python-types.md](python-types.md#strategies)). It
is one file that needs nothing but the package, and takes its two windows
by name, which is how a [strategy bundle](bundle-spec.md) carries a
strategy and hands it its parameters. The file is kept as it was written,
so it speaks of the Rust strategy as one QuantForge has.

## Decimals in the strategy

**The engine computes every figure of a result, whichever language the
strategy is written in.** A strategy only decides, so two strategies that
decide alike on every bar bring the same result, digit for digit. What has
to match between the Rust strategy and the Python one is the comparison of
two averages, on each of 1,440 bars.

**The two compute an average in different arithmetic,** the Rust one as it
was when it wrote the files:

| Strategy | An average is | Rounded to |
| --- | --- | --- |
| Rust | A division in the engine's decimal, `rust_decimal` | The 28 or 29 significant digits a 96-bit decimal holds, half to even |
| Python | A division of `decimal.Decimal`s, in the thread's decimal context | 28 significant digits, half to even, unless the context was changed |

**The quotients can differ in their last digit, and the comparison
cannot.** An exchange's prices have few digits, so their sums are exact in
both arithmetics. Two averages of such prices that differ at all differ by
at least one tick over the product of the two windows: `0.01 / (20 × 50)`,
a hundred-thousandth of a unit, and the closest two of this dataset are a
ten-thousandth apart. At these prices a division at 28 digits is right to
one part in 10²³ of a unit. Equal averages are equal in both arithmetics,
since each rounds the same exact value.

With windows of 20 and 50 no average is rounded at all: both divide a sum
of cents evenly. The tests therefore run the Python strategy at windows
that do not as well, 7 and 30, and 3 and 13, and hold it to what exact
arithmetic decides on every bar, as they held the Rust one while it was
there.

**A run neither sets nor reads the thread's decimal context**
([python-types.md](python-types.md#strategies)), so the context a strategy
computes in is one of its inputs:

- **What it has to hold is the sum of fifty prices,** which has nine
  significant digits. From nine digits up the Python strategy's result is the goldens',
  and with these windows nothing it computes is inexact. Python's
  own context has 28. At precision 9, a context that traps `Rounded` still raises,
  because the first addition discards trailing zeros from an eight-place price.
- **At eight digits every price is still held, and their sum is not.** The
  two sums are rounded apart, the strategy finds one average below the
  other where the two are equal, and it trades differently from the first
  still hour on. A strategy that needs a precision sets it itself.
- **How a context rounds has no say.** At the windows whose averages are
  rounded, 7 and 30, and 3 and 13, the comparison comes out as exact
  arithmetic's in each of Python's eight rounding modes, at 11 digits and
  at 28.
- **The engine's own figures follow no context.** They are computed in the
  engine's decimal and handed over as they are: the tests read the goldens
  back under a context of three digits that refuses to round at all.

## The two files

**`candles.csv`** is text with a line for the columns and then a line for
every candle, each ended by a line feed:

<!-- begin: columns -->
| Column | What it holds |
| --- | --- |
| `open_time_ms` | When the bar opened, in milliseconds since the Unix epoch, UTC |
| `close_time_ms` | When it closed: 59,999 milliseconds later |
| `open` | The first price of the bar |
| `high` | The highest |
| `low` | The lowest |
| `close` | The last |
| `volume` | The volume traded, in the base asset |
| `trades` | The trade count. Empty where an exchange reported none, which no line of this file is |
<!-- end: columns -->

These are the fields of the engine's `Candle`, under its names. A decimal
is written with every digit and decimal place it has, and no field is
quoted.

**`sma_cross.json`** is one JSON document, format 1:

<!-- begin: fields -->
| Field | What it holds |
| --- | --- |
| `format` | `1` |
| `about` | What the file is, for whoever opens it |
| `oracle.strategy` | The strategy that ran |
| `oracle.engine` | The engine it ran in, by its version |
| `oracle.commit` | The commit whose engine and strategy ran |
| `oracle.decimal` | The decimal arithmetic of that build |
| `oracle.written_on` | The day the file was written |
| `dataset.file` | The dataset's file, beside this one |
| `dataset.sha256` | The SHA-256 of that file: the results are of those candles and no others |
| `dataset.market` | The market the run was on: `exchange`, the product line; `symbol`; and `interval` |
| `dataset.candles` | How many candles |
| `dataset.first_open_ms` | The first candle's open time |
| `dataset.last_open_ms` | The last candle's open time |
| `dataset.first_open` | The first, as RFC 3339 |
| `dataset.last_open` | The last, as RFC 3339 |
| `strategy.name` | The strategy's name |
| `strategy.params` | Its parameters: `fast` and `slow` |
| `config.initial_cash` | The cash the run started with |
| `config.fee_bps` | The fee on every fill, in basis points |
| `config.close_out_at_end` | Whether a position left open was closed out |
| `result` | The engine's `BacktestResult`, field for field: `initial_cash`, `final_equity`, `total_return_pct`, `trade_count`, `max_drawdown_pct`, `trades` and `equity_curve` |
| `decisions` | What the strategy decided on each bar, in the engine's names: `"LongAllIn"`, `"Flat"`, or `null` where it decided nothing |
<!-- end: fields -->

**An amount is a string that holds the text of its decimal,** never a JSON
number: `"9921.202457428483046329087897"`. A time is a whole number of
milliseconds. `result` is written as
[`tests/fixtures/strategy_cases.json`](../tests/fixtures/strategy_cases.json)
writes one: a trade has the fields of the engine's `ClosedTrade`, its two
order IDs `null` since no order reached an exchange, and a point of the
curve has `open_time_ms` and `equity`. `decisions` and `equity_curve` have
one entry for every candle, in the candles' order.

## Where the results come from

<!-- begin: oracle -->
| What | Value |
| --- | --- |
| Strategy | `quantforge::SmaCrossStrategy` |
| Engine | `quantforge 0.2.0` |
| Commit | `1d38db875ce55953a361af55cd3db076aedcbeb5` |
| Decimal arithmetic | `rust_decimal 1.40.0` |
| Written on | `2026-11-16` |
<!-- end: oracle -->

**The Rust strategy was a one-time oracle.** It was the one strategy
QuantForge shipped, and it was removed when Python became the one way to
write a candle strategy (QUA-459). The results were written from it before
that, and stand on their own. The commit above still holds it, in
`src/sdk/builtin/sma_cross.rs`.

As long as the strategy was there, a test showed on every run that
`sma_cross.json` was its output and nothing else: the document the test
made from the strategy and the engine of the build under test was the file
byte for byte. That test went with the strategy, and the files stayed as
they were.

## The goldens are frozen

<!-- begin: frozen -->
| File | SHA-256 |
| --- | --- |
| `candles.csv` | `67053dbf4618e1a8155bbecad1d2709a429af180bff1c6381d3d365e4c6f8b6c` |
| `sma_cross.json` | `ea2945bc520657a4a4444e47b573151b3e53eaa3afc346096f657f7002266978` |
<!-- end: frozen -->

**The two files are never edited and never written again.** Nothing in
the repository writes them: no command, no script and no variable,
`UPDATE_SNAPSHOTS` included. The tests pin the second hash, and the second
file names the first.

**A golden test that fails is a regression in the code.** The engine, what
crosses the strategy boundary, or the strategy written in Python now
computes something else, and that is what the files exist to catch. The
fix is in the code, never in the files.

**They are not regenerated for a change that should not move a result:**
another store, another venue, the market's identity, a new version of the
decimal library, a refactoring. [ADR 0002](adr/0002-automation-architecture.md)
holds its own changes to that, and
[shared-model.md](shared-model.md#not-changing) lists the goldens among
what does not change.

**Replacing them takes the maintainer's explicit decision,** as reducing
the [parity matrix](parity/README.md#keeping-the-matrix) does. It is
recorded on this page with its reason, and the pinned hash changes in the
same commit, where a review sees it. No Rust strategy is left to write new
results from, so the decision would also have to say what the new ones are
held to.

## The parity contract

**The goldens, a run made in Python, a run the command line made and a run
a server made are one result, on SQLite and on PostgreSQL.** One test holds
that,
[`quantforge-py/tests/test_parity.py`](../quantforge-py/tests/test_parity.py),
on every pull request, in checks a merge requires.

The `quantforge` command line stores the frozen day twice, as a sync from
an exchange leaves it: in a SQLite file, and in a PostgreSQL database. On
each store the strategy above, `sma_cross.py` with its two windows, runs
three ways, which makes six legs:

<!-- begin: parity legs -->
| Leg | Its candles | Its run |
| --- | --- | --- |
| `sqlite local` | Read from the SQLite store by a `CandleReader` | `run_backtest`, in the test's own process |
| `sqlite cli` | Read from the SQLite store by the command line | `quantforge backtest --strategy` of the strategy's file, in a worker of the command's own: the interpreter `--python` names |
| `sqlite remote` | Read from the SQLite store by the server on it | A job of `quantforge serve run` on that store, in its worker: the bundle `client.backtest.submit` makes of the strategy's file, submitted twice |
| `postgres local` | Read from the PostgreSQL store by a `CandleReader` | `run_backtest`, in the test's own process |
| `postgres cli` | Read from the PostgreSQL store by the command line | `quantforge backtest --strategy` of the same file, in a worker of the command's own |
| `postgres remote` | Read from the PostgreSQL store by the server on it | A job of `quantforge serve run` on that store, in its worker: the same bundle, submitted twice |
<!-- end: parity legs -->

**Every leg is held to the frozen files, and to nothing the build under
test computes.** Each clause of the contract is a test of that file:

<!-- begin: parity contract -->
| Clause | Test |
| --- | --- |
| The files every leg is held to are the two this page pins, and the run is the one above | `test_the_frozen_files_are_the_ones_the_goldens_page_pins` |
| The encoder that names a segment here is the [segment spec](segment-spec.md#in-python)'s own, run as the spec writes it, and it gives the spec's shared cases their names | `test_the_segment_specs_own_encoder_gives_the_specs_shared_cases_their_names` |
| The day is two windows of candles, and so two segments | `test_the_frozen_day_is_two_windows_of_candles_and_so_two_segments` |
| Each store holds the dataset's candles as the text the file has, on the one product line the goldens name | `test_a_store_holds_the_frozen_candles_as_the_text_the_exchange_wrote` |
| A `CandleReader` gives those candles from each store, digit for digit | `test_a_reader_gives_the_frozen_candles_digit_for_digit_from_each_store` |
| A run made here over each store's candles decides as the Rust strategy did on every bar, and brings the result above, each amount as the text of its decimal | `test_a_run_made_here_over_each_stores_candles_is_the_goldens_digit_for_digit` |
| The command line's own run over each store's candles prints the report of the result above, each amount as the text of its decimal, of the bundle a client submits, under the same code hash | `test_the_command_lines_own_run_over_each_stores_candles_prints_the_goldens_report` |
| A job on each store brings the same result, in its files and in the summary a client reads before it downloads one | `test_a_job_on_each_store_is_the_goldens_digit_for_digit` |
| On each store the run made here and the run a server made are one `BacktestResult` | `test_a_run_made_here_and_a_run_a_server_made_are_one_result` |
| Two submissions of the same file are one bundle, under the code hash a builder on Python's own `tarfile` gives it | `test_two_submissions_of_the_same_file_are_one_bundle_under_one_code_hash` |
| What a job ran on is the frozen files and the runtime that ran them, and its identity is the one taken here of those | `test_what_a_job_ran_on_is_the_frozen_files_and_its_runtime_under_one_identity` |
| A server reads from its store the candles the reader does | `test_a_server_reads_from_its_store_the_candles_the_reader_does` |
| A job runs again from what it recorded, to the same three files | `test_a_job_runs_again_from_what_it_recorded_to_the_same_result` |
| Every leg runs one dataset, one strategy and one engine, on one Spot line | `test_every_leg_runs_one_dataset_one_strategy_and_one_engine_on_one_spot_line` |
| The two stores tell the day alike, but for which backend recorded a job | `test_the_two_stores_tell_the_frozen_day_alike_but_for_which_recorded_a_job` |
| Nothing a client reads says where a store lives or what opens it | `test_no_answer_says_where_a_store_lives_or_what_opens_it` |
<!-- end: parity contract -->

**A result is compared as text.** Every trade, the equity at each of the
1,440 bars, the final equity, the return and the drawdown are written with
`format(amount, "f")`, every digit and no exponent, and compared with the
strings of `sma_cross.json`. Nothing is compared within a tolerance, and
nothing as a float. A run made here is also held to the recorded decision
on every bar; a job's strategy runs in the server's worker, where only its
result shows.

**The command line prints a report, and the report is compared as text.**
`quantforge backtest --strategy` prints the final equity, the return, the
drawdown, the count of the trades and the last five of them, which is what
every backtest of the command line prints. Each line is held to the
strings of `sma_cross.json`; the strategy runs in a worker, as a job's
does, and the worker hands back the rows of the whole result, which the
command reads from the three [result files](result-spec.md) a server would
keep of them. Its bundle is the one a client submits of the same file,
flag for argument, and has to come out under the same code hash.

**The candles are compared as text too,** on every way they take from a
store to a strategy:

- in the store itself, where a price is the text the exchange wrote,
  `82499.72000000` with its eight places;
- as a `CandleReader` gives them, each decimal with the digits of the file;
- as the server's history gives the half of the day it has not packed yet,
  bar by bar;
- and as the two segments a job ran on, each named by the hash of its
  payload. The test packs the file's candles itself, with the encoder the
  segment spec shows in Python, and the names are the ones every job's
  provenance gives. A store or a reader that dropped a trailing zero would
  change a name.

**What a job ran on is written from the frozen files.** The test writes a
job's inputs as the protocol writes them: the bundle's code hash, from a
tar the standard library packs of the strategy's file and its manifest; the
market, the range and the two segments; the settings above; and the
runtime, which is the engine and the Python of the run itself. The SHA-256
it takes of them is the identity each job's server gave, for both
submissions and on both stores. So the identity covers the code and the
data by their hashes, the settings and the runtime, and nothing else is in
it: not the store's name, a connection, a job's ID or a clock.

**The two stores differ in one word.** A job's provenance says which
backend recorded it, `sqlite` or `postgres`, beside the job's own ID and
the time. Everything else the two stores tell of the day is compared and
found alike: the candles, the result and its three files by their hashes,
the segments, the inputs and their identity, history's plan of the day,
and the job run again.

**Nothing a client reads says where a store lives or what opens it.** The
PostgreSQL store is opened by a role made for the test, with a password
drawn for the run, and the SQLite file lies in a directory whose name is
drawn for the run as well. Neither of those names, nor the password, nor
the database's name, nor a PostgreSQL URL is in the body or the headers of
any route a client reads, in what the client shows of a job, or in what
the command line prints of its own run.

**Where it runs** ([ci.md](ci.md#the-parity-contract)):

- in `python`, on Linux, on SQLite and on PostgreSQL 18, on the oldest
  Python the package supports and the newest;
- in `wheel (ubuntu-latest)`, on SQLite and on PostgreSQL 16, with the
  wheel a release would carry;
- in `wheel (macos-latest)`, on SQLite, where GitHub gives a job no
  PostgreSQL server, when a maintainer starts it;
- in `wheel (windows-latest)`, on SQLite for the same reason, when a
  maintainer starts it.

All of them but the last two are required of every pull request. Where a job
has a server the PostgreSQL legs cannot skip: a leg that could not reach it
fails. The SQLite-only build opens no PostgreSQL store, so `postgres local`
is no leg of its run; `postgres cli` and `postgres remote` are, since a
worker and a client open no store: the binary reads the candles, and hands
them over.

**The contract outlived the Rust strategy.** It names nothing that was
built in: the strategy is the Python file, and the oracle is the frozen
files. The test passed before the built-in strategies were removed
(QUA-459) and passes after it, held to the same files.

**It is the goldens' own market, and every way a Python strategy runs.**
The legs are on Binance's Spot line, the one the files name and the one a
command stores candles of today: `run_backtest` in a process of one's own,
the command line's worker, and a server's.

## What holds them

<!-- begin: held by -->
| Test | Runs in | What it holds |
| --- | --- | --- |
| `tests/golden/main.rs` | `checks`, on Linux, and on macOS and Windows when they are started | The engine alone: the recorded decisions, played back, give the recorded result, on each Spot product line. And the pinned hash |
| `tests/golden/dataset.rs` | `checks` | The generator to `candles.csv`, and the dataset to what this page says of it |
| `tests/golden/docs.rs` | `checks` | This page to the files |
| `tests/workers/frozen.rs` | `checks`, and each `postgres` leg | A server's job over the day, in a real worker, on candles the server read from a SQLite store and from a PostgreSQL one: its summary, its trades and its equity curve, digit for digit, as the job's result files hold them, between the day read back over the history routes and a rerun that comes out the same; and every answer of the two stores alike. Its worker, which needs no Python, plays the recorded decisions back |
| `quantforge-py/tests/test_golden_parity.py` | `python` | The strategy written in Python, through `run_backtest` and as a host that embeds Python runs one: every decision, and the result digit for digit. The strategies that differ, the decimal contexts, and this page's example |
| `quantforge-py/tests/test_parity.py` | `python`, every `wheel` leg | [The parity contract](#the-parity-contract): the strategy run in Python over candles a `CandleReader` read from a SQLite store and from a PostgreSQL one, by the command line itself over each store, and as a server's job on each, all six held to these results digit for digit, their candles to the dataset, and what a job ran on to the frozen files |
| `quantforge-py/tests/test_cli_backtest.py` | `python`, every `wheel` leg | The strategy's file run by the command line itself, `quantforge backtest --strategy --python`, over candles it read from a SQLite store and from a PostgreSQL one: the report of these results, digit for digit, and the same again from a directory that holds the file beside its manifest |
| `quantforge-py/tests/test_worker_jobs.py` | `python`, every `wheel` leg | The strategy as a bundle, run by a server's worker on candles the server read from SQLite and from PostgreSQL: its trades, its equity curve and its summary, digit for digit, as the job's result files hold them |
| `quantforge-py/tests/test_cli_trade.py` | `python`, every `wheel` leg | The strategy's file driving the bot's dry run, `quantforge trade run --strategy --python`, over two and a half hours of the day on a SQLite store and on a PostgreSQL one: its decision on every bar it is handed, as recorded here, and the orders and closed trades those decisions make as a dry run fills them |
| `quantforge-py/tests/test_quickstart.py` | `python`, every `wheel` leg | The strategy of the README's quickstart, `examples/crossover.py`, which trades by the same rule under a name of its own: its run of the day through `run_backtest`, digit for digit |
<!-- end: held by -->

`checks` on Linux and `python` are required of every pull request
([ci.md](ci.md#required-checks)); macOS and Windows run when a maintainer
starts them. The crate's tests need no Python, so the engine is held to the
goldens on every platform the crate is tested on; the Python package's run
on Linux, on the oldest Python it supports and the newest, and again on each
`wheel` leg, on Linux, macOS and Windows, with the wheel a release would
carry. What needs a store runs on SQLite everywhere, and on PostgreSQL where
the job has a server: 18 in `python`, and 16 in the Linux `wheel` leg.

## Running it yourself

With the package installed ([python-package.md](python-package.md#building-it)),
from the repository's root:

```python
>>> import csv, json, sys
>>> from decimal import Decimal
>>> import quantforge_py as qf
>>> golden = "tests/fixtures/golden/"
>>> sys.path.insert(0, golden)
>>> from sma_cross import SmaCross
>>> with open(golden + "candles.csv", newline="") as file:
...     candles = [
...         qf.Candle(
...             open_time_ms=int(row["open_time_ms"]),
...             close_time_ms=int(row["close_time_ms"]),
...             trades=int(row["trades"]) if row["trades"] else None,
...             **{name: Decimal(row[name]) for name in ("open", "high", "low", "close", "volume")},
...         )
...         for row in csv.DictReader(file)
...     ]
...
>>> with open(golden + "sma_cross.json") as file:
...     expected = json.load(file)["result"]
...
>>> result = qf.run_backtest(
...     candles,
...     SmaCross(fast=20, slow=50),
...     qf.BacktestConfig(initial_cash=10000, fee_bps=10, close_out_at_end=True),
...     market=qf.MarketId("binance_spot", "BTCUSDT", "1m"),
... )
>>> def text(amount):
...     return format(amount, "f")
...
>>> text(result.final_equity)
'9921.202457428483046329087897'
>>> text(result.final_equity) == expected["final_equity"]
True
>>> text(result.max_drawdown_pct)
'1.8091109103945370264444945700'
>>> result.trade_count
15
>>> [text(trade.gross_quote_pnl) for trade in result.trades] == [
...     trade["gross_quote_pnl"] for trade in expected["trades"]
... ]
True
>>> [text(point.equity) for point in result.equity_curve] == [
...     point["equity"] for point in expected["equity_curve"]
... ]
True
```

`format(amount, "f")` writes a `Decimal` with every digit it has and no
exponent, which is the text the engine writes. `str()` is not that for every
amount: it writes a volume of `0.00000000` as `0E-8`.

The [parity matrix](parity/README.md) names these files, as ALG-383, among
the evidence for `strategy.backtest_local`: the frozen goldens reproduced
from candles stored for each venue in each store, from the command line
and from Python. [The parity contract](#the-parity-contract) runs both, on
both stores: the matrix's ALG-530.
