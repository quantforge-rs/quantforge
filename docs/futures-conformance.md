# The futures conformance gate

Binance's USDⓈ-M and COIN-M lines are held, cell by cell, to the
[parity matrix](parity/README.md) by `tests/futures_gate/`: the gate of the
matrix's ALG-765 on the linear and the inverse family. This page says what a
pass is, what the gate runs for each cell, which instruments, accounts and
modes the adapter takes, and what evidence there is of it.

Its tables are generated from the gate's plan, the matrix and the evidence
ledger. Refresh them with
`UPDATE_SNAPSHOTS=1 cargo test --test futures_gate page::`, never by hand.

**It is adapter conformance:** what a line reads, sends and records through
its ports and through the ledger. The path from an alert to a protected
position and a message is the end-to-end evidence's (ALG-703) and the final
gate's (ALG-755), so that a failure has one owner. Spot has a suite of its
own, in [exchange-feature-matrix.md](exchange-feature-matrix.md).

## What a pass is

**The Rust chooses none of its own evidence.** An independent model,
[`conformance_cases.py`](../spikes/futures-contract/README.md#conformance_casespy-the-gates-plan-and-its-matched-lives),
writes the plan. For each cell it names the cases of the other models that
show the cell's operation done, and the cases run beside them. It names
those models' fixtures by their hashes, so a change to one of them is a
change to the plan, and the gate fails until the plan is written again.

**A case comes to one of three things:** it passed, it failed, or it did not
run. A cell passes a kind of evidence only where every case of it ran and
passed.

- **A case that did not run is never a pass,** whatever kept it from
  running. Without a PostgreSQL server, or in the SQLite-only build, the
  PostgreSQL cells are printed as not run, and nothing is recorded for
  them. Two switches make them fail the run:
  - a strict run (`QUANTFORGE_TEST_FUTURES_GATE_STRICT=1`) fails on any
    verdict that did not run, in either build;
  - a build with PostgreSQL that must test it
    (`QUANTFORGE_TEST_POSTGRES_REQUIRED=1`, as in CI's PostgreSQL legs)
    fails where it is named no server. In the SQLite-only build that
    variable says nothing, as to every other test there:
    `scripts/release-check.sh` runs both builds under one set of
    variables.
- **A refusal is not the evidence of an operation.** A fault, a refusal and
  an unknown outcome are run beside the cases that show an operation done,
  and must come to what their fixtures say. A check that names only such
  cases fails, and so does one that names a case no fixture has. So an
  exit that finds its position closed by the stop, and sends nothing, shows
  no close done: on the two sides where the stops' lives have no other
  close, they are no evidence of one.
- **No capability flag is read.** A verdict comes from what ran. Nothing an
  adapter says of itself, `FuturesCapabilities` included, passes a cell or
  waives one.
- **A value Binance does not give** is shown in the shared, reasoned form,
  and the source that is read instead is run as well
  ([below](#values-binance-does-not-give)).

**Three kinds of evidence,** as the matrix names them:

- **replay:** a venue played on this machine, which answers what a case
  says Binance answers, and fails the case where it is sent anything else;
- **real_store:** a position's life carried through the ledger on a store
  that is really there, a SQLite file or a PostgreSQL database of its own;
- **live:** Binance's futures demo itself ([Evidence](#evidence)).

**A record is written only for the whole of a cell.** A cell passes on the
whole of its capability's statement in the matrix. Where the gate's cases
are the whole of it, a passing run may be recorded in
[`parity/evidence.jsonl`](parity/evidence.jsonl). Where the statement also
holds a part that is not written yet, an executor or a protector, the
gate still runs the cell and shows what it came to, and no record claims
it: the table below says what each such cell waits for. The monitor is
written ([futures-monitor.md](futures-monitor.md)): the lives of
`futures.monitoring` run through it, each event heard and each position
read back by the profile's own monitor, so its cells may be recorded.

## Running it

```bash
cargo test --test futures_gate -- --nocapture
```

It prints each store it found with its version, and each cell with what it
came to. For the PostgreSQL cells, export what
`scripts/postgres-test-servers.sh start 16` prints first
([ci.md](ci.md)). One run takes about a minute and a half with a server.

**Recording evidence.** A record names the commit that was tested, so the
run refuses a tree with changes that no commit holds, before it reads its
inputs and again once it has ended, and its records land in a later change
of evidence alone
([parity/README.md](parity/README.md#evidence)). Run it once on each
PostgreSQL major the matrix's policy names:

```bash
QUANTFORGE_TEST_FUTURES_GATE_STRICT=1 \
  QUANTFORGE_TEST_FUTURES_GATE_RECORD=docs/parity/evidence.jsonl \
  cargo test --test futures_gate every_cell -- --nocapture
```

A record the file already holds is not written twice, and nothing the file
holds is written again: new records are added to its end, under the file's
own lock, so that two runs at once, in one process or in two, write each
record once.
`cargo test --test parity` then holds every record to the matrix's rules.

**Asking the demo.** Two tests ask Binance's futures demo, and send no
order and change no setting. The first needs no key; the second signs with
the keys of a futures demo account, as the demo tests of
[CONTRIBUTING.md](../CONTRIBUTING.md#running-the-e2e-tiers) do:

```bash
QUANTFORGE_TEST_FUTURES_GATE_LIVE=1 \
  QUANTFORGE_TEST_FUTURES_GATE_EVIDENCE=docs/parity/evidence \
  cargo test --test futures_gate live:: -- --nocapture
```

Each writes what it found of a family to the directory named, as a file of
its day and of the commit that was tested. That file is written whole, and
once: a run of another commit writes one of its own, and a later run of the
same commit and day leaves it as it is, so that nothing replaces a file a
record links to. It holds where the line is served, what its listing holds and what
rule 1 makes of it, the reference contracts in their own units, their
prices, and every call that was made with what it came to and how long it
took. With keys it adds the account's kind and modes, and leaves out the
account's ID and every amount it holds.

## What it holds each cell to

Every operation the story promises, and the capability whose cells it is
the evidence of:

<!-- begin: operations -->
| Operation | Cells of | What a passing case shows |
| --- | --- | --- |
| `metadata` | `data.instruments` | A line's instruments read from its listing: kind, status, assets, face value, tick, steps and limits |
| `universe` | `futures.universe` | Universe rule 1 over that listing: what is kept, and what is refused with its reason |
| `prices` | `data.prices` | The mark, the index and the book of a contract, each with its source and time, and the index a USD pool is measured at |
| `account` | `futures.account_checks` | The account's kind, wallets and pools, and an instrument's position mode and margin mode: one-way passes, and hedge mode is refused by name |
| `leverage` | `futures.leverage` | A leverage set within the account's brackets on a flat instrument, and read back |
| `position` | `futures.position` | A position read with its side, size, entry, mark, margin and leverage, in its line's unit |
| `liquidation` | `futures.position` | The liquidation price as the venue gives it, or none with the reason, and the order the venue placed to liquidate a position |
| `sizing` | `futures.sizing` | An entry sized from risk, every refusal included |
| `entry` | `futures.entry` | A market entry sent once, read back and filled, its intent carried through the ledger |
| `close` | `futures.exit` | A reduce-only market close held to what is still held, read back and filled |
| `stop_inspect` | `futures.native_stop` | A stop placed on the venue and read back as covering the position before it counts as protected |
| `stop_replace` | `futures.native_stop` | A stop replaced through a bridge, the position never bare |
| `stop_recover` | `futures.native_stop` | A stop that triggered while nothing ran, found by reading the venue back |
| `private_recovery` | `futures.monitoring` | A position followed on its account's stream and read back into the store after a restart |
| `accounting` | `futures.accounting` | What a closed cycle made: gross, fees, funding and net in the settlement asset, provisional and then final |
| `matched_life` | `futures.venue_equivalence` | One position's life from the same economic inputs on each contract of the family: sized from a policy the store hands back, carried through the ledger, its fills and what it made normalized exactly |
| `identity` | `futures.backend_identity` | The same lives leave the same rows in SQLite and in PostgreSQL |
<!-- end: operations -->

Each capability's cells, with the cases that show each operation done on
every one of them, the kinds of evidence the matrix requires, where its
live evidence comes from, and whether a passing run is recorded:

<!-- begin: cells -->
| Capability | Cells | Checked by | Requires | Live evidence by | Recorded in the ledger |
| --- | --- | --- | --- | --- | --- |
| `data.instruments` | 2 | `metadata`: 2 that show it done and 2 beside them, of `reads` | replay, live | `tests/futures_gate/live.rs`, without a key | yes: replay 0 of 2, live 0 of 2 |
| `data.prices` | 2 | `prices`: 5 that show it done and 3 beside them, of `reads` | replay, live | `tests/futures_gate/live.rs`, without a key | yes: replay 0 of 2, live 0 of 2 |
| `futures.account_checks` | 2 | `account`: 7 that show it done and 5 beside them, of `reads` | replay, live | `tests/policy/account.rs`, with an account's keys | no: portfolio margin is told by mainnet's wallet API, which no stand-in may play: the adapter's own tests hold those cases, and ALG-767's routing is not written |
| `futures.accounting` | 8 | `accounting`: 33 that show it done and 18 beside them, of `accounting`, `matched_accounting`, `recovery` | replay, live, real_store | `tests/policy/stream.rs`, with an account's keys | no: ALG-747's exits are not written: a cycle's accounting is derived here from fills and income that these lives read themselves |
| `futures.backend_identity` | 4 | `identity`: 115 that show it done, of `identity` | real_store | none is required | yes: real_store 0 of 4 |
| `futures.entry` | 8 | `entry`: 32 that show it done and 2 beside them, of `matched_lives`, `orders` | replay, live, real_store | `tests/policy/orders.rs`, with an account's keys | no: ALG-745's executor is not written: what plays it in these lives does the least an executor does |
| `futures.exit` | 8 | `close`: 22 that show it done and 20 beside them, of `matched_lives`, `orders`, `stops` | replay, live, real_store | `tests/policy/orders.rs`, with an account's keys | no: ALG-747's exits are not written: what plays the executor in these lives does the least one does |
| `futures.leverage` | 2 | `leverage`: 8 that show it done and 16 beside them, of `reads` | replay, live | `tests/policy/account.rs`, with an account's keys | yes: replay 0 of 2, live 0 of 2 |
| `futures.monitoring` | 8 | `private_recovery`: 14 that show it done and 25 beside them, of `recovery` | replay, live, real_store | `tests/policy/stream.rs`, with an account's keys | yes: replay 0 of 8, live 0 of 8, real_store 0 of 8 |
| `futures.native_stop` | 8 | `stop_inspect`: 16 that show it done and 26 beside them, of `stops`; `stop_replace`: 4 that show it done, of `stops`; `stop_recover`: 4 that show it done, of `stops` | replay, live, real_store | `tests/policy/stops.rs`, with an account's keys | no: ALG-746's protector is not written: what plays it in these lives does the least one does |
| `futures.position` | 4 | `position`: 6 that show it done and 17 beside them, of `reads`; `liquidation`: 10 that show it done, of `reads`, `stops` | replay, live | `tests/policy/account.rs, tests/policy/orders.rs`, with an account's keys | yes: replay 0 of 4, live 0 of 4 |
| `futures.sizing` | 4 | `sizing`: 49 that show it done and 77 beside them, of `matched_fills`, `matched_sizing`, `sizing` | replay | none is required | yes: replay 0 of 4 |
| `futures.universe` | 2 | `universe`: 2 that show it done and 2 beside them, of `reads` | replay, live | `tests/futures_gate/live.rs`, without a key | yes: replay 0 of 2, live 0 of 2 |
| `futures.venue_equivalence` | 8 | `matched_life`: 8 that show it done, of `matched_accounting`, `matched_lives`, `matched_policy` | replay, real_store | none is required | yes: replay 0 of 8, real_store 0 of 8 |
<!-- end: cells -->

A position's life runs once on each store. A cell that spans no store, such
as a position's, runs its lives on SQLite.
`futures.backend_identity` then compares the two stores after every life of
its family and side: each table of the ledger a
[transfer](storage-migration.md) carries, row for row and value for value,
read as a transfer reads them, with nothing parsed.

### What it does not run

The matrix gives the story these cells as well. Other tests hold them, and
nothing here passes or records one:

<!-- begin: not run -->
| Capability | Cells | Requires | Held by | Why the gate does not run it |
| --- | --- | --- | --- | --- |
| `config.select` | 4 | replay, real_store | `tests/policy/routes.rs, tests/futures_data/command.rs` | selecting a profile by flag, variable and stored profile is ALG-750's and ALG-767's, which are not written |
| `data.live` | 4 | replay, live, real_store | `tests/futures_data/sync.rs, tests/futures_data/live.rs` | the stream cases of market_data_cases.py run on both stores there |
| `data.sync` | 4 | replay, live, real_store | `tests/futures_data/sync.rs` | the sync cases of market_data_cases.py run on both stores there |
| `data.validate` | 4 | replay, real_store | `tests/futures_data/sync.rs` | the sync cases of market_data_cases.py run on both stores there |
| `errors.taxonomy` | 2 | replay | `src/exchange/binance/futures/tests.rs` | every code of both lines' error pages is held to its kind inside the crate |
| `futures.routing` | 4 | replay, real_store | `tests/policy/routes.rs` | routing every request by its persisted profile is ALG-767's, which is not written |
| `transport.rate_budget` | 2 | replay, live | `src/exchange/binance/transport/tests/` | the budget is held on a paused clock inside the crate, where a transcript states no weight |
<!-- end: not run -->

## Instruments, accounts and modes

What Binance's adapter takes and refuses on each line, each row with the
cases that show it. `adapter` names a case of mainnet, which only the
crate's own tests can run: a stand-in plays a test environment alone.

<!-- begin: supported -->
|  | USDⓈ-M (linear) | COIN-M (inverse) | Shown by |
| --- | --- | --- | --- |
| Instruments that trade | a crypto perpetual settled in USDT, while its status is `TRADING` | a coin-settled perpetual, while its status is `TRADING` | reads: `inverse-demo-instruments`, `linear-demo-instruments` |
| Instruments refused by rule 1 | `dated`, `not_trading`, `tradfi` | `dated`, `not_trading` | reads: `inverse-demo-instruments`, `linear-demo-instruments` |
| Quantity | base asset, on the contract's market-order step | whole contracts, each worth the listing's `contractSize`: 100 USD for `BTCUSD_PERP`, 10 USD for `ETHUSD_PERP` | reads: `inverse-demo-instruments`; matched_sizing: `matched-inverse-BTCUSD_PERP-long`, `matched-inverse-ETHUSD_PERP-long` |
| Money | USDT | the contract's coin | matched_accounting: `matched-inverse-BTCUSD_PERP-long`, `matched-inverse-ETHUSD_PERP-long`, `matched-linear-BTCUSDT-long`, `matched-linear-SOLUSDT-long` |
| Environments | mainnet and demo; `testnet` is refused | mainnet and demo; `testnet` is refused | reads: `inverse-demo-instruments`, `linear-demo-instruments` |
| Account kind | a standard account | a standard account | reads: `inverse-demo-account`, `linear-demo-account`, `linear-demo-account-in-multi-assets-mode` |
| Portfolio margin | refused before a profile arms, on mainnet, where the wallet API says an account's kind | the same | adapter: `linear-mainnet-account-with-portfolio-margin` |
| Position mode: one-way | supported | supported | reads: `inverse-settings`, `linear-settings` |
| Position mode: hedge | refused as `hedge_mode`; never switched | refused as `hedge_mode`; never switched | reads: `inverse-settings-in-hedge-mode`, `linear-settings-in-hedge-mode` |
| Margin mode: isolated | supported | supported | reads: `inverse-position-with-its-notional-in-the-row`, `linear-long-isolated`, `linear-position-of-a-symbol-outside-ascii` |
| Margin mode: cross | supported | supported | reads: `inverse-long-cross`, `inverse-position-the-account-does-not-list`, `linear-short-cross-without-a-liquidation-price` |
| Multi-assets mode | supported: one margin pool in USD | COIN-M has none: each coin is a pool of its own | reads: `linear-demo-account-in-multi-assets-mode` |
<!-- end: supported -->

The facts behind each row, with their sources and what is still unverified,
are in [futures-venues.md](futures-venues.md).

### Values Binance does not give

Each value the matrix lists as one Binance genuinely lacks: when it is
absent, how it is shown, and the other source that is read instead. Every
case named here is one a cell of the gate runs.

<!-- begin: optional values -->
| Value | Absent when | Shown as | Shown by | Read instead | Shown by |
| --- | --- | --- | --- | --- | --- |
| liquidationPrice | The position has no liquidation price; Binance reports 0 | N/A with the reason; never estimated: `Unavailable`, with `ReportedZero` on an open position and `NoPosition` on a flat one | reads: `inverse-flat`, `linear-flat-with-an-order-open`, `linear-flat-without-a-row`, `linear-short-cross-without-a-liquidation-price` | A liquidation itself is read from the orders Binance placed, never from a price | stops: `inverse-long-liquidated`, `inverse-short-liquidated`, `linear-long-liquidated`, `linear-short-liquidated` |
| COIN-M minimum notional | COIN-M instruments have no minimum-notional filter | No notional check; the minimum quantity still applies: no `min_notional` on the instrument | reads: `inverse-demo-instruments` | The market-order minimum quantity still refuses an entry of less than one contract | sizing: `refuse-inverse-below-one-contract` |
| acknowledgement fills | Since 2026-06-30 Binance's futures acknowledgements carry no fills | Fills come from order queries, fill records or private events: an acknowledgement holds the order's name alone | orders: `inverse-long-close-after-a-reduction-by-hand`, `inverse-short-close-after-a-reduction-by-hand`, `linear-long-close-after-a-reduction-by-hand`, `linear-short-close-after-a-reduction-by-hand` | The fills are read from the order and the account's trades | matched_lives: `matched-inverse-BTCUSD_PERP-long`, `matched-inverse-ETHUSD_PERP-long`, `matched-linear-BTCUSDT-long`, `matched-linear-SOLUSDT-long` |
| futures account ID | A key may expose no stable account ID (unverified item 3) | Outside mainnet a key fingerprint stands in; mainnet arming is refused: the `accountAlias` every balance carries, and none made up where a line gives none | reads: `inverse-demo-account`, `linear-demo-account`, `linear-demo-account-in-multi-assets-mode` | Outside mainnet a key's fingerprint stands in; mainnet arms no profile without the alias |  |
<!-- end: optional values -->

## Matched lives

One position's life on four contracts, long and short, from the same
economic inputs: 15,000 USD of capital at the entry price, 1 % of it at
risk, a stop 3 % away, leverage 5, a fill two ticks worse than the alert
expected, one funding payment, and a close after a move of 2 % in the
position's favour. `BTCUSD_PERP` is worth 100 USD a contract and
`ETHUSD_PERP` 10, so the same inputs size them to different counts:

<!-- begin: matched -->
| Contract | Side | A contract is worth | Capital | Quantity | Worth in USD | Net of the cycle |
| --- | --- | --- | --- | --- | --- | --- |
| `BTCUSDT` | long | — | 15000 USDT | 0.059 base asset | 4963.2806 | 93.74055464 USDT |
| `BTCUSDT` | short | — | 15000 USDT | 0.059 base asset | 4963.2806 | 94.83838711 USDT |
| `SOLUSDT` | long | — | 15000 USDT | 21.33 base asset | 4996.1259 | 93.85193601 USDT |
| `SOLUSDT` | short | — | 15000 USDT | 21.33 base asset | 4996.1259 | 95.16481884 USDT |
| `BTCUSD_PERP` | long | 100 USD | 0.17830948 BTC | 48 contracts | 4800 | 0.00105641 BTC |
| `BTCUSD_PERP` | short | 100 USD | 0.17830948 BTC | 51 contracts | 5100 | 0.00118195 BTC |
| `ETHUSD_PERP` | long | 10 USD | 4.97951758 ETH | 484 contracts | 4840 | 0.02973861 ETH |
| `ETHUSD_PERP` | short | 10 USD | 4.97951758 ETH | 514 contracts | 5140 | 0.03326021 ETH |
<!-- end: matched -->

Each life is held to its own exact figures, and nothing is compared across
contracts but what the economics make equal: the two inverse contracts
carry the same exposure to within one of the larger contract, in counts
that differ. The model fails where a face value, a formula or a rounding
taken from another contract would give the same answer, so a copied
quantity formula cannot pass. The gate then holds five things of each life:

- the entry as [sizing](risk-sizing.md) sizes it, and the risk its fill
  took;
- the same entry sized from a policy that each store hands back to a
  process that starts on it;
- the life carried through a route and the ledger, on each store;
- the fills the store then holds, in the contract's own unit and settlement
  asset, digit for digit;
- what the cycle made of those very fills: gross, fees, funding and net.

## Evidence

<!-- begin: evidence revision -->
- The matrix: revision 2, of `docs/parity/matrix.toml`.
- The plan: `tests/fixtures/binance_futures_conformance_cases.json`, `sha256:edfd60acdc5f461475c2950351389d615d9f679c9afd05c860551252d8018620`.
- The cases of `reads`: `tests/fixtures/binance_futures_account_cases.json`, `sha256:acc9c2ad7af6dcd06ebce986841a58cbb975e8266d850301c34dd613512acc84`.
- The cases of `orders`: `tests/fixtures/binance_futures_order_cases.json`, `sha256:aa48142392277004b422bbc0296d98ffbf01a8b1efa7fa98d55a98fc1934e541`.
- The cases of `stops`: `tests/fixtures/binance_futures_stop_cases.json`, `sha256:44fcec15dd881cee1d98a532f2f3e0590d78d43523037815fd00809e7f402381`.
- The cases of `recovery`: `tests/fixtures/binance_futures_recovery_cases.json`, `sha256:e0bc27f91a289370d428c03a807d285349dc72a158156a768531db70c4312531`.
- The cases of `sizing`: `tests/fixtures/sizing_cases.json`, `sha256:ca3ba04c511acf1a2bd0afd88a0df3d5bbf5498952a90cf52bef00c733f68097`.
- The ledger: no record of ALG-765 yet, for any of the 36 cells it may record.
- Blocked by unverified item 1: `futures.native_stop` (family inverse, venue binance). These cells cannot pass until ALG-763 proves COIN-M algo stops on demo; if it cannot, the release waits on Marko's decision.
- Blocked by unverified item 11: `futures.monitoring` (venue binance). These cells cannot pass until ALG-764 finds a working private-stream route on demo.
<!-- end: evidence revision -->

**What the demo said without a key** is in
[`parity/evidence/`](parity/evidence/), one file for each family, day and
commit. The two of 2026-12-29 are of a tree before its first commit, so
they name none and no record links to them. That day both lines were
served where
[futures-venues.md](futures-venues.md#routes) says, rule 1 kept 528 of the
745 instruments USDⓈ-M listed and 20 of COIN-M's 56, and the demo listed
`BTCUSD_PERP` at 100 USD a contract and `ETHUSD_PERP` at 10.

**What needs an account's keys has not run.** The second test above, and
the six demo tests of `tests/policy/`, which read the account, set a
leverage and put it back, place and close an entry, place, replace and
trigger a stop, follow the account's stream, and run a profile's monitor
on it, wait for the keys of a futures demo account and the maintainer's
word. Until they have run, no
cell that requires live evidence of an account passes, and the two
blockers above stand.

**The demo cannot show everything.** It has no portfolio-margin account
and serves no read of an account's kind, so a refusal of portfolio margin
is shown by mainnet's cases alone, in the crate's own tests
([futures-venues.md](futures-venues.md#accounts-and-modes)). Whether that
is evidence enough for `futures.account_checks`, or what else is to stand
in for it, is the maintainer's to say before those cells can pass.

## What is left

- **The parts that are not written.** The executor (ALG-745), the protector
  (ALG-746), exits (ALG-747) and routing by a stored profile (ALG-767).
  Each widens the plan as it lands: its cases are added to
  `conformance_cases.py`, its capability is marked as recorded there, and
  the gate is run again. The monitor (ALG-744) did so: `futures.monitoring`
  is recorded, and the cases that show it are the recovery model's, which
  its lives now carry through the monitor.
- **The cells the gate does not run,** above.
- **Spot's cells of the same story,** which the Spot suite's replays and
  its daily run on the testnet hold. No record is written for them yet.
- **The records themselves.** The ledger is empty until the gate has run
  on a commit of `main`, once with PostgreSQL 16 and once with 18.
