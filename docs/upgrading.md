# Upgrading a database

A QuantForge database is never deleted for a new release. The first time a
newer release opens an older file, it brings the file's schema forward in
place, step by step, and keeps everything the older release wrote: candles,
journals, IDs, timestamps and every decimal's exact text. This page says
which upgrades are supported, what to do before and after one, and how to
recover when one stops. [storage-schema.md](storage-schema.md) is the
contract behind it.

## Supported upgrades

<!-- begin: supported upgrades -->
| Written by | Schema | Upgrades to |
| --- | --- | --- |
| QuantForge 0.1.0 | 1 | 14 |
| QuantForge 0.2.0 | 2 | 14 |
| A development build after 0.2.0 | 3, 4, 5, 6, 7, 8, 9, 10, 11, 12 or 13 | 14 |
| This release | 14 | — |
<!-- end: supported upgrades -->

Every step of the chain runs forward only. A file a newer release has
already upgraded is refused by an older one, untouched:

```text
database schema version 14 is newer than this build supports (13); use a newer
quantforge release, and never an older one on this database
```

## Before the first start

1. **Stop every process that uses the file**: `data sync`, `trade run`,
   `monitor watch` and `serve run`. The upgrade takes a write lock on the
   file for each step; a running process would wait on it, and a process
   of the older release would then refuse the upgraded file.
2. **Back the file up.** The upgrade is transactional (a step either
   completes or leaves the file as it was), but a backup is what makes a
   return to the older release possible:

   ```bash
   sqlite3 data/market.sqlite ".backup data/market.sqlite.schema-2.bak"
   ```

   Without `sqlite3`, copy `market.sqlite` together with its `-wal` and
   `-shm` files while nothing has them open.

Then run any command, `store status` for one:

```bash
quantforge --db data/market.sqlite store status
```

**Only a command upgrades a database.** The Python package's candle reader
opens a store read-only ([python-reader.md](python-reader.md)): it refuses
one at an earlier schema than its own build reads, untouched, and names
this command. So after a release that changes the schema, run a command of
the new command line once before reading the store from Python.

## What the upgrade does

Each step runs in one transaction with its version stamp, and
`schema_migrations` logs it; `store status` prints the log.

| Step | What it does |
| --- | --- |
| 1 → 2 | Creates the run journal tables 0.2.0 introduced. |
| 2 → 3 | Nothing. A run 0.2.0 wrote recorded no execution mode; it stays as it is and is never given one by guesswork (see below). |
| 3 → 4 | Creates the segment tables, and marks every window that holds candles, so the next `data sync` packs the candles the older release stored into segments. |
| 4 → 5 | Turns the venue's order and trade IDs into text, in the journal columns and inside `state_json` and `raw_json`, keeping each row's original JSON in `legacy_state_json` and `legacy_raw_json`; gives every run its identity columns, with every existing run marked `legacy`; and creates the store's own record: a fresh store ID, no environment, `inactive`. |
| 5 → 6 | Creates the tables `serve run` keeps remote backtests in: the bundles clients upload, and the jobs that run them. On PostgreSQL it also collates segment hashes and run IDs byte by byte, which rebuilds those two primary keys and leaves every value as it was. |
| 6 → 7 | Creates the table `serve run` keeps the result files of succeeded jobs in. Every job an earlier build recorded stays as it was. |
| 7 → 8 | Creates the table `serve run` keeps each job's log in once the job has ended. Every job an earlier build recorded stays as it was, without a log. |
| 8 → 9 | Creates the tables automation profiles and every revision of their policies are kept in. Both start empty, and nothing a store already holds changes. |
| 9 → 10 | Creates the execution store's tables: the signal inbox, the intents, orders, fills and position cycles of automated trading, their reservations and incidents, the event outbox, and the store's own leases and activation log. All start empty, and nothing a store already holds changes: its record stays as it was, bound or not, and no step activates a store. |
| 10 → 11 | Creates the table `serve run` keeps each job's provenance in: what the job ran on, recorded as it starts. Every job an earlier build recorded stays as it was, without a provenance, so it cannot be rerun. |
| 11 → 12 | Creates the order journal: each state an order a command sends passes through, as a row of its own, from the request on. Every order an earlier build sent stays as its order events recorded it, with no rows in the journal. |
| 12 → 13 | Creates the account log: what the exchange told a live run of its fills and balances, and whether its stream or the run's own polls fed it. Every run an earlier build drove stays as it was, with no rows in the log. |
| 13 → 14 | Creates the table automated trading keeps a venue's own ledger entries in: funding, fees, realized PnL and transfers, each once. It starts empty. Every position cycle gains a column that says whether its accounting is final, filled in from the cycle's own record: a cycle with no PnL recorded keeps none, and nothing else of it changes. A closed cycle an earlier build left without a final PnL is listed from then on as still to settle. |

Candles are not rewritten. The journal tables are copied row by row, so the
upgrade takes seconds for any journal and leaves the sequence numbers as
they were.

## After the upgrade

**Bind the store to its environment.** The older release recorded none, and
nothing infers it from a URL: declare it once, with the base URL the store's
credentials reach, and it holds for the file's life. From then on a
command whose base URL disagrees with it is refused before any request.

```bash
quantforge --db data/market.sqlite --base-url https://testnet.binance.vision/ \
  store bind --environment testnet --yes
```

**Adopt the runs you still need.** A run the older release wrote recorded no
environment and no account, so `trade close` refuses it until an operator
adopts it; `store status` lists these runs. An adoption gives the run the
store's environment and, for a live run, the account behind the credentials
in hand, which must reach that environment.

