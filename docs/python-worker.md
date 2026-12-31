# The Python worker

`quantforge serve run --job-python <path>` runs each backtest job's
[strategy bundle](bundle-spec.md) in a worker that is the Python interpreter
at `<path>`. The worker runs the bundle's strategy in the same engine,
through the same `quantforge_py` bindings, that `run_backtest` uses on a
user's machine: a bundle that runs locally runs on the server, and makes
the same trades. `quantforge backtest --strategy <path> --python
<interpreter>` runs a strategy in the same worker on the machine the
command runs on, with the command in the server's place
([a run by the command line](#a-run-by-the-command-line)), and `quantforge
trade run --strategy <path> --python <interpreter>` starts one for the
strategy of the bot, in dry-run or in live mode, whose engine stays in the
command
([a trade run by the command line](#a-trade-run-by-the-command-line)). This
page says what a worker's host needs, how a job runs, what a bundle may
import, what a job's log holds, how a job fails, and what a worker keeps
from its server. [worker-isolation.md](worker-isolation.md) is the process
every worker runs in, its limits and its sandbox.

## The environment

The interpreter `--job-python` names (`QF_JOB_PYTHON`) is the
environment's: a virtualenv's `bin/python`, say, where are installed

- `quantforge-py`, built from the same release as the server: a worker is
  the package's own module `quantforge_py._worker`, and a server speaks
  only to workers of its own build, so a worker of another release refuses
  the server as it starts, and `serve run` stops before it listens;
- the packages bundles may import, each at the one version the server
  offers. This release allows NumPy and pandas:

```bash
python3.12 -m venv /srv/quantforge-jobs
# The package's wheel of the server's release, as CI builds it (docs/ci.md),
# and one version of each package bundles may import.
/srv/quantforge-jobs/bin/pip install quantforge_py-*.whl "numpy==2.3.5" "pandas==2.3.3"
quantforge serve run --job-python /srv/quantforge-jobs/bin/python
```

Each worker says, as it starts, what it offers: its Python, `MAJOR.MINOR`;
the engine it was built with; and each package of the allowlist its
environment holds, at the version installed. `serve run` prints it before
it listens:

```text
job_runtime: python 3.12, engine 0.3.0, numpy 2.3.5, pandas 2.3.3
```

Every bundle is admitted against that runtime as it is uploaded, as a job
of it is submitted, and as the job starts ([bundle-spec.md](bundle-spec.md#admission)):
a manifest whose `python` is another version, whose `engine` refuses the
server's, or whose `deps` name a package the server does not offer, or
another version of one, is refused with every reason, before anything
runs. Without `--job-python`, `job_runtime: none`: the server stores
bundles and queues jobs, and fails each job as it starts, `unavailable`.

A package installed beside the allowed ones, such as pandas' own
dependencies or pip, is no package a bundle may import, and so is no part
of the runtime.

A server started with `--worker-profile container` runs each worker in a
container, and its environment is the image's: `--job-python` then names
the interpreter by its path in the image, such as `/opt/venv/bin/python`,
and no file of the server's machine is looked for
([server-deployment.md](server-deployment.md#the-images)). Everything else
on this page holds there as it is written.

## How a job runs

1. **Ahead of the job**, the server starts the worker: the interpreter,
   with `quantforge_py` loaded. The worker closes every descriptor the
   server gave it but its pipes, moves its frames off standard output,
   reads its setup, and readies the environment: it finds what it offers,
   reads what the environment installs, which the rules below are made of,
   and imports NumPy, where it offers it, so that a job that uses NumPy
   finds it loaded. Then it puts its limits and its sandbox on itself and
   says it is ready.
2. **The job** comes over standard input with its candles, which the
   server read from its store. Its bundle's files are in `bundle/` in the
   worker's scratch directory.
3. **The bundle's root** becomes the worker's working directory, so a
   strategy reads its own files by their paths in the bundle, and goes
   first on the import path. A module of the bundle named like one the
   server's Python already has, of the standard library or of an installed
   package, is refused: it would stand in for the server's own wherever
   that is imported, or, where that is loaded already, never be imported
   at all.
4. **The entry's module is imported**, its imports held to the rules
   below, and the entry's class is taken from it. It must be a class
   derived from `quantforge_py.Strategy`.
5. **The class is built** from the manifest's `params`, as keyword
   arguments: `Crossover(fast=20, slow=50)` for `fast = 20` and
   `slow = 50`. A value reaches it as JSON does: an `int`, a `float`, a
   `str`, a `bool`, a `list` or a `dict`.
6. **The engine runs the strategy** over the candles, on the worker's main
   thread, which stays attached to Python throughout, exactly as
   `run_backtest` runs one: the same adapter, each callback handed a fresh
   `StrategyContext` and `Candle`, every amount a `decimal.Decimal`. The
   job's progress is said as its bars go by.
7. **A run that ends** sends its trades, its equity curve and its summary as
   rows, which the server checks and writes as the job's three
   [result files](result-spec.md). Then the server kills the worker, and
   starts another for the next job.

### Alike on every machine

What a strategy computes depends on its bars and its own state alone, and
the worker leaves nothing else to chance:

- every `str` hashes the same on every run (`PYTHONHASHSEED=0`), so a set
  of them is gone through in the same order;
- NumPy's linear algebra runs on one thread (`OPENBLAS_NUM_THREADS`,
  `OMP_NUM_THREADS` and `MKL_NUM_THREADS` are `1`), adding a sum up in one
  order whatever the machine's cores, and starting no thread before the
  sandbox;
- Python runs in UTF-8 mode (`-X utf8`), so a bundle reads its files alike
  everywhere.

A worker writes no bytecode (`-B`), has neither the user's site-packages
(`-s`) nor its working directory (`-P`) on its import path, and writes
Python's traceback to its standard error if it crashes
(`-X faulthandler`).

A rerun counts on all of this. Before a job runs, a server records its
bars, its bundle and the engine, Python and packages that run it, as the
job's provenance. `POST /v1/backtests/{job_id}/rerun` runs a succeeded job
from that record, on the server's runtime as it is then, which may be a
later one that the bundle's manifest still admits, and compares the result
files with the job's: the verdict is `verified` when the rerun produced the
job's files and no other, each with the hash the job recorded. Otherwise
the report lists each file that differs, with the first value that differs
in it when both runs produced it, or says why the rerun failed
([the protocol](../src/protocol/jobs/mod.rs) says how). What a strategy
takes from outside its bars and its state, such as `random` without a seed
of its own or the clock, can change its result from one run to the next.

## What a bundle may import

A bundle's own code may import

- the standard library;
- its own modules;
- `quantforge_py`;
- each package its manifest's `deps` declares, which the server offers, or
  the bundle would not have been admitted.

Any other import its code asks for fails with an `ImportError` that says
what to do. It names the runtime, which is the server's workers' for a
job and the worker's of `--python` for a run by the command line:

| The import | Its refusal |
| --- | --- |
| A package the runtime offers, which the manifest does not declare | `the bundle imports pandas, which its manifest does not declare: add pandas = "2.3.3" to [deps] in quantforge.toml` |
| Anything else, installed or not | `the bundle imports requests, which this runtime does not offer: a bundle imports the standard library, its own modules, quantforge_py and the packages its manifest declares, and this runtime offers numpy 2.3.5, pandas 2.3.3` |

The rules hold for an `import` statement, for `importlib.import_module`,
for a module NumPy's import already loaded ahead of the job, and for what
`quantforge_py` imports for the bundle, as `CandleBatch.to_numpy` imports
NumPy: a bundle that uses NumPy declares it. What the standard library and
the packages a bundle may import go on to import is their own: pandas'
dependencies are pandas' to import.

**What a bundle imports is not all it may use.** On Linux, where the
worker's sandbox holds, a job starts no process and opens no socket: the
standard library's `subprocess` and `multiprocessing` fail there with
`PermissionError`, and so does an `asyncio` event loop, which makes a pair
of sockets for itself. Threads start as anywhere
([worker-isolation.md](worker-isolation.md#what-each-operating-system-enforces)).

**The rules are best effort.** Code that goes around Python's import system,
or reads modules out of `sys.modules`, is not stopped by them. The boundary
is the worker's process and its sandbox
([worker-isolation.md](worker-isolation.md)), and a bundle is taken for
code that means harm on the far side of it: the
[threat model](security/remote-execution.md) says what stops such a bundle
on each system, and what does not.

## What a job's log holds

What a strategy writes is its job's log, a line at a time, as clients read
it from the logs route ([the job protocol](../src/protocol/jobs/mod.rs)):

| Written to | Level |
| --- | --- |
| Standard output: `print` | `info` |
| Standard error, where `logging`'s default handler and `warnings` write too | `warning` |
| A failure's traceback | `error` |

A line waits for its end, or for the job's; one longer than 64 KiB is said
in pieces. A read of standard input reads nothing: a worker's own standard
streams carry its frames, and what anything else writes to standard output,
a process the job starts or a library's own C code, goes to the worker's
standard error, which the server keeps the end of for a worker that stops.

## How a job fails

Every failure of the bundle's is `invalid_request`, its message naming what
failed, and its traceback, where it has one, is in the job's log, written as
Python writes one: the bundle's own frames, its files named by their paths
in the bundle, and the frames of the libraries it called, without the
runtime's own.

| What failed | The job's message |
| --- | --- |
| An import the rules refuse, or the entry's module raising as it is imported | `the bundle's strategy.py could not be imported: ImportError: …; its traceback is in the job's log` |
| No such class in the entry's module | `the bundle's strategy.py has no MyStrategy` |
| A class not derived from `quantforge_py.Strategy` | `MyStrategy in the bundle's strategy.py is not a strategy: make it a class derived from quantforge_py.Strategy` |
| The class refusing the bundle's `params` | `MyStrategy could not be built from the bundle's params: TypeError: …; its traceback is in the job's log` |
| A module of the bundle named like one the runtime's Python has | `the bundle's module json has the name of a module this runtime's Python already has: rename it` |
| A callback raising | `the strategy "MyStrategy" failed in on_bar, at the bar that opened at 1767269400000: ZeroDivisionError: division by zero; its traceback is in the job's log` |

A run the engine refuses, a market that is not Spot or a range with no
candles, fails in the engine's words, as every backtest job does; a limit a
job runs into and a worker that crashes, as
[worker-isolation.md](worker-isolation.md#how-a-job-ends) says.

## What a worker keeps from its server

Nothing of the store. The server reads every candle a job runs on and
writes how it ended; a worker gets its job and its candles over a pipe:

- **Its environment** holds its scratch directory as its temporary
  directory, the four variables above that make a run alike everywhere,
  and nothing of the server's: no store, no URL, no credential. On Windows
  it holds `SYSTEMROOT` too, where Windows' own libraries find themselves.
- **Its descriptors** are its three pipes alone: it closes every other one
  it was given before it reads its setup.
- **Its files**, where the sandbox confines them, are its scratch directory,
  and, to read and never change, the directories its interpreter reads its
  own files from (its installation, its environment and its import path)
  and the system's libraries (`/lib`, `/lib64`, `/usr/lib`, `/usr/lib64`,
  `/usr/local/lib`).
- **One job each:** a worker is killed once its job ends, and the next job
  has a fresh one, so nothing one job leaves in memory or on disk reaches
  another.

A job's parameters, its traceback and its log hold what the bundle and its
strategy put there and nothing else. What a strategy fails with is its to
word, at any length: a job's failure keeps the first 8 KiB of it and says
how much it left out, and the whole of it is in the traceback, within the
log's own limits.

## One runtime for every host

The runtime is one path, which every host that runs a bundle takes: the
bundle's strategy imported, held to the rules and built
(`quantforge_py/_runtime.py`), then driven by the engine through the
adapter, and a failure worded with its traceback (`quantforge-py/src/runtime.rs`).
It runs in the worker (`quantforge-py/src/worker.rs`), and the worker has
three hosts: a server, which starts one for each job, and the command line
twice, which starts one for a backtest of its own and one for the strategy
of a trade run. For a job the engine runs in the worker, over the candles
the job came with; for a trade run the engine is the command's, and the
worker answers one callback of the strategy at a time
(`quantforge-py/src/session.rs`), through the same adapter. It needs
neither a store nor a credential: a host hands it a bundle's files and
candles.

## A run by the command line

`quantforge backtest --strategy <path> --python <interpreter>` runs a
Python strategy on the machine the command runs on, with no server: the
command is the worker's host for the one run. The interpreter `--python`
names (`QF_PYTHON`) is an environment's, as `--job-python`'s is: one that
holds `quantforge-py` of the command's own release, and the packages the
strategy imports.

```bash
python3.12 -m venv .venv
.venv/bin/pip install quantforge_py-*.whl "numpy==2.3.5"
quantforge backtest --symbol BTCUSDT --python .venv/bin/python \
  --strategy crossover.py --entry crossover.py:Crossover --params fast=20,slow=50
```

`crossover.py` is the strategy of the README's quickstart,
[`examples/crossover.py`](../examples/crossover.py). The command does what a
server does for a job, in the same order:

1. It parses every flag and reads the strategy, which it makes into the
   bundle `--remote` would upload of the same flags, before it asks the
   store anything.
2. It reads the candles from the store its settings select, SQLite or
   PostgreSQL, and refuses a range that holds none.
3. It starts the worker and prints what the worker says of itself:
   `runtime:`, what it offers, as a server prints `job_runtime:`, and
   `worker_isolation:`, what it enforces on itself.
4. It admits the bundle against that runtime: a `.py` file run from the
   flags is written a manifest for it, and a directory's own
   `quantforge.toml` is held to it, each refusal said.
5. It hands the worker the bundle's files and the candles, prints what the
   strategy writes as it runs, and then the report, which it reads from
   the three [result files](result-spec.md) a server would keep of the
   run.

**What holds for a server's job holds for a run here.** Every step of
[how a job runs](#how-a-job-runs), with the command where the server is;
[what a bundle may import](#what-a-bundle-may-import), refused in the same
words; [what a job's log holds](#what-a-jobs-log-holds), printed
as `log:` lines; [how a job fails](#how-a-job-fails), each message after
`the backtest failed:`; and
[what a worker keeps from its server](#what-a-worker-keeps-from-its-server),
which is nothing of the command's: no store, no URL, no exchange
credential, and no descriptor but its pipes. A file run from the flags
declares no package, so a strategy that imports NumPy is refused saying
what to add to `[deps]`: it belongs in a directory with a `quantforge.toml`
of its own.

**Four things differ from a server's job:**

<!-- begin: hosts -->
| | A server's job | A run by the command line |
| --- | --- | --- |
| The interpreter | `--job-python`, one for every job | `--python`, for the one run |
| CPU time, memory and wall-clock time | Limited, by `--job-cpu-secs`, `--job-memory-mib` and `--job-wall-secs` | Not limited: the run ends when it is done, or on Ctrl-C |
| The worker | Started ahead of its job, and another in its place | Started for the run, and none after it |
| What is held of the log | The newest 10,000 lines and 1 MiB, for whoever reads it | 100,000 lines and 16 MiB, until they are printed |
<!-- end: hosts -->

The sandbox is the same: on Linux a strategy run from the command line
opens no socket, starts no process, and reads no file outside its scratch
directory but its interpreter's own, exactly as a server's job
([worker-isolation.md](worker-isolation.md#what-each-operating-system-enforces)).
So a strategy that runs here runs as a job.

**An interpreter that is no worker of the command's build is named, with
what to install.** A run that names none is refused before the store is
opened, and so is a path that is no file. One that holds no
`quantforge-py`, or one of another release, stops as it starts, and the
command says `the Python interpreter … did not start as a worker of this
build: install the quantforge-py of this release, …, in its environment`,
with the worker's own last words beneath: `No module named
'quantforge_py'`, or `this worker is quantforge 0.3.0 frames 5, and was
started by quantforge 0.4.0 frames 6`.

**A strategy never waits for whoever reads the command's output.** What it
wrote is held until it is printed, and where it writes further ahead than
the command holds, of a terminal that scrolls slower than it writes or of
a pipe that is read late, the oldest lines are left out and the command
says how many: `log: [N earlier lines left out: the strategy wrote them
faster than they could be printed]`. The report is read from the run's
result, and is whole whatever the log left out.

**Ctrl-C stops the run.** The worker is killed, its scratch directory
removed, and the command exits with status 1, saying that the backtest was
interrupted. While the worker starts, ten seconds at the most, Ctrl-C
waits for it to be ready and stops the run before any of the strategy has
run; a worker that fails to start meanwhile is reported as that, and a run
that ended as Ctrl-C came is reported as it ended. A worker that runs a
strategy goes whoever reads the command's output. The command itself ends
when what it was writing has been taken: an output that is full and that
nobody reads, a pager left where it stands, holds the command, its worker
gone, until the output is read on or closed. An output that was full
before the run began holds the command in its first lines, and its worker
with it, ready and handed nothing: Ctrl-C then stops both once those lines
are taken, and nothing of the strategy runs.

**So does an output that can no longer be written.** A run piped into
`head` stops with its worker once `head` has its lines and has gone, where
a run without limits would go on unread: the command says `the run's
output could not be written, and the run was stopped`, and exits with
status 1.

**A command that is killed removes nothing.** `SIGTERM` and `SIGKILL` end
the command where it stands: its worker exits as soon as it notices that
its standard input has ended, as a server's does, and its scratch
directory, `quantforge-jobs-<random>` in the system's temporary directory,
with the copy of the bundle in it, stays until it is removed.

## A trade run by the command line

`quantforge trade run --strategy <path> --python <interpreter>` runs the
bot on a Python strategy: real candles as they close, and, in dry-run,
which is the default, no order sent. The interpreter and the bundle are
those of [a run by the command line](#a-run-by-the-command-line), and so is
the worker. What differs is where the engine is:

```bash
quantforge trade run --symbol BTCUSDT --python .venv/bin/python \
  --strategy crossover.py --entry crossover.py:Crossover --params fast=20,slow=50
```

1. The command parses every flag and reads the strategy, before the store
   or the exchange is asked anything, and reads it once: the files the
   worker is handed in step 3 are the ones read here, whatever has become
   of the path since. With `--mode live` it then passes the gates of a live
   run, the confirmation and the credentials, before it starts anything
   ([live mode](#live-mode)).
2. It starts the worker, prints `runtime:` and `worker_isolation:`, admits
   the bundle against that runtime, and prints `bundle:`, its code hash and
   size, and `strategy:`, its entry.
3. It hands the worker the bundle's files and the market, and the worker
   builds the strategy, as it builds a job's:
   [steps 3 to 5 of a job](#how-a-job-runs). A strategy that cannot be
   built ends the command there, before any run is recorded.
4. The engine starts, in the command. It creates or resumes the run, syncs
   the bars that closed into its store, warms the strategy up on the last
   `--bootstrap-bars` stored ones and then, at each poll, hands it every bar
   that closed since, once. Each callback goes to the worker, with the bar
   and the engine's state, every amount an exact decimal, and comes back
   with what the strategy decided: a position, or nothing. The engine acts
   on that: it journals the order it simulated, or, in live mode, sends the
   order and journals what the exchange answered.
5. When the run ends, by `--max-loops`, by Ctrl-C or SIGTERM, or by a
   failure, the worker is killed and its scratch directory removed.

**The strategy's state lives in the worker.** The object the worker built
is asked every callback of the run, so what it keeps, its indicators, a
window of closes, a decimal context it set, is there from one bar to the
next. It dies with the command: a run resumed with `--run-id` starts a new
worker, and the warm-up builds the state anew, by replaying the last
`--bootstrap-bars` stored bars up to the last one the run had decided on.
The bars that closed while the run was stopped are not among them: each is
handed to the strategy once, when the run decides on it. The store is read
as it is when the run resumes: a bar another writer stored meanwhile where
the store lacked one, before the last bar the run decided on, is replayed
too, though the run never decided on it.

**Nothing but a decision comes back.** The worker answers each callback
with the position the strategy asked for, or with none. It sends no order
and sizes none, in dry-run or live: the engine does, from
`--quote-order-qty` and the exchange's rules. A strategy that would place
an order of its own has nothing to place it with: the worker is handed no
credential, and on Linux opens no socket.

**A run is recorded under its bundle.** Its strategy's name is the bundle's
entry, as `crossover.py:Crossover`, and its configuration the entry, the
parameters and the code hash. `trade close` and `monitor status` find it by
that name, `--entry crossover.py:Crossover`. A run is resumed only
by the bundle that started it; other parameters, or other code under the
same entry, are refused. It is the engine that refuses, and the engine
starts once the worker has built the strategy (step 4): a bundle that is not
the run's has been imported and built in its worker by then, where it holds
no store and no credential, and is asked no callback.

### Live mode

`--mode live` trades the strategy's decisions at the exchange. Nothing
about it is the strategy's: the gates, the credentials, the orders and the
journal are the command's.

- **The gates come first.** Without `--yes`, where no terminal asks, the
  command prints the preview and exits with status 0, with nothing
  started: `would run strategy crossover.py:Crossover on binance_spot
  BTCUSDT 1m`, the strategy named by its entry, among what else a live run
  would do. A terminal is asked for a typed `yes`. Confirmed, a run
  without credentials is refused. The worker starts once both are passed,
  and the store of a live run has to keep its commits
  ([configuration.md](configuration.md#python-strategies-in-trade-run)).
- **What is confirmed is what runs.** The strategy named in the preview
  and the question is the one read as the command started, and the run
  that a typed `yes` starts is of those files: a directory whose manifest
  was replaced while the question waited still runs what the question
  named.
- **The credentials stay in the command.** The engine signs each request
  itself. The worker is started as a dry run's is, with an environment
  that holds nothing of the command's and no descriptor but its pipes
  ([what a worker keeps from its server](#what-a-worker-keeps-from-its-server)):
  it is handed the bundle, the market and each bar, and never a key.
- **The sandbox is the boundary, where it holds.** On Linux, with
  `network seccomp` and `files landlock`, the strategy opens no socket,
  starts no process, reads no file outside its scratch directory, and
  cannot read the command's memory or environment. Where
  `worker_isolation:` reads `none` for the network or for the files, as it
  does for both on macOS and Windows, the strategy runs as its user: it
  can read a file that holds the keys, and on macOS the command's
  environment, `QF_API_SECRET` in it. A live run says so twice. Where no
  worker has a sandbox, that is known before one starts: on every system
  but Linux, and on a Linux whose kernel has no Landlock, or has it
  switched off, or whose CPU this build has no seccomp filter for, which
  the command asks the kernel, restricting nothing. The preview and the
  question then add a line before the operator confirms: `note: the
  strategy's worker is not sandboxed on this system: the strategy reaches
  what its user reaches, which can include the exchange credentials; trade
  live only with a strategy you trust with the account`. And once the
  worker has said what it enforces, a guard a kernel refused only as the
  worker put it on among it, a live run warns before its strategy is
  handed anything: `the strategy's worker is not sandboxed on
  this system: its network guard or its file guard does not hold, so the
  strategy reaches what its user reaches, which can include the exchange
  credentials this run trades with; trade live only with a strategy you
  trust with the account`. It then runs: the strategy is the operator's
  own code
  ([worker-isolation.md](worker-isolation.md#not-covered-yet)).
- **An order is sent and recorded between two callbacks, never during
  one.** The engine asks the strategy about a bar, and only once it has
  the answer sends the order, waits for the exchange's answer, and records
  what the order left, the run's position before all else
  ([storage-durability.md](storage-durability.md#retrying)). A store that
  cannot take the record is waited out, and the order is never sent again.
  The strategy is asked nothing meanwhile: whatever becomes of it, no
  order is on its way that the run does not come to record. A run that is
  itself killed before it could finds the order as it starts again, and
  takes what it left before its strategy is asked anything
  ([reconciliation.md](reconciliation.md)).
- **A strategy that fails leaves its position where it is.** A callback
  that raises, a worker that stops, or Ctrl-C while a callback has not
  answered fails the run, as in dry-run: nothing more is sent, and the
  engine sends no exit of its own. A store that does not take the record
  of a stop, after Ctrl-C while no callback waits or after `--max-loops`,
  fails the run too, in the store's words. What the run holds stays at the
  exchange and in its record, and the engine says so: ``the run failed
  with a position open, and sends no further order: the position stays as
  it is until `trade close --symbol <symbol> --run-id <run id>` sells it
  or the run is resumed``, with the run's ID, the symbol and the quantity
  as fields. Where the store did not take the failure either, the record
  is the one of before it, and of before a fill the store did not take,
  and the warning names neither a close nor a resume, since both act on
  the record, but the status that reports the run beside the account:
  ``the run failed with a position open, and sends no further order, but
  the store did not take the run as it failed: its record may not hold
  this position, so reconcile the two with `monitor status --symbol
  <symbol> --run-id <run id>` before `trade close` or a resume acts on the
  record``. A run that ended because it and its exchange differ has a
  warning of its own, which names the status alone as well
  ([reconciliation.md](reconciliation.md#when-a-run-halts)). The command,
  as the first warning writes it out, shows what it would sell, and with
  `--yes` sells it and records the trade. It names the run by its ID, as the
  status the second writes out does:
  `--entry crossover.py:Crossover` finds the latest run of the
  strategy on the market, and a run started since, a dry run among them,
  is that one, not the run that failed. A run whose worker was killed is
  taken up again by `trade run --run-id`, under the same bundle; a
  strategy that was mended is another bundle, which its old run refuses:
  close that run, and start a new one.
- **The run is held to what recorded it**, as every live run is: its
  bundle, live mode, the store's environment and the API key. A dry run's
  position never becomes a live one, nor the other way round.

**What differs from a backtest by the command line:**

<!-- begin: sessions -->
| | A backtest by the command line | A trade run by the command line |
| --- | --- | --- |
| The engine | In the worker, over the candles it was handed | In the command, which asks the worker one callback at a time |
| What the worker is handed | The bundle's files and every candle of the range, at once | The bundle's files and the market, then each bar as the engine reaches it |
| What it gives back | The trades, the equity curve and the summary | What the strategy decided on each bar |
| Orders | Simulated in the worker, by the engine there | Simulated in the command, or, in live mode, sent by it: never by the worker |
| How long it runs | Until the last bar | Until the command stops |
| A line without its end | Waits for its end, or for the job's | Waits for its end, or for the end of the callback that wrote it |
| What is held of the log | 100,000 lines and 16 MiB, until they are printed | Nothing: each line is printed as the command takes it |
| An output that can no longer be written | Stops the run | Leaves the run running, its lines unwritten |
| An output that is full and unread | Holds the command, never a strategy that runs: Ctrl-C stops the worker whoever reads | Holds the command and its strategy with it, and Ctrl-C until the output is read on or closed |
<!-- end: sessions -->

[What a bundle may import](#what-a-bundle-may-import), the sandbox, and
[what a worker keeps from its server](#what-a-worker-keeps-from-its-server),
which is nothing of the command's, no store, no URL, no exchange credential
and no descriptor but its pipes, hold as they hold for a backtest. A trade
run has no limit on its CPU time, its memory or how long it lasts.

**The command takes a line while a callback waits for its answer.** What a
callback writes is printed as it comes. What a thread of the strategy's own
writes between two callbacks is printed with the next callback, before that
callback's own lines, and none of it is left out: a thread that writes more
meanwhile than its pipe holds waits in its write until then. What is
written once `on_finish` has answered is not printed: the worker is killed
as the run ends.

**An output that nobody reads holds a trade run.** The command prints each
line where its engine runs, so an output that is full and that nobody
reads, a pager left where it stands, holds the command in its write: no bar
is asked for and no callback taken meanwhile, and a strategy that writes on
waits in a write of its own. Ctrl-C waits with it: the command counts it
at once, but acts on it at its next check and while a callback waits,
never in the middle of a write. Once the output is read on, or closed, the
command goes on, and a Ctrl-C that came while a callback's line was being
written ends that callback, as it ends one that has not answered: the
worker is stopped and the run fails as interrupted.

**A strategy that fails fails its run.** A callback that raises ends the
run: its traceback is printed as `log: error:` lines, the command exits
with status 1 and [the message a job fails with](#how-a-job-fails), and
the run is recorded as `failed`, with that message as its `last_error`.
The bar it failed on is not recorded as decided: a restart hands it to the
strategy again. A worker that stops, killed or crashed, fails the run the
same way, with how it stopped: `the strategy's worker stopped while its
strategy ran on_bar, at the bar that opened at …: it was stopped by signal
9 (SIGKILL)`. What a live run then holds is under [live mode](#live-mode).

**Ctrl-C** that comes while no callback waits stops the run at its next
check, wherever it came: in a sleep, or between a poll's requests
([configuration.md](configuration.md#stopping-a-command)). The strategy,
once it was started, is asked to finish, the run is recorded as `stopped`,
and the summary is printed; where the store does not take that record, the
run has failed, in the store's words, and a live run says what it holds
([live mode](#live-mode)). While a callback has not answered, it stops the
worker, and the run fails: `the run was interrupted while its strategy ran
on_bar, at the bar that opened at …, and the strategy's worker was
stopped`. A strategy that never answers holds its run until then, and
nothing but Ctrl-C ends the wait: a callback has no time limit. That holds
for `on_finish` too: the Ctrl-C that stopped the run is not that
callback's, and a strategy that does not answer it is ended by a second,
and its run is recorded as `failed`. The command counts every Ctrl-C from
before its worker starts, and the engine and the strategy's session check
the same count, so they agree on which one stopped the run. SIGTERM does
what Ctrl-C does.

**A command that is killed removes nothing,** as for a backtest: killed
with SIGKILL, or by the loss of its machine, its worker exits as soon as it
notices that its standard input has ended, in the middle of a callback
too, and its scratch directory stays until it is removed.

## Job start

A job's worker is started ahead of it, with the interpreter up, `quantforge_py`
loaded, what its environment installs read and NumPy imported, so a job
pays for its bundle's import and its own run, not for Python's start or
for reading the environment, which takes tens of milliseconds. `test_worker_jobs.py` measures how long a
job takes from its submission to its strategy's first bar, with and without
NumPy, on every platform CI runs the package's tests on, and the run prints
it as it ends, measured beside the tests its other workers run: for
a job whose worker was ready, and for one submitted as soon as the job
before it ended, which on a pool of one worker also waits for the worker
that replaces the last one to start.

## Testing it

The package's tests run the worker for real (`quantforge-py/tests/`):

- `test_worker_jobs.py` starts `quantforge serve run` with
  `--job-python` the interpreter the tests run on, on a store of either
  backend, and runs bundles through the job routes: the goldens' SMA cross
  as a bundle, whose trades, equity curve and summary are the
  [goldens'](golden-parity.md) digit for digit on SQLite and PostgreSQL; a
  strategy that raises, whose traceback is read from the logs route; a
  package the server does not offer, refused at upload and at submission;
  imports the rules refuse; what a strategy writes; a worker per job; a
  worker's environment, parameters, traceback and log, which hold no part
  of the store's URL, and its descriptors, none of them a socket, while
  its server keeps the job and its result in a PostgreSQL database; and
  how long a job takes to start;
- `test_server_stores.py` ends a server and starts the next on its store,
  on both stores: one killed while a job runs and another waits, and one
  asked to stop. The finished job keeps its result, its log and its
  provenance byte for byte, the one that ran is failed, and the queued one
  runs once;
- `test_hostile_bundles.py` runs bundles that mean harm the same way, on
  both stores: each tries one thing a job has no business doing, and is
  held to what the server's workers say they enforce
  ([the threat model](security/remote-execution.md#bundles-that-mean-harm));
- `test_runtime.py` runs the runtime in the test's own process: every rule
  and every refusal above, and what a worker offers;
- `test_cli_backtest.py` runs `quantforge backtest --strategy --python` the
  interpreter the tests run on, over stores of both backends: the goldens'
  SMA cross, whose report is the [goldens'](golden-parity.md) digit for
  digit, from the file and from a directory that holds it beside its
  manifest; the strategy the crate's own tests name, which a program of
  theirs plays where there is no Python
  ([architecture.md](architecture.md#tests)); a strategy that raises,
  whose traceback is printed; what a strategy writes; imports the rules
  refuse; a manifest of the bundle's own held to the runtime; the sandbox a
  server's worker has, and no limit; a worker's environment, parameters,
  traceback and log, which hold nothing of the store's URL or of an
  exchange credential of the command's, and its descriptors, none of them
  a socket; an interpreter without the package; Ctrl-C, with the output
  read and with it unread; an output that can no longer be written; and a
  strategy that writes far ahead of its reader;
- `test_cli_trade.py` runs `quantforge trade run --strategy --python` the
  interpreter the tests run on, over stores of both backends, against an
  exchange that answers on the test's own machine with the goldens' frozen
  day: the goldens' SMA cross, whose dry run journals the orders and the
  closed trades the goldens' recorded decisions make, worked out in the
  test from the frozen files, the same on SQLite and on PostgreSQL; the
  strategy the crate's own tests name, as above; each bar handed to the
  strategy once, and decided on as the goldens record; a run that polls as
  bars close, and one resumed by a new command, whose journal is the one a
  single pass leaves; a run resumed only by the bundle that started it; a
  strategy that raises, whose traceback is printed and whose run is recorded
  as failed, and one that cannot be built, which records no run; what a
  strategy writes, a thread of its own between two callbacks too; the
  sandbox a server's worker has, and no limit; a worker's environment,
  parameters, traceback and log, which hold nothing of the store's URL or of
  an exchange credential of the command's, in dry-run and in live mode, and
  its descriptors, none of them a socket; an interpreter without the
  package; Ctrl-C, while a callback has not answered and between two polls;
  and an output that nobody reads. Then live mode, at an exchange of the
  test's own that holds an account, fills the market orders it is sent and
  holds every signed request to its key and its signature: the gates of a
  live run, the script's preview and the terminal's question, with nothing
  of the strategy started before them; a session that
  places an order and closes it, journaled as the exchange answered it,
  on both stores; a strategy that raises with a position open, whose run
  ends with the position recorded and nothing more sent, a mended
  strategy refused its run, and `trade close` selling the position, found
  by the strategy's entry; a run resumed only in the mode, under the key
  and by the bundle that recorded it; and the warning of a live run whose
  worker's sandbox does not hold. Last, where the tests are told to place
  orders there (`QUANTFORGE_TEST_TESTNET_ORDERS=1`, with the account's
  keys in `QF_API_KEY` and `QF_API_SECRET`), the same session and the
  same close on the Binance Spot testnet, in its one-second market;
- `test_quickstart.py` runs the README's quickstart command by command,
  its backtest and its bot's dry run among them, against an exchange that
  answers on the test's own machine.

They run in CI's `python` job, on the oldest Python and the newest, and on
every `wheel` leg, on Linux, and on macOS and Windows when a maintainer
starts them ([ci.md](ci.md)).
