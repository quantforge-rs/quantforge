# The execution store

The **execution store** is where automated trading keeps what it was asked,
what it decided and what it did: the signal inbox, the operations, the
ledger of intents, orders, fills, position cycles, the venue's own ledger
entries and margin reservations, the incidents, the event outbox, and the
leases that say who may act on a position. This page is its contract: what a store keeps, the one kind of
write it takes, the order that write is checked in, who holds a lease, and
what is never deleted. It is what the webhook route
([webhook-admission.md](webhook-admission.md)) and the entry
executor (ALG-745) are written against, and it stands without them: the
`ExecutionStore` port, `automation::ExecutionLedger` over it, and the shared
cases of
[`tests/fixtures/execution_cases.json`](../tests/fixtures/execution_cases.json).
`tests/execution/docs.rs` holds this page to the code and to those cases.

It implements ADR 0002 §2 (leases and activation), §5 (one unresolved
entry, no pyramiding, no reversal), §9 (signals and unknown outcomes) and
§15 (the store) for the requirement
[automation-requirements.md](automation-requirements.md) lists as OBS-R007
with the decisions D06, D09, D14, D16 and D23 (the automation PRD
(iteration 3), §7 on p.13). The tables are
[storage-schema.md](storage-schema.md)'s, schema 10, with the ledger
entries and each cycle's accounting of schema 14 (ADR 0002 §12, ALG-764);
what every backend is held to is
[storage-conformance.md](storage-conformance.md#the-execution-store)'s; and
a store copied into another is
[storage-migration.md](storage-migration.md)'s.

## Contents

- [Whose record it is](#whose-record-it-is)
- [Three identities](#three-identities)
- [The records](#the-records)
- [The unit](#the-unit)
- [The inbox](#the-inbox)
- [Operations](#operations)
- [Leases](#leases)
- [Activation](#activation)
- [Slots](#slots)
- [Reservations](#reservations)
- [Ledger entries and accounting](#ledger-entries-and-accounting)
- [Incidents and the outbox](#incidents-and-the-outbox)
- [The ledger service](#the-ledger-service)
- [What a store keeps for good](#what-a-store-keeps-for-good)
- [Waits, commits and failures](#waits-commits-and-failures)
- [The shared cases](#the-shared-cases)
- [What this leaves to later stories](#what-this-leaves-to-later-stories)

## Whose record it is

Every record carries its **scope**: the venue, the product family
(`spot`, `linear` or `inverse`), the environment, the account, and the
profile where one acts. A profile acts on futures only, so a Spot record
names none. A store keeps the records of the one environment it is bound
to ([storage-schema.md](storage-schema.md#the-stores-record)), and of none
before it is bound: a unit, an operation or a lease of another environment
is refused, and nothing of it is written.

The scope is part of what each record is known by, as far as its kind
goes. A signal and its intent are known within their **profile**: the same
signal ID under two profiles is two signals, on one account as on two. An
order, a fill, a ledger entry, an incident and an event are known within
their **account**, the venue, the family, the environment and the account
itself, by a key that already says whose it is: a client order ID carries
its profile's own tag, an event's key names the profile or the operation
it tells of, and a fill is the account's trade, as a ledger entry is the
account's money. Two profiles of one account therefore never hold two
orders under one client order ID or two events under one key: the second
finds the first. An operation, its reservation and a cycle are known
by the number the store gave the operation.

For Spot the account is the fingerprint of the API key in use, as a run's
is ([storage-schema.md](storage-schema.md#identities)): it identifies the
key, not the account. Under another key of the same account,
`monitor status` lists none of the first key's open replacements and
`monitor replace-order` resumes none of them, so the order's next change
starts a new operation. Settle a key's open replacements, which
`monitor status` lists, before trading the account under another key.

So what two venues share never meets: a profile named `main` that trades
`SOLUSDT` on each has two inboxes, two positions, two leases and two margin
pools, and an alert sent to both, byte for byte, is two signals, with the
same event keys and the same trade IDs kept once for each.

## Three identities

Three things are identified, each by its own key, and none stands in for
another:

- **A signal** is known by its profile and its ID, with the hash of its
  canonical payload ([signal-payload.md](signal-payload.md)). That alone
  decides whether a delivery is new, the same one again, or another payload
  under the same ID, whatever became of any position since.
- **An operation** is one action that changes something on an exchange: an
  entry, a close, a stop, a change of leverage, a Spot replacement. The
  store numbers it, and its number is in every client order ID it sends.
  It may come from a signal or from a command, and needs neither a signal
  nor a futures position.
- **A position cycle** is one owned position from flat back to flat. It is
  numbered as the operation that opened it. An intent and an operation
  name the cycle they belong to beside their own identity, never as part
  of it, so a retry, a late delivery or a restart never makes a second
  admission out of one signal.

## The records

A record is one JSON document that names its format, kept in the table of
its kind beside the columns the document decides. Every decimal in it is
exact text, scale included. The kinds, the tables that keep them, and the
format this build writes and reads:

<!-- begin: record kinds -->
- `signal`: `signal_inbox`, format `1`. A signal in its profile's inbox:
  the signal, its canonical payload, when it arrived, and what it was
  judged to be.
- `operation`: `execution_operations`, format `1`. One numbered action:
  its kind, the key it was asked for under, its instrument, the signal and
  the cycle it belongs to, and, for a Spot replacement, the orders.
- `intent`: `execution_intents`, format `1`. An admitted signal's intent:
  the entry or the exit, its state, the policy it was admitted under, each
  order sent for it, the operation that carries it out and its cycle.
- `order`: `execution_orders`, format `1`. One order of an operation: its
  client order ID, recorded before its request is sent, and what was
  learned of it since.
- `fill`: `execution_fills`, format `1`. One fill as its venue reported it,
  recorded once.
- `cycle`: `position_cycles`, format `1`. One position cycle: its side, its
  protection, how it closed, and its realized PnL once any of it is known.
- `ledger_entry`: `execution_ledger_entries`, format `1`. One entry of a
  venue's income records or transaction log, funding, a fee, realized PnL
  or a transfer, as the venue recorded it, with the cycle it was counted
  to. Recorded once.
- `reservation`: `margin_reservations`, format `1`. The margin and the risk
  an entry holds until its order has ended.
- `incident`: `execution_incidents`, format `1`. What halts entries until
  an operator has looked.
- `event`: `outbox_events`, format `1`. One thing to tell, and whether it
  was told.
<!-- end: record kinds -->

`signal_deliveries` holds no record of its own: it is the note of every
delivery, the first of a signal and each one after it.

A document of another format is refused where it is read, never guessed
at. So is a row whose columns no longer say what its document says: the
columns are there to find and to list rows by, and the document is the
record. A row QuantForge wrote always agrees; one that does not was
changed behind the store's back.

The stored form of a reservation, as an example: the fixture's
`reservation-16`, written here over several lines:

<!-- begin: record example -->
```json
{
  "format": 1,
  "scope": {
    "venue": "Binance",
    "category": "Linear",
    "environment": "Demo",
    "account": {
      "KeyFingerprint": "00000000000000a1"
    },
    "profile": "main"
  },
  "operation": 2,
  "instrument": {
    "exchange": "BinanceLinear",
    "symbol": "SOLUSDT",
    "settle": "USDT"
  },
  "pool": {
    "Asset": "USDT"
  },
  "margin": {
    "amount": "205.18548",
    "asset": "USDT"
  },
  "risk": {
    "amount": "149.9274",
    "asset": "USDT"
  },
  "reserved_at_ms": 1792454404000,
  "released": null
}
```
<!-- end: record example -->

A record changes only into the same record, moved as its kind allows:

<!-- begin: successor rules -->
- `signal`: judged once, from `received` to `admitted`, `rejected` or
  `noop`; the signal, its payload and when it arrived never change.
- `operation`: its number, scope, kind, key, instrument and signal never
  change; a cycle, once named, is never replaced; a replacement's replaced
  order never changes, its replacing order keeps its client order ID and,
  once it is known, the venue's ID, and its state moves only as the parity
  matrix's `spot_replace` machine allows.
- `intent`: its state moves along the matrix's `signal_intent` machine or
  stays; the policy it was admitted under never changes, its attempts are
  only added to, and a cycle, once named, is never replaced.
- `order`: its identity never changes, and nothing it had learned is taken
  back: a venue ID, an unknown outcome, a refusal, the venue's report. A
  final report, of an order that can fill no more, is not replaced by one
  that says the order is still working, which is an older one arriving
  late.
- `fill`: never replaced.
- `cycle`: its number, position, profile, side and opening never change;
  its protection moves along the matrix's `futures_position` machine or
  stays. Its PnL is written as it is then known while it is provisional,
  and once it is final it is neither replaced nor taken back, as the
  matrix's `accounting` machine has it.
- `ledger_entry`: never replaced.
- `reservation`: released once, and otherwise unchanged.
- `incident`: cleared once, and otherwise unchanged.
- `event`: its delivery ends once, `delivered` or `outcome_unknown`, and
  what it tells never changes.
<!-- end: successor rules -->

The words a column spells a state with:

<!-- begin: state words -->
- signal states: `received`, `admitted`, `rejected`, `noop`
- order phases: `recorded`, `outcome_unknown`, `acknowledged`, `refused`,
  `reported`
- accounting states: `provisional`, `final`
- reservation states: `held`, `released`
- release reasons: `opened`, `not_opened`
- incident states: `open`, `cleared`
- incident kinds: `unsettled_entry`, `protection_failure`, `second_writer`
- delivery states: `pending`, `delivered`, `outcome_unknown`
- operation kinds: `entry`, `close`, `stop`, `leverage`, `spot_replace`
- event kinds: `signal_admitted`, `signal_rejected`, `signal_noop`,
  `signal_conflict`, `order_submitted`, `outcome_unknown`, `order_settled`,
  `incident_opened`, `incident_cleared`, `stream_lost`, `stream_restored`,
  `position_differs`, `position_in_step`, `position_changed`,
  `cycle_closed`, `protection_changed`, `accounting_final`,
  `settings_changed`, `margin_call`
<!-- end: state words -->

An order's phase is what is known of it, the most telling first: `reported`
once the venue has reported the order itself, else `refused`, else
`acknowledged` once it has a venue ID, else `outcome_unknown` once its
request ended with no answer, else `recorded`.

A cycle's accounting is the status of its PnL (ADR 0002 §12): no word while
none is recorded, `provisional` while a figure is pending or the venue's
records can still change, and `final` once they cannot. A ledger entry's
kind is spelled `funding`, `fee`, `realized_pnl` or `transfer`, and any
other kind with the venue's own name for it.

## The unit

A store takes one kind of write, the **unit**: everything one step
changes, applied whole or not at all, in one transaction that begins and
ends inside the call. No transaction is ever open while an exchange is
asked anything: a step that needs the exchange is two units with the
request between them, and what the first one recorded is what a process
that dies in between leaves for the next to find.

A unit holds:

- **a delivery**, where it records one: the signal as the delivery brought
  it, and the event to tell if it conflicts;
- **changes**, each a record and what it expects to find where it writes:
  no record, or the revision of the record it replaces. A record's first
  write stands at revision 1, and each replacement at the next;
- **a fence**, where it changes a position: the position, the holder and
  the token of the [lease](#leases) it is written under;
- **a pool's revision**, where it reserves or releases margin: the revision
  its writer read the [pool](#reservations) at;
- **the time** of its writer's clock, which the store stamps its rows with
  and decides nothing by.

A unit is refused, before the store reads anything, when it is not one a
store applies:

- it changes nothing;
- it first records a signal or an operation by a change, or replaces a
  fill or a ledger entry: a signal is first recorded by its delivery, an
  operation by being numbered, and a fill and a ledger entry once;
- it changes one record twice. One record is what a store knows under
  one key, not what carries one name: two accounts' signals of one name
  are two records, which one unit may change, and one event key under two
  profiles of an account is one;
- it changes a record that is part of a futures position, an intent, an
  order, a fill, a cycle, a ledger entry that names an instrument or a
  reservation, without that position's lease, under another position's
  lease, or it changes two positions. The one exception is an intent's
  first write, which admission makes and which holds no lease, since
  nothing is sent for an intent until it is changed. A ledger entry that
  names no instrument, a transfer among them, is part of no position;
- it reserves from two pools, changes a reservation without naming its
  pool's revision, or names one and changes none;
- it admits a signal without recording its intent, or first records an
  intent anywhere but in the unit that admits its signal, as `admitted`. A
  signal and its intent are paired by their scope and the signal's ID, so
  the intent of another account's profile of the same name is not it;
- its delivery's conflict event is not a signal conflict of the same
  profile;
- it gives its position two unresolved entries or two open cycles.

Then the store decides it, in this order, and the first check that fails
is the one answered:

<!-- begin: decision order -->
1. `refused`: a record of another environment than the store's, or any
   record on a store bound to none.
2. `fenced`: the unit names a lease that is not its writer's any more, or
   the store is not active.
3. `duplicate` or `conflict`: the unit's delivery is of a signal the inbox
   already holds. The delivery is noted, a conflict is told to the outbox
   once for each payload, and nothing else of the unit is applied.
4. `stale`: the pool does not stand at the revision the unit names.
5. `stale` or `refused`: each change, in the unit's order. It is stale
   where it does not find what it expects, and refused where it is no
   successor of the record it found.
6. `refused`: a change would take a slot of its position that another
   record holds.
7. `applied`: everything is written.
<!-- end: decision order -->

The answers:

<!-- begin: answers -->
- `applied`: every change was written, with the delivery if there was one.
- `duplicate`: the delivery is one the inbox already holds, with the same
  payload. The answer carries the signal as it was recorded and judged.
- `conflict`: the delivery brought another payload under a recorded
  signal's ID. The answer carries the signal recorded, unchanged.
- `stale`: nothing was written. The answer names the record and the
  revision it stands at, or that there is none, or the revision the pool
  stands at. The writer reads again and decides again.
- `fenced`: nothing was written. Nobody holds the position's lease; or it
  is another holder's, named with its token; or the store is not active at
  the epoch the lease was granted under.
<!-- end: answers -->

A refusal is an error, `invalid_argument`, and writes nothing either. The
difference is in who is at fault: `stale` and `fenced` are what two honest
writers come to when one gets in first, and a refusal is a unit no writer
should have built.

Compare-and-swap on the revision is what makes two workers safe: of two
that read an intent at revision 1 and each write its successor, one is
applied and the other is told the intent stands at revision 2. It is also
what makes a lost answer safe: a writer that never learned what became of
its unit sends it again, and is told `duplicate` for a delivery, or `stale`
with the revision its own write left, where it finds its own record.

## The inbox

Every authenticated delivery is recorded. The first of a signal writes its
record; the unit may also judge it in the same write, which is how an
admission is one transaction: the signal as `admitted`, its intent, and the
event that tells of it, all there or none.

- The same ID with the same payload hash again is a **duplicate**. Nothing
  is done twice: the answer is the first delivery's record, whatever it
  came to, admitted, rejected or still waiting.
- The same ID with another payload hash is a **conflict**
  (the refusal `conflict` of [signal-payload.md](signal-payload.md)). The
  delivery's note keeps the payload it brought, the outbox is told once for
  each such payload, and the signal recorded is unchanged.
- A delivery may be recorded as `received` and judged later, once, by a
  change that names its revision. A signal is `admitted` in the unit that
  records its intent, `rejected` with its refusal and its message, or
  `noop` with a note of why it asks for nothing. Received signals are
  listed oldest first.

The inbox records the profile the route selected, never the route's token
(ADR 0002 §15). A signal ID is deduplicated for as long as the store
lives, since nothing in it is deleted, and in a copy of the store too.

## Operations

`begin_operation` numbers an operation. Asked again under a key the account
already recorded, it answers the operation that key names, as it stands
now, and numbers nothing: a key names one operation of its account for
good, and the same key asked for another kind, instrument, signal or
replaced order is refused. An operation asked for without a key is always
a new one. The executor's keys for a signal's operations are
`sig/<profile>/<ordinal>/<signal ID>`.

The number is the store's, across every venue and account in it, and
client order IDs carry it
([shared-model.md](shared-model.md)): layout 1 is
`qf1-<owner tag>-<epoch>-<operation>-<leg><attempt>`. An order's identity
is recorded, under the position's lease, **before** its request is sent,
and a client order ID is recorded once in an account, so no order is ever
sent under an ID another carries.

A **Spot replacement** (amend, or cancel and replace; ALG-766) is an
operation with no signal, no profile and no position. It names the order
it replaces and, once chosen, the order that replaces it, by client order
ID and by the venue's ID once learned, and it has the parity matrix's
`spot_replace` states. Replacements whose outcome is open, `pending` or
`outcome_unknown`, are listed for whoever resumes them.

`monitor replace-order` records one, through the ledger service's
`replace_spot` below, on a store whose commits are kept, and `monitor
status` lists the open ones of its account on its market. Each state says
one thing wherever it is shown:

- `pending`: recorded, and the venue's answer not read yet;
- `accepted`: the original is cancelled and the new order placed, or,
  where the original's fills already met the new quantity, what was left
  of it cancelled and nothing placed;
- `partially_applied`: one half took effect and not the other, as where
  the original was cancelled and the new order refused, or never placed
  because what the original filled was not read back: nothing rests, and
  what the original filled stands;
- `rejected`: neither took effect: the cancel failed, as it does for an
  order that filled or closed meanwhile, or the change was refused, and
  the original stands as the venue reports it;
- `outcome_unknown`: a request ended with no answer, and the lookups by
  client order ID since have not settled it. Nothing is sent again: the
  next `replace-order` of the same order resumes the replacement, and
  asks the venue before anything else.

A replacement gives up the original's place in the queue: the new order
rests behind every order already at its price. One that goes as a cancel
and then a new order, because the original has filled in part or the venue
has no cancel-replace, leaves nothing resting between the two. Nothing
promises a request reaches the venue exactly once: an unanswered one is
looked up, never sent again, and stays `outcome_unknown` until a lookup
settles it.

**One replacement of an order runs at a time.** Nothing claims an order for
the command that replaces it: two commands for one order at once can each
record a replacement, and one that resumes the other's while that one is
still sending can settle it before its new order is placed. The venue
cancels the order once, so one change takes effect at most, but the record
of the other may not say what became of it. A hold on the order being
replaced, kept in the store, is QUA-673's.

## Leases

A futures position is one account's one instrument, whoever's profile acts
on it. Whoever changes it holds its **lease**: one holder at a time, for a
time, under a **fence token**.

- A lease is granted only by an [active](#activation) store. Every grant of
  a position's lease takes the next token, and a released or voided lease
  leaves its token behind, so tokens only rise.
- While a lease lives, another holder is told who has it. Its own holder
  asking again keeps the token and moves the end.
- A lease ends at its end, to the millisecond: from then on it is anyone's
  to take.
- A unit under a lease is applied only while the position's lease row shows
  exactly the unit's holder and token, on a store active at the epoch the
  lease was granted under. **Time is no part of it.** A lease that ran out
  and was taken by no one still fences: its holder's writes are applied,
  and its holder may renew it. One that was taken does not, whatever the
  former holder's clock says: nothing it writes is applied, and it can
  neither renew nor release what is not its own. That is what makes a
  paused or partitioned process harmless once another has taken over.

A lease is the promise of the store that granted it, to one executor. It
is kept in a table of the store's own and is never copied
([storage-migration.md](storage-migration.md)).

## Activation

A store executes only while an operator has it **active**
([storage-schema.md](storage-schema.md#the-stores-record)). The port makes
the transitions, each one transaction with the row of its log:

- `activate` takes a bound store to `active` at the next epoch. An active
  store is not activated again, since each activation is a new epoch.
- `deactivate` takes an active store to `deactivated`, at the epoch it has.
- An activation **voids every lease** in the same transaction, for its own
  holder too. No lease outlives the epoch that granted it, and no lease row
  written behind the store's back is ever held to be the store's own. Each
  position keeps its last token, so its next grant takes the one after.

What activation does not gate: a store that is not active still records a
delivery, judges it, and numbers an operation. It grants no lease, renews
none, and applies no unit written under one. A deactivation therefore
stops every executor of the store at its next write.

`StoreIdentity::authority` answers the epoch a store may execute under, or
why it may not, for arming to be held to (ALG-767). A copy of a store
brings none of it: the target is `inactive` at epoch 0, with no lease and
an activation log of its own that starts empty.

## Slots

Two rules of ADR 0002 §5 are held by the store itself, under whatever
profile acts:

- a position has **one unresolved entry** at a time: an entry that was
  sent, `submitting` or `outcome_unknown`, holds its position's entry slot
  until it is settled;
- a position has **one open cycle** at a time: a cycle holds its position's
  open slot until it is closed.

A change that would take a slot another record holds is refused. An
admitted entry holds no slot: it takes one when its first order is
recorded, under the lease, which is where the rule is decided for good.
The other position of the same account, and the same symbol on the other
venue, have slots of their own.

## Reservations

An entry's margin is reserved when its order is recorded, in the same
unit, and released when the order has ended: `opened` once it filled, and
the venue's own figures show the margin, or `not_opened` when it opened
nothing. Sizing counts what is held against the pool it draws from
([risk-sizing.md](risk-sizing.md)).

A **pool** is one margin pool of one venue account, across its product
lines: an asset's, or the account's in USD. Each pool has a **revision**.
A unit that reserves or releases names the revision its writer read the
pool at, and is applied only while the pool still stands there; every such
unit moves the pool one revision on. So of two entries sized at once
against the same free margin, on two positions under two leases, one is
recorded and the other is told the pool has moved, and is sized again
against what is left. A pool's revision is the store's own: a copy starts
again at 0, with every reservation the source held still counted.

What is held against a pool is added up exactly. The total is written with
as many places as the longest of its amounts where a decimal holds it so,
and without its trailing zeros where it does not; a total that fits neither
way is refused, and never rounded. A `Decimal`'s own addition rounds what
does not fit and says nothing, so the total is not added with it.

## Ledger entries and accounting

A venue keeps its own record of the money that moved on an account, in its
income records or its transaction log: one **ledger entry** for each
funding payment, fee, realized PnL and transfer. The store keeps each one
it is given as the venue recorded it: the amount as a signed cash flow in
its own asset, exact to the digit, the trade and the order it names, and
the position cycle it was counted to, where it belongs to one.

- An entry is known within its account by its **kind and the venue's ID**
  for it, both: a venue's IDs are unique within one kind of record only,
  so a fee and a funding payment may share one. A kind the model has no
  name for is kept under the venue's own.
- It is **recorded once** and never replaced. A venue's records are read a
  window at a time, and windows overlap: the same entry written again
  finds the one recorded, its unit is `stale` at revision 1, and nothing
  is written. Another entry under the same kind and ID is found the same
  way, and `ledger_entry` reads the one recorded for its writer to compare.
- An entry that names an instrument is part of that instrument's position
  and is written under its lease, in the unit that counts it. One that
  names none, a transfer among them, is part of no position, names no
  cycle and needs no lease.
- `ledger_entries` lists the entries counted to a cycle, in the order they
  were recorded.

A cycle's realized PnL (ADR 0002 §12) is part of its record: gross, fees,
funding and net, each with the venue's records it came from, and whether
it is final. The store says so of each cycle's row, and
`provisional_cycles` lists every **closed cycle whose accounting is not
final**, by its number: one with no PnL recorded yet, and one whose PnL is
provisional. It is what a process that starts takes up again, as it takes
up its unsettled intents. An open cycle is never listed, and a closed one
leaves the list with the unit that records its PnL as final.
`cycle_operations` lists the operations that name a cycle, by their
numbers: the entry that opened it, and its stop and its close once they
name it.

The store keeps all of it and decides nothing by it. Which entries a cycle
counts, what they add up to and when a venue's records are final are the
accounting's to say ([the ledger service](#the-ledger-service)). The one
move a cycle's accounting makes, from provisional to final, the store
holds it to: a cycle's successor rule keeps its identity, moves its
protection along its machine, and refuses a record that replaces a final
PnL or takes one back.

## Incidents and the outbox

An **incident** halts entries until an operator has looked: on one
instrument of its account, or every entry of its profile. It is raised
once under its key, cleared once with a note, and never deleted; exits,
stops and the protective close go on while it is open.

An **event** is one thing to tell, written in the unit that makes it true:
a signal admitted, refused or without anything to do, a delivery that
conflicts, an order recorded, an intent that reached a new state, an
outcome unknown, an incident raised or cleared. An event that exists
therefore tells of something that happened, and each of those steps is
told. Not every
write is a step: a further fill of an order already partly filled is
recorded, with the order's newest report, and tells nothing of its own
until the intent moves. An event is written once under its key, so one
cause is told once however often it is reached.

A reading of a position tells what its own write makes true, in that
write: a fill by hand that the cycle keeps (`position_changed`, once for
its trade), a held cycle's protection that moved (`protection_changed`),
a cycle that closed, with its reason and what it made so far
(`cycle_closed`, once), and what it made once that is final
(`accounting_final`, once). What a monitor saw that no write of the
ledger's states is an event in a unit of its own: its account's stream
lost and restored, a setting changed on the venue, a margin call, and a
position that two readings in a row found out of step, with the reading
that found it in step again ([futures-monitor.md](futures-monitor.md#what-it-tells)).
These ten kinds are new words in an event's document and its `kind`
column, under the same format and schema: no step migrates anything.
Pending events are listed oldest first, and an event leaves the list when
its delivery ended: `delivered`, or `outcome_unknown` where the transport
cannot say, which is never sent again on its own. Delivering them is
ALG-749's.

## The ledger service

`automation::ExecutionLedger` is the store's first user: what an executor
records, each step one unit.

- **`admit`** records a delivery for the profile its route selected, with
  what became of it, in one write. What the signal asks is
  `SignalService::resolve`'s to say; what the store holds decides the
  rest. An entry is refused while an incident halts it (`incident_open`),
  on a position already held (`pyramiding`, `reversal`), and while an
  earlier entry on its position is unresolved (`unresolved_entry`). An exit
  is admitted for the open cycle its own profile entered before it fired,
  and bound to it, or for such an entry still on its way, which it then
  waits for; any other exit has nothing to do and is recorded as `noop`.
  Another profile's position on the same account is never an exit's to
  close, whatever its alerts are named. `receive` records a delivery
  without judging it, `refuse` records one that is refused as it arrives
  and leaves a signal the inbox already holds as it stands, and
  `judge_received` judges a signal recorded as `received` later, in
  place and once, with no delivery of its own: what the webhook route's
  inbox does after it has answered
  ([webhook-admission.md](webhook-admission.md#after-the-answer)).

  Admission holds no lease, so it looks at a position that may be
  changing. It reads the position's unsettled intents first and its open
  cycle second: a cycle opens no later than its entry stops being
  unsettled, so an entry that fills between the two reads is found by one
  of them, and an exit that arrives at that moment closes the position
  the fill opened. Read the other way round, the fill is seen by neither.
- **`record_attempt`** records that an intent's next order is about to be
  sent: the intent `submitting` with the attempt, the order's record, the
  entry's reservation, and the event, under the position's lease. It is
  called **before** the request, never after.

  An entry is first held to what the store holds once more, since what
  admission saw may have changed: an incident opened since halts it, a
  position opened since refuses it (`pyramiding`, `reversal`), and so does
  another entry sent since (`unresolved_entry`). Nothing is then written,
  the answer is `LedgerError::Refused` with the refusal, and the entry
  stays `admitted` for its executor to end (ALG-745). Under the lease the
  position cannot change between this look and the write. An incident,
  which is raised without a lease, still can in the moment between the
  two: the store itself holds a position to one unresolved entry and one
  open cycle, and not yet to its incidents. Deciding the halt inside the
  unit would close that moment and leave the one after it, between the
  write and the request to the venue, which no store closes: an incident
  raised there finds the entry already on its way too. A halt stops what
  has not been recorded as sent, and both moments are the entry executor's
  to narrow (ALG-745). An exit is held up by none of it.
- **`settle`** applies what the venue said of an attempt: the intent moved
  by the evidence, the order's record, each fill not recorded yet, the
  cycle an entry's first fill opens, the reservation released once the
  entry is settled, and the event. Evidence that changes nothing writes
  nothing. The fills given with an order are that order's by the venue's
  own ID for it, which every trade record carries; a client ID, which only
  some venues put on a trade, is not needed, and a fill of another order
  is refused.
- **`resume`** is what a process does for every unsettled intent it finds
  when it starts, and before any retry: it asks the venue for the client
  order ID that was recorded before the attempt was sent, and **never sends
  an order**. An order the venue holds is settled from its report, with
  the fills the venue lists under that order's own ID. One it
  does not hold was recorded and perhaps never sent, which is recorded as
  an unknown outcome first; then an entry is never placed only on ADR 0002
  §9's proof (the propagation delay passed, a verified lookup inside the
  venue's retention, and a position snapshot from after it that is still
  flat), and short of that stays unknown, blocking its position. An exit
  may be sent again, as a new attempt recorded first, since a close can
  only reduce. An entry is never sent twice.

- **`replace_spot`** replaces a resting Spot limit order: the operation and
  the new order's client order ID are recorded before any request. An
  original that has filled nothing is replaced by the venue's
  cancel-replace, whose new order is placed only once the cancel took
  effect. Otherwise the original is cancelled, its final state and fills
  read back, and only what is left of the new quantity placed under the
  recorded ID. Either way the new order is handed to the connector within
  the propagation delay of its record, or not at all: a cancel-replace
  that late is not sent, and the replacement is `rejected`; what is left
  after a cancel is not placed, and the replacement is
  `partially_applied`. That bound is checked before the request reaches
  the connector, not where it leaves: a pause the connector then waits
  out, such as one a 429 asked for, can still delay the send past it
  (QUA-686 checks it where the request leaves). A replacement of the same
  order still open is resumed, never started again, and the answer says
  so, since the terms asked for were not sent: **`resume_replacement`**
  looks the new order up by its recorded client order ID and reads the
  original, and sends nothing. A new order not found proves it was never
  placed only once twice the propagation delay has passed since it was
  recorded, since it may be handed over up to one delay after its record
  and reach the books one delay after that; until then the replacement
  stays `outcome_unknown`. An order such a pause delayed can reach the
  books later still, and be taken for never placed. A change whose fills
  already meet the quantity asked for cancels what is left and records no
  new order, so nothing in the store says when its cancel was sent: a
  resume soon after an interrupted command may read the order still
  resting while that cancel is on its way, and record `rejected` before
  it lands. Nothing is placed either way. QUA-673 stores the time to wait
  from.

- **`read_back`** reads one position back from its venue, under its lease,
  and records what the venue holds of it in one write. It **sends and
  cancels nothing**, and a read that fails writes nothing. It asks for the
  position's snapshot, the ordinary orders open on its instrument and,
  apart from them, the instrument's stops: no ordinary order is a stop, and
  a stop is in no list of ordinary orders. Where the store holds an open
  cycle on the position, it then asks what became of each stop of the
  cycle's that is not among the open ones, by the client ID it was recorded
  under, and for the account's fills, the orders the venue placed itself
  and its ledger, each since five minutes before the cycle's first fill.

  The cycle's fills are the store's and those read that it lacks, from its
  first until the position is back at nothing; each new one is recorded
  with the operation whose order it is of, by the venue's own ID for that
  order: an entry's or a close's, the order a stop became, or none where
  nobody of the store's sent it. **A cycle moves only where the snapshot
  and the fills agree.** Where its fills bring it to nothing and the
  account holds what they leave, it closes, by the fill that took the last
  of it: `exit_signal`, `protective`, `stop_loss`, `liquidation`, `adl` or
  `manual`. Where they differ, one of them is the older: the cycle stays as
  it is, and the reading says `position_mismatch`. A stop that triggered
  closes nothing, and neither does a snapshot that shows nothing held: only
  fills do, beside a snapshot that agrees. A held cycle's protection is
  judged on the stops read back with it, `CoveredStop::ours` and then
  `CoveredStop::operators`, where the snapshot and the fills agree on how
  much is held, and stays as it was recorded where they differ; one that
  was called protected and has no covering stop is `protection_unknown`
  until its protector decides (ALG-746). A stop's report older than the
  store's own replaces nothing, and the stop it shows waiting covers
  nothing. What the cycle made is derived from the fills and the ledger
  entries the store then holds (`CycleAccounting::derive`), and written
  with it.

  The reading says what it found: what is held, with the venue's snapshot
  of it whole, by whose stop and which one, where the cycle's protection
  then stands, why the
  cycle closed, how much it recorded, the open orders and stops, and those
  of them the store
  did not record, the order a stop of the cycle's became not among them,
  and each difference: `position_mismatch`,
  `manual_increase` and `manual_reduction` for a fill by hand that the
  cycle keeps, `unowned_position` for a position no open cycle's fills
  account for, `stop_left_open` for a stop of the store's that is open
  where no cycle is, and `unsettled_intent`. A position with an intent
  whose attempt is not settled is **not read back**: its fills are
  `settle`'s to record, through `resume` after a restart, and nothing is
  asked of the venue.
- **`account`** reads a closed cycle's ledger once more and derives what it
  made again, until that is final: its position read to be gone, its fills
  bringing it to nothing, and its ledger read whole later than its venue
  takes to list what it booked for the close
  (`FuturesCapabilities::ledger_settle_ms`). Each thing still missing is an
  `AccountingGap`, and a figure that is not known is none, never nothing. A
  cycle whose accounting is final is not read again.

An intent's operation is the one its latest attempt was sent under, which
its client order ID names.

`automation::Readiness` is what holds a position's entries back around
those readings (ADR 0002 §11). An event of an account's private stream
records nothing: `automation::prompt_of` says which positions it asks to be
read back, and a position is ready only while the stream is up, it was
read back since the stream came up and since the last event that asked for
it, and that reading found nothing that holds entries.
`automation::Monitor` is what runs them for one profile's account: it
follows the stream, reads back what each event asks for and the whole
account on a timer, takes up the closed cycles that are not final, and
answers whether a position's entries may go
([futures-monitor.md](futures-monitor.md)).

## What a store keeps for good

**Nothing in the execution store is deleted**, by any call of the port or
any command of this release: not a signal, a delivery's note, an intent,
an order, a fill, a cycle, a ledger entry, a reservation, an incident or an
event. A
signal ID is therefore deduplicated for the store's life, and every
decision can be read back with what it was decided on.

<!-- begin: retention -->
- kept for good: `signal_inbox`, `signal_deliveries`,
  `execution_operations`, `execution_intents`, `execution_orders`,
  `execution_fills`, `position_cycles`, `execution_ledger_entries`,
  `margin_reservations`, `execution_incidents`, `outbox_events`,
  `store_control_events`
- the store's own, rewritten in place: `position_leases`,
  `reservation_pools`
<!-- end: retention -->

A later release may add a command that reclaims old rows. The rule it has
to keep is written here so that it is not invented then: it never removes
an intent that is not settled, an open cycle, a closed one whose accounting
is not final, a reservation still held, an open incident, a pending event,
a received signal not yet judged, a replacement whose outcome is open, or
anything one of them refers to: the signal of an intent, the operation of
an order, the fills and the ledger entries of a cycle. And
it never removes a signal while a delivery of it could still arrive, which
only an operator can say.

## Waits, commits and failures

The execution store commits and waits as every store does
([storage-durability.md](storage-durability.md)): a unit answered is
durable, and a call held up by another writer fails as `contention`
within its budget and has changed nothing. An executor opens its store
with durability enforced, as live trading does, so a store whose commits
were weakened is refused before anything is recorded in it.

A unit whose write fails partway leaves nothing: no signal without its
intent, no order without its event. A call whose answer is lost
(`outcome_unknown`, a connection gone) is made again, and learns what
became of the first: see [the unit](#the-unit).

On SQLite a unit is one immediate transaction, so it reads and writes as
the database's one writer. On PostgreSQL a unit is one `READ COMMITTED`
transaction that locks what it decides on, in this order: its position's
lease row, one advisory lock for each key it may write a first row under,
its pool's row, and every row it finds. Two units on one position, two
that reserve from one pool, and two that may record the same signal, the
same event or the same order therefore wait for each other, and the second
decides on what the first left, whole. A change of activation locks the
table of leases first, so it waits for every unit under a lease and is
seen by the next. A unit never holds the store's own record locked, so a
copy that begins never waits for a unit that waits for it.

The order a unit lists its changes in decides its answer, and never its
locks. Every unit locks the rows it finds table by table, in the order a
copy takes its tables
([storage-migration.md](storage-migration.md#what-is-copied)), and within
a table by the values that name the row; it then writes its tables in
that same order. So two units never hold a row each that the other waits
for, and a unit that waits for a table a beginning copy holds has written
to none the copy still waits for: neither two units nor a unit and a copy
that begins can be left waiting for each other, for the server to end one
of them as a `conflict`.

## The shared cases

[`tests/fixtures/execution_cases.json`](../tests/fixtures/execution_cases.json)
holds the scenarios every backend passes, each step with its answer, and
every record in them by the exact text a store keeps it as. An independent
reference model wrote it, never the Rust code under test
([storage-conformance.md](storage-conformance.md#the-execution-store) lists
them, with the races and the coded checks). `tests/execution/` runs the
ledger service on both backends against a venue that only answers
queries, with a writer that dies right after each step of a signal's life
in turn, and one killed at no step in particular. The
[transfer's fixture](storage-migration.md#the-canonical-text) holds an
execution store's tables too, and a copy is read back record by record.

A second fixture holds the ledger to a venue that takes orders:
[`tests/fixtures/binance_futures_order_cases.json`](../tests/fixtures/binance_futures_order_cases.json),
whose scenarios another independent model wrote
([futures-venues.md](futures-venues.md#what-a-line-sends)). Each is one
position's life on Binance's futures, on either line and either side: an
entry whose answer is lost, a partial fill and its cancel, a close sent
twice, a position its operator reduced or closed by hand. `tests/execution/`
sends each through a profile's own route to a venue played on this machine,
records every attempt before its request, settles what each answer proves,
and holds the store, on both backends, to where the model says each
signal's intent then stands, which order records and fills it holds, and
whether the position's cycle is open.

A third holds it to a position's stop:
[`tests/fixtures/binance_futures_stop_cases.json`](../tests/fixtures/binance_futures_stop_cases.json),
written by a third model ([futures-venues.md](futures-venues.md#a-positions-stop)).
Each scenario is one position's life with its stop, on either line and
either side: a stop read back after a partial fill, one that triggers while
nobody watches, an exit that finds the position gone, a replacement through
a bridge, a stop its operator cancels or moves, one Binance rejects as it
triggers, a position changed or closed by hand, a liquidation and a
deleveraging. `tests/execution/` places, reads, replaces and cancels each
stop through a profile's own route, as the least a protector does: it
records a stop's order record before its request, then Binance's number for
it, how it ended and the order it became, and moves the cycle's protection
only on a stop read back with the position. After every step the store, on
both backends, is held to what the model says it keeps of each stop, to
where the position's protection stands, and to why its cycle closed.

## What this leaves to later stories

- The notification transport that empties the outbox (ALG-749). The
  webhook route that authenticates a delivery, records it through `receive`
  and `admit` and answers it with a receipt is
  [webhook-admission.md](webhook-admission.md)'s, and so is the pass that
  judges a `received` signal in place afterwards (`judge_received`).
- Sizing an entry, sending it and confirming its fill (ALG-745), the stop
  (ALG-746), exits and their races (ALG-747), and recovery drills against
  real venues (ALG-748). They record what they do through this store.
- The drills that take the monitor
  ([futures-monitor.md](futures-monitor.md)) through a venue's outages
  (ALG-748), and the command that hosts it.
- A mark of how far a cycle's history was read. A reading asks for the
  cycle's whole history each time, so a cycle that was never read while
  its first days could still be, on a venue that keeps three months, stays
  provisional with `history_expired`.
- Arming a profile, and the commands that activate and deactivate a store
  (ALG-750, ALG-767, ALG-768). Until then `store status` shows a store's
  activation, and no command changes it.
- The second-writer check that reads the activation epoch in client order
  IDs (ALG-767): the store records the incident; nothing raises it yet.
- A copy from PostgreSQL back to SQLite, and the cutover of an active
  store (ALG-768).
- A command that reclaims old rows, under the rule
  [above](#what-a-store-keeps-for-good).
