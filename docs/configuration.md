# Configuration

Every QuantForge setting is a command-line flag. The ten global settings, the
sixteen settings of `serve run`, two of `backtest`, the token of a `--remote`
run and the Python interpreter of a local one, which `trade run` reads too,
the transport of `data sync`, and the data source of `data sync` and `trade
run` with its token also read a `QF_*` environment variable as a fallback;
every other per-command option is a flag only. A job's ID, the
one argument that is no flag, is not a setting and is not listed below.
QuantForge reads no other environment variable itself — the few its
dependencies honor are listed at the end.

## Precedence

For each global setting, the first source present wins:

1. the flag, before or after the subcommand — these two are the same:
   `quantforge --db a.sqlite data validate ...` and
   `quantforge data validate ... --db a.sqlite`;
2. its environment variable;
3. the default.

An exported variable is checked even when its flag is given: a value the
setting rejects, such as `QF_EXCHANGE=nosuch`, fails the command until it is
fixed or unset, whatever the flag says.

`serve run`'s settings, `--remote-token`, `--python`, `--transport`,
`--data-source` and `--data-source-token` follow the same order, with two
differences: their flags go after their command, and their variables are
read, and checked, only when the flag is absent, so `QF_LISTEN=nonsense` is
ignored beside `--listen 127.0.0.1:9600`.

A variable that is exported but empty is still set, so it never falls back to
the default:

- `QF_DB=` is a usage error (exit status 2, reported against `--db`);
- `QF_STORAGE=`, `QF_POSTGRES_POOL_SIZE=` and
  `QF_POSTGRES_CONNECT_TIMEOUT_SECS=` are usage errors (exit status 2,
  reported against their flags);