`store status` shows each legacy run's mode. A run a development build
wrote shows `dry_run` or `live`, and `--execution-mode` is refused for it,
since its mode is already recorded. A run 0.2.0 wrote shows `unrecorded`,
and its adoption states the mode with `--execution-mode`.

A dry run holds nothing to close, and is not resumed (below): adopting one
only takes it off that list. It needs no credentials and takes the store's
environment only:

```bash
# A dry run that recorded its mode
quantforge --db data/market.sqlite store adopt-run --run-id qf-... --yes
# A dry run 0.2.0 wrote, which recorded none
quantforge --db data/market.sqlite store adopt-run --run-id qf-... \
  --execution-mode dry-run --yes
```

A live run is adopted by the account that will close it, so the credentials
must be in hand and the base URL must reach the environment the store is
bound to; without `--base-url` the default is the production endpoint, and
the command is refused before any request. The example is a live run 0.2.0
wrote; for a live run that recorded its mode, leave out
`--execution-mode live`:

```bash
export QF_API_KEY="$(cat ~/.config/quantforge/testnet-api-key)"
export QF_API_SECRET="$(cat ~/.config/quantforge/testnet-api-secret)"
quantforge --db data/market.sqlite --base-url https://testnet.binance.vision/ \
  store adopt-run --run-id qf-... --execution-mode live --yes
```

A run nobody adopts stays as it was: readable, listed, never closed. New
runs start under the store's environment without any of this.

**Close what a run of the built-in strategy still holds.** The releases up
to 0.2.0 had a strategy built in, `sma_cross`, and this one has none: every
strategy is written in Python and named by `--strategy`, and `--fast`,
`--slow` and `--strategy-name` are unknown arguments. A run of that strategy
keeps its record and, once it is adopted, is reported and closed as before.
`--entry sma_cross` finds the latest one on a market and interval, and
`--run-id` any one; look first, then confirm:

```bash
quantforge --db data/market.sqlite --base-url https://testnet.binance.vision/ \
  monitor status --symbol BTCUSDT --entry sma_cross
quantforge --db data/market.sqlite --base-url https://testnet.binance.vision/ \
  trade close --symbol BTCUSDT --entry sma_cross
quantforge --db data/market.sqlite --base-url https://testnet.binance.vision/ \
  trade close --symbol BTCUSDT --entry sma_cross --yes
```

Nothing resumes it, adopted or not: no strategy is the one the run recorded,
so `trade run --run-id` refuses it and leaves it as it was. Start a new run
in its place. [`examples/crossover.py`](../examples/crossover.py) trades by
the same rule: what was `--fast 20 --slow 50` is `--strategy
examples/crossover.py --entry crossover.py:Crossover --params
fast=20,slow=50`, in a Python that `--python` names
([README](../README.md#-quickstart)).

**Settle what a live run's account and its journal differ in.** A live run
now compares the two as it starts, before it trades: an order open on its
market that this store's order journal does not hold ends the run with exit
status 1 and names what settles it. No store of an earlier release has an
order journal, so an order that rests there from before the upgrade is one
of these. Cancel it, or have the journal hold it
([reconciliation.md](reconciliation.md#when-a-run-halts)):

```bash
quantforge --db data/market.sqlite --base-url https://testnet.binance.vision/ \
  monitor orders --symbol BTCUSDT
quantforge --db data/market.sqlite --base-url https://testnet.binance.vision/ \
  monitor order-history --symbol BTCUSDT --order-id 123456789
```

**From 0.2.0, re-sync every period that holds a forming candle.** 0.2.0
stored the candle still forming at the end of each sync pass and resumed
after it, so it never fetched that candle again. Two kinds of period are
affected, for each market:

- **Every period a following sync covered** (`--follow`, or no `--end`). It
  kept a snapshot of nearly every candle, taken seconds after the candle
  opened.
- **The tail of every bounded sync whose `--end` had not yet passed when it
  ran**, even where no following sync covered it. It stored settled candles
  except its last one. Re-sync that tail once its last candle has settled.

Re-sync each period with `--start` and `--end` that span it: the sync writes
the settled candles over the snapshots in place, marks their windows for the
next segment refresh, and `data validate` checks the result. For example,
one day of `1m` candles, which is an example window and not the whole
repair:

```bash
quantforge --db data/market.sqlite data sync --symbol BTCUSDT --interval 1m \
  --start 2026-10-26T00:00:00Z --end 2026-10-27T00:00:00Z
```

## Recovery

**A step stopped.** The file is at the last completed step, and the error
names what stopped the next one: a column the step adds already exists,
for example, which happens only to a file edited by hand. Fix the cause and
start again; the chain continues from where it stopped. Or restore the
backup and run the older release.

**The older release is needed again.** Restore the backup. An upgraded file
is refused by the older release, and never changed by it.

**Something looks wrong in a migrated journal.** The original JSON of every
run and order event the older release wrote is in `legacy_state_json` and
`legacy_raw_json`, beside the migrated form, and `store status` shows which
steps ran and when.

**Nothing requires deleting a journal.** A live run's record is kept through
every upgrade; the only thing that is ever re-synced is candle data, and
only if you choose to.

## Moving to PostgreSQL

An upgrade keeps a store where it is. To move one to PostgreSQL, bring it to
this release's schema first, which any command does, then copy it with
`data migrate`: [storage-migration.md](storage-migration.md) covers the copy,
the switch and the way back.
