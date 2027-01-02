# Running a server

This page is for whoever keeps a `quantforge serve run` running: how it
starts and stops, what a restart does with its jobs, where everything it
keeps is, what to back up, what it counts and which numbers are healthy,
the panels those counts make, and how to follow one job or one session
through its log. What each flag does is in
[configuration.md](configuration.md), whom a server answers in
[server-access.md](server-access.md), and a server that runs strangers'
bundles in [server-deployment.md](server-deployment.md).

- [Starting](#starting)
- [Stopping](#stopping)
- [A restart and its jobs](#a-restart-and-its-jobs)
- [What is on disk](#what-is-on-disk)
- [Backups](#backups)
- [Metrics](#metrics)
- [What is healthy](#what-is-healthy)
- [A dashboard](#a-dashboard)
- [The log](#the-log)

## Starting

```bash
quantforge --db data/market.sqlite serve run --listen 127.0.0.1:9600 \
    --metrics-listen 127.0.0.1:9601 --job-python /opt/venv/bin/python \
    --ingest BTCUSDT:1m
```

```text
storage: sqlite data/market.sqlite
job_concurrency: 4
job_limits: cpu 600 s, memory 4096 MiB, wall clock 1800 s
worker_profile: process
worker_isolation: cpu rlimit, memory rlimit, network seccomp, files landlock
job_runtime: python 3.12, engine 0.3.0, numpy 2.3.5, pandas 2.3.3
access: open
metrics: http://127.0.0.1:9601/metrics
ingest: binance_spot BTCUSDT 1m
listening: http://127.0.0.1:9600
```

A server starts in this order, and a step that fails ends it there, saying
why:

1. It checks its settings, before anything is opened.
2. It opens the store its settings select. A store of an older release is
   upgraded here ([upgrading.md](upgrading.md)).
3. It starts its job workers, as many as `job_concurrency:` says, each
   ahead of its job, and waits until every one is ready.
4. It binds `--listen`, and `--metrics-listen` where one is given.
5. It fails the jobs its store holds as running
   ([below](#a-restart-and-its-jobs)) and starts its queue.
6. It prints the lines above, starts taking its `--ingest` markets in, and
   prints `listening:` last: from that line on it answers.

`GET /healthz` on `--listen` answers `200` and `ok` while the server runs,
to anyone and with no token: it is the probe for a service manager or a
load balancer. It says that the process answers, and nothing of its store;
`quantforge_store_up` does ([metrics](#metrics)).

Run one server on a store's queue. A second one started on the same store
fails every job the first is running, as its own step 5.

## Stopping

Send `SIGTERM`, as service managers and container runtimes do, or `SIGINT`,
which Ctrl-C sends; on Windows, Ctrl-C. The server prints `shutdown:` and
the signal, and then:

- stops accepting connections, and finishes each request in progress,
  however long it takes;
- stops the jobs that run, each failed with `the server stopped while the
  job ran; submit it again`, and leaves the queued ones queued;
- tells every session of `/stream` that it is going away, and gives the
  sessions and the log streams five seconds to close;
- stores the page or the bar each `--ingest` market has in hand, and asks
  for no more;
- removes its workers and their scratch directories, and lets the metrics
  listener go last, so a scrape is answered while all of that happens. A
  scrape in progress then is finished as any request is.

It then prints `stopped: requests in progress finished` and exits with
status 0.

A second signal while it waits stops it at once, with exit status 1 and
`received while finishing requests in progress; stopped without waiting for
them`. That, a `SIGKILL` and the loss of the machine are the same to the
store: a job that ran stays `running` there until the next start fails it,
and the log of such a job is lost, since a job's log is stored as its run
ends. Give the service manager a stop timeout longer than a request can
take; `docker compose stop` waits ten seconds unless told otherwise.

## A restart and its jobs

The store holds every job's state, so a restart loses none of them:

| A job that was | After the restart |
| --- | --- |
| queued | Still queued, and run in the order the jobs were submitted, the first submitted first |
| running, and the server was stopped by a signal | `failed`, since the stop: `internal`, `the server stopped while the job ran; submit it again` |
| running, and the server was killed | `failed` as the server starts, with the same words; the start logs `failed the jobs that were running when the server last stopped` and how many |
| succeeded, failed or cancelled | As it was: its record, its result files, its log and its provenance are rows of the store |

- **Nothing is run twice.** The server never starts a job again that it
  had started: whoever submitted it reads `failed` and the message, and
  submits it again.
- **A client that was waiting is told the server cannot be reached**, and
  ends. Once the server is back, `quantforge backtest jobs status <job_id>
  --remote <url>` reads where the job stands, from the store.
- **A session takes its bars up again.** A client of `/stream` that lost
  its session opens another and resumes from the last bar it has: the bars
  stored meanwhile are replayed to it, or named in a notice and read from
  the history routes.
- **An `--ingest` market is caught up.** It is read again from the bar
  after the last one the store holds, so the bars that closed while the
  server was down are stored as it starts, and none is skipped.
- **The counts start again from nothing**
  ([below](#metrics)): `quantforge_start_time_seconds` changes, and the jobs
  failed at the start are the first `failed` ones counted.

## What is on disk

| What | Where | Kept |
| --- | --- | --- |
| The store: the candles, the segments packed from them, the bundles uploaded, every job with its result files, its log and its provenance | The file `--db` names, `data/market.sqlite` unless set, with `market.sqlite-wal` and `market.sqlite-shm` beside it while a process has it open; or, with `--storage postgres`, the database `QF_POSTGRES_URL` names, and no file at all | For good: no release deletes a job, a result, a segment or a bundle |
| The workers' scratch directories: a job's bundle, while its worker runs it | `quantforge-jobs-<id>/` under the system's temporary directory, or the one `TMPDIR` names | Until the worker ends; the whole directory goes as the server stops |
| The log | Standard output, with the start lines; nothing is written to a file | By whatever runs the server: a journal, a container's log |

- **Everything a server answers from is in the store**, and nowhere else:
  there is no cache directory and no file beside the store. A segment is a
  row of `segments`, a result file a row of `job_results`
  ([storage-schema.md](storage-schema.md#what-a-server-keeps) lists every
  table).
- **The store only grows.** Jobs and their results are never deleted, so
  watch the disk the store is on. A full disk fails the store's writes: a
  submission is refused, `503` or `500`, a job that has ended waits to
  write its end, and the log names the store's failure each time.
- **A server that was killed leaves its scratch directory.** Nothing reads
  it again: delete the `quantforge-jobs-*` directories once no server runs
  that could own one. Give the temporary directory a filesystem of its own
  where jobs are not trusted
  ([security/remote-execution.md](security/remote-execution.md#what-nothing-stops)).

## Backups

A backup of the store is a backup of everything a server holds: the
candles, the segments, the bundles, the jobs and all they produced. There
is nothing beside it to collect.

**SQLite.** Take the copy with SQLite's own backup, which reads one
consistent state of the file while the server runs and writes:

```bash
sqlite3 data/market.sqlite ".backup backups/market-$(date -u +%Y%m%dT%H%M%SZ).sqlite"
```

That is the one way to copy a store that is in use. Never copy
`market.sqlite` while any process has it open, by itself or with its
`-wal` and `-shm` files: the newest writes are in `market.sqlite-wal`, and
a write under way makes the copy one no store ever was. Copying the three
files is a backup only once every process that uses the store has ended:
the server, and a `data sync`, a `trade run` or a `monitor watch` beside
it, as before an upgrade ([upgrading.md](upgrading.md#before-the-first-start)).

**PostgreSQL.** The store is one database: back it up as any other, with
`pg_dump`, or with the base backups and the write-ahead log of the server
it is on. `data migrate` copies a SQLite store into PostgreSQL and verifies
it ([storage-migration.md](storage-migration.md)); it is a move, not a
backup.

**Restoring.** Stop every process that uses the store first, the server
and whatever runs beside it on the same store. What follows differs by
backend.

- **SQLite**: only then put the copy where the store was: a file replaced
  under a process that has it open is corrupted. Remove the
  `market.sqlite-wal` and `market.sqlite-shm` left beside the old file as
  well, once nothing has them open: they belong to it, and SQLite would
  read them into the copy.
- **PostgreSQL**: a dump is loaded, never copied into place. Load it into
  an empty database: an archive, which `pg_dump --format=custom` wrote,
  with `pg_restore --dbname <database>`, and a plain dump, which is SQL,
  with `psql --dbname <database> --file <dump>`. Then give the server that
  database in `QF_POSTGRES_URL`. A base backup is another matter: it
  restores the whole PostgreSQL server it was taken of, every database on
  it, by that server's own recovery, as PostgreSQL's documentation for its
  version says.

Look at the store before starting, then start:

```bash
# SQLite
quantforge --db data/market.sqlite store status
```

```bash
# PostgreSQL
export QF_POSTGRES_URL=postgres://USER:PASSWORD@HOST:5432/DATABASE
quantforge --storage postgres store status
```

`store status` prints the `store_id`, which is the same in a store and in
every copy of it, and the schema the copy is at.

- A job the copy holds as `running` is failed as the server starts, and one
  it holds as `queued` runs: both were true when the copy was taken. A job
  submitted after it is not in the copy, and its client is answered `404`.
- The bars of an `--ingest` market that closed after the copy are read from
  the exchange again as the server starts. What a `data sync` beside the
  server wrote after the copy is for that sync to write again.
- A copy is the same store, with the same `store_id` and the same
  environment: never run two servers on a store and its copy as if they
  were one.

What was run for this page, on 2027-01-02, on macOS 26: on SQLite 3.51,
the `.backup` above against a running server, `store status` on the copy,
and a server started on the copy, which answered its routes and a scrape.
On PostgreSQL 16, `pg_dump` against a running server, as an archive and as
SQL, each loaded into an empty database as above, `store status` on both,
which printed the source's `store_id`, and a server started on one. Neither
store held jobs: a restore of one with jobs in every state was not run, and
no base backup was.

## Metrics

`--metrics-listen <addr>`, or `QF_METRICS_LISTEN`, gives the server a
listener of its own that answers `GET /metrics`, in Prometheus' text
format, and nothing else. Without it the counts are kept and served
nowhere: no path of `--listen` shows them.

- **It asks no token.** Whoever scrapes a server therefore holds none of
  its clients' rights, and no client reaches its numbers. Bind it where
  only the scraper reaches it: `127.0.0.1`, or a private interface. It
  speaks plain HTTP.
- **It holds nothing of a client.** A label's value is the server's own
  word: a route is the path as the server declares it, with `{job_id}` and
  `{hash}` in the place of what a request named, so no market, job, bundle
  or token is part of any series, and the number of series does not grow
  with what callers ask.
- **A scrape is not a request of the server's.** It is not counted, it
  takes no turn at a rate, and it is answered while the server stops.
- **One number is the store's.** The length of the queue is counted by the
  store, which a scrape waits for as a request does. A store that cannot
  answer leaves `quantforge_jobs{state="queued"}` out, shows as
  `quantforge_store_up 0`, and everything else is answered from memory.
  Scrapes ask the store one after another, so together they take one of
  its turns, however many reach the listener.
- **The counts are this run's.** A counter starts from zero as the server
  starts; the store still holds what every job came to.

```yaml
scrape_configs:
  - job_name: quantforge
    static_configs:
      - targets: ["127.0.0.1:9601"]
```

<!-- begin: metrics -->
| Metric | Type | What it counts |
| --- | --- | --- |
| `quantforge_build_info` | gauge | `1`, with the server's `version` as its label |
| `quantforge_start_time_seconds` | gauge | When the server started, as Unix time |
| `quantforge_store_up` | gauge | `1` where the store answered this scrape's count of the queue, `0` where it did not |
| `quantforge_jobs` | gauge | Jobs as they stand now, by `state`: `queued`, as the store counts them, and `running` |
| `quantforge_jobs_queued_limit` | gauge | The most jobs that wait to run at once: `--max-queued-jobs` |
| `quantforge_job_slots` | gauge | How many jobs run at once: `--job-concurrency` |
| `quantforge_jobs_ended_total` | counter | Jobs that ended since the server started, by `state`: `succeeded`, `failed`, `cancelled` |
| `quantforge_job_wait_seconds` | histogram | From a job's submission to its start |
| `quantforge_job_run_seconds` | histogram | From a job's start to its end, by the `state` it ended in |
| `quantforge_log_streams` | gauge | WebSocket streams of a job's log open now |
| `quantforge_workers` | gauge | The pool's workers by `state`: `idle`, `starting`, `busy` |
| `quantforge_worker_pool_size` | gauge | How many workers the pool keeps |
| `quantforge_stream_sessions` | gauge | Sessions of `/stream` open now |
| `quantforge_stream_subscriptions` | gauge | Markets followed now, each session's counted |
| `quantforge_stream_sessions_opened_total` | counter | Sessions opened since the server started |
| `quantforge_stream_sessions_ended_total` | counter | Sessions ended since then, by `reason`: `left`, `gone`, `refused`, `idle`, `slow_consumer`, `going_away`, `failed` |
| `quantforge_ingest_to_publish_seconds` | histogram | From the moment the server took a bar in to the moment it had handed the bar to every session that follows its market |
| `quantforge_commit_to_publish_seconds` | histogram | From the store's answer for a bar to that hand-over |
| `quantforge_http_requests_total` | counter | Requests answered, by `route`, `method` and `status` |
| `quantforge_http_response_bytes_total` | counter | Bytes of the bodies of those answers, by the same labels |
| `quantforge_http_request_seconds` | histogram | How long a request took, by `route` |
<!-- end: metrics -->

A few of them need a word more:

- **A job is counted once, under the state it ended in.** One that was
  cancelled while it waited is `cancelled` and was never timed; one the
  server failed as it started is `failed` and was never timed either. A
  rerun is no job, and is counted as its request alone.
- **The history plane** is three routes: `/v1/markets`, `/v1/candles` and
  `/v1/segments/{hash}`. A segment that a client's cache already held is a
  `304` of the last, and the bytes served are the bytes of its `200`s.
- **A `route` is `unmatched`** for a path no route answers, and a `method`
  is `other` for one no route takes. A request that opens a WebSocket is
  the `101` that answers it.
- **A bar that no session follows is counted too**, in both publish
  histograms: nearly all of the first is the store's commit
  ([configuration.md](configuration.md#what-a-server-takes-in) has what was
  measured).

## What is healthy

The ranges below follow from how a server works and from its defaults.
Where a number was measured, the measurement is named; none of them is a
promise of the server's.

| Look at | Healthy | Otherwise |
| --- | --- | --- |
| `quantforge_store_up` | `1` | `0`: the store is away, or could not answer in time. Requests that read it are answered `503` or `500`, and jobs wait for it. Read the log for `the store failed` and `the store could not answer in time` |
| `time() - quantforge_start_time_seconds` | Rises | A fall to zero is a restart: look for the jobs it failed |
| `quantforge_jobs{state="queued"}` | `0` most of the time, and far below `quantforge_jobs_queued_limit` | At the limit, `1000` unless set, submissions are refused `429`. A queue that only grows while every worker is busy has more work than `--job-concurrency` runs |
| `quantforge_jobs{state="running"}` | No more than `quantforge_job_slots` | |
| `quantforge_job_wait_seconds` | Tens of milliseconds while a worker is idle: a job waits for the dispatcher alone | Seconds or more: every slot is taken, or the store is slow to answer a claim |
| `quantforge_job_run_seconds` | Under `--job-wall-secs`, `1800` unless set, at which a job is stopped | Runs near the limit fail as out of time: the range is long for the strategy, or the limit short |
| `quantforge_jobs_ended_total{state="failed"}` | A small, steady share: a strategy that raises fails its own job | A step as the server starts is the jobs a restart failed. Every job failing is the server's: no runtime, workers that cannot start, a store that cannot be read. The job's `error` says which |
| `quantforge_workers` | `idle` + `starting` + `busy` = `quantforge_worker_pool_size`, and `starting` back at `0` within seconds of a job's end | A sum below the pool's size, or `starting` that stays up, is a worker that cannot start: the log says `a worker could not start` |
| `quantforge_workers{state="busy"}` over `quantforge_worker_pool_size` | Below `1` on average | At `1` with jobs queued, the pool is the limit |
| `quantforge_stream_sessions_ended_total{reason="slow_consumer"}` | Flat | Rising: clients read slower than their bars close, and are closed; each resumes in a new session |
| `quantforge_stream_sessions_ended_total{reason="failed"}` | `0` | Any: the server failed a session; read the log by its `session_id` |
| `quantforge_stream_sessions_ended_total{reason="refused"}` | Flat | Rising: hellos without the server's token, or of a version it does not speak |
| `quantforge_ingest_to_publish_seconds` | A store's commit: measured p99 of 28 ms on SQLite and 3 ms on PostgreSQL ([what a server takes in](configuration.md#what-a-server-takes-in)) | Hundreds of milliseconds and more: the store's disk is slow, or its writes wait |
| `quantforge_commit_to_publish_seconds` | Well under a millisecond: measured p99 of 0.09 ms | More: the server is short of CPU |
| `quantforge_http_requests_total{status=~"5.."}` | None | `503` is a store that could not answer in time, and says when to ask again; `500` is a failure the log names |
| `quantforge_http_requests_total{status="429"}` | None, or a client that is told to wait and does | A limit is too low for the callers, or one of them does not wait ([what a server limits](configuration.md#what-a-server-limits)) |
| `quantforge_http_requests_total{status=~"401\|403"}` | None | Callers without the token, or kept from a market by the policy ([server-access.md](server-access.md)) |
| `quantforge_http_request_seconds` | Milliseconds for the history routes | Seconds: the store is slow, or its turns are all taken |

## A dashboard

Every panel below is made from the metrics above and nothing else. Each is
a query for Grafana over a Prometheus data source; `$__rate_interval` is
Grafana's.

| Panel | Kind | Query |
| --- | --- | --- |
| Up since | Stat | `time() - quantforge_start_time_seconds` |
| Version | Stat | `quantforge_build_info` |
| Store | Stat | `quantforge_store_up` |
| Jobs by state | Time series, stacked | `quantforge_jobs` |
| Queue, of its limit | Gauge | `quantforge_jobs{state="queued"} / ignoring(state) quantforge_jobs_queued_limit` |
| Jobs ended a minute, by state | Time series | `sum by (state) (rate(quantforge_jobs_ended_total[$__rate_interval])) * 60` |
| Share of jobs that failed | Stat | `sum(rate(quantforge_jobs_ended_total{state="failed"}[$__rate_interval])) / sum(rate(quantforge_jobs_ended_total[$__rate_interval]))` |
| Job run time, p50 and p95 | Time series | `histogram_quantile(0.95, sum by (le) (rate(quantforge_job_run_seconds_bucket[$__rate_interval])))` |
| Job wait, p95 | Time series | `histogram_quantile(0.95, sum by (le) (rate(quantforge_job_wait_seconds_bucket[$__rate_interval])))` |
| Workers by state | Time series, stacked | `quantforge_workers` |
| Worker pool in use | Gauge | `quantforge_workers{state="busy"} / ignoring(state) quantforge_worker_pool_size` |
| Sessions and subscriptions | Time series | `quantforge_stream_sessions` and `quantforge_stream_subscriptions` |
| Sessions opened a minute | Time series | `rate(quantforge_stream_sessions_opened_total[$__rate_interval]) * 60` |
| Sessions ended, by reason | Time series | `sum by (reason) (increase(quantforge_stream_sessions_ended_total[$__rate_interval]))` |
| Log streams | Stat | `quantforge_log_streams` |
| Bar to sessions, p50 and p99 | Time series | `histogram_quantile(0.99, sum by (le) (rate(quantforge_ingest_to_publish_seconds_bucket[$__rate_interval])))` |
| Store's answer to sessions, p99 | Time series | `histogram_quantile(0.99, sum by (le) (rate(quantforge_commit_to_publish_seconds_bucket[$__rate_interval])))` |
| Bars handed on a minute | Time series | `rate(quantforge_ingest_to_publish_seconds_count[$__rate_interval]) * 60` |
| Requests a second, by route | Time series | `sum by (route) (rate(quantforge_http_requests_total[$__rate_interval]))` |
| Requests by status | Time series | `sum by (status) (rate(quantforge_http_requests_total[$__rate_interval]))` |
| History requests a second | Time series | `sum by (route) (rate(quantforge_http_requests_total{route=~"/v1/(markets\|candles\|segments/.*)"}[$__rate_interval]))` |
| Segments a cache already held | Stat | `(sum(rate(quantforge_http_requests_total{route="/v1/segments/{hash}",status="304"}[$__rate_interval])) or vector(0)) / sum(rate(quantforge_http_requests_total{route="/v1/segments/{hash}",status=~"200\|304"}[$__rate_interval]))` |
| Bytes served a second, by route | Time series | `sum by (route) (rate(quantforge_http_response_bytes_total[$__rate_interval]))` |
| Request time, p95 by route | Time series | `histogram_quantile(0.95, sum by (le, route) (rate(quantforge_http_request_seconds_bucket[$__rate_interval])))` |

Where a panel names two quantiles, the second is the same query with the
other number. Where a ratio's two sides are not the same metric, the one
that has a `state` is divided `ignoring(state)`: the other has no such
label, and a division matches its sides by their labels. And a request's
counts begin with its first answer, so the share of `304`s takes none yet
for zero, `or vector(0)`. That share is of the segments asked for within
the interval: where none was, it is a share of nothing, no series before
the first was ever asked for and `NaN` after, and the panel shows no
value.

What was run for this table, on 2027-01-02: every query, against
Prometheus 3.17, which scraped a server each second that answered
requests and ran no job, followed no session and held no segment. Each
was taken and answered with a series, but for the share of `304`s, whose
form was checked on a route that had answers. None was drawn in a
Grafana.

## The log

A server logs to standard output, a line an event, among its start lines:
its time, its level, the spans it was logged in, its message, and its
fields as `name=value`. `--log-level`, or `QF_LOG`, says how much; the
default is `info`. A line carries colour only where standard output is a
terminal, so a log kept in a file, a journal or a container's is plain
text, and a field is found by searching for it.

Three fields are spelled the same on every line that has them, at every
log level: `--log-level warn` and `error` show a job's failures with its
`job_id` as `info` does.

| Field | Names | On |
| --- | --- | --- |
| `job_id` | A job, by the ID its client was given | Every line of the job's run, in its `job` span, and every line of the worker that ran it, in its `worker` span, with the worker's process as `worker_pid` |
| `session_id` | A session of `/stream`, by the ID its welcome gave the client | Every line of the session from its welcome to its end, in its `session` span |
| `market` | A market, as one word: its product line, symbol and interval, `binance_spot:BTCUSDT:1m` | A job's submission, a session's subscribe, and every line of a market a server takes in |

One job, from the client that submitted it to the worker that ran it:

```bash
journalctl --unit quantforge | grep 'job_id=99d920d267db450aab19f5ca610802a8'
```

```text
2027-01-01T22:33:30.818983Z  INFO a job was queued job_id=99d920d267db450aab19f5ca610802a8 market=binance_spot:BTCUSDT:1m bundle=sha256:ac1375e3b7c32e80a7d542808886f4d25e6cde1ae0caa13eaf06a6f9e24d6673
2027-01-01T22:33:30.839274Z  INFO job: a job started waited_ms=21 job_id=99d920d267db450aab19f5ca610802a8
2027-01-01T22:33:30.893429Z  INFO worker: a worker took the job job_id=99d920d267db450aab19f5ca610802a8 worker_pid=2848
2027-01-01T22:33:30.943080Z  INFO worker: the worker's run ended outcome=succeeded job_id=99d920d267db450aab19f5ca610802a8 worker_pid=2848
2027-01-01T22:33:30.970801Z  INFO job: a job ended state=succeeded ran_ms=131 job_id=99d920d267db450aab19f5ca610802a8
```

- **The `job_id` is the one the client has**: `backtest --remote` prints it
  as `job_id:`, and every job route names it.
- **What goes wrong for a job is on its lines**: a worker that stopped, a
  store that could not take the job's end, a bundle that could not be
  read. Search for the `job_id` first, and read the warnings and errors
  among its lines.
- **`worker_pid` is the process that ran the job**, or, in the container
  profile, the engine's client for its container, which
  `quantforge-worker-` names ([server-deployment.md](server-deployment.md#docker)).
- **What a job's own code writes is not in the server's log.** It is the
  job's log, which its client follows and the store keeps:
  `GET /v1/backtests/{job_id}/logs`.
- **A rerun runs under a name of its own**, `rerun-` and an ID, which is
  the `job_id` of its worker's lines. The line `a job was rerun` names both:
  the job as `job_id`, and the run as `rerun`.
- **A session's lines** are `a session opened`, `a session follows a
  market` for each subscribe, with the `market`, and `a session ended`,
  with the `reason` its count is kept under
  ([metrics](#metrics)). A client of this build logs the same
  `session_id` at `debug`, so one search finds both ends.
- **A filter of your own keeps the fields** as long as it leaves
  `quantforge::server::spans`, the module the three spans are opened in, at
  `error` or above. `--log-level warn,quantforge::server::jobs=debug` does;
  `off,quantforge::server::jobs=info` shows the lines of the jobs without
  their `job_id`, and `off,quantforge::server::spans=error,quantforge::server::jobs=info`
  has it again.
- **No line holds a token.** The server logs that a caller was refused,
  never what the caller sent ([server-access.md](server-access.md)).