- `QF_POSTGRES_URL=` is a PostgreSQL setting that is set: with `--storage
  postgres` it fails as an unusable URL, and with no backend selected it is
  refused like any other PostgreSQL setting (see [Storage
  backends](#storage-backends));
- `QF_EXCHANGE=` is a usage error (exit status 2, reported against
  `--exchange`);
- `QF_BASE_URL=` fails with `failed to parse --base-url` before the database
  is created, so a missing testnet URL can never quietly become production;
- `QF_LOG=` is an empty filter, which turns log output off, warnings included;
- without its flag, `QF_LISTEN=` is a usage error (exit status 2, reported
  against `--listen`), and so are `QF_MAX_SPAN_BARS=`,
  `QF_JOB_CONCURRENCY=`, `QF_JOB_CPU_SECS=`, `QF_JOB_MEMORY_MIB=`,
  `QF_JOB_WALL_SECS=`, `QF_JOB_PYTHON=`, `QF_WORKER_PROFILE=`,
  `QF_WORKER_IMAGE=`, `QF_WORKER_ENGINE=`, `QF_WORKER_RUNTIME=`,
  `QF_MAX_QUEUED_JOBS=`, `QF_MAX_SUBMISSIONS_PER_MIN=`,
  `QF_MAX_HISTORY_REQUESTS_PER_MIN=`, `QF_MAX_SUBSCRIPTIONS=` and
  `QF_METRICS_LISTEN=` (each reported against its flag);
- an empty or whitespace-only API key or secret counts as missing, so commands
  that need credentials fail with the missing-credentials error;
- an empty or whitespace-only `--remote-token` or `QF_REMOTE_TOKEN` counts as
  no token, and an empty flag never falls back to the variable; so do
  `--data-source-token` and `QF_DATA_SOURCE_TOKEN`;
- an empty or whitespace-only `--server-token` or `QF_SERVER_TOKEN` fails
  `serve run` before anything is opened, with exit status 1: a server given
  a token never starts without one, so a variable left empty cannot open
  the server it was meant to close. Leave both out for a server that
  answers whoever reaches it;
- without its flag, `QF_PYTHON=` is a usage error (exit status 2, reported
  against `--python`) for every `backtest`, one on a server and
  `backtest jobs` among them, and for every `trade run`: an empty path
  names no interpreter;
- without its flag, `QF_TRANSPORT=` is a usage error (exit status 2,
  reported against `--transport`) for every `data sync`;
- without its flag, `QF_DATA_SOURCE=` fails with `--data-source: invalid
  server URL` before the database is created, for every `data sync` and
  every `trade run`, so an empty one never quietly leaves the exchange's
  own bars in charge.

## Matrix

<!--
The `configuration_doc_matches_every_flag_env_var_default_and_scope` unit test
in src/cli/tests.rs compares this table with the clap definitions. One flag per
row, and no pipe inside a cell:
  Flag     a backticked `--name`, optionally followed by a <placeholder>
  Env var  a backticked variable name, or —
  Default  one backticked value, `required`, or `none`
  Scope    global, every command, or backticked command paths separated by
           commas
Explanations belong in the Setting cell.
-->

| Setting | Flag | Env var | Default | Scope |
| --- | --- | --- | --- | --- |
| SQLite database path, relative to the working directory; a missing parent directory is created; refused with `--storage postgres` | `--db <path>` | `QF_DB` | `data/market.sqlite` | global |
| Storage backend: `sqlite` or `postgres`; see [Storage backends](#storage-backends) | `--storage <backend>` | `QF_STORAGE` | `sqlite` | global |
| PostgreSQL URL, `postgres://USER:PASSWORD@HOST:PORT/DATABASE` with optional `sslmode` and `sslrootcert`; prefer the variable, since command-line values can land in shell history and process listings, and `--help` never shows its value | `--postgres-url <url>` | `QF_POSTGRES_URL` | none | global |
| Most PostgreSQL connections the process opens; omitted, 2, or 8 for `serve run`; from 1 to 262143, the most a PostgreSQL server serves | `--postgres-pool-size <count>` | `QF_POSTGRES_POOL_SIZE` | none | global |
| Seconds opening a PostgreSQL connection, TLS included, may take; at least 1 | `--postgres-connect-timeout-secs <seconds>` | `QF_POSTGRES_CONNECT_TIMEOUT_SECS` | `5` | global |
| Exchange to connect to, by its registry name; `binance` is the only one, and names its Spot line unless `--category` names another; output names a product line by its storage name, such as `binance_spot` | `--exchange <name>` | `QF_EXCHANGE` | `binance` | global |
| Exchange API base URL; omitted, the exchange's production endpoint — `https://api.binance.com/` for `binance`, whose Spot testnet is `https://testnet.binance.vision/`; it is the Spot line's, and a futures line takes none ([Futures lines in the data commands](#futures-lines-in-the-data-commands)) | `--base-url <url>` | `QF_BASE_URL` | none | global |
| Log filter: `trace`, `debug`, `info`, `warn`, `error`, or a full tracing filter expression; log lines go to stdout | `--log-level <filter>` | `QF_LOG` | `info` | global |
| API key for the exchange's signed endpoints (`monitor`, `trade close`, `trade run --mode live`); set both credentials or neither, and prefer the variable, since command-line values can land in shell history and process listings | `--api-key <key>` | `QF_API_KEY` | none | global |
| API secret paired with the key; same rules | `--api-secret <secret>` | `QF_API_SECRET` | none | global |
| Trading pair such as `BTCUSDT`, trimmed and uppercased | `--symbol <symbol>` | — | required | `data sync`, `data validate`, `backtest`, `trade run`, `trade close`, `monitor status`, `monitor watch`, `monitor orders`, `monitor trades`, `monitor place-order`, `monitor replace-order`, `monitor cancel-order`, `monitor close-position`, `monitor order-history` |
| Candle interval: `1s`, `1m`, `3m`, `5m`, `15m`, `30m`, `1h`, `2h`, `4h`, `6h`, `8h`, `12h`, `1d`, `3d`, or `1w`; with `--entry` it also selects the run that `trade close`, `monitor status`, and `monitor watch` act on, while one that `--run-id` names is found whatever its interval | `--interval <interval>` | — | `1m` | `data sync`, `data validate`, `backtest`, `trade run`, `trade close`, `monitor status`, `monitor watch` |
| Product line of the exchange whose candles are read: `spot`, or its `linear` or `inverse` futures, which serve every interval but `1s`; see [Futures lines in the data commands](#futures-lines-in-the-data-commands) | `--category <category>` | — | `spot` | `data sync`, `data validate` |
| RFC3339 time to start syncing from; omitted, syncing starts at the current time with no backfill | `--start <rfc3339>` | — | none | `data sync` |
| RFC3339 time to stop syncing at; omitted, syncing runs until Ctrl-C or SIGTERM | `--end <rfc3339>` | — | none | `data sync` |
| RFC3339 start of the window over stored candles; omitted, from the first one | `--start <rfc3339>` | — | none | `data validate`, `backtest` |
| RFC3339 end of the window over stored candles; omitted, through the last one | `--end <rfc3339>` | — | none | `data validate`, `backtest` |
| Candles requested per klines call, capped at the exchange's page size | `--limit <count>` | — | `1000` | `data sync`, `trade run` |
| With `--end`, keep polling until the end time is reached instead of stopping after one pass | `--follow` | — | `false` | `data sync` |
| How a sync that follows learns of new candles: `rest` reads the exchange's pages again every `--poll-secs`; `ws` takes each candle from the exchange's stream as it closes, and reads from the pages what the stream did not bring; `ws` needs an exchange that pushes its candles, or a `--data-source`, whose stream it then follows; see [Following a market by its stream](#following-a-market-by-its-stream) | `--transport <transport>` | `QF_TRANSPORT` | `rest` | `data sync` |
| Seconds to wait between polls; at least 1; `data sync --transport ws` does not poll, and leaves it unread; a `trade run --data-source` waits longer after a poll its server did not answer | `--poll-secs <seconds>` | — | `5` | `data sync`, `trade run`, `monitor watch` |
| Stop after this many loop iterations; omitted, no limit; for `data sync --transport ws`, each pass over the pages and each candle taken from the stream is one | `--max-loops <count>` | — | none | `data sync`, `trade run`, `monitor watch` |
| QuantForge server to read the market's bars from in the exchange's place: `http://` or `https://` with a host, such as `http://127.0.0.1:9600`, optionally under a path. A sync then asks no exchange anything; a run still reads its market's rules from the exchange `--base-url` names, a live run still trades there, and a server that goes away under a run is waited for. A URL that is no server's is refused before anything is opened, without being repeated, and so is one that would send a user or a password in clear text: those go only over `https`, or over `http` to this machine. See [Bars from another instance](#bars-from-another-instance) | `--data-source <url>` | `QF_DATA_SOURCE` | none | `data sync`, `trade run` |
| Token sent to the `--data-source` server with every request, as `Authorization: Bearer`, and in the hello of a session of its stream: the one its `serve run --server-token` was given. Prefer the variable, since command-line values can land in shell history and process listings, and `--help` never shows its value; it goes only over `https`, or over `http` to this machine and never through a proxy then, and one that would go otherwise, or that holds anything but printable ASCII, is refused before anything is opened; with a token, no redirect is followed. A command that names no `--data-source` leaves it unread, and it is never the token of `--remote-token`. See [Bars from another instance](#bars-from-another-instance) | `--data-source-token <token>` | `QF_DATA_SOURCE_TOKEN` | none | `data sync`, `trade run` |
| SQLite database to copy into the selected PostgreSQL store, opened read-only and never changed; it must be at the schema this build writes | `--from <path>` | — | `required` | `data migrate` |
| After copying, compare every row of the copy with the source; any difference is listed and exits with status 1 | `--verify` | — | `false` | `data migrate` |
| Rows read and written at a time, at least 1; a batch holds at most 64 segments | `--batch-size <rows>` | — | `5000` | `data migrate` |
| Copy although the source records runs still starting or running, once you have checked that nothing writes to it: a process that died leaves its run running | `--assume-quiescent` | — | `false` | `data migrate` |
| Starting quote cash; a positive decimal | `--cash <decimal>` | — | `10000` | `backtest` |
| Fee per fill in basis points; a decimal of zero or more | `--fee-bps <decimal>` | — | `10` | `backtest` |
| QuantForge server to run the backtest on, `http://` or `https://` with a host, such as `http://127.0.0.1:9600`, optionally under a path: it runs the `--strategy` bundle on the candles it stores, within the same `--start` and `--end` a local run reads, and the report prints here. It refuses `--python`, since the server runs the strategy in a Python of its own; nothing local is opened. See [Remote backtests](#remote-backtests) | `--remote <url>` | — | none | `backtest` |
| QuantForge server that holds the job | `--remote <url>` | — | `required` | `backtest jobs status` |
| Token sent to the `--remote` server with every request, as `Authorization: Bearer`: the one its `serve run --server-token` was given. Prefer the variable, since command-line values can land in shell history and process listings, and `--help` never shows its value; it goes only over `https`, or over `http` to this machine and never through a proxy then, and is refused before any request otherwise; with a token, no redirect is followed | `--remote-token <token>` | `QF_REMOTE_TOKEN` | none | `backtest`, `backtest jobs status` |
| Python strategy to run: a `.py` file, bundled beside a `quantforge.toml` written from `--entry` and `--params`, or a directory, bundled as the [bundle spec](bundle-spec.md) collects one, with its own `quantforge.toml` if it holds one. It runs on this machine, in the interpreter `--python` names, or on the server `--remote` names. See [Local Python backtests](#local-python-backtests) | `--strategy <path>` | — | required | `backtest` |
| Python strategy for the bot to run, in dry-run or, behind the confirmation and the credentials of a live run, in live mode. A `.py` file or a directory, bundled as `backtest --strategy` bundles one. It runs in the interpreter `--python` names, and the run is recorded under the bundle's entry and code hash. See [Python strategies in trade run](#python-strategies-in-trade-run) | `--strategy <path>` | — | required | `trade run` |
| The strategy's file and class, `path/to/file.py:ClassName`, for a `--strategy` without a `quantforge.toml`; refused beside one | `--entry <file:class>` | — | none | `backtest`, `trade run` |
| The strategy's parameters, as the body of a TOML inline table, such as `fast=20,slow=50` or `name="sma"`, for a `--strategy` without a `quantforge.toml`; refused beside one | `--params <pairs>` | — | none | `backtest`, `trade run` |
| Python interpreter that runs the `--strategy` on this machine: one with `quantforge-py` of this release installed, such as a virtualenv's `bin/python`, with the packages the strategy imports installed beside it. A run without `--remote` needs it, and a path that is no file is refused before anything is opened. The flag is refused beside `--remote`; the variable, unless it is empty, is left unread by a run on a server, which takes no interpreter. The `runtime:` line shows what its worker offers; see [python-worker.md](python-worker.md#a-run-by-the-command-line) | `--python <path>` | `QF_PYTHON` | none | `backtest` |
| Python interpreter that runs the bot's `--strategy`: one with `quantforge-py` of this release installed, such as a virtualenv's `bin/python`, with the packages the strategy imports installed beside it. Every run needs it, and a path that is no file is refused before anything is opened. The `runtime:` line shows what its worker offers; see [python-worker.md](python-worker.md#a-trade-run-by-the-command-line) | `--python <path>` | `QF_PYTHON` | none | `trade run` |
| Print the job's ID once the server has queued it, and leave without following it | `--no-wait` | — | `false` | `backtest` |
| Follow the job's log until the job ends, then print its report; Ctrl-C leaves the job running | `--follow` | — | `false` | `backtest jobs status` |
| Quote amount spent per entry; a positive decimal, no less than the market's minimum notional: a run that holds nothing is refused a smaller one right after it reads the market's rules, its first request, before it asks for anything else, and any other run at its next entry, with a message that names the rule and the smallest amount the market takes | `--quote-order-qty <decimal>` | — | `100` | `trade run` |
| Execution mode: `dry-run` runs the strategy without any trading venue, `live` places real orders | `--mode <mode>` | — | `dry-run` | `trade run` |
| Confirm a live run, an account change, or a change to the store's record; without it the command only previews the action, except that a live `trade run` on an interactive terminal asks instead | `--yes` | — | `false` | `trade run`, `trade close`, `monitor place-order`, `monitor replace-order`, `monitor cancel-order`, `monitor close-position`, `store bind`, `store adopt-run` |
| Closed candles loaded to warm up the strategy before the first poll | `--bootstrap-bars <count>` | — | `300` | `trade run` |
| Act on the warm-up signal in the first loop, which may place an order immediately | `--bootstrap-enter` | — | `false` | `trade run` |
| Run to resume, under the market, strategy bundle, mode, environment and account it started with; omitted, a new run starts with a flat position | `--run-id <id>` | — | none | `trade run` |
| Run to close; pass it or `--entry`, and only one of them | `--run-id <id>` | — | none | `trade close` |
| Run to report, in place of the latest one `--entry` finds; a run recorded for another market than `--symbol` is refused before any request | `--run-id <id>` | — | none | `monitor status`, `monitor watch` |
| Legacy run to adopt, as `store status` lists it | `--run-id <id>` | — | `required` | `store adopt-run` |
| Execution mode of a legacy run that recorded none (QuantForge 0.2.0 wrote none); refused for a run that did | `--execution-mode <mode>` | — | none | `store adopt-run` |
| Environment the store is bound to for life: `mainnet`, `testnet`, or `demo`; must agree with the endpoint `--base-url` reaches | `--environment <environment>` | — | `required` | `store bind` |
| Strategy whose latest run on the market is closed, by the entry its run was recorded under, which `trade run` prints after `strategy:`, such as `crossover.py:Crossover`; `sma_cross` finds a run of the strategy that releases up to 0.2.0 had built in. Pass it or `--run-id`, and only one of them | `--entry <entry>` | — | none | `trade close` |
| Strategy whose latest run on the market is reported, named as for `trade close`. With neither it nor `--run-id` the report is the account's alone, and a `hint:` line says how to name a run | `--entry <entry>` | — | none | `monitor status`, `monitor watch` |
| Recent account trades shown | `--recent-trades <count>` | — | `10` | `monitor status`, `monitor watch` |
| Recent account trades listed | `--limit <count>` | — | `20` | `monitor trades` |
| Exchange order id of the order to cancel, as the exchange spells it; pass it or `--client-order-id` | `--order-id <id>` | — | none | `monitor cancel-order` |
| Client order id of the order to cancel; pass it or `--order-id` | `--client-order-id <id>` | — | none | `monitor cancel-order` |
| Side of the limit order: `buy` or `sell`, in any case | `--side <side>` | — | required | `monitor place-order` |
| Quantity of the limit order in the base asset, floored onto the market's step; a positive decimal | `--quantity <decimal>` | — | required | `monitor place-order` |
| The order's new total quantity in the base asset, what it has filled included: only what is left of it is placed, and nothing where its fills already meet it; a positive decimal | `--quantity <decimal>` | — | required | `monitor replace-order` |
| Limit price in the quote asset, moved onto the market's tick toward the better price; a positive decimal | `--price <decimal>` | — | required | `monitor place-order`, `monitor replace-order` |
| How long the limit order rests: `gtc` until it is cancelled, `ioc` for what fills at once while the rest expires, or `fok` whole at once or not at all; in any case | `--time-in-force <tif>` | — | `gtc` | `monitor place-order`, `monitor replace-order` |
| Client order id the new order carries: 1 to 36 letters, digits, `.`, `:`, `/`, `_` or `-`, and not beginning `qf-entry-`, `qf-exit-`, `qf-dry-`, `manual-close-` or `qf-repl-`, which runs, closes and replacements use; omitted, one derived from the store and the time, which the preview prints. With `--yes`, an order already placed under it, open or not, is shown before the market's rules are read, nothing is sent, and the command exits 1, so the same command again under the same id never places a second order, unless the exchange has archived the first, as Binance does 90 days after an order was cancelled or expired with nothing filled; that lookup reserves nothing, and finds an order only once it reaches the books, up to 30 seconds after its request, and the exchange takes a repeated id once the first order is no longer open, so two such commands at once may both place theirs, as may one run again at once after a run that stopped before printing its `order:` line, such as one interrupted: run one at a time per id, and wait 30 seconds after such a stop before running it again; without the flag, each run derives a new id and may place another | `--client-order-id <id>` | — | none | `monitor place-order` |
| Exchange order id of the resting limit order to replace, as the exchange spells it; pass it, `--client-order-id`, or both | `--order-id <id>` | — | none | `monitor replace-order` |
| Client order id of the resting limit order to replace; pass it, `--order-id`, or both | `--client-order-id <id>` | — | none | `monitor replace-order` |
| Exchange order id of the order to look up, as the exchange spells it; pass it, `--client-order-id`, or both | `--order-id <id>` | — | none | `monitor order-history` |
| Client order id of the order to look up, which the order journal's rows are found by; pass it, `--order-id`, or both. An order the exchange no longer knows is shown by it alone, from the journal | `--client-order-id <id>` | — | none | `monitor order-history` |
| Address to listen on: an IP address and a port, such as `0.0.0.0:9600` for every interface; a host name is refused; the default accepts connections from this machine only, and port 0 picks a free port, which the `listening:` line shows | `--listen <addr>` | `QF_LISTEN` | `127.0.0.1:9600` | `serve run` |
| Most bars one `/v1/candles` answer or one backtest job may span, counted at the range's interval; at least 1, and a longer range is refused as `invalid_request`, which names the limit `max_span_bars`. The default is a leap year of `1m` bars; see [What a server limits](#what-a-server-limits) | `--max-span-bars <count>` | `QF_MAX_SPAN_BARS` | `527040` | `serve run` |
| Backtest jobs that run at once; the others wait in the queue, the first submitted first. At least 1; omitted, half the machine's CPU cores, at least 1, which the `job_concurrency:` line shows. The server keeps a worker process started for each | `--job-concurrency <count>` | `QF_JOB_CONCURRENCY` | none | `serve run` |
| CPU time one backtest job may use, in seconds, at least 1; a job that uses it all is stopped and fails as `invalid_request`, saying so. Enforced on Linux and macOS. A job that ignores the limit's signal is killed on Linux once it has used one more second of CPU time; on macOS it runs on to its wall-clock time; see [worker-isolation.md](worker-isolation.md) | `--job-cpu-secs <secs>` | `QF_JOB_CPU_SECS` | `600` | `serve run` |
| Memory one backtest job may use, in MiB of address space, at least 1; a job that needs more is stopped and fails as `invalid_request`, saying so. Enforced on Linux only | `--job-memory-mib <mib>` | `QF_JOB_MEMORY_MIB` | `4096` | `serve run` |
| Wall-clock time one backtest job may run, in seconds, at least 1; the server then kills its worker, and the job fails as `invalid_request`, saying so. The `job_limits:` line shows all three | `--job-wall-secs <secs>` | `QF_JOB_WALL_SECS` | `1800` | `serve run` |
| Python interpreter that runs each job's bundle: one with `quantforge-py` of this release installed, such as a virtualenv's `bin/python`, with the packages bundles may import (NumPy, pandas) installed beside it; a path that is no file is refused before anything is opened. With `--worker-profile container` it names the interpreter in the image, by its path there, such as `/opt/venv/bin/python`: no file of this machine is looked for, and a path that is not absolute is refused. Omitted, the server runs no bundle, and each job fails as it starts, `unavailable`. The `job_runtime:` line shows what its workers offer; see [python-worker.md](python-worker.md) | `--job-python <path>` | `QF_JOB_PYTHON` | none | `serve run` |
| How each job's worker is started: `process`, a process of the server's own user, which needs nothing the machine does not have; or `container`, a container of its own with no network, a read-only root and the job's limits on the container, which needs `--worker-image` and a container engine. The `worker_profile:` line shows it; see [the workers' profile](#the-workers-profile) | `--worker-profile <profile>` | `QF_WORKER_PROFILE` | `process` | `serve run` |
| Image the container profile runs each worker in: one that holds this build's `quantforge` on its path and, for Python bundles, an interpreter with `quantforge-py` of this build, which `--job-python` names. The engine is never asked to pull it. Required with `--worker-profile container`, and refused without it, as is a name that holds a space or starts with a dash | `--worker-image <image>` | `QF_WORKER_IMAGE` | none | `serve run` |
| Container engine the container profile starts each worker with, by its name on `PATH` or its path: `docker`, `podman`, or another that takes `docker run`'s arguments; omitted, `docker`. Refused without `--worker-profile container` | `--worker-engine <program>` | `QF_WORKER_ENGINE` | none | `serve run` |
| OCI runtime the engine runs the workers' containers with, as the engine names it, such as `runsc` for gVisor; omitted, the engine's own. Refused without `--worker-profile container` | `--worker-runtime <name>` | `QF_WORKER_RUNTIME` | none | `serve run` |
| Most backtest jobs that wait to run at once, at least 1: a submission that finds as many queued is refused with `429` as `limit_exceeded`, which names the limit `max_queued_jobs`, until one of them starts or is cancelled. A job that runs is not counted | `--max-queued-jobs <count>` | `QF_MAX_QUEUED_JOBS` | `1000` | `serve run` |
| Most backtest submissions and reruns the server takes in a minute, at least 1: a minute's worth pass at once, and one more is refused with `429` as `rate_limited`, which names the limit `max_submissions_per_min`, and with the seconds to wait in `Retry-After`. The default is one a second | `--max-submissions-per-min <count>` | `QF_MAX_SUBMISSIONS_PER_MIN` | `60` | `serve run` |
| Most requests for markets, candles and segments the server answers in a minute, at least 1: a minute's worth pass at once, and one more is refused with `429` as `rate_limited`, which names the limit `max_history_requests_per_min`, and with the seconds to wait in `Retry-After`. The default is a hundred a second | `--max-history-requests-per-min <count>` | `QF_MAX_HISTORY_REQUESTS_PER_MIN` | `6000` | `serve run` |
| Most markets one session of `/stream` follows at once, at least 1, which the session reads in its welcome: a `subscribe` beyond it is refused in an `error` frame as `limit_exceeded`, which names the limit `max_subscriptions`, and the session goes on | `--max-subscriptions <count>` | `QF_MAX_SUBSCRIPTIONS` | `16` | `serve run` |
| Token a caller of the server must send: with every request, as `Authorization: Bearer`, and in the hello of a session of `/stream`. With one, the server answers no request without it but `GET /healthz`; omitted, it answers whoever reaches it, and says so where it listens beyond this machine. Prefer the variable, since command-line values can land in shell history and process listings, and `--help` never shows its value. 1 or more printable ASCII characters, none of them a space; one that is set and empty is refused before anything is opened, never read as none. The `access:` line shows `token` or `open`; see [Who a server answers](#who-a-server-answers) | `--server-token <token>` | `QF_SERVER_TOKEN` | none | `serve run` |
| Address of a listener of its own that answers `GET /metrics`, what the server counts, in Prometheus' text format, and nothing else: an IP address and a port, such as `127.0.0.1:9601`. It asks no token, so bind it where only the scraper reaches it; port 0 picks a free port, which the `metrics:` line shows; the address `--listen` has is refused before anything is opened. Omitted, the counts are served nowhere; see [server-operations.md](server-operations.md#metrics) | `--metrics-listen <addr>` | `QF_METRICS_LISTEN` | none | `serve run` |
| Market the server takes in from the exchange itself, as `SYMBOL:INTERVAL`, such as `BTCUSDT:1m`: its bars are stored from the one after the last the store holds, or from the next bar to open where it holds none, and each is sent to the sessions of `/stream` that follow the market once the store has it. Repeat the flag, or separate markets with commas, as the variable does; one named twice, or that is no symbol and interval, is refused before anything is opened. Omitted, the server takes nothing in, and asks no exchange anything. Each market taken in has an `ingest:` line; see [what a server takes in](#what-a-server-takes-in) | `--ingest <symbol:interval>` | `QF_INGEST` | none | `serve run` |
| Product line of `--exchange` that every `--ingest` market trades on: `spot`, read from `--base-url`, or `linear` or `inverse`, the exchange's futures, read from the hosts of the environment the store is bound to, as `data sync --category` reads them | `--ingest-category <category>` | `QF_INGEST_CATEGORY` | `spot` | `serve run` |
| How the server learns of the bars that close on the `--ingest` markets: `rest` reads the exchange's pages again every `--ingest-poll-secs`, and `ws` takes each bar from the exchange's stream as it closes, filling from the pages what closed while no connection was open; `ws` on an exchange that pushes no candles is refused before any request | `--ingest-transport <transport>` | `QF_INGEST_TRANSPORT` | `rest` | `serve run` |
| Seconds between two reads of an `--ingest` market's pages, at least 1; with `--ingest-transport ws` it paces nothing | `--ingest-poll-secs <secs>` | `QF_INGEST_POLL_SECS` | `5` | `serve run` |

## Storage backends

`--storage` selects where candles, journals and segments are kept:

- **`sqlite`**, the default: one file at `--db`. Nothing about SQLite
  changes when no backend is selected.
- **`postgres`**: the database `--postgres-url` names, for every command:
  candles, segments, runs and the store's own record all live there. A build
  compiled without the `postgres` cargo feature, which is on by default,
  refuses it as `not in this build`.

A selection is never guessed and never replaced. These are refused before
anything is created:

- a PostgreSQL setting (`--postgres-url`, `--postgres-pool-size`,
  `--postgres-connect-timeout-secs` or their variables) while no backend is
  selected, since the command would quietly use SQLite. With `--storage
  sqlite` they are ignored;
- `--db` or `QF_DB` with `--storage postgres`;
- `--storage postgres` without a URL.

PostgreSQL never falls back to SQLite, and never creates a SQLite file or
directory. A command that cannot reach its database fails, with exit status
1, naming the database and why: the server refused the URL's user or
password, the database does not exist, or what stopped the connection.

Every command logs which store it uses, and `store status` and `serve run`
print it, as `storage: sqlite data/market.sqlite` or `storage: postgres
postgres://HOST:PORT/DATABASE`, never with a user or password.

**The Python package's candle reader selects its store by these rules,**
applied by the same code: its arguments are these flags by name, an
argument left out is read from the flag's variable, and with nothing set it
is SQLite at `data/market.sqlite` ([python-reader.md](python-reader.md)).
It differs from a command in one thing: it opens the store read-only, so it
creates no file and no schema, and brings no earlier schema forward.

### The PostgreSQL database

The database must exist, and hold QuantForge alone: the first command that
opens it creates the schema, in the role's default schema, and logs a
warning that it did, in case the URL named the wrong one. A schema that
holds tables of the same names but no QuantForge version is refused,
untouched.

The role needs no superuser rights, only the right to create tables there.
PostgreSQL 15 and later give that on `public` to a database's owner alone,
so the simplest setup is a database the role owns:

```bash
createdb --owner=quant market
```

One database is one store, as one `--db` file is: keep testnet and production
in separate databases, and bind each with `store bind`. Nothing moves from a
SQLite file on its own, so a new database starts empty; `data migrate --from
<file>` copies one into it ([storage-migration.md](storage-migration.md)).

`serve run` serves history from the selected store, segments included, and
keeps nothing beside it on the local disk.

### The PostgreSQL URL

The URL has libpq's form, `postgres://USER:PASSWORD@HOST:PORT/DATABASE`
(`postgresql://` works too). One host, a user and a database are required;
the port defaults to 5432; percent-encode `@`, `:`, `/` and `%` inside the
user, password or database. A database name with an `@` that is not
percent-encoded is refused: a password whose `@` and `/` were left as they
are leaves the rest of itself there, where the database's name is shown. QuantForge reads two query parameters and
refuses every other one, so a setting is never dropped in silence:

| `sslmode` | This machine (`localhost`, `127.0.0.0/8`, `::1`) | Any other host |
| --- | --- | --- |
| absent | TLS if offered | TLS, verified |
| `disable` | plain text | refused |
| `prefer` | TLS if offered | refused |
| `require`, `verify-ca`, `verify-full` | TLS, verified | TLS, verified |

"Verified" checks the certificate chain against the system's trust store
and the host name, `verify-ca` included. `sslrootcert` names a CA file to
trust as well, for a provider whose CA the system lacks.

The password belongs in `QF_POSTGRES_URL`, set by whatever starts
QuantForge (a service manager, a container runtime, a shell profile with
restricted permissions). No error, log line or `--help` output shows it, or
the URL that carries it: the database appears as
`postgres://HOST:PORT/DATABASE`. A password passed with `--postgres-url` on
an interactive terminal logs a warning. libpq's variables (`PGHOST`,
`PGPASSWORD` and the rest) and `~/.pgpass` are never read.

### Connection limits

The pool opens at most `--postgres-pool-size` connections: 2 by default,
which is enough for a command, and 8 for `serve run`. Budget the database's
`max_connections` across the processes that share it. The other limits are
fixed:

| Limit | Value |
| --- | --- |
| Waiting for a free connection | 5 s, then the call fails as unavailable |
| Waiting for a lock (`lock_timeout`) | 5 s, then the call fails as busy |
| A statement on the server (`statement_timeout`) | 30 s |
| One call, end to end | 35 s, then the query is cancelled on the server |
| Idle time before TCP keepalives probe a connection | 30 s |

### Durable commits

A commit is flushed before the store answers when the store has the settings
that promise it: SQLite in WAL with `synchronous=FULL` and `fullfsync`, and
PostgreSQL committing with `synchronous_commit` at `local` or stronger, on a
server with `fsync` and `full_page_writes` on. `trade run --mode live`,
`trade close` and the `monitor` commands that record orders, `place-order`,
`replace-order`, `cancel-order`, `close-position` and `order-history`, refuse
a store without them, before any request; other commands log a warning and
run, and their commits then carry no such promise.
`quantforge store status` prints `durability: met`, or `durability: weakened`,
with what it read back.
[storage-durability.md](storage-durability.md) is the contract: what a
commit survives, what it assumes of the disk, and what each failure means.

## Renamed settings

The exchange settings lost their Binance prefix when `--exchange` arrived:

| Old | New |
| --- | --- |
| `--binance-base-url`, `QF_BINANCE_BASE_URL` | `--base-url`, `QF_BASE_URL` |
| `--binance-api-key`, `QF_BINANCE_API_KEY` | `--api-key`, `QF_API_KEY` |
| `--binance-api-secret`, `QF_BINANCE_API_SECRET` | `--api-secret`, `QF_API_SECRET` |

The old base-URL flag and variable are still recognized, but only to be
refused (exit status 2, naming the new name), because a testnet URL exported
under the old name must not quietly leave the production default in charge.
The old credential flags are unknown arguments, and the old credential
variables are no longer read, so a command that needs credentials fails with
the missing-credentials error, which names the new ones.

## Why most per-command options have no environment variable

A per-command option describes one invocation. An exported variable would
outlive the command it was meant for, and one that silently changed what a
command does to an account — `--mode live`, `--yes`, a larger
`--quote-order-qty` — is exactly the mistake the guardrails exist to prevent.

`serve run`'s settings are the exception. A server is set up once for the
place it runs, often by a service manager or container that configures it
through its environment, and none of its settings can touch an account.
`--remote-token` is another: it is a secret, which belongs in the
environment rather than on a command line, and it touches no account.
`--remote` itself has no variable, so an exported one can never send a
backtest elsewhere unasked. `--python` is the third: like `--job-python`
for a server, it says where a Python environment lives on the machine,
which is the same for every run made there, a backtest's or the bot's,
and it touches no account. A run on a server, which takes no interpreter,
leaves the variable unread, unless it is empty: an
empty one is a usage error for every `backtest` and every `trade run`.
`--transport` is the fourth: whether `data sync` can follow a market by the
exchange's stream depends on the machine, on a firewall that lets the
stream's host through, and on whether the machine reaches the exchange
only through a proxy, which the stream does not use. That is the same for
every sync made there, and a sync stores the same rows by either
transport, so `QF_TRANSPORT` changes nothing that is kept and touches no
account.
`--data-source` is the fifth: that an instance takes nothing in from an
exchange, and reads another instance's bars, is how the machine was set up,
the same for every sync and every run made there. No order and no
credential goes to a server, so the variable sends neither anywhere: a
live run's orders go where `--base-url` and its credentials send them.
What it does change is the bars a run decides on, so a live run's preview
and question name the server, whether the flag or the variable named it,
and an empty variable fails the command.
`--data-source-token` goes with it, as `--remote-token` goes with
`--remote`: a secret, which belongs in the environment, and which touches
no account. It is a variable of its own, so that the token of a backtest's
server is never sent to the server a run reads its bars from.

## Following a market by its stream

`data sync --transport ws`, or `QF_TRANSPORT=ws` where the flag is left
out, follows a market by the candles its exchange pushes as each one
closes, where `--transport rest`, the default, reads the exchange's pages
again every `--poll-secs`. Both store the same rows, digit for digit: a
candle from the stream is read as one from the pages is, and what the
stream does not bring is read from the pages. A sync that makes one pass,
bounded by `--end` without `--follow` or by `--max-loops 1`, reads the
pages alone and opens no stream.

- **Each connection starts from the pages.** After the first pass, the
  sync opens a connection, reads the pages once more for what closed while
  it was opening, and then takes each candle as the stream brings it. A
  candle that opens before the next one the sync lacks, one stored already
  or one before `--start`, is passed over; one that comes after a gap, a
  candle the stream did not bring, is stored once the gap has been filled
  from the pages. The stream's word that a candle has closed is final, so
  the candle is stored at once, with the ones before it, where a pass over
  the pages waits a second after a candle's close.
- **A connection ends, and the next opens at once.** Binance ends every
  connection after 24 hours, so the sync ends its own after 23 hours and
  30 minutes; the exchange may also close one, or say that it is shutting
  down. The sync then reads the pages again, and opens the next
  connection.
- **A lost connection is waited out.** One that fails or cannot be opened,
  one on which nothing has come for 60 seconds, and one that ends before
  it brought a candle or lasted a minute, is opened again after a wait: a
  second after the first failure in a row, twice the one before after each
  failure more, up to a minute, every wait cut at random to between half
  of that and all of it. A page that fails after the first pass is waited
  out in the same way, where its failure is one that passes: a connection
  lost or never made, or an exchange that is busy, that answered nothing
  it vouches for, or that asks for a pause. Any other failure, such as an
  answer that cannot be read or a store that refuses a write, ends the
  sync with exit status 1, and so does any failure in the first pass. A
  sync over the pages ends on the failures a stream waits out as well.
- **The stream's host** is the one that serves the market data of the
  host `--base-url` names, and the connection goes to it directly, through
  no proxy ([below](#environment-variables-quantforge-does-not-own)):

  | `--base-url` host | Stream |
  | --- | --- |
  | `api.binance.com`, or any other host under `binance.com` | `wss://stream.binance.com:9443/` |
  | `testnet.binance.vision`, the Spot testnet | `wss://stream.testnet.binance.vision/` |
  | `data-api.binance.vision`, market data only | `wss://data-stream.binance.vision/` |
  | `demo-api.binance.com`, the demo exchange | `wss://demo-stream.binance.com:9443/` |
  | any host under `binance.us` | `wss://stream.binance.us:9443/` |
  | any other host, such as a stand-in of your own | the same host, port and path, `http` read as `ws` and `https` as `wss` |

- **An exchange that pushes no candles** refuses `--transport ws` before
  the sync's first request, and names `--transport rest`.

What this section says of waits and hosts is Spot's. A futures line's
stream is its own ([below](#futures-lines-in-the-data-commands)).

## Futures lines in the data commands

`data sync` and `data validate` take `--category`: `spot`, the default,
which every other command reads alone, or `linear` or `inverse`, one of the
exchange's futures lines, Binance's USDⓈ-M and COIN-M. A futures line's
candles are stored, validated, packed into segments and served as Spot's
are, on either backend, under their own key: `binance_linear BTCUSDT 1m` is
another market than `binance_spot BTCUSDT 1m`, and no command reads one for
the other. Candle strategies stay on Spot: `backtest` and `trade run` take
no `--category`.

```bash
quantforge store bind --environment mainnet --yes
quantforge data sync --category linear --symbol BTCUSDT --start 2026-12-01T00:00:00Z --end 2026-12-02T00:00:00Z
quantforge data sync --category inverse --symbol BTCUSD_PERP --start 2026-12-01T00:00:00Z --follow --transport ws
quantforge data validate --category inverse --symbol BTCUSD_PERP
```

- **The store's environment names the hosts.** A futures line is told an
  environment, never a URL: `data sync` reads the one the store is bound
  to (`store bind`), `mainnet` or `demo`, and asks the hosts Binance
  documents for it ([futures-venues.md](futures-venues.md#routes)). A store
  bound to none is refused before any request, with the command that binds
  it, and so is one bound to `testnet`, which Binance's futures do not
  have.
- **`--base-url` is Spot's.** Named beside a futures category, by the flag
  or by `QF_BASE_URL`, it is refused before any request, so that a URL
  exported for Spot never decides where a futures line is read from. The
  one exception is for tests: an `http` URL at a loopback address puts a
  stand-in on this machine in the place of a test environment's hosts.
- **The contract is looked up in the line's own listing** before a candle
  is asked for. Binance's futures hosts each answer for the other line's
  symbols, so a symbol the line does not list is refused as unknown, and
  so is a contract outside the universe: a dated or a TradFi contract, or a
  USDⓈ-M one not settled in USDT.
- **What the candles are measured in is printed first,** before the lines
  a Spot sync prints:

  ```text
  instrument: binance_inverse BTCUSD_PERP
  settle: BTC
  price_unit: USD
  volume_unit: contracts of 100 USD
  candles_end: none
  ```

  A USDⓈ-M candle's volume is in base asset, as Spot's is. A COIN-M one's
  is a count of contracts, each worth what `volume_unit` says, and is
  stored as Binance counts it, never converted.
- **A delisted contract's candles end at its delisting.** Binance goes on
  serving flat bars for one; none that opens from then on is stored, and
  `candles_end` says when that is. The sync warns that the contract no
  longer trades. A sync that follows such a contract past its delisting
  finds nothing more, and runs until it is stopped.
- **A candle of the pages is stored a minute after its close,** where
  Spot's is stored after a second: Binance's futures pages may still
  change a closed candle's row for some seconds. With `--transport ws` a
  candle is stored as the stream closes it, and the ones before it, which
  come from the pages, are a minute old or more by then.
- **The stream** is the contract's kline stream on the line's market
  route. Binance pings a futures connection every three minutes, so one on
  which nothing has come for nine is given up for lost, where Spot's is
  after sixty seconds.
- **Neither line serves `1s` candles:** the interval is refused once the
  contract's listing is read, before a candle is asked for.

[futures-venues.md](futures-venues.md#candles) has what each line is asked,
and what was measured of it.

## What a server takes in

`serve run --ingest BTCUSDT:1m`, or `QF_INGEST` where the flag is left out,
has a server follow a market itself, as `data sync` follows one, and send
each bar to the sessions of `/stream` that follow it. Without it a server
takes nothing in: its store is written by a `data sync` beside it, and a
session is sent the stored bars it resumes from and none after them.

- **A bar is sent once the store has it, never before.** Each page of
  candles, and each candle the exchange's stream brings, is stored in one
  write, and its bars are handed to the sessions only when that write has
  answered, which a store does after its commit
  ([storage-durability.md](storage-durability.md#the-contract)). A write
  that fails, is rolled back, or loses its answer sends nothing. So every
  bar a session is sent is one `/v1/candles` serves: a client that fills a
  gap from the history routes never finds a hole where a bar it was sent
  should be.
- **A market's bars are sent in the order they opened, each once.** The
  server keeps the open time of the last bar it sent of each market, and
  passes over one that does not open after it. A bar that is stored and was
  not sent, as when a server is killed between its commit and the send, is
  replayed to a session that resumes after it.
- **Each market is taken up where the store stands:** from the bar after
  the last one it holds, however long ago that closed, or from the next bar
  to open where it holds none. A `data sync` with `--start` fills a longer
  history first. A session can follow a market only once the store holds a
  bar of it; until then its `subscribe` is refused as `not_found`.
- **One server takes a market in once,** and `--ingest` refuses a market
  named twice. Other writers of the same store take nothing from that: a
  `data sync` beside the server, or a second server on one PostgreSQL
  database, stores the same rows, and the server takes each bar from the
  exchange itself, stores it, which changes nothing where the other was
  first, and sends it once its own write has answered. Each server sends
  to its own sessions alone.
- **What fails is waited out.** An exchange that cannot be read, and a
  store that does not answer or refuses a write, are each logged as a
  warning, at `--log-level warn` or above, and waited out: a second after
  the first failure in a row, twice the one before after each failure
  more, up to a minute, every wait cut at random to between half of that
  and all of it, and the longest wait at once for a failure that does not
  pass by itself, such as a symbol the exchange does not list. The market
  is then taken up from the bar after the last one stored. Nothing ends a
  market's ingester but the server's stop.
- **`--ingest-transport`** is `data sync`'s `--transport`
  ([above](#following-a-market-by-its-stream)): `rest`, the default, reads
  the pages again every `--ingest-poll-secs`, and stores a bar once its
  pages no longer change it, a second after its close on Spot and a minute
  after it on a futures line; `ws` takes each bar from the exchange's
  stream as it closes.
- **`--ingest-category`** names the product line of every `--ingest`
  market. Spot is read from `--base-url`, and a store bound to an
  environment takes it in only from an endpoint of that environment, as a
  sync does. A futures line is read from the hosts of the environment the
  store is bound to ([above](#futures-lines-in-the-data-commands)), and a
  store bound to none is refused it before the server listens.
- **Each market's ingester runs on a thread of its own,** beside the
  routes: its writes go to the store's pool like theirs, each bounded at 30
  seconds, and wait for a free connection as any call does
  ([storage-durability.md](storage-durability.md#how-long-a-call-may-take)).
  The market's segments are packed as its bars are stored, as a sync packs
  them.
- **It stops with the server.** On Ctrl-C or SIGTERM an ingester stores the
  page or the bar it has in hand, sends it, and asks for no more.

A `bar_closed` frame's `ingest_ms` is when the server took the bar in. The
server also counts how long each bar it sent took, from that moment and
from the moment the store answered for it, to the moment the bar had been
handed to every session that follows its market: put on the session's
queue, or, for a session that had fallen behind and is being closed,
counted among the bars it is told it lost
(`server::LiveBars::latency`). `serve run --metrics-listen` serves both
counts, as `quantforge_ingest_to_publish_seconds` and
`quantforge_commit_to_publish_seconds`
([server-operations.md](server-operations.md#metrics)).

Nearly all of that time is the store's commit, which is flushed before it
answers. Measured on 2026-12-30 on one machine (macOS 26, arm64, a release
build), 2,000 bars taken one at a time and sent to 16 sessions:

| Store | From taking a bar in: p50, p99 | From the store's answer: p50, p99 |
| --- | --- | --- |
| SQLite 3.46, `synchronous=full fullfsync=on` | 18.6 ms, 27.6 ms | 0.030 ms, 0.090 ms |
| PostgreSQL 16.15, in a container on the same machine | 1.44 ms, 2.98 ms | 0.006 ms, 0.015 ms |

`cargo test --release --test storage latency -- --ignored --nocapture`
measures it on another machine, and on PostgreSQL where
`QUANTFORGE_TEST_POSTGRES_URL` names a server.

## Who a server answers

`serve run --server-token <token>`, or `QF_SERVER_TOKEN` where the flag is
left out, has a server answer a caller that sends the token, and no other.
Without it a server answers whoever reaches the address it listens on,
which by default is this machine alone:

```bash
export QF_SERVER_TOKEN="$(openssl rand -hex 32)"
quantforge serve run --listen 0.0.0.0:9600 --ingest BTCUSDT:1m
```

- **The `access:` line says which:** `access: token`, or `access: open`.
  Nothing a server prints shows the token.
- **Only `GET /healthz` is answered without the token.** Every other
  request carries it as `Authorization: Bearer <token>`, `GET /version` and
  a path the server does not answer among them, and a session of `/stream`
  in its hello; the request that opens the stream's WebSocket needs none.
- **A caller without it is refused before its request is read:** `401`
  and the protocol's `unauthorized`, with `this server takes a token, and
  the request carries none`, or `the token is unknown to this server or
  has expired`. A hello without it is answered with the same code as an
  `error` frame, and the close `4004`.
- **The token is one, for everything:** its holder reads every market,
  runs jobs, and reads and cancels every job.
- **A token is 1 or more printable ASCII characters, none of them a
  space;** the space around one is not part of it. One that is set and
  empty, or that no client can send, fails `serve run` before anything is
  opened, with exit status 1 and without being repeated.
- **A server without a token that listens beyond this machine warns,**
  once, as it starts: `the server takes no token and listens beyond this
  machine`. It starts all the same, since a proxy in front of it may be
  what checks who asks.
- **`serve run` speaks plain HTTP,** so a token that crosses a network
  goes through something that ends TLS in front of the server: the
  commands and the Python package send a token only over `https`, or over
  `http` to this machine.
- **A token takes back nothing a cache already holds.** A segment answered
  to a request without one is `public` for a year, so a shared cache in
  front of a server that answered anyone goes on handing its copies to a
  request without the token. So each time a server that answered requests
  without a token is given one, the first time or again after a run
  without one, purge `/v1/segments/` from every cache in front of it, and
  only once it runs with the token, no instance without one still
  answers, and no answer of such an instance is still on its way to a
  cache: purged before that, the copies come back, and stay readable
  until their year ends.
- **The clients:** `backtest --remote` sends `--remote-token`, a `data
  sync` or a `trade run` with `--data-source` sends `--data-source-token`,
  and the Python package's client its `token`. A command the server
  refuses says so in the server's words, and where its token is given.

[server-access.md](server-access.md) is the page of it: what each refusal
is, what a server asks of the policy that decides, and how a program built
on the library hands a server a policy of its own, such as one that gives
each token its own markets.

## What a server limits

`serve run` holds what its callers ask of it to limits. Each is set by a
flag or its variable and has a default, so a server started with none of
them set is limited all the same. A request past one is refused with the
protocol's error envelope, whose `limit` names the limit and the value this
server holds it to, for a program to read:

```json
{"error":{"code":"limit_exceeded","message":"1000 jobs wait to run, and this server queues no more than 1000; submit again once one has started, or cancel one","limit":{"name":"max_queued_jobs","value":1000}}}
```

<!-- begin: limits -->
| `limit.name` | Flag | Default | Past it |
| --- | --- | --- | --- |
| `max_span_bars` | `--max-span-bars` | `527040` | A `/v1/candles` range, or a job's, is refused: `400`, `invalid_request`; a rerun's, `409`, `conflict` |
| `max_queued_jobs` | `--max-queued-jobs` | `1000` | A submission is refused: `429`, `limit_exceeded` |
| `max_submissions_per_min` | `--max-submissions-per-min` | `60` | A submission or a rerun is refused: `429`, `rate_limited`, with `Retry-After` |
| `max_history_requests_per_min` | `--max-history-requests-per-min` | `6000` | A request for markets, candles or a segment is refused: `429`, `rate_limited`, with `Retry-After` |
| `max_subscriptions` | `--max-subscriptions` | `16` | A session's `subscribe` is refused in an `error` frame, `limit_exceeded`, and the session goes on |
| `job_cpu_secs` | `--job-cpu-secs` | `600` | The job is stopped, and fails as `invalid_request` |
| `job_memory_mib` | `--job-memory-mib` | `4096` | The job is stopped, and fails as `invalid_request` |
| `job_wall_secs` | `--job-wall-secs` | `1800` | The job is stopped, and fails as `invalid_request` |
<!-- end: limits -->

- **Three codes, by what lifts the refusal.** `invalid_request` is of one
  request that asks for too much: sent again it fails again, so ask for
  less. `limit_exceeded` is of too much held at once: it passes once
  usage drops, which no clock says, so its answer carries no
  `Retry-After`. `rate_limited` is of too many requests in a minute: it
  passes after the seconds its `Retry-After` names.
- **`--job-concurrency` refuses no one.** It is how many jobs run at once;
  the jobs beyond it wait in the queue, and the queue is what
  `--max-queued-jobs` holds. A job counts as queued from its submission
  until it starts or is cancelled, in the store, so a restart forgets
  none.
- **A rate lets a minute's worth through at once,** and from then on one
  more each time a minute's share has gone by: at `60`, sixty at once and
  then one a second. A client that keeps to the rate is never refused,
  and a refused request takes no turn, so asking early costs nothing but
  the answer.
- **Submissions and reruns share one rate,** since each asks for a job;
  an upload, a status, a log, a result and a cancel take no turn.
  Requests for markets, candles and segments share the other, a `HEAD`
  as a `GET`.
- **A request takes its turn before anything of it is read,** whatever it
  is then answered: one refused for what it asks, as `invalid_request`,
  `not_found`, or `forbidden` for its market, has taken its turn like one
  that is answered, and a request past the rate is told of the rate and
  of nothing else.
- **A limit is the server's, counted over every caller it answers.** The
  command line's server knows one token at most, so its limits are that
  token's. A caller without the token takes no turn and is told of no
  limit: its `401` comes first.
- **A session reads its own in its welcome:** `max_subscriptions`, with
  how many stored bars one `subscribe` replays and how long the server
  waits before it pings and closes a silent session, which no flag sets.
- **A job past its CPU time, its memory or its wall-clock time names the
  limit in its failure,** which a job's status shows:
  [worker-isolation.md](worker-isolation.md) says how each is enforced,
  and where.
- **QuantForge's clients wait out a rate.** `backtest --remote`, a `data
  sync` or a `trade run` with `--data-source`, and the Python package's
  client send a request again after the seconds `Retry-After` names, five
  at most, five tries in all, as they do for a busy store's `503`: a
  read, a cancel and an upload, and never a submission, which is refused
  at once in the server's words.

The wire's side of it is the protocol's (`quantforge::protocol`,
"Limits"), where each name is listed with what its value counts.

## The workers' profile

`serve run` starts a worker for each job it runs at once, and
`--worker-profile` says how:

- **`process`**, the default: a process of the server's own user, on its
  machine, which puts its limits and its sandbox on itself. It needs no
  other program, and what it enforces depends on the operating system
  ([worker-isolation.md](worker-isolation.md)).
- **`container`**: a container of its own for each worker, of the image
  `--worker-image` names, started through the command line of the engine
  `--worker-engine` names, `docker` unless told otherwise, on the OCI
  runtime `--worker-runtime` names where one is given. The container has
  no network and a read-only root, and holds the job to `--job-memory-mib`
  and `--job-cpu-secs` from outside, whatever the worker in it enforces
  ([server-deployment.md](server-deployment.md)).

```text
worker_profile: container, docker, image quantforge-worker:0.3
worker_isolation: cpu rlimit, memory cgroup+rlimit, network namespace+seccomp, files namespace+landlock
```

- **Checked before the store is opened.** `--worker-profile container`
  without an image is refused, and so is a setting of the container profile
  given to a server whose workers are processes, by its flag or by its
  variable: it is never ignored, so that a server meant to run its jobs in
  containers does not quietly run them as processes.
- **The engine is asked as the server starts.** An engine that is not on
  the machine, an image it does not hold, or an image whose worker is of
  another build stops `serve run` before it listens, in the engine's own
  words.
- **The engine's client is started with the server's environment, but for
  every `QF_*` variable.** It finds its engine as it does from a shell, by
  `DOCKER_HOST` or its own configuration, and nothing of the server's
  settings leaves the server. No variable of the client's reaches a
  container.
- **`backtest --strategy --python` and `trade run --strategy --python`
  have no such setting**: a command's own worker is a process.

## Bars from another instance

`--data-source <url>`, or `QF_DATA_SOURCE` where the flag is left out, has
`data sync` and `trade run` read a market's bars from another QuantForge
instance's server, a `serve run`, in the exchange's place. An instance that
takes nothing in from an exchange then syncs, and trades, on the bars
another one stores:

```bash
# the instance that takes the market in
quantforge serve run --listen 0.0.0.0:9600 --ingest BTCUSDT:1m
# another one, which trades on its bars, in dry-run
quantforge trade run --symbol BTCUSDT --data-source http://10.0.0.5:9600 --strategy ./my-strategy --python .venv/bin/python
```

The store stays the command's own, on SQLite or PostgreSQL whichever the
server is on: the bars are stored in it as an exchange's are, digit for
digit, and a run's journal beside them.

- **A server serves bars, and is sent nothing of the exchange's.** No
  order and no credential of the exchange's goes to it. The server is
  asked for a market's bars in a range, and learns nothing of the run.
- **A server that takes a token is sent it** with
  `--data-source-token <token>`, or `QF_DATA_SOURCE_TOKEN` where the flag
  is left out: with every request, as `Authorization: Bearer`, and in the
  hello of a session of its stream
  ([who a server answers](#who-a-server-answers)). It is read as
  `--remote-token` is, and is another token: `--remote-token` is no flag
  of these commands, and `QF_REMOTE_TOKEN` is not read by them, so what a
  backtest's server is sent goes to no other. A token goes only over
  `https`, or over `http` to this machine: one that would go otherwise is
  refused before anything is opened, with exit status 1. A server that
  does not know the command's token refuses it at its first request, and
  the command says so in the server's words, with `give the server's
  token with --data-source-token or QF_DATA_SOURCE_TOKEN`. The client is given the server's URL and nothing of its store:
  not its backend, and not its PostgreSQL URL.
- **A user and a password in the URL are the server's own,** as of a proxy
  before it, and go with every request as HTTP Basic authentication. They
  go only over `https`, or over `http` to this machine: a URL that would
  send them to another machine in clear text is refused before anything is
  opened, with exit status 1. They are kept on their way as a token is:
  with either, no redirect is followed, and over `http` no proxy is used.
  A session of `/stream` is sent neither of the two: its hello carries the
  token.
- **The command says which server answered,** on its first line, as in
  `data_source: http://10.0.0.5:9600/ (QuantForge 0.3.0, protocol v1)`,
  without the user and password a URL can carry. A URL that is no server's,
  `http://` or `https://` with a host and no query, is refused before
  anything is opened, with exit status 1 and without being repeated. A
  server that cannot be reached as the command starts fails it, with exit
  status 1, naming `--data-source`.
- **A server that stores no bars of the market yet is said to,** in a
  warning, before a bar is read: a sync then stores none, and a run waits
  for bars that come only once the server takes the market in.
- **A run still reads its market's rules from the exchange,** at
  `--base-url`, before it reads a bar, and again as its orders need them.
  The exchange is asked for no bar.
- **A live run still trades at the exchange,** with the credentials of its
  own command, behind the same gates. Its preview and its question name
  the server after where its orders go, by the flag or by the variable, as
  in `on bars from the QuantForge server at http://10.0.0.5:9600/, which
  nothing checks against the exchange's`. The server is asked nothing
  before the gates are passed.
- **A run polls the server's history,** `/v1/candles`, every `--poll-secs`,
  as it polls an exchange's pages. It opens no session of `/stream`.
- **A server that goes away under a run is waited for.** A poll that fails
  because the server could not be reached, was busy, failed or asked for a
  pause is logged as a warning, `the run could not read its bars`, and the
  run asks again after a wait: a second after the first failure in a row,
  twice as long after each one more, up to a minute, each wait cut at
  random to between half of that and all of it, and never less than
  `--poll-secs`. Once the server answers, the run logs `the run reads its
  bars again` and decides on every bar that closed meanwhile, each once
  and in the order they opened, as a resumed run decides on the bars that
  closed while it was stopped: a dry run fills at each bar's close, and a
  live run sends each order when it decides. A poll that fails counts
  toward `--max-loops`.
- **No bar is decided on at a poll that failed,** whatever the store holds
  by then, of that poll's own pages or of a sync that writes the market
  beside the run: a bar is decided on only once a poll has read the bars up
  to it, so that none is decided on before an earlier one.
- **Nothing else is waited for.** An answer no QuantForge server gives,
  such as a segment that is not the one listed or bars out of their order,
  fails the run, as does a server that is away as the run starts, before
  its strategy does. A run on the exchange's own bars is as it was: a poll
  that fails fails it.
- **A run that is stopped, or killed, is taken up from its journal** with
  `--run-id`, as any run is, on the server's bars or on the exchange's.
- **A sync asks no exchange anything.** `--category` names the line whose
  bars the server is asked for, and a futures line's listing is not read,
  so its `instrument:` lines are not printed and the store need not be
  bound to an environment. `--transport rest` reads the server's history
  again every `--poll-secs`, and ends on a page that fails, as a sync of an
  exchange does. `--transport ws` follows a session of the server's
  `/stream`, reads from its history what the session did not send, and
  waits a server that went away out, as it waits an exchange's stream out
  ([Following a market by its stream](#following-a-market-by-its-stream)).
- **Nothing checks which of an exchange's systems the bars came from.** A
  server's protocol does not say whether it took its bars in from mainnet
  or from a testnet. A run's exchange is held to the environment its store
  is bound to, as ever, and a sync of a server's bars, which asks no
  exchange, is held to no `--base-url`. On a bound store both log a warning
  that nothing checks the server's bars are that environment's: that the
  server takes them in from there is the operator's to see to.

## Following a live run's account

`trade run --mode live` follows its account by the stream on which its
exchange pushes the account's orders, fills and balances, where the
exchange has one, as Binance does. No flag turns it on or off, and it needs
nothing beside the run's credentials: the API key and secret a run signs
its requests by are what it subscribes by. A dry run follows no account.

- **What the stream brings is recorded as it comes.** An order of the run
  is settled by the stream's report that it filled, or by the answer to its
  request, whichever comes first; where the reports that came lack one of
  its fills, the answer, which carries them all, is waited for 2 seconds
  more. Each report moves its order in the order
  journal, an operator's order on the market among them, and each fill, and
  each change of what the account holds of the market's two assets, is a
  row of the run's
  [account log](storage-schema.md#the-account-log). `monitor status` says
  what feeds the run it reports, and what the run knows of its balances.
- **An exit asks the exchange what the account has free, every time.** The
  balances the stream reports are for the account log and `monitor status`
  alone, and size no order: a report may lag a lock, a withdrawal or a sale
  made since, so each exit costs one request, with the stream up as without
  it.
- **Polls stand in for it.** While no stream is up, the run asks the
  exchange at every `--poll-secs` for the orders whose end the journal does
  not hold. It reads the account's latest trades once one of them has
  executed, at the first of these polls, and at the one after a poll that
  failed. Where they list less than an order executed, as a trade may be
  listed late, it reads them once more 2 seconds later. The run goes on
  trading meanwhile, and warns that its stream is down, and why. A
  connection that has not brought the fills of an order 10 seconds after
  it executed, as none brings a fill made before it was up, is given up as
  lost, so that the trades are read for them. What it has ready by then is
  taken first, since the fills may be among it, and at 20 seconds it is
  given up whatever it has ready.
- **The next connection makes up for the gap.** It is opened at once where
  the last one ended in the ordinary way, as each does before the
  exchange's limit of 24 hours, and otherwise after the waits of a
  [market's stream](#following-a-market-by-its-stream). A refusal that the
  next try would meet again, as of an API key the exchange does not take,
  is tried again once every 30 to 60 seconds. Before the run goes by the
  new connection, it reads back the orders that moved meanwhile, the fills
  made and the balances, and records each once; and before it acts on its
  position again, it is
  [compared with its exchange](#comparing-a-live-run-with-its-exchange). It
  reads the fills from the account's latest 1,000 trades on the market:
  where those do not reach back to what the run has logged, it warns, and
  `monitor status` says since when fills may be missing, `fill_gap:`. It
  says so as well once two reads in a row have listed less than an order
  executed. Only a connection's row in the log says either, so what a poll
  found is reported once the next connection is up, and a run that ends
  before that has only warned. That report goes by the newest 10,000 rows of
  what fed the run: with more of them it says `or earlier` after the time,
  or `unknown` where none of those says so.
- **The run waits for it twice.** A run asks for its first bars once its
  stream is up, or has failed to come up, or after 15 seconds; and it ends
  once the fills of its last order are recorded, or given up after a second
  read of the account's trades, or after 5 seconds. Ctrl-C
  ends either wait, where it comes during that wait.
- **The stream's host** is the one that serves the WebSocket API of the
  host `--base-url` names, and the connection goes to it directly, through
  no proxy ([below](#environment-variables-quantforge-does-not-own)). A run
  on a machine that does not let it through trades on polls:

  | `--base-url` host | WebSocket API |
  | --- | --- |
  | `api.binance.com`, or any other host under `binance.com` | `wss://ws-api.binance.com/ws-api/v3` |
  | `testnet.binance.vision`, the Spot testnet | `wss://ws-api.testnet.binance.vision/ws-api/v3` |
  | `demo-api.binance.com`, the demo exchange | `wss://demo-ws-api.binance.com/ws-api/v3` |
  | any host under `binance.us` | `wss://ws-api.binance.us/ws-api/v3` |
  | any other host, such as a stand-in of your own | the same host and port, `http` read as `ws` and `https` as `wss`, with `ws-api/v3` added to its path |

- **No log shows a credential.** What subscribes the run carries its API
  key and a signature, so what goes over a WebSocket connection is printed
  at no `--log-level`, `trace` included. That is the binary's doing: a
  program of your own that follows an account through the library has to
  keep the `trace` records of `tungstenite`, which hold each frame whole,
  out of its logs.

## Comparing a live run with its exchange

`trade run --mode live` compares what its journal holds with what the
exchange has before its strategy is asked anything, and again where the two
may have parted since: once its stream is back after the run went on
without it, and once an order of the run has executed that this process did
not send, such as a `trade close` beside it. No flag turns that on or off,
and it sends no order and cancels none. A dry run is not compared.

- **What can mean one thing only is mended.** A run killed between an order
  and the record of it finds the order by its client ID as it starts again:
  it holds what the order bought, or records what it sold and the trade it
  closed, and sends no second one. What became of an operator's order that
  the journal still has as open is recorded, and the run goes on.
- **Anything else ends the run**, with exit status 1 and nothing sent. The
  error says what differs and what settles it: an order open at the
  exchange that the journal does not hold, one of the run's own that does
  not end, a sell since the run's entry that the journal does not hold, or a
  position that the run's orders do not add up to or the account does not
  cover. Trading by hand on the market of a live run, in its account, ends
  the run in this way at its next start or reconnect.
- **An order still on its way is waited for** until 30 seconds after its
  request, which is how long an exchange may take to list it. Ctrl-C ends
  the wait, where it comes during it.
- **`monitor status` and `monitor watch` say where the two stand now**, as
  `reconciliation:`, and what the run itself last came to, as
  `last_reconciliation:`. They wait for nothing and change nothing.

[reconciliation.md](reconciliation.md) lists each difference, what comes of
it and what settles it.

## Stopping a command

`trade run`, `data sync`, `monitor watch` and `trade close` listen for
Ctrl-C and, on Unix, for SIGTERM, which service managers and container
runtimes send, from before their first request until they end: from then
on neither signal ends the process where it stands. Each acts on one at its
next check, where nothing it began is under way:

- **`trade run`** checks before the next bar it would hand its strategy,
  the warm-up's among them, before a poll's next request, between two
  pages of the bars it fetches, and in its sleep, which ends at once, as a
  live run's wait for its [account's stream](#following-a-live-runs-account)
  does. The bar in hand is finished first, with its order and its record; an
  order that waits for the run to be [compared with its
  exchange](reconciliation.md#when-a-run-is-compared) is not sent, and its
  bar is left for the run to decide on as it starts again.
  The strategy is then asked to finish, the run is recorded as `stopped`,
  and the summary is printed, with exit status 0. A live run stopped before
  its first comparison is done never starts its strategy, and does not
  ask it to finish. Where the store does not take the record of a stop, this
  one or one after `--max-loops`, its refusal is the run's failure: the
  command exits with status 1 and the store's error, the run is recorded as
  `failed` where the store takes that, and a live run with a position open
  says what it holds, as any failed live run does
  ([below](#python-strategies-in-trade-run)); the run's record holds every
  fill it made either way. A new run stopped before it decided on its first
  bar enters nothing and records no bar, and starts as a new run does when
  it is resumed.
- **A wait for the store** that cannot take what a filled order left, in
  `trade run` and `trade close`, ends on a signal that comes while it
  waits: the command then fails naming the order, which its journal does
  not hold, with exit status 1. One that came before the wait began, while
  the order was on its way, does not end it: the fill is recorded first. A
  second signal stops nothing the first did not: it ends such a wait, as
  any signal does, and never the process.
- **`data sync`** stops between two pages, with what it stored, and with
  `--transport ws` also as it waits for the stream's next candle, for a
  connection to open, or before it connects again: the pass in hand packs
  its segments and the summary is printed, with exit status 0.
- **`monitor watch`** stops once the report in hand is printed, with exit
  status 0.
- **`trade close`** stopped before its sell is sent sends nothing, and
  exits with status 1, saying `interrupted before the sell was sent; no
  order sent`. Once the sell is sent it is recorded before the command
  ends.
- **A strategy's callback that has not answered** is ended by the signal
  as well, in dry-run and in live mode, and its run then fails
  ([below](#python-strategies-in-trade-run)).

`serve run` stops on the same two signals in a way of its own: it finishes
the requests in progress, closes the sessions of `/stream`, stops taking
its `--ingest` markets in once the page or the bar in hand is stored, and
fails the jobs that run. A process killed with
SIGKILL, or by the loss of its machine, ends where it stands: a live
order's fill that was not recorded yet is then missing from its run's
journal ([storage-durability.md](storage-durability.md#retrying)).

## Local Python backtests

`backtest --strategy <path> --python <interpreter>` runs a Python strategy
over the candles the selected store holds, SQLite or PostgreSQL, and prints
its report. The strategy runs in a worker process of
the command's own: the interpreter `--python` names, running the worker of
the `quantforge-py` installed beside it, which is the worker `serve run
--job-python` starts for each of its jobs
([python-worker.md](python-worker.md#a-run-by-the-command-line)). The
`quantforge` binary links no Python: every build runs a strategy this way,
the SQLite-only build among them, and a machine with no Python runs
everything but a strategy.

- **The interpreter.** `--python`, or `QF_PYTHON` where the flag is left
  out, names the interpreter of an environment that holds `quantforge-py`
  built from this release, and the packages the strategy imports, NumPy and
  pandas among the ones a bundle may. Nothing is looked for on `PATH`. A run
  that names none, or a path that is no file, is refused before the store
  is opened; an interpreter that holds no such package, or one of another
  release, is named when its worker fails to start, with what to install.
- **The bundle** is the one `--remote` uploads of the same flags, under
  the same code hash: a directory with its own `quantforge.toml` as it is,
  or a `.py` file, or a directory without one, beside a manifest written
  from `--entry` and `--params`, whose `python` is the interpreter's and
  whose `engine` is `==` this build's version. A manifest of the bundle's
  own is held to the worker's runtime, each refusal said: another Python,
  an engine this build is not, a package the runtime does not offer.
- **The candles.** `--start` and `--end` are a window over the stored
  candles. A window that holds none fails with `no candles provided`, before
  any worker starts.
- **The output.** `runtime:` is what the worker offers, as `serve run`
  prints `job_runtime:`, and `worker_isolation:` what it enforces on
  itself. `range:` is the first and the last bar read, and `bundle:` the
  bundle's code hash and size. Then what the strategy writes as it runs:
  `log:` lines, with the level before the text unless it is `info`, each
  control character written out and a line longer than 8 KiB cut, saying
  by how much; and `progress:` at most once a tenth of the bars. Then the
  report, whose first line names the strategy by its entry, as in
  `strategy: crossover.py:Crossover`.
- **A strategy never waits for whoever reads the output.** The command
  holds what the strategy wrote until it is printed, 100,000 lines and
  16 MiB of it. A strategy that writes further ahead than that, of a
  terminal that scrolls slower than it writes or of a pipe that is read
  late, has the oldest lines left out, and the command says how many:
  `log: [N earlier lines left out: the strategy wrote them faster than
  they could be printed]`. The report is read from the run's result, and
  is whole whatever the log left out.
- **Limits and sandbox.** The run has no limit on its CPU time, its memory
  or how long it takes. Its sandbox is a server's worker's: on Linux the
  strategy opens no socket, starts no process and reads no file outside
  its scratch directory, where the copy of its bundle is, but its
  interpreter's own; and the worker is handed the candles and nothing else
  of this process, no store, no URL and no credential
  ([worker-isolation.md](worker-isolation.md)). A strategy that runs here
  runs as a server's job.
- **Failures.** A strategy that raises, an import a bundle may not make,
  and a class its parameters cannot build end the run with `the backtest
  failed:` and the message a server's job would fail with, the traceback
  printed before it as `log: error:` lines; the exit status is 1.
- **Ctrl-C** stops the run and its worker, and the command exits with
  status 1. While the worker starts, ten seconds at the most, it waits for
  the worker to be ready and stops the run before any of the strategy has
  run. A run that ended as Ctrl-C came is reported as it ended. A worker
  that runs a strategy is stopped whoever reads the output; the command
  itself ends when what it was writing has been taken, so an output that
  is full and that nobody reads, a pager left where it stands, holds the
  command, never a strategy that runs, until it is read on or closed. An
  output that was full before the run began holds the worker too, ready
  and handed nothing, until the command's first lines are taken
  ([python-worker.md](python-worker.md#a-run-by-the-command-line)).
- **An output that can no longer be written**, a pipe whose reader has
  gone, as `head` leaves one, stops the run and its worker as Ctrl-C does,
  where a run without limits would go on unread: the command says `the
  run's output could not be written, and the run was stopped`, and exits
  with status 1.

## Python strategies in trade run

`trade run --strategy <path> --python <interpreter>` runs the bot on a
Python strategy: real candles, synced into the
selected store, SQLite or PostgreSQL, as they close, and no order sent
unless the run is a live one. The engine is the command's own: it syncs and
reads the bars, asks the strategy for a decision on each closed one, sends
the orders of a live run, and journals what it does. The strategy runs in a
worker process of the command's own, the interpreter `--python` names, which
the engine asks one callback at a time: the worker is handed each bar and
the engine's position, and answers what the strategy decided
([python-worker.md](python-worker.md#a-trade-run-by-the-command-line)).

- **Dry-run is the default, and live mode has its gates.** With `--mode
  live` and without `--yes`, a script gets the preview, exit status 0 and
  nothing started, and a terminal is asked for a typed `yes`; confirmed, a
  run without credentials is refused. The preview and the question name the
  strategy by its entry, as in `would run strategy crossover.py:Crossover on
  binance_spot BTCUSDT 1m`. Every flag is checked and the interpreter named
  before either, and no worker starts until both are passed. A live run's
  store has to keep its commits ([Durable commits](#durable-commits)).
- **The strategy is read once, before the gates.** The files a run is
  handed are the ones the command read as it started, and checked, and
  named in the preview and the question: a directory or a file changed
  while the question waits is not what a typed `yes` starts. That holds
  for `backtest --strategy` too.
- **Without a sandbox, the gates say so.** On every system but Linux the
  strategy's worker has no sandbox, and on Linux it has none where the
  kernel has no Landlock, or has it switched off, or where this build has
  no seccomp filter for the CPU. Each is known before a worker starts: on
  Linux the command asks the kernel, and restricts nothing by asking. The
  preview and the question of a live run then add one line, before the
  operator confirms, `note: the strategy's worker is not sandboxed on this
  system: the strategy reaches what its user reaches, which can include
  the exchange credentials; trade live only with a strategy you trust with
  the account`. A guard that a kernel refuses only as a worker puts it on
  is known once the worker has started, and a live run warns then (below).
- **Orders are the engine's, in either mode.** The strategy answers a
  position, or nothing. A live run's engine sizes each order from
  `--quote-order-qty` and the exchange's rules, signs it, sends it, and
  records its fill before the strategy is asked anything more. The
  credentials stay in the command: the worker is handed none, and sends
  nothing.
- **The interpreter and the bundle** are a local backtest's
  ([above](#local-python-backtests)): `--python` or `QF_PYTHON`, an
  environment that holds `quantforge-py` of this release; and the bundle
  `backtest --strategy` runs of the same flags, under the same code hash.
  A run that names no interpreter, or a path that is no file, is refused
  before the store is opened.
- **What the run records.** A run is recorded under its strategy's entry,
  such as `crossover.py:Crossover`, which is the name `--entry`
  finds it by, for `trade close`, `monitor status` and `monitor watch`,
  and with the bundle as its configuration: its entry, its parameters and
  its code hash. `--run-id` resumes a run only under the bundle that
  started it: other parameters, or other code under the same entry, are
  refused, `refusing to resume so its position is not driven by different
  code or parameters`. A `.py` file run from the flags is bundled beside a
  manifest written for this release's engine and the interpreter's Python,
  so an upgrade of either gives it another code hash, and `--run-id` then
  refuses its run: start a new one. A directory keeps the hash of its own
  `quantforge.toml` and files. A live run is also held to the mode, the
  environment and the API key it was recorded with, as every live run is.
- **The strategy's state** is the Python object's, kept in the worker for
  as long as the command runs. A command started again starts a new
  worker, and the warm-up builds the state anew: the last
  `--bootstrap-bars` stored bars up to the last one the run had decided
  on are replayed through the strategy, and each bar that closed while
  the run was stopped is then handed to it once, as the run decides on
  it.
- **The output.** `runtime:`, `worker_isolation:` and `bundle:`, as a local
  backtest prints them, and `strategy:`, the entry the run is recorded
  under. Then what the strategy writes, as `log:` lines, with every control
  character written out: what a callback writes as it comes, a line without
  its end when the callback that wrote it returns, and what a thread of the
  strategy's own writes between two callbacks with the next one. Then the
  summary every run prints, from `run_id:` on.
- **Limits and sandbox.** No limit on the worker's CPU time, its memory or
  how long it runs, and a server's worker's sandbox: on Linux the strategy
  opens no socket, starts no process and reads no file outside its scratch
  directory but its interpreter's own. Where a guard does not hold, as on
  macOS and Windows, `worker_isolation:` says so and the run goes on, as a
  local backtest does: the strategy then reaches what its user reaches
  ([worker-isolation.md](worker-isolation.md#what-each-operating-system-enforces)).
  A live run says so in a warning as well, before its strategy is handed
  anything: `the strategy's worker is not sandboxed on this system: its
  network guard or its file guard does not hold, so the strategy reaches
  what its user reaches, which can include the exchange credentials this
  run trades with; trade live only with a strategy you trust with the
  account`. The worker is handed each bar and nothing else of the
  command's: no store, no URL, and no credential, of a database or of an
  exchange.
- **Failures.** A strategy that raises fails its run: the traceback is
  printed as `log: error:` lines, the command exits with status 1 and the
  message a job would fail with, the run is recorded as `failed` with that
  message, and the bar it failed on is left for a restart. A strategy that
  cannot be built, an import a bundle may not make among the reasons, ends
  the command before any run is recorded or the exchange is asked.
- **A live run that fails holds what it holds.** The engine sends nothing
  more once a run has failed, and never an exit of its own: a position
  stays at the exchange and in the run's record, and a warning names the
  run, the quantity and the command that sells it, ``the run failed with a
  position open, and sends no further order: the position stays as it is
  until `trade close --symbol <symbol> --run-id <run id>` sells it or the
  run is resumed``. That holds for any failure of a live run from its
  first request on: a strategy that raises, a
  worker that stops, Ctrl-C while a callback has not answered, an exchange
  that refuses, a store that does not take the record of the run's stop.
  Where the store does not take the failure either, its record of the run
  is the one of before, and of before a fill it did not take, and
  `trade close` and a resume act on the record: the warning then names
  neither, only the status that reports the run beside the account,
  ``the run failed with a position open, and sends no further order, but
  the store did not take the run as it failed: its record may not hold
  this position, so reconcile the two with `monitor status --symbol
  <symbol> --run-id <run id>` before `trade close` or a resume acts on the
  record``. Nor does a run that ended because it and its exchange
  [differ](#comparing-a-live-run-with-its-exchange) name either, since it
  would end so again: ``the run halted with a position open, and sends no
  further order: settle first what its journal and the exchange differ in,
  which `monitor status --symbol <symbol> --run-id <run id>` lists as it
  stands``. The command, as the first warning writes it out, shows what it
  would sell, and with `--yes` sells it and records the trade. It names the
  run by its ID on purpose, as the status the other two write out does:
  `--entry <entry>` finds the latest run of the strategy on the
  market, which a run started since, a dry run among them, would be.
  `trade run --run-id` takes the run up again under the bundle that
  started it, which a strategy that was mended no longer is: close its
  run, and start a new one.
- **Ctrl-C**, or SIGTERM, that comes while no callback waits stops the run
  as it stops any ([above](#stopping-a-command)): the strategy is asked to
  finish, the run is recorded as `stopped`, and the summary is printed.
  While a callback has not answered, it stops the worker, and the run fails
  as interrupted, with exit status 1, the bar left for a restart. That
  holds for `on_finish` too: the signal that stopped the run is not that
  callback's, and a strategy that does not answer it is ended by a second.
  An output that is full and that nobody reads, a pager left where it
  stands, holds the command where it writes, and the signal with it, until
  it is read on or closed
  ([python-worker.md](python-worker.md#a-trade-run-by-the-command-line)).

## Remote backtests

`backtest --remote <url> --strategy <path>` runs a Python strategy bundle
on a QuantForge server and prints the report a local run prints. The
client asks the server, in order, which protocol versions it speaks
(`GET /version`), what its workers run bundles on (`GET /v1/runtime`), and
which bars it stores of the market (`GET /v1/markets`); then it uploads
the bundle under the code hash it computed, submits the job, follows the
job's log, and downloads the result, checking each file against the size
and hash the server listed. Every flag is parsed and the bundle checked
against the [bundle spec](bundle-spec.md) before the first request.

- **The bundle.** A directory with its own `quantforge.toml` is bundled as
  it is, and `--entry` and `--params` are refused beside it. A `.py` file,
  or a directory without one, is bundled beside a manifest written from
  `--entry` and `--params`, whose `python` is the server's and whose
  `engine` is `==` this build's version, so the server runs the engine a
  local run would; a server running another engine refuses it, saying so.
- **The candles.** `--start` and `--end` mean what they mean locally: the
  bars the server stores between them, each one left out reaching the
  first or the last stored bar. A window outside the bars the server stores
  is refused before anything is uploaded; one that falls in a gap between
  them fails its job, with the server's message, as a local run over no
  candles fails.
- **The output.** `remote:`, `range:`, `bundle:` and `job_id:` come first,
  then the job's log as it runs: `log:` lines, with the level before the
  text unless it is `info`, and `progress:` at most once a tenth of the
  bars. Then `state:` and the report, whose first line names the strategy
  by its entry, as in `strategy: crossover.py:Crossover`, since the server
  keeps no strategy name with a job; every other line is the local report's.
- **Leaving.** `--no-wait` prints `job_id:` and leaves. Ctrl-C while the log
  is followed leaves too, and the job keeps running: `quantforge backtest
  jobs status <job id> --remote <url>` prints where it stands and, once it
  has succeeded, the report, with the strategy named by its bundle's code
  hash; `--follow` follows its log to its end first.
- **Failures.** A server that cannot be reached, that is not QuantForge,
  or that speaks no protocol version this build speaks is named as such;
  a refusal prints the server's own message word for word, and a job that
  failed prints its error; each exits with status 1.
- **The token.** A server started with `--server-token` answers a run that
  sends the same token with `--remote-token`, or `QF_REMOTE_TOKEN`
  ([who a server answers](#who-a-server-answers)). One it does not know is
  refused at the run's first request, in the server's words, with `give
  the server's token with --remote-token or QF_REMOTE_TOKEN`.

**The Python package's client takes the same token by the same rule:** its
`token` argument, or `QF_REMOTE_TOKEN` where the argument is left out, sent
only over `https`, or over `http` to this machine
([python-client.md](python-client.md)). It differs from the command line in
three things: it reads no proxy from the environment, it follows no
redirect whether it has a token or not, and it refuses a URL that carries a
user name or a password.

**It submits a job as `backtest --remote` does:**
`client.backtest.submit` asks the server the same questions in the same
order, builds and checks the bundle with the same code, and writes a
manifest with the same writer, so the same files, entry and parameters make
the same bundle from either, under the same code hash. `start` and `end`
mean there what `--start` and `--end` mean here
([python-bundles.md](python-bundles.md)).

**And it follows a job as `backtest --remote` does:** its log over the
stream the log route offers, and a page at a time from the last line given
wherever the stream stops, and its result with each downloaded file held to
the size and the hash the job lists and read by the same strict reader. It
differs in two things: it asks for the stream over `https` as over `http`,
where the command line reads pages over `https`, and it downloads a table,
the equity curve among them, when its caller asks for it, where the command
line downloads the trades and leaves the curve on the server
([python-jobs.md](python-jobs.md)).

## Environment variables QuantForge does not own

These are conventions shared across Rust and Unix tools, read by dependencies
with no QuantForge-specific meaning, so they have no flags:

| Variable | Read by | Effect |
| --- | --- | --- |
| `NO_COLOR` | tracing-subscriber, clap | set and non-empty, removes ANSI colors; log lines carry them only when stdout is a terminal, so a log in a file, a journal or a container's is plain whatever this says |
| `CLICOLOR`, `CLICOLOR_FORCE`, `TERM`, `CI` | clap | color choice for help and usage errors |
| `HTTPS_PROXY`, `HTTP_PROXY`, `ALL_PROXY`, `NO_PROXY`, and their lowercase forms | reqwest | route exchange requests, `--remote` requests and `--data-source` requests through a proxy; all of them are ignored when `REQUEST_METHOD` is set, as under CGI; the candle stream of `data sync --transport ws` and the account stream of a live `trade run` connect directly, through none of them |
| `RUST_BACKTRACE`, `RUST_LIB_BACKTRACE` | Rust standard library, anyhow | add backtraces to panics and error reports |
| `TOKIO_WORKER_THREADS` | tokio | async runtime worker threads; a value that is not a positive integer makes QuantForge panic at startup |
| `SQLITE_TMPDIR`, `TMPDIR` | SQLite | directory for SQLite's temporary files |
| `TMPDIR`; `TMP`, `TEMP` on Windows | Rust standard library | where `serve run` makes the directory that holds its job workers' scratch directories, and `backtest --strategy --python` its own worker's |
| `SSL_CERT_FILE`, `SSL_CERT_DIR` | rustls-native-certs | replace the system's trust store for PostgreSQL's TLS |

`RUST_LOG` is not read: the log filter comes only from `--log-level` or
`QF_LOG`.

## The command line as data

[`cli.json`](cli.json) is the command line for a program to read: every
command, flag, variable, default and possible value of the version it comes
with. It is generated from the parser, and tests hold it to the parser and to
what `--help` prints, so it is never edited by hand.

`format` is `1`: refuse a format you do not know. `commands` lists the
commands in the order `--help` lists them, each before its own subcommands.
Every key below is always there, with `null` or an empty list where there is
nothing to say.

| Key of a command | Holds |
| --- | --- |
| `path` | its name as it is typed: `quantforge data sync`, or `quantforge` for the program itself |
| `summary` | the line its `--help` begins with |
| `usage` | the forms it is typed in, as `--help` gives them after `Usage:`; a command such as `backtest`, which runs alone and holds others, has two |
| `arguments` | its flags and positional arguments; those with `global` are listed under `quantforge` alone |

| Key of an argument | Holds |
| --- | --- |
| `long`, `short` | its flag, as in `--symbol`, and its one-letter form, as in `-h`; a positional argument has neither |
| `value_name` | what `--help` calls its value; `null` for a flag that takes none |
| `env` | the variable read where the flag is absent |
| `default` | the value it has where nothing gives one, as it would be typed; `"false"` for a flag that takes none, but for `--help` and `--version` |
| `possible_values` | the values it takes, where the parser knows them all; an empty list says nothing about which are refused |
| `required` | whether the parser refuses the command without it. Of flags of which one has to be given, as `trade close` needs `--entry` or `--run-id`, none is `required` by itself, and `usage` shows them together |
| `repeatable` | whether it may be given again, each time with one value more, as `serve run --ingest` is for each market; any other flag given twice is refused |
| `value_delimiter` | the character that parts several values given at once, in the flag's value and in its variable, as the comma of `--ingest BTCUSDT:1m,ETHUSDT:1m`; `null` where a value is one value |
| `global` | whether every command takes it, on either side of the command's name |
| `help_heading` | the section of `--help` it is listed in; `null` for `Options` and `Arguments` |
| `help` | its text in `--help`, without the variable, the default and the possible values that `--help` adds to it |

A flag that needs another, as `--no-wait` needs `--remote`, or excludes one is
not marked as such. Hidden commands and arguments are left out, and so is the
`help` command that the parser gives every command with subcommands:
`quantforge help data sync` prints what `quantforge data sync --help` prints.
