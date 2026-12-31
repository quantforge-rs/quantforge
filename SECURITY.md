# Security Policy

## Supported Versions

The latest published `0.x` release receives security fixes.

## Reporting a Vulnerability

Report a vulnerability privately, through GitHub's private vulnerability
reporting: on the repository's **Security** tab choose **Report a
vulnerability**, or open
<https://github.com/quantforge-rs/quantforge/security/advisories/new>. Only
the maintainers see what you send there.

Say what you did, what happened, and on what: the QuantForge version, the
operating system and its kernel, and, for anything about a job's worker, the
`worker_isolation:` line `serve run` printed.

Do not open a public issue for:

- credential leaks
- secret management flaws
- supply-chain security concerns that are not yet patched
- vulnerabilities that could put exchange credentials or user data at risk
- a way for a strategy bundle to leave its worker's sandbox

## What a Job's Sandbox Promises

`quantforge serve run --job-python` runs Python that clients upload. What
stands between that code and the machine is written down, layer by layer,
with what is tested and what nothing stops, in the
[threat model](docs/security/remote-execution.md). In short:

### The process profile

The default: each job in a worker process of its own, as the server's user.
What it promises depends on what `serve run` prints as it starts.

**On Linux, when the line reads `worker_isolation: cpu rlimit, memory
rlimit, network seccomp, files landlock`**, on a kernel of 6.2 or later, a
bundle cannot:

- write, create, remove or truncate a file outside its scratch directory,
  or read one, but for the files of the Python environment it runs in and
  the system's libraries;
- open a socket of any kind;
- start a process, or outlive its job;
- signal another process, or change another's resource limits;
- read the server's memory or environment, or anything of its store;
- use more CPU time, memory or wall-clock time than the server allows;
- make the server keep or serve anything but checked rows and bounded text,
  whatever it sends in its worker's place.

A way around any of these is a vulnerability. Please report it.

**Wherever a guard reads `none`**, on Linux without Landlock, and on macOS
and Windows, where the process profile has no sandbox, that guard promises
nothing: a bundle that acts as the server's user there is the documented
behaviour, not a vulnerability. Run only bundles you would run by hand.

**A server started with `--server-token`**, or `QF_SERVER_TOKEN`, answers
no request without that token but `GET /healthz`, opens no session of
`/stream` whose hello does not carry it, and shows it in nothing it prints
([server-access.md](docs/server-access.md)). A way around that is a
vulnerability too. A server started without one answers whoever reaches
it, which is the documented behaviour.

**The process profile never promises** to tell one holder of the token
from another, a limit
on what a job writes to its scratch directory, protection from the other
processes of the server's user that no rule above names, or anything about
flaws in the kernel or side channels. A result is what its bundle's code
said: no profile makes it honest. The threat model lists each of these, and
what to do about it.

### The container profile

For servers that run bundles from strangers: `serve run --worker-profile
container` starts each job's worker in a container of its own, with the
worker of the process profile in it
([server-deployment.md](docs/server-deployment.md)).

**When `serve run` prints `worker_profile: container`, and a
`worker_isolation:` line with `namespace` for the network and for the
files and `cgroup` for the memory**, on Linux with Docker or Podman, a
bundle cannot, whatever its worker enforces of the list above and on
whatever kernel:

- reach a network, or a socket of the machine's;
- read or change a file of the machine's but its own scratch directory;
- see or signal a process outside its container, or leave one running once
  its job has ended;
- hold more memory than the server allows, or more than 512 processes and
  threads;
- gain a capability, or run as another user than the server's.

A way around any of these is a vulnerability. Please report it.

**The container profile never promises** a limit on what a job writes to
its scratch directory; that the server's own user is less than root's equal
where it may ask Docker for containers; or anything about a flaw in the
machine's kernel, which a container shares unless its runtime is gVisor, in
the engine or in its runtime: report those to their projects. Do not run
strangers' bundles in the process profile on a machine that holds anything
else.

### Whatever the profile

These are vulnerabilities on every system:

- a bundle the [bundle spec](docs/bundle-spec.md) refuses that a server
  accepts, or a file of a bundle written outside the scratch directory it
  belongs in;
- anything of the store, its URL or its credentials handed to a worker;
- a request that makes the server read or write a file it should not, or
  that crashes it;
- a secret printed or logged.

## Automated Security Checks

Three layers of automated scanning run on this repository:

- **CodeQL** static analysis runs on pull requests targeting `main`, on pushes to `main`, and weekly; alerts appear in the repository Security tab under Code scanning
- **gitleaks** scans the full git history for committed secrets on pull requests targeting `main`, on pushes to `main`, and weekly
- **GitHub secret scanning with push protection** runs server-side and blocks pushes containing known credential patterns

If a credential does leak, rotate it first — rewriting git history does not revoke a secret. Then report the incident privately as described above.
