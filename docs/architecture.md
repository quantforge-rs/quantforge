# Architecture

QuantForge is one Cargo package with two targets: the `quantforge` library,
rooted at `src/lib.rs`, and the `quantforge` binary, rooted at `src/main.rs`,
whose command tree lives in `src/cli/`. The binary reaches the library only
through its crate root, exactly as an outside caller would.

The repository is a Cargo workspace around that package. Its one member,
`quantforge-py/`, is the crate of the [Python package](python-package.md):
it depends on the library, the package does not include it, and a cargo
command run at the root without `-p` leaves it alone.

## Finding the code for a command

The module tree under `src/cli/` mirrors the command tree. Each word of a
command is a directory, the last word is the file, and dashes become
underscores:

| Command | File |
| --- | --- |
| `quantforge data sync` | `src/cli/data/sync.rs` |
| `quantforge monitor cancel-order` | `src/cli/monitor/cancel_order.rs` |
| `quantforge backtest` | `src/cli/backtest/mod.rs` |

A command group such as `quantforge monitor` lives in its directory's
`mod.rs`, which holds the subcommand enum and the dispatch. A top-level
command that runs on its own takes the directory form too, so that
subcommands can join it without moving files: `quantforge backtest` runs
from `src/cli/backtest/mod.rs`, which also holds its `jobs` group, whose
`status` is `src/cli/backtest/jobs/status.rs`. A module beside a command's
that serves it, such as `src/cli/backtest/remote.rs`, names no command. The root parser, the
global flags, and the dispatch into each group are in `src/cli/mod.rs`.

