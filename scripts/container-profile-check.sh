#!/usr/bin/env bash
# What CI's `container` job checks (docs/ci.md, docs/worker-isolation.md): the
# job workers' tests and the hostile bundles once more, with every worker in a
# container of its own, as `serve run --worker-profile container` starts one.
#
# It builds the `quantforge` binary and the Python package's wheel, and from
# the two the worker image of deploy/Containerfile, for the Python named: the
# image a deployment builds, with this build in it. Then it runs
# tests/workers/, the crate's tests of its workers, and
# quantforge-py/tests/test_hostile_bundles.py, the bundles that mean harm
# through a real `serve run`, each told to start its workers in that image,
# and ends by looking for a worker's container that outlived them all.
#
#   scripts/container-profile-check.sh [--build-only] [<python>]
#
# With --build-only it stops once the binary, the tests and the wheel are
# built, before any image or test: CI's `cache` workflow builds so on `main`,
# for the `container` job of a pull request to restore (docs/ci.md, "The
# build cache").
#
# <python> is the interpreter that builds the wheel and runs the bundles'
# tests, `python3` when none is named, and the image holds the same version
# of it: a bundle names its Python.
#
# The containers are started by `docker`, or by the engine
# QUANTFORGE_TEST_WORKER_ENGINE names, such as `podman`, on its own runtime,
# or on the one QUANTFORGE_TEST_WORKER_RUNTIME names, such as `runsc`. The
# engine builds the image too, and pulls its base from Docker Hub.
# QUANTFORGE_TEST_SANDBOX_REQUIRED=1, as CI sets it, fails a test of a guard
# that a worker does not enforce on itself in its container, where it would
# otherwise skip. Where QUANTFORGE_TEST_POSTGRES_URL names a server, the
# tests that have a PostgreSQL leg run it too.
#
# The script needs an engine, takes maturin, pytest, pytest-xdist, NumPy and
# pandas from PyPI as pyproject.toml asks for them, into virtualenvs it
# removes, runs the crate's tests with cargo-nextest where it is installed
# and with `cargo test` where it is not, and removes the image it built. It
# is written for Linux: a worker's container is a Linux one.
set -euo pipefail

cd "$(dirname "$0")/.."

build_only=
if [[ ${1:-} == --build-only ]]; then
    build_only=1
    shift
fi
python=${1:-python3}
engine=${QUANTFORGE_TEST_WORKER_ENGINE:-docker}

work=$(mktemp -d)
image=
finish() {
    if [[ -n $image ]]; then
        "$engine" image rm --force "$image" >/dev/null 2>&1 || true
    fi
    rm -rf "$work"
}
trap finish EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# Where cargo puts what it builds: CARGO_TARGET_DIR, or cargo's own
# configuration, can move it out of ./target. The extension has a directory
# of its own in it, as in scripts/python-package-check.sh.
target=$(cargo metadata --format-version 1 --no-deps |
    "$python" -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')

# What pyproject.toml asks for, one requirement a line: its build backend, or
# the dependency group named; `extras` is the names of the extras, as `pip`
# takes them between brackets, and `python` the version of the Python that
# builds, written as `3.11`.
requirements() {
    "$python" - "$1" <<'EOF'
import sys
import tomllib

with open("quantforge-py/pyproject.toml", "rb") as file:
    pyproject = tomllib.load(file)
if sys.argv[1] == "build":
    print(*pyproject["build-system"]["requires"], sep="\n")
elif sys.argv[1] == "extras":
    print(",".join(pyproject["project"]["optional-dependencies"]))
elif sys.argv[1] == "python":
    print("%d.%d" % sys.version_info[:2])
else:
    print(*pyproject["dependency-groups"][sys.argv[1]], sep="\n")
EOF
}

# Read by plain assignments, which take the exit status of their command
# substitution: a pyproject.toml that cannot be read stops the script here.
build_requirements=$(requirements build)
test_requirements=$(requirements test)
extras=$(requirements extras)
version=$(requirements python)

# A virtualenv of the Python named at <directory>, with <requirements>
# installed, one a line, and every <wheel> after them. NumPy and pandas come
# as wheels or not at all.
virtualenv() {
    local directory=$1 requirements=$2
    shift 2
    "$python" -m venv "$directory"
    printf '%s\n' "$requirements" >"$directory/requirements.txt"
    "$directory/bin/python" -m pip install --quiet --disable-pip-version-check \
        --only-binary numpy,pandas --requirement "$directory/requirements.txt" ${1+"$@"}
}

echo "== the quantforge binary and the workers' tests"
cargo build --locked
cargo test --locked --test workers --no-run

echo "== the wheel"
virtualenv "$work/build" "$build_requirements"
mkdir "$work/context"
(
    cd quantforge-py
    "$work/build/bin/maturin" build --interpreter "$work/build/bin/python" \
        --target-dir "$target/extension" --out "$work/context"
)
if [[ -n $build_only ]]; then
    echo "container profile: the binary, the workers' tests and the wheel were built, and no test was run"
    exit 0
fi

# The image a deployment builds (deploy/Containerfile), from this build's
# binary and wheel and nothing else, under a name of this run's own.
echo "== the worker image, with python $version"
cp "$target/debug/quantforge" "$work/context/"
image=quantforge-test-worker:$(basename "$work" | tr '[:upper:]' '[:lower:]' | tr -cd 'a-z0-9')
"$engine" build --quiet --file deploy/Containerfile --target worker \
    --build-arg "PYTHON_VERSION=$version" --tag "$image" "$work/context"

export QUANTFORGE_TEST_WORKER_PROFILE=container
export QUANTFORGE_TEST_WORKER_IMAGE=$image
export QUANTFORGE_TEST_WORKER_ENGINE=$engine

echo "== the crate's tests of its workers, each worker in a container"
if cargo nextest --version >/dev/null 2>&1; then
    cargo nextest run --profile ci --locked --test workers
else
    cargo test --locked --test workers
fi

echo "== the hostile bundles, each worker in a container"
virtualenv "$work/test" "$test_requirements" "$(ls "$work"/context/*.whl)[$extras]"
(
    cd quantforge-py
    QUANTFORGE_PY_TEST_CLI=$target/debug/quantforge \
        "$work/test/bin/python" -m pytest tests/test_hostile_bundles.py
)

# Every pool has stopped and every server with it: a container still there
# outlived its worker. The engine removes one as it stops, which takes it a
# moment. Only a container of this run's own image is looked for: a server
# on the same engine names its workers' containers alike.
echo "== nothing left behind"
ours=(--filter name=quantforge-worker- --filter "ancestor=$image")
for _ in $(seq 1 100); do
    left=$("$engine" ps --all --quiet "${ours[@]}")
    [[ -z $left ]] && break
    sleep 0.1
done
if [[ -n $left ]]; then
    echo "error: these containers outlived their workers:" >&2
    "$engine" ps --all "${ours[@]}" >&2
    exit 1
fi

echo "container profile: the workers' tests and the hostile bundles passed with every worker in a container of $image, started by $engine${QUANTFORGE_TEST_WORKER_RUNTIME:+ on ${QUANTFORGE_TEST_WORKER_RUNTIME}}"
