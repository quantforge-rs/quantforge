# The futures monitor

**The monitor** is what follows one profile's futures account while its
service runs: it hears the account's private stream, reads the account back
from its venue whenever something asks for that and again on a timer,
records what it reads in the execution store, and says whether a position's
entries may go. This page is the contract of it. The pieces:

- the service, `automation::Monitor`, over the execution store, with
  `automation::Monitors`, one for each profile a store holds;
- what it is built on: `automation::prompt_of` and `automation::Readiness`,
  which say what an event asks for and whether entries wait, and
  `ExecutionLedger::read_back` and `ExecutionLedger::account`, which read a
  position and a closed cycle's ledger into the store
  ([execution-store.md](execution-store.md#the-ledger-service));
- what it reads through: the ports of `ports::futures`, which an adapter
  implements ([futures-venues.md](futures-venues.md#an-accounts-stream-and-its-ledger));
- `tests/execution/monitor.rs` and `tests/execution/recovery.rs`, which run
  it on a store of each backend.

It implements ADR 0002 §10 and §11 (ALG-744 in the parity matrix, QUA-204)
for the requirements [automation-requirements.md](automation-requirements.md)
lists as OBS-R042 and OBS-R047 to OBS-R057, with the decisions D05, D18 and
D20 (the automation PRD (iteration 3), pp.7 to 8 and 11 to 12).

**A monitor reads, and sends nothing.** It is handed no port that opens
exposure, and of the port that closes and protects it is left the reads
alone: whatever a monitor asked of it to close, place, replace or cancel is
refused before the venue is asked anything. It acts on no position, its
profile's own or anyone's: it records, shows and tells.

## Contents

- [One monitor, one profile's route](#one-monitor-one-profiles-route)
- [What it hears](#what-it-hears)
- [What it reads](#what-it-reads)
- [Whether entries may go](#whether-entries-may-go)
- [What is not the profile's](#what-is-not-the-profiles)
- [What it tracks](#what-it-tracks)
- [What it shows](#what-it-shows)
- [What it tells](#what-it-tells)
- [Events that come twice, late or never](#events-that-come-twice-late-or-never)
- [After a restart](#after-a-restart)
- [Leases](#leases)
- [Hosting it](#hosting-it)
- [SQLite and PostgreSQL](#sqlite-and-postgresql)
- [What was exercised](#what-was-exercised)
- [What this leaves to later stories](#what-this-leaves-to-later-stories)

## One monitor, one profile's route

A monitor is built for one profile the store kept, from the ports of that
profile's own route (`automation::MonitorPorts`): the account's stream, its
state, its orders, fills and ledger, and its stops. Its scope is the
profile's: one venue, one environment, one account and one product line.

- **Nothing else chooses a monitor's venue.** A host hands out ports by a
  profile's stored identity (`automation::MonitorVenues`), never by a
  symbol, an alert or a default. `Monitors::open` builds one monitor for
  each profile a store holds and watches the instruments of its policy's
  assets; a profile its host has no route for gets no monitor, is listed as
  unrouted, and its entries never go.
- **Ports of another line or environment are refused** as the monitor is
  built, by name: `profile main trades binance_linear demo, and its monitor
  was given the stream of binance_inverse demo`.
- **An instrument of another line is refused** where it is asked for.
- **The same symbol elsewhere is another monitor's.** A position is one
  account's one instrument on one line. The same symbol on another venue,
  another account or the other line has a monitor, a stream, a readiness
  and leases of its own, and what one of them hears, reads, holds back or
  tells is nothing to the other.

The ports are the ones a route reconciles by: a position is judged on what
its venue answers now, never on an answer another caller was given a moment
ago. On Binance that is the stream of the monitoring lane, and the account,
the orders and the stops of the protective one.

## What it hears

**An event records nothing.** Streams have no order across each other or
against a query, an event can come twice or late, and one that never came
leaves no trace. So an event only says what is to be read back, and what a
store holds of a position is what a reading made after the event answered.

<!-- begin: prompts -->
| An event of | asks for |
| --- | --- |
| a connection that came up, or came back | the whole account |
| a connection lost | nothing: entries wait until it is back |
| an order, a fill, a position, a stop, a trigger the venue refused | that instrument's position |
| a margin call | each position it names |
| funding settled | the position it names, or the whole account where it names none |
| a wallet moved by a trade or by anything else | the balances |
| an instrument's leverage or margin mode | that instrument's position |
| the account's position mode or multi-asset mode | nothing to read: entries wait until the account is proven again |
<!-- end: prompts -->

An adapter owns how its venue's stream is opened, kept and read, and hands
on each event already in the model's terms. The monitor names no venue and
keeps no state machine of one: what a venue's events differ in never
reaches it.

## What it reads

A **pass** (`Monitor::reconcile`) reads back whatever was asked for since
the last one:

- **each position an event named**, under its lease, through
  `ExecutionLedger::read_back`: its snapshot, its open orders and, apart
  from them, its stops, and of an open cycle its fills, the orders the
  venue placed itself and its ledger;
- **the whole account**, where the stream came up, an event named no
  instrument or the timer asked: the balances, every position the monitor
  follows, and the ledger of each of the profile's closed cycles whose
  accounting is not final (`ExecutionLedger::account`).

The monitor **follows** an instrument where its profile may enter it, where
the account holds something on it, whoever opened that, where the store
holds an open cycle on it, and where it has read it before.

The whole account is read **on a timer** as well, whatever the stream
brings: that reading is what finds an event that never came. It goes on
while the stream is down, which keeps the store in step and makes nothing
ready.

One thing that cannot be read holds up nothing else. It stays to be read,
and the next pass reads it again, no sooner than a few seconds later, so
that a venue that is down is not asked in a loop:

- **a position** is asked for by itself, and its entries wait until a
  reading of it succeeds, whatever an earlier reading found: its venue
  could not be asked since, or another writer is at work on it;
- **a closed cycle's ledger** is asked for with the other closed cycles',
  and the whole account is not read again for it;
- **the balances, and the list of the account's positions,** are asked for
  again as they were.

A pass that is dropped before its end, as a host that stops waiting for a
silent venue drops one, forgets nothing either: whatever it had not read is
still asked for.

<!-- begin: defaults -->
| What | Default | Where |
| --- | --- | --- |
| the whole account is read at least every | 60 s | `READ_EVERY`, `Monitor::reading_every` |
| what could not be read is read again no sooner than | 5 s | `RETRY_AFTER` |
| a reading asks its position's lease for | 30 s | `READ_LEASE_MS` |
<!-- end: defaults -->

## Whether entries may go

`Monitor::hold` answers why a position's entries are held back, or that
they may go. Whoever sends an entry asks it under the position's lease,
before the order is recorded.

<!-- begin: holds -->
| Hold | Entries wait because |
| --- | --- |
| `stream_down` | the account's stream is not connected |
| `stream_stale` | the stream is connected, and nothing has come on it for longer than its venue keeps one quiet, or its subscription has run out |
| `settings_changed` | the account's own modes changed since it was proven |
| `unreconciled` | the position was not read back since the stream came up, or since the last event that asked for it, or the last attempt to read it failed |
| `differs` | its last reading found the account and the store out of step |
<!-- end: holds -->

- **A reading counts by when it began.** One that an event overtook is no
  reading of what the event told of, and one that ends after a later one
  replaces nothing.
- **A stream that went quiet is judged by its health,** as its connector
  last knew it, against the time now: a monitor that no longer reads its
  stream finds it stale by itself.
- **`settings_changed` ends when the account is proven again**
  (`Monitor::proven`), which whoever checks an account before its profile
  arms says. Until that story, it ends with the process.
- **What holds entries back among a reading's differences:**

<!-- begin: differences -->
| Difference | Holds entries | What it is |
| --- | --- | --- |
| `unsettled_intent` | yes | an order of the store's is on its way: its executor settles it first, and nothing was read |
| `position_mismatch` | yes | the snapshot and the fills do not agree on what is held: one of them is the older |
| `manual_increase` | no | a fill by hand added to the position, and the cycle keeps it |
| `manual_reduction` | no | a fill by hand reduced the position, and the cycle keeps it |
| `unowned_position` | yes | the account holds a position that no open cycle of the profile's accounts for |
| `stop_left_open` | yes | a stop the store recorded is still open where no cycle is |
<!-- end: differences -->

A monitor's word is its process's: nothing of it is kept in the store, so
another process does not read it, and a process that starts holds
everything back until it has read ([After a restart](#after-a-restart)).

## What is not the profile's

ADR 0002 §10: a profile owns the cycles its own entries opened, and there
is no adopt command in this release.

<!-- begin: ownership -->
| Ownership | The position | The monitor |
| --- | --- | --- |
| `flat` | holds nothing, and no cycle is open | reads it, so that an entry finds a reading to go by |
| `owned` | is of an open cycle of the monitor's own profile | reads it back into the store |
| `other_profile` | is of an open cycle of another profile of the same account | shows its snapshot, and writes nothing: that profile's monitor reads it back |
| `unowned` | is held, and no cycle of the store's is of it: opened by hand, or by something else | shows it, with the stop that covers it where one does, and writes nothing |
<!-- end: ownership -->

`other_profile` and `unowned` are **read-only**: the position is shown with
every figure the venue gave, holds its instrument's entries back
(`differs`), and nothing of QuantForge's closes, protects or changes it.

A change by hand to an **owned** position keeps it owned. An addition and a
reduction are recorded with the cycle, each fill once, and are the cycle's
own from then on. A close by hand ends the cycle, with the reason `manual`.
A stop its operator placed that covers all that is held makes the position
`protected_by_operator`; one that is gone leaves it `protection_unknown`
until its protector decides (ALG-746).

## What it tracks

<!-- begin: tracked -->
| What moved | The reading records | The outbox is told |
| --- | --- | --- |
| an order of the store's: new, partly filled, filled or refused | nothing of its own: the order is its executor's to settle, and the position is not read until it is | `order_settled`, by its executor |
| an order that is none of the store's | nothing: it is counted in the view | nothing |
| an addition or a reduction by hand | the fill, with the cycle | `position_changed` |
| a stop that triggered and filled | the stop's report, and the fill of the order it became | `cycle_closed`, reason `stop_loss` |
| a close an exit signal asked for | the fills that took the last of it | `cycle_closed`, reason `exit_signal` |
| a close by hand | the fills that took the last of it | `cycle_closed`, reason `manual` |
| a liquidation, or a deleveraging | the venue's own fills | `cycle_closed`, reason `liquidation` or `adl` |
| a stop cancelled, moved or replaced, where that moves the cycle's protection: to the other owner's stop, or to none | the stop's newest report where it is the store's own, and where the cycle's protection then stands | `protection_changed` |
| a stop moved or replaced, where the cycle's protection stands as it did: an operator's stop at another price, or another stop of the operator's that covers the position | nothing: the view shows the stop that covers it now | nothing |
| an instrument's leverage or margin mode | nothing in the store: the snapshot shown has the new leverage, margin and liquidation price | `settings_changed` |
| the account's position mode or multi-asset mode | nothing | `settings_changed` |
| a margin call | nothing in the store: each position it names is read again | `margin_call` |
| the connection | nothing | `stream_lost`, `stream_restored` |
<!-- end: tracked -->

A cycle closes only where the snapshot and the fills agree, and what it
made stays provisional until its ledger settled
([execution-store.md](execution-store.md#the-ledger-service)).

## What it shows

`Monitor::view` is the account as the monitor last read it
(`automation::AccountView`), for a status command, a notifier and an
orchestrator to read. None of them is needed for it to be taken.

- **The account:** whose it is, by venue, environment, account and product
  line; how its stream stands, and whether it is stale; its wallets and
  margin pools, with the time they were observed.
- **Each position** (`automation::PositionView`), by symbol, whoever's it
  is: its ownership; the venue's snapshot, with the side, the size in the
  line's unit, the average entry price, the mark price, the notional, the
  margin, the leverage and the margin mode, the liquidation price, what it
  has not realized, and the time it was observed; where an owned cycle's
  protection stands, and the stop that covers it, with its trigger price
  and the price it triggers on; the open orders and stops, and those that
  are none of the store's; what its last reading found to differ; what its
  cycle made so far; when that reading began; why a later one failed; and
  why its entries are held back now.
- **Units and times.** A quantity carries its unit, base quantity or
  contracts; an amount carries its asset; a time is UTC milliseconds. What
  the held positions have not realized is totalled for each settlement
  asset apart, never across them, and a position whose venue reported none
  is counted beside the total, never as nothing.
- **A liquidation price the venue gave none of stays without one,** with
  the venue's reason: it shows as `N/A (the venue reports none)`, and is
  never estimated.
- **Anything but no hold marks a position's figures as possibly behind the
  account.** A figure is never cleared or zeroed for being old: it keeps
  the time it was observed.

## What it tells

What happened is told to the event outbox
([execution-store.md](execution-store.md#incidents-and-the-outbox)), each
event once under its key. A notifier delivers them (ALG-749).

<!-- begin: tells -->
| Event | Told when | Written | Its facts |
| --- | --- | --- | --- |
| `stream_lost` | the account's stream was lost | by the monitor | `at_ms`, `losses`, and `loss`, the stream's own word on why |
| `stream_restored` | the stream came back | by the monitor | `at_ms`, and `lost_at_ms` and `down_ms` where this process saw it go |
| `position_differs` | two readings in a row found a position out of step, in a way that holds entries | by the monitor | `differences`, `since_ms`, and `side`, `size` and `unit` of what is held |
| `position_in_step` | a reading found such a position in step again | by the monitor | `since_ms` |
| `position_changed` | a fill by hand that the cycle keeps was recorded | with the fill, in the reading's write | `change`, `trade_id`, `side`, `quantity`, `unit`, `price`, `time_ms` |
| `cycle_closed` | a cycle closed | with the cycle, in the reading's write | `reason`, `side`, `closed_at_ms`, `accounting`, `settle`, and `gross`, `fees`, `funding` and `net` as far as each is known |
| `protection_changed` | a held cycle's protection moved | with the cycle, in the reading's write | `from`, `to` |
| `accounting_final` | what a closed cycle made became final | with the cycle, in the reading's write | `accounting`, `settle`, `gross`, `fees`, `funding`, `net` |
| `settings_changed` | a leverage, a margin mode or one of the account's modes changed on the venue | by the monitor | each of `leverage`, `margin_mode`, `position_mode` and `multi_asset_margin` that the event named |
| `margin_call` | the venue warned that positions are near liquidation | by the monitor | `instruments` |
<!-- end: tells -->

- **Each is told once under its key,** which is unique within its account
  and product line: `cycle/<cycle>/closed` and
  `cycle/<cycle>/accounting_final`, since a cycle closes once and a final
  figure is never replaced; `cycle/<cycle>/protection/<state>/<time>`, by
  the time of the reading that moved it, since a cycle can come to a state
  again; `trade/<symbol>/<trade ID>/<change>`, by the venue's own ID for
  the trade; and `monitor/<profile>/<event>/<symbol>/<time>` for what a
  monitor saw, with `account` in the symbol's place where it is of no one
  instrument.
- **An amount is the exact text its record holds,** and a figure nobody
  knows is left out of an event, never written as nothing.
- **`protection_changed` tells of the protection's state, never of a
  price.** Its `from` and `to` always differ. A stop that is the
  operator's is not kept in the store, so one that moves and still covers
  the position, or that another of the operator's takes the place of,
  leaves the cycle as it was, writes nothing and tells nothing: the view
  shows the stop that covers it now. Whether such a move is
  warned of, as against the liquidation price, is the protector's
  (ALG-746).
- **One difference is not told at once.** A snapshot read a moment before
  the fills it is compared with differs from them, and the next reading
  finds them agreed. The first reading holds the entries back; the second
  in a row tells the outbox.
- **A monitor that cannot tell goes on.** An event the store did not take
  is warned of in the log: a notification lost is no reason to stop reading
  an account. What a reading tells is written with what it records, so it
  is told exactly where that was recorded.
- **A first connection is not told:** the loss and the restoration of a
  connection both are (ADR 0002 §11), and every loss is, a connection its
  connector gave up to open the next among them.

## Events that come twice, late or never

Nothing is ordered across streams, and nothing here invents an order.

- **Twice.** The same event again asks for the same reading again, which
  finds nothing new: a fill is recorded once, by its venue's trade ID, and
  an order and a stop are known by the venue's own IDs. What the outbox is
  told of a setting or a margin call is keyed by the venue's time for the
  event, so the same one is told once.
- **Late, or out of order.** An event is weighed only against the reading
  that began after it was received. A stop's report older than the store's
  own replaces nothing, and the stop it shows waiting covers nothing.
- **Never.** The timer's reading finds it.
- **A cancel that races a fill, and a stop that races an exit.** What
  happened is what the fills say beside a snapshot that agrees with them:
  the cycle closes by the fill that took the last of it, whichever order it
  was of, and a stop that triggered closes nothing by itself.

## After a restart

**A process that starts knows nothing, and holds everything back.** Its
stream is down, so every entry waits; once it is up, every position waits
for a reading that began after it came up. The whole account is read then,
and whatever moved while nothing ran is found by that reading: a stop that
triggered, a position changed or closed by hand, funding that was settled.
The same holds after every reconnect.

**What a restart reads from is in the store already:** each open cycle
with the operation that opened it, its orders by the client IDs they were
sent under and the venue's IDs for them, a stop's last report and the order
it became, every fill by its trade ID, every ledger entry by its kind and
ID, and the closed cycles whose accounting is not final. A reading asks its
venue for a cycle's history from a little before its first fill and tells
what the store holds already by those IDs, so no cursor of the stream is
kept, and none is needed: nothing is decided on where a stream stopped.

No step of the store's schema came with the monitor.

## Leases

A reading writes under its position's lease, as every writer does. The
monitor takes the lease for one reading and gives it back as soon as that
has ended. A position another writer holds is not read: it stays to be
read, its entries wait, and the next pass asks again.

A monitor's holder name is its own, shared with no other writer: giving a
lease back would take it from whoever held it under the same name.
`Monitors::open` gives each of its monitors the host's name with a number
after it.

## Hosting it

A host builds the monitors and runs them beside what sends orders:

1. it opens each profile's route, once its credentials are proved to open
   that profile's account
   ([automation-policy.md](automation-policy.md#the-way-to-an-account));
2. it opens the monitors over its store, with a clock the ports time what
   they read by, and a holder name that is the monitors' own;
3. it runs `Monitors::follow` until it stops, on a thread of its own: a
   monitor blocks on its store between its requests to the venue.

The command that does so arrives with the service that hosts the webhook
route and the executor. Until then the monitor is a library service, as the
inbox is.

## SQLite and PostgreSQL

The monitor reaches its store through the execution store's port alone, so
it behaves alike on both: a reading is one unit, applied whole or not at
all, and what it tells is in that unit. The monitor's own tests and every
recovery scenario run on a SQLite file and, where
`QUANTFORGE_TEST_POSTGRES_URL` names a server, on a PostgreSQL database.

## What was exercised

- **`tests/execution/monitor.rs`,** on both stores, against an account
  played in memory: a monitor that starts; a position that is nobody's,
  shown read-only, told once it stands and once it is gone; a position
  reduced and then closed by hand, and one sold through flat, with the
  stop over what is left; an operator's stop that protects a cycle, is
  moved and is taken away; a stream lost, with what moved meanwhile read
  back after it is restored; a stream gone quiet; a venue that is down and
  a position another writer leases; a position that was ready and whose
  next reading fails; a closed cycle's ledger that could not be read; a
  pass given up before the positions were listed and inside one position's
  reading; the same symbol on two accounts, and the two lines of one
  account; and the monitors of a store's profiles followed together, read
  on their timer with no event.
- **`tests/execution/recovery.rs`,** on both stores, through a profile's
  own route to a venue played on this machine: every scenario of
  [`binance_futures_recovery_cases.json`](../tests/fixtures/binance_futures_recovery_cases.json),
  which an independent model wrote, each event heard and each position read
  back by the profile's monitor, and what it told the outbox held to what
  the store then holds. The futures conformance gate carries the same lives
  for `futures.monitoring` ([futures-conformance.md](futures-conformance.md)).
- **Not yet, and owed:** a monitor on Binance's futures demo.
  `tests/policy/stream.rs` has the test: under an account's keys it opens
  each line's stream through the profile's own route, reads the whole
  account back and sends no order
  ([CONTRIBUTING.md](../CONTRIBUTING.md#running-the-e2e-tiers)). It needs
  those keys and the maintainer's word, and has not run.

## What this leaves to later stories

- **Whoever sends an entry asks the monitor first** (ALG-745): nothing in
  the ledger refuses an entry for a hold, since a hold is a process's word
  and not the store's.
- **What is done about a position's protection** (ALG-746): the monitor
  records where it stands and tells when it moves, and repairs nothing.
- **Proving an account again after its modes changed, and routing by a
  stored profile** (ALG-750, ALG-767): `Monitor::proven` is what they call.
- **The command that hosts the monitors** (ALG-752), and a status command
  over the view (ALG-753).
- **Delivering what it tells** (ALG-749).
- **A mark of how far a cycle's history was read.** A monitor that runs
  reads a cycle from its first day on, so its fills and ledger entries are
  in the store long before a venue stops keeping them; the accounting of a
  cycle held for longer than that is still derived with `history_expired`.
- **A stop of the store's left open on an instrument the monitor does not
  follow** is not found after a restart: it is found where its instrument
  is one the profile may enter, or holds something.
- **Drills against a real venue's outages** (ALG-748).
