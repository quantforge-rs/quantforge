# Storage durability

What an acknowledgement from a store means, how long a call may take to
give one, and what a caller does when it doesn't get one. SQLite and
PostgreSQL mean the same by all of it, so the code above the storage ports
never asks which backend it has. Webhook admission
([webhook-admission.md](webhook-admission.md)) and the
execution store ([execution-store.md](execution-store.md)) build on this
contract; the store's own inbox and fencing semantics are verified on top
of it, by the `execution` group of the conformance suite.

## Contents

- [The contract](#the-contract)
- [What a commit survives](#what-a-commit-survives)
- [What it assumes](#what-it-assumes)
- [The settings every connection gets](#the-settings-every-connection-gets)
- [How long a call may take](#how-long-a-call-may-take)
- [When a call fails](#when-a-call-fails)
- [What differs by design](#what-differs-by-design)
- [What was exercised](#what-was-exercised)

## The contract

- **`Ok` from a write means committed and flushed,** on a store with [the
  settings below](#the-settings-every-connection-gets): it answers only after
  the backend's commit returned. A store without them is refused, unless it
  runs in `Durability::Reported` mode, where an `Ok` promises the commit and
  not the flush. No path turns a failure, a timeout or a lost answer into
  `Ok`.
- **Anything else is a failure of a known kind.** Every failure but
  `outcome_unknown` means the write changed nothing.
- **A store never retries.** A caller may, within the rules of
  [retrying](#retrying), and what it repeats is the transaction and nothing
  else. An exchange request is never part of it.

The contract covers every write of every port. Candles could be fetched
again, but one rule for every commit is simpler to hold than a list of
which rows matter.

## What a commit survives

Four failures that are easy to mistake for one another:

| Failure | What it takes away | SQLite | PostgreSQL |
| --- | --- | --- | --- |
| Application crash: QuantForge is killed, panics or runs out of memory | The process. The operating system and its caches live on | A commit survives, whatever `synchronous` says | A commit survives: the server is untouched. A write in flight has an unknown outcome |
| Database crash: the server's processes die | The server's memory | Not applicable: SQLite is a library, so this is the row above | A commit survives: recovery replays the write-ahead log |
| Operating system crash: a kernel panic | Everything not yet flushed to the drive | A commit survives, because it was flushed before the answer | The same |
| Power loss | Also whatever the drive itself had not made stable | A commit survives if the drive honors a flush | The same |

Each row is a stronger claim than the one above it, and a test of one says
nothing about the next. Killing a process proves the first row only: the
page cache survives it, so a kill test passes at `synchronous=OFF` too.
[What was exercised](#what-was-exercised) says which rows have been tried.

## What it assumes

The last two rows rest on things QuantForge cannot check from inside:

- **The storage honors a flush.** A drive or a RAID card that acknowledges a
  flush from a volatile cache loses commits on power loss. Enterprise SSDs
  with power-loss protection and ordinary local disks are fine; a cache that
  lies is not.
- **SQLite lives on a local disk.** WAL needs shared memory, and locks and
  flushes over a network share cannot be trusted. A file on NFS or SMB is not
  supported. A container volume is supported when it is a real local
  filesystem, and not a host folder passed through a virtual machine's file
  sharing, as Docker Desktop does.
- **PostgreSQL's data directory has the same properties,** and its
  `wal_sync_method` reaches stable storage. On Linux the default does. On
  macOS it takes `fsync_writethrough`; a PostgreSQL server on macOS is for
  development.
- **A standby is the operator's own guarantee.** QuantForge relies on the
  local flush alone. `synchronous_commit = on` with a synchronous standby is
  kept, but failover is not part of this contract.

## The settings every connection gets

Each connection is set up when it opens, and the settings it ends up with
are read back rather than assumed: asking SQLite for WAL where the file
cannot have it leaves the old journal in place, and no error says so. SQLite
opens a connection per call. PostgreSQL's pool checks a connection again each
time it hands one out, in the round trip it makes anyway, so a server
weakened during a long run is found at the next call.

| Backend | Setting | Value | Why |
| --- | --- | --- | --- |
| SQLite | `journal_mode` | `wal` | Readers pass a writer, and the store's snapshot reads rely on it |
| SQLite | `synchronous` | `full` | The log is flushed at every commit; `normal` can lose recent commits on power loss |
| SQLite | `fullfsync` | `on` | On macOS `fsync` stops at the drive's cache without it; other systems ignore it |
| PostgreSQL | `synchronous_commit` | `local` or stronger | A commit waits for its own flush. `off` is raised to `local`; `on` and the standby settings stay as the operator set them |
| PostgreSQL | `fsync` | `on` | A server setting. A session cannot raise it |
| PostgreSQL | `full_page_writes` | `on` | A server setting, which keeps a torn page from corrupting recovery |

No table relies on a connection setting for its integrity: neither schema
declares a foreign key, so nothing needs SQLite's `foreign_keys`. A test
fails if that changes, and `SqliteStore::open` is where the setting goes.

**A store in `Durability::Enforced` mode refuses a connection that falls
short,** as `StorageError::DurabilityUnmet`, so no write ever goes through
it. It is every store's default, and what `trade run --mode live`, `trade
close` and the `monitor` commands that record orders (`place-order`,
`replace-order`, `cancel-order`, `close-position` and `order-history`) open:
on a weaker store they stop before any request. Every other
command opens in `Durability::Reported` mode, which applies the same settings
and logs a warning, so a backtest against a development server with `fsync`
off still runs. `quantforge store status` prints `durability: met` or
`durability: weakened` with what it read back.

A refusal names the setting, its value and what to do about it. It holds
setting names and values only, never a URL.

## How long a call may take

A call never waits without limit on another writer or on a connection, and
on PostgreSQL never on the server either:

| Wait | SQLite | PostgreSQL |
| --- | --- | --- |
| A free connection | None: a connection per call | `StorageLimits.wait_budget`, 5 s |
| A lock | `wait_budget`, 5 s, by the clock | `wait_budget`, 5 s, as `lock_timeout` |
| A statement | Not bounded: it runs on the caller's thread | `statement_timeout`, 30 s |
| The whole call | Not bounded, for the same reason | 35 s, then the query is cancelled and the connection discarded |

**A route with a deadline of its own uses `AnyStore::within(budget)`:** the
same store, its file or pool shared, with each call through it bounded by
`budget`, waits and statements together. A call past its budget answers
with a failure; it never answers `Ok` for a write it could not prove.
`StorageLimits.route_budget` is 2 s, for webhook admission: TradingView drops
a delivery after 3 s, and the other second is for TLS, authentication and
the answer. A host sets another in `StorageRequest.route_budget` and reads it
from `StorageSettings::limits`. Webhook admission holds a whole delivery to
it, and not each call: the inbox hands `within` what is left of the
delivery's deadline before every call it makes
([webhook-admission.md](webhook-admission.md#the-record-before-the-answer)).
Whether an operator may change it is the command's that hosts the listener
(ALG-752). A budget only ever tightens a store's limits. `serve run`'s history routes already use it: each store call they
make is bounded by `route_budget`, on a blocking thread, behind as many
turns at the store as its pool has connections, and a request that finds no
turn within `route_budget` is answered `503` with `Retry-After`.

What is left of a call's budget divides so that the backend's own answer
arrives first: a lock wait may take three quarters of it and a statement
seven eighths, and only then does the bridge give up. So a held lock is
`contention`, which changed nothing, rather than `outcome_unknown`. On SQLite
all of a call's lock waits share those three quarters, counted from when it
opens its connection, since a call can be held up as it opens and again at
its write.

A budget covers one port call. `refresh_segments` is many calls, one or
more per window, and each is bounded on its own.

SQLite's busy timeout cannot keep a budget: it adds up the sleeps it meant to
take and never reads a clock, so late timers stretch it. A 1.5 s wait took
3.7 s in a process at macOS's background priority, and on a macOS CI runner
a call with a 2 s budget took 3.3 s. So a connection waits with a busy handler
of its own, which reads the clock and sleeps at most 10 ms between tries, where
SQLite's sleeps grow to 100 ms and lose the lock to writers that keep
committing. It reads the clock again on waking, so a timer that ran late ends
the wait instead of buying one more try.

SQLite's budget bounds waiting for locks, not the disk. A call runs on the
caller's thread, and a stalled flush cannot be interrupted, so a dying disk
can hold a SQLite call past its budget. Nor does it bound the retries SQLite
makes on its own shared memory, which never reach the busy handler: they are
meant to last an instant, and give up as `contention` in under 10 s.
PostgreSQL's calls run on the bridge, so the caller stops waiting at the
deadline whatever the server is doing.

## When a call fails

`StorageError::kind()` gives every failure one category:

| Kind | Meaning | What a caller does | SQLite | PostgreSQL |
| --- | --- | --- | --- | --- |
| `unavailable` | Nothing changed: the store could not be reached or ran out of time | Retry later | Cannot open the file; a disk failure outside a commit | No connection, no free one in time, a read past its deadline, the server out of resources (SQLSTATE class 53) |
| `contention` | Nothing changed: another writer held a lock past the budget | Retry once it is done | `SQLITE_BUSY`, `SQLITE_LOCKED` or `SQLITE_PROTOCOL` | 55P03, from `lock_timeout` |
| `conflict` | Nothing changed: the transaction lost to another | Run the whole transaction again | `SQLITE_BUSY_SNAPSHOT` | 40001 and 40P01 |
| `outcome_unknown` | A write may or may not have committed | Find out before anything else; never report it as done | A disk failure at a commit | A write that lost its answer: past its deadline, its connection gone, or a statement timeout |
| `durability_unmet` | The store's settings fall short | Fix the settings | See [the settings](#the-settings-every-connection-gets) | The same |
| `invalid_argument`, `schema_unsupported`, `other` | The call was refused, or the database is from a newer build, or the backend refused a statement | Fix the cause | | |

A statement timeout on a write stays `outcome_unknown`, as ADR 0001 decided,
though the server rolled it back. It errs on the side of looking first.

### Retrying

`storage::retry_conflicts` is the one retry the storage layer offers, and it
is the caller's to use:

```rust,ignore
retry_conflicts(budget, |left| store.within(left).upsert_candles(&market, &candles))
```

It repeats only `conflict`, hands each attempt what the clock says is left of
the budget once its pause is over, and stops when nothing is. `outcome_unknown`
ends it at once, since a write that may have committed must never be made
twice. The closure holds storage calls and nothing else: an exchange request
inside it would be sent again. No caller uses it yet: no race between writers
has ever ended in `conflict` ([what was exercised](#what-was-exercised)).

These callers make writes again of their own: writes that land once however
often they are made, as `recovery.asked_again_lands_once` holds, and for a
live run also appends, which are looked for first:

- **A server's job** waits for a store that cannot answer as it starts or
  ends, asking again a second apart until the store answers, the server
  stops or the job is cancelled; a cancelled job gives up then, and its
  slot goes to the next job. It asks again after an unknown outcome too: a
  job's end ends only a running job, and its provenance and its log are
  each recorded once, so the call made again finds out what the first one
  did. A rerun, whose client waits for its answer, asks ten times.
- **A live run whose order has filled** (`trade run`, `trade close`) writes
  what the fill left, the run's position, its order event and a closed
  trade, until the store takes each, pausing longer each time up to 8 s,
  and only the operator ends the wait, with a Ctrl-C or SIGTERM that comes
  while it waits: one that came while the order was on its way stops the
  run once the fill is recorded, and does not end the wait. An append is
  looked for among the run's newest before it is made, the first time as
  much as after an outcome that is unknown, since an append made twice is
  two rows: a `trade close` and the run it closes, where that goes on, may
  both come to record the one sell. A close reads the run again each time it
  tries to take its sell off the position, and changes nothing of a run that
  has recorded another position by then: that one has taken the sell, or
  takes it as it is next compared with its exchange, and whoever takes it
  off writes the closed trade. Where the outcome of the close's own save is
  unknown, the run may have been started again from it, and the close writes
  the trade then too, unless another sell of the run since its entry, whose
  closed trade was not there before that save, may be what moved the
  position. An event with no ID to look for is not appended again after an
  unknown outcome, but left to reconcile. The order itself is never part of
  what is made again. A run stopped before the store took its position fails
  naming the order. The order journal has held that
  order's request since before it was sent, so the run finds it at the
  exchange as it starts again, and takes what it left before its strategy is
  asked anything ([reconciliation.md](reconciliation.md)). So does a run
  that was killed while it waited, or before it could. What the store holds
  of the order by then is looked for, and not written again. No look closes
  every window: a PostgreSQL client gives up on a call at its deadline
  without waiting for the server, so a commit the server finishes after the
  look is written twice, and so is an append that two commands look for at
  the same moment. That is a duplicate row in the journal, never a second
  order; appends that land once by their order's ID are QUA-555's. Nor does
  that read keep a run from saving itself before the close's write, which
  then has the last word.
- **The order journal** (`trade run`, `trade close`, and the `monitor`
  commands that send or look up an order) writes an order's request before
  the order is sent, waiting for a store that cannot take it as a fill's
  records wait, and sends nothing where the store refuses it or the wait is
  ended. What the exchange then reports of the order is written the same
  way, after the position, the order event and, for an exit, the closed
  trade it left, so that a row the store keeps waiting never holds those
  back. A row the store does not take fails `trade run` once the closed
  trade is written, never in its place. `trade close`, once that trade is
  written, and `monitor place-order`, `cancel-order` and `close-position`,
  which give the store 30 s to take the row, each of its calls bounded by
  what is left of them, warn of it and succeed instead, as the order
  stands either way. A row lands once however often it is
  written: the journal keeps one row per key, which names the order by
  where it was sent and by the exchange's ID for it, the state it moved to
  and how much had executed, so a write made again after an unknown
  outcome, a report delivered twice, or a lookup that finds what an answer
  said adds nothing. A request row, which no exchange ID names yet, is
  keyed by the moment it was recorded, and is made again only by its own
  retry, which keeps that moment. The order itself is never part of what is
  made again.
- **What follows a live run's account** (`trade run --mode live`, on an
  exchange that streams it) tries each of its rows once: the moves of the
  order journal its stream reports, and the
  [account log](storage-schema.md#the-account-log). It waits for the store
  no longer than [one call may take](#how-long-a-call-may-take): a lock
  another writer holds, up to `wait_budget`, 5 s. The run waits with it, as
  both are one task. A row the store does not take ends the connection, as
  a network that broke off would. An order's move, and a fill that a read
  of the account's trades found, are then read back from the exchange, by
  the next connection or by a poll before it, each landing once by its key
  like any other. A fill the stream brought is not read back, since the
  account's trades may not list it yet: it stays kept, as one that was
  waiting for the run to record its order does with the ones after it, and
  is tried again by that connection or poll. So does the fill of a report
  whose order the store did not move, which is the row before it. It then
  goes in ahead of that row: an order whose end the journal does not hold
  is looked up by each later connection of the run, and an operator's by a
  later run's too, while the fill may be held nowhere else. Balances are
  read as they stand by then, so what the account held in between stays out
  of the log. The run goes on meanwhile, and what it writes of its own
  orders waits for the store as above.

- **A server's ingester** (`serve run --ingest`) stores each page of
  candles, or each candle its exchange's stream brings, in one write, and
  hands the bars of a write to the sessions of `/stream` only once that
  write has answered: one that fails, whatever its kind, sends nothing. It
  then waits, a second after the first failure in a row and up to a minute
  after many, the longest wait at once for a failure that does not pass by
  itself, and makes the write again from the bar after the last one it
  stored. Candles land once however often they are written, so a write
  whose outcome was unknown is found out by making it again, and its bars
  are sent then. A server killed before a write's answer has sent none of
  that write's bars; the one started after it takes the market up after
  the newest bar the store holds, and a bar that had landed all the same is
  replayed to a session that resumes
  ([configuration.md](configuration.md#what-a-server-takes-in)).

An HTTP route answers `unavailable`, `contention` and `conflict` with a 503
and `outcome_unknown` with a 500, in the terms of ADR 0001, and every other
kind with a 500 as well. Its message never carries the store's own words,
which can name its host and database; the server logs them. None of them is
a 2xx: a delivery that was not committed is not acknowledged, and the sender
tries again.

## What differs by design

The contract is the same; the machinery under it is not, and no shared
performance threshold pretends otherwise.

- **Writers.** SQLite has one writer per file at a time, so `contention` means
  someone else is committing anywhere in the database. PostgreSQL locks rows,
  so it means someone holds the same rows or table.
- **Readers.** Neither backend makes a reader wait for a writer. A SQLite
  call can still wait on a quiet file: the last connection to close
  checkpoints it, and one opening meanwhile waits for that, for as long as a
  flush takes. So `contention` can reach a read as well.
- **Commit cost.** SQLite pays one flush per commit on the caller's thread:
  about 5 ms on the machine below. PostgreSQL pays a network round trip and
  a flush it can share between concurrent commits, so it gains from many
  writers where SQLite queues them.
- **Connections.** SQLite opens one per call and has none to lose. PostgreSQL
  keeps a pool, which can run out, and whose connections can die between
  calls; a dead one is replaced when it is next asked for.
- **Deadlocks.** SQLite's one writer leaves nothing to deadlock on. PostgreSQL
  detects one after `deadlock_timeout`, 1 s by default, so a budget shorter
  than that sees `contention` first.

## What was exercised

On PostgreSQL 16.15 and SQLite 3.46 on macOS 26.4.1 (arm64), on 2026-11-04,
and since QUA-114 on 2026-11-28, on PostgreSQL 18.7 and SQLite 3.46 on macOS
26.7.3 (arm64). CI runs the tests behind every row on every pull request,
PostgreSQL's on 16, 17 and 18, and those that stop or crash a server on one
of their own that no other test uses ([ci.md](ci.md#postgresql)). They try
the first two rows of [the table](#what-a-commit-survives), an application
crash and a database crash, and say nothing of the last two.

| Case | How | Result |
| --- | --- | --- |
| Application crash, SQLite and PostgreSQL | A writer killed with `SIGKILL` after 200 acknowledgements (`tests/storage/crash.rs`) | Every acknowledged candle stored |
| Database crash, PostgreSQL | `pg_ctl stop -m immediate` under a writer, then recovery on restart (the same file, on demand) | Every acknowledged candle stored, in 12 runs of 12. With `synchronous_commit = off` planted, the same test lost 3 to 6 acknowledged candles in 3 runs of 4, so it can tell the difference |
| A held writer lock, both backends | `durability.contention_is_bounded`, also at macOS's background priority, where timers run late, on 2026-11-05 | `contention` inside the budget, nothing written |
| A call held up as it opens and again at its write, SQLite | `src/storage/sqlite/wait.rs` | One wait between them, inside the budget |
| A full pool, a slow statement, PostgreSQL | `src/storage/postgres/tests/durability.rs` | `unavailable` and `outcome_unknown` inside the budget |
| A deadlock, a snapshot conflict | A real one on each backend | `conflict`, and a retry goes through on PostgreSQL |
| A connection ended mid-write, PostgreSQL | `pg_terminate_backend` on a write waiting for a lock | `outcome_unknown`, and the store reconnects |
| A silently weakened setting | SQLite on a VFS with no shared memory; a PostgreSQL server with `fsync = off` | Refused when enforced, reported otherwise |
| Application crash in the execution store, both backends, on 2026-11-15 (PostgreSQL 16.15, SQLite 3.46, Linux x86-64) | A writer that takes signals through their whole life dies right after each step in turn, and is killed with `SIGKILL` at no step in particular (`tests/execution/crash.rs`) | Every answered step stored, every stored step whole with its event, and what was left resumed by asking the venue |
| A unit of the execution store that fails partway, held up, or whose answer is lost, both backends | `execution.failed_unit_changes_nothing`, `execution.waits_are_bounded`, `execution.lost_answer_asked_again` ([storage-conformance.md](storage-conformance.md#the-execution-store)) | Nothing of the unit written; `contention` inside the budget; asked again, the writer learns what its first call left |
| A unit whose connection ends while it is under way, PostgreSQL | `pg_terminate_backend` on a unit waiting for a table (`src/storage/postgres/tests/execution.rs`) | `outcome_unknown`, nothing half written, and the unit asked again is applied once |
| Database crash under a writer, PostgreSQL, on every pull request since 2026-11-28 | The server crashed, every process at once (`docker kill --signal KILL` in CI, `pg_ctl stop -m immediate` here), and held down until the writer died of it (`tests/storage/crash.rs`) | Every acknowledged candle stored |
| A clean restart, then a crash, after writes on every port, both backends | `restart.committed_rows_survive` ([storage-conformance.md](storage-conformance.md#restarts)) | Candles and their segment, a run with its events, trade and state, and jobs with their results, log and provenance, read back alike by the store that saw it and by one opened afterwards; the settings still met; nothing migrated again |
| A transaction in flight at a crash, both backends | `restart.uncommitted_rows_are_gone`, and a writer killed with its transaction open, on SQLite with its pages already in the write-ahead log (`tests/storage/crash.rs`) | Nothing of it visible; the store writes the same rows afterwards; SQLite's `integrity_check` says `ok` |
| A store's write waiting on a lock when its server crashes, PostgreSQL | `tests/storage/postgres/restart.rs` | `outcome_unknown`, nothing written; made again, it lands once |
| No connection reaches the database, both backends; its server down, PostgreSQL | A SQLite file set aside with a directory in its place, a PostgreSQL database that takes no connection (`recovery.unreachable_changes_nothing`), and a stopped server (`tests/storage/postgres/restart.rs`) | Every read and write `unavailable` within its 2 s budget and nothing written; every call answers once it can, nothing written twice, with no store opened again |
| Writers at once, both backends | Stores starting together on a new database (`tests/storage/sqlite.rs`, `tests/storage/postgres/schema.rs`), and `recovery.same_candles_at_once`, `recovery.journal_writers_at_once` and `recovery.end_racing_cancel` | One schema and one migration row; each candle stored and each window marked once; no event lost and each writer's order kept, a state saved whole; a job ended once, with all its results or none. No race ended in `conflict` |
| A write made again after its answer was lost, both backends | `recovery.asked_again_lands_once`; a job's writes whose answers are lost, before or after they land (`src/server/tests/outages.rs`) | Candles, a run's state, a job's end, its log and its provenance land once; an append made again is a second row |
| A live order filling as its store goes away, both backends | The venue stub filling the order as the store stops taking calls for 2.5 s (`tests/live_engine.rs`), and the binary stopped with Ctrl-C meanwhile (`tests/e2e/outages.rs`) | One order sent; once the store is back, the position and its event recorded once, and a run resumed from before the fill's bar sends nothing more; a run stopped first fails naming the order |
| A live run killed between an order and the record of it, both backends, on 2026-12-23 | The binary killed with `SIGKILL` as the venue stub has its order (`tests/e2e/reconciliation.rs`), and the engine resumed from what a kill leaves after the order's request, after its position, and before its last row, and, on SQLite, from what is left where the start that takes the order up is killed after any of its own writes (`tests/live_stream/drift.rs`) | One order sent. The run resumed finds it by its client ID, records what was missing of it once and nothing twice, and decides on its bar again without a second order |
| A server's store goes away while a job runs and another waits, both backends | A SQLite file that cannot be opened, and PostgreSQL crashed and held down (`tests/workers/outages.rs`); `serve run` through a crash (`tests/e2e/outages.rs`) | `503` while it is away; the finished job served as it was, the running one ended once the store is back, its log kept, and the queued one run once; within the pool's 8 connections, and none left, nor any worker, once the server stops |
| A job's store away past ten tries, its answers lost, the job cancelled or its server stopping meanwhile | `src/server/tests/outages.rs` | The job waits and succeeds once; a write asked again lands once; a job cancelled while its provenance, its log or its end cannot be written gives up without asking the store again, stays `cancelled`, and its slot goes to the next job; a server that stops gives up at once, leaving the job for the next start to fail |
| Candles written while jobs start, both backends | A writer correcting a candle in every window and refreshing round after round (`tests/workers/ingestion.rs`) | Every segment a job's provenance names opens under its name, and every rerun is verified |
| A server killed between its exchange's answer and its store's commit, both backends, on 2026-12-30 (PostgreSQL 16.15, SQLite 3.46, macOS arm64) | `serve run --ingest` killed with `SIGKILL` while its write waits for a lock the test holds, a session of `/stream` held to the store as each bar reaches it (`tests/e2e/ingest.rs`) | No bar sent that the store does not hold, and nothing left of the write; the server started after it sends a session that resumes every bar once, and `/v1/candles` serves each of them |
| A server's store that takes no write for longer than a write waits, both backends | The same lock held for 7 s under a server that reads its exchange's pages, and let go (`tests/e2e/ingest.rs`) | Nothing stored or sent meanwhile; every bar that closed then stored and sent once, in order, afterwards |
| A write that fails, is rolled back or loses its answer under a sync that publishes | A store that fails on cue, each kind in turn, and a real lock held past a write's wait (`src/engine/data_sync/sink/tests.rs`, `src/server/tests/live/publishing.rs`) | Nothing handed on of that write, though one whose answer was lost had landed; left to itself the sync makes the write again, and hands each bar on once |

The settings in force in the runs of 2026-11-28, as the stores read them
back and `store status` prints them:

| Backend | Read back | Beside it |
| --- | --- | --- |
| SQLite | `journal_mode=wal synchronous=full fullfsync=on` | SQLite 3.46, the build's own |
| PostgreSQL | `fsync=on full_page_writes=on synchronous_commit=on` | `wal_sync_method` `open_datasync` on the macOS development cluster, which falls short of [what it assumes](#what-it-assumes); CI's Linux servers run the image's defaults |

**Not exercised:** an operating system crash, a power loss, a flush that
fails or lies, a disk filling up at a commit, a stalled synchronous standby,
and a network partition. Nothing here shows the last two rows of [the
table](#what-a-commit-survives) hold on any particular machine: they follow
from the settings and [the assumptions](#what-it-assumes). The disk failures
are classified by table tests over SQLite's error codes, never provoked. Nor is
a live run killed, rather than stopped, in the middle of an outage that keeps
its store from taking an order's fill: the store then holds the order's
request alone, as after a kill right after it, which is exercised.