Each command's `--help` output is locked in `tests/snapshots/`, named by its
words after `quantforge` joined with dashes: the help of
`quantforge monitor cancel-order` is `tests/snapshots/monitor-cancel-order.txt`,
and the root's is `root.txt`. The same commands and flags are data in
[`cli.json`](cli.json), made from the parser
([configuration.md](configuration.md#the-command-line-as-data)).

## Source tree

<!--
tests/e2e/layout.rs compares this tree with src/. One entry per line: four
characters of tree drawing per level, the name (directories end with /), then
a note. Every .rs file under src/ appears exactly once, every entry has a
note, and the note of a command's module starts with the command and a colon,
as in `quantforge data sync: ...`. No other note may start with `quantforge`.
-->

```text
src/
├── main.rs                     binary entry point: parse the arguments, run a job's worker or the command
├── lib.rs                      library root: crate docs and the public re-exports
├── cli/                        the command tree, binary only
│   ├── mod.rs                  quantforge: root parser, global flags, dispatch into groups
│   ├── answer.rs               the order journal's row of what the exchange answered a command that acted: a warning, never a failure, where the store does not take it, and the monitor commands' 30 s wait for it, each store call bounded by what is left
│   ├── common.rs               shared flattened args, execution-mode enum, parse and print helpers
│   ├── context.rs              AppContext: tracing, the selected store, exchange connectors, prompts
│   ├── data_source.rs          --data-source and its token, --data-source-token, read once and never shown, for data sync and trade run alike: another instance's server connected to in the exchange's place for a command's bars, named in a live run's preview, and warned of where nothing checks whose bars it holds
│   ├── data_source/            its unit tests, beside it for the line budget
│   │   └── tests.rs            a server's URL and its token as the flags read them, what is refused before anything is opened and never shown, and what a refused token is answered with
│   ├── signals.rs              Ctrl-C and SIGTERM, counted from before a command's first request into the Interrupts its engine checks
│   ├── storage_args.rs         the global storage flags, where each value came from, their redaction, and tests
│   ├── strategy.rs             --strategy, --entry and --params read once and made into a bundle, beside the manifest written for them, and --python held to its place, for backtest and trade run alike
│   ├── strategy/               its unit tests, beside it for the line budget
│   │   └── tests.rs            the manifest written from the flags, every value read back, and a strategy bundled as it was read, whatever becomes of its path
│   ├── worker_log.rs           what a strategy's worker says as a command prints it: each line with its control characters written out, and a job's progress in tenths
│   ├── tests.rs                root-parser unit tests and the config-matrix and README drift checks
│   ├── tests/                  the rest of its unit tests, beside it for the line budget
│   │   ├── deployment.rs       docs/server-deployment.md held to the command line, the Compose file it shows to deploy/compose.yaml, and that file's server to serve run's settings
│   │   ├── help.rs             every argument --help shows has a help text, and --interval's names each interval
│   │   ├── limits.rs           the table of limits in docs/configuration.md held to the protocol's names, and to serve run's flags and their defaults
│   │   ├── operations.rs       docs/server-operations.md held to the command line: each command of the page, and the server it starts with a listener for its metrics
│   │   └── snapshot.rs         docs/cli.json, the command line as data, made from the parser and held to it
│   ├── data/                   market-data commands
│   │   ├── mod.rs              quantforge data: subcommand enum and dispatch
│   │   ├── sync.rs             quantforge data sync: pull klines from the exchange, or from the server --data-source names, into the store, of the product line --category names
│   │   ├── validate.rs         quantforge data validate: check stored candles, of the product line --category names
│   │   ├── line.rs             a futures line's candles from the hosts of the store's environment, and what a contract's candles are measured in, printed
│   │   └── migrate.rs          quantforge data migrate: copy a SQLite store into PostgreSQL, and verify it
│   ├── backtest/               a command that runs, and holds the jobs group
│   │   ├── mod.rs              quantforge backtest: simulate a Python strategy on stored candles, in a worker of the command's own or on a --remote server
│   │   ├── local.rs            a Python strategy's run on this machine: the candles read, the bundle run in a worker that is the interpreter --python names, its log printed, its report
│   │   ├── remote.rs           a run on a server: the bundle uploaded, the job submitted, its log followed, its report
│   │   ├── report.rs           the report every kind of run prints
│   │   └── jobs/               the jobs a server holds
│   │       ├── mod.rs          quantforge backtest jobs: subcommand enum and dispatch
│   │       └── status.rs       quantforge backtest jobs status: where a job stands, its log followed, its report
│   ├── trade/                  strategy-bot commands
│   │   ├── mod.rs              quantforge trade: subcommand enum and dispatch
│   │   ├── run.rs              quantforge trade run: the polling bot of a Python strategy, dry-run by default and live behind its gates, on the exchange's bars or on those of the server --data-source names
│   │   ├── session.rs          a Python strategy's run, in dry-run or live: the strategy in a worker that is the interpreter --python names, asked one callback at a time by the engine here, which alone holds a live run's venue, its lines printed, its run recorded under its bundle
│   │   └── close.rs            quantforge trade close: market-sell the bot's position
│   ├── monitor/                account commands; every one needs credentials
│   │   ├── mod.rs              quantforge monitor: subcommand enum and dispatch
│   │   ├── status.rs           quantforge monitor status: balances, run, its reconciliation, orders, trades, open replacements
│   │   ├── reconciliation.rs   where a live run's journal and its exchange differ now, and what the run's last comparison came to: a section of the status report
│   │   ├── watch.rs            quantforge monitor watch: repeat the status report
│   │   ├── orders.rs           quantforge monitor orders: open orders on a symbol
│   │   ├── order_history.rs    quantforge monitor order-history: an order looked up, what the exchange reports of it recorded, and every state the store holds of it
│   │   ├── trades.rs           quantforge monitor trades: recent account trades
│   │   ├── place_order.rs      quantforge monitor place-order: one limit order, fitted, funded, and looked up rather than sent again
│   │   ├── replace_order.rs    quantforge monitor replace-order: a resting limit order changed, as one replacement of the store's ledger
│   │   ├── cancel_order.rs     quantforge monitor cancel-order: cancel one order
│   │   └── close_position.rs   quantforge monitor close-position: market-sell the free balance
│   ├── serve/                  the server other instances connect to
│   │   ├── mod.rs              quantforge serve: subcommand enum and dispatch
│   │   ├── run.rs              quantforge serve run: listen, answer, and stop on a signal
│   │   ├── access.rs           whom serve run answers: --server-token, refused where it is empty or no client can send it, the access line, and the warning of a server that listens beyond this machine without one
│   │   ├── limits.rs           what serve run holds its callers to: --max-queued-jobs, --max-submissions-per-min, --max-history-requests-per-min and --max-subscriptions, as the server's limits
│   │   ├── metrics.rs          what serve run shows of itself: --metrics-listen, a listener of its own that answers GET /metrics and nothing else, refused the address --listen has, answered until the server has stopped
│   │   ├── workers.rs          what runs serve run's jobs and how each worker is started: --job-python and --worker-profile, with the image, the engine and the runtime of the container profile, each refused where it belongs to the other
│   │   └── ingest.rs           what serve run takes in with --ingest: each market synced on a thread of its own, and its bars handed to the server's sessions once stored
│   ├── store/                  the database's own record: environment, identity, legacy runs
│   │   ├── mod.rs              quantforge store: subcommand enum and dispatch
│   │   ├── status.rs           quantforge store status: identity, environment, migrations, legacy runs
│   │   ├── bind.rs             quantforge store bind: declare the environment, once and for life
│   │   └── adopt_run.rs        quantforge store adopt-run: give a legacy run a verified identity
│   └── worker/                 the hidden command a job's worker process runs, not in --help
│       └── mod.rs              a job's worker: run before any thread starts, on stdin and stdout
├── protocol/                   the wire format between instances; uses no other module
│   ├── mod.rs                  the wire spec: encoding, versions, compatibility; ProtocolError
│   ├── version.rs              ProtoVersion, PROTO_VERSION, MIN_SUPPORTED, VersionRange negotiation
│   ├── discovery.rs            ServerVersion: what GET /version answers, the same in every version
│   ├── decimal.rs              ExactDecimal: exact decimals as JSON strings, never numbers
│   ├── hash.rs                 ContentHash: the sha256: names of stored content
│   ├── errors.rs               the error envelope every surface answers with, and its HTTP statuses
│   ├── bundle/                 Python strategy bundles: the files, the manifest, the canonical tar
│   │   ├── mod.rs              Bundle: build, read back, hash, and admit a bundle; the spec's constants
│   │   ├── path.rs             BundlePath and BundleFile: the path rules that extract anywhere
│   │   ├── files.rs            BundleLimits, and the checks each file and the whole set pass
│   │   ├── dir.rs              collecting a bundle from a directory, never following a link
│   │   ├── archive.rs          the canonical tar writer and the code hash
│   │   ├── reader.rs           the strict reader a server checks an upload with
│   │   ├── manifest.rs         Manifest: quantforge.toml as bundle TOML, checked key by key
│   │   ├── written.rs          written_manifest: the manifest a client writes for a strategy without one, in one canonical form
│   │   ├── entry.rs            Entry: the module and class the worker runs
│   │   ├── params.rs           Params: the strategy's parameters as JSON
│   │   ├── requirement.rs      EngineVersion, EngineRequirement, PythonVersion
│   │   ├── package.rs          PackageName and PackageVersion, normalized and canonical
│   │   ├── runtime.rs          Runtime: what a server runs bundles on, and admission
│   │   └── problems.rs         BundleProblem, ProblemCode, BundleError: why a bundle is refused
│   ├── jobs/                   remote backtests of a Python bundle, over HTTP
│   │   ├── mod.rs              the job surface and JobId
│   │   ├── submission.rs       JobSubmission: the bundle's hash, the candles, the backtest settings
│   │   ├── status.rs           JobStatus, JobState, and the references to a job's results
│   │   ├── logs.rs             LogLine, JobProgress, LogQuery and LogPage: a job's log, read a page at a time
│   │   ├── log_stream.rs       LogFrame: the frames of the WebSocket stream that follows a job's log
│   │   ├── result.rs           JobResult and ResultLink: a succeeded job's metrics, and where its files are
│   │   ├── provenance.rs       Provenance and the identity of its inputs: what a job ran on, recorded before it ran
│   │   ├── rerun.rs            RerunReport, RerunVerdict and Divergence: a job run again, and where its result first differs
│   │   └── runtime.rs          JobRuntime: what a server's workers run bundles on, or none
│   ├── results/                what a job produces: its metrics, trades and equity curve as files
│   │   ├── mod.rs              the result contract: files, columns, types, decimals; ResultKind, ResultError
│   │   ├── metrics.rs          Metrics: the summary, and metrics.json
│   │   ├── trades.rs           TradeRow, and trades.arrow written and read back strictly
│   │   ├── equity.rs           EquityRow, and equity.arrow written and read back strictly
│   │   ├── arrow.rs            the one Arrow IPC file a table is: its schema, record batch and footer
│   │   ├── reader.rs           a table's file read back: its record batch, and each column from its buffers
│   │   └── flatbuf.rs          the FlatBuffers layout Arrow's metadata takes, built and read by hand
│   ├── segments/               stored candles over HTTP: the markets, a range, each segment
│   │   ├── mod.rs              the history routes and their rules; SegmentEntry, the media type, the cache header
│   │   ├── markets.rs          MarketIndex and MarketEntry: what GET /v1/markets answers
│   │   └── candles.rs          CandleRangeQuery and CandleRange: what GET /v1/candles asks and answers
│   ├── signal/                 a TradingView alert's payload, strict, and the receipt that answers it
│   │   ├── mod.rs              the signal format: its fields, its strictness, a signal's identity; the limits
│   │   ├── fields.rs           SIGNAL_FIELDS, and the rule each field's value is held to
│   │   ├── words.rs            SignalKind, SignalSide, SignalCategory: the format's fixed words
│   │   ├── times.rs            SignalTime: a UTC time as TradingView renders it, read strictly
│   │   ├── json.rs             a body read down to its members: its size, its depth, each member as written
│   │   ├── read.rs             a body read as a signal: every member judged, every problem found
│   │   ├── payload.rs          Signal: what an alert asks, its ID, its canonical payload and its hash
│   │   ├── problems.rs         SignalProblem, SignalProblemCode, SignalProblems: why a body is no signal
│   │   └── receipt.rs          SignalReceipt, ReceiptState: where a recorded signal stands, never an order
│   └── stream/                 bars as they close, over a WebSocket
│       ├── mod.rs              the session flow, a client that falls behind, ClientFrame and ServerFrame, Ping and Pong
│       ├── handshake.rs        Hello and HelloVersions, Welcome, AuthToken, SessionId, SessionLimits
│       ├── bars.rs             Subscribe, BarClosed, Bar, GapNotice, GapReason
│       └── close.rs            CloseCode: why the server ended a session, as the status code of its close
├── model/                      domain types every layer speaks
│   ├── mod.rs                  ModelError and the re-exports
│   ├── account.rs              VenueAccountId (issued, or a key fingerprint outside mainnet) and AccountRef
│   ├── book.rs                 TopOfBook: a market's best bid and best ask, each with what it offers
│   ├── candle.rs               Candle and validate_candles
│   ├── candle_batch.rs         CandleBatch: candles as columns, the Python interchange
│   ├── client_order_id.rs      SpotClientOrderId, SpotOrderLeg: a Spot order's client ID, chosen before its request from what the order is
│   ├── decimal.rs              round_down_to_step and the decimal ↔ float64 conversions
│   ├── durability.rs           DurabilityReport: the settings a store's commits rely on, read back
│   ├── exact.rs                Exact: fractions of whole numbers of any size, for the arithmetic that must not round
│   ├── exact/                  its unit tests, beside it for the line budget
│   │   └── tests.rs            an independent model's arithmetic answered exactly, and whole numbers held to the machine's own
│   ├── identity.rs             Environment, InstrumentId, venue ids as text, OperationId, the text_id! macro
│   ├── interval.rs             Interval: wire form, step duration, parsing
│   ├── job.rs                  JobId, BundleHash, ResultHash, JobPhase, JobRecord, StoredResult: a remote backtest as a store keeps it
│   ├── market.rs               Symbol, Venue, Category, ExchangeId (the product lines), MarketId
│   ├── market/                 its unit tests, beside it for the line budget
│   │   └── tests.rs            a symbol's normalization, each product line's spellings, and names read back or refused
│   ├── money.rs                Asset and Money: amounts that never mix assets
│   ├── order.rs                Side, TimeInForce, OrderStatus and its transitions, Fill, ExchangeOrder, AccountTrade
│   ├── order/                  an order's lifecycle, beside it for the line budget
│   │   └── lifecycle.rs        OrderLifecycle: the rows of the order journal, an order moved by each report of it, its totals and average price exact
│   ├── provenance.rs           InputsIdentity, NewProvenance, PackedSegment, ProvenanceRecord: a job's provenance as a store keeps it
│   ├── reconciliation.rs       Reconciliation, Drift: a live run's journal compared with its exchange, each difference with its class, what is done about it and an operator's remedy
│   ├── refusal.rs              Refusal: why a request stops short of a venue
│   ├── request.rs              the exchange-agnostic requests a connector serves
│   ├── rules.rs                SymbolRules and AssetBalance: a market's rules, and every amount an order carries fitted to them
│   ├── rules/                  the rules' names and refusals, what an order costs, and its unit tests beside it for the line budget
│   │   ├── breach.rs           SymbolRule and RuleBreach: the rule an amount breaks, in words, with the nearest amount the market takes
│   │   ├── funding.rs          what a limit order costs the account, and Shortfall: what the order needs beside what the account holds
│   │   └── tests.rs            awkward steps and ticks, the exactness a decimal division lacks, and every refusal's wording
│   ├── run.rs                  BotRunState, PositionState, ClosedTrade, TargetPosition, and RunStrategy: what a run records of its strategy
│   ├── segment.rs              SegmentHash, SegmentRef, SegmentPlan: what the segment store hands out
│   ├── store.rs                StoreId, StoreActivation, StoreIdentity, RunIdentity, the migration log
│   ├── timestamp.rs            TimestampMs, now_utc_ms, RFC 3339 conversions
│   ├── user_data.rs            UserDataEvent: what an exchange pushes of an account; AccountRecord: a row of a live run's account log, each fill once
│   ├── execution/              the execution store's records, and the unit that writes them whole
│   │   ├── mod.rs              what the module holds, the helpers of every stored form, and the re-exports
│   │   ├── scope.rs            ExecutionScope: the venue, family, environment, account and profile a record is of
│   │   ├── signal.rs           SignalRecord, SignalState, SignalDelivery: a signal in its profile's inbox
│   │   ├── signal/             its unit tests, beside it for the line budget
│   │   │   └── tests.rs        a delivery sent again, another payload under its ID, a judgment made once
│   │   ├── intent.rs           IntentRecord: an admitted signal's intent, the operation that carries it out, its cycle
│   │   ├── operation.rs        OperationRecord, NewOperation, OperationKind, OperationKey: what a store numbers
│   │   ├── operation/          its unit tests, beside it for the line budget
│   │   │   └── tests.rs        what an operation may name, and how a replacement moves
│   │   ├── replacement.rs      Replacement, OrderRef, SpotReplaceState: a Spot amend or cancel-replace
│   │   ├── order.rs            OrderRecord, OrderPhase, OrderEvidence: an order's identity before it is sent, then what is learned
│   │   ├── order/              its unit tests, beside it for the line budget
│   │   │   └── tests.rs        a final report that stands, and a record that holds only its own order's report
│   │   ├── fill.rs             FillRecord: a venue's fill, recorded once
│   │   ├── cycle.rs            CycleRecord: a position cycle, numbered as the operation that opened it
│   │   ├── ledger.rs           LedgerEntryRecord: a venue's ledger entry, recorded once, with the cycle it is counted to
│   │   ├── reservation.rs      Reservation, PoolReservations: margin held for an entry, against its pool
│   │   ├── reservation/        its unit tests, beside it for the line budget
│   │   │   └── tests.rs        a pool's total: exact, with the places of its longest amount, or refused
│   │   ├── incident.rs         Incident, Halt, IncidentKind: what halts entries until an operator has looked
│   │   ├── outbox.rs           OutboxEvent, EventKind, DeliveryState: what is told, and whether it was
│   │   ├── outbox/             what an event is known by
│   │   │   └── key.rs          EventKey: the key an event is told once under, of a signal, an operation, a cycle, a trade, or what a monitor saw
│   │   ├── lease.rs            Lease, Fence, FenceToken, LeaseRequest: who may act on a position
│   │   ├── record.rs           Record, RecordKind, Stored, Expect: a record of any kind, and what a change expects to find
│   │   ├── unit.rs             ExecutionUnit, Change, DeliveryWrite, PoolGuard: everything one write changes
│   │   └── commit.rs           Commit, Stale, Fenced, Found: what a unit came to
│   ├── transfer/               what a transfer between two stores carries
│   │   ├── mod.rs              a row's values, their canonical text, the market, the target's record
│   │   ├── tables.rs           the tables a transfer copies, in copy order, and those each store keeps
│   │   ├── jobs.rs             the job store's tables, as a transfer copies them
│   │   ├── execution.rs        the execution store's tables, as a transfer copies them
│   │   └── tables/             its unit tests, beside it for the line budget
│   │       └── tests.rs        a table's header, its key, and how many of its rows a batch holds
│   ├── units.rs                Price, BaseQty, Contracts, Quantity, FaceValue, Leverage, PositionSide
│   └── futures/                the futures contract of ADR 0002, used through its module
│       ├── mod.rs              the contract's two rules, and the re-exports
│       ├── identity.rs         PositionKey, ProfileId, OwnerTag, ProfileIdentity, epochs, cycles, signals
│       ├── client_order_id.rs  ClientOrderId: layout 1, at most 36 characters both venues accept
│       ├── instrument.rs       a futures instrument's rules, universe rule 1, PriceSnapshot
│       ├── account.rs          the account, its settings, brackets and fee rates, its positions
│       ├── modes.rs            ModeRefusal: the account kinds and the position mode that may not arm, with what to change
│       ├── order.rs            entry and reduce-only orders, an entry held to its instrument's market-order step and limits, acknowledgements, orders, fills, Rejection
│       ├── order/              its unit tests, beside it for the line budget
│       │   └── tests.rs        what a close order refuses, and which statuses can still fill
│       ├── stop.rs             the exchange-held stop: requests, read-backs, placements
│       ├── coverage.rs         CoveredStop: the read-back that alone makes a position protected
│       ├── ledger.rs           funding, fee and PnL records, closed-PnL summaries, TimeWindow
│       ├── events.rs           an account's private events
│       ├── intent_state.rs     IntentState: the signal_intent machine, gated on evidence
│       ├── intent.rs           ExternalIntent: a signal's versioned record, the policy it was admitted under, and §9's bounds
│       ├── intent/             the record read back from a store, and its unit tests
│       │   ├── stored.rs       what a stored intent must hold to be read back, an admitted entry's policy among it
│       │   └── tests.rs        admission under an entry's own policy and an exit's none, and the stored records refused
│       ├── policy.rs           an automation profile's policy: RiskPercent, StopPercent, ProfileLabel, PolicyRevision
│       ├── policy/             the policy as a document, its changes, and what an entry is held to
│       │   ├── document.rs     ProfilePolicy: defaults, per-asset settings and capital, one whole document per revision
│       │   ├── change.rs       PolicyChange: each change makes the next revision, stamped on what it changed
│       │   ├── effective.rs    EffectivePolicy: what an instrument trades on, and where each setting came from
│       │   ├── snapshot.rs     PolicySnapshot: what an admitted entry carries, the stop it uses, why an entry is refused
│       │   ├── check.rs        PolicyProblem: a policy held against the venue's own instrument list
│       │   ├── tests.rs        the units, the revisions, and the stored form of a policy
│       │   └── tests/          the rest of its unit tests, beside it for the line budget
│       │       ├── changes.rs  what a change stamps, and the changes a policy refuses
│       │       └── entries.rs  an entry's refusals in their order, a snapshot's stored form, the venue check
│       ├── sizing.rs           risk sizing: the rules of ADR 0002 §6, its three answers, and how an amount is reported
│       ├── sizing/             an entry sized from its policy, the venue's rules and an account snapshot
│       │   ├── request.rs      SizingRequest: everything one sizing reads, with Freshness, Observed and UsdIndex
│       │   ├── fault.rs        SizingFault: an input sizing cannot trust, by kind and by input
│       │   ├── funding.rs      the trust checks in their order, and margin_pool: the pool and the wallet that fund an entry
│       │   ├── steps.rs        the rules in order: budget, stop, quantity, notional, margin, bracket, pool, wallet
│       │   ├── figures.rs      Sizing, SizedEntry and SizingRefusal, with every figure reached
│       │   ├── submission.rs   SizedEntry::at_submission: a crossed stop and risk drift, against fresh prices
│       │   └── fill.rs         SizedEntry::fill_risk: the risk the fills took, beside the risk sized
│       ├── signal.rs           an external signal before it is an intent: ExternalSignal, SignalAgeLimit, Delivery
│       ├── signal/             a signal resolved for the profile its URL selected, and held against positions
│       │   ├── hash.rs         SignalHash: the name of a signal's canonical payload
│       │   ├── ticker.rs       ProfilePolicy::instrument_named: the two spellings a ticker names an instrument by
│       │   ├── resolve.rs      ExternalSignal::resolve: whose it is, how old, what it names, an entry's policy
│       │   ├── cycle.rs        ExitIntent::closes and EntryIntent::against: an exit's position, an entry's held side
│       │   ├── tests.rs        each rule of a signal alone, on one small profile: its age and what it asserts
│       │   └── tests/          the rest of its unit tests, beside it for the line budget
│       │       ├── tickers.rs  the two spellings a ticker names an instrument by, and which comes first
│       │       └── records.rs  a resolved signal, a delivery sent again, an exit's position, an entry's held side
│       ├── protection_state.rs ProtectionState: the futures_position machine, gated on evidence
│       ├── series.rs           CandleUnits and VolumeUnit: what an instrument's candles are measured in, whether rule 1 keeps its history, and where that ends
│       ├── position.rs         PositionCycle, CloseReason, OperatorRemoval
│       ├── accounting.rs       RealizedPnl and AccountingStatus: net PnL per settlement asset
│       ├── cycle_fills.rs      CycleFills: a cycle's fills, from its first until the position is back at nothing, and how a ledger entry counts to them
│       └── cycle_accounting.rs CycleAccounting: what a cycle made from its fills and its ledger entries, the same money counted once, and each AccountingGap that keeps it provisional
├── ports/                      the seams: connector and storage traits, capabilities, error kinds
│   ├── mod.rs                  Spot connector traits, their capabilities and errors; re-exports the storage ports
│   ├── klines.rs               KlinePages: a window of candles walked page by page, each candle once
│   ├── stream.rs               KlineStream and UserDataStream: a market's candles as they close, and an account's orders and balances as they move, over a connection that ends
│   ├── publisher.rs            Publisher: where a market's closed bars go once a store has them, CommittedBar and its Arrival, and what a publisher and an ingester each promise
│   ├── clock.rs                Clock, the injected time source, and SystemClock
│   ├── access.rs               AccessPolicy: who may ask a server for what, an Access and why it is denied; AllowAll and StaticToken, the two policies the crate has
│   ├── access/                 its unit tests, beside it for the line budget
│   │   └── tests.rs            the two policies, what an access names, and the port's page held to its example and to every access
│   ├── trading.rs              CancelReplaceOutcome and ReplaceLeg: each half as answered; Lookup and submit_once: an order sent once, then looked up
│   ├── storage.rs              CandleStore, SegmentStore, RunJournalStore, StoreControl, StorageError
│   ├── jobs.rs                 JobStore: a server's bundles, jobs and their results, each move of a job one guarded change
│   ├── policy.rs               PolicyStore: automation profiles and every revision of their policies, appended
│   ├── execution.rs            ExecutionStore: the signal inbox, the ledger, the outbox and the leases, each write one unit
│   ├── inbox.rs                SignalInbox: where a webhook route's deliveries are recorded, each by its deadline, and WebhookRoutes, the tokens that select a profile
│   ├── transfer.rs             TransferSource, TransferSnapshot, TransferTarget: a store's rows for a copy
│   ├── futures.rs              futures ports by capability, a USD index among the prices, the orders a venue placed itself, FuturesCapabilities, FuturesConnectors
│   └── futures/                the two of them with a file of their own
│       ├── events.rs           PrivateEventConnector: an account's private events, a connection opened again within bounds, every end a loss, and the stream's health
│       └── protection.rs       ProtectionConnector: a close held to what is still held, an order's cancel, and the position's stop, placed, read back, replaced with a stop in place throughout, each covering what the position was read to hold, and cancelled only where that takes no protection; StopReplaceError
├── exchange/                   the connector registry, one adapter per exchange, and the conformance suite
│   ├── mod.rs                  the registry API: lookup, lookup_line, name, connect, ExchangeConnectors; the gateway to futures
│   ├── cache.rs                RulesCache: each symbol's rules kept for RULES_TTL, read again on a refresh
│   ├── credentials.rs          ApiCredentials: an API key and secret, never printed
│   ├── futures.rs              FuturesGateway: a venue's futures in one environment, a line's public data, whose account credentials open, and a profile's route once its account is proved, with what it reads and sends; Lane, what a request is for
│   ├── futures/                what an adapter gives it, and its unit tests
│   │   ├── line.rs             FuturesEndpoints, the wallet API's host among them; FuturesLine, a line as its adapter gives it; LinePorts, the ports its connector carries
│   │   ├── market.rs           FuturesMarketData: a line's candles and their stream, each contract held to the line's own listing, to universe rule 1 and to where its history ends
│   │   ├── market/             its unit tests, beside it for the line budget
│   │   │   └── tests.rs        another line's symbol and a contract outside the universe refused before a candle is asked for, a delisted contract's end, and how long a listing is kept
│   │   ├── owned.rs            Owned: a line's port held to the orders and the stops of one profile, by the owner tag in each client order ID
│   │   ├── owned/              its unit tests, beside it for the line budget
│   │   │   └── tests.rs        its own profile's orders and stops handed to the line, and another profile's never
│   │   ├── tests.rs            each line and environment at hosts of its own, a route opened on the account proved, every other refused with reads alone sent, a ban both lines keep
│   │   └── tests/              the rest of them, and what they run against
│   │       ├── reads.rs        a line's instruments read without credentials, and a route's account on its own line, each by the gateway's clock
│   │       └── stand_in.rs     a server on this machine that plays a venue's clock and the balances of each API key
│   ├── registry.rs             product line to name, default endpoint, factory; the only line-to-adapter map
│   ├── registry/               its unit tests, beside it for the line budget
│   │   └── tests.rs            each line registered as its adapter serves it, found by its venue and category, built or refused
│   ├── conformance/            the contract every exchange connector meets, written as checks
│   │   ├── mod.rs              the contract itself, Target, Outcome, run, and the safety refusals
│   │   ├── check.rs            Check: each check's id, summary, and what it needs to run
│   │   ├── support.rs          the check context, how a check fails, and the requests checks share
│   │   ├── clock.rs            the exchange clock and closed-bar checks
│   │   ├── klines.rs           candle shape, window bounds and limit, paging, and gaps
│   │   ├── rules.rs            the symbol rules, and the trading rules orders must meet
│   │   ├── orders.rs           a filled market order, from the buy to the sell-back
│   │   ├── limits.rs           limit orders resting, expiring and cancelled, and cancel-replace half by half
│   │   ├── partial.rs          a limit buy at the best ask that fills in part, cancelled keeping its fills, its lifecycle exact
│   │   ├── errors.rs           the error kinds a live exchange can be made to answer with
│   │   ├── faults.rs           the scripted faults: clock skew, rate limits, pauses and bans, outages, garbled answers
│   │   └── matrix.rs           the feature matrix: capabilities beside the results
│   └── binance/                Binance's adapter: Spot's REST API, candle stream and user data stream, and the two futures lines
│       ├── mod.rs              module root and Binance's registry entries
│       ├── client.rs           BinanceSpotClient: the Spot product the transport serves, production-host check
│       ├── convert.rs          wire DTOs to domain types
│       ├── errors.rs           Spot's error codes and HTTP statuses to ExchangeErrorKind
│       ├── futures/            the USDⓈ-M and COIN-M lines, two products of the one transport
│       │   ├── mod.rs          both lines' documentation, with the day it was read, and their registry entry
│       │   ├── account.rs      whose account an API key opens, its wallets and margin pools, and its kind as the wallet API says it
│       │   ├── client.rs       BinanceFuturesClient: a line of either product, with its credentials, lane and clock; whose account it opens, and of what kind
│       │   ├── client/         its unit tests, beside it for the line budget
│       │   │   └── tests.rs    a line played on this machine, which trades for the account it is confirmed for and answers for its own instruments alone
│       │   ├── endpoints.rs    each line's hosts in each environment, written out whole, mainnet's with the wallet API's; no testnet
│       │   ├── errors.rs       each line's error codes and HTTP statuses to ExchangeErrorKind
│       │   ├── event_wire.rs   a frame of an account's stream read into the shared contract's events: what each event is, and what is passed over, of another account, or cannot be read
│       │   ├── event_wire/     the events' shapes, what each says, and the unit tests
│       │   │   ├── frames.rs   the shapes of the events, under the letters Binance writes them in
│       │   │   ├── orders.rs   an order, the trade that moved it and a conditional order, each read as a query's row is
│       │   │   ├── account.rs  wallets and positions as they moved, a setting that changed, and the positions Binance warns of
│       │   │   ├── tests.rs    an order with and without its trade, a margin call, and what is passed over, refused, or of another account
│       │   │   └── tests/      the rest of them
│       │   │       ├── account.rs a wallet and a position as they moved, funding's instrument, and a setting that changed
│       │   │       └── conditional.rs a stop in each of its states, the order it became, and a conditional order that is no stop
│       │   ├── income.rs       an instrument's income records as ledger entries: a window read by its times alone, each record told by its type and its ID together
│       │   ├── instruments.rs  exchangeInfo to FuturesInstrument: kind, status, assets, face value and rules; an unreadable listing left out with a warning
│       │   ├── klines.rs       a line's klines to candles, digit for digit: a page held to what Binance says of one, COIN-M's window of 200 days, and how long a page's row may still change
│       │   ├── leverage.rs     the one setting that is changed: a leverage within the account's brackets, on a flat instrument with no order open, read back
│       │   ├── listen_key.rs   ListenKey: the key of an account's stream, asked for and kept with the API key alone, never ended and never printed
│       │   ├── lookup.rs       the order query port: an order by its client ID, the open orders, and a window's trades and the orders Binance placed itself, each read whole, a full answer never taken for its span, and a window from before what Binance keeps refused
│       │   ├── market.rs       a line's candles, their stream and its clock behind the market data port, and what a line declares of them
│       │   ├── order_wire.rs   an acknowledgement read for the order's name alone, an order read back and a trade, each in its line's unit; a hedge-mode account's refused
│       │   ├── orders.rs       the entry and protection ports: a market entry in the ordinary lane, a reduce-only close held to what is still held, an order's cancel, and an unknown outcome told as one; a stop handed to the modules below
│       │   ├── positions.rs    positionRisk to PositionSnapshot, joined with what each line says elsewhere; hedge-mode rows refused
│       │   ├── positions/      its unit tests, beside it for the line budget
│       │   │   └── tests.rs    a row's side, size and money on each line, a flat one, COIN-M's join, and a hedge-mode account's rows
│       │   ├── prices.rs       the mark and index as Binance dates them, the book as it was read, and the index a USD pool is measured at
│       │   ├── private_stream.rs an account's stream behind the events port: its key kept, its connection rotated and opened again within bounds, every end a loss, and its health
│       │   ├── private_stream/ what keeps it up, and its unit tests
│       │   │   ├── upkeep.rs   the listing a symbol is held to, a connection opened, its key kept, and a connection given up
│       │   │   ├── tests.rs    the listing and the key asked for, the stream opened on its line's own route, the key kept, and a connection rotated, lost and opened again
│       │   │   └── tests/      the rest of them, and the venue they ask
│       │   │       ├── events.rs what comes of the frames: every event in Binance's order, what cannot be read, an event of another account, a frame a call was given up on, a key due while frames keep coming, and a symbol the listing lacks
│       │   │       ├── health.rs the wait after a connection that did not last, what a stream says of its health, a connection's silence while its key is kept, and no key asked for before the account is confirmed
│       │   │       └── stand_in.rs a futures line on one port of this machine: its listing, an account's stream key, and that stream, each connection played by a script
│       │   ├── products.rs     the two futures products and the wallet API's, the limits the lines share, and the paths each line is asked and sent at
│       │   ├── reads.rs        the instrument and account ports: each read's requests in their order, and what each weighs
│       │   ├── settings.rs     the position mode, an instrument's margin mode and leverage, the account's brackets and its fee rates
│       │   ├── stop_cancel.rs  a stop's cancel: only one QuantForge placed, by its client ID, and never the only stop of a position still held
│       │   ├── stop_replace.rs a stop replaced through a bridge: each stop read back with the position before the one it stands in for is cancelled, and what a step that fails leaves in place
│       │   ├── stop_wire.rs    an acknowledgement read for the stop's name alone, and a conditional order read back: the stop it is, in its line's unit, or no stop of a position
│       │   ├── stops.rs        a position's stop on the algo order API: a close-all or a bridge on the mark price, in the protective lane, a price that has crossed told as final, the open stops, and one stop by either of its names
│       │   ├── stream.rs       a contract's kline stream on its line's route: the candles that close, and an event marked as the other line's refused
│       │   ├── wire.rs         Binance's amounts read exactly from their strings, and whole numbers as integers: never a float
│       │   ├── tests.rs        the endpoints, limits, paths and error codes held to the documentation as it was transcribed, and an account read, signed
│       │   └── tests/          the rest of them
│       │       ├── capabilities.rs what each line says of itself: its stops, its lookups, how far back its history is read, and how long its ledger and its stream are given
│       │       ├── cases.rs    every read and the leverage change held to the cases an independent model wrote: the requests in order, and the answer digit for digit
│       │       ├── market.rs   a line's candles and their stream held to the cases of another model: each request and connection, and every candle digit for digit
│       │       ├── order_guards.rs a window of more trades than an answer holds read whole, and nothing sent before the account is proved nor where a close's position cannot be read
│       │       ├── orders.rs   every order, cancel and lookup held to the cases of a third model, and where each line sends and asks
│       │       ├── page.rs     docs/futures-venues.md held to both transcriptions and to the cases
│       │       ├── reads.rs    the paths and the wallet API's host held to the cases, what a listing leaves out, and no leverage set before the account is proved, in the monitoring lane, or while an order triggers or fills between the reads
│       │       ├── recovery.rs every read of an account's history and every frame of its stream held to the cases of a fifth model, and where each line keeps its income and its stream key
│       │       ├── recovery_guards.rs a window of more income than an answer holds read whole, by its times alone and with no page
│       │       ├── recovery_page.rs docs/futures-venues.md held to the fifth model's cases: an account's stream and its ledger, why a cycle closes, and what its accounting can lack
│       │       ├── route.rs    a route's entry in the ordinary lane and its close, cancel and stop in the protective one, and nothing sent, cancelled or replaced that was recorded for another profile
│       │       ├── script.rs   a venue as a case scripts it: each request it is to be sent, in order and signed or not, its answer, and a clock that moves on with every answer
│       │       ├── stop_guards.rs a window of more forced orders than an answer holds read whole, no stop placed or cancelled before the account is proved, and a stop read from Binance each time
│       │       └── stops.rs    every stop placed, read back, replaced and cancelled, and the orders Binance placed itself, held to the cases of a fourth model, and where each line holds a stop
│       ├── orders.rs           the trading connector: market and limit orders, cancel-replace half by half, cancels, queries
│       ├── orders/             its unit tests, beside it for the line budget
│       │   └── tests.rs        each order's parameters, both halves of a cancel-replace, and a lost answer looked up, never sent again
│       ├── signing.rs          the query percent-encoded once, signed with HMAC-SHA256, and sent as signed; a WebSocket API call's parameters, sorted and signed as they are
│       ├── socket.rs           Socket: one WebSocket connection, opened within a limit, read a frame at a time, closed before its day is over, lost where nothing comes
│       ├── transport/          every request to Binance: its clock, its weight, what is sent again
│       │   ├── mod.rs          Transport: a product at its host, the credentials and the account they are confirmed to open; Quota, what Binance counts for every product that shares it, and the clock it counts by; no redirect followed
│       │   ├── answer.rs       an answer read: its JSON or its failure, the weight used, a 429's pause, a 418's ban; a lost one; what is left of a wait
│       │   ├── answer/         its unit tests, beside it for the line budget
│       │   │   └── tests.rs    each answer read, a pause's or a ban's end by either clock, what is left of a 429's pause, the signature taken out
│       │   ├── budget.rs       Budget: a read waits at its lane's share of a minute's weight; pauses and bans by the steady clock, and a limit whose body is on its way; the pause of an account's new orders, and the places entries leave to protective ones
│       │   ├── budget/         an account's orders, its refusals, the pause of a 429 that names none, its windows, and its unit tests, beside it for the line budget
│       │   │   ├── orders.rs   Orders: an account's new orders in each window, as many as Binance's answers report and beside them the ones that no answer has counted
│       │   │   ├── refusals.rs what a request the budget refuses fails with, and until when
│       │   │   ├── unstated.rs Spent: what the order counts say as a 429's headers arrive; which window it holds an entry or a protective order for, where it names no pause
│       │   │   ├── window.rs   Window: a count Binance keeps over windows of its own clock, by the latest reading of it
│       │   │   ├── tests.rs    the read share, a weight's minute by the latest clock reading, a pause of a minute and a longer one, a ban, an account's pause of orders
│       │   │   └── tests/      the rest of them
│       │   │       └── futures.rs each lane's share, entries refused while protective orders go, orders counted before their answers and beside another process's, an account counted whichever key signs, a limit that names no pause, and one whose body is on its way
│       │   ├── clock.rs        ServerClock: the exchange's clock offset and its drift warning; Now; Pause and its steady clock; the read of Binance's clock
│       │   ├── pending.rs      what stays open until an answer comes, and is settled though its caller gives up: an order on its way, and a limit whose body is
│       │   ├── reads.rs        SharedReads: a monitoring read sent once for everyone who asks at once, or within a second of its answer
│       │   ├── request.rs      Product, Signing, Effect and Request: what a request is, what it does, a read, an order, a cancel or a setting change, where it goes, whether it goes again; Turn, what those and its lane decide
│       │   ├── retry.rs        what is sent again: proven unprocessed, but no order or setting change after a 429, and a futures entry or a setting change only for its timestamp; or a read; at most three sends
│       │   ├── send.rs         a request sent: wait, sign, send, read, and send again or fail; its answer's limit kept from its headers on, though its caller gives up; the local clock where Binance's cannot be read
│       │   ├── ws_api.rs       the WebSocket API's calls: where it is served, a call signed and answered by its ID, its weight and its errors those of a REST request
│       │   └── tests/          the transport against a scripted server, on a paused clock
│       │       ├── mod.rs      the server, the clock it is read and signed by
│       │       ├── futures.rs  both futures lines: reads alone before the account is confirmed, and one weight, one account's orders and one clock between them
│       │       ├── futures/    the rest of them
│       │       │   ├── on_their_way.rs an order keeps its place until its answer comes, whatever the answers to others report, or until its window ends where its caller gives it up
│       │       │   └── refusals.rs what follows a refusal: an order that never waits, a limit that names no pause or whose body is on its way, and what goes again
│       │       ├── limits.rs   a 429's pause, a 418's ban, the body that says what they limit, the minute's weight, and the clocks they keep
│       │       ├── reads.rs    a monitoring read shared by who asks at once, a failure too, and by no other line, credentials or lane
│       │       ├── wire.rs     what is sent again, a lost answer, a clock that cannot be read, a redirect not followed, and what reaches the wire and the errors
│       │       └── ws_api.rs   each WebSocket API host, an answer matched to its call, a refusal's pause, a call that goes long after its connection opened, and no credential in an error
│       ├── types.rs            wire DTOs, the shapes the REST API returns and the user data stream pushes
│       ├── user_data.rs        BinanceUserDataStream: an account's orders and balances, pushed on a connection subscribed with one signed call
│       ├── user_data/          its unit tests, beside it for the line budget
│       │   ├── tests.rs        the subscription signed, a key refused or revoked, a subscription ended, a connection's day, a shutdown, silence, and no retired call
│       │   └── tests/          the rest of them, and what they run against
│       │       ├── events.rs   each event of the account read exactly, and what is not this stream's passed over
│       │       └── stand_in.rs a server of Binance's WebSocket API, whose connections follow a script
│       ├── venue.rs            the market-data and account connectors, and the declared capabilities
│       ├── ws.rs               BinanceKlineStream: one market's closed candles over a combined-stream connection, from the stream host of its REST host
│       └── ws/                 its unit tests, beside it for the line budget
│           └── tests.rs        each stream host, the frames read, and connections to a local server: pings, closes, a shutdown, silence, refusals
├── storage/                    persistence: one namespace per backend, the segment format, and opening one
│   ├── mod.rs                  declares them; re-exports SqliteStore, AnyStore and CandleReader
│   ├── settings/               which backend, and how to reach it: resolved, checked, never shown
│   │   ├── mod.rs              StorageBackend, StoreOwner, StorageRequest, StorageSettings, StorageConfigError
│   │   ├── connection.rs       the PostgreSQL URL: libpq's form, the sslmode table, the password redacted
│   │   ├── limits.rs           Durability and StorageLimits: what a commit promises, how long a call waits
│   │   └── tests/              the resolver's unit tests
│   │       ├── mod.rs          every resolve rule, and the shared limits
│   │       └── connection.rs   the sslmode table, every URL refusal, and the redaction
│   ├── any/                    AnyStore: every storage port, handed to the backend it holds
│   │   ├── mod.rs              the store a host opened, and every port but the job store's
│   │   └── jobs.rs             the job store, handed to its backend
│   ├── common.rs               what both backends share: exact decimal reads, a candle's window
│   ├── runs.rs                 what both backends' journals share: identity columns, state, adoption
│   ├── transitions.rs          what both backends' order journals share: a row's columns, and an order's identity as columns
│   ├── account_events.rs       what both backends' account logs share: a row's columns, and its event read back exactly or refused
│   ├── jobs.rs                 what both backends' job stores share: a job's columns, outcomes, refusals
│   ├── policies.rs             what both backends' policy stores share: a profile's columns, a stored policy, refusals
│   ├── execution/              what both backends' execution stores share: every unit decided in one place
│   │   ├── mod.rs              the port's reads as one macro, and an operation asked for again under its key
│   │   ├── tables.rs           the execution tables: a record's table, its key, and a whole row of it
│   │   ├── columns.rs          a scope, a position and a pool as their columns, and the note of a delivery
│   │   ├── rows.rs             every column a record's document decides
│   │   ├── read.rs             a query both backends run, and every stored row held to its document
│   │   ├── reads.rs            the port's reads, written once over a backend's rows
│   │   ├── plan.rs             a unit decided: what a backend reads for it, then what it writes and answers
│   │   ├── lease.rs            leases, fences and the store's activation, decided
│   │   └── lease/              its unit tests, beside it for the line budget
│   │       └── tests.rs        grants, renewals and releases, and each change of activation
│   ├── refresh.rs              what both backends' segment stores share: the refresh loop, packing, a plan
│   ├── races.rs                the shared cases' races, stepped through any backend's read and write-back
│   ├── retry.rs                retry_conflicts: running a transaction again, within the caller's budget
│   ├── factory.rs              StoreFactory: opens the selected backend through its registered provider, as a store or, to read only, as a reader
│   ├── factory/                the factory's unit tests
│   │   └── tests.rs            dispatch to test providers, and no fallback for a backend without one
│   ├── reader.rs               CandleReader: a store opened to read its candles, which creates, migrates and writes nothing, and its sentence for a range that held none
│   ├── postgres/               PostgreSQL: the bridge of ADR 0001, the schema chain and the stores, built with the postgres feature
│   │   ├── mod.rs              PostgresStore: connect, to write or only to read, ping and init
│   │   ├── runner.rs           the bridge's own runtime, and the reply channel callers block on
│   │   ├── bridge.rs           the bounded pool, each call's deadline and cancel, what each failure means
│   │   ├── durability.rs       what every connection is given, and what it found
│   │   ├── tls.rs              the rustls connector: the system's roots plus an optional CA file
│   │   ├── schema.rs           the DDL of every schema version, the advisory lock, the control row
│   │   ├── migrate.rs          the schema chain: created at init, one transaction per step under the lock
│   │   ├── candles.rs          CandleStore: batches unnested into one upsert that marks changed windows
│   │   ├── batch.rs            a batch as the upsert takes it: the last candle of each open time, the windows it marks
│   │   ├── coverage.rs         the markets the candle table holds, each found in two indexed steps
│   │   ├── jobs.rs             JobStore: guarded statements, a claim skipping what another holds locked
│   │   ├── job_logs.rs         a job's log: stored once under its job's ID, behind the copy guard, and read back
│   │   ├── provenance.rs       a job's provenance: recorded once with the segments packed for it, behind the copy guard, and read back
│   │   ├── policies.rs         PolicyStore: a profile and its first revision in one transaction, each later one a guarded insert
│   │   ├── execution/          ExecutionStore: a unit as one transaction that locks what it decides on
│   │   │   ├── mod.rs          units, operations and leases through the bridge, and the keys a unit holds before it reads
│   │   │   ├── schema.rs       the DDL of schema 10, and of schema 14 with the accounting it gives each earlier cycle
│   │   │   ├── engine.rs       the statements: a query, a guarded write, a pool's revision, an operation's number
│   │   │   └── leases.rs       a position's lease row, the store's standing, and the lock an activation takes
│   │   ├── journal.rs          RunJournalStore: one statement per call, run IDs in byte order
│   │   ├── transitions.rs      the order journal: a row appended once by its key, guarded while a copy is unfinished, an order's rows in order, a market's since a time, and the orders still open
│   │   ├── account_events.rs   the account log: a row appended once by its key, guarded alike, and a run's last rows of a kind
│   │   ├── control.rs          StoreControl: the store's record, its binding and legacy-run adoption
│   │   ├── activation.rs       the store's activation: its change, one transaction with its log, and the log read back
│   │   ├── transfer.rs         a transfer's reads in byte order, batches that skip what it holds, the record
│   │   ├── copying.rs          the guard that refuses every other write while a copy is unfinished
│   │   ├── segments/           SegmentStore, by the protocol of docs/storage-schema.md
│   │   │   ├── mod.rs          a plan in one snapshot, and loading a segment
│   │   │   └── build.rs        a refresh's reads and writes: a snapshot, a write-back under the mark's lock
│   │   └── tests/              the bridge's, the chain's and the stores' unit tests
│   │       ├── mod.rs          every calling context, the refusals, and the TLS connector
│   │       ├── candles.rs      a batch as one statement: the last duplicate, forced windows, sorted rows
│   │       ├── database.rs     against a real database: pool bound, deadlines, drop, password, TLS
│   │       ├── durability.rs   real failures in their categories, bounded calls, weak servers
│   │       ├── execution.rs    what a unit of the execution store waits for before it reads, and what it never does
│   │       ├── later_steps.rs  the steps since schema 13, each from the schema before it: the account log, then the ledger entries and each cycle's accounting
│   │       ├── lock_order.rs   the one order a unit takes its locks in, however it lists its changes
│   │       ├── migrate.rs      the chain over steps no build has: an upgrade, a failure, stores together
│   │       ├── reading.rs      a store opened to read: what it reads, the server's refusal of its writes, no schema created
│   │       ├── scratch.rs      a database of its own for a test
│   │       ├── seeds.rs        one row in every table of each schema, for the chain's tests to keep
│   │       ├── segments.rs     the races, a write-back waiting on a lock, reads that stay one snapshot
│   │       └── steps.rs        each real step up to schema 12 from the schema before it: every row kept, its tables added
│   ├── segments/               segment format 1: a window of candles, packed and named by its hash
│   │   ├── mod.rs              windows, compression, the hash, opening a fetched segment, SegmentError
│   │   └── payload.rs          the payload: candles as columns, exact decimal text, strict decoding
│   └── sqlite/                 SQLite backend
│       ├── mod.rs              SqliteStore: connections, SCHEMA_VERSION, row helpers
│       ├── migrate.rs          the schema chain: every earlier schema brought forward at init
│       ├── control.rs          store_control and schema_migrations: the StoreControl implementation
│       ├── errors.rs           SQLite's failures as the categories every backend shares
│       ├── wait.rs             how a connection waits for another writer's lock, by the clock
│       ├── reading.rs          connections that cannot write, and the store opened to read through them
│       ├── snapshot.rs         SqliteSnapshot: a store read-only from one snapshot, the source of a transfer
│       ├── candles.rs          candle table and the CandleStore implementation; marks changed windows
│       ├── jobs.rs             bundles and jobs: their DDL and JobStore, each move one statement
│       ├── provenance.rs       job_provenance: its DDL, and a job's provenance recorded once with the segments packed for it
│       ├── policies.rs         profiles and policy revisions: their DDL and PolicyStore, each revision one guarded insert
│       ├── execution/          the execution tables and the ExecutionStore implementation
│       │   ├── mod.rs          a unit as one immediate transaction: read, decide, write
│       │   ├── schema.rs       the DDL of schema 10, and of schema 14 with the accounting it gives each earlier cycle
│       │   ├── engine.rs       the statements: a query, a guarded write, a pool's revision, an operation's number
│       │   └── leases.rs       a position's lease row and the store's standing
│       ├── journal.rs          run table, run identity, and RunJournalStore; the journal DDL of every schema
│       ├── journal/            the journals beside a run's state, and its identity columns
│       │   ├── identity.rs     a RunIdentity written to and read from its four columns
│       │   ├── events.rs       order events and closed trades, and the schema-5 rewrite of their ids
│       │   ├── transitions.rs  the order journal: its DDL, a row appended once by its key, an order's rows in order, a market's since a time, and the orders still open
│       │   └── account_events.rs the account log: its DDL, a row appended once by its key, and a run's last rows of a kind
│       └── segments/           segment tables and the SegmentStore implementation
│           ├── mod.rs          the tables, the dirty marks, resolving a range, loading a segment
│           ├── build.rs        a refresh's reads and writes: a deferred snapshot, a short write-back
│           └── tests.rs        the shared conformance races, stepped through read, pack and write-back
├── sdk/                        the strategy boundary
│   ├── mod.rs                  StrategyError and the re-exports
│   ├── strategy.rs             the Strategy trait and its StrategyContext
│   ├── indicators.rs           the Indicator trait and Sma
│   └── double.rs               OnBars, the strategy the crate's tests share, compiled into no build but theirs: long and flat on the bars a test numbers
├── engine/                     the drivers: backtest, ingestion, live trading
│   ├── mod.rs                  EngineError, which every engine returns
│   ├── backtest.rs             BacktestEngine: fills at the next bar's open
│   ├── interrupts.rs           Interrupts: how many times a run was asked to stop, which the engines check and a strategy's session heeds
│   ├── backoff.rs              Backoff: the waits before a lost stream is opened again, and which failures pass by themselves
│   ├── data_sync/              DataSyncEngine: historical and incremental ingestion
│   │   ├── mod.rs              the engine, its first pass, and how it follows: the pages again, or the stream
│   │   ├── progress.rs         where a sync stands, what an iteration stored counted and moved past even where it failed part of the way, and the segments kept packed
│   │   ├── range.rs            fetching one range, settled candles only, or closed by the exchange's word; live trading shares it
│   │   ├── range/              its unit tests, beside it for the line budget
│   │   │   └── tests.rs        when a candle settles, what a page writes and holds back, the cutoff, an interrupt, three days of minutes
│   │   ├── sink.rs             where a sync's candles go: the store, and only once its write has answered, the publisher
│   │   ├── sink/               its unit tests, beside it for the line budget
│   │   │   └── tests.rs        each candle handed on once the store holds it, none of a write that failed or lost its answer, and another writer's candles taken all the same
│   │   ├── stream.rs           following a market by its stream: each candle once, gaps filled from the pages, a connection opened again
│   │   ├── stream/             its unit tests, beside it for the line budget
│   │   │   ├── tests.rs        on a paused clock: each candle once, gaps filled, an outage, the daily cut, the waits, an interrupt
│   │   │   └── tests/          what those tests run against
│   │   │       └── stand_in.rs StandIn: an exchange whose pages and connections follow a script, on the paused clock
│   │   ├── unattended.rs       a sync left to itself, as a server's is: each failure logged and waited out, and the sync taken up after the last candle it stored
│   │   ├── unattended/         its unit tests, beside it for the line budget
│   │   │   └── tests.rs        on a paused clock: a failed write waited out and made again, the longest wait for what does not pass, and a stop that ends the wait
│   │   └── tests.rs            the engine's unit tests: a range's start and end, when a sync goes on, what is left uncovered
│   ├── transfer/               TransferEngine: a store copied into another, and the copy verified
│   │   ├── mod.rs              the copy: batches that stand alone, the record, resuming
│   │   ├── checks.rs           what a copy refuses before it writes anything
│   │   ├── verify.rs           both stores read side by side: digests, checksums, differences
│   │   └── tests/              the engine against stores held in memory
│   │       ├── mod.rs          Memory: a store keyed as the real ones are, which fails and moves on cue
│   │       ├── copy.rs         what a copy writes and refuses, cut off and run again
│   │       └── verify.rs       what a verification reads and reports
│   └── live/                   LiveTradeEngine: the polling live and dry-run trader
│       ├── mod.rs              public surface and the run lifecycle, for whatever strategy its caller hands it
│       ├── runner.rs           the poll loop: the warm-up on the stored bars up to the last one the run decided on, each later bar handed over once, closed-bar detection, and a poll that fails waited out where the run waits its bars out
│       ├── execution.rs        order placement, exchange rules, dry-run vs live
│       ├── execution/          its unit tests, beside it for the line budget
│       │   └── tests.rs        dry-run fills on an awkward step, and the entry size and the exit quantity held to the rules
│       ├── submit.rs           a run's order sent once, and settled by its answer, by the stream's report of it, or by a lookup, whichever says first that it can fill no more; its fills by the answer where the reports lack one
│       ├── orders.rs           OrderJournal: every order a command sends recorded before its request, and moved by each report of it after
│       ├── book.rs             what an order that can fill no more leaves in the run's record, its position first: one the run has just sent, or one a reconciliation finds
│       ├── record.rs           FillJournal: what a filled order leaves in the journal, written until the store takes it, never by sending the order again
│       ├── reconcile.rs        Reconciler: a live run's journal compared with what its exchange holds, by their ports alone, at the start and once the run may have missed something
│       ├── reconcile/          the parts of a comparison, and what it comes to
│       │   ├── orders.rs       what became of each order the journal has as open, waited for while it may be on its way, and the open orders the journal lacks
│       │   ├── sent.rs         the orders a run sent, from its journal's rows and events and from the exchange, the oldest first
│       │   ├── position.rs     what those orders left beside the run's position: in step, one order lacked, a fee held, or an operator's to settle
│       │   ├── holdings.rs     what the account holds beside the position, and the sells since its entry that the journal lacks
│       │   ├── heal.rs         the run mended or halted: a lacked order booked, what became of the others recorded, the comparison logged
│       │   └── tests.rs        what a run's position comes to beside its orders, case by case
│       ├── account.rs          RunAccount: what a live run and the follower of its account tell each other of an order on its way, the fills the account log is owed, and when the run is to be compared with its exchange
│       ├── follow.rs           Follower: a live run's account followed beside the run, by the exchange's stream, or by the run's polls while none is up
│       ├── follow/             what the follower does with what it is told
│       │   ├── catch_up.rs     what a stream missed, read back: the orders that moved, the fills the log lacks, the balances
│       │   ├── journal.rs      an order moved by a report, and the account log's rows, each tried once
│       │   └── loss.rs         Loss: why the stream was lost, as the log and a warning say it
│       └── state.rs            run identity: create, resume, and resume checks
├── automation/                 automation on external signals: the policy service, the signal service, the inbox, the ledger, whether a position's entries may go, and the monitor of an account
│   ├── mod.rs                  what the module is for, and the re-exports
│   ├── policy.rs               PolicyService: profiles, changes checked with the venue, and an entry's policy
│   ├── signal.rs               SignalService: a signal resolved for the profile its URL selected, from its policy
│   ├── inbox.rs                InboxService: a delivery recorded before its answer, by the store alone and within its deadline, at one reading of the clock, and a lost answer looked up
│   ├── inbox/                  what becomes of a recorded signal after its answer
│   │   └── judge.rs            a pass over the signals not judged yet, read ahead of any venue, a profile's one after another and sixteen profiles beside each other, a venue asked once for a profile and waited for 5 seconds, and the follower that runs a pass whenever there may be something to judge
│   ├── readiness.rs            prompt_of and Readiness: what an event of an account's stream asks to be read back, and entries held until the position was read since
│   ├── monitor.rs              Monitor: one profile's account followed, an event heard for what it asks, and why a position's entries are held back
│   ├── monitor/                what a monitor reads through, its readings, what it shows and what it tells
│   │   ├── due.rs              what a monitor is asked to read back, and what a pass took of it given back where it was not read
│   │   ├── follow.rs           the loop a host runs: the stream followed, a pass whenever something is asked for, the whole account on a timer
│   │   ├── pass.rs             one position read back under its lease, a closed cycle's ledger read on, and the pass that reads whatever is asked for
│   │   ├── ports.rs            MonitorPorts and MonitorVenues: the ports of a profile's own route, the protection port left its reads alone
│   │   ├── set.rs              Monitors: one monitor for each profile a store holds, each on its own route, followed beside the others
│   │   ├── tell.rs             what a monitor tells the outbox of its own: a stream lost and restored, a setting changed, a margin call, a position that stays out of step
│   │   └── view.rs             AccountView and PositionView: an account as it was last read, each figure the venue's own with its unit and time
│   └── ledger/                 ExecutionLedger: what an executor records in the execution store, each step one unit
│       ├── mod.rs              the ledger, LedgerError, and a unit applied or answered
│       ├── admission.rs        a delivery recorded and judged: admitted, rejected, a no-op, a duplicate or a conflict
│       ├── orders.rs           an attempt recorded before it is sent, and the venue's evidence that settles it
│       ├── refuse.rs           a delivery refused as it arrives, recorded with its refusal in one write, and a signal the inbox holds left as it stands
│       ├── read_back.rs        a position read back from its venue in one write, and a closed cycle's ledger read until its accounting is final
│       ├── read_back/          the pass over one position, what it came to and what it tells, whose order a fill is of, and its stops
│       │   ├── events.rs       what a reading tells the outbox in its own write: a fill by hand, a protection that moved, a close, and a figure that is final
│       │   ├── pass.rs         the snapshot, the orders and, apart from them, the stops, a cycle's history, and a cycle moved only where the snapshot and the fills agree
│       │   ├── reading.rs      Reconciled and Accounted: what a reading found held, by whose stop, what differs, and where the accounting stands
│       │   ├── roles.rs        Roles: the operation a fill is of and who made it, by the venue's ID for its order, and why a cycle then closed
│       │   └── stops.rs        which stop a record is of, a report that says more than the store holds, and a held cycle's protection on the stops read with it
│       ├── replace.rs          a Spot replacement: one operation, the venue's cancel-replace or a controlled cancel-then-new
│       ├── replace/            what a replacement writes, and what settles it
│       │   ├── record.rs       each move one unit: the operation, the new order's record, and the event that tells of it
│       │   └── settle.rs       a lost answer reconciled, a replacement resumed, what is left placed once, and the balance check
│       └── resume.rs           an unknown outcome asked of the venue before anything is sent again
├── net/                        asking other instances as a client, in the protocol's wire format
│   ├── mod.rs                  what the module is for: a client that uses the protocol and nothing else of the crate, and a server's bars behind the engines' port
│   ├── client/                 RemoteClient: a server's routes, as backtest --remote speaks them and as a server's bars are read
│   │   ├── mod.rs              the version agreed, each route asked, a busy server asked again, a result checked before it is read
│   │   ├── address.rs          server_url: a server's URL checked, shown without credentials, whether it is this machine, whether it would send its credentials in clear text, and token_goes: a token refused where it would go so
│   │   ├── error.rs            ClientError: a token refused in clear text, unreachable, not QuantForge, incompatible, refused word for word, a session refused, damaged
│   │   ├── result.rs           RemoteResult: a succeeded job's metrics, and its trades checked against the listed hash, then read
│   │   ├── result/             its unit tests, beside it
│   │   │   └── tests.rs        a result read only from the file it lists, a damaged one refused
│   │   ├── logs.rs             a job's log followed: the WebSocket stream, and the pages where it fails or breaks off
│   │   ├── logs/               its unit tests, beside it
│   │   │   └── tests.rs        a log read a page at a time to its end, and a stream that breaks off taken up by the pages
│   │   ├── history.rs          a market's bars asked for as a range, held to the market and the range asked, and a segment downloaded and held to the size listed
│   │   ├── history/            its unit tests, beside it
│   │   │   └── tests.rs        the query a range is asked with, an answer for another market or range refused, a segment of another size refused
│   │   ├── bars.rs             BarSession: a session of /stream opened by this build's hello, the server's pings answered, each bar, notice, refusal and close read in turn
│   │   ├── bars/               its unit tests, beside it
│   │   │   ├── tests.rs        a ping answered between bars, notices and refusals, a close, what a dropped read leaves for the next, a server that falls silent or breaks off
│   │   │   └── tests/          the tests of how a session opens
│   │   │       └── hello.rs    the hello and the welcome, a session refused or welcomed at a version never offered, a path that opens no WebSocket
│   │   ├── tests.rs            the client against servers of its own: what it sends, passes on, asks again and refuses; the servers its other tests are held to
│   │   └── tests/              the rest of them, beside it for the line budget
│   │       └── rates.rs        a server that answers 429: a read that waits out a rate, a limit no clock lifts raised at once, and a submission never sent twice
│   └── source/                 RemoteMarketDataSource: a server's bars behind the port the engines read market data through
│       ├── mod.rs              the connector: bars from the server, the rules and the clock from the exchange it is paired with, a client's failures in the kinds the engines wait out or end on
│       ├── history.rs          a window read from the history routes: each segment checked against its name and decoded, the tip, a stretch without bars read past
│       ├── stream.rs           RemoteBars: a market followed on a session from the newest bar handed on, what the session does not send read from the history, the order of its bars held
│       ├── tests.rs            what the tests share: the market and its bars, exact comparison, the frames and answers of servers played by hand, a stand-in for an exchange's own market data
│       └── tests/              the tests, by what they hold the source to
│           ├── served.rs       a server of this crate in process over a SQLite store, written as an ingester writes it, stopped and started again at its address
│           ├── history.rs      a window exactly as the server stores it, paging, a stretch without bars, and what a source serves by itself and paired
│           ├── stream.rs       a stream resumed after the pages, a replay's notice and a bar never sent filled from the history, a session that fell behind, a server that stops
│           ├── hostile.rs      a session played by hand: bars out of order or of another market refused, a shortfall filled, an overlap passed over, a ping answered while the history is read
│           ├── damaged.rs      a range answered by hand: a segment read once, and a bar or a segment that is not what was asked for refused
│           ├── access.rs       a server that takes a token, and one whose policy keeps a market: a client refused as it connects, let in on the pages and the stream, and refused the market on both
│           └── engines.rs      a sync that catches up days of bars and tails, one whose server went away, one ended by a broken order, and a live run on a paired source
└── server/                     the HTTP server other instances connect to
    ├── mod.rs                  serve: the routes, each behind the access policy but a probe and the stream's upgrade, every request counted, and the shutdown that finishes requests in progress
    ├── access.rs               who may ask: the policy asked for every request and wherever one names a market, the token a request carries, and the refusal of a caller it does not let in
    ├── store.rs                ServerStore: the store the routes and the queue share, and the turns at it
    ├── history.rs              History: the markets and candles routes, and the turns the history requests take at their rate
    ├── selection.rs            a candles query or a job's data read into a market and a range, every value canonical
    ├── segment.rs              the segment route: stored bytes, cached for a year, checked before they go
    ├── results.rs              a job's result as its three files, and as the store keeps and returns them
    ├── signal.rs               a delivery's body as the model's signal with its canonical payload, and a refusal as its receipt
    ├── webhook/                the webhook route, on a listener of its own behind the TLS edge
    │   ├── mod.rs              serve_webhooks: POST /hooks/{token}, the limits a delivery is held to, its record before its answer, and the receipt
    │   ├── counts.rs           DeliveryCounts: every delivery a listener answered, by what it came to
    │   ├── edge.rs             EdgeRule: the header an edge forwards a verified certificate's subject in, once, and what the subject must hold
    │   ├── subject.rs          a certificate's subject read strictly as a distinguished name, every escape undone
    │   ├── tests.rs            the route over an inbox a test scripts: the inbox, and what is refused before it is asked
    │   └── tests/              the rest of its unit tests, beside it for the line budget
    │       ├── answers.rs      each answer's receipt, a delivery that could not be recorded, a record not known by its deadline, and more deliveries at once than the store takes
    │       └── logs.rs         the lines logged of a delivery, none with its address, its token or its body
    ├── jobs/                   Jobs: the backtest job routes and the queue behind them
    │   ├── mod.rs              the queue's state, its start after a restart, and its stop
    │   ├── routes.rs           the runtime, upload, submission, status, list and cancel routes
    │   ├── submission.rs       what an upload and a submission must pass before anything is stored
    │   ├── queue.rs            the dispatcher, a job's run on its worker as one span that names its job_id, its log and its end written, and the job counted as it ends, by the state the store holds it in where its end was written already
    │   ├── inputs.rs           a job's input read as it starts, and its provenance recorded before it runs
    │   ├── bars.rs             a job's bars: from the segments that hold them, the rest packed into segments of its own
    │   ├── provenance.rs       the provenance route, and the ledger a rerun reads, checked against its identity
    │   ├── rerun.rs            the rerun route: a succeeded job run again from its provenance alone
    │   ├── compare.rs          a rerun's result against its job's: by hash, then value by value to the first difference
    │   ├── status.rs           a job's record as the protocol shows it
    │   ├── results.rs          the result routes: a succeeded job's metrics and files, each checked before it goes
    │   ├── follow.rs           the log route: a page of a job's log, or the WebSocket stream that follows it to its end
    │   ├── follow/             its unit tests, beside it for the line budget
    │   │   └── tests.rs        a stream that pings its client while it has nothing to send
    │   ├── log.rs              JobLog and LogLimits: a job's log while it runs, never more of it than its limits
    │   ├── log/                its unit tests, beside it for the line budget
    │   │   └── tests.rs        numbering and cursors, what a log drops and how it says so, its end and its stored form
    │   ├── counts.rs           JobCounts: the jobs that ended since the server started, each under the state it ended in, how long each ran and waited, and what the metrics read of the jobs as they stand
    │   └── worker.rs           JobWorker: what runs a job, its cancel, and the worker with no runtime
    ├── live/                   LiveBars: the stream route, its sessions, and the bars handed to them
    │   ├── mod.rs              LiveBars and LiveLimits, the server's sessions as a Publisher and what they are promised, the route, and the stop that closes every session
    │   ├── hub.rs              who follows which market, a bar's frame written once and put on each follower's queue, and what a full queue lost
    │   ├── hub/                its unit tests, beside it for the line budget
    │   │   └── tests.rs        the same bytes for every follower, a market's bars each once and in order, a full queue, and followers let go
    │   ├── latency.rs          PublishLatency: how long each bar handed on took, from its arrival and from its commit, counted in buckets
    │   ├── counts.rs           SessionCounts: the sessions that opened and ended since the server started, by why each ended
    │   ├── subscription.rs     a subscribe read into its market, the stored bars a resume replays, and each bar's turn: sent once, or named in a notice
    │   ├── subscription/       its unit tests, beside it for the line budget
    │   │   └── tests.rs        a subscription's turns and notices, the grid a resume point is read on, and what a replay reads of a store
    │   ├── session.rs          one session: its client's frames answered, a replay sent a bar at a time, its bars from the queue, its pings, and one span from its welcome to its end that names its session_id
    │   └── session/            how a session opens, and how it ends
    │       ├── hello.rs        the first frame read as a hello of any version, the version agreed, the policy asked of its token, and the welcome, or the refusal that ends it
    │       ├── subscribe.rs    a subscribe answered: the policy asked of its market, the session's limits, the market followed and its stored bars taken up to replay
    │       └── ending.rs       a session's last words and the close that says why, and what one that fell behind is told it lost
    ├── workers/                the processes that run jobs, one per job, and what each may reach
    │   ├── mod.rs              the boundary, what each operating system enforces of it, and the packages a Python bundle may import
    │   ├── pool.rs             WorkerPool: workers started ahead of jobs, each killed after its one job
    │   ├── pool/               what the pool does with a job
    │   │   └── run.rs          a job's run on one of the workers, one span that names its job_id and its worker's process; and the pool as what runs a server's jobs, with how many workers are idle, starting and busy
    │   ├── config.rs           what a pool starts with, and what a job's run on it answers
    │   ├── profile.rs          WorkerProfile: a worker started as a process or in a container, the command that starts it, and what holds it then
    │   ├── container.rs        ContainerProfile: what a container engine is asked for each worker, no network, a read-only root and the job's limits; a container killed by its name, and its status read back as a signal
    │   ├── container/          its unit tests, beside it for the line budget
    │   │   └── tests.rs        the engine's arguments for a worker, what is refused before an engine is asked, and a status past 128 read as the signal
    │   ├── job.rs              one job's run: its bundle in scratch, its frames sent, its limits watched, what it says logged, and nothing its worker says trusted
    │   ├── job/                its unit tests, beside it for the line budget
    │   │   ├── tests.rs        a backtest's rows and a job's lines as they are taken, a failure's words cut short, and a frame no worker sends, or none of its kind
    │   │   └── tests/          the rest of them, beside it for the line budget
    │   │       └── limits.rs   a job stopped at its CPU time, its memory or its wall clock names the limit where the server set one, and a worker names none
    │   ├── process.rs          a worker's process: started bare, killed with its group, why it stopped
    │   ├── process/            its unit tests, beside it for the line budget
    │   │   └── tests.rs        how a worker's stop is read, and frames read only a few ahead of the server
    │   ├── frames.rs           what a server and its workers say: length-prefixed JSON frames, a job's and a session's
    │   ├── frames/             its unit tests, beside it for the line budget
    │   │   └── tests.rs        a frame as bytes, read back as written or refused, and the JSON of what a worker says
    │   ├── scratch.rs          the scratch directories: owner-only, removed with their worker, a bundle written into one through no link
    │   ├── child.rs            the worker's side: setup, its runtime readied, its limits and sandbox, the job and its end, or a session's callbacks as they come
    │   ├── runtime.rs          WorkerRuntime: what a worker runs its job in, or its session, readied before the sandbox, and each as the worker holds it; the runtime quantforge_py compiles runs Python bundles
    │   ├── session.rs          StrategyWorker: one worker started for one strategy, with no limit, and the session opened on it; a session's lines
    │   ├── session/            the session as an engine drives it
    │   │   └── callbacks.rs    StrategySession: an engine's Strategy whose every callback is asked of the worker and waited for, and each way a session ends
    │   ├── report.rs           Reporter: a job's lines and progress, said as frames while it runs
    │   ├── backtest.rs         the engine's run over a job's candles in the worker, its progress, and its result as rows
    │   ├── synthetic.rs        the tests' workloads, which run into each limit in place of a strategy
    │   ├── synthetic/          the workloads with a file of their own
    │   │   ├── session.rs      the strategies the tests open a session with: what one decides, and where it stops answering
    │   │   ├── given.rs        a digest of the candles a job was given, and the workload that expects one
    │   │   ├── around.rs       what a worker finds around itself as it starts: the interfaces it has up, its root, its user, its capabilities and the limits it was started under
    │   │   ├── hostile.rs      the workloads that try what a job that means harm would: a way out of the scratch directory, and the processes around it
    │   │   └── talk.rs         the workload that writes to its log as much and as fast as it is asked
    │   └── isolation/          the limits and sandbox a worker puts on itself as it starts
    │       ├── mod.rs          Posture and Guard: what held, and why not; whether a sandbox exists, known before a worker starts; the server closed to workers
    │       ├── unix.rs         rlimits: CPU time and address space, and no core dumps
    │       └── linux.rs        Landlock for files; seccomp for sockets, processes of a job's own, signals and limits for any other, and process groups; not dumpable; and the kernel asked whether it has Landlock, with nothing restricted
    ├── rate.rs                 Rate: how many requests of one kind pass in a minute, a minute's worth at once, and one too many refused with the seconds to wait
    ├── refusal.rs              every failed answer as an error envelope, the limit a request ran into, and what a storage failure may say
    ├── spans.rs                the spans that name a job, its worker and a session on every line logged in them, opened at the level of an error under one target, which the command keeps on under any log filter
    ├── metrics/                Metrics: what a server counts, and the listener of its own that a scrape reads it on
    │   ├── mod.rs              the metrics and what each counts, the text of a scrape's answer, and serve_metrics: GET /metrics and nothing else, to whoever reaches it
    │   ├── histogram.rs        times counted in buckets without a lock, read as a Prometheus histogram writes them
    │   ├── requests.rs         every request counted once it is answered: by the route the server declares, its method and its status, with its bytes and its time
    │   └── text.rs             Prometheus' text format: a family's help and type, its samples, a histogram's buckets, every number written from an integer
    └── tests/                  the routes in process, over a real SQLite store
        ├── mod.rs              the fixtures, health, version, unknown paths and methods
        ├── shutdown.rs         the shutdown that finishes a request in progress
        ├── access.rs           a server with a token refusing every request without it, a probe answered to anyone, a policy's refusal in its words, and the policies the tests hand a server
        ├── access/             a policy handed to a server whose routes know nothing of it
        │   ├── markets.rs      one symbol kept from its callers: its range, its job and its rerun refused and every other answered; and what a policy is asked, in order
        │   └── segments.rs     a range refused where a segment of its answer holds bars its caller may not read, the range a policy is asked for, and a segment answered to a token kept by its sender alone
        ├── faulty.rs           a store that fails, stalls, runs out of time or holds a log or a call back on demand
        ├── faulty/             the job store of that store
        │   └── jobs.rs         reads, claims and cancels held back, reads out of time, a log held back or lost, and writes that lapse
        ├── history.rs          ranges read back exactly, empty answers, queries without category
        ├── markets.rs          every stored market, in order, with its span
        ├── metrics.rs          a scrape's answer as Prometheus reads it, requests counted by route, method and status with their bytes, a listener that answers a scrape alone, a store that is down, and docs/server-operations.md held to what a scrape declares
        ├── metrics/            the jobs a server counts
        │   └── jobs.rs         each job counted once under the state it ended in, with its run and its wait, a cancel never counted twice, the jobs a start fails, and a pool's workers
        ├── queries.rs          the queries refused before the store is asked anything
        ├── queue.rs            a job that waits out a busy store as it starts, and a log stored before its end is said
        ├── times.rs            a claim held up while its job is submitted, and a cancel while its job is claimed: the times stay in order
        ├── outages.rs          a job that waits out its store however long, writes asked again after a lost answer, and a stop that gives up at once
        ├── backtesting.rs      three days of candles, two packed, and a worker that backtests what it is handed
        ├── provenance.rs       a job's bars from its segments and those packed for it, and the provenance route
        ├── reruns.rs           a rerun verified after corrections, three that diverge, one that fails, one stopped unasked, one waiting for a slot, and a stop
        ├── rerun_refusals.rs   reruns refused: a segment or bundle not held as recorded, a runtime, a span, no result
        ├── rerun_hangups.rs    a rerun whose client hangs up, its slot held while the store still reads for it
        ├── results.rs          a result the store holds damaged, lost or unlisted, never sent
        ├── logs.rs             the log route's refusals, a stored log that reads as none, and a client that talks
        ├── live.rs             the stream's server, and a client's end of a session
        ├── live/               what a session is sent, and what it is told
        │   ├── hello.rs        a hello welcomed at the version both sides speak, or refused and closed with the code that says why; the route asked as no WebSocket
        │   ├── access.rs       a hello refused without the server's token or with one a policy refuses, a subscribe a policy refuses and the session going on, and what a policy is asked of a session
        │   ├── bars.rs         two sessions sent the same bars in order, a resume taken up by the bars that close, and a notice of every bar that does not go
        │   ├── counted.rs      the sessions counted while they are open, with the markets they follow and the bars handed on, and each that ended under why it did
        │   ├── publishing.rs   a sync's bars sent to a session once stored, none of a write the store did not take, and the time each took counted
        │   ├── sessions.rs     a subscribe refused, by the server's word or its store's, a frame refused or passed over, and the session going on
        │   └── endings.rs      a silent client pinged and closed as idle, one that falls behind told what it lost, a client's own close answered, and a server that stops
        ├── segments.rs         stored bytes, 304s, unknown hashes, and damaged copies never sent
        ├── store.rs            storage failures named to no client, and the turns at the store
        ├── jobs.rs             uploads stored once, and every upload refused before it is stored
        ├── hostile.rs          uploads made to leave a bundle or sent packed, refused and never stored, and paths that climb, which name no file
        ├── submissions.rs      submissions queued or refused, and statuses, the list and cancels
        ├── limits.rs           each limit exceeded and its refusal read whole: a span, a full queue, and one submission and one history request too many
        └── limits/             whose requests take a turn at a rate
            └── turns.rs        a caller the policy keeps out takes none, and a request it lets in and refuses for its market has taken its turn
```

After `cli/` come the nine library modules: `protocol` first, which stands
apart and uses no other module, then the six layers innermost first, as in
the `src/lib.rs` docs, then `automation` and `server`. `model` uses no other
module, `ports` uses `model`, `exchange` and `storage` use `model` and
`ports`, `sdk` uses `model`, and `engine` uses `model`, `ports`, and `sdk`.
`automation` uses `model` and `ports`, as an engine does, and no strategy:
its policy service keeps each automation profile's defaults, per-asset
settings and capital through the `PolicyStore` port, revision by revision,
checks them against a venue's own instrument list, and hands an entry the
policy it is admitted under ([automation-policy.md](automation-policy.md)).
What that entry may buy or sell is `model::futures`' to say, a pure function
of the policy, the venue's rules and an account snapshot, with no store and
no clock of its own ([risk-sizing.md](risk-sizing.md)).
Its signal service resolves an alert's signal for the profile its webhook
URL selected: whose it is, how old, what its ticker names, and, for an
entry, that policy ([signal-payload.md](signal-payload.md)). The alert's
wire form is `protocol::signal`, which `server` alone reads and turns into
the model's signal.
Its ledger records what an executor does through the `ExecutionStore`
port: a delivery with what became of it, an order before it is sent, the
venue's evidence, and an unknown outcome asked of the venue before anything
is sent again. Every step is one unit of `model::execution`, which both
backends decide by the same code in `storage::execution`: a backend reads
the rows a unit names, and writes what the shared decision hands back
([execution-store.md](execution-store.md)).
`server` uses
`protocol`, `model`, the `ports` it reads and writes the store through, the
segment codec of `storage::segments` to check what it sends, and, in a
worker, the backtest `engine` and the `sdk` strategy it runs, whose result
it writes as the protocol's result files; `serve run`
opens the store, binds the address, and hands it both, with the pool of
worker processes that run jobs, each a process of this binary, or of the
Python interpreter `--job-python` names, that sees
nothing of the store, one per job ([worker-isolation.md](worker-isolation.md)).
`backtest --strategy --python` starts one such worker for a run of its own,
with the command in the server's place: it reads the candles from the store
the settings select, hands them to the worker with the bundle's files, and
reads the report from the result files the run produced; the binary links
no Python ([python-worker.md](python-worker.md#a-run-by-the-command-line)).
`trade run --strategy --python` starts one for the bot's strategy alone, in
dry-run or in live mode: the live engine stays in the command, with the
store, the exchange and a live run's credentials, and asks the worker one
callback at a time, each bar's state out and the strategy's decision back,
through `server::StrategySession`, which is the engine's `Strategy` like
any other
([python-worker.md](python-worker.md#a-trade-run-by-the-command-line)).
Beside the loop of a live run, `engine::live::follow` follows the account:
by the stream `AccountConnector::stream_user_data` opens, where the
exchange's capabilities have one, and by the run's own requests while that
is down. The reports of the order the loop has on its way go to the loop,
and the rest to the order journal and the account log; the follower itself
sends nothing
([configuration.md](configuration.md#following-a-live-runs-account)).
Before the strategy of a live run is asked anything, and again once the
stream is back after the loop went on without it, `engine::live::reconcile`
compares the run's journal with what the exchange holds. It knows both by
their ports alone, sends and cancels nothing, and either mends the journal
or ends the run with what an operator can do
([reconciliation.md](reconciliation.md)).
What a job writes while it runs reaches the server as frames from its
worker, is kept in a log bounded per job, followed by clients over a
WebSocket or a page at a time, and stored with the job at its end. A
session of `/stream` follows markets' bars as they close: `server::LiveBars`
hands each bar it is given, once the store has it, to the sessions that
follow its market, the bar's frame written once and no more than a bounded
queue of them kept for a session, and a session that falls behind is
closed, never buffered for. It is given them through `ports::Publisher`,
the seam between whoever stores a bar and whoever is told of it: the data
sync engine hands a bar on only once the write that stores it has answered,
so no session is sent a bar the history routes cannot serve, and `serve run
--ingest` runs one such sync for each market it names, on a thread of its
own, through whatever fails. A broker's adapter is another publisher,
written against the same trait. Who a server answers is a port as well,
`ports::AccessPolicy`: the server asks it for every request, and again with
the market and the range wherever a request names them, and no route names
a policy, so `serve run` hands it one that lets everyone in or one that
takes a token, and a layer that sells each token its own markets hands it
another ([server-access.md](server-access.md)). What a server does it
counts into `server::Metrics`, its requests, its jobs, its workers and its
sessions, and `serve run --metrics-listen` answers a scrape of them on a
listener of its own, which no client of the server reaches; and every line
it logs of a job or a session names it, as `job_id` or `session_id`, by the
span the line was logged in
([server-operations.md](server-operations.md)). The engines reach the exchange
and storage adapters only through the `ports` traits; the binary chooses
which adapters to pass in, building the connectors of the exchange that
`--exchange` names through `exchange::connect`, and opening the store that
`--storage` selects through `storage::factory`; `tests/storage/boundary.rs`
fails if a store is opened any other way. `engine::transfer` copies one
store into another through the transfer ports, and
[storage-migration.md](storage-migration.md) is how an operator uses it. Nothing outside
`src/exchange/` names a concrete exchange adapter, nothing outside the
Binance adapter hardcodes Binance beyond the registry's entries and the
`Venue` that names it with its product lines in `ExchangeId`, no venue's
own position field leaves its adapter, and `tests/exchange_boundary.rs`
fails if anything does. The futures contract of ADR 0002 is types in
`model::futures` and ports in `ports::futures`;
[shared-model.md](shared-model.md) says what it changes for Spot, the Python
bindings and the wire. A futures line is reached through
`exchange::FuturesGateway`: one venue in one
environment, never a URL, with both its lines drawing on one count of what
the venue lets this process send. `data sync --category` reads a line's
candles through it, the first command to use it: a contract is looked up
in the line's own listing first, since a venue's hosts need not tell its
lines apart ([futures-venues.md](futures-venues.md#candles)). It says whose account an API key opens,
from which `automation::PolicyService` creates a profile, and opens a kept
profile's route once its credentials are proved to open that account
([automation-policy.md](automation-policy.md#the-way-to-an-account)).
Binance's adapter serves both lines over the transport its Spot line uses,
and implements the ports that read: the account's identity, the instruments
and their prices, the account's state, and its leverage, the one setting
QuantForge changes ([futures-venues.md](futures-venues.md#what-a-line-reads)).
It implements those that send an order and read it back as well: a market
entry, a reduce-only close held to what the account still holds, an order's
cancel, and an order, the open orders and the account's trades read back
([futures-venues.md](futures-venues.md#what-a-line-sends)). A route carries
them, each order held to the route's own profile, and the gateway itself the
instruments, which need no credentials. A position's stop is held through
the algo order API alone: placed, read back, replaced through a bridge, and
cancelled only where that takes no protection from what is still held
([futures-venues.md](futures-venues.md#a-positions-stop)). It follows an
account's own events by its listen key, kept and opened again within
bounds, and reads its income records, the ledger a cycle's PnL is derived
from ([futures-venues.md](futures-venues.md#an-accounts-stream-and-its-ledger)).
`automation::ExecutionLedger` reads a position back through those ports
into the execution store, and `automation::Readiness` says whether its
entries may go. `automation::Monitor` runs them for one profile's account:
it hears the stream, reads back what each event asks for and the whole
account on a timer, shows what it read and tells the outbox what it found,
through the ports of that profile's own route and with none that sends
([futures-monitor.md](futures-monitor.md)). What a
connector must do for the engines is written down once, as the checks in
`exchange::conformance`; every registered Spot line passes them, and
[exchange-feature-matrix.md](exchange-feature-matrix.md) shows the results
beside each exchange's capabilities. `tests/protocol_boundary.rs`
compiles `protocol` on its own and scans its sources, so it fails if
`protocol` uses anything else in the crate, or a dependency beyond `serde`,
`serde_json`, `rust_decimal`, `sha2`, `thiserror`, and `toml`: the module is
meant to become a crate of its own. The strategy bundle format it carries
is written down in [bundle-spec.md](bundle-spec.md), and the files a job's
result is in [result-spec.md](result-spec.md). The candle segments
`storage` packs, and a server will serve, are written down in
[segment-spec.md](segment-spec.md). Decisions that shape more than one
change, such as how the storage ports reach PostgreSQL, are recorded in
[adr/](adr/README.md). `net::client` is the other side of the server's
routes: it uses `protocol` and nothing else of the crate, agrees on a
protocol version before it asks anything, and checks every result file it
downloads against the hash the server listed before it reads it.
`net::source` puts a server's bars behind `MarketDataConnector`, so that
the engines read another instance's bars as they read an exchange's, and
store them in their own store: it asks through the client, opens each
segment with `storage::segments`, the code that packed it, and hands on the
model's candles. A sync that follows a market by its stream catches up over
the server's history routes and then tails a session of `/stream`, and the
source reads from the history whatever a session says it does not send.
`data sync --data-source` and `trade run --data-source` build one
(`src/cli/data_source.rs`): a sync's is the source alone, and a run's is
paired with the exchange's own market data, which is asked for the market's
rules. A run polls the server's history, and its engine is told to wait its
bars out (`LiveTradeEngine::waiting_out_bars`), so that a server started
again under it costs the run nothing but the wait.
`backtest --remote` builds its bundle with `protocol::bundle`, the code a
server checks an upload with, and prints the report a local run prints; a
Python strategy run on this machine is the same bundle, built by the same
code.

## Tests

- `tests/cli.rs`: black-box CLI tests of argument validation, error text,
  and exit codes
- `tests/e2e/`: end-to-end tiers — `offline.rs` against a mock Binance
  server, `testnet.rs` against Binance Spot testnet, `precedence.rs` for
  flag, environment, and default precedence, `storage.rs` for selecting
  the storage backend that way, `backends.rs` for every command that reads
  or writes the store, on SQLite and, with `QUANTFORGE_TEST_POSTGRES_URL`, on
  PostgreSQL, `serve.rs` for `serve run` as
  a running process — its routes, and how it stops on a signal —
  `history.rs` and `jobs.rs` for its history and job routes on each
  backend, `access.rs` for a server given a token, which every surface
  then asks for, a `--remote` command told where to give it, and the
  warning of a server that listens beyond this machine without one,
  `metrics.rs` for `serve run --metrics-listen`, a scrape answered on a
  listener of its own, and one job followed through the server's log by its
  `job_id`, from the client that submitted it to the worker that ran it,
  `live.rs` for a session of its stream that resumes from the
  store on each backend, `ingest.rs` for `serve run --ingest` on each
  backend, a session held to the store as each bar reaches it: a server
  killed between the exchange's answer and its store's commit, the one
  started after it, and a store that takes no write for a while,
  `data_source.rs` for `trade run --data-source` and `data sync
  --data-source` against such a server, in every pairing of the two
  backends: a dry run held to the journal of the same run on the exchange's
  own bars, a bot that goes on through its server's restart and its own,
  and a live run whose orders stay with the exchange,
  `remote.rs` for `backtest --remote` against a server hosted in
  the test, its report held to the local one and to the goldens, `local.rs`
  for a Python strategy's run on this machine up to its worker's start,
  the interpreter named, the flags checked and the candles read on each
  backend, `python_run.rs` for `trade run` up to its worker's
  start, in dry-run and in live mode, with the gates of a live run and no
  run recorded for a worker that does not start, `stand_in.rs` and
  `stand_in/` for the interpreter and the strategy of every run these
  tests take past that start (below), `interrupts.rs` for
  `trade run`, `data sync`, `monitor watch` and `trade close` stopped by
  Ctrl-C or SIGTERM outside a sleep, on Unix,
  `streams.rs` for `data sync --transport ws` against an exchange of the
  test's own that pushes its candles: a lost network, the daily cut and a
  shutdown taken in turn, and every row held to a REST sync of the window,
  `account_stream.rs` for a live run on the account stream of the mock's
  WebSocket API, on each backend: its fills logged as they are pushed, or
  read back after a cut, a subscription refused, and no log level that
  shows a credential, `reconciliation.rs` for a live run compared with its
  exchange, on each backend: killed as its entry fills and started again,
  halted over an order nobody journaled, closed while it goes on, and what
  `monitor status` says of where the two stand,
  `migrate.rs` for `data migrate` against its acceptance criteria, and
  `snapshot.rs` and `layout.rs` for the CLI surface and this document
- `tests/e2e/stand_in/`: what stands in for a Python interpreter, which the
  crate's tests do not have. `worker.rs` is a program the binary starts as
  it starts an environment's interpreter: the library's own worker, with
  its frames and its sandbox, which drives the strategy the tests share,
  `src/sdk/double.rs`, in the place of the bundle's class. `on_bars.py` is
  the file those commands name in `--strategy`, the same strategy in
  Python, which a real interpreter runs in the Python package's suite.
  Cargo knows the program as the example `stand-in-worker`: a `cargo test`
  builds it beside the tests, one test target alone needs
  `cargo build --example stand-in-worker` first, and no install has it
- `tests/snapshots/`: the committed `--help` output of every command, to
  which `docs/cli.json` is held too, plus `version.txt` for `--version`
- `tests/backtest_engine.rs`, `tests/candle_validation.rs`,
  `tests/candle_batch.rs`, `tests/decimal_float.rs`,
  `tests/live_engine.rs`, and `tests/backtest_jobs/`: library
  integration tests; the live engine's dry runs and resume checks, a
  strategy of a test's own handed to it, one that answers from a worker
  held to the journal of the same strategy run in process, in dry-run and
  trading live at a venue of the test's own, one that fails with a
  position open, whose run holds it and sends nothing more, a resumed run
  that hands its strategy each bar that closed meanwhile once, a run its
  `Interrupts` stop at each of its checks and in a wait for its store, a
  stop the store does not record, which fails the run, and
  the job queue's lifecycle with a scripted worker, a job's log followed,
  replayed and flooded among it (`logs.rs`), run on SQLite and, with
  `QUANTFORGE_TEST_POSTGRES_URL`, on PostgreSQL
- `tests/live_stream/`: a live run that follows its account by its
  exchange's stream, at an exchange in memory and on a paused clock, with
  its journal on SQLite and, with `QUANTFORGE_TEST_POSTGRES_URL`, on
  PostgreSQL: an order settled by its report before its request is
  answered, fills logged as they come and after the position, a stream
  killed part-way, refused, silent or ended, with what it missed polled for
  and read back once each, and a store that does not take a row; and in
  `drift.rs` the same run compared with that exchange, resumed from what a
  kill leaves at each step of an order and after orders were filled,
  cancelled, placed and sold by hand, each difference held to its row of
  [reconciliation.md](reconciliation.md#what-comes-of-a-difference), with an
  order held back until a comparison that is due was made (`drift/gate.rs`)
- `tests/strategy_cases.rs`: the strategy boundary's shared cases, runs of
  a scripted strategy, and one of a strategy that follows a rule over
  generated candles, written to `tests/fixtures/strategy_cases.json` as
  the engine makes them: every callback in order, with the state it was
  handed, and the result. The Python package's tests hold a strategy
  written in Python to the same file
- `tests/golden/`: the goldens of [golden-parity.md](golden-parity.md),
  one frozen day of candles and what an SMA cross made of them, in
  `tests/fixtures/golden/`: the generator that made the candles, the
  engine's replay of the recorded decisions, which needs no strategy, the
  hash the results are pinned by, and the page held to the files. The
  Python package's tests hold a strategy written in Python to the same
  files
- `tests/workers/`: the job workers of
  [worker-isolation.md](worker-isolation.md), this build's binary started as
  `quantforge worker` and running the synthetic workloads: each limit run
  into and named, crashes, kills and cancels, scratch directories, the
  network and the environment a worker gets, recycling, what a job that
  means harm tries and is refused, a backtest run in a worker and the
  result files its rows become, a job of a command's own, run without
  limits as its pool's last, a strategy session, one worker asked one
  callback at a time, with what it is handed and each way it ends
  (`session.rs`), what a job writes to its log and a job
  that floods it, jobs through the queue on each backend, one job and one
  session followed through what the server logs, by `job_id` and by
  `session_id` (`correlation.rs`), and the
  [threat model](security/remote-execution.md) held to the tests it names;
  and all of it once more with each worker in a container, where the run is
  told to test the container profile, with the containers themselves held
  to what the profile says (`container.rs`)
- `tests/results/`: a job's result files against
  [result-spec.md](result-spec.md): the shared cases of
  `tests/fixtures/result_cases.json`, the spec held to the code, and an
  engine's result read back from its files digit for digit
- `tests/storage/`: the storage contract of
  [storage-schema.md](storage-schema.md) and
  [storage-conformance.md](storage-conformance.md) — the shared
  conformance suite, its scenarios read from
  `tests/fixtures/storage_conformance_cases.json`, run on the SQLite store
  and through `AnyStore`; the schema chain from every earlier schema in
  `tests/fixtures/sqlite/`; every group on PostgreSQL, an isolated database
  per fixture, then again through `AnyStore`, and the journal,
  store-record, candle and policy groups once more under a linguistic
  collation; the execution store's group, its scenarios, records and races
  read from `tests/fixtures/execution_cases.json`; the schema
  `init` creates, its refusals, exact round trips, the candle store's writes
  raced against a refresh's write-back, writers appending to one run at
  once, and the query plans of
  [postgres-query-plans.md](postgres-query-plans.md) (`postgres/`);
  acknowledged writes outliving a killed writer and, on demand, a crashed
  server (`crash.rs`); the documents held to the code; the factory as the
  only way to a store (`boundary.rs`); the reader a host opens to read
  candles and nothing else, on each backend: what it reads of a store a
  command wrote, and the store it refuses and leaves as it was
  (`reader.rs`); a store copied from a read-only
  SQLite snapshot into PostgreSQL and verified, held to the checksums of
  `tests/fixtures/storage_transfer_cases.json`, with the execution store's
  records read back from the copy and none of the source's authority in it
  (`transfer/`); and, on
  demand, a 100,000-candle batch
  on each backend (`measure.rs`), and a bar's way from its ingester
  through each backend's commit to a server's sessions, timed
  (`latency.rs`)
- `tests/exchange_boundary.rs`: keeps every module outside `src/exchange/`
  from naming a concrete exchange adapter, the code and `--help` outside
  the Binance adapter from hardcoding Binance, and each venue's own
  position fields inside its adapter
- `tests/futures_contract.rs`: the futures contract end to end against a
  hand-written fake venue: every port implemented outside the crate, and
  intents and positions that move only on the venue's evidence
- `tests/futures_data/`: a futures line's candles from a venue played on
  this machine into a store, against
  [futures-venues.md](futures-venues.md#candles): the sync cases of
  `tests/fixtures/binance_futures_market_data_cases.json`, pages and
  streams on both lines, through the gateway and data sync on SQLite and,
  with `QUANTFORGE_TEST_POSTGRES_URL`, on PostgreSQL, each store held to
  the candles, the gaps and the packed windows the model wrote and the two
  to each other down to a segment's name; `data sync` and `data
  validate` with `--category`, from what refuses a futures line before any
  request to the rows a sync leaves; and `serve run --ingest` with
  `--ingest-category`, a line's bars stored under its own key and sent to
  a session by its category
- `tests/policy/`: an automation profile's policy against
  [automation-policy.md](automation-policy.md): the shared cases of
  `tests/fixtures/policy_cases.json` on all four futures product lines,
  through the model and through the policy service on SQLite and, with
  `QUANTFORGE_TEST_POSTGRES_URL`, on PostgreSQL, each store opened again
  part-way; changes racing from one revision; the snapshot an admitted
  entry keeps through later edits and a restart; a profile created on the
  word of a venue played on this machine, and the route it opens to its own
  account alone, on each backend; its policy held to the listing Binance's
  own adapter reads, and its account to the modes it may arm in; an entry
  sized from what Binance's adapter reads and sent in its line's own unit;
  and the document held to the code
- `tests/sizing/`: risk sizing against [risk-sizing.md](risk-sizing.md): the
  shared cases of `tests/fixtures/sizing_cases.json`, every venue, family
  and side, on the model and under a policy read back from SQLite and, with
  `QUANTFORGE_TEST_POSTGRES_URL`, from PostgreSQL; an admitted entry sized
  from its snapshot after its profile's policy has changed; each refusal's
  and fault's words; the rules' promises over generated entries; and the
  document held to the code
- `tests/signals/`: the TradingView alert payload against
  [signal-payload.md](signal-payload.md): the shared cases of
  `tests/fixtures/signal_cases.json`, valid and invalid payloads for both
  venues, families and sides, read by the protocol to the same ID, canonical
  payload, hash and problems; the alert templates rendered; every signal
  resolved on the model and through the signal service on SQLite and, with
  `QUANTFORGE_TEST_POSTGRES_URL`, on PostgreSQL; exits against entries,
  deliveries sent again and in conflict, the receipts; and the document and
  [`signal-schema.json`](signal-schema.json) held to the code
- `tests/webhook/`: webhook admission against
  [webhook-admission.md](webhook-admission.md): the route over the inbox
  service and a store, run as the controlled receiver on SQLite and, with
  `QUANTFORGE_TEST_POSTGRES_URL`, on PostgreSQL: the alert templates as
  TradingView renders them, the fixture's delivery cases, one alert to two
  profiles and one at another profile's address, a stale entry and a late
  resend; a signal judged right after its answer, a venue that is down, and
  a restart; a store that cannot be reached, a commit whose answer is lost,
  a writer that holds SQLite's lock, and a store that cannot keep a commit;
  with `QUANTFORGE_TEST_HAPROXY`, the reference edge of
  `deploy/edge/haproxy.cfg` in front of it, with look-alike certificates;
  and the document and that configuration held to the code
- `tests/execution/`: the execution store against
  [execution-store.md](execution-store.md), through the ledger service on
  SQLite and, with `QUANTFORGE_TEST_POSTGRES_URL`, on PostgreSQL, against a
  venue that only answers queries: deliveries recorded once, sent again and
  in conflict; what the store's records refuse an entry and decide for an
  exit; an order recorded with its reservation before it is sent and
  settled by evidence; a restart that asks the venue and sends nothing; two
  workers and a lease that was taken; the same alert on two venues; a
  writer that dies right after each step of a signal's life, and one killed
  at no step in particular, with what each left resumed; one position's life
  on Binance's futures, the scenarios of
  `tests/fixtures/binance_futures_order_cases.json`, sent through a
  profile's own route to a venue played on this machine and carried through
  the ledger on both backends; and the document held to the code, the order
  of a unit's checks among it
- `tests/futures_gate/`: the futures conformance gate of
  [futures-conformance.md](futures-conformance.md): the cells of the parity
  matrix whose evidence is its story's, on the linear and the inverse
  family, each held to the cases an independent model's plan names for it
  (`tests/fixtures/binance_futures_conformance_cases.json`): a line's reads
  through a profile's own route, entries sized, the three models' lives
  carried through the ledger by the harnesses of `tests/execution/`, on
  SQLite and, with `QUANTFORGE_TEST_POSTGRES_URL`, on PostgreSQL, the same
  lives' rows compared between the two stores, and one position's life on
  four contracts from the same economic inputs, the two inverse ones of
  different worth among them; a cell passed only where every case of it
  ran and passed, the controls that show the gate fail, the records a run
  may add to the evidence ledger, the page held to the plan, and, on
  demand, what Binance's futures demo says of each line
- `tests/parity/`: the parity matrix in `docs/parity/` — its rules, the cell
  and evidence ledgers, the dated universe list, the rendered `matrix.md`,
  and the code that implements its state machines and vocabularies
- `tests/protocol_boundary.rs`: compiles `src/protocol/` as the only module
  of a crate and scans its sources, so the wire format never comes to
  depend on the rest of QuantForge
- `tests/bundle/`: the strategy bundle spec — the shared cases of
  `tests/fixtures/bundle_cases.json`, bundles built from real directories,
  the messages a refused bundle shows, a canonical tar read by the system
  `tar`, [bundle-spec.md](bundle-spec.md) held to the code, and archives
  made to do harm or simply broken, thousands of mutations among them,
  each refused or read back as exactly its bytes
- `tests/segments/`: candle segments — the shared cases of
  `tests/fixtures/segment_cases.json` and every payload a reader refuses,
  [segment-spec.md](segment-spec.md) held to the code, and data sync
  storing settled candles only and packing the windows it closes
- `tests/conformance/`: the conformance suite against every registered
  exchange — replayed from the recorded or hand-written fixtures in
  `tests/conformance/fixtures/`, or live against a testnet when
  `CONFORMANCE_MODE` asks for it — plus the controls that prove each check
  can fail, the recorder, and the generated feature matrix
- `tests/fixtures/`: data shared with the Python bindings' tests: the
  decimal ↔ float64 conformance cases of
  [decimal-float-policy.md](decimal-float-policy.md), the strategy
  boundary's cases, the shared cases of the bundle, segment and result
  specs, the storage identity cases, the execution store's cases, the
  goldens under `golden/`, which are frozen, and the SQLite databases of
  every earlier schema under `sqlite/`
- unit tests sit at the bottom of the module they test, in
  `#[cfg(test)] mod tests`, or in a `tests.rs` beside it once they would
  push the file over its line budget (`src/cli/tests.rs`)

To add a command, follow the recipe in
[CONTRIBUTING.md](../CONTRIBUTING.md#adding-a-cli-command).
