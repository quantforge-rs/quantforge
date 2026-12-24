# Reconciliation

A live run trades on what its journal says it holds. The exchange has what
the account holds. The two part where a run is killed between an order and
its record, where somebody places, cancels or fills an order by hand, and
where a connection was down while any of it happened. So `trade run --mode
live` compares the two before its strategy is asked anything: what can mean
one thing only it mends, and anything else halts it, with what an operator
can do.

**A comparison never sends an order and never cancels one.** It changes the
run's own record, or nothing.

The reconciler (`src/engine/live/reconcile.rs`) knows the exchange and the
store by their ports alone, so an exchange added later is reconciled as
Binance is, and the same journal beside the same exchange comes to the same
on SQLite and on PostgreSQL. `tests/live_stream/drift.rs` holds that, and
[the table below](#what-comes-of-a-difference), to the code.

## When a run is compared

- **As it starts** (`start`), new or resumed, once its market's rules are
  read and before its strategy starts.
- **Once its stream is back** (`reconnect`), where the run went on
  [without it](configuration.md#following-a-live-runs-account): at its next
  poll, or before the next bar or order, whichever comes first. A stream
  that ended in the ordinary way counts, as each does within 24 hours.
- **Once an order of the run has executed that this process did not send**
  (`execution`), such as a `trade close` beside a run that goes on. One that
  executed while a run that starts waited for its stream has it compared
  again before its strategy starts.

An order never goes out ahead of a comparison that is due. One that comes
due while the run reads the balance for its exit, or while the store takes
the order's request, is made first, and the order is sized again after it. A
run asked to stop meanwhile sends nothing: the bar it decided on is not done
with, and it decides on that again as it starts again.

A dry run is not compared, since no exchange has its orders. Neither is a run
that was asked to stop: it sends nothing more, and one stopped before its
first comparison is done never starts its strategy. A stop ends a comparison
where it waits. A request on its way is not cut short, and what the
comparison then comes to is recorded. Where the exchange does not answer, or
the store does not, the run fails as it does on any request or write of its
own, with nothing sent.

## What is compared

1. **The orders.** Each order whose end the
   [order journal](storage-schema.md#the-order-journal) does not hold, the
   run's own and an operator's, is asked for at the exchange; and each order
   open at the exchange on the run's market is looked for in the journal.
   Another run's orders are that run's to settle. Where a comparison waits 2
   seconds or more for something, it reads the open orders again at its end:
   somebody may have placed one meanwhile.
2. **The position.** It is to be what the run's orders left: what its entry
   bought, less a fee paid in that, less what was sold of it since. A `trade
   close` of the run is one of its orders.
3. **The holdings**, where the run holds a position. The account is to have
   that much of the base asset, free or locked, but for less than the market
   sells. It may have more, so that alone does not say that nobody sold what
   the run holds: each sell since the run's entry, among the account's
   latest 1,000 trades on the market, is to be of an order the journal
   holds, or of one that QuantForge sent for somebody else, such as a run of
   another store, which its client ID tells.

## What comes of a difference

`adopt`: the run's position takes what the order executed. `record`: the
order journal takes what became of the order. `note`: nothing is changed.
`halt`: the run ends. Every difference is told in these words, `<order>`
being its side and its IDs, as `BUY order qf-entry-… (venue order 1001)`:

<!-- begin: drifts -->
| Class | Action | What differs |
| --- | --- | --- |
| `order_missing` | `adopt` | `<order> executed <qty>, which the run's position lacked` |
| `order_missing` | `adopt` | `<order> executed <qty>, which the run's position still held` |
| `order_missing` | `record` | `<order> is <status> at the exchange with <qty> executed, and the order journal had it <status>` |
| `order_missing` | `record` | `<order> is <status> at the exchange with <qty> executed, as the run's position has it, and the order journal had it <status>` |
| `order_missing` | `note` | `the exchange knows no <order>, requested at <time>: it was never placed` |
| `order_missing` | `note` | `the run's closed trades do not hold what <order> closed` |
| `order_unsettled` | `halt` | `<order> is still <status> at the exchange, long after it was sent` |
| `order_unsettled` | `halt` | `order <order> cannot take the exchange's report: <reason>` |
| `order_unsettled` | `note` | `order <order> cannot take the exchange's report: <reason>` |
| `order_unknown` | `halt` | `<order> is open at the exchange, and the order journal does not hold it` |
| `order_unknown` | `halt` | `<count> more orders are open at the exchange that the order journal does not hold` |
| `order_unknown` | `halt` | `<order> sold <qty> at <time>, since the run's entry, and the order journal does not hold it: what it sold may be the run's` |
| `order_unknown` | `note` | `<count> more orders sold <asset> since the run's entry that the order journal does not hold, and were not looked up` |
| `order_unknown` | `note` | `the account's latest 1000 trades on <symbol> do not reach back to the run's entry at <time>, so a sell between them that the order journal does not hold is not known` |
| `order_unknown` | `halt` | ``this process did not send <order>: a `trade close`, or another process that drives the run, sent it while the run went on`` |
| `position_mismatch` | `adopt` | `<order> executed <qty>, which the run's position lacked` |
| `position_mismatch` | `adopt` | `<order> executed <qty>, which the run's position still held` |
| `position_mismatch` | `adopt` | `the run's position held all that <order> executed, though a fee of <qty> came off it` |
| `position_mismatch` | `halt` | `<order> executed <qty>, which the run's position does not hold` |
| `position_mismatch` | `halt` | `<order> executed <qty>, and the run's journal does not hold its entry, by which to tell whether its position still has that` |
| `position_mismatch` | `halt` | `the run's position holds all that <order> executed, and what fee came off it cannot be read` |
| `position_mismatch` | `halt` | `the run's position is <qty>, but its orders left <qty>` |
| `position_mismatch` | `halt` | `the run's position is <qty>, but the account holds <qty> free and <qty> locked` |
<!-- end: drifts -->

- **One order is adopted, never two.** The position takes an order of the
  run's own where that order's execution alone explains the difference. It
  is `order_missing` where the journal had the order as open, and
  `position_mismatch` where it had its end and only the position lacked it.
  Two that a position lacks, or a buy beside a position, can mean more than
  one thing, and halt the run. So do two sells of one size where the position
  still holds one of them and neither is in a closed trade: which one it is
  cannot be told.
- **An operator's order never moves a position.** What became of one that
  `monitor place-order` left resting is recorded, and the run goes on.
- **A run that goes on is halted by an order it did not send**, though its
  position takes what that left. Somebody else acts on the run, and it
  would enter again against them. Start it again once nothing else does.
- **Ten orders are named** of those that the journal does not hold, of each
  kind, and the rest are counted.

### An order still on its way

An exchange lists an order up to 30 seconds after its request, so a lookup
that finds nothing before then proves nothing. A run asks every 2 seconds
for an order of its own that has not ended, until it has, or 30 seconds have
passed since its request was recorded. One that the exchange does not know
when it is asked after that was never placed: the run says so, and may send
it again, under the same ID, where it decides on that bar again. One that is
still open by then halts the run. An order whose request this process
recorded and then [kept back](#when-a-run-is-compared) is not waited for: it
is looked up once.

What the account holds may lag an order too, and so may its trades. A
position that differs in an amount, or whose entry's fee cannot be read, is
compared once more, 2 seconds later, before the run halts for it; and an
order sent less than 5 seconds ago is left to whoever sent it to record, a
`trade close` above all, before the run takes it.

### What an adoption writes

The run books the order as it books one it has just sent: the position
first, then its order event, for a sell the closed trade, and last the
order journal's row, each until the store takes it
([storage-durability.md](storage-durability.md#retrying)). Whatever of it
the record holds already is not written again, by the run or by a `trade
close` that comes to record the same sell after it. A closed trade adopted
counts in the run's `closed_trades:`; the order does not count in
`submitted_orders:`, since this process did not send it.

A `trade close` reads the run again as it takes its sell off the position.
Where the run has recorded another position since the close read it first,
that stands, with what the run halted for, and the close says so: the run has
taken the sell itself, or takes it as it is next compared. Whoever takes a
sell off the position writes the trade it closed. A bar that the run has
decided on since, or an error it has ended with, stands in any case.

Where the store did not say whether it took what the close saved, and the run
has recorded something else since, the run may have been started again from
that. It has the sell off its position then, and writes no trade for it, so
the close does. It writes none where another sell of the run since its entry,
or one that may have filled, can be what moved the position: a comparison
then says that the run's closed trades do not hold what the close sold. One
whose closed trade the run held before the close saved is no such sell, since
it was off the position by then.

A fee paid in the base asset comes off the position by the order's fills,
which are read from the account's latest 1,000 trades on the market. Where
they cannot be read, the position takes all the order executed and the run
stops, as it does for an order of its own. Each start that cannot read them
either halts, since the run may hold less than its position says, and the
first that can takes the fee off. Whatever else it finds, a comparison that
can read them keeps them as an order event before it changes the position,
and where no fee came off as well, since the exchange lists an account's
trades for so long only.

A position can be too large by just the fee for another reason: a sell of
that amount, which the run never recorded. What is left is the same either
way. So where no closed trade holds one such sell, the position takes that,
and the trade it closed is written. Of several, which one it is cannot be
told: the fee comes off where an order event of the entry says that its fills
were not read, and each of the sells is told of; otherwise the run halts.

## When a run halts

It fails before its strategy is asked anything more, with nothing sent, and
exits with status 1. The error names the first three differences it halted
for, each with what settles it:

```text
Error: the run's journal and its exchange differ, and the run sends nothing over that: BUY order web_1 (venue order 42) is open at the exchange, and the order journal does not hold it: cancel it with `monitor cancel-order --symbol BTCUSDT --order-id 42 --yes`, or have the journal hold it, as one to leave alone, with `monitor order-history --symbol BTCUSDT --order-id 42`
```

What the run found and could record is recorded all the same, but for the
end of an entry from before what it holds, which is an operator's to record,
as below. What it holds stays held, and a warning beside the error says so.
It names neither a close nor a restart, since a restart would halt again and
a close may sell what is not the run's: ``the run halted with a position
open, and sends no further order: settle first what its journal and the
exchange differ in, which `monitor status --symbol <symbol> --run-id <run
id>` lists as it stands``. Settle what differs, and start the same `trade
run --run-id` again. Until it is settled, each start halts again:

- **An order open that the journal does not hold**: cancel it, or have the
  journal hold it. `monitor order-history` records an order it is asked
  for, and `monitor place-order` places one that the journal holds from the
  start.
- **A sell that the journal does not hold**: if it was not the run's to
  begin with, have the journal hold it, with `monitor order-history`. If it
  was, the run's position is gone: no command writes it off, so start a new
  run, under another `--run-id`.
- **An order of the run's that has not ended**: wait for it, or cancel it.
- **An entry from before what the run holds, or sold last, that executed
  after all**: the run had passed it over, since the exchange did not know
  it, and what the run holds is right without it. Have the journal take its
  end, with `monitor order-history`: the journal's having it as open is what
  each start halts for. What it bought stays in the account.
- **A position whose entry's fee cannot be read**: start the run again once
  `monitor trades --limit 1000` lists the entry, and it takes the fee off.
  Where the entry is further back than that, `trade close --run-id` sells all
  that the run recorded, or what the account has free where that is less. On
  an account that holds more of the asset than the run, that is up to the
  fee's worth too much. The run can start again where the close leaves it with
  nothing. Otherwise its record still holds the fee, over which it halts
  again: start a new run, under another `--run-id`.
- **A position that its orders do not add up to**, or that a sell may have
  come off whose entry the journal does not hold: `monitor trades` shows what
  moved it. `trade close --run-id` sells what the account still has of it.
  Where that leaves the run with nothing, it can start again. Otherwise start
  a new run, under another `--run-id`: the rest stays in the old run's
  record, over which that one halts again.
- **A position that the account does not cover**: `monitor trades` shows what
  moved it. Put back what is missing. Or have `trade close --run-id` sell as
  much of it as the account has free, and start a new run, under another
  `--run-id`: what the account lacks stays in the old run's record, over
  which that one halts again, and no command writes it off.

## Where it is told

`monitor status` and `monitor watch` compare the live run they report as a
start of it now would, but wait for nothing and change nothing:

```text
reconciliation: drifts=1 halts=1
  order_unknown halt: BUY order web_1 (venue order 42) is open at the exchange, and the order journal does not hold it
    remedy: cancel it with `monitor cancel-order --symbol BTCUSDT --order-id 42 --yes`, or have the journal hold it, as one to leave alone, with `monitor order-history --symbol BTCUSDT --order-id 42`
last_reconciliation: start at=2026-12-23T18:04:11.204Z drifts=1 halts=1
  order_unknown halt: BUY order web_1 (venue order 42) is open at the exchange, and the order journal does not hold it
```

- **`reconciliation:`** is how the two stand now: `in_step`, the
  differences, `none` for a dry run, or `unknown` with a `reason=`, where
  the report's store or API key is not the run's, or the exchange did not
  answer for an order.
- **`last_reconciliation:`** is what the run itself last came to, and
  whether it was as it started, after a reconnect or for an execution:
  `none` where it never was compared. What it mended is in the journal
  since, and what it halted for may have been settled.

Each comparison is a row of the run's
[account log](storage-schema.md#the-account-log), and a line of its log:
what is adopted or halts the run is a warning.

## What it does not do

- **One process drives a run.** The store does not keep a second one out. A
  comparison finds what the two did to one another's position by their
  orders, after the fact. Nor does the store keep a run and the `trade
  close` beside it from writing in the same moment: the one may then undo
  what the other has just recorded of the run, or the closed trade be there
  twice.
- **An account traded by hand halts its runs.** An order that rests on a
  run's market, placed at the exchange's website, or a sell made there while
  the run holds a position, halts the run at its next start or reconnect.
  Place such orders with `monitor place-order`, record them with `monitor
  order-history`, or give the run an account of its own.
- **Holdings are compared for one run.** Two runs of one account that hold
  the same asset can each be covered by what only one of them could sell.
  Runs that share an account and a market belong in one store: a run knows
  another store's sells by their client IDs, but nothing of its open
  orders, which halt it.
- **A base asset that pays fees falls short.** Binance takes the fees of
  other trades from BNB, where the account says so, and a run on a BNB
  market then holds more than the account.
- **A sell out of its sight is told of, and halts nothing.** Of the orders
  that sold since the run's entry and that the journal does not hold, the
  newest 20 are looked up, and any more are counted in a note. Another note
  says where the account's latest 1,000 trades on the market do not reach
  back to the entry. A run that has held its position for long, on an account
  that other runs trade much, would otherwise halt at every start over what
  those runs sold. What the account holds is compared all the same.
- **`trade close` does not compare first.** It sells what the run's record
  says, as far as the account has it free.
- **A closed trade that was never written stays missing.** A run killed
  between saving a sell's position and writing its round trip does not
  rebuild that: what the position was before the sell is not known then. Each
  comparison says that the run's closed trades do not hold it, until the run
  enters again.
