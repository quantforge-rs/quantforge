# The storage schema

**Schema 14.** Every QuantForge store holds the same tables under one schema
version, on SQLite and on PostgreSQL. This page is the contract between
them: the identities their rows carry, the record a store keeps
about itself and the activation contract behind it, who owns which tables
and how the schema moves forward, and the DDL on both backends.
`tests/storage/docs.rs` holds it to the code, and the shared cases in
[`tests/fixtures/storage_identity_cases.json`](../tests/fixtures/storage_identity_cases.json)
hold every backend to the identities. [upgrading.md](upgrading.md) is the
operator's side of the same contract.

<!-- begin: schema version -->
14
<!-- end: schema version -->

## Contents

- [Identities](#identities)
- [The store's record](#the-stores-record)
- [Versioning and ownership](#versioning-and-ownership)
- [The chain on SQLite](#the-chain-on-sqlite)
- [The chain on PostgreSQL](#the-chain-on-postgresql)
- [Legacy runs](#legacy-runs)
- [Writing the journal](#writing-the-journal)
- [The order journal](#the-order-journal)
- [The account log](#the-account-log)
- [SQLite DDL](#sqlite-ddl)
- [PostgreSQL DDL](#postgresql-ddl)
- [Segments on PostgreSQL](#segments-on-postgresql)
- [Keeping segments](#keeping-segments)
- [Keeping jobs](#keeping-jobs)
- [Keeping provenance](#keeping-provenance)
- [What a server keeps](#what-a-server-keeps)
- [Keeping policies](#keeping-policies)
- [Keeping the execution store](#keeping-the-execution-store)
- [The shared cases](#the-shared-cases)
- [Backends and ownership](#backends-and-ownership)

## Identities

**A market** is three columns, never a joined string: `exchange` holds the
product line's storage name, `<venue>_<category>` such as `binance_spot` or
`binance_linear` (`ExchangeId::as_str`); `symbol` the exchange's symbol in
uppercase; `interval` the interval token, such as `1m`. The same symbol on
two venues, or in two product families of one venue, is two keys. On the
wire the product line is `exchange`, the venue's registry name, with
`category`; in `state_json` it is the serde token, such as `BinanceSpot`.
The three spellings never read each other.

**The environment** a store trades is a property of the store, not of a
row: `store_control.environment`, declared once by the operator
(`quantforge store bind`) and never inferred from a URL. `NULL` is a store
that was never bound: one an earlier release created, or a new one not yet
bound. Before any request, a command checks that its endpoint agrees with
the binding: mainnet is a production endpoint and nothing else is. So
market-data keys need no environment column; execution rows carry one
anyway, as a second safeguard.

**An account** is `VenueAccountId`, stored as two columns: `account_kind`
(`venue` for the ID the venue issued, `key_fingerprint` for the stand-in)
and `account_id` (the ID, or the 16 lowercase hex digits of the key's
fingerprint). For a Spot run the account is the fingerprint of the API key
on every environment; it identifies the key, not the account, and nothing
arms on it (ADR 0002 §2). An automation profile's is the ID its venue gives
the account, and on mainnet nothing else
([automation-policy.md](automation-policy.md#the-way-to-an-account)).

**A run's identity** is the environment the store was bound to when the run
started and the account that traded it, with where the identity came from:
`identity_source` is `recorded` (by the process that started the run),
`adopted` (given by an operator to a legacy run) or `legacy` (written by a
build before schema 5, which recorded neither). A run is driven again only
under the identity that recorded it: the same environment, an unbound
store included, and the same account, none included. It never inherits a
newly bound environment or another key silently, and a legacy run is never
resumed or closed until an operator adopts it.

**Venue IDs** (orders, trades) are opaque text in every column and every
JSON field, Spot's included: a number on one venue, a string on another,
never computed with.

**Decimals** are exact text that keeps its scale: `1.10` is stored and
returned as `1.10`, never `1.1` and never a `REAL` or `NUMERIC` (ADR 0001).
Every backend writes `Decimal::to_string` and reads back with
`Decimal::from_str_exact`: stored text a `Decimal` cannot hold exactly,
more than 28 decimal places or beyond its range, is refused with the text
named, never rounded. QuantForge never writes such text; it can only have
been written behind the store's back.

**Segments** are named by the hash of their bytes, which hold no market; an
index entry (`segment_index`) gives a name its market and window. The
[segment spec](segment-spec.md#identity) fixes the identity of an entry.

## The store's record

`store_control` is one row: the store's `store_id`, its `environment`, its
`activation` and `activation_epoch`. It is the control record that the
activation contract of ADR 0002 §2 and §5 reads and writes, and
`store_control_events` is its log: one row for each change of the
activation, written in the transaction that makes the change.

**States and transitions** (`StoreActivation`, pinned by the parity
matrix's `states.store`):

| From | To | When |
| --- | --- | --- |
| `inactive` | `active` | An operator activates the store; the epoch becomes one more than it was. |
| `active` | `deactivated` | An operator hands over to another store; the source refuses to arm from then on. |
| `deactivated` | `active` | Rollback: the operator reactivates the source after deactivating the target; a new epoch again. |

**Rules:**

- A store starts `inactive` with epoch 0: the migration default for every
  store brought to schema 5, and the state of every store a transfer
  creates. Epoch 0 means never activated.
- Activation is an operator's action on one store; it is never a row that
  a copy or a transfer carries over. A transfer (`data migrate`, QUA-122,
  the matrix's ALG-407) creates the target's own `store_control` row and
  never copies the source's: the target keeps its own ID, `inactive`, epoch
  0. It carries only the source's environment, a fact the operator
  declared: a target bound to none is bound to it, and one bound to
  another is refused. A byte copy of a file does carry the row, which is
  why the epoch is in every client order ID: orders with the right owner
  tag but another epoch reveal a second writer, and ALG-767's arming guard
  halts entries.
- Copying records or leases never confers execution authority: only the
  transition to `active`, on that store, does.
- Exactly one store per account is `active` at a time. Deactivate the
  source before activating the target; reactivation after a rollback
  deactivates the target first.
- `store status` shows the row. `StoreControl::activate` and
  `StoreControl::deactivate` make the transitions (QUA-206, the matrix's
  ALG-738), each one transaction with its row of the log; of two operators
  at once, one finds it done. A store bound to no environment is not
  activated, and an activation asked of an active store is refused, since
  each activation is a new epoch. No command asks for them yet: they come
  with arming and cutover (ALG-750, ALG-767, ALG-768).
- **What activation gives.** A store grants a lease on a position, and
  applies what is written under one, only while it is `active` at the
  epoch the lease was granted under
  ([Keeping the execution store](#keeping-the-execution-store)). A
  deactivation stops, at once and whatever a lease's clock says, every
  write made under a lease, every grant and every renewal of one; a
  reactivation voids every lease of the earlier epoch. What needs no lease
  goes on whatever the activation: a delivery is recorded and judged, an
  operation numbered, an incident raised or cleared, and a policy edited.
- **What a copy cannot bring.** The leases, the revisions of the margin
  pools and the activation log are the store's own tables, and no
  transfer copies them ([storage-migration.md](storage-migration.md)): a
  target starts with no lease, `inactive`, at epoch 0. `StoreIdentity::
  authority` is the check ALG-767 holds arming to.

**A transfer's record.** A store a transfer copied into holds, as the
`meta` row `transfer`, the record of that copy: its format, the source's
store ID and schema, `copying` or `copied`, and when it began and finished.
A store holds at most one, and takes no other copy. While it is `copying`,
the store holds part of its source, and every command but `data migrate`,
which finishes it, and `store status` refuses it. Every write but the
copy's own is refused too, from any process, by a guard each write reads
once it holds the tables it writes: a copy begins only after finding every
transferred table empty with those tables locked against writers, so a
write either commits before the copy looks, and the copy refuses the
store, or waits for the record and is refused.
[storage-migration.md](storage-migration.md) is the operator's side.

## Versioning and ownership

**One version for the whole store**, `meta.schema_version`, and one chain:
every schema change adds a step that brings version N to N + 1, never
edits an earlier step, and logs itself in `schema_migrations` (the version
reached, the version left, when, and the QuantForge version that ran it).
A fresh store runs the whole chain in one transaction and logs one step
from 0. Nothing is deleted by a step, and a step that rewrites a row keeps
the original beside it.

**Who owns which tables.** A story that adds tables adds a step and the DDL
for both backends to this page; nothing here claims the tables of a later
story exist yet.

<!-- begin: table owners -->
| Tables | Owner | Since |
| --- | --- | --- |
| `meta`, `candles` | QuantForge 0.1.0 | schema 1 |
| `bot_runs`, `order_events`, `closed_trades` | QuantForge 0.2.0; the identity columns and text IDs by QUA-37 | schema 2, 5 |
| `segments`, `segment_index`, `segment_dirty` | ALG-506 | schema 4 |
| `store_control`, `schema_migrations` | QUA-37 | schema 5 |
| `bundles`, `jobs` | QUA-358 (ALG-509) | schema 6 |
| `job_results` | QUA-356 (ALG-511) | schema 7 |
| `job_logs` | QUA-355 (ALG-512) | schema 8 |
| `automation_profiles`, `policy_revisions` | QUA-36 (ALG-735) | schema 9 |
| `signal_inbox`, `signal_deliveries`, `execution_operations`, `execution_intents`, `execution_orders`, `execution_fills`, `position_cycles`, `margin_reservations`, `execution_incidents`, `outbox_events`, and the store's own `position_leases`, `reservation_pools` and `store_control_events` | QUA-206 (ALG-738) | schema 10 |
| `job_provenance` | QUA-352 (ALG-516) | schema 11 |
| `order_transitions` | QUA-366 (ALG-690) | schema 12 |
| `account_events` | QUA-365 (ALG-691) | schema 13 |
| `execution_ledger_entries`, and the `accounting` column of `position_cycles` | QUA-188 (ALG-764) | schema 14 |
| Notifications | ALG-749 | a later schema |
<!-- end: table owners -->

**PostgreSQL** starts at schema 5 with the same version numbers and the
same steps from there on; a step that applies to a backend that never had
the earlier schema is the whole step's DDL for that backend.

**A later step.** A story that changes the schema, such as ALG-749's
notifications:

- adds one step for the next version on both backends in the same change:
  SQLite's to `src/storage/sqlite/migrate.rs`, PostgreSQL's to
  `src/storage/postgres/migrate.rs` with its DDL in
  `src/storage/postgres/schema.rs`; a PostgreSQL chain that stops short of
  SQLite's version fails the unit tests;
- adds its tables to the DDL of both backends below and to the owners
  table;
- never edits an earlier step, deletes nothing, and keeps a row it rewrites
  beside the original;
- leaves the keys a transfer reads in byte order collated `"C"` on
  PostgreSQL. Schema 6, the first step after schema 5, collated
  `segments.hash` and `bot_runs.run_id` so, and created `bundles.code_hash`
  so, since no index of schema 5 served that order
  ([storage-migration.md](storage-migration.md#verification));
- proves on both backends what the chain promises: a fresh store, a repeat
  that changes nothing, stores starting together that apply it once, a
  failure that rolls back whole, and an upgrade that keeps every row it
  found;
- keeps its records in the store the host selected, beside the candles and
  runs they describe. A job's provenance names segment hashes this store
  holds, and no release deletes a segment (see
  [Keeping segments](#keeping-segments)).

## The chain on SQLite

The chain runs when a store is opened, in `src/storage/sqlite/migrate.rs`.
Each step is one `BEGIN IMMEDIATE` transaction that re-reads the version
inside the transaction, applies the step, stamps the version and logs the
step. A step that fails rolls back whole and leaves the store at the last
completed one; two processes opening the same file serialize on the lock,
and the second finds the work done. A store from a newer build is refused
untouched (`StorageError::SchemaUnsupported`).

| Step | Build | What it does |
| --- | --- | --- |
| 0 → 1 | 0.1.0 | `meta` and `candles`. |
| 1 → 2 | 0.2.0 | `bot_runs`, `order_events` and `closed_trades`, with integer venue IDs. |
| 2 → 3 | development | Nothing: `state_json` gained a required `execution_mode`, which a run 0.2.0 wrote does not have and is never given by guesswork. |
| 3 → 4 | development | The segment tables, and one dirty mark per window that holds candles, so the next refresh packs the candles the earlier build stored. |
| 4 → 5 | QUA-37 | The identity columns of `bot_runs` (every existing run `legacy`, its `state_json` copied to `legacy_state_json`); `order_events` and `closed_trades` rebuilt with text IDs, every row and its `seq` copied, `raw_json` copied to `legacy_raw_json`; the numeric IDs inside `state_json` and `raw_json` rewritten as strings; `store_control` with a fresh ID, no environment, `inactive`, epoch 0; `schema_migrations`. |
| 5 → 6 | QUA-358 | `bundles` and `jobs`: the bundles a server was sent, and its jobs. |
| 6 → 7 | QUA-356 | `job_results`: the result files of the jobs that succeed. Every job an earlier build recorded stays as it was; none of them has a file, since no earlier build kept one. |
| 7 → 8 | QUA-355 | `job_logs`: what is kept of each job's log. No job an earlier build recorded has one, since no earlier build kept any. |
| 8 → 9 | QUA-36 | `automation_profiles` and `policy_revisions`: automation profiles and every revision of their policies. Both start empty: no earlier build recorded a profile. |
| 9 → 10 | QUA-206 | The execution store's tables: the signal inbox and its deliveries, the operations, the intents, orders, fills, position cycles, reservations and incidents, the event outbox, and the store's own leases, pool revisions and activation log. All start empty, and the store's record stays as it was: bound or not, and never activated by a step. |
| 10 → 11 | QUA-352 | `job_provenance`: each job's provenance, the reproducibility ledger. No job an earlier build ran has one, since no earlier build recorded any. |
| 11 → 12 | QUA-366 | `order_transitions`: the order journal, each order's lifecycle as its rows. No order an earlier build sent has any, since no earlier build kept one, and its `order_events` stay as they were. |
| 12 → 13 | QUA-365 | `account_events`: the account log, what an exchange told each live run of its fills and balances, and what fed the run. No run an earlier build drove has a row, since no earlier build kept any. |
| 13 → 14 | QUA-188 | `execution_ledger_entries`: a venue's own records of funding, fees, realized PnL and transfers, each kept once. It starts empty, since no earlier build kept any. `position_cycles` gains `accounting`, which says whether a cycle's PnL is final: every cycle an earlier build wrote is given what its own document says, and one with no PnL keeps none. Two indexes, for the operations that name a cycle and for the closed cycles whose accounting is not final. |

## The chain on PostgreSQL

The chain runs when `PostgresStore::init` opens a store, in
`src/storage/postgres/migrate.rs`; the DDL is in
`src/storage/postgres/schema.rs`. Each pass is one transaction whose first
statement takes the advisory lock `pg_advisory_xact_lock(5856459913882324289)`
(the bytes of `QFSCHEMA`), which PostgreSQL scopes to the database and
releases when the transaction ends. Under the lock the pass reads the
version, applies the step that leaves it (on a database without a schema,
the whole chain), stamps the version, logs the step and commits.
PostgreSQL's DDL is transactional, so a step that fails rolls back whole
and leaves the store at the last completed version, and processes starting
together wait on the lock and find the work done. The transaction is `READ
COMMITTED` whatever the server's default: a `REPEATABLE READ` snapshot
would be taken at the lock statement, before the previous holder
committed, and the waiting process would apply the step again.

| Step | Build | What it does |
| --- | --- | --- |
| 0 → 5 | QUA-125 | Every table of schema 5, as [below](#postgresql-ddl), and the store's control record: a fresh ID, no environment, `inactive`, epoch 0. A database without a schema runs the whole chain in one pass, logged as one step from 0. |
| 5 → 6 | QUA-358 | `bundles` and `jobs`, as [below](#schema-6-on-postgresql); `segments.hash` and `bot_runs.run_id` collated `"C"`. |
| 6 → 7 | QUA-356 | `job_results`, as [below](#schema-7-on-postgresql), its names collated `"C"` from the start. |
| 7 → 8 | QUA-355 | `job_logs`, as [below](#schema-8-on-postgresql), its job IDs collated `"C"` from the start. |
| 8 → 9 | QUA-36 | `automation_profiles` and `policy_revisions`, as [below](#schema-9-on-postgresql), their profile IDs collated `"C"` from the start. |
| 9 → 10 | QUA-206 | The execution store's tables, as [below](#schema-10-on-postgresql). Every table a transfer copies is keyed by a number, so none needs a collation of its own. |
| 10 → 11 | QUA-352 | `job_provenance`, as [below](#schema-11-on-postgresql), its job IDs collated `"C"` from the start. |
| 11 → 12 | QUA-366 | `order_transitions`, as [below](#schema-12-on-postgresql). A transfer reads it by its sequence number, so it needs no collation of its own. |
| 12 → 13 | QUA-365 | `account_events`, as [below](#schema-13-on-postgresql), read by a transfer by its sequence number too. |
| 13 → 14 | QUA-188 | `execution_ledger_entries`, `position_cycles.accounting` and two indexes, as [below](#schema-14-on-postgresql); every cycle an earlier build wrote is given what its own document says. A transfer reads the new table by its sequence number, so it needs no collation of its own. |

Refused untouched, before anything is created:

- a newer schema (`StorageError::SchemaUnsupported`);
- a schema that holds any of the tables below but no `meta`, or a `meta`
  that records no version: it is not a QuantForge store;
- a role whose `search_path` names no schema that exists.

The tables are created unqualified, in the first schema of the role's
`search_path` that exists, normally `public`: one store per database, as
one store per SQLite file. Give QuantForge a database of its own and a role
that may create tables in it. Nothing needs an extension. A pass is one
storage call, so a step finishes within the statement timeout (30 s) and
the call's deadline; a pass that loses its answer is
`StorageError::OutcomeUnknown`, and running `init` again is always safe.

## Legacy runs

A run written before schema 5 has `identity_source = 'legacy'`, no
environment and no account; a run 0.2.0 wrote has no `execution_mode` in
its `state_json` either. The migration marks and keeps such runs; it never
rewrites their meaning. `StoreControl::legacy_runs` lists them, and
`StoreControl::adopt_run` gives one the identity an operator verified
(`quantforge store adopt-run`): the store's environment, which must be
bound, and the account behind the credentials in hand for a live run.
A run without an execution mode takes the one the operator states, and the
record it had before is kept in `legacy_state_json`. Loading such a run
before its adoption fails with the adoption command in the message, and
`trade run --run-id` and `trade close` refuse a legacy run.

## Writing the journal

What every backend's run journal promises the process writing it, and
what it leaves to that process. The shared conformance cases hold both
backends to it, and `tests/live_engine.rs` runs the engine's dry runs and
resume checks on both.

- **Each write stands alone.** Creating a run, saving its state, and
  appending an order event or a closed trade are one statement each; a
  refused or failed write leaves nothing of itself. No write covers a state
  and an event together: the engine saves a run's position before it
  appends the order event that changed it, and a failed append never rolls
  that save back (safety rail 5), so an executed order's position is never
  lost to a journal row.
- **Nothing is retried below the caller.** A store never retries a write;
  a write whose answer was lost, or that the disk failed at its commit, is
  `StorageError::OutcomeUnknown`, for the caller to look at before writing
  again. Retrying a write and submitting an order are separate decisions: a
  failed save never sends an order again.
  [storage-durability.md](storage-durability.md) says what an answer means
  and how long one may take.
- **One process drives a run at a time.** The journal does not arbitrate
  between processes driving one run: the last save wins whatever its times
  (`journal.last_save_wins`), and appends never conflict, each a row of its
  own numbered by a sequence that never reuses a value, so two writers'
  rows interleave and each writer's keep their order. Who may drive is
  decided above the journal: for a futures position by its lease
  ([execution-store.md](execution-store.md#leases)), and by the arming
  guard of ALG-767.
- **A run belongs to its market and identity.** The latest run is found by
  exchange, symbol, interval and strategy, never across exchanges; a run
  resumed by its ID is checked against the invocation's market, strategy,
  execution mode, environment and account before anything is driven, and a
  legacy run is never resumed. Run IDs that tie compare byte by byte, as
  SQLite compares text; PostgreSQL sorts them `COLLATE "C"` whatever the
  database's collation.
- **A run records its strategy as the process that started it names it.**
  `strategy_name`, a column and a member of `state_json`, and
  `strategy_config`, a member of `state_json`, are the engine's caller's
  to say, and a resumed run has to match both, value for value. A Python
  strategy is its bundle's entry, such as `crossover.py:Crossover`, with
  `{"kind":"python","entry":…,"params":{…},"code_hash":"sha256:…"}`, so
  that a run is resumed only by the bundle that started it. The strategy in
  Rust that was built in until QUA-459 is `sma_cross` with
  `{"kind":"sma_cross","fast":20,"slow":50}`: its runs stay as they were
  recorded and are found by that name, and no build since resumes one. No
  schema step came with either form: the column and the member hold what
  they held, text and JSON.
- **Raw, not semantic.** The order events and closed trades record what
  they are given: the same order event twice is two rows, and nothing here
  deduplicates signals. The [order journal](#the-order-journal) and the
  [account log](#the-account-log) beside them are the exceptions, each of
  their rows kept once by its key; the
  [execution store](#keeping-the-execution-store)'s signal inbox, intents
  and ledger deduplicate in transactions and tables of their own.
- **Closed trades keep their Spot meaning.** A `closed_trades` row is a
  Spot round trip as QuantForge 0.2.0 defined it: its `gross_quote_pnl` is
  the exit price less the entry price, times the quantity, with no fee
  taken. A futures position's gross, fees, funding and net result belong to
  its cycle in the execution store, in the accounting types of ALG-733,
  never to these columns.

## The order journal

`order_transitions` (schema 12, ALG-690) holds every order QuantForge
sends, a run's and an operator's alike, as its lifecycle along the parity
matrix's `spot_order` machine: `PENDING_NEW` to `NEW`, `PARTIALLY_FILLED`,
and one of the final `FILLED`, `CANCELED`, `REJECTED` and `EXPIRED`. Each
row is one move: the state before (`from_status`, empty for the first row
the journal holds of an order) and after (`status`), with what the order
had executed in all then. `src/model/order/lifecycle.rs` decides every
row, and the cases in
[`tests/fixtures/order_lifecycle_cases.json`](../tests/fixtures/order_lifecycle_cases.json),
which `spikes/storage-contract/order_lifecycle_cases.py` writes
independently of the Rust code, hold it to these rules
(`tests/order_lifecycle.rs`), and every backend to reading back what it
was given ([storage-conformance.md](storage-conformance.md#the-run-journal),
the `journal.order_lifecycles` and `journal.transition*` scenarios).

- **A row before the request.** An order is recorded `PENDING_NEW`, with
  nothing executed, before its request goes out; where the store cannot
  take that row, the order is not sent. The exchange's answer, a lookup of
  the order, a report the exchange pushed on the account's stream, or a dry
  run's simulated fill moves it from there, each row saying which
  (`source`: `request`, `answer`, `query`, `stream` or `simulation`).
- **Its identity, whole.** A row names the exchange, the environment of
  the store that recorded it and the account the order was sent from
  (both as `bot_runs` spells them, and empty where there is none), the run
  that sent it (empty for an operator's order), the symbol, side and type,
  the client order ID, and the exchange's order ID from the first answer
  that carried it.
- **Totals as reported, exactly.** `executed_qty` and
  `cumulative_quote_qty` are the totals the report gave, as decimal text
  with their scale (`0.00700000`); `average_price` is the quote total over
  the executed total, exact to 12 places and rounded half to even beyond
  them, trailing zeros dropped, and empty where nothing executed or the
  quote total is not known. A report states its totals; one that says no
  more than the last row is a duplicate, and one that says less arrived
  late, and neither leaves a row, so a fill is never counted twice.
- **Refusals verbatim.** A refused order moves from `PENDING_NEW` to
  `REJECTED` with the refusal's kind in the exchange error vocabulary
  (`rejection_kind`, such as `insufficient_balance`), the exchange's own
  code where it sent one, and its reason word for word. A request whose
  answer was lost leaves the order `PENDING_NEW` until a lookup finds it.
- **Each row once.** `transition_key` names the row's point in its
  order's life: the exchange, environment, account and symbol, then the
  exchange's order ID, the state and the executed total once the exchange
  has given one, and before that the client order ID, the state and the
  moment the row was recorded. A row appended again, after an append
  whose outcome is unknown or from a report delivered twice, finds its key
  and adds nothing (`ON CONFLICT DO NOTHING` on both backends), and the
  append answers that it was held already. Retrying the append is the
  writer's decision, made without sending the order again: the database's
  retry boundary never includes the exchange.
- **Read by the order's identity.** `RunJournalStore::list_order_transitions`
  reads an order's rows by exchange, environment, account, symbol and
  client order ID (`OrderIdentity`), in the order they were appended: two
  accounts that give their orders one client ID never read each other's,
  and a missing environment or account matches only a missing one. An
  exchange takes a client ID again once its order is final, so the rows of
  one order are those with its exchange order ID, after the `PENDING_NEW`
  its first answer moved it from. Two writers may append them out of the
  order of its life, such as a live run that records a fill before the
  command that sent the order has its answer: the order stands where the
  row furthest along left it, whichever came last.
- **What is left open.** `RunJournalStore::unsettled_orders` answers the
  orders of one market and account (`OrderScope`) whose end the journal
  does not hold, each as its last row: every order the exchange gave an ID
  that none of its rows has final, and every request nothing has answered,
  which no row of its client ID follows. An order with an end anywhere
  among its rows has ended, whichever row came last. As it starts, as its
  [stream](#the-account-log) comes up, and at each poll while it has none, a
  live run asks the exchange for its own orders among these and for the
  operator's, but not for another run's, for the order it has on its way, or
  again for one the exchange did not know well after it was sent.
- **What was recorded since.** `RunJournalStore::list_order_transitions_since`
  answers every row of the orders of one market and account recorded at a
  moment or later, in the order they were appended. A live run is
  [compared with its exchange](reconciliation.md) by those from a day
  before the entry of what it holds, or, holding nothing, before the last
  round trip it closed or its start: the day covers a clock that differs
  from the exchange's.

The order events stay beside it as they were, raw and with duplicates
kept: what the exchange answered to a run's orders or, where the stream
settled one first, the report it pushed.

## The account log

`account_events` (schema 13, ALG-691) holds what an exchange told a live
run of its account while the run went on: the fills on its market, the
balances of the two assets it trades, and what fed it, which is the
exchange's stream or, while that is down, the run's own polls. Beside them
it holds what each comparison of the run's journal with the exchange came to
(QUA-364). A dry run has no rows, and a run on an exchange that pushes
nothing has those of its comparisons alone. Each row is one `AccountEvent`
(`src/model/user_data.rs`), of four kinds:

```json
{"Fill":{"source":"Stream","trade":{"symbol":"BTCUSDT","trade_id":"28457","order_id":"99","side":"Buy","price":"9990.00000000","qty":"0.01000000","quote_qty":"99.90000000","commission":"0.00001000","commission_asset":"BTC","time_ms":1767225600123}}}
{"Balances":{"source":"Query","balances":[{"asset":"USDT","free":"900.10000000","locked":"0.00000000"}]}}
{"Feed":{"Live":{"connection":2,"subscription":"0","orders":1,"fills":3,"complete":true}}}
{"Feed":{"Polling":{"reason":"the exchange closed the connection","kind":null,"code":null}}}
{"Feed":"Ended"}
{"Reconciliation":{"trigger":"Start","position_qty":"0.00999000","drifts":[{"class":"OrderMissing","action":"Adopt","order":{"client_order_id":"qf-entry-1a2b3c4d-mjuohs00","venue_order_id":"99","side":"Buy","status":"Filled","executed_qty":"0.01000000"},"detail":"BUY order qf-entry-1a2b3c4d-mjuohs00 (venue order 99) executed 0.01000000 BTC, which the run's position lacked","remedy":null}]}}
```

- **The JSON is the row.** `event_json` is what a read answers, exactly:
  amounts are decimal text with their scale, and a row whose JSON does not
  read back as it is written is refused, never rounded. `kind` (`fill`,
  `balances`, `feed` or `reconciliation`) is the copy a read selects by,
  `venue_time_ms` when the exchange says it happened, and empty for a row
  that is the run's own, and `recorded_at_ms` when the run recorded it. No
  schema step came with the fourth kind: the column takes it as text.
- **Each fill once.** A fill's `event_key` is
  `fill|<symbol>|<order id>|<trade id>`, in the exchange's own IDs, so a
  fill the stream pushed, pushed again, or that was read back from the
  account's trades after an outage leaves one row, whichever came first,
  and its `source` says which: `Stream` or `Query`. Every fill of the
  account's on the market is one, an operator's order's among them. A read
  of the account's trades reaches back a minute before the run started,
  since the exchange dates a trade and this machine the run's start: a fill
  the account made within that minute is a row too, as one read back. Any
  other row's key ends in an ID of its own.
- **Balances as they stand.** A row holds what the account had free and
  locked of the run's base and quote assets after a change, not the change,
  so the newest row is all the run knew last. What the account held between
  two rows is not there where no stream was up, or the store did not take
  the row that said so. A change of another asset's balance is not recorded.
- **What fed the run.** `Live` says a connection was up and what it missed
  made up for: which of the run's connections it was, how many orders had
  moved meanwhile, how many fills were read back, and whether every such
  read since the run was started or resumed reached back to what the log
  held. `complete` denies it from the first one that did not, where the
  account had made more trades than the 1,000 a read lists: the fills before
  them may be missing from the log for good. It denies it as well once two
  reads in a row, the second 2 seconds or more after the first, have listed
  less than an order had executed. No other row says so: what a poll found
  is in the log once the next connection is up. `Polling` says the stream was
  lost, or never opened, and why, with the exchange error's kind and code
  where one said so. `Ended` is the run's end; a run that was killed has
  none.
- **Each comparison, whatever it came to.** `trigger` says what the run was
  compared for: its `Start`, its stream back (`Reconnect`), or an order of
  its own that it had not sent (`Execution`). `position_qty` is what it held
  once that was done, and `drifts` each place where the two differed, none
  where they agree: its `class`, the `action` taken, the `order` it is about
  where it is about one, and in `detail` and `remedy` the words the run and
  `monitor status` say it in. [reconciliation.md](reconciliation.md) lists
  them. The row is a record alone: a run that starts again compares anew,
  and one whose store does not take the row goes on, or halts, all the
  same.
- **No credential.** The adapter takes the API key and the signature out of
  an error before anything reads it, so a `reason` never holds one, though
  the exchange's answer may.
- **Written beside the run, never before its position.** The fills of an
  order the run sent are recorded once the run has recorded what the order
  left, or has failed to, whether the stream brought them or a read of the
  account's trades did. A fill the store does not take costs the run
  nothing: it is kept and tried again where the stream brought it or it was
  waiting for its order, and read back from the exchange otherwise
  ([storage-durability.md](storage-durability.md#retrying)).

`monitor status` shows the newest `Feed`, `Balances` and `Reconciliation` of
the run it reports, and when the first `Live` row that is not `complete` was
recorded, of the newest 10,000 `Feed` rows: where the run has more, an older
one may have said so first, and the report says that.
The scenarios `journal.account_*` hold both backends to one answer
([storage-conformance.md](storage-conformance.md#the-run-journal)).

## SQLite DDL

The schema a fresh store ends up with, and every migrated store equals
(`tests/storage/migration.rs` compares their columns and indexes). The
step DDL is in `src/storage/sqlite/`, where the text 0.1.0 and 0.2.0 wrote
is kept verbatim.

<!-- begin: sqlite schema -->
```sql
CREATE TABLE meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

CREATE TABLE candles (
  exchange TEXT NOT NULL,
  symbol TEXT NOT NULL,
  interval TEXT NOT NULL,
  open_time_ms INTEGER NOT NULL,
  close_time_ms INTEGER NOT NULL,
  open TEXT NOT NULL,
  high TEXT NOT NULL,
  low TEXT NOT NULL,
  close TEXT NOT NULL,
  volume TEXT NOT NULL,
  trades INTEGER,
  PRIMARY KEY (exchange, symbol, interval, open_time_ms)
);
CREATE INDEX idx_candles_market_time
  ON candles(exchange, symbol, interval, open_time_ms);

CREATE TABLE bot_runs (
  run_id TEXT PRIMARY KEY,
  exchange TEXT NOT NULL,
  symbol TEXT NOT NULL,
  interval TEXT NOT NULL,
  strategy_name TEXT NOT NULL,
  status TEXT NOT NULL,
  state_json TEXT NOT NULL,
  started_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  stopped_at_ms INTEGER,
  last_error TEXT,
  environment TEXT,
  account_kind TEXT,
  account_id TEXT,
  identity_source TEXT NOT NULL DEFAULT 'legacy',
  identity_at_ms INTEGER,
  legacy_state_json TEXT
);
CREATE INDEX idx_bot_runs_market
  ON bot_runs(exchange, symbol, interval, strategy_name, updated_at_ms DESC);

CREATE TABLE order_events (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  run_id TEXT NOT NULL,
  symbol TEXT NOT NULL,
  side TEXT NOT NULL,
  order_type TEXT NOT NULL,
  status TEXT NOT NULL,
  order_id TEXT,
  client_order_id TEXT,
  transact_time_ms INTEGER,
  raw_json TEXT NOT NULL,
  legacy_raw_json TEXT
);
CREATE INDEX idx_order_events_run
  ON order_events(run_id, seq DESC);

CREATE TABLE closed_trades (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  run_id TEXT NOT NULL,
  symbol TEXT NOT NULL,
  entry_time_ms INTEGER NOT NULL,
  exit_time_ms INTEGER NOT NULL,
  entry_price TEXT NOT NULL,
  exit_price TEXT NOT NULL,
  qty TEXT NOT NULL,
  gross_quote_pnl TEXT NOT NULL,
  entry_order_id TEXT,
  exit_order_id TEXT
);
CREATE INDEX idx_closed_trades_run
  ON closed_trades(run_id, seq DESC);

CREATE TABLE segments (
  hash TEXT PRIMARY KEY,
  format INTEGER NOT NULL,
  payload_len INTEGER NOT NULL,
  data BLOB NOT NULL
);

CREATE TABLE segment_index (
  exchange TEXT NOT NULL,
  symbol TEXT NOT NULL,
  interval TEXT NOT NULL,
  window_start_ms INTEGER NOT NULL,
  first_open_ms INTEGER NOT NULL,
  last_open_ms INTEGER NOT NULL,
  bar_count INTEGER NOT NULL,
  hash TEXT NOT NULL,
  PRIMARY KEY (exchange, symbol, interval, window_start_ms)
);

CREATE TABLE segment_dirty (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  exchange TEXT NOT NULL,
  symbol TEXT NOT NULL,
  interval TEXT NOT NULL,
  window_start_ms INTEGER NOT NULL,
  UNIQUE (exchange, symbol, interval, window_start_ms)
);

CREATE TABLE store_control (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  store_id TEXT NOT NULL,
  environment TEXT,
  activation TEXT NOT NULL,
  activation_epoch INTEGER NOT NULL,
  changed_at_ms INTEGER NOT NULL
);

CREATE TABLE schema_migrations (
  version INTEGER PRIMARY KEY,
  from_version INTEGER NOT NULL,
  applied_at_ms INTEGER NOT NULL,
  quantforge_version TEXT NOT NULL
);

CREATE TABLE bundles (
  code_hash TEXT PRIMARY KEY,
  size_bytes INTEGER NOT NULL,
  data BLOB NOT NULL,
  stored_at_ms INTEGER NOT NULL
);

CREATE TABLE jobs (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  job_id TEXT NOT NULL UNIQUE,
  state TEXT NOT NULL,
  bundle_hash TEXT NOT NULL,
  request_json TEXT NOT NULL,
  submitted_at_ms INTEGER NOT NULL,
  started_at_ms INTEGER,
  finished_at_ms INTEGER,
  results_json TEXT,
  failure_json TEXT
);
CREATE INDEX idx_jobs_state
  ON jobs(state, seq);

CREATE TABLE job_results (
  hash TEXT PRIMARY KEY,
  size_bytes INTEGER NOT NULL,
  data BLOB NOT NULL,
  stored_at_ms INTEGER NOT NULL
);

CREATE TABLE job_logs (
  job_id TEXT PRIMARY KEY,
  log_json TEXT NOT NULL,
  stored_at_ms INTEGER NOT NULL
);

CREATE TABLE automation_profiles (
  profile_id TEXT PRIMARY KEY,
  venue TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  category TEXT NOT NULL,
  owner_tag TEXT NOT NULL UNIQUE,
  created_at_ms INTEGER NOT NULL
);

CREATE TABLE policy_revisions (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  profile_id TEXT NOT NULL,
  revision INTEGER NOT NULL,
  changed_at_ms INTEGER NOT NULL,
  policy_json TEXT NOT NULL,
  UNIQUE (profile_id, revision)
);

CREATE TABLE signal_inbox (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT NOT NULL,
  signal_id TEXT NOT NULL,
  payload_hash TEXT NOT NULL,
  state TEXT NOT NULL,
  refusal TEXT,
  revision INTEGER NOT NULL,
  signal_json TEXT NOT NULL,
  received_at_ms INTEGER NOT NULL,
  judged_at_ms INTEGER,
  UNIQUE (venue, category, environment, account_kind, account_id, profile_id, signal_id)
);
CREATE INDEX idx_signal_inbox_state
  ON signal_inbox(state, seq);

CREATE TABLE signal_deliveries (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT NOT NULL,
  signal_id TEXT NOT NULL,
  disposition TEXT NOT NULL,
  payload_hash TEXT NOT NULL,
  payload TEXT,
  fire_time_ms INTEGER NOT NULL,
  received_at_ms INTEGER NOT NULL
);
CREATE INDEX idx_signal_deliveries_signal
  ON signal_deliveries(venue, category, environment, account_kind, account_id, profile_id, signal_id, seq);

CREATE TABLE execution_operations (
  operation_id INTEGER PRIMARY KEY AUTOINCREMENT,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT,
  kind TEXT NOT NULL,
  operation_key TEXT,
  symbol TEXT NOT NULL,
  signal_id TEXT,
  cycle_id INTEGER,
  replace_state TEXT,
  revision INTEGER NOT NULL,
  operation_json TEXT NOT NULL,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  UNIQUE (venue, category, environment, account_kind, account_id, operation_key)
);
CREATE INDEX idx_execution_operations_replace
  ON execution_operations(replace_state, operation_id);

CREATE TABLE execution_intents (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT NOT NULL,
  signal_id TEXT NOT NULL,
  kind TEXT NOT NULL,
  symbol TEXT NOT NULL,
  side TEXT NOT NULL,
  state TEXT NOT NULL,
  entry_slot INTEGER,
  operation_id INTEGER,
  cycle_id INTEGER,
  revision INTEGER NOT NULL,
  intent_json TEXT NOT NULL,
  created_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  UNIQUE (venue, category, environment, account_kind, account_id, profile_id, signal_id),
  UNIQUE (venue, category, environment, account_kind, account_id, symbol, entry_slot)
);
CREATE INDEX idx_execution_intents_state
  ON execution_intents(state, seq);
CREATE INDEX idx_execution_intents_position
  ON execution_intents(venue, category, environment, account_kind, account_id, symbol, state, seq);

CREATE TABLE execution_orders (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT,
  operation_id INTEGER NOT NULL,
  client_order_id TEXT NOT NULL,
  symbol TEXT NOT NULL,
  venue_order_id TEXT,
  phase TEXT NOT NULL,
  revision INTEGER NOT NULL,
  order_json TEXT NOT NULL,
  recorded_at_ms INTEGER NOT NULL,
  updated_at_ms INTEGER NOT NULL,
  UNIQUE (venue, category, environment, account_kind, account_id, client_order_id)
);
CREATE INDEX idx_execution_orders_operation
  ON execution_orders(operation_id, seq);

CREATE TABLE execution_fills (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT,
  symbol TEXT NOT NULL,
  trade_id TEXT NOT NULL,
  venue_order_id TEXT NOT NULL,
  operation_id INTEGER,
  cycle_id INTEGER,
  fill_json TEXT NOT NULL,
  time_ms INTEGER NOT NULL,
  recorded_at_ms INTEGER NOT NULL,
  UNIQUE (venue, category, environment, account_kind, account_id, symbol, trade_id)
);
CREATE INDEX idx_execution_fills_cycle
  ON execution_fills(cycle_id, seq);

CREATE TABLE position_cycles (
  cycle_id INTEGER PRIMARY KEY,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT NOT NULL,
  symbol TEXT NOT NULL,
  side TEXT NOT NULL,
  protection TEXT NOT NULL,
  open_slot INTEGER,
  revision INTEGER NOT NULL,
  cycle_json TEXT NOT NULL,
  opened_at_ms INTEGER NOT NULL,
  closed_at_ms INTEGER,
  updated_at_ms INTEGER NOT NULL,
  accounting TEXT,
  UNIQUE (venue, category, environment, account_kind, account_id, symbol, open_slot)
);
CREATE INDEX idx_position_cycles_open
  ON position_cycles(open_slot, cycle_id);

CREATE TABLE margin_reservations (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT NOT NULL,
  operation_id INTEGER NOT NULL UNIQUE,
  symbol TEXT NOT NULL,
  pool TEXT NOT NULL,
  state TEXT NOT NULL,
  revision INTEGER NOT NULL,
  reservation_json TEXT NOT NULL,
  reserved_at_ms INTEGER NOT NULL,
  released_at_ms INTEGER
);
CREATE INDEX idx_margin_reservations_pool
  ON margin_reservations(venue, environment, account_kind, account_id, pool, state, seq);

CREATE TABLE execution_incidents (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT NOT NULL,
  incident_key TEXT NOT NULL,
  kind TEXT NOT NULL,
  symbol TEXT,
  state TEXT NOT NULL,
  revision INTEGER NOT NULL,
  incident_json TEXT NOT NULL,
  opened_at_ms INTEGER NOT NULL,
  cleared_at_ms INTEGER,
  UNIQUE (venue, category, environment, account_kind, account_id, incident_key)
);
CREATE INDEX idx_execution_incidents_state
  ON execution_incidents(state, seq);

CREATE TABLE outbox_events (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT,
  event_key TEXT NOT NULL,
  kind TEXT NOT NULL,
  delivery TEXT NOT NULL,
  revision INTEGER NOT NULL,
  event_json TEXT NOT NULL,
  created_at_ms INTEGER NOT NULL,
  delivery_at_ms INTEGER,
  UNIQUE (venue, category, environment, account_kind, account_id, event_key)
);
CREATE INDEX idx_outbox_events_delivery
  ON outbox_events(delivery, seq);

CREATE TABLE position_leases (
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  symbol TEXT NOT NULL,
  fence INTEGER NOT NULL,
  holder TEXT,
  profile_id TEXT,
  activation_epoch INTEGER,
  acquired_at_ms INTEGER,
  expires_at_ms INTEGER,
  PRIMARY KEY (venue, category, environment, account_kind, account_id, symbol)
);

CREATE TABLE reservation_pools (
  venue TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  pool TEXT NOT NULL,
  revision INTEGER NOT NULL,
  PRIMARY KEY (venue, environment, account_kind, account_id, pool)
);

CREATE TABLE store_control_events (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  from_activation TEXT NOT NULL,
  to_activation TEXT NOT NULL,
  activation_epoch INTEGER NOT NULL,
  changed_at_ms INTEGER NOT NULL
);

CREATE TABLE job_provenance (
  job_id TEXT PRIMARY KEY,
  identity TEXT NOT NULL,
  provenance_json TEXT NOT NULL,
  backend TEXT NOT NULL,
  schema_version INTEGER NOT NULL,
  recorded_at_ms INTEGER NOT NULL
);

CREATE TABLE order_transitions (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  transition_key TEXT NOT NULL UNIQUE,
  exchange TEXT NOT NULL,
  environment TEXT,
  account_kind TEXT,
  account_id TEXT,
  run_id TEXT,
  symbol TEXT NOT NULL,
  side TEXT NOT NULL,
  order_type TEXT NOT NULL,
  client_order_id TEXT NOT NULL,
  venue_order_id TEXT,
  from_status TEXT,
  status TEXT NOT NULL,
  executed_qty TEXT NOT NULL,
  cumulative_quote_qty TEXT,
  average_price TEXT,
  rejection_kind TEXT,
  rejection_code INTEGER,
  rejection_reason TEXT,
  source TEXT NOT NULL,
  venue_time_ms INTEGER,
  recorded_at_ms INTEGER NOT NULL
);
CREATE INDEX idx_order_transitions_order
  ON order_transitions(exchange, symbol, client_order_id, seq);

CREATE TABLE account_events (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  run_id TEXT NOT NULL,
  event_key TEXT NOT NULL,
  kind TEXT NOT NULL,
  event_json TEXT NOT NULL,
  venue_time_ms INTEGER,
  recorded_at_ms INTEGER NOT NULL,
  UNIQUE (run_id, event_key)
);
CREATE INDEX idx_account_events_run
  ON account_events(run_id, kind, seq DESC);

CREATE TABLE execution_ledger_entries (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT,
  symbol TEXT,
  entry_kind TEXT NOT NULL,
  entry_id TEXT NOT NULL,
  asset TEXT NOT NULL,
  amount TEXT NOT NULL,
  trade_id TEXT,
  cycle_id INTEGER,
  ledger_entry_json TEXT NOT NULL,
  time_ms INTEGER NOT NULL,
  recorded_at_ms INTEGER NOT NULL,
  UNIQUE (venue, category, environment, account_kind, account_id, entry_kind, entry_id)
);
CREATE INDEX idx_execution_ledger_entries_cycle
  ON execution_ledger_entries(cycle_id, seq);

CREATE INDEX idx_execution_operations_cycle
  ON execution_operations(cycle_id, operation_id);

CREATE INDEX idx_position_cycles_provisional
  ON position_cycles(cycle_id)
  WHERE protection = 'closed' AND (accounting IS NULL OR accounting <> 'final');
```
<!-- end: sqlite schema -->

## PostgreSQL DDL

The schema `PostgresStore::init` creates, as it runs it:
`src/storage/postgres/schema.rs` holds this text, and a unit test holds
the two equal line for line. `tests/storage/postgres/schema.rs` compares
the catalog of a fresh database with it, and `tests/storage/docs.rs`
checks that it names the tables and columns of the SQLite schema and
nothing else. The mapping follows ADR 0001:

- Decimals stay `TEXT`, written with `to_string`, so PostgreSQL returns
  the text SQLite returns, scale included (`1.10` is never `1.1`). No
  `NUMERIC` or `REAL` column, and no `CHECK` on a decimal, changes or
  refuses text: a store holds what was written, inexact text written
  behind its back included, and a read refuses what it cannot hold
  exactly, as on SQLite ([Identities](#identities)).
- Timestamps are `BIGINT` milliseconds, and a trade count is a `u64`
  stored in a signed column, as on SQLite.
- A sequence number is an identity column that never reuses a value, as
  `AUTOINCREMENT` never does.
- `INSERT OR REPLACE` becomes `ON CONFLICT ... DO UPDATE` with a fresh
  identity value (`SET id = DEFAULT`), and `IS NOT` becomes `IS DISTINCT
  FROM`.

<!-- begin: postgres schema -->
```sql
CREATE TABLE meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

CREATE TABLE candles (
  exchange TEXT NOT NULL,
  symbol TEXT NOT NULL,
  interval TEXT NOT NULL,
  open_time_ms BIGINT NOT NULL,
  close_time_ms BIGINT NOT NULL,
  open TEXT NOT NULL,
  high TEXT NOT NULL,
  low TEXT NOT NULL,
  close TEXT NOT NULL,
  volume TEXT NOT NULL,
  trades BIGINT,
  PRIMARY KEY (exchange, symbol, interval, open_time_ms)
);

CREATE TABLE bot_runs (
  run_id TEXT PRIMARY KEY,
  exchange TEXT NOT NULL,
  symbol TEXT NOT NULL,
  interval TEXT NOT NULL,
  strategy_name TEXT NOT NULL,
  status TEXT NOT NULL,
  state_json TEXT NOT NULL,
  started_at_ms BIGINT NOT NULL,
  updated_at_ms BIGINT NOT NULL,
  stopped_at_ms BIGINT,
  last_error TEXT,
  environment TEXT,
  account_kind TEXT,
  account_id TEXT,
  identity_source TEXT NOT NULL DEFAULT 'legacy',
  identity_at_ms BIGINT,
  legacy_state_json TEXT
);
CREATE INDEX idx_bot_runs_market
  ON bot_runs(exchange, symbol, interval, strategy_name, updated_at_ms DESC);

CREATE TABLE order_events (
  seq BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  run_id TEXT NOT NULL,
  symbol TEXT NOT NULL,
  side TEXT NOT NULL,
  order_type TEXT NOT NULL,
  status TEXT NOT NULL,
  order_id TEXT,
  client_order_id TEXT,
  transact_time_ms BIGINT,
  raw_json TEXT NOT NULL,
  legacy_raw_json TEXT
);
CREATE INDEX idx_order_events_run
  ON order_events(run_id, seq DESC);

CREATE TABLE closed_trades (
  seq BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  run_id TEXT NOT NULL,
  symbol TEXT NOT NULL,
  entry_time_ms BIGINT NOT NULL,
  exit_time_ms BIGINT NOT NULL,
  entry_price TEXT NOT NULL,
  exit_price TEXT NOT NULL,
  qty TEXT NOT NULL,
  gross_quote_pnl TEXT NOT NULL,
  entry_order_id TEXT,
  exit_order_id TEXT
);
CREATE INDEX idx_closed_trades_run
  ON closed_trades(run_id, seq DESC);

CREATE TABLE segments (
  hash TEXT PRIMARY KEY,
  format INTEGER NOT NULL,
  payload_len INTEGER NOT NULL,
  data BYTEA NOT NULL
);

CREATE TABLE segment_index (
  exchange TEXT NOT NULL,
  symbol TEXT NOT NULL,
  interval TEXT NOT NULL,
  window_start_ms BIGINT NOT NULL,
  first_open_ms BIGINT NOT NULL,
  last_open_ms BIGINT NOT NULL,
  bar_count INTEGER NOT NULL,
  hash TEXT NOT NULL,
  PRIMARY KEY (exchange, symbol, interval, window_start_ms)
);

CREATE TABLE segment_dirty (
  id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  exchange TEXT NOT NULL,
  symbol TEXT NOT NULL,
  interval TEXT NOT NULL,
  window_start_ms BIGINT NOT NULL,
  UNIQUE (exchange, symbol, interval, window_start_ms)
);

CREATE TABLE store_control (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  store_id TEXT NOT NULL,
  environment TEXT,
  activation TEXT NOT NULL,
  activation_epoch INTEGER NOT NULL,
  changed_at_ms BIGINT NOT NULL
);

CREATE TABLE schema_migrations (
  version INTEGER PRIMARY KEY,
  from_version INTEGER NOT NULL,
  applied_at_ms BIGINT NOT NULL,
  quantforge_version TEXT NOT NULL
);
```
<!-- end: postgres schema -->

The indexes are SQLite's, except where a query plan says otherwise;
[postgres-query-plans.md](postgres-query-plans.md) records, on
representative data, the index each query the stores run is planned on:

<!-- begin: postgres index differences -->
- `idx_candles_market_time`: not on PostgreSQL. It repeats the candles
  primary key column for column; the key serves every candle query, and a
  copy would double every upsert's index writes on the largest table
<!-- end: postgres index differences -->

A BRIN index on `candles(open_time_ms)` was evaluated and is not built: no
query the stores run picks it, since every candle query names its market
([the evaluation](postgres-query-plans.md#brin)).

### Schema 6 on PostgreSQL

The step after schema 5, `SCHEMA_6` in `src/storage/postgres/schema.rs`,
held equal to this text by the same unit test. A database without a schema
runs it after the block above, in the same pass, so a fresh store and an
upgraded one end the same:

<!-- begin: postgres step 6 -->
```sql
ALTER TABLE segments ALTER COLUMN hash TYPE TEXT COLLATE "C";
ALTER TABLE bot_runs ALTER COLUMN run_id TYPE TEXT COLLATE "C";

CREATE TABLE bundles (
  code_hash TEXT COLLATE "C" PRIMARY KEY,
  size_bytes BIGINT NOT NULL,
  data BYTEA NOT NULL,
  stored_at_ms BIGINT NOT NULL
);

CREATE TABLE jobs (
  seq BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  job_id TEXT NOT NULL UNIQUE,
  state TEXT NOT NULL,
  bundle_hash TEXT NOT NULL,
  request_json TEXT NOT NULL,
  submitted_at_ms BIGINT NOT NULL,
  started_at_ms BIGINT,
  finished_at_ms BIGINT,
  results_json TEXT,
  failure_json TEXT
);
CREATE INDEX idx_jobs_state
  ON jobs(state, seq);
```
<!-- end: postgres step 6 -->

### Schema 7 on PostgreSQL

The step after schema 6, `SCHEMA_7`, held to this text the same way:

<!-- begin: postgres step 7 -->
```sql
CREATE TABLE job_results (
  hash TEXT COLLATE "C" PRIMARY KEY,
  size_bytes BIGINT NOT NULL,
  data BYTEA NOT NULL,
  stored_at_ms BIGINT NOT NULL
);
```
<!-- end: postgres step 7 -->

### Schema 8 on PostgreSQL

The step after schema 7, `SCHEMA_8`, held to this text the same way:

<!-- begin: postgres step 8 -->
```sql
CREATE TABLE job_logs (
  job_id TEXT COLLATE "C" PRIMARY KEY,
  log_json TEXT NOT NULL,
  stored_at_ms BIGINT NOT NULL
);
```
<!-- end: postgres step 8 -->

### Schema 9 on PostgreSQL

The step after schema 8, `SCHEMA_9`, held to this text the same way:

<!-- begin: postgres step 9 -->
```sql
CREATE TABLE automation_profiles (
  profile_id TEXT COLLATE "C" PRIMARY KEY,
  venue TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  category TEXT NOT NULL,
  owner_tag TEXT NOT NULL UNIQUE,
  created_at_ms BIGINT NOT NULL
);

CREATE TABLE policy_revisions (
  seq BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  profile_id TEXT COLLATE "C" NOT NULL,
  revision BIGINT NOT NULL,
  changed_at_ms BIGINT NOT NULL,
  policy_json TEXT NOT NULL,
  UNIQUE (profile_id, revision)
);
```
<!-- end: postgres step 9 -->

### Schema 10 on PostgreSQL

The step after schema 9, `SCHEMA_10` in
`src/storage/postgres/execution/schema.rs`, held to this text the same way.
Every number is a `BIGINT`, so one parameter type serves them all:

<!-- begin: postgres step 10 -->
```sql
CREATE TABLE signal_inbox (
  seq BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT NOT NULL,
  signal_id TEXT NOT NULL,
  payload_hash TEXT NOT NULL,
  state TEXT NOT NULL,
  refusal TEXT,
  revision BIGINT NOT NULL,
  signal_json TEXT NOT NULL,
  received_at_ms BIGINT NOT NULL,
  judged_at_ms BIGINT,
  UNIQUE (venue, category, environment, account_kind, account_id, profile_id, signal_id)
);
CREATE INDEX idx_signal_inbox_state
  ON signal_inbox(state, seq);

CREATE TABLE signal_deliveries (
  seq BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT NOT NULL,
  signal_id TEXT NOT NULL,
  disposition TEXT NOT NULL,
  payload_hash TEXT NOT NULL,
  payload TEXT,
  fire_time_ms BIGINT NOT NULL,
  received_at_ms BIGINT NOT NULL
);
CREATE INDEX idx_signal_deliveries_signal
  ON signal_deliveries(venue, category, environment, account_kind, account_id, profile_id, signal_id, seq);

CREATE TABLE execution_operations (
  operation_id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT,
  kind TEXT NOT NULL,
  operation_key TEXT,
  symbol TEXT NOT NULL,
  signal_id TEXT,
  cycle_id BIGINT,
  replace_state TEXT,
  revision BIGINT NOT NULL,
  operation_json TEXT NOT NULL,
  created_at_ms BIGINT NOT NULL,
  updated_at_ms BIGINT NOT NULL,
  UNIQUE (venue, category, environment, account_kind, account_id, operation_key)
);
CREATE INDEX idx_execution_operations_replace
  ON execution_operations(replace_state, operation_id);

CREATE TABLE execution_intents (
  seq BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT NOT NULL,
  signal_id TEXT NOT NULL,
  kind TEXT NOT NULL,
  symbol TEXT NOT NULL,
  side TEXT NOT NULL,
  state TEXT NOT NULL,
  entry_slot BIGINT,
  operation_id BIGINT,
  cycle_id BIGINT,
  revision BIGINT NOT NULL,
  intent_json TEXT NOT NULL,
  created_at_ms BIGINT NOT NULL,
  updated_at_ms BIGINT NOT NULL,
  UNIQUE (venue, category, environment, account_kind, account_id, profile_id, signal_id),
  UNIQUE (venue, category, environment, account_kind, account_id, symbol, entry_slot)
);
CREATE INDEX idx_execution_intents_state
  ON execution_intents(state, seq);
CREATE INDEX idx_execution_intents_position
  ON execution_intents(venue, category, environment, account_kind, account_id, symbol, state, seq);

CREATE TABLE execution_orders (
  seq BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT,
  operation_id BIGINT NOT NULL,
  client_order_id TEXT NOT NULL,
  symbol TEXT NOT NULL,
  venue_order_id TEXT,
  phase TEXT NOT NULL,
  revision BIGINT NOT NULL,
  order_json TEXT NOT NULL,
  recorded_at_ms BIGINT NOT NULL,
  updated_at_ms BIGINT NOT NULL,
  UNIQUE (venue, category, environment, account_kind, account_id, client_order_id)
);
CREATE INDEX idx_execution_orders_operation
  ON execution_orders(operation_id, seq);

CREATE TABLE execution_fills (
  seq BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT,
  symbol TEXT NOT NULL,
  trade_id TEXT NOT NULL,
  venue_order_id TEXT NOT NULL,
  operation_id BIGINT,
  cycle_id BIGINT,
  fill_json TEXT NOT NULL,
  time_ms BIGINT NOT NULL,
  recorded_at_ms BIGINT NOT NULL,
  UNIQUE (venue, category, environment, account_kind, account_id, symbol, trade_id)
);
CREATE INDEX idx_execution_fills_cycle
  ON execution_fills(cycle_id, seq);

CREATE TABLE position_cycles (
  cycle_id BIGINT PRIMARY KEY,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT NOT NULL,
  symbol TEXT NOT NULL,
  side TEXT NOT NULL,
  protection TEXT NOT NULL,
  open_slot BIGINT,
  revision BIGINT NOT NULL,
  cycle_json TEXT NOT NULL,
  opened_at_ms BIGINT NOT NULL,
  closed_at_ms BIGINT,
  updated_at_ms BIGINT NOT NULL,
  UNIQUE (venue, category, environment, account_kind, account_id, symbol, open_slot)
);
CREATE INDEX idx_position_cycles_open
  ON position_cycles(open_slot, cycle_id);

CREATE TABLE margin_reservations (
  seq BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT NOT NULL,
  operation_id BIGINT NOT NULL UNIQUE,
  symbol TEXT NOT NULL,
  pool TEXT NOT NULL,
  state TEXT NOT NULL,
  revision BIGINT NOT NULL,
  reservation_json TEXT NOT NULL,
  reserved_at_ms BIGINT NOT NULL,
  released_at_ms BIGINT
);
CREATE INDEX idx_margin_reservations_pool
  ON margin_reservations(venue, environment, account_kind, account_id, pool, state, seq);

CREATE TABLE execution_incidents (
  seq BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT NOT NULL,
  incident_key TEXT NOT NULL,
  kind TEXT NOT NULL,
  symbol TEXT,
  state TEXT NOT NULL,
  revision BIGINT NOT NULL,
  incident_json TEXT NOT NULL,
  opened_at_ms BIGINT NOT NULL,
  cleared_at_ms BIGINT,
  UNIQUE (venue, category, environment, account_kind, account_id, incident_key)
);
CREATE INDEX idx_execution_incidents_state
  ON execution_incidents(state, seq);

CREATE TABLE outbox_events (
  seq BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT,
  event_key TEXT NOT NULL,
  kind TEXT NOT NULL,
  delivery TEXT NOT NULL,
  revision BIGINT NOT NULL,
  event_json TEXT NOT NULL,
  created_at_ms BIGINT NOT NULL,
  delivery_at_ms BIGINT,
  UNIQUE (venue, category, environment, account_kind, account_id, event_key)
);
CREATE INDEX idx_outbox_events_delivery
  ON outbox_events(delivery, seq);

CREATE TABLE position_leases (
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  symbol TEXT NOT NULL,
  fence BIGINT NOT NULL,
  holder TEXT,
  profile_id TEXT,
  activation_epoch BIGINT,
  acquired_at_ms BIGINT,
  expires_at_ms BIGINT,
  PRIMARY KEY (venue, category, environment, account_kind, account_id, symbol)
);

CREATE TABLE reservation_pools (
  venue TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  pool TEXT NOT NULL,
  revision BIGINT NOT NULL,
  PRIMARY KEY (venue, environment, account_kind, account_id, pool)
);

CREATE TABLE store_control_events (
  seq BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  from_activation TEXT NOT NULL,
  to_activation TEXT NOT NULL,
  activation_epoch BIGINT NOT NULL,
  changed_at_ms BIGINT NOT NULL
);
```
<!-- end: postgres step 10 -->

### Schema 11 on PostgreSQL

The step after schema 10, `SCHEMA_11`, held to this text the same way:

<!-- begin: postgres step 11 -->
```sql
CREATE TABLE job_provenance (
  job_id TEXT COLLATE "C" PRIMARY KEY,
  identity TEXT NOT NULL,
  provenance_json TEXT NOT NULL,
  backend TEXT NOT NULL,
  schema_version BIGINT NOT NULL,
  recorded_at_ms BIGINT NOT NULL
);
```
<!-- end: postgres step 11 -->

### Schema 12 on PostgreSQL

The step after schema 11, `SCHEMA_12`, held to this text the same way:

<!-- begin: postgres step 12 -->
```sql
CREATE TABLE order_transitions (
  seq BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  transition_key TEXT NOT NULL UNIQUE,
  exchange TEXT NOT NULL,
  environment TEXT,
  account_kind TEXT,
  account_id TEXT,
  run_id TEXT,
  symbol TEXT NOT NULL,
  side TEXT NOT NULL,
  order_type TEXT NOT NULL,
  client_order_id TEXT NOT NULL,
  venue_order_id TEXT,
  from_status TEXT,
  status TEXT NOT NULL,
  executed_qty TEXT NOT NULL,
  cumulative_quote_qty TEXT,
  average_price TEXT,
  rejection_kind TEXT,
  rejection_code BIGINT,
  rejection_reason TEXT,
  source TEXT NOT NULL,
  venue_time_ms BIGINT,
  recorded_at_ms BIGINT NOT NULL
);
CREATE INDEX idx_order_transitions_order
  ON order_transitions(exchange, symbol, client_order_id, seq);
```
<!-- end: postgres step 12 -->

### Schema 13 on PostgreSQL

The step after schema 12, `SCHEMA_13`, held to this text the same way:

<!-- begin: postgres step 13 -->
```sql
CREATE TABLE account_events (
  seq BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  run_id TEXT NOT NULL,
  event_key TEXT NOT NULL,
  kind TEXT NOT NULL,
  event_json TEXT NOT NULL,
  venue_time_ms BIGINT,
  recorded_at_ms BIGINT NOT NULL,
  UNIQUE (run_id, event_key)
);
CREATE INDEX idx_account_events_run
  ON account_events(run_id, kind, seq DESC);
```
<!-- end: postgres step 13 -->

### Schema 14 on PostgreSQL

The step after schema 13, `SCHEMA_14` in
`src/storage/postgres/execution/schema.rs`, held to this text the same way.
It is the first step that gives a table of an earlier one a column, which
PostgreSQL adds after the columns the table had, as SQLite does:

<!-- begin: postgres step 14 -->
```sql
CREATE TABLE execution_ledger_entries (
  seq BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  venue TEXT NOT NULL,
  category TEXT NOT NULL,
  environment TEXT NOT NULL,
  account_kind TEXT NOT NULL,
  account_id TEXT NOT NULL,
  profile_id TEXT,
  symbol TEXT,
  entry_kind TEXT NOT NULL,
  entry_id TEXT NOT NULL,
  asset TEXT NOT NULL,
  amount TEXT NOT NULL,
  trade_id TEXT,
  cycle_id BIGINT,
  ledger_entry_json TEXT NOT NULL,
  time_ms BIGINT NOT NULL,
  recorded_at_ms BIGINT NOT NULL,
  UNIQUE (venue, category, environment, account_kind, account_id, entry_kind, entry_id)
);
CREATE INDEX idx_execution_ledger_entries_cycle
  ON execution_ledger_entries(cycle_id, seq);

CREATE INDEX idx_execution_operations_cycle
  ON execution_operations(cycle_id, operation_id);

ALTER TABLE position_cycles ADD COLUMN accounting TEXT;
CREATE INDEX idx_position_cycles_provisional
  ON position_cycles(cycle_id)
  WHERE protection = 'closed' AND (accounting IS NULL OR accounting <> 'final');
```
<!-- end: postgres step 14 -->

After the DDL, in the same pass and on both backends, the step reads every
row of `position_cycles` and writes each cycle's `accounting` from its own
document, by the code that decides the column for every later write. A
cycle with no PnL keeps NULL. Nothing else of a row changes: not its
document, its revision or its times.

## Segments on PostgreSQL

The segment tables are SQLite's, and so is the protocol over them, which
the PostgreSQL segment store (QUA-112) follows. A refresh's loop and its
packing are the same code on both backends (`src/storage/refresh.rs`), and
`src/storage/postgres/segments/` is this protocol:

- **Blobs live in the store's own database.** `segments.data` is `BYTEA`,
  so PostgreSQL mode needs no SQLite file and no blob store beside it, and a
  blob commits with its index entry. A segment's payload is at most 266,416
  bytes before compression, too small for a separate blob store to repay the
  second system to run.
- **Blobs are immutable.** A segment row is inserted with `ON CONFLICT
  (hash) DO NOTHING` and never updated: a replaced segment stays loadable,
  and a hash a job's provenance names (QUA-352) stays there. Only an index
  entry moves to another hash, or goes when its window has no candles left.
- **Every mark is a revision.** Writing candles that change a window marks
  it with `INSERT ... ON CONFLICT (exchange, symbol, interval,
  window_start_ms) DO UPDATE SET id = DEFAULT`, in the writer's
  transaction: the mark's `id` is a fresh, larger revision each time.
- **Reads are one snapshot.** A refresh reads a window, and a plan its
  tip, dirty marks and index entries, each in one read-only `REPEATABLE
  READ` transaction. A refresh then packs with no transaction open, on the
  caller's thread, never on the bridge's workers.
- **A write-back publishes only what it read.** One `READ COMMITTED`
  transaction locks the window's mark (`SELECT id ... FOR UPDATE`), which
  holds back a writer re-marking it; finds none (another refresh did it:
  `elsewhere`), another revision (a writer marked it again: `dirty`), or
  the revision it read, in which case it inserts the blob, writes or
  removes the index entry, and deletes the mark by that revision, then
  commits. A plan never sees an index entry without its blob, or a window
  packed from candles older than its mark.
- **A lost answer repeats safely.** A write-back that loses its answer is
  `OutcomeUnknown`. Refreshing again is safe: the mark decides every step,
  so the window is found done or packed once more.

## Keeping segments

No release deletes a segment, on either backend. A segment a correction
replaced stays stored and opens under its name, because a job's provenance
(QUA-352) names the segments it read by hash, and a rerun must find their
bytes. The shared suite holds this on both backends with
`segments.correction_keeps_old_segment`, `segments.backfill_keeps_old_segment`
and `segments.emptied_window`.

**A job packs what it reads and no segment holds yet.** A job's range can
reach past the segments the index lists: into the window holding the
newest candle, and into windows waiting for a refresh. As the job starts,
the server packs the bars it reads from each such window into a segment of
the job's own, in the [segment format](segment-spec.md), and the store
keeps it as a row of `segments` in the change that records the job's
provenance ([Keeping provenance](#keeping-provenance)): no index entry
names it, and the provenance does. A window wholly inside the range packs
to the segment a refresh would build from the same candles, which is
stored once whichever writes it first; a part of a window packs to a
segment of its own. Either way the job's bars stay readable under their
names after a correction, a cutover or a restore.

Replaced segments take up space in proportion to what corrections replace.
A later story may reclaim it with an operator command. Nothing in 0.3 does,
and the rules below need no schema change:

- **What counts as a reference.** A segment may go only when no
  `segment_index` row and no retained provenance record names it. Both are
  read when the command runs; no reference is counted or cached.
- **Retention belongs to the records.** A job's provenance is kept as long
  as its job, which no release deletes (QUA-352), and a hash stays
  referenced for as long as a provenance names it. A segment has no clock of
  its own: the segments packed for a job are named by its provenance alone,
  and stay as long as it does.
- **The check and the delete are one transaction that keeps write-backs
  out.** A write-back can name a stored blob again at any moment, and `ON
  CONFLICT (hash) DO NOTHING` locks no row. So the transaction starts with
  `BEGIN IMMEDIATE` on SQLite and `LOCK TABLE segments IN SHARE MODE` on
  PostgreSQL. A write-back writes `segments` before its index entry, so it
  has either committed, and its entry is seen, or it waits and stores its
  blob again.
- **An operator runs it, nothing else.** A plan handed out before it ran can
  name a segment it removed: `load_segment` answers `None`, and the reader
  plans the range again.

## Keeping jobs

`serve run` keeps the bundles it was sent and the backtest jobs that run
them through the `JobStore` port, in the store the operator selected; the
shared suite's `jobs` group holds both backends to the same answers
([storage-conformance.md](storage-conformance.md#the-job-store)).

- **A bundle is stored once and never changed.** Its row is named by the
  SHA-256 of its canonical tar (`sha256:` and 64 lowercase hex digits), and
  storing it again changes nothing. No release deletes a bundle: a job's
  submission names it, and a job is never deleted either.
- **A job moves only forward.** `state` is `queued`, then `running`, then
  `succeeded` or `failed`; a queued or running job can be `cancelled`
  instead. Each move is one guarded statement or transaction that changes a
  row only from the state it expects, so a job never leaves a final state:
  ending a job that a cancel already ended changes nothing, and the cancel
  stands. Its times move forward too: the server reads its clock before a
  call that can wait while the job moves, so each move is stamped with the
  time it is given or the job's last stamp, whichever is later.
  `started_at_ms` is never before `submitted_at_ms`, and `finished_at_ms`
  never before either.
- **A claim takes the job submitted first.** `seq` orders submissions, and
  a claim moves the lowest queued `seq` to `running` in one statement:
  on PostgreSQL its subquery locks that row `FOR UPDATE SKIP LOCKED`, so
  claims at once each take a job of their own, and SQLite's single writer
  does the same. `idx_jobs_state` serves the claim and the startup scan.
- **What a row holds.** `request_json` is the submission as the server
  accepted it, its market's category named, and the job's input is read
  as it starts, from the segments holding its range and, for bars no
  segment holds yet, from the candles, and recorded as its provenance
  ([Keeping provenance](#keeping-provenance)); `results_json` is the results'
  JSON list and `failure_json` the protocol's error body. `started_at_ms`
  is empty until a claim, and stays empty for a job cancelled while
  queued.
- **A job's results are stored with its end.** Each file a succeeded job
  produced (its metrics, its trades and its equity curve,
  [result-spec.md](result-spec.md)) is one row of `job_results`, named by
  `hash`, the SHA-256 of the file as a client downloads it, which the job's
  `results_json` lists with the file's name, media type and size. The rows
  are written in the transaction that moves the job to `succeeded`: a job
  never lists a result the store does not hold, and an end that changes
  nothing, such as one that loses to a cancel, stores nothing. `size_bytes`
  is the file's size and `data` the file as one zstd frame, which the
  server unpacks and checks against `hash` before it sends a byte. A store
  never reads `data`; it keeps and returns it.
- **A result is stored once and never changed.** Two jobs that produce the
  same file share its row, the bytes stored first stay, and no release
  deletes a result: a job lists it, and a job is never deleted.
- **A job's log is stored once, when its run ends.** While a job runs, the
  server that runs it keeps the job's log in memory, within its limits;
  when the run ends, however it ends, what the server kept is written as
  one row of `job_logs`, under the job's ID, and never changed: a log
  stored again changes nothing. `log_json` is the server's JSON, which a
  store keeps and returns and never reads:
  `{"dropped_lines":N,"lines":[…],"progress":{"bars_done":…,"bars_total":…}}`,
  the lines as the protocol's `LogLine`s, numbered one after another from
  `N + 1`, the newest the server kept, with `N` the count of older lines it
  dropped, and `progress` left out when the job never said. A job that
  wrote nothing has no row, and neither has one whose server was killed
  before its run ended: its lines went with the server's memory. A log is
  refused for a job the store does not hold. Its row is written before the job's
  end is, so a store that says a job succeeded or failed holds the job's
  log already, and the server that ran the job tells whoever follows the
  log that it has ended only after both. A log the store does not take,
  because it fails the write or stays out of time through every try a
  job's writes get, is lost: the server records the error in its own log
  and writes the job's end all the same, since how a job did and what it
  produced matter more than what it said, and the job then has no row
  here. A cancel is the other exception: it is
  written as it is asked, while the job's worker is still being stopped, so
  a job can be `cancelled` for a moment before its log is stored, and the
  server that ran it answers from memory until then. A server killed
  between the two writes leaves a `running` job whose log is stored
  already: the next start fails the job, and its log stays.
- **One server runs a store's queue.** A server that starts fails every job
  its store holds as `running`, as a server that was killed leaves them,
  with `internal` and the reason; a server that stops fails the jobs it
  runs the same way. A cancel stops a job's worker only in the server that
  claimed it.

## Keeping provenance

`serve run` records each job's provenance through the `JobStore` port as
the job starts, before its worker runs: what the job runs on, the reproducibility
ledger a rerun reads ([the protocol](../src/protocol/jobs/mod.rs) is the
contract of what it holds). The shared suite's `jobs` group holds both
backends to the same answers.

- **One row per job, recorded once and never changed.** `job_id` names a
  job the store holds; a provenance recorded again changes nothing.
  `provenance_json` is the server's JSON, which a store keeps and returns
  and never reads: `{"format":1,"inputs":{…},"strategy":{…}}`, the
  protocol's `ProvenanceInputs` and `ProvenanceStrategy`. `identity` is the
  SHA-256 of the inputs as the protocol writes them, which the server checks
  the JSON against whenever it reads it back.
- **Where it was recorded is no part of what was run.** `backend` (`sqlite`
  or `postgres`) and `schema_version` are those of the store that recorded
  the row, and `recorded_at_ms` when: the same inputs on SQLite and on
  PostgreSQL have the same identity and JSON. No connection URL, user,
  password or credential is written here. A transfer copies the row as it
  is, so one recorded on SQLite says `sqlite` on its PostgreSQL copy.
- **It names only segments the store holds.** The record lists every
  segment holding a bar the job reads, and the change that records it
  refuses one the store does not hold. The segments the server packed for
  the job ([Keeping segments](#keeping-segments)) are written in that same
  change, `ON CONFLICT (hash) DO NOTHING`, so a refused record stores none
  of them.
- **One transaction.** On SQLite, one `BEGIN IMMEDIATE`. On PostgreSQL, one
  `READ COMMITTED` transaction that locks the job's row `FOR UPDATE`, so two
  records of one job take turns and the second finds the first, writes the
  record, then reads the copy guard, so an unfinished copy refuses it.
- **Kept as long as its job.** No release deletes a provenance, nor a job
  or a segment one names. A job an earlier build ran has none: step 11
  adds the table empty, and such a job is never rerun.

## What a server keeps

Everything `serve run` reads and keeps is a row of the store its settings
selected, on SQLite and on PostgreSQL alike: the candles it serves, which
`data sync` wrote, and what the server writes itself: the segments packed
from them, the bundles it was sent, its jobs, and each job's results, log
and provenance. It keeps nothing anywhere else. There is no cache
directory, no file beside the store and no blob store behind it, so
selecting PostgreSQL puts all of it in the database and leaves nothing in
a SQLite file (QUA-115); the scratch directories of its job workers go
with the workers, and hold nothing a server reads again
([worker-isolation.md](worker-isolation.md)). The three sections above are
the detail. This table is all a server writes, held to the schema by
`tests/storage/docs.rs`: the columns of bytes named here are every column
of bytes the schema has, and every table named here is one a transfer
copies.

<!-- begin: server artifacts -->
| What | Table | Named by | Its bytes | Written | Named in |
| --- | --- | --- | --- | --- | --- |
| A segment | `segments` | `hash`, the SHA-256 of its payload | `data`, the payload as one zstd frame | By a refresh, with the index entry that names it; or by a job as it starts, with the job's provenance | `segment_index.hash`, and the `inputs.data.segments` of a provenance |
| A bundle | `bundles` | `code_hash`, the SHA-256 of its canonical tar | `data`, the tar | By an upload | `jobs.bundle_hash`, and the `inputs.code_hash` of a provenance |
| A result file | `job_results` | `hash`, the SHA-256 of the file | `data`, the file as one zstd frame | With the end of the job that produced it | `jobs.results_json` |
| A job | `jobs` | `job_id` | none | At its submission, then once for each state it moves to | Its log and its provenance, by its ID |
| A job's log | `job_logs` | `job_id` | none: `log_json` is text | Once, as the job's run ends, before its end is written | Nothing |
| A job's provenance | `job_provenance` | `job_id` | none: `provenance_json` is text | Once, as the job starts, before its worker runs | Nothing |
<!-- end: server artifacts -->

- **The server's parent process owns all of it.** It alone reads and writes
  these rows, through the store's ports, with the store's pool and
  credentials ([Backends and ownership](#backends-and-ownership)). A job's
  worker is handed the job's bundle and its bars and hands back rows of a
  result; a client is handed bytes over HTTP and needs neither a database
  driver nor the store's URL. Neither ever holds a connection, a setting or
  a credential of the store.
- **A name is checked wherever its bytes are read.** A segment, a bundle
  and a result file are each named by the SHA-256 of their bytes, and a
  provenance is recorded under the identity of its inputs. The server
  holds what it read from its store to that name before it serves it, runs
  it or compares with it, so a row that was altered behind it is never
  taken for what it was: a segment or a result is refused as damaged, a
  job that would read an altered segment or run an altered bundle fails
  before any worker runs it, a provenance that no longer hashes to its
  identity is not shown, and a rerun is refused naming every segment and
  the bundle that the store no longer holds as recorded. Put back as it
  was, each is served and rerun from again. A log has no hash to be held
  to: one that does not read as a log is refused, and nothing more is
  checked of it.
- **A reference is written with what it names, or after it.** A job's
  results are stored in the change that ends the job; the segments packed
  for a job in the change that records its provenance, which refuses a
  segment the store does not hold; a segment's index entry in the change
  that stores the segment; and a job is accepted only for a bundle the
  store holds. No foreign key says so on either backend, and none has to
  while nothing is deleted: no release deletes a segment, a bundle, a
  result, a log, a provenance or a job, so a name once written stays good.
  A correction makes a new segment under a new name and leaves the old
  one, which a job that read it still names.
- **A transfer and a backup carry all of it.** `data migrate` copies and
  verifies each of these tables, bytes included
  ([storage-migration.md](storage-migration.md#what-is-copied)), and the
  tables each store keeps to itself hold no bytes. A store copied to
  PostgreSQL therefore answers a client what its source answered, byte for
  byte, and reruns its jobs to the same result; and a backup of the store,
  whichever backend holds it, is a backup of every artifact, with nothing
  beside it to collect. The cutover and the restore of ALG-768 start from
  this list.
- **The backend is no part of an artifact.** The same candles make the
  same segments, the same result files and the same identity on both
  backends, byte for byte. `job_provenance.backend` says which one
  recorded a job, `sqlite` or `postgres`, and that word is all a server
  tells a client of its store: never a URL, a user, a database's name or a
  path.

What holds a server to this on both backends: `tests/workers/frozen.rs`
runs the frozen day of [golden-parity.md](golden-parity.md) from history
through a job in a real worker to a verified rerun on each, and compares
every answer of the two; `tests/workers/artifacts.rs` corrects, alters and
deletes each kind of row behind a server and holds its answers to the same
words on each; and `quantforge-py/tests/test_server_stores.py` kills and
stops a real `serve run` on each and starts the next one on its store. A
store copied from SQLite into PostgreSQL, and one restored from a copy of
its file, are held to their source's answers by `tests/workers/provenance.rs`.

## Keeping policies

A store keeps automation profiles and every revision of their policies
through the `PolicyStore` port, in the store the operator selected; the
shared suite's `policies` group holds both backends to the same answers
([storage-conformance.md](storage-conformance.md#the-policy-store)).
[automation-policy.md](automation-policy.md) is the contract of what a
policy holds and how it changes; this section is what a store promises
about keeping one.

- **A profile is recorded once and never changed.** Its row of
  `automation_profiles` holds its ID and the identity it was created with:
  the venue, the environment, the account (`account_kind` is `venue` for an
  ID the venue issued and `key_fingerprint` for the fingerprint of an API
  key, as a run's is), the product family (`linear` or `inverse`) and the
  owner tag its client order IDs carry, which no other profile of the store
  shares. The first revision of its policy is written in the same
  transaction, so a store never holds a profile without a policy. A profile
  recorded again is refused, and so is a second profile with an owner tag
  the store already holds.
- **A store takes profiles of its own environment.** A profile is refused
  while the store is bound to no environment, and one for another
  environment than the store's is refused for good
  ([The store's record](#the-stores-record)): demo settings never reach a
  store that trades mainnet.
- **A policy is one document for each revision.** A row of
  `policy_revisions` holds a profile's whole policy at one revision as the
  model's JSON (`policy_json`, policy format 1): the profile's identity,
  its defaults, the assets with settings of their own and its capital,
  every decimal as exact text with the scale it was written with. A read
  parses the document and refuses a row whose document names another
  profile, or another revision, than the row's key.
- **Revisions are appended, one after another, and never changed.**
  Revision 1 comes with the profile. Each later revision is one guarded
  insert that writes only where the profile is the policy's own, identity
  for identity, and stands at exactly the revision before: of two changes
  made from one revision the first is stored and the second changes
  nothing (`save_policy` answers `false`), so its writer reads the policy
  again and makes its change on top. No revision is skipped, none is
  written twice, and no release deletes one: an entry is admitted under a
  revision it names, and that revision is read back, word for word, for as
  long as the store exists.
- **The newest revision is the policy in force.** `UNIQUE (profile_id,
  revision)` serves it, any revision by its number, and a profile's
  history, which lists each revision with `changed_at_ms`, the time its
  writer gave it.
- **`seq` numbers the rows as they are appended**, across profiles, as a
  job's `seq` does, so a transfer copies them in the order they were
  written ([storage-migration.md](storage-migration.md)). On PostgreSQL a
  profile's ID is collated `"C"` in both tables, so both keys serve the
  byte order SQLite lists them in.
- **A copy in progress refuses these writes** on PostgreSQL, as it refuses
  every other ordinary write
  ([storage-migration.md](storage-migration.md#a-copy-cut-off-or-run-again)).

Nothing in these tables arms a profile or admits an entry: a policy is a
setting. The [execution store](#keeping-the-execution-store) records each
admitted entry with the snapshot of the policy it was admitted under, which
names the revision kept here.

## Keeping the execution store

A store keeps what automated trading was asked, decided and did through
the `ExecutionStore` port, in the store the operator selected; the shared
suite's `execution` group holds both backends to the same answers
([storage-conformance.md](storage-conformance.md#the-execution-store)).
[execution-store.md](execution-store.md) is the contract: the unit every
write is made in, the order its checks answer in, leases, activation and
what is kept for good. This section is what the tables hold.

- **A row is a record's document and the columns it decides.** Each of the
  ten record tables keeps one JSON document for each record
  (`signal_json`, `intent_json` and so on), which names its format, with
  every decimal as exact text. The other columns say again what the
  document says, to find and to list rows by, and are worked out from the
  document in one place for both backends. A read refuses a row whose
  columns and document disagree, or whose document is of another format.
- **Every row starts with its scope**: `venue`, `category`, `environment`,
  `account_kind`, `account_id`, and `profile_id` where a profile acts
  (`account_kind` is `venue` or `key_fingerprint`, as a run's is). Every
  key that is not a number starts with the account's five columns, so the
  same signal ID, client order ID, trade ID, incident key and event key on
  two venues, families or accounts are rows that never meet. A store takes
  rows of the environment it is bound to, and none before it is bound.
- **`revision`** is 1 when a record is first written and one more for each
  replacement. A replacement is one `UPDATE … WHERE revision = <the one
  read>`, in the transaction that read the row. `execution_fills`,
  `execution_ledger_entries` and `signal_deliveries` have none: their rows
  are written once.
- **The keys a record is found by** are unique: a signal and an intent by
  the account, the profile and `signal_id`; an order by the account and
  `client_order_id`; a fill by the account, `symbol` and `trade_id`; a
  ledger entry by the account, `entry_kind` and `entry_id`; an incident
  and an event by the account and their key; an operation by the account
  and `operation_key`, where it has one, and always by `operation_id`; a
  cycle by `cycle_id`; a reservation by `operation_id`.
- **A ledger entry is the venue's own record** of money that moved on the
  account: funding, a fee, realized PnL, a transfer. `entry_kind` spells
  its kind, `funding`, `fee`, `realized_pnl` or `transfer`, or the venue's
  own name for any other, and `entry_id` is the venue's ID for it, which
  is unique within one kind of record only. `asset` and `amount` are the
  cash flow as exact text, signed: money received is positive. `symbol`,
  `trade_id` and `cycle_id` are NULL where the entry names none, as a
  transfer names no instrument.
- **`position_cycles.accounting`** says whether a cycle's PnL can still
  change: NULL while its document holds no PnL, then `provisional`, then
  `final`. `idx_position_cycles_provisional` holds the closed cycles that
  are not `final`, which are the ones still to settle, and nothing else:
  it stays as small as the work that is left. The read that lists them
  spells the index's own condition, with a cycle named closed by its
  `protection`: either backend reads through a partial index only for a
  statement that does, and SQLite, asked for the cycles with no open slot
  instead, reads every closed cycle the store ever held through
  `idx_position_cycles_open`.
- **The store numbers what it writes.** `seq` numbers the rows of a table
  as they are written, and `execution_operations.operation_id` is the
  operation's number in every client order ID. `position_cycles.cycle_id`
  is not numbered by the store: a cycle takes the number of the operation
  that opened it.
- **Two slots are unique indexes.** `execution_intents.entry_slot` is 1
  while an entry is sent and unsettled, and NULL otherwise, and is unique
  with the position's account and `symbol`; `position_cycles.open_slot` is
  1 while a cycle is open, the same way. A position therefore holds one
  unresolved entry and one open cycle, whoever's profile acts on it,
  whatever a writer intends.
- **`created_at_ms` and `updated_at_ms`** are the time of the unit that
  first wrote a row and of the one that last did, by its writer's clock,
  and `recorded_at_ms` of a fill and of a ledger entry is the first of the
  two; the other times are the record's own. The store decides nothing by
  any of them.
- **Three tables are the store's own**, and no transfer copies them
  ([storage-migration.md](storage-migration.md#what-is-copied)):
  `position_leases`, one row for each position ever leased, which keeps the
  last fence token issued and the lease held now, if one is;
  `reservation_pools`, the revision of each margin pool that was ever
  reserved from; and `store_control_events`, the log of the store's
  activation ([The store's record](#the-stores-record)). An activation
  clears every lease and keeps each token.
- **Nothing is deleted.** No call of the port removes a row of any of
  these tables, and no step of the chain will without saying what it keeps
  ([execution-store.md](execution-store.md#what-a-store-keeps-for-good)).
- **On PostgreSQL** a unit is one `READ COMMITTED` transaction. It locks
  its position's lease row, then takes one transaction's advisory lock for
  each key it may write a first row under, then locks its pool's row and
  every row it finds; a row is first written with `ON CONFLICT DO NOTHING`
  on its key, and a unit whose insert wrote nothing is decided again. The
  rows it finds are locked, and its tables written, in the order a copy
  takes the tables, whatever order the unit lists its changes in. A
  change of activation takes `LOCK TABLE position_leases IN EXCLUSIVE MODE`
  before the store's record. The advisory locks are keyed by the first
  eight bytes of the SHA-256 of a table's name and a key's values, in the
  single-number key space; the schema chain's own lock is the one other
  key there, and a unit never holds it.
- **A copy in progress refuses these writes** on PostgreSQL, as it refuses
  every other ordinary write, a change of activation among them; a lease
  may still be given back
  ([storage-migration.md](storage-migration.md#a-copy-cut-off-or-run-again)).

## The shared cases

[`tests/fixtures/storage_identity_cases.json`](../tests/fixtures/storage_identity_cases.json)
holds, for every product line, the storage columns, the wire spelling and
the `state_json` token of one market, and the decimal texts a store must
return unchanged. They were written by an independent Python script,
`spikes/storage-contract/identity_cases.py`, not by the Rust code under
test, and a backend conforms when it stores and returns every case as
given. The shared storage conformance suite,
[storage-conformance.md](storage-conformance.md), runs them on every
backend beside its own scenarios: how candles are written and read, how
runs and their journals are kept, legacy runs included, how segments are
packed and planned, and what every unit of the execution store comes to.

## Backends and ownership

A host selects one backend with `--storage` (`StorageSettings::resolve`)
and opens it through `StoreFactory`, which hands back an `AnyStore` that
serves every port above; [configuration.md](configuration.md#storage-backends)
is the operator's side. The factory opens only the backend selected: a
backend without a registered provider is refused, never replaced by
another. The built-in factory registers SQLite and, in a build with the
`postgres` feature, PostgreSQL, whose stores are QUA-124, QUA-123 and QUA-112.
`tests/storage/boundary.rs` keeps it the only way in: nothing else opens a
store, and only the CLI's context asks it to. The one file opened beside
the selected store is the source of a transfer, which the operator names
with `data migrate --from`, and the factory opens read-only.

**A host that only reads candles opens a reader.** `StoreFactory::open_reader`
opens the store the same settings select as a `CandleReader`, which serves
no port: it reads a market's candles by the time each opened, and says of a
range that held none what the store holds instead. Its connections are
read-only on both backends, SQLite's by how the file is opened and
PostgreSQL's by its session, and it leaves the store as it found it:

- a SQLite file that is not there is refused, and not created;
- a database that holds no store is refused, and gains no table;
- a store at an earlier schema than the build's is refused with the command
  that brings it forward, and is not migrated: the chain runs only for a
  host that opens the store to write. One at a later schema is refused as
  it is for a command;
- a store that holds an unfinished copy
  ([storage-migration.md](storage-migration.md)) is refused, as every
  command but the copy refuses it.

The Python package's reader is that host
([python-reader.md](python-reader.md)).

The process that opens a store owns it, its pool and its credentials, for
its whole life, and no other process receives them (ADR 0001): a CLI
command, the server's parent process, the Python package's reader. A job
worker never opens a store and never receives its settings; the parent
reads the candles a job needs and passes them on. The execution store is
one of the selected store's ports, opened the same way, from the same
settings, in the same process, through the same bridge on PostgreSQL. It
holds no credential: an account is named by the ID its venue issued or by
the fingerprint of its key, a profile by its ID, and the inbox records the
profile a route selected, never the route's token.
