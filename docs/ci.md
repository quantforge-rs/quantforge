# Continuous integration

What a pull request to `main` must pass, what each check runs, and how to
run the same locally. The checks live in `.github/workflows/ci.yml`. CodeQL,
gitleaks and CodeRabbit check every pull request beside them, and the
conformance suite runs live against the exchanges on a schedule
([CONTRIBUTING.md](../CONTRIBUTING.md#the-conformance-suite)). A maintainer
tries a RunsOn runner with the runner pilot
([The runner pilot](#the-runner-pilot)).

## Contents

- [The checks](#the-checks)
- [Required checks](#required-checks)
- [Runners and untrusted code](#runners-and-untrusted-code)
- [Capacity](#capacity)
- [The runner pilot](#the-runner-pilot)
- [Moving a job to RunsOn](#moving-a-job-to-runson)
- [The build cache](#the-build-cache)
- [GitHub's runners](#githubs-runners)
- [Rolling back to GitHub's runners](#rolling-back-to-githubs-runners)
- [Windows and macOS](#windows-and-macos)
- [After the move](#after-the-move)
- [The tests under cargo-nextest](#the-tests-under-cargo-nextest)
- [PostgreSQL](#postgresql)
- [The workers' sandbox](#the-workers-sandbox)
- [The Python package](#the-python-package)
- [The wheels](#the-wheels)
- [The parity contract](#the-parity-contract)
- [Running them locally](#running-them-locally)
- [How long they take](#how-long-they-take)
- [What they are evidence for](#what-they-are-evidence-for)

## The checks

| Check | Runs on | What it runs |
| --- | --- | --- |
| `checks (ubuntu-latest)` | Linux | The file-size budget, `cargo fmt`, then clippy and the tests twice: with every feature, and as the SQLite-only build (`--no-default-features`), which holds no PostgreSQL code ([The tests under cargo-nextest](#the-tests-under-cargo-nextest)). No server is given here, so the PostgreSQL tests skip |
| `package` | Linux | `cargo check` with Rust 1.89, the oldest the crate declares (`rust-version`), with and without the default features; then `cargo publish --dry-run` |
| `postgres 16`, `postgres 17`, `postgres 18` | Linux | The whole suite against each PostgreSQL major [ADR 0001](adr/0001-postgres-client-strategy.md) supports: see [PostgreSQL](#postgresql) |
| `python` | Linux | The Python package, `quantforge-py/`: clippy for its crate with and without the default features, `cargo check` with Rust 1.89, then the wheel maturin builds, installed with its extras, NumPy and pandas, and tested on Python 3.11 and 3.15, on the oldest NumPy and the oldest pandas the extras take, with NumPy alone, and without the extras, the SQLite-only wheel, and the in-place install; the `quantforge` binary is built for the candle reader's tests, which read stores it wrote, and for the worker's, which run bundles on its server and from its own `backtest --strategy`, on SQLite and on the job's PostgreSQL server, version 18; the [parity contract](#the-parity-contract) runs in each of those runs: see [The Python package](#the-python-package) |
| `container` | Linux | The job workers' tests, `tests/workers/`, and the bundles that mean harm, `test_hostile_bundles.py`, once more, with every worker in a container of its own, as `serve run --worker-profile container` starts one: of the worker image of `deploy/Containerfile`, built there from the job's own binary and wheel, by Docker; then that no container outlived its worker: see [The workers' sandbox](#the-workers-sandbox) |
| `wheel (ubuntu-latest)` | Linux | The Python package's wheel for Linux, built for release as it would be published, then installed with its extras and tested on Python 3.11 and 3.15, the candle reader's and the worker's tests on SQLite and on the job's PostgreSQL server, version 16, the worker's on a `serve run` and on a `backtest --strategy` of the binary built there, and the [parity contract](#the-parity-contract) with them; the wheel that passed is kept with the run: see [The wheels](#the-wheels) |
| `checks (macos-latest)`, `wheel (macos-latest)` | macOS, when a maintainer starts them | What `checks` and `wheel` run on Linux, but for the file-size budget and the PostgreSQL server, in `macos.yml`: see [Windows and macOS](#windows-and-macos) |
| `checks (windows-latest)`, `wheel (windows-latest)` | Windows, when a maintainer starts them | The same, in `windows.yml` |

Every check but the four on macOS and Windows runs on every pull request;
none has a path filter. A pull request that changes only documentation can
still break the PostgreSQL legs, which compare the server's catalog to the
DDL in [storage-schema.md](storage-schema.md).

A fork's pull request runs every check on GitHub's standard runners. A
pull request from a branch of this repository runs `checks (ubuntu-latest)`,
`package`, the `postgres` legs, `python`, `container`,
`wheel (ubuntu-latest)`, `analyze` and `scan` on RunsOn's runners in AWS,
which is every check it runs
([Moving a job to RunsOn](#moving-a-job-to-runson),
[Windows and macOS](#windows-and-macos)). A copy of
the repository has no RunsOn runner: there, a pull request between two of
its own branches leaves those jobs waiting for one, until its `ci.yml`,
`codeql.yml` and `gitleaks.yml` take them back to `ubuntu-latest`, as a
rollback does ([Rolling back to GitHub's runners](#rolling-back-to-githubs-runners)).
No check's name
depends on its runner: the `checks` and `wheel` legs are named after their
platform (`name: checks (${{ matrix.os }})`), and `analyze`, CodeQL's job
in `.github/workflows/codeql.yml`, after the job.

## Required checks

Branch protection on `main` requires these checks by name, each from the
app that reports it: a job's check from GitHub Actions, and the others from
code scanning and from CodeRabbit.

<!-- begin: required checks -->
| Check | Workflow | Job |
| --- | --- | --- |
| `checks (ubuntu-latest)` | `ci.yml` | `checks` |
| `package` | `ci.yml` | `package` |
| `postgres 16` | `ci.yml` | `postgres` |
| `postgres 17` | `ci.yml` | `postgres` |
| `postgres 18` | `ci.yml` | `postgres` |
| `python` | `ci.yml` | `python` |
| `wheel (ubuntu-latest)` | `ci.yml` | `wheel` |
| `analyze` | `codeql.yml` | `analyze` |
| `scan` | `gitleaks.yml` | `scan` |
| `CodeQL` | None | Code scanning, from what `analyze` uploads |
| `gitleaks` | None | Code scanning, from what `scan` uploads |
| `CodeRabbit` | None | The CodeRabbit app |
<!-- end: required checks -->

**A merge needs CodeRabbit's approval and every review thread resolved.** The
project has one maintainer, whom GitHub does not let approve their own pull
request, so the one approval `main` requires comes from CodeRabbit
(`.coderabbit.yaml`). It approves, or it requests changes, which block the
merge. A push that changes the diff dismisses the approval, and CodeRabbit
refuses the author's own `@coderabbitai approve`. The rules hold for
administrators too. The `CodeRabbit` check also passes where a review was
skipped or rate limited, but no approval comes with it: the merge waits, and
`@coderabbitai review` asks for the review.

**Each check a job reports is that job's alone.** `tests/workflows.rs`
holds the table to the workflows: a check the table gives a workflow is
the name of one leg of the job it names, and of no other leg of any
workflow, and every pull request to `main` starts that workflow, whose
`pull_request` takes no filter but `branches`, with `main` among them. The
job runs on each of them, too: it has no `if` but `always()`, and one that
needs another job has that, since GitHub skips a job once one it needs has
failed, and counts a skipped required check as passed. A job that calls a
reusable workflow reports that one's jobs, as `<name> / <job>`, and never
its own name, so the table names no such job. A check that no job reports,
or whose workflow a pull request does not start, is waited for forever,
and one that two jobs report could pass a merge on the other job's result. The test fails where it cannot tell: a
row that gives neither `None` nor a workflow and a job, each in a code
span, a filter or a job it cannot read, and a job whose legs' names it
cannot work out, where its `name` could give a required check's: one whose
matrix has an `exclude`, say, whose name takes a value that an expression
gives, or whose matrix holds a value it cannot read exactly, such as a bare
`3.10`, which GitHub writes as `3.1`.

A maintainer adds a check to them once, by its name:

```bash
gh api --method POST \
  repos/quantforge-rs/quantforge/branches/main/protection/required_status_checks/contexts \
  -f 'contexts[]=python'
```

**`container` is not required yet.** It runs on every pull request, since
QUA-343, and blocks no merge until a maintainer adds it to branch protection
and to the table above, as a leg added to a matrix is.

**`python` is required for the golden parity test,** which runs in it: an
SMA cross written in Python has to make the trades, the final equity and
the drawdown of the Rust one's frozen run, digit for digit
([golden-parity.md](golden-parity.md)). The crate's half of the goldens,
the engine held to the same files by the decisions they record, runs in
`checks`.

**`python` and the `wheel` leg on Linux are required for the parity contract
too,** which runs in both of them: the goldens, a run made in Python and a
run a server made are one result, on SQLite and on PostgreSQL
([The parity contract](#the-parity-contract)). It brought no check of its
own. It is one module of the package's suite, which these checks already ran
whole, so nothing was added to branch protection for it.

**No check stands for a matrix's legs,** since QUA-710: branch protection
names each leg of `postgres` and of `wheel` itself. `storage` and `wheels`,
which passed only when every leg had, each started a runner to say what the
legs' own checks said, and ended a run some half a minute after its slowest
leg. So a change to a matrix changes branch protection too:

- **A PostgreSQL major added to `postgres` has to be added to branch
  protection by its name,** such as `postgres 19`, and to the table above. A
  leg that is not required blocks no merge when it fails. The same holds for
  a platform added to `wheel`.
- **A major that is dropped has to be taken out of branch protection** as
  the change merges, since a required check that no job reports is waited
  for forever.

`tests/workflows.rs` fails where the table requires one leg of a job and
leaves another out. It cannot read branch protection, which the maintainer
changes, so the table and the settings are compared by hand:

```bash
gh api repos/quantforge-rs/quantforge/branches/main/protection/required_status_checks \
  --jq '.contexts[]'
```

**No check on macOS or Windows is required,** since QUA-703 and QUA-702: a
maintainer starts them when they are wanted
([Windows and macOS](#windows-and-macos)), and GitHub counts such a run for
no pull request, even on its last commit. A required check that no pull
request starts is waited for forever, so branch protection had to stop
naming the four, which it did on 2026-12-23. A maintainer takes a check out
like this:

```bash
gh api --method DELETE \
  repos/quantforge-rs/quantforge/branches/main/protection/required_status_checks/contexts \
  -f 'contexts[]=checks (windows-latest)' -f 'contexts[]=wheel (windows-latest)'
```

A renamed job is waited for the same way: every merge waits until its new
name replaces the old one in branch protection. That is why a `checks` or
`wheel` leg that is to run elsewhere is given a runner beside its `os` in
the matrix, for `runs-on` to read, never another `os`, which its check is
named after ([Moving a job to RunsOn](#moving-a-job-to-runson)).

## Runners and untrusted code

The Linux and Windows jobs run on [RunsOn](https://runs-on.com), under its
free license for open-source projects: it runs each job on an EC2 instance
of its own in QuantForge's AWS account, and terminates the instance when the
job ends. Every one of them has moved: `checks (ubuntu-latest)`, `package`,
the `postgres` legs, `python` and `wheel (ubuntu-latest)` in `ci.yml`, both
jobs of `windows.yml`, `analyze` and `scan`, the conformance suite's
`testnet` and `publish`, and the runner pilot's `fmt (pilot)`
([Moving a job to RunsOn](#moving-a-job-to-runson)). The two
jobs of `macos.yml` run on GitHub's runner, when a maintainer starts them,
since RunsOn has no macOS runner
([Windows and macOS](#windows-and-macos)). No other job joins them: `tests/workflows.rs` fails a leg on a runner GitHub hosts that
the table of [GitHub's runners](#githubs-runners) does not list. A fork's
pull request brings code that no maintainer has reviewed, so it never runs
in that account. Every workflow keeps these rules, and `tests/workflows.rs`
checks the first three:

- **No workflow runs on `pull_request_target` or `workflow_run`.** Both run
  with the repository's secrets and a token that can write, on behalf of a
  fork's pull request. On `pull_request`, a fork's run gets neither. The
  test finds either name anywhere outside a comment, and fails a workflow
  whose `on` names an event it cannot read, which could be one of them: an
  event spelled other than in lowercase letters, digits and `_`, such as
  one with an escape (`"workflow\u005frun"`), or an alias.
- **The token only reads, unless a job asks for more.** Each workflow sets
  `permissions: contents: read` at the top. A job that needs more asks for
  it in its own block, scope by scope: `analyze` and `scan` ask for
  `security-events: write` to upload what they found. Each line of a job's
  block names one scope and `read`, `write` or `none`. No job sets
  `write-all`, or any one-word grant but `read-all` or `{}`, and the test
  fails a workflow whose jobs it cannot read: a job, or a key of a job's,
  spelled other than in ASCII letters, digits, `-` and `_`, quoted or not,
  such as one with an escape (`"\u0070ermissions"`), or `jobs` written as
  a flow mapping or a list. The test goes by lines and their indents, so it
  also fails a workflow in which a quoted value or a flow collection goes on
  in a line at or left of its key. YAML's specification rules that layout
  out, but parsers read on, where the test would find a key. Only the `]` or
  `}` that ends the collection may stand there. And it fails one that holds
  what YAML's parsers do not all read alike: a tag, such as `!!str` or the
  `!` that starts `if: !cancelled()`; an anchor or an alias whose name holds
  more than letters, digits, `-` and `_`; in a flow collection, a plain value
  that starts with `?` or `:`, or a `:` against a bracket; a byte order mark;
  and whitespace other than a space, a tab and a newline, since parsers end
  a line at a lone carriage return, where the test would not.
- **A fork's pull request runs on GitHub's runners.** A workflow on `push`,
  `schedule` or `workflow_dispatch` alone runs no fork's code, and may take
  any runner. In any other workflow, every job runs on one of the images
  GitHub lists for a public repository, by its exact label
  (`ubuntu-latest`, `windows-2025`, `macos-15` and the others the test
  names), outright or as `${{ matrix.os }}` over a matrix that writes each
  out. Each label counts whole, as GitHub reads it, so
  `'ubuntu-latest windows-latest'` is one label, and no image's. Only a
  quoted scalar's own pair of quotes comes off, as YAML reads it, so
  `"'${{ matrix.os }}'"`, or quotes in a block scalar, give a label such
  as `'ubuntu-latest'`, quotes and all.
  On `pull_request`, and where another workflow calls it, a job may
  instead ask first where the pull request comes from, as `package` does:

  ```yaml
  runs-on: ${{ github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name != github.repository && 'ubuntu-latest' || format('runs-on={0}-package/runner=2cpu-linux-x64/family=m8a.*+c8a.*/extras=s3-cache', github.run_id) }}
  ```

  A pull request from a fork, or from a fork since deleted, gets
  `ubuntu-latest`. A pull request from a branch of this repository, a push,
  a schedule and a dispatch get the RunsOn runner. A matrix job gives each
  leg its `os`, and a runner beside it where the leg moves, as
  [Required checks](#required-checks) says. It puts
  `(matrix.os || 'ubuntu-latest')` in place of `'ubuntu-latest'`, so that a
  fork's leg without an `os` still runs on GitHub's runners, and
  `matrix.runner || matrix.os` in place of the `format(…)`. The test takes
  the condition word for word, on one line or folded, and the runner a
  fork gets only as one of GitHub's images in quotes, or in that matrix
  form, with the expression all the `runs-on` holds: GitHub would join
  what a second `${{ … }}` gives to the first's.
  It reads a matrix only where the job's `strategy` writes out an
  `os` at least, under that name in any case, as GitHub reads a matrix's
  variables, spells every key in ASCII letters, digits, `-` and `_`,
  quoted or not, with no escape such as `"\u006fs"`, and takes no part of
  it from an expression. Any other `runs-on` fails it: a RunsOn label in any
  of its forms (`runs-on=…`, `runs-on/…` or a bare `runs-on`), a label from
  a variable, one that only looks like GitHub's (`ubuntu-custom`), or any
  other runner's. So does a job that calls a workflow of another repository,
  whose runners the test cannot read. On any other event,
  `pull_request_review` and `pull_request_review_comment` among them, which
  run a fork's code too, the condition catches nothing, so every job runs on
  one of GitHub's images, and none calls another workflow. The test reads
  the workflows line by line and fails closed: an event it cannot read, such
  as an alias (`on: *events`), counts as one that runs a fork's code, and
  `jobs`, or a job, written on one line fails it, as do the jobs the
  second rule cannot read. An image GitHub adds, or an event found to run
  no fork's code, joins the test's list before a workflow takes it.
- **A maintainer approves each run of an outside contributor's pull
  request**, after reading what it changes under `.github/`. A fork can
  rewrite a workflow in its own pull request, the check above included.
  The repository requires approval for every external contributor's run,
  and that approval is all that stands between such a rewrite and a RunsOn
  runner. Outside `.github/`, nothing of a pull request's runs before
  `analyze` and `scan`: each checks its runner with the base revision's
  `scripts/no-exchange-keys.sh`, checked out first, and only then checks
  out the revision it scans, so a fork's own copy of the script cannot
  touch the result that judges it.
- **No job caches with the runner's own role.** The jobs of `ci.yml` that
  build keep their entries in the stack's bucket
  ([The build cache](#the-build-cache)) through RunsOn's agent, which follows
  GitHub's scopes: a job writes its own branch's or pull request's entries,
  and reads those, its base's and the default branch's. So a pull request
  never writes what `main` or another pull request restores. With RunsOn's
  cache isolation, on in the stack (`EnableCacheIsolation`), the entries lie
  under `scoped-cache/`, for which a broker gives the agent credentials
  against the job's own token. The runner's role alone has no access there,
  as its policy read on 2026-12-27; it can read and write the bucket's
  shared `cache/` prefix. RunsOn bounds those credentials by the repository
  and names no bound by the branch, so the scopes hold for what goes through
  the agent, and are no trust boundary among those who can write to the
  repository. That is why `testnet` and `publish`, which hold a secret,
  restore nothing from the bucket. And no job uses `runs-on/cache`,
  sccache's S3 backend or any other client that writes to the bucket itself,
  where not even the scopes would hold. RunsOn's own copies of actions lie
  under `cache/`, and a runner takes one only where its files match the
  commit GitHub resolved ([The runner pilot](#the-runner-pilot)).
- **Secrets stay with trusted events.** The conformance suite takes its
  testnet keys from its environment, on a schedule or a maintainer's
  dispatch, and hands them to its one step that runs the suite, on a RunsOn
  runner that ends with the job. `publish.yml` takes the registry token, and
  only a maintainer dispatches it. Its job names the `crates-io`
  environment, so every run, a dry run too, waits for that environment's
  reviewers once it has some. A dispatch is a dry run unless it sets
  `dry-run` to `false`: the release check, which ends in `cargo publish
  --dry-run`, then runs alone, and the step that is handed the token is
  skipped ([RELEASE.md](../RELEASE.md)). No workflow that runs on a pull
  request names a secret, and no workflow asks for an OIDC token
  (`id-token: write`).

QUA-677 checked what holds in AWS. RunsOn's GitHub App is private and
installed on this repository alone, and the organization lets no other
repository use self-hosted runners. A repository is added to both only
after a licensing review: the free license covers open-source and
non-commercial work, and work for an employer, a client or a paid service
needs a paid one. The runner's role reads none of the stack's secrets or
parameters, starts or ends no instance and passes no role. The runners
have a network of their own, with no inbound rule and no route to anything
else of the project's, and RunsOn's setup pages are off.

**No scan runs outside the workflows.** QUA-683 read the repository's
settings on 2026-12-22 for a scan that GitHub runs without a workflow file,
and for runs of one:

- **CodeQL's default setup is off** (`not-configured`). `analyze` is the
  advanced setup that replaced it, and the repository's one dynamic run,
  on 2026-08-06, was default setup's last. Turned on, default setup runs on
  GitHub's standard runners, or on a runner whose label it is given, and on
  a fork's pull requests too: a RunsOn label there would take a fork's code
  to AWS, so it stays off while `analyze` runs.
- **Dependabot runs no job.** Its alerts and its security updates are off,
  and the repository has no `dependabot.yml`. No code security
  configuration of the organization's is attached to the repository, and
  none is a default for it.
- **GitHub's secret scanning and its push protection were off** for the
  repository, though [SECURITY.md](../SECURITY.md) lists them; `scan` is
  the secret scan that ran. Turned on, they run on GitHub's servers, on no
  runner of the repository's. The same holds for CodeRabbit's check.
- **No workflow runs on a tag.** Tags are made by hand, and `publish.yml`
  runs on a maintainer's dispatch alone ([RELEASE.md](../RELEASE.md)).

## Capacity

RunsOn launches each runner in eu-central-1 (Frankfurt), where two EC2
quotas of the account cap how many run at once. Each counts vCPUs. QUA-678
read them, and what else draws on them, on 2026-12-20, and QUA-680,
QUA-681 and QUA-683 again on 2026-12-22; the commands and what they
returned are attached to each issue. The table is QUA-707's reading, of
2026-12-27 at 23:16 UTC, and QUA-713 read the same at 23:20, before it gave
jobs larger runners.

| Quota | Code | Applied | AWS's default | What counts |
| --- | --- | --- | --- | --- |
| Running On-Demand Standard (A, C, D, H, I, M, R, T, Z) instances | `L-1216C47A` | 128 vCPUs | 5 | Each running On-Demand instance of those families |
| All Standard (A, C, D, H, I, M, R, T, Z) Spot Instance Requests | `L-34B43A08` | 128 vCPUs | 5 | Each running Spot instance of those families, and each open request for one |

- **Nothing else draws on them.** The region held no instance, no Spot
  request or fleet, no Auto Scaling group and no capacity reservation, and
  the usage metrics of both quotas had recorded nothing in the 30 days
  before. RunsOn's own service runs on Fargate, which neither quota counts.
  The quota of every other family, the GPU ones among them, is 0 there, so
  RunsOn can launch the standard families alone.
- **Both quotas are 128 vCPUs, up from 32.** The maintainer had Spot's
  increase filed on 2026-12-23 at 10:39 UTC, and AWS closed the request on
  2026-12-24. On-Demand's was filed on 2026-12-27 at 16:32 UTC, after a
  reading that found no instance and no Spot request in the region, and
  closed at 20:57 UTC that day. The reading of 23:16 UTC found RunsOn's
  seven runners of a merge to `main`, 14 vCPUs, all on Spot, and no other
  instance. Spot had held 56 vCPUs at most by then, more than its old quota,
  and the trial of the sizes below filled the new one. The readings below
  are from before, when both quotas were 32 vCPUs. Asking for an increase is
  a change of its own, made only once the maintainer authorizes it.
- **The reading of 2026-12-22 found the same,** as QUA-680 moved its
  jobs: both quotas at 32 vCPUs, no request in the history of either,
  and no instance and no Spot request in the region but RunsOn's runners of
  that pull request's own runs. By the Spot quota's usage metric those runs
  held 10 vCPUs at most, and the On-Demand quota's recorded nothing.
- **And so did the reading at 01:50 UTC that day,** before QUA-681 moved
  `python`, the Linux leg of `wheel` and `wheels`: both quotas at 32
  vCPUs, no request in the history of either, and no instance and no Spot
  request in the region.
- **And so did the reading at 13:04 UTC that day,** before QUA-683 moved
  `analyze`, `scan`, `testnet` and `publish`: both quotas at 32 vCPUs,
  no request in the history of either, and no instance and no Spot request
  in the region. In the 72 hours before, the Spot quota's usage metric read
  14 vCPUs at most, QUA-681's run, and the On-Demand quota's nothing.
- **The reading of 2026-12-23 found both quotas unchanged,** and no request
  for either, once every Linux job had moved. The Spot quota had been full
  twice that day ([After the move](#after-the-move)).
- **The reading at 11:49 UTC that day,** before QUA-702 moved the Windows
  jobs, found both quotas at 32 vCPUs, and one request: the Spot
  quota's, for 128 vCPUs, which the maintainer had filed that morning and
  AWS had not decided (`CASE_OPENED`). The region held RunsOn's runners of
  one other pull request's run, 18 vCPUs, and nothing else.

**A third quota dropped some of RunsOn's webhooks until 2026-12-27.** RunsOn
hears of a job queued for it from GitHub's `workflow_job` webhook, which a
Lambda function of its stack takes in. The account ran at most 10 Lambda
executions at once in the region (`L-B99A9384`), shared by RunsOn's six
functions, and a push sends more webhooks at once than that: in the push
QUA-683 measured on 2026-12-22, ten ran at once and six were throttled, four
of them a job's `queued`. GitHub does not send a webhook again that it could
not deliver. The function, which takes every job's webhook, GitHub's
runners' too, was throttled 140 times in the 72 hours to that day, from
2026-12-20 on. RunsOn found `postgres 16`, whose webhook was lost, 25
seconds into that run, but `analyze`, the one job of its run, only at its
sweep of the repositories active of late, which comes at most five minutes
apart: 4 minutes 12 seconds after GitHub queued it. So a run of one job, as
`analyze`, `scan` and `testnet` are, can wait five minutes more for its
runner where its webhook is lost, and a required check with it.

**That quota is 1,000 now,** AWS's default. The maintainer had the increase
filed on 2026-12-27 with On-Demand's, and AWS closed the request at 21:50 UTC
that day. From then to 23:17 UTC, over four pushes to pull requests, two of
them 20 seconds apart, and two merges to `main`, the functions ran 241 times,
12 at once at most, and none was throttled. Each of those pushes' and merges'
50 jobs had its runner within 26 seconds. None was throttled either in the
trial of the sizes below, whose rounds asked for up to 27 runners within a
minute or so.

**A Linux job takes two vCPUs, or the runner this table gives it.** Without
a row, it takes `runner=2cpu-linux-x64`, RunsOn's default runner: two vCPUs
on x86-64, of the `m8` and `r8` families, on Spot, but for `testnet`, which
asks for On-Demand (`spot=false`). Neither the repository nor the
organization holds a RunsOn configuration that would define it otherwise.

<!-- begin: sizes -->
| Workflow | Job | Runner | Why this size |
| --- | --- | --- | --- |
| `ci.yml` | `checks` | `runner=4cpu-linux-x64/family=m8a.*+c8a.*` | Eight vCPUs save 16 seconds |
| `ci.yml` | `package` | `runner=2cpu-linux-x64/family=m8a.*+c8a.*` | It ends in under two minutes, long before the others |
| `ci.yml` | `postgres` | `runner=4cpu-linux-x64/family=m8a.*+c8a.*` | Eight vCPUs save 8 seconds a leg |
| `ci.yml` | `python` | `runner=16cpu-linux-x64/family=m8a.*+c8a.*` | Its seven runs of the suite share it, all at once |
| `ci.yml` | `wheel` | `runner=8cpu-linux-x64/family=m8a.*+c8a.*` | It saves 21 seconds over four |
| `codeql.yml` | `analyze` | `runner=8cpu-linux-x64/family=m8a.*+c8a.*` | It saves 52 seconds over four |
<!-- end: sizes -->

**The sizes were measured on 2026-12-27,** for QUA-713, by a trial that ran
the steps of each job as `main` had them (`9050ba9`) on each runner side by
side, three times, from a branch that was not merged. Each cell is the
median time of the job, from its first step to its last, and what a run costs
on average at that day's Spot price of its type and zone, with half a minute
to boot and before the disk and the address. In every job that restores the
build cache, each run restored a full entry. The rule: of two sizes, the
smaller, unless the larger saves 20 seconds or more.

| Job | 2 vCPUs, `m8` and `r8`, as before | 2, `m8a` and `c8a` | 4, `m8a` and `c8a` | 8, `m8a` and `c8a` |
| --- | --- | --- | --- | --- |
| `python` | 936 s, $0.015 | 663 s, $0.011 | 431 s, $0.016 | **361 s, $0.025** |
| `analyze` | 760 s, $0.012 | out of memory | 388 s, $0.014 | **336 s, $0.023** |
| `postgres 16` | 463 s, $0.008 | 338 s, $0.006 | **260 s, $0.010** | 252 s, $0.019 |
| `wheel (ubuntu-latest)` | 454 s, $0.007 | 315 s, $0.005 | 232 s, $0.008 | **211 s, $0.015** |
| `checks (ubuntu-latest)` | 372 s, $0.007 | 279 s, $0.005 | **214 s, $0.008** | 198 s, $0.015 |
| `package` | 128 s, $0.002 | **101 s, $0.002** | 75 s, $0.004 | not tried |
| `scan` | **12 s, $0.001** | 11 s, $0.001 | 10 s, $0.001 | not tried |

- **The AMD families alone save a fifth to a third,** at the same two vCPUs
  and for less money: `m8a` and `c8a`, whose cores are faster than those of
  the `m8i` types that `2cpu-linux-x64` got each time. A label names both, so
  that Spot has a choice, and ends each in `.*`: RunsOn reads `m8a` alone as
  every family that starts so, `m8azn` among them.
- **A push's slowest job went from 936 seconds to 361** in the trial, and its
  nine jobs from about $0.07 to $0.10 on Spot.
- **`m8azn`, faster still on one core, is not worth its price.** On four
  vCPUs `wheel` took 216 seconds there, 16 less than on `m8a` and `c8a`, for
  $0.013.
- **`package` stays on two vCPUs,** though four save it 26 seconds: no push
  waits for it. **`scan` keeps the default runner,** which no other makes
  faster by more than two seconds.
- **`python` has taken sixteen since QUA-714,** which the trial did not try:
  its seven runs of the suite went one after another there, each on eight
  worker processes at most, and would have gained nothing. They go at once
  now, as its builds do ([The Python package](#the-python-package)). In nine
  runs of the job on 2026-12-28 with a full cache entry, on `c8i`, `c8id` and
  `m8i` types, before this table gave it the AMD ones, it took 207 to 214
  seconds, where the trial had 361 on eight.
- **`c8a` has half the memory of `m8a`.** On two vCPUs that is 4 GB, in which
  `analyze` ran out of memory in each of its three runs. On the sizes above,
  the most a job held was seven tenths of what its runner had: `package` 2.6
  GB of 3.8, and `analyze` 9.9 GB of 15.7, both on `c8a`.

**A Windows job takes four,** as `image=windows25-full-x64/cpu=4/family=m8i`:
Windows on four vCPUs of the `m8i` types, on Spot. The maintainer chose the
size on 2026-12-23, from a trial of 2, 4 and 8
([Windows and macOS](#windows-and-macos)).

**No job takes another.** `tests/workflows.rs` reads the table of sizes and
fails a job that can take another runner than its own: one the table sizes
takes that runner, both of its parts in the one label, and nothing that
sizes it further, and any other job takes the two-vCPU runner or the Windows
one. So it fails a runner with another name, one sized with `cpu=`, `ram=`
or `family=`, one that boots a Windows image other than by the Windows
runner's three parts, whole and in one label, or one from a warm pool
(`pool=`), whose instances hold vCPUs while they wait. It reads each label
that the job's `runs-on` can give, in upper case or lower: written there,
alone or in a list, or as a literal of its expression, or given by its
matrix to a variable the expression reads. It follows the expression's `||`,
its `format(…)` and its parentheses as GitHub does, however they are spaced,
and lets the condition before a `&&`, which gives no label, ask anything. A
number in a label may come from `github.run_id` or `strategy.job-index`. The
rest of a workflow chooses no runner and is not read for one: a step's
`cpu=4` is its own. A row of the table fails, too, where its job does not
take its runner, where it names another runner than RunsOn's x64 ones of 2,
4, 8 or 16 vCPUs, or fewer than two families. The rule fails closed, as
those above do. It refuses a label from anywhere else, such as `vars`,
`inputs`, `needs` or `fromJSON(…)`, a matrix that does not write each value
out, a label that holds an escape, a space, a tag or an alias, a label or a
list that goes on below its line, unless it is one whole expression, and a
job that calls another repository's workflow. It does not tell a matrix's
legs apart: a variable counts as each value it is given, and as none, beside
each value of another. So a matrix gives a leg its label whole, as
`matrix.runner` does above. A label put together from parts, such as
`runs-on/runner=${{ matrix.size }}`, fails where any of their values would
make another runner, though no leg has them together.

**A push runs ten Linux jobs at once.** Every Linux job has moved, and a
push to a pull request starts all ten with its run: the Linux legs of
`checks` and `wheel`, `package`, the three `postgres` legs, `python`,
`container`, `analyze` and `scan`. None waits for another, so a run ends with
its slowest job. Ten runners hold 54 vCPUs: sixteen for `python`, eight each
for `wheel` and `analyze`, four each for `checks` and the three `postgres`
legs, and two each for `package`, `container` and `scan`. In the 30 days to
2026-12-20, nine Linux jobs at once was the most, all of one push, and no two
pull requests' Linux jobs ran at the same time.

**No job caps its legs with `max-parallel`.** Until QUA-710 `postgres` ran
two legs at a time, a cap that held back the third leg and not its vCPUs:
RunsOn starts an instance for each job queued for it, and GitHub lists a leg
that waits for its turn as queued from the start of its run. So a push held
the same 18 vCPUs, on two each, the third leg's runner idle among them, and
`postgres 18` waited 16 minutes at the median ([Moving a job to
RunsOn](#moving-a-job-to-runson) has the runs that showed it).

**Two pushes at once fit either quota.** They hold 108 of its 128 vCPUs, so
they fit On-Demand alone where Spot has no room. `tests/workflows.rs` counts
104 of them, a runner for each required check of a job, of the size the
table of sizes gives it, and fails where two pushes hold more than a quota
the page states; `container`, which is not required yet, has the other two
of each push. A third push, 162 vCPUs in all, goes past Spot's quota, and
RunsOn launches the last of it On-Demand, as "When there is no room" says
below: so it did in the trial, where Spot's quota filled up, for 16 of its
jobs, none of which waited longer for its runner.

**What else runs beside them.** `analyze` and `scan` also run after a
merge to `main` and on their schedules, the six jobs of `cache.yml` after a
merge and once a day, `testnet` on its schedule, and `scan`, `testnet`,
`publish` and the [runner pilot](#the-runner-pilot) on a dispatch, one runner
each, and the Windows jobs on a dispatch, two runners of four vCPUs. No push
to a pull request cancels any of them. A merge to `main` starts eight
runners, 22 vCPUs: `analyze`'s eight, and two each for `scan` and the six of
`cache.yml`, which end without a build where `main` has their entries, as
after most merges ([The build cache](#the-build-cache)). Beside two pushes
that makes 130 vCPUs, two more than one quota holds, and a run of both
Windows jobs as well 138: RunsOn launches the last of them On-Demand.

<!-- begin: capacity -->
| Workflow | Job | RunsOn runners at once | `max-parallel` | Longest run in the 30 days | `timeout-minutes` |
| --- | --- | --- | --- | --- | --- |
| `ci.yml` | `checks` | 1 of four vCPUs, the `ubuntu-latest` leg | none | 10 min | 60 |
| `ci.yml` | `package` | 1 | none | 4 min | 30 |
| `ci.yml` | `postgres` | 3 of four vCPUs, one for each leg | none | 9 min | 30 |
| `ci.yml` | `python` | 1 of sixteen vCPUs | none | 34 min | 45 |
| `ci.yml` | `wheel` | 1 of eight vCPUs, the `ubuntu-latest` leg | none | 16 min | 60 |
| `ci.yml` | `container` | 1 | none | it has not run | 45 |
| `cache.yml` | `checks` | 1, after a merge to `main` and once a day | none | it has not run | 45 |
| `cache.yml` | `package` | 1, as `checks` | none | it has not run | 30 |
| `cache.yml` | `postgres` | 1, as `checks` | none | it has not run | 30 |
| `cache.yml` | `python` | 1, as `checks` | none | it has not run | 45 |
| `cache.yml` | `wheel` | 1, as `checks` | none | it has not run | 45 |
| `cache.yml` | `container` | 1, as `checks` | none | it has not run | 45 |
| `macos.yml` | `checks` | none, on a maintainer's dispatch | none | 14 min | 60 |
| `macos.yml` | `wheel` | none, on a maintainer's dispatch | none | 18 min | 60 |
| `windows.yml` | `checks` | 1 of four vCPUs, on a maintainer's dispatch | none | 27 min | 60 |
| `windows.yml` | `wheel` | 1 of four vCPUs, on a maintainer's dispatch | none | 21 min | 60 |
| `codeql.yml` | `analyze` | 1 of eight vCPUs | none | 10 min | 30 |
| `gitleaks.yml` | `scan` | 1 | none | 3 min | 15 |
| `conformance.yml` | `testnet` | 1, on its schedule | none | 2 min | 30 |
| `publish.yml` | `publish` | 1, on a maintainer's dispatch | none | it has not run | 60 |
| `runner-pilot.yml` | `fmt` | 1, on a maintainer's dispatch | none | under a minute | 30 |
<!-- end: capacity -->

The longest runs are on GitHub's standard runners, which have four vCPUs
on Linux and Windows: Windows `checks` is timed on the one it has taken
since 2026-12-14. On RunsOn's two vCPUs the moved Linux jobs took 1.2 to 1.8
times as long ([Moving a job to RunsOn](#moving-a-job-to-runson)), and on
its four the Windows jobs took less time than there
([Windows and macOS](#windows-and-macos)).
`tests/workflows.rs` holds the workflows to this table: every job has a
row, with its `max-parallel` and its `timeout-minutes` as its workflow sets
them.

**What cancels a job:**

- **A newer push cancels the run before it** (`cancel-in-progress: true`)
  in `ci.yml`, `codeql.yml` and `gitleaks.yml`, each grouped by its ref, and
  a newer dispatch the one before it on its branch in `macos.yml` and
  `windows.yml`.
  RunsOn 3.8 removes a cancelled job's runner at once, so a superseded run
  gives its runners back. A runner idles for up to ten minutes first only
  under `AppGithubApiStrategy=conservative`, which the stack does not set,
  or while RunsOn runs short of GitHub API tokens. The newer run does not
  wait for the older one's instances to end: until they have, the two count
  as two pushes, which fit either quota, as above. A third push in that
  time, to the same pull request or another, goes past Spot's quota and on to
  On-Demand's.
- **`cache.yml` is never cancelled:** a job saves its entry only as it ends,
  so a run goes on when another merge comes, whose run waits for it. GitHub
  keeps one run waiting, the last merge's.
- **`conformance` is never cancelled:** one run at a time, so that no run
  stops between its buy and its sell-back, holding one runner for 30
  minutes at most.
- **A failing leg cancels no other** (`fail-fast: false`): each leg is a
  required check of its own, so each runs to its end, and holds its runner
  no longer than its timeout.
- **Every job states its timeout.** `timeout-minutes` ends a job that
  hangs, which GitHub would otherwise leave running for six hours, and
  whose instance RunsOn would end only after `RunnerMaxRuntime`, 720
  minutes. In those 30 days a Windows `checks` leg on an 8-core runner ran
  for 11.4 hours before it ended as cancelled. Where a job had no timeout,
  the one it now states is at least twice its longest run, which leaves
  room for a cold cache and for a runner with half the vCPUs of GitHub's;
  `postgres`, `wheel` and `conformance` keep the timeouts they had.
  `python`'s went from 45 minutes to 90 as it moved to RunsOn's two vCPUs,
  and back to 45 as it took sixteen. The longest it now has to hold is a
  fork's run on GitHub's four vCPUs, one suite after another: the 34 minutes
  of the table are such a run's, from before its tests ran on more than one
  process.
  `tests/workflows.rs` fails a job that states no timeout, or one of
  more than 120 minutes. A job that calls another workflow fails if it
  states one, since GitHub takes none there: the called workflow's jobs
  state theirs.

**When there is no room:**

- **Spot first.** RunsOn asks for each runner on Spot,
  price-capacity-optimized, but for `testnet`'s, which it launches
  On-Demand. When Spot's quota is full
  (`MaxSpotInstanceCountExceeded`), it alerts, holds off Spot for a while
  and launches the runner On-Demand. Two Spot interruptions within 15
  minutes send new launches On-Demand for 30 (`SpotCircuitBreaker` is
  `2/15/30`), and a job whose Spot runner AWS takes back is run again on
  On-Demand, twice at most.
- **On-Demand full: the job waits.** When the On-Demand quota is full
  (`VcpuLimitExceeded`), RunsOn tries again a minute later, for as long as
  it takes, without counting the wait against the job's launch attempts,
  and alerts once an hour at most; other launches wait out the same
  minute. Where AWS has no capacity for the types in one zone
  (`InsufficientInstanceCapacity`), it asks the other zones, then retries
  until a launch succeeds. GitHub fails a job that has waited in its queue
  for 24 hours.
- **A fork's pull request never waits for AWS:** it runs on GitHub's
  runners ([Runners and untrusted code](#runners-and-untrusted-code)).

**What a runner costs.** Prices in eu-central-1, before tax, read on
2026-12-20 for Linux and on 2026-12-23 for Windows, whose license they
include, and on 2026-12-27 for the AMD types:

| Runner | Per hour |
| --- | --- |
| Linux on Spot, the two-vCPU `m8` and `r8` types | $0.053 to $0.096 across types and zones that day; $0.047 to $0.111 in the week before |
| Linux On-Demand, the same types | $0.12045 for `m8i-flex.large`, the cheapest, to $0.2794 |
| Linux on Spot, `m8a` and `c8a` of two vCPUs | $0.054 to $0.070 across types and zones that day; $0.050 to $0.074 in the week before |
| The same of four vCPUs | $0.114 to $0.130; $0.098 to $0.133 |
| The same of eight vCPUs | $0.225 to $0.244; $0.209 to $0.252 |
| Linux On-Demand, `c8a` and `m8a` | $0.123 and $0.146 for two vCPUs, $0.246 and $0.292 for four, $0.492 and $0.583 for eight |
| Windows on Spot, the four-vCPU `m8i` types | $0.214 to $0.262 across types and zones that day; $0.209 to $0.262 in the week before |
| Windows On-Demand, the same types | $0.4157 for `m8i-flex.xlarge`, $0.4376 for `m8i.xlarge` and $0.4982 for `m8id.xlarge` |

On the cheapest type, a runner that falls back to On-Demand costs about
twice what it costs on Spot; RunsOn names no On-Demand order for a family,
so AWS's choice of type sets the rest. In the 30 days to 2026-12-20 the
Linux jobs ran 7,386 minutes on
GitHub's runners: with a minute's minimum and half a minute to boot each,
some 140 runner-hours, about $8 on Spot and $17 On-Demand, before the disk
and the public IPv4 address each instance has while it runs, and before
the longer runs of a runner with two vCPUs. GitHub's standard runners,
which run a fork's jobs and every job that has not moved, cost a public
repository nothing. A budget of $10 a day on the stack's tagged costs
(`runs-on-app-daily-budget`) alerts once a day's spend passes it.

**Who is told.** RunsOn's alerts, of a failed launch, a full quota or Spot
falling back, and its daily cost report go to the stack's SNS topic, whose
one subscription, confirmed, is the maintainer's email address. The budget
alerts the same topic. No CloudWatch alarm watches the runners.

**Before more run at once.** A change that lets more vCPUs run at once,
such as another leg of a matrix, another job moved, a larger runner or a
pool, first reads the quotas as AWS applies them, and what else draws on
them:

```bash
aws service-quotas get-service-quota --service-code ec2 --quota-code L-1216C47A --region eu-central-1
aws service-quotas get-service-quota --service-code ec2 --quota-code L-34B43A08 --region eu-central-1
aws service-quotas get-service-quota --service-code lambda --quota-code L-B99A9384 --region eu-central-1
aws service-quotas list-requested-service-quota-change-history --service-code ec2 --region eu-central-1
aws service-quotas list-requested-service-quota-change-history --service-code lambda --region eu-central-1
aws ec2 describe-instances --region eu-central-1 --filters Name=instance-state-name,Values=pending,running
aws ec2 describe-spot-instance-requests --region eu-central-1 --filters Name=state,Values=open,active
```

`get-service-quota` gives the value AWS applies; a request in the history
is no quota until AWS applies it. The change goes in only where its new
worst case fits beside what else runs in the region, and it updates this
section, its table and the date of the reading in the same change.

## The runner pilot

`.github/workflows/runner-pilot.yml` tries a RunsOn runner outside a pull
request: whether RunsOn launches one, and what it is. Its job, whose check
is `fmt (pilot)`, runs the steps of `checks (ubuntu-latest)` up to its fmt
step on `runs-on=${{ github.run_id }}/runner=2cpu-linux-x64`, a RunsOn
runner of 2 vCPUs on x64, which RunsOn starts as a Spot instance where it
can. That is no required check, so a run of the pilot neither passes nor
blocks a merge.

Until QUA-685 a second leg, `fmt (baseline)`, ran the same steps on
`ubuntu-latest`, to compare the two runners before any check moved. It was
the last Linux job on GitHub's runners but for a fork's, and is gone since
every Linux job runs on RunsOn.

Only a maintainer's dispatch runs the pilot, never a pull request, so no
fork's code reaches its RunsOn runner. A copy of the repository skips it,
having no RunsOn runner to give it. Two inputs make the first attempt of a
run go wrong, so that a re-run has something to put right:

```bash
# on main, or on the branch that --ref names
gh workflow run runner-pilot.yml
# the check fails on the first attempt, for a re-run to pass
gh workflow run runner-pilot.yml -f fail=true
# the first attempt waits 5 minutes before the check, for a cancel to land
gh workflow run runner-pilot.yml -f hold=5
gh run cancel <run>
# the job that failed or was cancelled, once more
gh run rerun <run> --failed
```

It keeps a report with the run for each attempt, as the artifact
`runner-pilot-attempt-<n>`, whether the check passed or failed: the
runner, its image and system, its CPUs, memory and disk; the versions of
rustup, rustc, cargo, rustfmt and git; whether the cache hit; and what the
check found, and in how long. On a RunsOn runner the report adds the EC2
instance as its metadata service describes it: its id, type, architecture,
image, zone and lifecycle, and the account, cut to its last four digits.
Where that service does not answer, the report says so, and the check runs
all the same. A re-run keeps the reports of the attempts before it. A cancelled attempt
keeps none, but each line of its report is in its log too, as far as it
got.

It keeps a cache entry of its own, under the key `pilot`: a run that finds
none saves one, and the next run restores it.

**What the pilot found** on 2026-12-20, for QUA-679, with both its legs, in
five runs of one commit, three of them run again, and a run of the rollback
below:

- **The RunsOn leg ran on an EC2 Spot instance of its own each time,** in
  QuantForge's account: an `m8i.large` or an `m8id.large`, 2 vCPUs and
  7.6 GiB on x86-64, in each of eu-central-1's three zones, under RunsOn
  3.8.0. Its image was RunsOn's Ubuntu 24.04, where `ubuntu-latest` was
  Ubuntu 26.04, with 4 vCPUs and 15.6 GiB. Both had rustc and cargo
  1.100.1, rustfmt 1.11.0 and git 2.56.1.
- **It waited 19 to 21 seconds for its runner,** the instance's start
  among them, and ran 19 to 24; GitHub's leg waited 6 to 22 seconds and ran
  11 to 22. The check itself took 1.6 to 1.7 seconds on the RunsOn leg, and
  1.6 to 2.8 on GitHub's.
- **The cache is GitHub's on both runners.** Without `extras=s3-cache`,
  `Swatinem/rust-cache` keeps its entries in GitHub's cache service, not in
  the stack's bucket. The first run missed on both legs and saved 69.5 MB,
  and the next restored it on both, the RunsOn leg at 22 MB/s and GitHub's
  at 33. A key names no image: after the rollback, the leg on GitHub's
  runner restored the entry the RunsOn leg had saved.
- **RunsOn keeps its own in the stack's bucket:** each runner's
  configuration and telemetry, its job's metrics, and the actions it
  downloads, under `cache/actions/v1/`, which every runner of the stack can
  write. A runner takes an action from there only where its files match the
  commit GitHub resolved it to, and from GitHub otherwise
  ([RunsOn's action downloads](https://runs-on.com/docs/performance/caching/action-downloads/)).
- **Each leg kept its report with the run,** from either runner.
- **A check that failed, a run cancelled in a step and one cancelled
  before its runner came** each passed when run again with
  `gh run rerun --failed`, every attempt on an instance of its own.
- **Every instance ended with its job.** RunsOn started one for each job
  queued for it, eight in all. Each that ran a job, the failed and the
  cancelled one among them, shut itself down 15 to 19 seconds after its
  job ended, and was terminated within 30. RunsOn terminated the one whose
  job was cancelled before it started 16 seconds after the cancel. No
  instance, volume, network interface or Spot request was left behind.
- **RunsOn makes `fsync` return at once,** as its runner reports, unless
  the label asks for `extras=real-fsync`.

## Moving a job to RunsOn

A job moves to a RunsOn runner by its `runs-on` alone, and its check keeps
its name ([Required checks](#required-checks)): a check renamed in the move
would never be reported under the name branch protection waits for, and
would block every merge.

- **A job named after itself,** such as `package` or `python`, keeps its
  id, and its `runs-on` takes the form that
  [Runners and untrusted code](#runners-and-untrusted-code) gives, which
  sends a fork's pull request to `ubuntu-latest` and every other run to
  RunsOn, with the job's own id in the label.
- **A leg named after its `os`,** in `checks` and `wheel`, keeps its `os`,
  and its `include` entry gets a `runner` beside it, such as
  `runs-on=${{ github.run_id }}-checks/runner=4cpu-linux-x64/family=m8a.*+c8a.*`,
  which `runs-on` reads behind the same condition, as `matrix.runner ||
  matrix.os`. The Linux legs of `checks` and `wheel` are written so. A leg
  with no `runner` would run on its `os`, GitHub's runner.
- **A Windows job asks for its runner by three parts,**
  `image=windows25-full-x64/cpu=4/family=m8i`, since RunsOn has no name for a
  Windows runner as `2cpu-linux-x64` is one. It is the one Windows runner a
  job may take ([Capacity](#capacity)), and
  [Windows and macOS](#windows-and-macos) says why it is that one.
- **A leg named after another value,** as each `postgres` leg is after its
  `version`, keeps that value, and its job's `runs-on` takes the form of a
  job named after itself, with the leg's value after the job's id:
  `format('runs-on={0}-postgres-{1}/runner=4cpu-linux-x64/family=m8a.*+c8a.*', github.run_id, matrix.version)`.
- **A job that no pull request runs** takes its label outright, with no
  condition before it: `testnet` on its schedule or a dispatch, as
  `runs-on=${{ github.run_id }}-testnet-${{ matrix.exchange }}/runner=2cpu-linux-x64/spot=false`,
  and `publish`, the pilot and the jobs of `windows.yml` on a dispatch. No
  fork's code reaches them
  ([Runners and untrusted code](#runners-and-untrusted-code)). A leg of such
  a job still names its value after the job's id, as each `testnet` leg its
  exchange.
- **A job that trades runs On-Demand** (`spot=false`), as `testnet` does.
  AWS can take a Spot runner back between the suite's buy and its
  sell-back, and RunsOn then runs the job again, twice at most: a new
  attempt starts the suite afresh, with new orders, and can pass while the
  position of the one before stays open on the testnet. An On-Demand
  runner is not taken back. It draws on the On-Demand quota, one runner of
  two vCPUs for a few minutes a day ([Capacity](#capacity)).
- **A leg whose tests hold a store to its durability asks for
  `extras=real-fsync`,** as the Linux leg of `checks` and each `postgres`
  leg do, and `publish`, whose release check runs the tests `checks` runs.
  Without it, a RunsOn runner makes `fsync` return at once, as
  [the pilot](#the-runner-pilot) found, and no commit there waits for the
  disk: the durability tests, and the waits they bound, would pass on a
  disk that kept nothing. `package`, `analyze` and `scan` open no store,
  nor does the conformance suite that `testnet` runs, and each takes the
  runner as RunsOn gives it. So do `python` and the Linux leg of `wheel`:
  their tests open stores, but none holds one to its durability. A server
  they kill is a process that ends, whose writes the system keeps whether
  or not they reached the disk, and no test of the package's suite waits on
  a commit's `fsync`. `checks` on Windows runs the durability tests too and
  asks for no such part: RunsOn changes `fsync` on Linux alone, and on its
  Windows runner a flush waits for the disk
  ([Windows and macOS](#windows-and-macos)).
- **A leg that builds the test suite asks for a root volume of 80 GB**
  (`volume=80gb`), as the Linux leg of `checks`, each `postgres` leg and
  `publish` do.
  RunsOn's image fills 16.3 GiB of the 28 GiB that a runner's root volume
  holds where its label names no size, and leaves a job 11.75 GiB. In the
  first run of the moved jobs, on 2026-12-21, `checks` built and ran the
  tests of one feature set there, and ran out of room while linking those
  of the other: `rust-lld` ended with a bus error, which names no disk.
  `postgres 16` and `postgres 17`, which build one set beside their three
  servers, passed with the volume 95% full, as RunsOn's report of each job
  says. `package` filled 69% of it, and takes the volume as it comes. On
  the larger volume, which leaves a job 60 GiB, `checks` filled 12 GiB of
  its own and a `postgres` leg 10.5. `python` and the Linux leg of `wheel`
  ask for it too: `python` builds the binary, the extension three times and
  the virtualenvs of seven runs of the package's suite, and the `wheel` leg
  builds the extension for release in maturin's container, whose image it
  pulls, beside the binary's build on the runner. A Windows job names no
  size: its image's volume of 100 GB leaves it 25 GiB, and it filled 10.4
  at most in the trial.
- **A Linux job boots RunsOn's own image,** Ubuntu 24.04
  (`ubuntu24-full-x64`), the one `2cpu-linux-x64` takes where its label
  names no `image`, as the pilot's did. `ubuntu-latest`, which a fork's pull
  request runs on, is Ubuntu 26.04, so a branch's pull request and a fork's
  test a moved job on two releases.
- **A cache entry names the kind of runner that built it.** The key of each
  `Swatinem/rust-cache` step holds `${{ runner.environment }}`, which is
  `self-hosted` on a RunsOn runner and `github-hosted` on GitHub's: in the
  `shared-key` of the jobs of `ci.yml`, `cache.yml`, `macos.yml` and
  `windows.yml`, and in the `key` of `testnet` and `publish`. The action's
  own key names the job, the system, the toolchain and the lock file, and no
  image, so without it a job could restore what the other kind of runner
  built, as the pilot's leg did after its rollback: a build of Ubuntu
  26.04's on Ubuntu 24.04.
- **A job of `ci.yml` that builds asks for the stack's cache**
  (`extras=s3-cache`) and has a job in `cache.yml` that seeds it
  ([The build cache](#the-build-cache)).
- **It checks its runner for exchange keys first.** A job that checks the
  repository out on a RunsOn runner runs `scripts/no-exchange-keys.sh` as
  the step after its checkout, before anything else of the repository's
  ([The workers' sandbox](#the-workers-sandbox)).
- **It counts against the quotas.** A moved job adds its vCPUs to what a
  push runs at once, which [Capacity](#capacity) says has to fit, and the
  section's table gives the job its row.
- **Each job of a run asks for a label of its own,** as these do: the
  run's id, the job's id, and a leg's value where several of its legs move.
  GitHub gives a runner to any job whose labels match it, so jobs and legs
  that ask for the same label take each other's runners. A run with one job
  on RunsOn, as the pilot's, needs the run's id alone.

**These jobs have moved.** Each takes a RunsOn runner, and in a workflow
that a pull request starts, a fork's run of it keeps GitHub's:

<!-- begin: runs-on -->
| Workflow | Job | On RunsOn | What its label asks for |
| --- | --- | --- | --- |
| `ci.yml` | `checks` | The `ubuntu-latest` leg | `runner=4cpu-linux-x64/family=m8a.*+c8a.*/extras=real-fsync+s3-cache/volume=80gb` |
| `ci.yml` | `package` | The job | `runner=2cpu-linux-x64/family=m8a.*+c8a.*/extras=s3-cache` |
| `ci.yml` | `postgres` | Each leg | `runner=4cpu-linux-x64/family=m8a.*+c8a.*/extras=real-fsync+s3-cache/volume=80gb` |
| `ci.yml` | `python` | The job | `runner=16cpu-linux-x64/family=m8a.*+c8a.*/extras=s3-cache/volume=80gb` |
| `ci.yml` | `wheel` | The `ubuntu-latest` leg | `runner=8cpu-linux-x64/family=m8a.*+c8a.*/extras=s3-cache/volume=80gb` |
| `ci.yml` | `container` | The job | `runner=2cpu-linux-x64/extras=s3-cache/volume=80gb` |
| `cache.yml` | `checks` | The job | `runner=2cpu-linux-x64/extras=s3-cache/volume=80gb` |
| `cache.yml` | `package` | The job | `runner=2cpu-linux-x64/extras=s3-cache` |
| `cache.yml` | `postgres` | The job | `runner=2cpu-linux-x64/extras=s3-cache/volume=80gb` |
| `cache.yml` | `python` | The job | `runner=2cpu-linux-x64/extras=s3-cache/volume=80gb` |
| `cache.yml` | `wheel` | The job | `runner=2cpu-linux-x64/extras=s3-cache/volume=80gb` |
| `cache.yml` | `container` | The job | `runner=2cpu-linux-x64/extras=s3-cache/volume=80gb` |
| `windows.yml` | `checks` | The job | `image=windows25-full-x64/cpu=4/family=m8i` |
| `windows.yml` | `wheel` | The job | `image=windows25-full-x64/cpu=4/family=m8i` |
| `codeql.yml` | `analyze` | The job | `runner=8cpu-linux-x64/family=m8a.*+c8a.*` |
| `gitleaks.yml` | `scan` | The job | `runner=2cpu-linux-x64` |
| `conformance.yml` | `testnet` | Each leg | `runner=2cpu-linux-x64/spot=false` |
| `publish.yml` | `publish` | The job | `runner=2cpu-linux-x64/extras=real-fsync/volume=80gb` |
| `runner-pilot.yml` | `fmt` | The job | `runner=2cpu-linux-x64` |
<!-- end: runs-on -->

`tests/workflows.rs` holds the workflows to this table: a job has a row
where its `runs-on` can give a label of RunsOn's, and the row states what
that label asks for after the part that names its run and its job. So a
job that moves, goes back, or gains or loses an `extras` or a `volume`
changes its row in the same change. The test fails a RunsOn label that it
cannot read so: one whose parts stand after commas, in a list, or behind a
bare `runs-on`. A part beside a label it can read fails it too, such as an
`extras=real-fsync` that a list holds as an item of its own, which the row
would otherwise leave out.

The Windows jobs moved on 2026-12-23, for QUA-702, and
[Windows and macOS](#windows-and-macos) holds what their trial found.

**What the move found** on 2026-12-21 and 2026-12-22, for QUA-680, in the
first four runs of the moved jobs. The times are those of the first two,
and of one job of the second run again:

- **Each job ran on an EC2 Spot instance of its own,** an `m8i.large`, an
  `m8id.large` or an `r8in.large`, in each of eu-central-1's three zones,
  on RunsOn's Ubuntu 24.04 image under RunsOn 3.8.0, and waited 20 to 47
  seconds for it.
- **It ran the tests that GitHub's runner ran, with the same results.**
  Beside the last run of the commit this change starts from, on
  `ubuntu-latest`, `checks (ubuntu-latest)` ran the same 58 test targets
  and each `postgres` leg the same 29. Every target passed and ignored as
  many tests as there, but for `tests/workflows.rs`, which this change adds
  four tests to: 4,167 passed and 4 ignored in `checks`, 2,251 and 2 in a
  `postgres` leg, and none failed. The tests of the workers' sandbox are
  among them, required on Linux as they are, so the sandbox holds on that
  image's kernel. A leg's three PostgreSQL servers were up in 12 to 15
  seconds, as on GitHub's runner.
- **It took 1.2 to 1.8 times as long,** on two vCPUs where GitHub's runner
  has four, in minutes:

  | Job | On RunsOn, with no cache entry | With one | On GitHub's runners, a pull request's first run | Its later runs |
  | --- | --- | --- | --- | --- |
  | `checks (ubuntu-latest)` | 11.2 | 10.1 | 6.9, at most 9.1 | 5.7, at most 8.2 |
  | `package` | 3.8 | 2.0 | 3.0, at most 3.6 | 1.6, at most 2.0 |
  | `postgres 16` | 12.9 | 9.8 | 7.0, at most 8.8 | 6.5, at most 8.8 |
  | `postgres 17` | 11.3 | 10.2 | 6.5, at most 8.8 | 6.2, at most 8.3 |
  | `postgres 18` | never: a leg before it has saved the entry | 9.6 | 6.2, at most 8.8 | 6.0, at most 9.3 |
  | `storage` | 0.1 | 0.1 | 0.1 | 0.1 |

  GitHub's times are the median and the longest of the 30 days to
  2026-12-21, in which a pull request's first run found no cache entry.
  A `postgres` leg's tests took 9 to 12 minutes where GitHub's runner took
  5, and each job ended in under half its timeout.
- **A job saves its cache entry once, and the next run restores it,** in
  10 to 16 seconds: 350 MB for `checks`, 385 for `package` and 274 for
  `postgres`, whose three legs share one, so that the third restores what
  the first two saved. The entries are GitHub's, under keys that start
  `v0-rust-self-hosted-`. The macOS and Windows legs of `checks`, whose key
  now starts `v0-rust-github-hosted-`, found no entry once.
- **A type with an instance store builds on it.** On an `m8id.large`, four
  of the eleven jobs that built, RunsOn put the job's work on the
  instance's 102 GiB of local NVMe, and the root volume stayed as the image
  left it.
  On the other types a job builds on its root volume, which is where
  `checks` ran out of room.
- **RunsOn started the third `postgres` leg's runner as the run began,**
  while GitHub held the leg back behind `max-parallel: 2`. AWS lists five
  instances launched within two seconds of each other for the third run
  and for the fourth, and the Spot quota's usage metric read 10 vCPUs in
  the first. A runner that no job has taken ends itself after ten minutes,
  and RunsOn launched another for the leg 15 to 16 minutes after the
  first. In the second run the leg came just in time, to a runner that had
  waited ten minutes, so RunsOn counted 20 minutes for a job of 9.6. In
  the other three, whose first two legs took 10 to 13 minutes, the first
  runner went unused, and the leg started four and a half to five minutes
  after the first of them had ended, on the second.
  QUA-710 took the cap out, so each leg now starts on the first runner
  launched for it.
- **`storage` took a runner of its own for a few seconds' work,** until
  QUA-710 took the job out. It waited 19 to 21 seconds for an instance and
  ran for 6 or 7. A cancelled run still ran it, as `if: always()` had it: the push that superseded
  the third run launched an instance for it, and the next run's jobs began
  once it had ended, 48 seconds after the push. Were RunsOn unable to
  launch that runner, the check would have read queued, though the legs'
  result was known by then.
- **No runner held an exchange's keys:** the step said so each time it
  ran, on RunsOn's runners and on GitHub's.
- **RunsOn estimates 9 to 11 cents for a push's six jobs,** about half of
  it for the root volumes: 1.1 cents for the instance and 1.1 for its
  volume in an 11.9-minute `checks`, and 1.9 and 1.9 in the `postgres` leg
  whose runner waited.

**What the second move found** on 2026-12-22, for QUA-681, in the first
run of `python`, the Linux leg of `wheel` and `wheels` on RunsOn, beside
the last run on GitHub's runners of the same sources, that of #120's last
commit:

- **Each job ran on an EC2 Spot instance of its own,** `python` on an
  `r8in.large` and the two others on an `m8i.large`, on RunsOn's Ubuntu
  24.04 image, and waited 20 to 46 seconds for it. `actions/setup-python`
  installed Python 3.11.18 and 3.15.3, which the image does not hold.
- **It ran the tests that GitHub's runner ran, with the same results.**
  Each of `python`'s seven runs of the package's suite passed and skipped
  as many tests as there, and so did the `wheel` leg's two: 2,085 passed
  and 5 skipped on Python 3.11, 2,086 and 4 on 3.15. The tests of the
  workers' sandbox are among them, required there, so the sandbox holds
  the package's hostile bundles on that image too.
- **It took a little longer, with no cache entry,** on two vCPUs where
  GitHub's runner has four: `python` 27.9 minutes, against 22.7 for that
  run and a 30-day median of 23.1, and the `wheel` leg 13.2, against 12.6
  and 10.1. Both ended in under half their timeouts.
- **Each saved a cache entry,** 549 MB for `python` and 437 MB for the
  `wheel` leg, under keys that start `v0-rust-self-hosted-`. The macOS and
  Windows legs of `wheel`, whose key now starts `v0-rust-github-hosted-`,
  found no entry once, and took 19.6 and 20.5 minutes, against 10.7 and
  12.2.
- **Both keep the larger volume.** Each started with 60.2 GiB free.
  `python` filled 9.8 GiB of its own at most, more than four fifths of the
  11.75 GiB that RunsOn's default volume leaves a job, and the `wheel` leg
  6.3, more than half.
- **`wheels` took a runner of its own for two seconds,** 20 seconds after
  the last `wheel` leg ended, as `storage` did, until QUA-710 took both
  out.
- **A push held seven runners at once.** The Spot quota's usage metric read
  14 vCPUs at most during the run, as [Capacity](#capacity) counts, and the
  On-Demand quota's nothing. Every instance ended with its job.
- **No runner held an exchange's keys:** the step said so in each job, on
  RunsOn's runners and on GitHub's.
- **RunsOn estimates 5.4 cents for `python`, 2.7 for the `wheel` leg and
  0.2 for `wheels`,** about half of each of the first two for its root
  volume.
- **The wheels are the same.** Each platform's wheel has the name, the tags
  and the files of the one that run built. The native libraries of the
  Linux and the macOS wheels are the same byte for byte, the Linux one
  built on RunsOn's runner and the other on GitHub's. The Windows one
  differs only in the link time that MSVC writes into it, each wheel's
  SBOM only in the time and the serial number that maturin writes, and
  each `RECORD` only in those files' hashes. Installed alone in a fresh
  virtualenv, the macOS wheel loaded and named both stores on Python 3.13
  and 3.14, and the Linux one in the `python:3.11-slim` and
  `python:3.15-slim` images for x86-64. The Windows one was installed in a
  fresh virtualenv of each Python in its leg, which ran the package's
  suite on it.

**What the third move found** on 2026-12-22, for QUA-683, in the first two
runs of `analyze` and `scan` on RunsOn, a pull request's, beside their runs
on GitHub's runners in the 30 days to that day, and in two dispatches of
the conformance suite, whose `testnet` leg ran on Spot and then, as its
label now asks, On-Demand:

- **Each job ran on an EC2 instance of its own,** on RunsOn's Ubuntu 24.04
  image: `analyze` on an `m8id.large` and then an `m8i.large`, `scan` on
  an `m8i.large` each time, all three on Spot, and `testnet` on an
  `m8i.large` Spot and then an `m8i-flex.large` On-Demand. Each waited 23
  to 34 seconds for it, but `analyze` the first time.
- **That `analyze` waited four and a half minutes,** for the webhook that
  [Capacity](#capacity) says a third quota dropped: RunsOn launched its
  runner when its sweep found the job, 4 minutes 12 seconds after GitHub
  queued it. The same push's `postgres 16` lost its webhook too, and waited
  44 seconds. The second `analyze` waited 24 seconds.
- **The same push's `postgres 18` waited 16 minutes,** as the first move
  found that it can: GitHub held it behind `max-parallel: 2` while the
  runner RunsOn had launched for it at once went unused for ten minutes and
  ended itself, and RunsOn launched another four minutes after
  `postgres 17` had ended.
- **It found what GitHub's runners found.** Each `analyze` ran CodeQL
  2.27.7, as GitHub's runner last did, with the 27 Rust queries that it ran,
  and reported no result, as all but one of the pull requests' analyses
  there did in the 30 days, where each of `main`'s reports two; the
  `CodeQL` check read "No new alerts in code changed by this pull
  request". `scan` found no leak in 130 commits and then 131, `main`'s 128
  and the pull request's own with the merge commit that GitHub makes of
  them, as `main`'s last scan, on GitHub's runner, found none in its 128.
- **It took longer, on two vCPUs where GitHub's runner has four:**
  `analyze` 10.7 minutes and then 11.1, against a median of 7.2 and at
  most 9.8 in the 146 pull-request runs on GitHub's runners in the 30 days,
  in a timeout of 30; `scan` 19 and 21 seconds, against a median of 16 in
  148.
- **Each checked its runner with the base revision's script,** in the
  second run: the first checkout took the commit of `main` that the pull
  request is based on, the key check ran from it, and the second took the
  merge commit to analyze or scan, `scan`'s with its whole history, in 1.7
  seconds.
- **`testnet` ran the suite as far as its keys,** on Spot and On-Demand
  alike: the key check passed, the suite built in under two minutes with no
  cache entry, and failed with "the live modes need QF_API_KEY and
  QF_API_SECRET, binance's testnet keys", as every scheduled run on
  GitHub's runner has since 2026-10-21. A failed job saves no cache entry,
  so the leg builds from nothing until its keys are in place. The first
  filled 1.4 GiB of the 11.75 that RunsOn's default volume leaves a job,
  and a third of its memory at most.
- **The first push held nine runners at once,** 18 vCPUs by the Spot
  quota's usage metric, the unused `postgres 18` runner among them, as
  [Capacity](#capacity) counts.
- **Every required check came under its name,** on each commit: the 18
  that branch protection requires, from the apps that it names. `package`
  packed 755 files, 11.4 MiB and 2.3 MiB compressed, as
  `cargo publish --dry-run` packs from the same sources on a maintainer's
  machine.
- **No runner held an exchange's keys:** the step said so in each job.
- **RunsOn estimates 1.8 cents for `analyze`, 0.17 for `scan`, and for
  `testnet` 0.39 on Spot and 0.69 On-Demand,** where an On-Demand
  `m8i-flex.large` costs $0.12045 an hour and that Spot `m8i.large` $0.0594.
- **Three alerts of CodeQL's default setup stay open,** #1 to #3,
  `actions/missing-workflow-permissions` on `ci.yml` and `publish.yml`,
  from its one run, which analyzed the workflows with CodeQL 2.26.2 on
  2026-08-06. Every workflow has stated `permissions: contents: read` since
  2026-12-20, but no analysis of the workflows runs to close them: the
  maintainer dismisses them.

**A rollback sends a job back to GitHub's runners by the same lines,** in
one pull request that lists the job in the table of
[GitHub's runners](#githubs-runners): a leg's `runner` line comes out, or a
job's `runs-on` goes back to `ubuntu-latest`. Its check keeps its name, so
branch protection needs no change.
[Rolling back to GitHub's runners](#rolling-back-to-githubs-runners) has the
steps for an outage of RunsOn's queue, which QUA-684 rehearsed.

**The pilot tested the rollback** on 2026-12-20, of one leg that no merge
waits for: with its `runner` line taken out, `fmt (pilot)` ran on GitHub's
`ubuntu-latest` under its own name, and passed. Once no leg gives a
`runner`, actionlint reports `matrix.runner` as undefined, and GitHub
reads it as empty.

## The build cache

The jobs of `ci.yml` that build, `checks`, `package`, `postgres`, `python`,
`container` and `wheel`, restore their dependencies' builds with
`Swatinem/rust-cache`,
from an entry that `cache.yml` saved on `main`. Without one saved there, a
pull request's first push would build from nothing: GitHub's scopes let a
pull request read its own entries, its base's and the default branch's, never
another pull request's, and `ci.yml` runs on pull requests alone.

**What `cache.yml` does.** It has a job for each of the six, of the same
name, whose check is `seed (<job>)`, on no pull request and required by no
merge. The job installs the same toolchains, looks its entry up, and ends
there where `main` has it. Where it does not, the job builds what the job of
`ci.yml` builds, from nothing, runs no test, and saves the entry. One entry
serves the three `postgres` legs, which build the same. It runs:

- **after each merge to `main`,** which may have changed a dependency;
- **once a day, at 01:23 UTC,** for the two things that need no merge: a new
  stable Rust, which every key names, and an entry's end, below;
- **on a maintainer's dispatch,** `gh workflow run cache.yml`.

**An entry's key** is `v0-rust-<job>-<kind of runner>-Linux-x64-`, or
`v1-rust-` and so on for `python`, and two
hashes, which the action makes: of the toolchains and of the variables named
`CARGO…`, `RUST…`, `CC…` and the like, and of `Cargo.lock` and each member's
`Cargo.toml`, less the versions of the workspace's own crates. The first part
is the step's `shared-key`. The action's default would hold the job's id
alone, and beside a `shared-key` its `key` input counts for nothing, so the
kind of runner stands in the `shared-key` itself.

**A pull request saves an entry only under a key that has none.** With
`main`'s in place, that is one that changes `Cargo.lock`, a `Cargo.toml` or
the toolchain, which starts from `main`'s entry for the same toolchain where
there is one, saves its own once, and restores that from its next push on.
The other case is a pull request that comes before `main` has its entry,
right after a merge that changed a dependency.

**`tests/workflows.rs` holds the two files to each other:** the same jobs,
keys, toolchains, variables of the key and builds, and in each the label and
the step that the stack's cache needs. A build that `ci.yml` alone gained
would go uncached, with nothing else to show for it. For the tests that
`ci.yml` runs with cargo-nextest, `cache.yml` runs `cargo test --no-run`, the
command nextest itself builds with, and so installs no nextest.

**The entries live in the stack's bucket, not GitHub's cache.**
`extras=s3-cache` in a job's label has RunsOn's agent serve the cache on the
runner, and `runs-on/action@v2`, before the cache step, points that step at
it. There an entry meets no limit of size, where GitHub's cache holds 10 GB
for the repository: on 2026-12-24 it held 10.6 GB in 26 entries, each pull
request's five among them, up to 523 MiB each, and GitHub evicts what is over.

**An entry in the bucket ends with its age,** ten days after it was written
(`S3CacheExpirationInDays`, and the bucket's rule for `scoped-cache/`, as
read on 2026-12-27), at the next midnight UTC, however often it was
restored. The next run of `cache.yml` finds it gone and builds it again, the
daily one where no merge comes first.

**Where the agent's cache does not start,** the job falls back to GitHub's
with a warning, and builds from nothing where that has no entry: a slower
run, not a failed one.

**The wheel's container reuses the restored build.** `maturin-action` builds
in a `manylinux_2_28` container, as root and with a Cargo home of its own,
and yet in a run that restored `wheel`'s entry, on 2026-12-24, it compiled 5
crates there, `pyo3-ffi`, `pyo3`, `numpy` and the workspace's two, in 1
minute 50 seconds. Cargo keeps a registry crate's build by its version, and
the container finds `target/wheel` at the path it was built at.

**A fork's pull request can neither read nor write the bucket.** It runs on
GitHub's runners ([Runners and untrusted code](#runners-and-untrusted-code)),
where there is no agent of RunsOn's and no AWS credentials, and
`runs-on/action` does nothing, and the bucket blocks all public access. The
fork's entries are GitHub's, under its own pull request and under keys that
say `github-hosted`. `cache.yml` runs on RunsOn alone and seeds none of
those, so a fork's first push still builds from nothing.

**The other workflows keep GitHub's cache.** `testnet` and `publish` hold a
secret, so they restore nothing from a bucket that pull requests write to
([Runners and untrusted code](#runners-and-untrusted-code)). The pilot keeps
an entry of its own, and `macos.yml` and `windows.yml`, whose cache steps a
test holds to `ci.yml`'s, save theirs when a maintainer starts them.

To start every entry anew, as after a build that went wrong, give each cache
step of the four files the same new `prefix-key`, such as `v2-rust`, in one
pull request. `python`'s two steps have `v1-rust` since QUA-714: its lints,
its check with Rust 1.89 and its extension moved to target directories of
their own, which an entry saved before does not hold, and a job that finds an
entry under its key saves none.

## GitHub's runners

**No job takes a runner GitHub hosts, but a fork's and the legs below.**
`tests/workflows.rs` reads what each leg of each job runs on, on every run
that is no fork's pull request, and fails where a leg takes a runner other
than RunsOn's that the table below does not list: one of GitHub's images,
such as `ubuntu-latest`, one of the organization's larger runners,
`ubuntu-latest-m`, `ubuntu-latest-l` and `windows-latest-l`, or a runner
the test does not know. `checks (ubuntu-latest)`, a required check, runs it
on RunsOn. So a job added on `ubuntu-latest`, a leg that loses its `runner` and a job sent back to
GitHub's runner each fail a required check, until the job takes a RunsOn
runner ([Moving a job to RunsOn](#moving-a-job-to-runson)) or gets a row
here with the issue that ends it. A row that no leg takes fails the test
too, so a leg that moves to RunsOn takes its row out in the same change,
and so does a row whose last cell names no issue, `QUA-` and its number.
The macOS rows have no end set: they last until another provider is chosen.
What a fork's pull request runs on is the fork check's
([Runners and untrusted code](#runners-and-untrusted-code)): the test spares
only the runner that a `runs-on` gives a fork behind that check, word for
word, and reads what follows it as it reads any other.

<!-- begin: off-runs-on -->
| Workflow | Job | Check | Runner | Until |
| --- | --- | --- | --- | --- |
| `macos.yml` | `checks` | `checks (macos-latest)` | `macos-latest` | QUA-703: a maintainer starts it, until another provider is chosen ([Windows and macOS](#windows-and-macos)) |
| `macos.yml` | `wheel` | `wheel (macos-latest)` | `macos-latest` | QUA-703 |
<!-- end: off-runs-on -->

**A runner the test does not know waits for a review.** A label that is
neither RunsOn's nor GitHub's, such as `self-hosted`, has no row until a
maintainer has decided where its job runs: the test fails it with a
message that asks for that review, and the row comes with the decision.
What the test cannot read, which could be any runner, fails it for the same
review, and gets no row, since the job is written again so that the test
can read it: a label from `vars`, `inputs`, `needs` or `fromJSON(…)`, a
runner group, a call of a workflow of another repository or of one it does
not find, and a matrix whose legs it cannot work out, where any label they
could take is off RunsOn.

**How it reads a leg's runner.** It works out the legs of a job's matrix as
GitHub does, from a variable's values with each `include` entry added to
the legs it fits, as it does for the names of
[required checks](#required-checks), and reads the job's `runs-on` on each
leg. An entry whose value has the text of one of the variable's, in quotes
where that one is bare or bare where it is quoted, as `'true'` beside
`true`, makes a matrix it cannot work out: GitHub does not say whether it
fits. A variable of the matrix gives the leg's own value, or nothing where
the leg has none. `X || Y` gives `Y` where `X` counts as false: nothing, or
a bare `false` or `0`, which in quotes is text. So
`matrix.runner || matrix.os` gives a leg without a `runner` its `os`, the
default it falls back to. `X && Y` gives `Y`, or leaves it to the `||`
after it: the test reads no condition, so both count, and a condition that
fails gives nothing, `0` or `false`. Where no alternative is left, the
expression gives what counts as false, as its text. `format(…)` gives its
template with each argument's text in its place, `false` for a bare
`false`. A label counts in lowercase, as
GitHub matches it, and a list as one runner that holds each of its labels,
which is RunsOn's where one of them is. A job that calls a workflow of this
repository runs that workflow's jobs, which the test reads where it reads
that file: a row names such a job by that workflow's file and its own
check, and stands for every call of it, whose check GitHub reports as
`<caller> / <check>`. A leg's check in the table is its name as GitHub writes it: the
job's `name` with the leg's values in it, or the job's id, which for a leg
of a matrix has each of the leg's values after it, those an `include` entry
adds among them, as in `build (ubuntu-latest, 16)`. A leg off RunsOn whose
`name` holds another expression, such as `${{ github.ref_name }}`, fails
for review: the table could name no check for it. So does a runner off
RunsOn that holds `github.run_id` or `strategy.job-index`, which differ
from run to run or from leg to leg, `strategy.job-index` being `0`, which
counts as false, on the first leg.

**Dependabot is held too.** It runs each update on GitHub's runners unless
the repository sends its jobs to its own, and its version updates start
from `.github/dependabot.yml`, which `tests/workflows.rs` fails. So
Dependabot's version updates (QUA-538) come with a decision of where they
run, and with a change of that test.

**Some jobs start from a setting,** where no file names a runner, and no
test reads them:

- **CodeQL's default setup** runs on GitHub's standard runners unless it is
  given a label, and stays off while `analyze` runs
  ([Runners and untrusted code](#runners-and-untrusted-code)):
  `gh api repos/quantforge-rs/quantforge/code-scanning/default-setup` read
  `"state": "not-configured"` on 2026-12-22.
- **Dependabot's security updates** are off, as QUA-683 found.
- **Copilot's coding agent**, where it is turned on, runs on GitHub's
  `ubuntu-latest` unless `.github/workflows/copilot-setup-steps.yml` names
  another runner. That file is a workflow, which the test reads as it reads
  any other.
- **The organization's larger runners** stand in `Default Larger Runners`,
  a runner group open to every repository of the organization, public ones
  too, and have been idle since 2026-12-13. The test fails their labels in
  this repository. The organization's two other repositories, `website` and
  `.github`, had no workflow on 2026-12-22. Taking the group from public
  repositories, or the runners away, is the maintainer's.

## Rolling back to GitHub's runners

While RunsOn's queue is down, a job that asks for a RunsOn runner waits for
one that never comes: each required check on RunsOn reads queued, on every
pull request, and no merge passes. GitHub fails such a job once it has
waited 24 hours. These steps send the required jobs back to GitHub's
runners until RunsOn runs again, and take no check out of branch
protection. QUA-684 rehearsed them, as the end of this section tells.

1. **Tell an outage from a wait.** A job can wait five minutes for its
   runner where its webhook was lost, until RunsOn's sweep finds it, and as
   long as it takes for room where the On-Demand quota is full
   ([Capacity](#capacity)). RunsOn's alerts of a failed launch go to the
   stack's SNS topic. It is an outage once the jobs still read queued ten
   minutes on, while the quota has room and
   [GitHub's status](https://www.githubstatus.com) reports no trouble with
   Actions: no job of the run takes one of GitHub's runners to compare with.

   ```bash
   gh run list --branch <branch> --limit 3
   gh run view <run> --json jobs --jq '.jobs[] | select(.status == "queued") | .name'
   ```

2. **Open the rollback pull request** from a branch of this repository. Its
   one commit sends back each required job on RunsOn:
   - in `ci.yml`, the `runner` line of the Linux leg of `checks` and of
     `wheel` comes out of its `include` entry, and the `runs-on` of
     `package`, `postgres` and `python` becomes `ubuntu-latest`;
   - in `codeql.yml` and `gitleaks.yml`, the `runs-on` of `analyze` and of
     `scan` becomes `ubuntu-latest`;
   - in this page, each of those legs gets a row in the table of
     [GitHub's runners](#githubs-runners), with the outage's issue in its
     last cell, and each of those jobs leaves the table of the jobs on
     RunsOn ([Moving a job to RunsOn](#moving-a-job-to-runson)) and the
     table of sizes ([Capacity](#capacity)), whose rows its workflow would
     no longer keep.

   The jobs that no pull request runs, `testnet`, `publish`, the pilot and
   those of `cache.yml` and `windows.yml`, stay as they are: none blocks a
   merge. The jobs sent back build from nothing on a pull request's first
   push, since `cache.yml` seeds none of GitHub's runners
   ([The build cache](#the-build-cache)). Each check
   keeps its name, so branch protection needs no change: take no check out
   of it.
3. **Its own checks run on GitHub's runners alone,** since a pull request's
   run takes the workflows of its merge commit, so they pass while RunsOn
   is down. It is reviewed and merged as any pull request is.
4. **Every other open pull request** then needs a new push, or its branch
   updated from `main`: a re-run takes the workflows its first run took. A
   run left queued is cancelled with `gh run cancel <run>`.
5. **Back to RunsOn,** once it runs again: a pull request that reverts the
   rollback's commit, `git revert <commit>`, which takes its rows out of the
   table again, and whose checks run on RunsOn, as the move's did.

**What the rehearsal found.** On 2026-12-22, while RunsOn ran and before the
page had a table of sizes, QUA-684 opened a pull request whose one commit
took step 2 as it was written then (#123), and closed it unmerged once its
checks had run. `tests/workflows.rs` passed with the eleven rows the commit
added. Each of the 18 required checks reported under its name, and passed.
Every job ran on GitHub's runners, in the runner group `GitHub Actions`, and
started 3 to 8 s after its run was created, but for `postgres 18`, which
waited 403 s for its turn under the `max-parallel: 2` of that day. `python`
took 33 minutes, the longest, against 24 to 28 on RunsOn the same day.
`wheel (macos-latest)` failed once on a test that walks a scratch directory
as the command removes it (QUA-704), a leg that runs on GitHub's runners
either way, and passed on its re-run. The pull request then read mergeable,
blocked by its review alone. With the `runner` lines gone, actionlint reads
`matrix.runner` in the `runs-on` of `checks` and `wheel` as a property no
leg defines: a lint, not a failure, which the revert takes away.

## Windows and macOS

`checks` and `wheel` run on macOS and on Windows when a maintainer starts
them, on GitHub's runner for macOS and on RunsOn's for Windows. No pull
request runs them, and no merge requires them. The wheel of each platform is
a release artifact, and no target is dropped. Each macOS job has a row in the
table of [GitHub's runners](#githubs-runners), with the issue that answers
for it. QUA-681 read what AWS and RunsOn offer for both on 2026-12-22,
read-only. On 2026-12-23 QUA-702 tried the Windows runner and moved the
Windows jobs, and QUA-703 took the macOS ones off the pull requests.

**Windows runs when it is wanted,** as decided on 2026-12-23. `windows.yml`
holds `checks (windows-latest)` and `wheel (windows-latest)`, with the steps
that `ci.yml` gives Linux, but for those of Linux alone, which
`tests/workflows.rs` holds it to. Only a dispatch starts it:

```bash
# a branch of this repository, such as a pull request's
gh workflow run windows.yml --ref <branch>
# main, as before a release
gh workflow run windows.yml
```

- **A pull request does not list them.** Both checks report on the branch's
  last commit, but a pull request shows the checks of its own runs alone, as
  a dispatch of the runner pilot on one showed on 2026-12-23. Read them on
  the run: `gh run list --workflow windows.yml --branch <branch>` finds it.
  They test the branch as it is, not the merge commit that `ci.yml` tests.
- **No merge waits for them,** and none is stopped by one that failed
  ([Required checks](#required-checks)). So what breaks on Windows alone
  reaches `main` unseen until somebody runs them. Run them for a change that
  touches paths, processes, files or signals, or a line that is
  `cfg`-gated, and before every release ([RELEASE.md](../RELEASE.md)).
- **A fork's pull request has no run on Windows:** a dispatch takes a branch
  of this repository. A maintainer who has read its code pushes it to one
  first, since the run is in QuantForge's AWS account.

**Each takes `image=windows25-full-x64/cpu=4/family=m8i`:**

- **The image** is RunsOn's Windows Server 2025 with Visual Studio 2026 and
  MSVC, on x86-64, with a root volume of 100 GB, much as GitHub's
  `windows-latest` is. A label that names no `image` boots Linux, and RunsOn
  publishes no Windows image for arm64.
- **The size** is four vCPUs, as many as GitHub's runner has: `cpu=4` gave a
  type of exactly four each time. RunsOn has no name for a Windows runner
  that would hold its size.
- **The family** `m8i` takes in `m8i`, `m8i-flex` and `m8id`, whose types of
  four vCPUs are offered in each of the region's three zones.
- **The stack** runs RunsOn 3.8.0, and Windows needs 2.4.0 or later.

**What the trial found** on 2026-12-23, for QUA-702. Two dispatches of a
branch that was never merged ran the steps of both jobs on `main`'s sources,
on 2, 4 and 8 vCPUs, beside the last run of the same sources on GitHub's
runner. No job had a cache entry on either side. The times are in minutes:

| | GitHub, 4 vCPUs | RunsOn, 2 | RunsOn, 4 | RunsOn, 8 |
| --- | --- | --- | --- | --- |
| `checks (windows-latest)` | 25.2 | 20.5 | 11.8 | 8.7 |
| `wheel (windows-latest)` | 17.4 | 18.0 | 15.2 | 15.2 |
| Wait for the runner, in seconds | 3 | 85 and 91 | 84 and 88 | 80 and 82 |
| Both on Spot, by RunsOn's estimate | nothing | 12 cents | 14 cents | 23 cents |
| What a run of both holds, in vCPUs | none of AWS's | 4 | 8 | 16 |

- **Four vCPUs, decided on 2026-12-23.** On eight, `wheel` ended no sooner,
  since most of its time goes to a test suite that runs one test at a time.
  On two, `checks` took nearly nine minutes longer.
- **GitHub's runner took a median of 20.2 minutes for `checks` and 15.2 for
  `wheel`** in the 30 days to 2026-12-23, with a cache entry or without, and
  at most 33.5 and 21.0; `checks` had run on it since 2026-12-14, and on a
  larger one before. Both timeouts are 60 minutes, as they were.
- **A job waits a minute and a half for its runner,** where a Linux job
  waits 20 to 47 seconds: 3 or 4 seconds until EC2 has the instance, 47 to
  51 until Windows has booted and RunsOn's agent starts, and 27 to 37 until
  the runner listens for its job.
- **It ran the tests that GitHub's runner ran, with the same results,** on
  each size: 58 test targets with 4,083 tests passed and 4 ignored in
  `checks`, and in `wheel` 1,978 passed and 112 skipped on Python 3.11 and
  1,979 and 111 on 3.15.
- **The image holds what the jobs need.** `shell: bash` found Git Bash,
  which stands before WSL's `bash` on the `PATH`. `actions/setup-python`
  took Python 3.11.9 and 3.15.3 from the image's tool cache, the versions
  GitHub's runner has. `dtolnay/rust-toolchain` found rustup and Rust
  1.100.1 there, and `PyO3/maturin-action` built the wheel with MSVC.
- **No container started.** The trial gave `wheel` the `postgres` service that
  `ci.yml` gives it, with an empty image, which starts none, and Docker,
  which the image holds, listed none at the end. `windows.yml` has no such
  service.
- **A flush waits for the disk:** 1.8 milliseconds at the median, for 4 KiB.
  So the durability tests hold a store to its commits there, with no
  `extras=real-fsync`.
- **It has room.** Of the 25.4 GiB that were free, `checks` filled 10.4 and
  `wheel` 3.1. On an `m8id`, RunsOn puts the job's work on the instance's
  own disk, and the root volume stayed as it was.
- **The wheel is the same but for its paths.** It has the name, the tags and
  the 23 files of the one GitHub's runner built, and its native library has
  as much code, from the same version of the linker, and loads the same
  DLLs. It is 4 KiB smaller: 264 paths of Rust's dependencies start with
  `C:\Rust\.cargo` there, and with `C:\Users\runneradmin\.cargo` on GitHub's.
  The SBOM lists the same 362 components.
- **All six instances were Spot,** `m8i`, `m8i-flex` and `m8id` among them,
  and each ended with its job. None held an exchange's keys.
- **A run of both costs about 14 to 17 cents** on Spot: 6.4 for `checks` and
  8.0 for `wheel` in the trial, a fifth of it for the root volume. On-Demand
  costs about twice as much. On every push it would be about $22 to $27 a
  month, at the pace of the 30 days to 2026-12-23.
- **The steps of `windows.yml` as they are took a little longer,** in a third
  dispatch of such a branch that day, on this change's sources: 15.0 minutes
  for `checks` and 17.6 for `wheel`, after 100 seconds of waiting, for 8.0
  and 9.2 cents. Both passed, on an `m8i` each. They had no cache entry
  either, and saved one, which took 41 and 34 seconds and which the trial had
  left out.

**macOS runs when a maintainer starts it (QUA-703).** The maintainer took
`checks (macos-latest)` and `wheel (macos-latest)` off every pull request on
2026-12-23, until a provider they find affordable runs them. `macos.yml`
holds both, on GitHub's runner:

```bash
gh workflow run macos.yml --ref <branch>
gh run list --workflow macos.yml --branch <branch>
```

- **What stands above of `windows.yml` is true of it too:** its steps are
  held to `ci.yml`'s by the same test, its checks are read on the run and
  not on a pull request, no merge waits for them, and a maintainer who has
  read a fork's code pushes it to a branch here first.
- **Nothing else starts a job on macOS:** `tests/workflows.rs` fails one in
  a workflow that anything but a dispatch starts.
- **Between two runs nothing tests macOS.** Start one before a release
  ([RELEASE.md](../RELEASE.md)), whose macOS wheel is `wheel`'s, and for a
  change to what macOS alone does, such as SQLite's `fullfsync` or the
  limits of a worker there.
- **To have them on every pull request again,** `macos-latest` goes back
  into the `os` of `checks` and `wheel` in `ci.yml`, `macos.yml` and its rows
  on this page come out, the tests that name it change with them, and the
  maintainer adds both names to branch protection.

What each place that could run them costs, read on 2026-12-23:

- **GitHub's runner is billed at nothing** for a public repository. GitHub
  lists a macOS minute at $0.062, so December's 2,827 minutes to that day
  stand in its usage report at $175.27, with a discount of the same amount.
  From 2026-11-23 to 2026-12-23, on every push, the two legs ran 328 jobs,
  3,470 minutes in all: a `checks` leg that passed took 9.5 minutes at the
  median and a `wheel` leg 12.0.
- **RunsOn has none.** It runs Linux and Windows, publishes no macOS image,
  and [says of its runners](https://runs-on.com/runners/) that "macOS is not
  yet supported".
- **An EC2 Mac host costs about $770 or $1,080 a month.** `mac2-m2.metal`
  and `mac-m4.metal`, on Apple silicon, and the Intel `mac1.metal` are
  offered in two of eu-central-1's zones, each as a dedicated host, billed
  for 24 hours at least from its allocation. `mac2-m2` costs $1.05 an hour
  and `mac-m4` $1.48. The account's quota of each was 0 on 2026-12-22, and
  the runner on the host would be the project's to build, update and clean
  after each job.
- **Another provider's runner costs $0.06 to $0.08 a minute.**
  [Namespace](https://namespace.so/pricing) lists $0.06, prepaid, and
  [WarpBuild](https://www.warpbuild.com/pricing) $0.08, each for six vCPUs
  on Apple silicon: $210 to $280 a month at the minutes above, or about
  $1.30 to $1.70 for one start of both checks at their medians, less where a
  leg runs faster there. It would also need an account there, and access to
  the repository.

A move to another provider keeps the rules of this page: each job keeps its
check for exchange keys after the checkout and its timeout, and its row in
the table of [GitHub's runners](#githubs-runners) names the new runner.

## After the move

QUA-685 reads what still runs on GitHub's runners, and what RunsOn's do
beside them. This is its reading of 2026-12-23; the issue holds the run of
each job, its EC2 instance and the later readings.

**Four legs were left:** `checks` and `wheel` on macOS and on Windows. Since
then QUA-702 has moved the Windows ones, and QUA-703 has left the macOS ones
to [a maintainer's start](#windows-and-macos), so a pull request whose
`ci.yml` has both changes takes none of GitHub's runners, but for a fork's.
The macOS jobs stay an open exception in the table of
[GitHub's runners](#githubs-runners) until another provider is chosen: until
then, zero GitHub-hosted jobs means none but theirs and a fork's. No job but
these four legs and a fork's may take one of GitHub's runners in the seven
days from 2026-12-23 to 2026-12-29, UTC, as decided on 2026-12-23. The last
that did ran on 2026-12-22, in the rehearsal of the
[rollback](#rolling-back-to-githubs-runners). This lists each job of the
organization that ran on another runner than RunsOn's between two times, but
for a fork's:

```bash
(
  set -euo pipefail
  since=2026-12-23T00:00:00Z until=2026-12-30T00:00:00Z  # jobs that started from since on, and before until
  start=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  repos=$(gh repo list quantforge-rs --limit 1000 --json nameWithOwner --jq '.[].nameWithOwner')
  total=$(gh api orgs/quantforge-rs --jq '.public_repos + (.total_private_repos // error("only an owner sees every repository"))')
  [ "$(grep -c . <<<"$repos")" -eq "$total" ] || { echo "the list is not all $total repositories" >&2; exit 1; }
  printf '%s\n' "$repos" | while read -r repo; do
    gh api --paginate "repos/$repo/actions/runs?per_page=100" \
      --jq ".workflow_runs[] | select(.updated_at >= \"$since\" and .head_repository.full_name == .repository.full_name) | .jobs_url" |
      xargs -P 8 -I{} gh api --paginate "{}?filter=all&per_page=100" \
        --jq ".jobs[] | select(.runner_id > 0 and .started_at >= \"$since\" and .started_at < \"$until\" and (any(.labels[]; startswith(\"runs-on\")) | not)) | [.name, .started_at, .run_id, .runner_name] | @tsv"
  done | sort -u
  echo "complete: every repository, run and attempt was read, from $start on"
)
```

**Only a list that ends in `complete` counts as a reading.** A request that
fails, for a repository, a run or an attempt, ends the command with an error
and without that line, and what it printed before is partial. So does an
account that does not see every repository of the organization: an owner
runs it. The line gives the time the reading started, and only one that
started after `until` has seen the whole window.

It lists every run there is and reads those updated since `since`, however
old: a run can be run again for 30 days, and its jobs can start later still.
A list by the runs' creation would leave such a run out, and GitHub ends one
at 1,000 runs.

`filter=all` lists every attempt of a run, so a re-run counts. An attempt
that runs only the failed jobs again lists the others once more, under new
ids but with their first times and runners, and `sort -u` drops those
copies. Two jobs of one name that start in the same second stay two, since
each has a runner of its own.

**RunsOn's runners are slower, and start later.** Each cell gives the median
and the 95th percentile, on GitHub's runners in the 30 days to 2026-12-19
and on RunsOn's from each job's move to 2026-12-23. The time is that of the
jobs that passed, in minutes, and the wait is from GitHub's queue to the
runner, in seconds:

| Check | Time, GitHub | Time, RunsOn | Wait, GitHub | Wait, RunsOn | Failed, GitHub | Failed, RunsOn |
| --- | --- | --- | --- | --- | --- | --- |
| `checks (ubuntu-latest)` | 5.4, 7.1 | 9.8, 11.5 | 3, 4 | 22, 27 | 3 of 100 | 1 of 17 |
| `package` | 1.6, 3.5 | 2.1, 4.0 | 3, 4 | 20, 42 | 0 of 100 | 0 of 18 |
| `postgres 16` | 6.0, 8.0 | 11.6, 12.8 | 3, 4 | 22, 48 | 2 of 100 | 0 of 15 |
| `postgres 17` | 6.1, 7.8 | 10.2, 11.6 | 3, 4 | 22, 48 | 0 of 99 | 0 of 15 |
| `postgres 18` | 5.8, 7.8 | 9.6, 10.5 | 3, 4 | 955, 1017 | 2 of 99 | 0 of 10 |
| `python` | 23.2, 30.0 | 27.1, 28.2 | 3, 4 | 22, 46 | 1 of 95 | 0 of 7 |
| `wheel (ubuntu-latest)` | 10.2, 14.1 | 10.7, 13.9 | 3, 4 | 22, 43 | 2 of 96 | 1 of 11 |
| `analyze` | 7.0, 9.3 | 10.8, 11.7 | 3, 4 | 22, 136 | 0 of 132 | 0 of 9 |
| `scan` | 0.3, 0.3 | 0.3, 0.4 | 3, 4 | 21, 190 | 0 of 133 | 0 of 12 |

A cancelled job counts in neither share. `storage` and `wheels` are left
out: each ran for seconds, 20 after its legs, and failed where a leg of
theirs had failed or was cancelled. So is `testnet`, which fails for want of
its keys on either.

- **`postgres 18` waited a quarter of an hour,** for its turn under the
  `max-parallel: 2` that QUA-710 took out, and then for a second runner
  ([Moving a job to RunsOn](#moving-a-job-to-runson)).
- **`analyze` and `scan` waited up to 272 and 393 seconds,** as a run of one
  job can whose webhook was lost ([Capacity](#capacity)).
- **Two jobs failed for their runner's sake,** where none had on GitHub's:
  `checks (ubuntu-latest)` ran out of disk in its first run, before it asked
  for 80 GB, and on 2026-12-23 AWS took back the Spot instance of a
  `wheel (ubuntu-latest)` eight minutes into its run. RunsOn's app ran that job
  again by itself once the run had ended, On-Demand, and it passed, 28
  minutes after its first start.

**Nothing is left behind in AWS.** Read on 2026-12-23 at 10:33 UTC, the
region held no running instance, no volume, no address, no snapshot and no
open Spot request, and its one network interface was RunsOn's own
service's. Each of the 183 jobs that ended on RunsOn by then names an EC2
instance of its own, 183 in all, and RunsOn's bucket holds the metrics of
151 of them: all but `storage`'s and `wheels`', which ran for seconds.

**It costs about $33 a month,** at the pace of the 30 days to 2026-12-19,
beside the runs on Windows, about 14 to 17 cents each
([Windows and macOS](#windows-and-macos)):

- **The jobs, about $19.** By RunsOn's estimates a push's nine jobs of
  `ci.yml` cost 16 cents, the median of the nine runs that ran them all,
  `analyze` 1.9 and `scan` 0.2. The 183 jobs come to $2.71.
- **RunsOn's own service, about $13,** jobs or none: 44 cents a day for
  Fargate, public addresses and a secret, as AWS billed on 2026-12-18 and
  2026-12-19, before the first job.
- **GitHub's standard runners cost a public repository nothing.** What
  GitHub billed was the larger runners', $33.24 in those 30 days, and none
  has run a job since 2026-12-13.

**The alerts arrive.** The topic delivered each of its seven messages from
2026-12-20 on to its one subscription, and failed none: the cost report at
00:05 UTC each day, and an alert at 00:40 and at 00:59 UTC on 2026-12-23,
when the Spot quota was full. Five pushes to one pull request in 45 minutes
had filled it, each while the runners of the one before were still ending:
RunsOn launched those jobs On-Demand, and none waited for room. The budget
has not passed its limit. The Spot instance that AWS took back sent no
alert, so only its job's log tells of it.

**The rollback is as the maintainer merged it** on 2026-12-23 (#124), after
its rehearsal: [Rolling back to GitHub's runners](#rolling-back-to-githubs-runners).

**What has not run on RunsOn yet:** `publish`, which waits for its
`crates-io` environment ([RELEASE.md](../RELEASE.md)); and, from their
schedules rather than a push or a dispatch, `scan` (Thursdays), `analyze`
(Mondays) and `testnet` (daily), each due within the seven days.

## The tests under cargo-nextest

`checks` and the `postgres` legs run the crate's tests with
[cargo-nextest](https://nexte.st) (QUA-711). `cargo test` runs one test
program after another, and many tests mostly wait. nextest runs the tests of
every program together, each in a process of its own:

```bash
cargo nextest run --profile ci --all-features --locked
cargo test --doc --all-features --locked
```

- **`cargo test --doc` stays,** since nextest runs no doc tests.
- **Both run the same tests.** On 2026-12-24 `cargo nextest list` and
  `cargo test -- --list` named the same 2,431 tests with every feature and
  the same 2,029 in the SQLite-only build, 2 of each ignored, with 59 doc
  tests beside them. From an empty target directory nextest also builds the
  example `stand-in-worker`, which the end-to-end tests start.
- **The profile `ci`,** in `.config/nextest.toml`, runs eight tests at a
  time, goes on after a failure and runs no failed test again, so that a
  flaky test is seen.
- **No debug information is built** (`CARGO_PROFILE_DEV_DEBUG=0` and
  `CARGO_PROFILE_TEST_DEBUG=0`), in these jobs and in those of `cache.yml`
  that build their cache, whose key holds both ([The build
  cache](#the-build-cache)). A panic still names its file and line; a
  backtrace names its functions and not their lines.
- **One version is named,** `0.9.154`, in `ci.yml` twice and in `macos.yml`
  and `windows.yml`. `taiki-e/install-action` holds what it downloads to a
  checksum it carries, and with `fallback: none` it fails for a version it
  does not know.

**Tests that take turns are in a group of one thread.** A lock inside a
process holds nothing between two of them, and what only one program uses at a
time under `cargo test` can be used by two at once under nextest:

| Group | What its tests share |
| --- | --- |
| `restart-server` | The PostgreSQL server they stop and crash |
| `weak-server` | The PostgreSQL server with `fsync = off`, which one of them turns on for a while |
| `testnet-orders` | The testnet account they place orders on, which no pull request does |
| `futures-demo-account` | The futures demo account whose leverage one of them changes and another reads, whose positions three of them open, one under a stop and one beside the account's stream, and whose positions a monitor reads, which no pull request does |

A test that takes what a group shares asks for the group by name, and fails
under nextest where the group's filter does not name it. So in a leg that has
the server, a test that is renamed or added fails each time until it is in the
filter, rather than now and then beside another. Those of
`futures-demo-account` ask before they look for their keys, so every leg
holds their names to the filter, though each then skips. `cargo test` keeps
the locks.

## PostgreSQL

Each `postgres` leg starts three official `postgres:<major>` images as
service containers. `scripts/postgres-test-servers.sh configure` then sets
them up:

- **The server** serves TLS to `localhost`, with a certificate from a CA made
  for the run.
- **The weak server** has `fsync = off` in its configuration file. The
  durability tests show its refusal, turn `fsync` on with `ALTER SYSTEM`, and
  reset it.
- **The restart server** is the one the tests that need a server to go away
  under them stop and crash, with `docker` on its container: `docker kill
  --signal KILL`, so that it recovers from its write-ahead log as it starts
  again, and `docker stop`. No other test uses it, and one test at a time
  holds it, so a crash ends no test's session but its own.

Then `cargo nextest run --profile ci --all-features --locked` runs every
test, the SQLite ones included, with these variables, and `cargo test --doc`
the doc tests:

| Variable | Value |
| --- | --- |
| `QUANTFORGE_TEST_POSTGRES_URL` | The server over plain TCP (`sslmode=disable`), on which each test creates a database of its own |
| `QUANTFORGE_TEST_POSTGRES_TLS_URL` | The same server over TLS: `sslmode=verify-full`, with the run's CA as `sslrootcert` |
| `QUANTFORGE_TEST_POSTGRES_WEAK_URL` | The weak server |
| `QUANTFORGE_TEST_POSTGRES_RESTART_URL` | The restart server, on which each test creates a database of its own |
| `QUANTFORGE_TEST_POSTGRES_RESTART` | How the tests stop and start it: `docker:<container>` here, or `pg_ctl:<data directory>` for a cluster of the machine's own |
| `QUANTFORGE_TEST_POSTGRES_REQUIRED` | `1` |

**`QUANTFORGE_TEST_POSTGRES_REQUIRED=1` keeps a PostgreSQL failure from
passing as a skip.** Without it, a test that lacks its server skips, as on
the `checks` legs and on a machine with no server. With it, the test fails
instead. The same goes for a test that needs what a server
lacks, such as an `en_US.UTF-8` locale or a password in the URL. A test
finds its server through `server_url()` or `url()` in
`tests/storage/postgres/server.rs`, or `database_url()` in
`src/storage/postgres/tests/database.rs`, so the variable holds for every
test; a test that read the environment itself would skip in CI unseen.

**Selecting PostgreSQL never falls back to SQLite**, as these tests show on
every pull request:
- in each `postgres` leg, `a_connection_the_server_refuses_says_why_and_never_falls_back`
  and `a_file_at_the_default_sqlite_path_is_never_opened`
  (`tests/e2e/backends.rs`), and every command scenario on PostgreSQL, which
  ends by finding no SQLite file;
- for the server, in the same legs, `serve_run_keeps_the_store_its_flags_select_or_its_variables_and_never_the_other`
  and `serve_run_on_postgresql_never_opens_a_file_at_the_default_sqlite_path`
  (`tests/e2e/serve.rs`): a server on SQLite makes no table in an exported
  PostgreSQL database, and one on PostgreSQL makes no file where it runs,
  through a bundle, a job and a look at its history;
- in the SQLite-only lines of `checks`, the settings test that refuses
  PostgreSQL as not built (`src/storage/settings/tests/`).

**Runs leave nothing behind.** Each test creates what it uses, databases
and roles, under a name of its own (the process ID and a count), and drops
it when it ends. So tests run in parallel, and a run can follow another on
the same server. After the tests, `scripts/postgres-test-servers.sh
leftovers` fails the leg if a server holds any database or role beyond the
image's own.

**A test that stops or crashes a server runs on the restart server alone**,
as `crash::postgres::acknowledged_writes_survive_the_server_crashing` has
since QUA-114; until then it stopped the shared server with `pg_ctl` and ran
on demand.

One thing stays off CI: **PostgreSQL on macOS and Windows.** GitHub runs
service containers on Linux only, so the `wheel` legs there test the candle
reader on SQLite alone.

## The workers' sandbox

A backtest job runs in a worker that puts limits and a sandbox on itself,
and says what held ([worker-isolation.md](worker-isolation.md)). On Linux
that is all of it; on macOS and Windows most of it does not exist. So a
test of a guard asks the workers first, and where they enforce no such
guard it has nothing to hold them to: it skips, or, for a bundle that means
harm, holds the attempt to going through, as the
[threat model](security/remote-execution.md) says it does there.

**`QUANTFORGE_TEST_SANDBOX_REQUIRED=1` keeps a sandbox that is not on from
passing as one that is.** With it, a test of a guard the workers do not
enforce fails. Every job that runs tests on Linux sets it:

<!-- begin: sandbox required -->
| Job | The variable |
| --- | --- |
| `checks` | `1`, on its Linux leg |
| `postgres 16`, `postgres 17`, `postgres 18` | `1` |
| `python` | `1` |
| `container` | `1` |
| `wheel` | `1`, on its Linux leg |
| `publish` | `1`, for its release check |
<!-- end: sandbox required -->

An empty value is as if unset, as `macos.yml` and `windows.yml` leave it, and
as a leg of `ci.yml` on another platform would have it. With it set, a
Linux runner whose kernel had no Landlock, or a build whose seccomp filter
the kernel refused, fails the tests of that guard in `tests/workers/` in the
crate's suite and in `test_hostile_bundles.py` in the package's, where each
would otherwise skip, or hold a bundle to getting through, without having
tested the guard.

**No pull request's job places an order.** The package's suite holds a live session of a
Python strategy on the Binance Spot testnet, and the `trade close` of a
position one left (`test_cli_trade.py`); the crate's e2e tier holds a
limit order placed, replaced and cancelled there, a live run's market
order whose fills its account's stream brings, and a live run killed and
started again after orders were filled and cancelled by hand
(`tests/e2e/testnet.rs`). They trade only where
`QUANTFORGE_TEST_TESTNET_ORDERS=1` is set beside an account's keys in
`QF_API_KEY` and `QF_API_SECRET`; no job sets it or holds such keys, so
these tests skip in every job, and are run by hand
([CONTRIBUTING.md](../CONTRIBUTING.md#running-the-e2e-tiers)). So do the
policy tests' signed looks at Binance's futures demo
(`tests/policy/routes.rs`, `tests/policy/account.rs`), which place no order
and run where `QUANTFORGE_TEST_FUTURES_DEMO=1` is set beside such an
account's keys; the one of them that changes a setting, a leverage it puts
back, only where `QUANTFORGE_TEST_FUTURES_DEMO_SETTINGS=1` is set too, and
the one that places orders there (`tests/policy/orders.rs`), a market entry
it closes again, only where `QUANTFORGE_TEST_FUTURES_DEMO_ORDERS=1` is. One
test asks Binance's public futures hosts for candles, with no key
(`tests/futures_data/live.rs`), only where
`QUANTFORGE_TEST_FUTURES_MARKET_DATA=1` is set, which no job sets. Two
tests of the futures conformance gate ask the futures demo through the
gateway (`tests/futures_gate/live.rs`), one for each line's public listing
and prices and one, signed, for an account's kind and modes, and send no
order: only where `QUANTFORGE_TEST_FUTURES_GATE_LIVE=1` is set, and the
second where `QUANTFORGE_TEST_FUTURES_DEMO=1` and an account's keys are
too, which no job sets either. The gate itself runs in every job with the
other tests: its PostgreSQL cells are not run, and not passed, where a job
has no server or builds without PostgreSQL, and must run where a build
with it has `QUANTFORGE_TEST_POSTGRES_REQUIRED=1` set
([futures-conformance.md](futures-conformance.md#what-a-pass-is)). Every
other live test trades at an exchange of the test's own. Only the conformance
suite's `testnet` job trades: on its schedule or a maintainer's dispatch,
its step that runs the suite is handed its environment's testnet keys, and
places orders on that testnet
([CONTRIBUTING.md](../CONTRIBUTING.md#the-conformance-suite)); no other
step of it, and no other job, is.

**Every job that checks the repository out on a RunsOn runner holds its
runner to that** in the step after its checkout, before a build script, a
server's setup, an analysis or a test runs: `checks` and `wheel`, on each
of their legs, `package`, each `postgres` leg, `python`, `container`,
`analyze`, `scan`, each `testnet` leg, `publish` and the pilot's `fmt`. `analyze` and `scan`
run the base revision's copy of the script, checked out first, and check
out the revision they scan after it
([Runners and untrusted code](#runners-and-untrusted-code)). `scripts/no-exchange-keys.sh`
fails the job where the runner's environment holds a value in `QF_API_KEY`
or `QF_API_SECRET`, a blank one counting as none, and names the variable,
never its value. `ci.yml` names no secret, so GitHub hands its jobs none;
the step holds the runner to bringing none of its own, on GitHub's runners
and on RunsOn's, whose instances start with an environment that RunsOn made.
Without keys no test can sign a request, so none reads an account either.
`tests/workflows.rs` fails a job that can take a RunsOn runner and checks
the repository out, where its next step is not that script alone, in the
runner's own shell or `bash`: a step that an `if` could skip, that
`continue-on-error` lets fail, or that gives the script an `env` or a
directory of its own, is not that. It fails closed, as the runner rules do:
steps it cannot read for a checkout, such as one written as a flow mapping
(`- { uses: actions/checkout@v4 }`) or taken from an alias, fail the job
too, and so do `defaults`, the job's or the workflow's, that set more than
`run: shell: bash`, such as a `working-directory` that the script would run
from. The step reads what its job was given, and is no boundary of its own.
What keeps keys from a runner is that no workflow on a pull request names a
secret, and that the runner's role reads none of the stack's secrets or
parameters ([Runners and untrusted code](#runners-and-untrusted-code)).

What runs, on every leg:

- **`tests/workers/`**, with this build's binary as the worker: each limit
  run into, every way out of a scratch directory, every reach for another
  process, and a link planted where a bundle is written.
- **`tests/bundle/hostile.rs` and `src/server/tests/hostile.rs`**: archives
  and uploads made to do harm, or simply broken, 15,000 mutations of
  canonical tars among them, from a fixed seed. These need no sandbox, and
  run alike everywhere.
- **`test_hostile_bundles.py`**, in `python` and in each `wheel` leg: real
  bundles that mean harm, through a real `serve run` whose workers are the
  Python of the run, on SQLite and, where the job has a server, on
  PostgreSQL.

**`container` runs the first and the last of those once more, with every
worker in a container** ([worker-isolation.md](worker-isolation.md#the-container-profile)).
`scripts/container-profile-check.sh` builds the binary and the package's
wheel, and from the two the worker image of `deploy/Containerfile`, for
Python 3.11; it tells the tests to start their workers in it
(`QUANTFORGE_TEST_WORKER_PROFILE=container`,
`QUANTFORGE_TEST_WORKER_IMAGE`), by Docker and its own runtime; and it ends
by failing where a worker's container is still there. So every limit, every
way out of a scratch directory and every hostile bundle is held once by the
worker's own sandbox and once behind a container's as well, and
`tests/workers/container.rs`, which needs an engine and skips in every other
job, holds the containers to what the profile says: no network for a
program with no sandbox of its own, a read-only root, the job's limits, and
none that outlives its worker. With `QUANTFORGE_TEST_SANDBOX_REQUIRED=1`
the worker's own guards have to hold in its container too. The job has no
PostgreSQL server: a worker never sees the store, and the legs that have
one run the same workers' tests on it as processes. Podman and gVisor are
run by hand, with the same script
([server-deployment.md](server-deployment.md#what-is-tested)).

## The Python package

The `python` job checks [the Python package](python-package.md), whose
crate the other jobs do not build: a cargo command at the repository's root
acts on the `quantforge` crate alone. In `checks`, `cargo fmt --all` and
the file-size budget read it, and neither builds it.

The job is one script, `scripts/python-package-check.sh python3.11
python3.15`, which prints, in this order:

- **Clippy for the crate**, with and without the default features, and
  `cargo check` with Rust 1.89.
- **The `quantforge` binary**: `cargo build`, since the tests of the candle
  reader read stores the command line itself wrote, the worker's run
  strategy bundles on its `serve run`, whose workers are the Python of the
  run, and from its own `backtest --strategy` and `trade run --strategy`,
  whose worker is
  ([the Python worker](python-worker.md#testing-it)), the client's
  list, get and cancel the jobs of one
  ([the Python client](python-client.md)), those of a submission hold
  the bundle the client builds to the one the binary's own
  `backtest --remote` builds of the same files
  ([submitting a backtest from Python](python-bundles.md)), and those of a
  job that is followed read its log, its result and its provenance from
  one ([a job from Python](python-jobs.md)). The script
  tells every run below where it is, in `QUANTFORGE_PY_TEST_CLI`.
- **The wheel**: `maturin build` once, then the tests against it in a fresh
  virtualenv of each Python named, where it is installed with its two
  extras, as `pip install "quantforge-py[numpy,pandas]"` installs it.
  Nothing is rebuilt between them: the package promises one wheel for
  Python 3.11 and every later version, and the two are the oldest it
  supports and the newest released. The newest is raised by hand as a new
  Python is released.
- **The wheel on the oldest NumPy and the oldest pandas** the extras take,
  2.0.0 and 2.2.2, each of which `pyproject.toml` pins in a dependency
  group, with `QUANTFORGE_PY_TEST_OLDEST_NUMPY=1` and
  `QUANTFORGE_PY_TEST_OLDEST_PANDAS=1` telling the tests so. Every other
  run with them has the newest `pip` finds for its Python. Neither Python
  named here has a wheel of both the oldest and the newest NumPy: NumPy 2.0
  and pandas 2.2.2 run on Python up to 3.12, and the newest NumPy from 3.12
  on. So this run is on the first Python named, where that is the oldest
  the package supports, as it is here: the script says so where it is not,
  and tests the two oldest nowhere.
- **The wheel with its `numpy` extra alone**, as
  `pip install "quantforge-py[numpy]"` installs it, on the first Python
  named, with `QUANTFORGE_PY_TEST_WITHOUT_PANDAS=1` telling the tests that
  there is no pandas. The tests of the frames are skipped there, and every
  other test, those of the arrays among them, holds the package to working
  with NumPy and without pandas.
- **The wheel without its extras**, as `pip install quantforge-py` installs
  it, on the first Python named, with `QUANTFORGE_PY_TEST_WITHOUT_NUMPY=1`
  and `QUANTFORGE_PY_TEST_WITHOUT_PANDAS=1` telling the tests that there is
  no NumPy and no pandas. The tests of the arrays and of the frames are
  skipped there, and every other test holds the package to working without
  either.
- **The SQLite-only wheel** (`--no-default-features`), with
  `QUANTFORGE_PY_TEST_SQLITE_ONLY=1` telling the tests which build it is.
- **The in-place install**: `maturin develop --extras numpy,pandas` in a
  virtualenv, the import, and the tests again, as a contributor runs them.

**It runs them side by side,** as `QUANTFORGE_PY_CHECK_SIDE_BY_SIDE=1` tells
the script on RunsOn's sixteen vCPUs, in two rounds. In the first go the two
clippy passes, the check with Rust 1.89, the binary and the two wheels: the
passes, the check and the wheels build in `target/lints`, `target/msrv` and
`target/extension`, since two Cargos that build into one directory wait for
each other. In the second go the seven runs of the tests, each in a virtualenv
of its own. Between the two `maturin develop` installs in place: it writes the
extension into `quantforge-py/python/`, in the checkout that every run reads,
so it is over before the first of them starts, and no run but its own imports
the package from there. What each prints is kept apart and printed whole, in
the order above, with the seconds it took, once all of its round have ended.
One that fails stops no other of its round, and the script then names each
that failed.

**Without the variable one thing runs after another,** in the same order and
the same directories, and the first that fails ends the script: on a
contributor's machine, for a fork's pull request and after a rollback, whose
runners at GitHub have four vCPUs, and in `cache.yml`'s job.

The tests are the package's whole suite each time, but for the tests of
the frames where there is no pandas, and of the arrays too where there is
no NumPy. The golden parity test is among them
([golden-parity.md](golden-parity.md)), so a strategy written in Python is
held to the Rust one's frozen results on the oldest Python and on the
newest, without the extras, and in the SQLite-only wheel as well. A run
that is not what the tests were told, one with a NumPy or a pandas that was
said to have none or one without that was not, stops before its first test.
The [parity contract](#the-parity-contract) is among them as well, in each
of the seven runs.

**Each run is spread over worker processes** by pytest-xdist, here and in
the `wheel` legs, whose two runs go side by side and share them: twice as
many as the runner has vCPUs, since most tests wait for a process they
started, and eight at most, since on macOS each commit to SQLite waits for
the disk, and more workers wait on one another. Here the runs that go at
once share twice the runner's vCPUs between them, so each of the seven has
four on sixteen vCPUs. `QUANTFORGE_PY_TEST_WORKERS` names another number,
here for each run, and `0` runs one test at a time, which is how to tell a
test that fails beside others from one that fails alone. The two Pythons of
a `wheel` leg still run side by side then, so to run a test alone there,
name one Python to the script. `--dist worksteal` hands a worker that is
done the tests another has not begun.

**The job has a PostgreSQL server,** one service container of
`postgres:18`, for the tests of the candle reader
([python-reader.md](python-reader.md)): each writes a store with the
binary, a SQLite file and a database of its own on the server, and reads
both from Python. The step sets `QUANTFORGE_TEST_POSTGRES_URL`, the
variable the crate's tests read, and `QUANTFORGE_TEST_POSTGRES_REQUIRED=1`,
so a test that could not reach the server fails where it would otherwise
skip. The SQLite-only wheel opens no PostgreSQL store, and its run skips
those tests whatever it is told, but for one: a job submitted, followed and
read back from a server whose store is PostgreSQL
(`test_server_stores.py`). A client opens no store and a worker is handed
none, so the package that cannot open one runs that job as any other does:
only the binary, which serves, holds the database. The server is the newest
major of the three the `postgres` legs cover, and the Linux `wheel` leg's is
the oldest. The reader's statements are the store's own, which those legs
run on every major; the Python side of them, and a server's jobs run from
Python, are held on the two majors the parity matrix takes its evidence on
([The parity contract](#the-parity-contract)).

maturin, pytest, pytest-xdist, NumPy and pandas come from PyPI, at the
versions `pyproject.toml` asks for, and NumPy and pandas as wheels or not at
all:
the script installs them into every virtualenv that has them itself, the
in-place install's among them, and compiles neither. Its wheels are built
in the `dev` profile, on Linux only: the wheel a release carries, for each
platform, is the `wheel` legs' ([The wheels](#the-wheels)).

## The wheels

The `wheel` legs build [the Python package](python-package.md)'s wheel for
each platform as a release would publish it, and test it on that platform.
`python` tests a wheel built in the `dev` profile, on Linux alone; these
test the wheels a release carries.

<!-- begin: wheels -->
| Leg | Built | For |
| --- | --- | --- |
| `wheel (ubuntu-latest)` | In a `manylinux_2_28` container | Linux on x86-64, with glibc 2.28 or later |
| `wheel (macos-latest)` | On the runner | macOS on Apple silicon |
| `wheel (windows-latest)` | On the runner | Windows on x86-64 |
<!-- end: wheels -->

The Linux leg runs on a RunsOn runner, on every pull request. The macOS leg
is a job of `macos.yml`, on GitHub's runner, and the Windows one a job of
`windows.yml`, on a RunsOn runner: a maintainer starts either
([Windows and macOS](#windows-and-macos)).

Each leg runs:

- **The build:** `maturin build --release --compatibility pypi`, through
  `PyO3/maturin-action`, which installs the maturin `pyproject.toml` asks
  for. The wheel has the crate's default features, both stores, as every
  published artifact has them, and is tagged `cp311-abi3`: one wheel for
  every Python from 3.11 on. `--compatibility pypi` fails a wheel whose
  tag PyPI would refuse, such as Linux's plain `linux` tag, which maturin
  gives a wheel no manylinux takes. The Linux wheel is built in the action's
  `manylinux_2_28` container, so that it loads on any Linux with glibc
  2.28 or later. Its target directory, `target/wheel`, is its own: before
  a build in the container the action removes the build scripts of the
  directory it builds in, which the binary's build on the runner needs.
  The leg makes `target` itself on the runner first: the container builds
  as root, and the action gives the runner back only `target/wheel` and
  `dist`, so a `target` the container made would stay root's, and the
  binary's build could write nothing in it.
- **The binary, beside it:** `cargo build --locked`, the `quantforge`
  binary the candle reader's tests need, in a step that runs in the
  background (`background: true`) while the wheel builds. It builds in
  `target/debug`, so neither waits for the other's lock, and on Linux it
  has the processors to itself while the action pulls its container.
  `wait-all` before the tests fails the leg where the binary did not build.
- **The tests:** `scripts/python-wheel-check.sh dist <oldest> <newest>`.
  It has cargo build the binary, which finds it built, then installs the
  wheel with its two extras into a fresh virtualenv of each Python and runs
  the package's whole suite against it, the golden parity test among it.
  The two suites run side by side, each with stores of its own on the one
  server; the log has what each printed, whole, once it has ended, and one
  that fails does not stop the other. The Pythons are the oldest the
  package supports and the newest released, as in `python`, each named by
  its path, since Windows has no `python3.11` to name. On Windows the script
  runs in Git Bash.
- **The artifact:** the wheel that passed, kept with the run as
  `wheel-<os>`, such as `wheel-windows-latest`. A leg that fails keeps
  none.

**The Linux leg has a PostgreSQL server,** one service container of
`postgres:16`, the oldest major the project supports, where `python` has
the newest, and sets `QUANTFORGE_TEST_POSTGRES_URL` and
`QUANTFORGE_TEST_POSTGRES_REQUIRED=1`: there the wheel's reader reads the
stores the binary wrote on both backends, and a test that could not reach
the server fails. The macOS and Windows legs have no server, since GitHub
runs service containers on Linux alone, and both variables are unset
there: the reader's PostgreSQL tests skip, and the package is imported and
tested with no database at all.

**A wheel is held to the package as it is published.** The script never
tells the tests that a wheel is the SQLite-only build, so one built
without the `postgres` feature fails: `STORAGE_BACKENDS` has to name both
stores (`test_package.py`), and selecting PostgreSQL has to reach for the
server, where that build refuses it as not built (`test_reader.py`). The
SQLite-only build is never taken for a release's wheel.

The script ends by naming the wheel it tested and its SHA-256, by which a
record in the parity matrix's [evidence ledger](parity/README.md#evidence)
names a published file.

**The parity contract runs in every leg,** with the wheel a release would
carry: on the Linux leg on both stores, and on macOS and Windows on SQLite
([The parity contract](#the-parity-contract)).

## The parity contract

**The goldens, a run made in Python, a run the command line made and a run
a server made are one result, on SQLite and on PostgreSQL.**
[golden-parity.md](golden-parity.md#the-parity-contract) states the
contract clause by clause, each with its test. This section says where it
runs.

It is one module of the Python package's suite,
`quantforge-py/tests/test_parity.py`, so it runs wherever the suite does,
and has no check of its own:

<!-- begin: parity runs -->
| Check | Stores | PostgreSQL |
| --- | --- | --- |
| `python` | SQLite and PostgreSQL | `18` |
| `wheel (ubuntu-latest)` | SQLite and PostgreSQL | `16` |
| `wheel (macos-latest)` | SQLite | none |
| `wheel (windows-latest)` | SQLite | none |
<!-- end: parity runs -->

Every one of them but the macOS and Windows legs, which a maintainer starts,
is [required](#required-checks), so a leg that drifts from the goldens, or
from the other legs, blocks the merge.

- **Both scripts run the suite whole.** `scripts/python-package-check.sh`
  and `scripts/python-wheel-check.sh` run `pytest`, on several processes at
  once, with no test named and none left out, so the contract cannot be
  skipped by a script.
- **On Linux the PostgreSQL legs cannot skip.** Both jobs set
  `QUANTFORGE_TEST_POSTGRES_REQUIRED=1`, with which a leg that finds no
  server fails. On macOS and Windows, where a job has no server, the two
  SQLite legs run and the two PostgreSQL ones skip.
- **Two majors, the oldest and the newest.** The parity matrix takes
  real-store evidence on PostgreSQL 16 and on 18
  ([parity](parity/README.md#evidence)), so the Linux `wheel` leg's server
  is 16 and `python`'s is 18. The store's own statements run on 17 as well,
  in the `postgres 17` leg.
- **`python` runs it seven times,** once in each run of the suite: on the
  oldest Python and the newest, on the oldest NumPy and pandas, without
  pandas, without either, in the SQLite-only wheel and in place. The
  SQLite-only build opens no PostgreSQL store, so `postgres local` is no
  leg of that run; its five other legs run, `postgres cli` and `postgres
  remote` among them, since a worker and a client open no store.
- **It needs nothing the suite did not have:** the `quantforge` binary the
  scripts build, which stores the candles, runs the strategy from the
  command line and serves the jobs, and the Python of the run as the
  worker of both.

It takes about three seconds: one `data sync` of the day, one run from the
command line, one server and two jobs for each store. To run it alone, with the package installed
([python-package.md](python-package.md#building-it)) and a server to hand:

```bash
cargo build
cd quantforge-py
QUANTFORGE_TEST_POSTGRES_URL='postgres://quant:test-pw@127.0.0.1:54329/postgres?sslmode=disable' \
  QUANTFORGE_TEST_POSTGRES_REQUIRED=1 pytest tests/test_parity.py
```

Without the two variables it runs its SQLite legs and skips the others.

## Running them locally

The same commands as CI, but for `cargo test`, which runs the tests and the
doc tests that CI runs with cargo-nextest and `cargo test --doc`
([The tests under cargo-nextest](#the-tests-under-cargo-nextest)). To run them
as CI does, install the version it names, with
`cargo install --locked cargo-nextest@0.9.154` or a
[prebuilt binary](https://nexte.st/docs/installation/pre-built-binaries/):

```bash
# checks
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings
cargo clippy --all-targets --no-default-features -- -D warnings
cargo test --all-features --locked
cargo test --no-default-features --locked

# package, after `rustup toolchain install 1.89`
cargo +1.89 check --locked --all-targets
cargo +1.89 check --locked --all-targets --no-default-features
CARGO_TARGET_DIR=target/publish cargo publish --dry-run --locked

# postgres 16, 17 or 18, with Docker
eval "$(scripts/postgres-test-servers.sh start 16)"
cargo test --all-features --locked --no-fail-fast

# python, with CPython 3.11 or later; name each interpreter to test on.
# with the variables of `start` exported and its servers still up, as
# here, the reader's tests run on postgresql too
scripts/python-package-check.sh python3.11 python3.15

# wheel, with maturin 1.16 or later: this platform's wheel, built for
# release into a directory that holds no other wheel, and tested as its leg
# tests it; with the servers of `start` up, on postgresql too
maturin build --release --manifest-path quantforge-py/Cargo.toml --out dist
scripts/python-wheel-check.sh dist python3.11 python3.15

# container, on Linux with Docker; QUANTFORGE_TEST_WORKER_ENGINE=podman
# takes Podman, and QUANTFORGE_TEST_WORKER_RUNTIME=runsc runs on gVisor
scripts/container-profile-check.sh python3.11

scripts/postgres-test-servers.sh leftovers
scripts/postgres-test-servers.sh stop
```

On Linux, `maturin build` builds the wheel on the machine itself, not in
the leg's `manylinux_2_28` container, so its platform tag may differ from
the one a release publishes. `scripts/python-wheel-check.sh` runs on Windows
too, in Git Bash, where each interpreter is named by its path, as
`py -0p` lists them.

`start` runs the three servers on `127.0.0.1:54329`, `127.0.0.1:54330` and
`127.0.0.1:54331`, set up as in CI, and prints the six variables to export.
A server of your own works too, such as the Homebrew ones in
[storage-conformance.md](storage-conformance.md#postgresql), where a second
cluster, driven by `pg_ctl`, is the restart server.

`./scripts/release-check.sh` runs the `checks` and `package` lines in one go,
and the PostgreSQL tests too when the variables are exported. It gives the
publish dry run a target directory of its own: the dry run's verify build
would otherwise leave `target/debug`'s binary pointing at the packaged copy
of the sources, and later test runs would run that copy. It also fails if
the crate's package list names a file of `quantforge-py/`. It does not run
the `python` job's script: the crate is released without the Python
package's tools.

`scripts/python-package-check.sh` without arguments tests on `python3`
alone, with its extras, with NumPy alone and without either, and on the
oldest NumPy and the oldest pandas only where that `python3` is Python
3.11.
It makes its virtualenvs with `python -m venv`, which on Debian and Ubuntu
needs the `python3-venv` package.

## How long they take

**The time that counts is the one from a push to its last required check.**
One command gives it for any pull request, by its last commit, or for a
commit, and with it each job's wait for a runner, its run and its slowest
steps. It asks GitHub through `gh`, needs Python 3.9 or later, and only
reads:

```bash
scripts/ci-time.py 125
```

**The target is a p50 of 5.5 minutes or less,** one fifth of the 27.5 that
the checks took when it was set.

This is the baseline, read on 2026-12-23 over the pushes since the move to
RunsOn, in minutes from the push until each required check had passed:

```bash
scripts/ci-time.py --since 2026-12-22 --until 2026-12-23T13:50:00Z
```

| Required check | p50 | p95 |
| --- | --- | --- |
| **The last of them** | **27.8** | **28.9** |
| `python` | 27.8 | 28.9 |
| `storage` | 26.7 | 28.5 |
| `postgres 18` | 26.3 | 28.1 |
| `wheels` | 16.1 | 19.8 |
| `wheel (ubuntu-latest)` | 13.4 | 15.9 |
| `postgres 16` | 12.6 | 14.8 |
| `checks (ubuntu-latest)` | 11.6 | 13.9 |
| `analyze` | 11.4 | 13.7 |
| `postgres 17` | 11.2 | 13.4 |
| `CodeQL` | 11.2 | 13.5 |
| `CodeRabbit` | 4.6 | 7.1 |
| `package` | 3.7 | 5.2 |
| `scan` | 0.8 | 2.4 |
| `gitleaks` | 0.7 | 2.2 |

- **Ten of the 30 pushes count:** those whose runs all passed at the first
  attempt, with every required job on RunsOn. Of the others, the next push
  cancelled 14, 2 had a run that ran again, and 4 came before `python`,
  `wheel (ubuntu-latest)`, `analyze` and `scan` had all moved. With ten, the
  p95 is close to the slowest, 29.0.
- **The checks are those required that day,** `storage` and `wheels` among
  them, so no leg on macOS or Windows counts, though most of these pushes
  still ran them.
- **`python` was the last in eight, and `storage` in two.** `storage` waited
  for `postgres 18`, which itself waited 8 to 17 minutes for its turn
  ([Capacity](#capacity)), so a faster `python` alone would have gained
  about a minute. QUA-710 took out that turn, `storage` and `wheels`.
- **`CodeRabbit` is no job of this repository's,** and its p95 is over the
  target: once the jobs are fast, a push can wait for its review.

The script's head says how it counts: where the clock starts, and what a
check that ran again counts as.

**A run of the Python package's suite ends with its 25 slowest setups, calls
and teardowns** (`--durations=25` in `quantforge-py/pyproject.toml`), in the
logs of `python` and of the `wheel` legs.

The PostgreSQL legs, recorded on 2026-11-07 on an Apple M2 Max with Docker
Desktop and a warm build, 934 tests each:

| Major | Image | Servers up | `cargo test` |
| --- | --- | --- | --- |
| 16 | 16.15 | 2.5 s | 40 s |
| 17 | 17.11 | 2.8 s | 38 s |
| 18 | 18.6 | 2.8 s | 38 s |

At macOS's background priority, where timers run late, the suite took
102 s on 16.

## What they are evidence for

The [parity matrix](parity/README.md) names this CI (as ALG-411, the
`wheel` legs as ALG-384, and the parity contract as ALG-530) among the
evidence for these capabilities. The release gate, ALG-769, turns runs into
records in `evidence.jsonl`.

| Capability | What runs it |
| --- | --- |
| `storage.conformance` | The conformance groups (`tests/storage/conformance/`) on SQLite, and on PostgreSQL in each `postgres` leg, directly and through `AnyStore`, the execution store's `execution` group among them |
| `storage.durability` | The `durability`, `recovery` and `restart` groups, `src/storage/postgres/tests/durability.rs`, the weak server, and on the restart server `tests/storage/crash.rs`'s server crash and `tests/storage/postgres/restart.rs` ([storage-durability.md](storage-durability.md#what-was-exercised)) |
| `storage.migrations` | `tests/storage/migration.rs`, `migration_execution.rs` and `migration_provenance.rs`, which migrate every earlier schema, 1 to 10, on SQLite; the PostgreSQL chain's tests; and `data migrate`'s copy and verification (`tests/storage/transfer/`) |
| `data.segments`, `data.backend_identity` | The segment groups and the segment spec's cases on both backends, and `both_backends_tell_the_same_story` (`tests/e2e/backends.rs`) |
| `data.sync`, `data.validate` | The command scenarios of `tests/e2e/offline.rs` on both backends, against the mock exchange |
| `data.history` | `tests/e2e/history.rs`: `serve run`'s history routes read back against the store on both backends, and `both_backends_answer_byte_for_byte_alike`; `tests/workers/frozen.rs`: the goldens' frozen day read back over the routes on each, and the same bytes from both; the routes' own tests in `src/server/tests/` run on SQLite |
| `config.storage`, `release.no_hidden_sqlite` | `tests/e2e/backends.rs`, and every command scenario on PostgreSQL; for the server, `tests/e2e/serve.rs`: `serve run` keeps the store its flags select, or its variables where no flag does, and never touches the other; for Python, `test_reader.py` and `test_reader_stores.py` in `python`: an argument over its variable over the default, and no SQLite file made, opened or read where PostgreSQL is selected; and the parity contract, whose reader and server on PostgreSQL leave no file where they ran |
| `strategy.backtest_local` | From Python, the [parity contract](#the-parity-contract)'s two `local` legs, in `python` and each `wheel` leg: the goldens' strategy run by `run_backtest` over the candles a `CandleReader` read from a SQLite store and from a PostgreSQL one, each result the goldens' digit for digit; `test_golden_parity.py` holds the strategy itself, from the dataset's file. From the command line, the contract's two `cli` legs and `test_cli_backtest.py`, in the same jobs: `quantforge backtest --strategy --python` of the strategy's file prints the goldens' report over the candles the command read from each store, in a worker that is the Python of the run; what the command does before that worker starts, on each store, is `tests/e2e/local.rs`'s, in `checks` and the `postgres` legs, and the worker's part, with no limit and no worker after it, `tests/workers/own.rs`'s |
| `strategy.backtest_remote` | From Python, the parity contract's two remote legs: the same strategy's file submitted with `client.backtest.submit` to a `serve run` on each store, each job's result the goldens' and the local run's, its provenance naming the code hash and the two segment hashes the test computes from the frozen files. From the command line, `test_worker_jobs.py` in the same jobs and `tests/e2e/remote.rs` in `checks` and the `postgres` legs: `backtest --remote` of the goldens' strategy file prints the goldens' report, on each store |
| `strategy.python_reader` | The parity contract: what a `CandleReader` gives from each store is the dataset's text, the store's own rows, and what the server reads from the same store; with `test_reader_stores.py` in the same jobs and `tests/storage/reader.rs` on both backends in every leg |
| `jobs.lifecycle` | From Python, `test_client_jobs.py`, `test_submit_jobs.py` and `test_handle_jobs.py` in `python` and each `wheel` leg, on SQLite and, where the job has a server, on PostgreSQL: a job submitted, queued, running, cancelled, succeeded and failed, listed, got and followed; the parity contract's jobs pass from submitted to succeeded on each store. From the command line, `tests/e2e/remote.rs` |
| `jobs.results` | From Python, the parity contract and `test_handle_jobs.py`: a job's result, log and provenance read back on each store, each result file held to the hash its job lists and the provenance to the identity taken again of its inputs, and the job run again from its provenance to the same three files. From the command line, `backtest --remote` downloads a job's trades and holds them to their hash (`test_worker_jobs.py`, `tests/e2e/remote.rs`); it has no command for a provenance or a rerun, which the routes give |
| `release.artifact` (`sqlite-build`) | The SQLite-only lines of `checks` and `package` |
| `release.artifact` (`wheel`) | The `wheel` legs: each platform's wheel, built as a release would publish it, passes the package's suite on that platform, on macOS and Windows when a maintainer starts it, the candle reader's tests on SQLite, and on Linux on PostgreSQL too; a wheel without the `postgres` feature fails it ([The wheels](#the-wheels)) |
| `release.wheel_surface` | `test_package.py` in the `wheel` legs: each wheel publishes the names `__all__` lists and no other, none of them a webhook or a Telegram API |
| `jobs.isolation` | `tests/workers/` in every `checks` and `postgres` leg, on each store: workers within their limits, with nothing of the store, alone and through the queue of a server that keeps their jobs and results in it, and every way out refused where the sandbox holds, which on Linux it has to ([The workers' sandbox](#the-workers-sandbox)); and the hostile-bundle suite, `test_hostile_bundles.py`, in `python` and the `wheel` legs, each bundle through a real server on SQLite and on PostgreSQL |
| `jobs.recovery` | `tests/workers/outages.rs`, in every `checks` leg on SQLite and in each `postgres` leg on the restart server: a server whose store goes away while a job runs and another waits, a SQLite file that cannot be opened and PostgreSQL crashed and held down, answers `503` meanwhile, serves the job that ended before as it was, ends the running one once the store is back and runs the queued one once, and leaves no worker and, on PostgreSQL, no session once it stops; `tests/e2e/outages.rs`, `serve run` through a crash of its PostgreSQL, within its pool; `src/server/tests/outages.rs`, a job waiting out its store past ten tries and asking again after a lost answer; and the restarts of a server itself in `test_server_stores.py`, `tests/backtest_jobs/` and `tests/e2e/jobs.rs` |

`data.history`'s release evidence on both exchanges is ALG-703's.

**The server on PostgreSQL has ALG-530, ALG-703 and ALG-730 for its
evidence** in the matrix: `strategy.backtest_remote`, `jobs.lifecycle`,
`jobs.results` and `jobs.recovery`. ALG-530 is the parity contract and
ALG-730 the `jobs.recovery` row, both above and both on every pull request;
ALG-703 is the release's own run, on both exchanges. Beside them, what
holds a server to doing on PostgreSQL what it does on SQLite
([what a server keeps](storage-schema.md#what-a-server-keeps)) is, on every
pull request:

- **`tests/workers/frozen.rs`**, in every `checks` leg on SQLite and in
  each `postgres` leg on both: the goldens' frozen day stored as a sync
  leaves it, read back over the history routes, run as a job in a real
  worker to the goldens' result digit for digit, recorded with the segment
  history serves and the one packed for the job, and rerun to the same
  result; and every answer of the two stores compared, byte for byte, with
  only the backend that recorded the job differing.
- **`tests/workers/artifacts.rs`**, in the same legs: behind a server on
  each store, a candle corrected, and a segment, a bundle, a result, a
  provenance and a log altered and deleted in SQL. A correction changes
  what history lists and nothing a job ran on; nothing altered is served,
  shown or run; a rerun names every part the store no longer holds as
  recorded; and each answer is the same words on both.
- **`tests/backtest_jobs/`** and **`tests/e2e/jobs.rs`**, in the same legs:
  a job's states, a cancel, the order jobs start in, and a server that
  starts on jobs another left running and queued, on each store.
- **`test_server_stores.py`**, in `python` and in each `wheel` leg, on
  SQLite and, where the job has a server, on PostgreSQL: a real `serve run`
  whose workers are the Python of the run, killed while a job runs and
  another waits, and stopped the same way where a signal can ask it to. The
  next server on its store serves the finished job's result, log and
  provenance byte for byte, fails the one that ran, runs the queued one
  once, and lists all three as they were; on PostgreSQL no file appears
  where the servers ran. A server on each store tells the frozen day alike
  there as well, and a client that holds no storage setting runs a job on a
  server whose store is PostgreSQL.

**What a server does while PostgreSQL itself fails or restarts under it, or
while writers race, is ALG-730's**, and since QUA-114 its tests run on every
pull request: the `jobs.recovery` row above, `tests/workers/ingestion.rs`
for jobs that start while their candles are written, each run on what its
provenance names and its rerun verified, and the `recovery` and `restart`
groups beneath them ([storage-durability.md](storage-durability.md#what-was-exercised)).

**The candle reader's own capability, `strategy.python_reader`, has ALG-530
for its evidence,** and the parity contract is that run: it reads the
goldens' candles out of each store, and holds them to the dataset's text,
to the store's own rows and to what the server reads from the same store.
Beside it, `tests/storage/reader.rs` holds the reader on both backends in
every leg, and `test_reader_stores.py` in `python` and the `wheel` legs:
stores the command line wrote, read from Python on SQLite and on the job's
PostgreSQL, the same batch from either.

**The Python side of `jobs.lifecycle` has ALG-530 and ALG-703 for its
evidence too.** What holds the Python client to a job's states is
`test_client_jobs.py` in `python` and in each `wheel` leg: a real `serve
run` with a job that succeeded, one that failed, one that is running and
one queued, listed, got and cancelled from Python, on SQLite and, where the
job has a server, on PostgreSQL. Submitting a job from Python is held by
`test_submit_jobs.py`, and following one to its end, its log, its result
and its provenance by `test_handle_jobs.py`, in the same jobs and on the
same stores. The parity contract then holds a job's result to the goldens
and to the same strategy run in the test's own process, over the candles
read from the server's store.

**The goldens are evidence of their own.** The matrix names them, as
ALG-383, for `strategy.backtest_local`: the frozen SMA-cross results
reproduced from candles stored for each venue in each store, from the
command line and from Python ([golden-parity.md](golden-parity.md)).
`tests/golden/` holds the engine to them in every `checks` leg, by the
decisions they record; `test_golden_parity.py` holds a strategy written in
Python to them in `python`. Neither reads the candles from a store: the
parity contract does, from Python, out of each store.

**What the parity contract leaves open.** It runs on Binance's Spot line,
the one the goldens name and the one a command stores candles of today.
Bybit, reserved for a release after 0.3 (scope change SC-3 in the
[parity matrix](parity/README.md#keeping-the-matrix)), has no cells here;
when a command stores its candles, the same test takes its line as well.
And the contract writes no record: turning its runs into records in
`evidence.jsonl` is the release gate's, as for every row above.

**The command line's own run needs a Python that holds the package,** which
only `python` and the `wheel` legs have. `checks` and the `postgres` legs
build no wheel: there a program of the crate's own stands in for the
interpreter ([architecture.md](architecture.md#tests)), so `backtest` and
`trade run` are held from their flags to what they leave in each store, with
the library's own worker between them and the strategy the tests share,
and no line of Python runs. A strategy's file runs from the command line
only in the jobs that test the package, each of them
[required](#required-checks) but the ones on macOS and Windows, which a
maintainer starts.
