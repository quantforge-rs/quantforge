# Server access

`serve run` answers whoever reaches the address it listens on, unless it is
given a token: it then answers a caller that sends the token, and no other.
Who is let in is decided in one place, the server's **access policy**, a
port of the library (`quantforge::ports::AccessPolicy`). The command line
has two policies, and a program built on the library hands the server one
of its own. This page says what a token closes and how a client sends it,
what each refusal is, what a policy is asked and when, and how to write
one. The wire's side of it is the protocol's
(`quantforge::protocol`, "Access"); the code is `src/ports/access.rs` and
`src/server/access.rs`.

- [A server with a token](#a-server-with-a-token)
- [What a client sends](#what-a-client-sends)
- [What a refusal is](#what-a-refusal-is)
- [What a policy is asked](#what-a-policy-is-asked)
- [Writing a policy](#writing-a-policy)
- [What a policy does not decide](#what-a-policy-does-not-decide)

## A server with a token

```bash
export QF_SERVER_TOKEN="$(openssl rand -hex 32)"
quantforge serve run --listen 0.0.0.0:9600
```

```text
access: token
listening: http://0.0.0.0:9600
```

| Setting | What the server answers | Its `access:` line |
| --- | --- | --- |
| `--server-token <token>`, or `QF_SERVER_TOKEN` | A caller that sends the token, and `GET /healthz` to anyone | `access: token` |
| Neither | Whoever reaches it | `access: open` |

- **The token is one, for everything.** Whoever holds it reads every
  market, runs jobs, and reads and cancels every job. The server keeps its
  SHA-256 and never the token, compares digests in a time that says nothing
  of how much was right, and prints it nowhere: not in a log line, not in
  an error, not in `--help`.
- **Prefer the variable.** A flag's value can land in shell history and in
  the process list of every user of the machine.
- **A token is 1 or more printable ASCII characters, none of them a
  space,** which is what a header carries. The space around one is not
  part of it, as no client sends it. Any other is refused before anything
  is opened, without being repeated.
- **A token that is set and empty is refused, never read as none.** A
  variable that a deployment left empty must not open the server it was
  meant to close: `--server-token is empty, and a server given a token
  never starts without one`. Leave the flag and the variable out for a
  server that answers everyone.
- **A server without a token that listens beyond this machine says so,**
  once, as it starts: `the server takes no token and listens beyond this
  machine`. It starts all the same: a proxy in front of it may be what
  checks who asks.
- **`serve run` speaks plain HTTP.** A token that crosses a network goes
  through something that ends TLS in front of the server, and
  QuantForge's own clients send one nowhere else: only over `https`, or
  over `http` to this machine.
- **A token takes back nothing a cache already holds.** A segment answered
  to a request without a token goes out as
  `Cache-Control: public, max-age=31536000, immutable`, and a shared cache
  that kept it, a proxy's or a CDN's, hands its copy to a request without
  a token that names the hash, for a year from the answer and without
  asking the server. So each time a server that answered requests without
  a token is given one, the first time or again after a run without one,
  purge `/v1/segments/` from every cache in front of it, and only once it
  runs with the token, no instance without one still answers, and no
  answer of such an instance is still on its way to a cache through a
  proxy that held it: a purge made earlier is undone by the next such
  answer to reach a cache, which keeps it for a year of its own. A copy
  that is left stays readable until its year ends. From then on the
  server gives a hash to no request without the token, so such a copy is
  read by who already knows its name, and by no one else.

## What a client sends

| Surface | Where the token goes |
| --- | --- |
| Every HTTP request | `Authorization: Bearer <token>` |
| A job's log followed as a WebSocket | The same header, on the request that opens it |
| A session of `/stream` | The `token` of its `hello`; the request that opens the WebSocket needs none |

| Client | Its token |
| --- | --- |
| `backtest --remote`, `backtest jobs status` | `--remote-token`, or `QF_REMOTE_TOKEN` |
| `data sync --data-source`, `trade run --data-source` | `--data-source-token`, or `QF_DATA_SOURCE_TOKEN` |
| `quantforge_py.Client` | Its `token` argument, or `QF_REMOTE_TOKEN` ([python-client.md](python-client.md#the-token)) |
| `quantforge::net::client::RemoteClient` | The token `connect` is given |

The two flags are two tokens on purpose: what a backtest's server is sent
never goes to the server a run reads its bars from.

```bash
export QF_DATA_SOURCE_TOKEN='the-token'
quantforge data sync --symbol BTCUSDT --data-source https://qf.example
```

**Only `GET /healthz` is answered without the token,** so that a probe
needs none: it says `ok` and nothing else of the server. Every other path
asks for it first, `GET /version` and a path the server does not answer
among them, so a caller without it learns nothing of what a server
answers.

## What a refusal is

A caller is refused in one of two ways, the same on every surface:

| The protocol's code | Over HTTP | On `/stream` | When |
| --- | --- | --- | --- |
| `unauthorized` | `401`, with `WWW-Authenticate: Bearer` | An `error` frame; after a hello's, the close `4004` | The server takes a token, and the caller sent none, or one the policy does not know |
| `forbidden` | `403` | An `error` frame; after a hello's, the close `4005` | The policy knows the token, which may not do what was asked |

- **The token is asked for before the request is read.** A request without
  it is `unauthorized` whatever else is wrong with it: a query that cannot
  be read, a path no route answers, a version the server does not speak.
- **A market is asked for before anything of it is told:** a range before
  its answer names a segment, a job before its bundle is looked for, a
  `subscribe` before the session follows the market.
- **A refused hello ends the session before it opens; a refused
  `subscribe` is one frame refused,** and the session goes on with the
  markets it follows. A hello is refused for its versions before its
  token.
- **`unauthorized` is in the server's words:** `this server takes a token,
  and the request carries none`, of a session `and the session's hello
  carries none`, or `the token is unknown to this server or has expired`.
  **`forbidden` is in the policy's,** word for word.
- **The command line adds where to give the token:** `; give the server's
  token with --remote-token or QF_REMOTE_TOKEN`, or with
  `--data-source-token or QF_DATA_SOURCE_TOKEN`. The Python package raises
  both codes as `AuthError`, with the code in `code`.

The command line's two policies answer `forbidden` to no one: a server
with a token lets its holder do everything. The code is for a policy that
tells callers apart.

## What a policy is asked

The server asks its policy one question, `check(token, access)`: may
whoever sent this token do this. `token` is `None` where the caller sent
none, or an empty one. `access` is one of four:

<!-- begin: accesses -->
| `Access` | Asked for | What it names |
| --- | --- | --- |
| `Server` | Every HTTP request, before anything of it is read, but one to `/healthz` and the one that opens `/stream`; and a session's `hello` | Nothing: whether the policy knows the token |
| `Subscribe` | A session's `subscribe` | The market |
| `History` | `GET /v1/candles`, and `GET /v1/backtests/{job_id}/provenance` | The market, and the open times of the first and the last bar the answer lets the caller read: those asked for, or the job's, or those of the answer's first and last segment where one reaches further |
| `Job` | `POST /v1/backtests`, and `POST /v1/backtests/{job_id}/rerun` | The kind of job, the market, and the open times of the first and the last bar it reads |
<!-- end: accesses -->

- **A market is whole:** exchange, category, symbol and interval, as a
  `MarketId`, with the category the server resolved where a request left it
  out. A policy that sells some symbols, some intervals or one product line
  reads them from it. `Access::market()` gives it for any of the three that
  name one.
- **A range is of bar open times, both ends included,** in UTC
  milliseconds: what a policy that sells a year of history, or none older
  than a month, compares. `Access::range()` gives it. A `subscribe` has
  none: its bars have no end.
- **A range holds every bar its caller can then fetch.** A candles answer
  names the segments that hold the range's bars, and a segment is fetched
  whole: 1,440 bars, a UTC day of `1m` ones
  ([segment-spec.md](segment-spec.md#windows)). So the policy is asked for
  the range as far as those segments reach, and a caller it refuses there
  is named no segment. A policy that lets a caller read from one bar on
  therefore refuses a range that starts in the middle of a segment: one
  that means to give the whole day of its bound compares the day. A job is
  asked for the range it was submitted with, bar for bar: the server reads
  a job's bars itself, and gives the caller none of them.
- **A job's provenance is asked for as a range is.** It names the segments
  the job's bars came from, the first and the last of which can hold bars
  outside the job's range, so it is answered to a caller that may read the
  job's market from the first of those bars to the last, whoever submitted
  the job. These two answers are the only ones that name a segment.
- **A job has a kind,** `JobKind`, of which there is one, `Backtest`. A
  policy that sells data without compute refuses it.
- **Each request asks `Server` first, then what it names.** A range and a
  provenance ask `Server` and `History`; a submission `Server` and `Job`;
  a hello `Server`; a `subscribe` `Subscribe` alone, with the token its
  session's hello carried.
- **A rerun asks as a submission does,** with the market and the range the
  job ran on: a job is run again only by who may run it now.
- **A session is asked once for a market,** as it subscribes, and not
  again while it follows it. A token that lapses while a session is open
  does not end the session: the port has no word for that.

## Writing a policy

A policy is a type that implements the port, handed to `server::serve` in
the place of the command line's. No route names a policy, so none changes:

```rust
use std::collections::HashMap;
use std::sync::Arc;

use quantforge::{Access, AccessDenied, AccessPolicy, JobKind};

/// What one token may have.
struct Plan {
    symbols: Vec<String>,
    /// The open time of the oldest bar it may read.
    history_from_ms: i64,
    jobs: bool,
}

struct Plans(HashMap<String, Plan>);

impl AccessPolicy for Plans {
    fn check(&self, token: Option<&str>, access: &Access<'_>) -> Result<(), AccessDenied> {
        let token = token.ok_or(AccessDenied::MissingToken)?;
        let plan = self.0.get(token).ok_or(AccessDenied::UnknownToken)?;
        if let Some(market) = access.market()
            && !plan.symbols.iter().any(|symbol| symbol == market.symbol.as_str())
        {
            let reason = format!("this plan holds no bars of {}", market.symbol);
            return Err(AccessDenied::forbidden(reason));
        }
        if let Some((start_open_ms, _)) = access.range()
            && start_open_ms < plan.history_from_ms
        {
            return Err(AccessDenied::forbidden("this plan reads no bars that old"));
        }
        match access {
            Access::Server | Access::Subscribe { .. } | Access::History { .. } => Ok(()),
            Access::Job { kind: JobKind::Backtest, .. } if plan.jobs => Ok(()),
            Access::Job { .. } => Err(AccessDenied::forbidden("this plan runs no such job")),
            // An access a later release adds: refused until it has a rule.
            _ => Err(AccessDenied::forbidden("this plan has no rule for that")),
        }
    }
}

let policy: Arc<dyn AccessPolicy> = Arc::new(Plans(HashMap::new()));
assert_eq!(policy.check(None, &Access::Server), Err(AccessDenied::MissingToken));
```

`server::serve(listener, history, jobs, live, policy, shutdown)` then
answers by it. The crate's own two are `AllowAll`, which lets everyone in,
and `StaticToken`, which lets in whoever sends its one token.

- **A policy answers from memory, and never waits.** It is asked on the
  server's request path, for every request, by many at once: one that
  keeps its records in a database reads them on a thread of its own, and
  answers from the copy it holds.
- **It refuses what it has no rule for.** `Access` and `JobKind` grow by
  variants, so a `match` on either has a last arm, and that arm says no.
- **It never logs a token,** and compares one with what it holds in a way
  that takes as long whatever the token. The example above looks one up in
  a map, which is enough where tokens are long and random; a policy that
  compares them itself compares their digests.
- **Its `reason` is for the caller,** who reads it word for word: lowercase,
  without a trailing period, and saying nothing of another caller.
- **Nothing of billing is in the crate.** What a token has bought, until
  when, and what it has used are the policy's to know: the port carries the
  token and what is asked, and the answer.

The example is the port's own, in its rustdoc, where `cargo test --doc`
compiles and runs it.

## What a policy does not decide

These are answered to any caller the policy lets in at `Server`, whatever
else it would refuse:

| Route | Why |
| --- | --- |
| `GET /version`, `GET /v1/runtime` | What a client needs before it can ask anything else |
| `GET /v1/markets` | It lists the markets the store holds and the span of each, and no bar of any |
| `GET /v1/segments/{hash}` | A segment is named by its hash alone, which two answers give out, a range's and a job's provenance, and the policy decides both, as far as their segments reach. A segment answered to a request with a token is served `Cache-Control: private`, so that no shared cache answers with it a request that has none; one answered to a caller the policy let in without a token is `public`, as on a server that answers anyone. Either is served with `Vary: Authorization`, so a cache hands a copy to no other token. What a client has fetched it keeps, for a year by that header and for good if it likes: a token that is revoked, or allowed less from then on, takes back no segment its holder already read, nor a name it was already given |
| `PUT /v1/bundles/{code_hash}` | A bundle runs only as a job, which the policy decides |
| `GET /v1/backtests`, a job's status, log and result, and its cancel | Jobs are the server's, not a token's: whoever is let in reads and cancels any. A job's result is its trades and its equity, and no bar; its provenance, which names segments, the policy decides |

So the command line's server has no tenants: its one token is its
operator's and their own clients'. A layer that serves strangers decides
more than this port asks, and puts it in front of these routes itself.
Nor does a policy limit how much a caller asks: a number of jobs, of
subscriptions or of requests is a limit of the server, set by `serve run`'s
flags and counted over every caller the policy lets in
([configuration.md](configuration.md#what-a-server-limits)). A caller the
policy does not let in at `Server` takes no turn at a rate, and is told of
no limit. One it lets in has taken its turn by the time the policy is
asked for a market: a request refused `forbidden` for its market counts
like any other, and once the minute's turns are taken it is told of the
rate, and nothing of the market.
