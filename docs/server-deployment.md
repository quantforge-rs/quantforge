# Deploying a server that runs other people's bundles

`quantforge serve run --job-python <path>` runs Python that its clients
upload. The default, the **process profile**, runs each job in a worker
process of the server's own user, held by what that worker puts on itself:
enough for bundles you would run by hand, on Linux, and no boundary on
macOS or Windows ([worker-isolation.md](worker-isolation.md)). This page is
for the other case, a server whose bundles come from people you do not
know: the **container profile**, which starts every worker in a container
of its own. It says what the profile needs, how to build the images from a
checkout, how to start a server on Docker, on Podman and on gVisor, and
gives a Compose file for the whole. What a container holds a job to, and
what it does not, is the [threat model](security/remote-execution.md#layer-3-the-container-profile)'s.

## What it is

```bash
quantforge serve run --worker-profile container \
    --worker-image quantforge-worker:local --job-python /opt/venv/bin/python
```

```text
job_limits: cpu 600 s, memory 4096 MiB, wall clock 1800 s
worker_profile: container, docker, image quantforge-worker:local
worker_isolation: cpu rlimit, memory cgroup+rlimit, network namespace+seccomp, files namespace+landlock
job_runtime: python 3.12, engine 0.3.0, numpy 2.3.5, pandas 2.3.3
```

The server asks a container engine for one container for each worker, as it
starts one process for each in the default profile: as many as
`--job-concurrency`, each started ahead of its job, killed once its job has
ended, and never used twice. A container has:

- **no network**: a loopback of its own and nothing else;
- **a read-only root**, the image's, and one directory of the machine's,
  the worker's scratch directory, at `/scratch`;
- **the job's limits from outside**: `--job-memory-mib` as the container's
  memory, with no swap, and `--job-cpu-secs` as a limit on the CPU time of
  every process in it;
- **no capability**, no way to gain one, and 512 processes and threads at
  most;
- **the server's user**, by its number, whatever the image names;
- **an init as its first process**, which the engine puts there, so that a
  signal stops the worker as it stops any process.

In it runs the same worker as in the default profile, which puts the same
limits and sandbox on itself. `worker_isolation:` names both layers, the
container's first; `process` stays the default, and a server without
`--worker-profile` starts no container and needs no engine.

## What it needs

- **Linux**, for what this page says of it: CI runs the profile on Linux
  with Docker, and nothing else is tested.
- **A container engine** whose command line takes `docker run`'s
  arguments: Docker, or Podman. The server runs it as a program,
  `docker` unless `--worker-engine` names another, so the server's user has
  to be allowed to ask it for containers.
- **A worker image** that holds this build of QuantForge
  ([the images](#the-images)). The engine is never asked to pull it:
  `serve run` stops before it listens where the engine does not hold the
  image, or where the worker in it is of another build.
- **A directory for the scratch directories** that the engine can mount
  from: the system's temporary directory, or the one `TMPDIR` names for the
  server. Its path must hold no `:`. Give it a filesystem of its own, with
  a size: a job can fill it ([what nothing stops](security/remote-execution.md#what-nothing-stops)).

## The images

Two, both made from one build by `deploy/Containerfile`: `worker`, which
every job's worker runs in, and `server`, for a server that itself runs in a
container ([the Compose file](#a-compose-file)). They are what a checkout
builds, not the release's images, which come with the release.

```bash
cargo build --release --locked
maturin build --release --manifest-path quantforge-py/Cargo.toml --out dist
mkdir -p deploy/context
cp target/release/quantforge dist/quantforge_py-*.whl deploy/context/
docker build --file deploy/Containerfile --target worker \
    --tag quantforge-worker:local deploy/context
docker build --file deploy/Containerfile --target server \
    --tag quantforge-server:local deploy/context
```

The build context is that one directory, which holds the binary and the
wheel and nothing else. The images are Debian 13's, so the binary is built
on a system whose C library is no newer than that one's, glibc 2.41, or in a
container of it. `--build-arg PYTHON_VERSION=3.13` gives the worker another
Python than 3.12: a bundle names the Python it was written for, and a
server admits only the one its workers have.

**What a worker image must hold**, whoever builds it:

- `quantforge` of the server's build, on the image's `PATH`: the worker of
  a server started without `--job-python`;
- a Python environment with `quantforge-py` of the same build and the
  packages bundles may import, NumPy and pandas, each at one version
  ([python-worker.md](python-worker.md#the-environment)): `--job-python`
  names its interpreter by its path in the image;
- nothing that is written at run time, and nothing a job should not read:
  the root is read-only, and every file of the image is the job's to read
  where the worker's own Landlock does not hold.

## Docker

The server's user asks the daemon for containers, so it is in the `docker`
group, or the server's unit is: **whoever may ask Docker's daemon for a
container can have the machine's root**, so that user is as good as root
there. Give the server a user that is in no other use. No worker is handed
the daemon's socket, or a way to it.

```bash
docker image inspect quantforge-worker:local --format '{{.Id}}'
TMPDIR=/var/lib/quantforge/scratch QF_SERVER_TOKEN=... \
    quantforge serve run --listen 127.0.0.1:9600 \
    --worker-profile container --worker-image quantforge-worker:local \
    --job-python /opt/venv/bin/python
```

Name the image by its digest in production, `quantforge-worker@sha256:...`:
a tag can be moved. While the server runs, `docker ps --filter
name=quantforge-worker-` lists a container for each worker.

The profile is not written for Docker run rootless, and was not tried on
it: there the user the server names to the engine is another user of the
machine's in every container, which the scratch directory the server made
does not let in. For a server whose engine is not root's, use rootless
Podman.

## Podman

`--worker-engine podman`. Podman takes the same arguments, has no daemon,
and keeps its images apart from Docker's: build the worker image with
`podman build`, or load it.

```bash
podman build --file deploy/Containerfile --target worker \
    --tag quantforge-worker:local deploy/context
quantforge serve run --worker-profile container --worker-engine podman \
    --worker-image localhost/quantforge-worker:local \
    --job-python /opt/venv/bin/python
```

Podman gives a container with a read-only root a `/tmp`, a `/run` and a
`/var/tmp` in memory, which count toward its memory limit and go with it.
The init of its containers is `catatonit`, which most packages of Podman
bring: without it no worker starts, and `serve run` says so in Podman's
words.

**Rootless**, as a user that is not root, the containers are that user's
own, and so is the worst a way out of one reaches. The server names its
user to the engine for every worker, which rootless Podman maps to that
same user only where it is told to keep it: start the server with
`PODMAN_USERNS=keep-id` in its environment, which the engine's client is
handed. Limits on memory and on the number of processes need control groups
that the user may write, which a login session under systemd gives. This
setup is not among what was run for this page ([what is tested](#what-is-tested)):
read `worker_isolation:` and try a job before trusting it.

## gVisor

With the engine's own runtime, a job in a container still makes its system
calls to the machine's kernel. [gVisor](https://gvisor.dev/) puts a kernel
of its own, in user space, between the two, and is the hardened option:
install `runsc`, register it with the engine (`runsc install` writes it
into Docker's `daemon.json`), and name it.

```bash
quantforge serve run --worker-profile container --worker-runtime runsc \
    --worker-image quantforge-worker:local --job-python /opt/venv/bin/python
```

```text
worker_profile: container, docker, runtime runsc, image quantforge-worker:local
worker_isolation: cpu rlimit, memory cgroup+rlimit, network namespace+seccomp, files namespace
```

gVisor's kernel has no Landlock, so `files` names the container alone:
there the files of the image are a job's to read, and nothing of the
machine's. A worker takes a moment longer to start, and a job runs
somewhat slower.

## A Compose file

`deploy/compose.yaml` is a server that runs in a container itself, with a
volume for its store, and starts its workers' containers through the
engine's socket. The workers are no services of the file: the server
starts and removes them.

<!-- begin: compose -->
```yaml
# A QuantForge server that runs every backtest job in a container of its
# own (docs/server-deployment.md): the server, a volume for its store, and
# the workers' containers, which the server starts itself through the
# engine's socket and which this file therefore does not list.
#
#   export QF_SERVER_TOKEN=...                # the token its clients send
#   export DOCKER_GID=$(stat -c %g /var/run/docker.sock)
#   sudo install -d -o 10001 -g 10001 -m 0700 /var/lib/quantforge/scratch
#   docker compose --file deploy/compose.yaml up --detach
#
# The two images are built from a checkout by deploy/Containerfile.
name: quantforge

services:
  server:
    image: ${QUANTFORGE_SERVER_IMAGE:-quantforge-server:local}
    restart: unless-stopped
    command:
      - serve
      - run
      # Every address of the container, which the port below gives to this
      # machine alone.
      - --listen=0.0.0.0:9600
      - --worker-profile=container
      - --worker-image=${QUANTFORGE_WORKER_IMAGE:-quantforge-worker:local}
      # The interpreter in the worker image, never one of the server's.
      - --job-python=/opt/venv/bin/python
      # On gVisor, where the engine has it (docs/server-deployment.md):
      # - --worker-runtime=runsc
    environment:
      # The token, and the store: never a flag, which a process list shows.
      QF_SERVER_TOKEN: ${QF_SERVER_TOKEN:?set QF_SERVER_TOKEN to the token the server's clients send}
      QF_DB: /var/lib/quantforge/store/market.sqlite
      # Where the server makes each worker's scratch directory, which the
      # engine then mounts into that worker's container.
      TMPDIR: /var/lib/quantforge/scratch
    volumes:
      # The store: candles, bundles, jobs, results, logs and provenance.
      - store:/var/lib/quantforge/store
      # The scratch directories, at the same path here and on the machine:
      # the engine mounts a worker's directory by the path the server names,
      # and reads that path on the machine, not in this container.
      - /var/lib/quantforge/scratch:/var/lib/quantforge/scratch
      # The engine, which starts the workers. Whoever holds this socket is
      # as good as root on the machine: the server does, and no worker.
      - /var/run/docker.sock:/var/run/docker.sock
    # The group that may use the socket, which differs from machine to
    # machine. The server's user and its own group stay the image's, 10001,
    # and every worker runs as them.
    group_add:
      - ${DOCKER_GID:?set DOCKER_GID to the group of /var/run/docker.sock, as `stat -c %g` prints it}
    ports:
      # This machine alone: put a proxy that ends TLS in front of it.
      - "127.0.0.1:9600:9600"
    # The server writes its store and the scratch directories, and nothing
    # else.
    read_only: true
    cap_drop:
      - ALL
    security_opt:
      - no-new-privileges

volumes:
  store:
```
<!-- end: compose -->

Three things in it are the machine's, and are set before it starts:

- **`QF_SERVER_TOKEN`**, the token the server's clients send
  ([server-access.md](server-access.md)). The file refuses to start without
  one: a server that runs strangers' code answers no stranger.
- **`DOCKER_GID`**, the group of the engine's socket there. Every `docker
  compose` command reads both variables, `stop` and `down` too.
- **`/var/lib/quantforge/scratch`**, a directory of the machine's that the
  server's user, `10001` in the image, owns alone. It is mounted at the same
  path in the server's container, since the engine reads the path the
  server names on the machine, not in the container. Put it on a filesystem
  of its own, with a size.

```bash
export QF_SERVER_TOKEN=...
export DOCKER_GID=$(stat -c %g /var/run/docker.sock)
sudo install -d -o 10001 -g 10001 -m 0700 /var/lib/quantforge/scratch
docker compose --file deploy/compose.yaml up --detach
docker compose --file deploy/compose.yaml logs server
```

The store is the SQLite file in the `store` volume. It starts empty: a
server serves the candles its store holds, so give it markets to take in
with `--ingest` ([what a server takes in](configuration.md#what-a-server-takes-in)),
or point the server at a PostgreSQL store with `QF_STORAGE` and
`QF_POSTGRES_URL` in the place of `QF_DB`
([storage backends](configuration.md#storage-backends)). The port is this
machine's alone: put a proxy that ends TLS in front of it before another
machine reaches it.

`docker compose stop` sends the server `SIGTERM`, and `SIGKILL` ten seconds
later to one that has not ended. On the first the server finishes the
requests in progress, stops the jobs that run, which fail for their clients
to submit again, and removes every worker's container before it ends. It
waits for a request in progress as long as the request takes, so one that
takes more than the ten seconds has the server killed first: its workers'
containers then end by themselves, each once its input has closed, and the
jobs that ran are failed as the server next starts. `docker compose --file
deploy/compose.yaml stop --timeout 60` gives it a minute.

## What is tested

| Setup | The workers' tests, `tests/workers/` | The hostile bundles | How |
| --- | --- | --- | --- |
| Docker, its own runtime | every pull request | every pull request | CI's `container` job ([ci.md](ci.md#the-workers-sandbox)) |
| Podman, as root | by hand, for QUA-343 | by hand, for QUA-343 | `QUANTFORGE_TEST_WORKER_ENGINE=podman` |
| Docker, gVisor | by hand, for QUA-343 | by hand, for QUA-343 | `QUANTFORGE_TEST_WORKER_RUNTIME=runsc` |
| Podman, rootless | not run | not run | |
| The Compose file | by hand, for QUA-343: a remote backtest through it, and a stop that left no container | | `docker compose` 2.26 |

The runs by hand were made on Linux 6.12, arm64, with Docker 26.1, Podman
5.4 and gVisor's release of 2026-12-31, on 2026-12-31.
`scripts/container-profile-check.sh` runs both suites on the engine and the
runtime those variables name. A test of the crate holds the Compose file on
this page to `deploy/compose.yaml`, and each `serve run` on this page to
the command line.

## Before a stranger's bundle runs

1. `worker_profile: container`, and a `worker_isolation:` line with
   `namespace` for the network and for the files, and no `none` in it.
2. The image by its digest, built from the server's own build, holding
   nothing a job should not read.
3. A user for the server that is in no other use, and for a server that is
   not to be root's equal, rootless Podman.
4. gVisor, where a job is not to make its system calls to the machine's
   kernel.
5. A token in `QF_SERVER_TOKEN`, TLS in front of the listener, and a store
   whose credentials the server alone holds
   ([running a server](security/remote-execution.md#running-a-server)).
6. The scratch directories on a filesystem of their own, with a size.
