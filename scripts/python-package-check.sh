#!/usr/bin/env bash
# What CI's `python` job checks of the Python package (docs/ci.md,
# docs/python-package.md): the extension crate's lints, with and without
# PostgreSQL, and its oldest Rust; then the wheel maturin builds, installed
# with its extras, NumPy and pandas, and tested on every Python named, once
# more on the oldest NumPy and the oldest pandas the extras take, once with
# the `numpy` extra alone, where there is no pandas, and once without the
# extras, where there is neither; the SQLite-only wheel; and the in-place
# install a contributor works with.
#
# The candle reader's tests read stores the `quantforge` command line wrote,
# so the script builds the binary first and tells the tests where it is.
# They write a SQLite file each, and a database of its own on the PostgreSQL
# server QUANTFORGE_TEST_POSTGRES_URL names, the variable the crate's tests
# read; without it the PostgreSQL tests skip, unless
# QUANTFORGE_TEST_POSTGRES_REQUIRED is 1, as in CI, where they fail instead.
# The parity contract (docs/golden-parity.md) is one module of the suite, and
# so runs in every run below: its PostgreSQL legs skip or fail the same way.
#
#   scripts/python-package-check.sh [--build-only] [<python>...]
#
# With --build-only it stops once everything is built, before the first run
# of the tests: CI's `cache` workflow builds so on `main`, for the `python`
# job of a pull request to restore (docs/ci.md, "The build cache").
#
# One thing runs after another, and the first that fails ends the script,
# unless QUANTFORGE_PY_CHECK_SIDE_BY_SIDE is 1, as in CI on its runner of
# sixteen CPUs: then the lints and the builds run side by side, and after
# them every run of the tests. What each prints follows whole once it has
# ended, in the order below, and one that fails stops no other.
#
# Each run of the tests is spread over worker processes, twice as many as
# this machine has CPUs, shared between the runs that go at once, and eight
# at most, or as many for each as QUANTFORGE_PY_TEST_WORKERS says: 0 runs one
# test at a time, in pytest's own process.
#
# Each <python> is an interpreter the one wheel is tested on, `python3` when
# none is named, and the first one builds. CI names the oldest Python the
# package supports and the newest. The oldest NumPy and the oldest pandas
# have a wheel for the oldest Python and for none of the newest, so they
# are tested where the first <python> is that oldest one, as in CI, and the
# script says so where it is not. The script needs `rustup toolchain install
# 1.89`, takes maturin, pytest, pytest-xdist, NumPy and pandas from PyPI as
# pyproject.toml asks for them, into virtualenvs it removes, and leaves the
# extension built in place in quantforge-py/python/, where git ignores it.
# It is written for Linux and macOS: a virtualenv's programs are looked for
# in its bin/.
set -euo pipefail

cd "$(dirname "$0")/.."

build_only=
if [[ ${1:-} == --build-only ]]; then
    build_only=1
    shift
fi
if (($# == 0)); then
    set -- python3
fi
side_by_side=${QUANTFORGE_PY_CHECK_SIDE_BY_SIDE:-}
if [[ -n $side_by_side && $side_by_side != 1 ]]; then
    echo "error: QUANTFORGE_PY_CHECK_SIDE_BY_SIDE is '$side_by_side': set it to 1 to run the builds, and then the tests, side by side, or leave it unset" >&2
    exit 2
fi

# PyO3's build script asks a Python for its configuration: the one that builds.
export PYO3_PYTHON=$1
# Each run below says itself which build it tests, and on which NumPy and
# which pandas, or on none.
unset QUANTFORGE_PY_TEST_SQLITE_ONLY QUANTFORGE_PY_TEST_OLDEST_NUMPY \
    QUANTFORGE_PY_TEST_WITHOUT_NUMPY QUANTFORGE_PY_TEST_OLDEST_PANDAS \
    QUANTFORGE_PY_TEST_WITHOUT_PANDAS

work=$(mktemp -d)
# What runs beside the script and has not been waited for: the process group
# of each, and what it is called. A script that is stopped interrupts them, as
# Ctrl-C does a pytest in the foreground, and waits for them to clean up
# before it removes their files.
started=()
names=()
finish() {
    local group
    for group in ${started[@]+"${started[@]}"}; do
        kill -INT -- "-$group" 2>/dev/null || true
    done
    wait 2>/dev/null || true
    rm -rf "$work"
}
trap finish EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# What `begin` starts beside the script: <command> in a shell of its own,
# which an interrupt ends from the moment <log>.ready is there, and which
# leaves the seconds it took in <log>.took.
beside() {
    # Not local: the trap reads it once the function has returned.
    beside_log=$1
    shift
    trap 'exit 130' INT
    SECONDS=0
    trap 'echo "$SECONDS" >"$beside_log.took"' EXIT
    : >"$beside_log.ready"
    "$@"
    # Said, so that the bash of macOS runs the trap where nothing failed too.
    exit 0
}

# Runs <command>, called <name>: here and now, or, side by side, beside the
# script, until `settle` waits for it. Under `set -m` it is a process group of
# its own there, which `finish` can interrupt whole. A stop that comes while it
# starts is held until it has said that it can be interrupted: before that, it
# can lose the one interrupt it is sent.
begin() {
    local name=$1 log=$work/log-${#started[@]} stopped=
    shift
    if [[ -z $side_by_side ]]; then
        echo "== $name"
        "$@"
        return
    fi
    trap 'stopped=130' INT
    trap 'stopped=143' TERM
    set -m
    # shellcheck disable=SC2094 # it writes files beside its log, not the log
    beside "$log" "$@" >"$log" 2>&1 </dev/null &
    started+=("$!")
    names+=("$name")
    set +m
    until [[ -e $log.ready ]] || ! kill -0 "$!" 2>/dev/null; do
        sleep 0.05 || true
    done
    trap 'exit 130' INT
    trap 'exit 143' TERM
    [[ -z $stopped ]] || exit "$stopped"
}

# Waits for everything that `begin` started beside the script, prints what
# each printed, in the order they were started, and ends the script if any
# failed, naming each that did.
settle() {
    local count=${#started[@]} at log status failed=()
    for ((at = 0; at < count; at++)); do
        log=$work/log-$at
        status=0
        wait "${started[at]}" || status=$?
        unset "started[at]"
        echo "== ${names[at]}: $(cat "$log.took" 2>/dev/null || echo '?') s"
        cat "$log"
        rm -f "$log" "$log.took" "$log.ready"
        if ((status != 0)); then
            failed+=("${names[at]} (exit status $status)")
        fi
    done
    started=()
    names=()
    if ((${#failed[@]} > 0)); then
        echo "error: ${#failed[@]} of $count failed:" >&2
        printf '  %s\n' "${failed[@]}" >&2
        exit 1
    fi
}

# Where cargo puts what it builds: CARGO_TARGET_DIR, or cargo's own
# configuration, can move it out of ./target. The lints, the oldest Rust and
# the extension have a directory of their own in it each, since two cargos
# that build into one wait for each other. CI keeps all four between its runs
# (docs/ci.md, "The build cache").
target=$(cargo metadata --format-version 1 --no-deps |
    "$PYO3_PYTHON" -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
if [[ -n ${QUANTFORGE_TEST_POSTGRES_URL:-} ]]; then
    stores="the reader on sqlite and on postgresql"
else
    stores="the reader on sqlite, and not on postgresql: QUANTFORGE_TEST_POSTGRES_URL is unset"
fi

# What pyproject.toml asks for, one requirement a line: its build backend,
# what the package's extras require (`extras-require`, each requirement
# once, though two extras ask for it), or the dependency group named.
# `extras` is the names of the extras, as `pip` takes them between brackets.
# `oldest-python` is the oldest Python the package supports, written as
# `3.11`, and `python` the version of the Python that builds, written the
# same way.
requirements() {
    "$PYO3_PYTHON" - "$1" <<'EOF'
import sys
import tomllib

with open("quantforge-py/pyproject.toml", "rb") as file:
    pyproject = tomllib.load(file)
if sys.argv[1] == "build":
    print(*pyproject["build-system"]["requires"], sep="\n")
elif sys.argv[1] == "extras":
    print(",".join(pyproject["project"]["optional-dependencies"]))
elif sys.argv[1] == "extras-require":
    required = pyproject["project"]["optional-dependencies"].values()
    print(*dict.fromkeys(one for extra in required for one in extra), sep="\n")
elif sys.argv[1] == "oldest-python":
    print(pyproject["project"]["requires-python"].removeprefix(">="))
elif sys.argv[1] == "python":
    print("%d.%d" % sys.version_info[:2])
else:
    print(*pyproject["dependency-groups"][sys.argv[1]], sep="\n")
EOF
}

# Read by plain assignments, which take the exit status of their command
# substitution: a pyproject.toml that cannot be read stops the script here.
build_requirements=$(requirements build)
extras=$(requirements extras)
extras_requirements=$(requirements extras-require)
test_requirements=$(requirements test)
oldest_numpy=$(requirements oldest-numpy)
oldest_pandas=$(requirements oldest-pandas)
oldest_python=$(requirements oldest-python)
first_python=$(requirements python)

# A virtualenv of <python> at <directory>, with <requirements> installed, one
# a line, and every <wheel> after them.
virtualenv() {
    local python=$1 directory=$2 requirements=$3
    shift 3
    "$python" -m venv "$directory"
    printf '%s\n' "$requirements" >"$directory/requirements.txt"
    # NumPy and pandas come as wheels or not at all: neither is ever
    # compiled here.
    "$directory/bin/python" -m pip install --quiet --disable-pip-version-check \
        --only-binary numpy,pandas --requirement "$directory/requirements.txt" ${1+"$@"}
}

lints() {
    cargo clippy -p quantforge-py --all-targets --target-dir "$target/lints" -- -D warnings
    cargo clippy -p quantforge-py --all-targets --target-dir "$target/lints" \
        --no-default-features -- -D warnings
}

oldest_rust() {
    cargo +1.89 check --locked -p quantforge-py --target-dir "$target/msrv"
}

# The command line itself, which writes the stores the reader's tests read.
binary() {
    cargo build --locked
}
export QUANTFORGE_PY_TEST_CLI=$target/debug/quantforge

# The two wheels, each into a directory of its own.
wheels() {
    virtualenv "$1" "$work/build" "$build_requirements"
    (
        cd quantforge-py
        "$work/build/bin/maturin" build --interpreter "$work/build/bin/python" \
            --target-dir "$target/extension" --out "$work/wheel"
        "$work/build/bin/maturin" build --interpreter "$work/build/bin/python" \
            --target-dir "$target/extension" --out "$work/wheel-sqlite" --no-default-features
    )
}

begin "the lints" lints
begin "the check with rust 1.89" oldest_rust
begin "the quantforge binary" binary
begin "the wheels" wheels "$1"
# The virtualenv of the in-place install: what it builds with, what the tests
# need, and what the extras require, by the same pip as everywhere else here,
# so that NumPy and pandas are wheels in this virtualenv too.
if [[ -z $build_only ]]; then
    begin "the virtualenv of the in-place install" virtualenv "$1" "$work/develop" \
        "$build_requirements"$'\n'"$test_requirements"$'\n'"$extras_requirements"
fi
settle
# The in-place install below builds nothing that these have not.
if [[ -n $build_only ]]; then
    echo "python package: the lints and the builds passed on $1, and no test was run"
    exit 0
fi

# The in-place install, as docs/python-package.md gives it. maturin installs
# into the virtualenv that is active, and what the extras require with it. It
# writes the extension into quantforge-py/python/, so it comes before every
# run of the tests: nothing in the checkout is built or written over while
# they read it, and only its own run imports the package from there.
(
    cd quantforge-py
    export VIRTUAL_ENV=$work/develop PATH=$work/develop/bin:$PATH
    maturin develop --extras "$extras" --target-dir "$target/extension"
    python -c 'import quantforge_py'
)

# How many runs of the tests go at once: each Python named, the oldest NumPy
# and pandas where they are tested, and the four that are on the first Python
# alone.
at_once=1
if [[ -n $side_by_side ]]; then
    at_once=$(($# + 4))
    if [[ $first_python == "$oldest_python" ]]; then
        at_once=$((at_once + 1))
    fi
fi
# Most tests wait for a process they started, so there are more workers than
# CPUs, but a run has no more than eight: on macOS each commit to SQLite waits
# for the disk, and with 24 a test took longer than its minute. Runs that go at
# once share them. `worksteal` hands a worker that is done what another has not
# begun.
workers=${QUANTFORGE_PY_TEST_WORKERS:-$("$PYO3_PYTHON" -c 'import os, sys; print(max(1, min(8, 2 * (os.cpu_count() or 1) // int(sys.argv[1]))))' "$at_once")}
parallel=(-n "$workers" --dist worksteal)

# Installs the wheel in <directory> into a fresh virtualenv of <python> at
# <environment>, with its extras, and runs the tests against it, with the
# newest NumPy and the newest pandas pip finds for that Python. What is
# particular to a run is named, and the tests are told: `sqlite-only` is the
# build without PostgreSQL, `oldest-extras` installs the oldest NumPy and the
# oldest pandas the extras take, which pyproject.toml pins, in place of the
# newest, `without-pandas` installs the wheel with its `numpy` extra alone, as
# `pip install "quantforge-py[numpy]"` does, so that there is NumPy and no
# pandas, and `without-extras` installs the wheel without its extras, as `pip
# install quantforge-py` does, so that there is neither.
tested() {
    local environment=$1 python=$2 directory=$3 particular=${4:-}
    local requirements=$test_requirements wheel
    # The one wheel of the directory.
    for wheel in "$directory"/*.whl; do :; done
    case $particular in
    oldest-extras)
        requirements+=$'\n'$oldest_numpy$'\n'$oldest_pandas
        ;;
    esac
    case $particular in
    without-extras)
        virtualenv "$python" "$environment" "$requirements" "$wheel"
        ;;
    without-pandas)
        virtualenv "$python" "$environment" "$requirements" "${wheel}[numpy]"
        ;;
    *)
        virtualenv "$python" "$environment" "$requirements" "${wheel}[${extras}]"
        ;;
    esac
    (
        cd quantforge-py
        case $particular in
        sqlite-only)
            QUANTFORGE_PY_TEST_SQLITE_ONLY=1 "$environment/bin/python" -m pytest "${parallel[@]}"
            ;;
        oldest-extras)
            QUANTFORGE_PY_TEST_OLDEST_NUMPY=1 QUANTFORGE_PY_TEST_OLDEST_PANDAS=1 \
                "$environment/bin/python" -m pytest "${parallel[@]}"
            ;;
        without-pandas)
            QUANTFORGE_PY_TEST_WITHOUT_PANDAS=1 "$environment/bin/python" -m pytest "${parallel[@]}"
            ;;
        without-extras)
            QUANTFORGE_PY_TEST_WITHOUT_NUMPY=1 QUANTFORGE_PY_TEST_WITHOUT_PANDAS=1 \
                "$environment/bin/python" -m pytest "${parallel[@]}"
            ;;
        *)
            "$environment/bin/python" -m pytest "${parallel[@]}"
            ;;
        esac
    )
}

# Runs the tests of `tested`, each time in a virtualenv of its own.
runs=0
suite() {
    runs=$((runs + 1))
    begin "the tests on $1, ${3:-the wheel with its extras}" tested "$work/test-$runs" "$@"
}

# And in the virtualenv of the in-place install.
tested_in_place() {
    (
        cd quantforge-py
        export VIRTUAL_ENV=$work/develop PATH=$work/develop/bin:$PATH
        python -m pytest "${parallel[@]}"
    )
}

# The one wheel, on every Python named: nothing is rebuilt between them.
for python in "$@"; do
    suite "$python" "$work/wheel"
done
# And on the oldest NumPy and the oldest pandas, where the Python is the one
# they have a wheel for.
if [[ $first_python == "$oldest_python" ]]; then
    suite "$1" "$work/wheel" oldest-extras
    oldest="and on the oldest numpy and pandas"
else
    oldest="the oldest numpy and pandas not tested: $1 is python $first_python, not $oldest_python"
fi
# And with its `numpy` extra alone, where there is NumPy and no pandas; and
# without its extras: the package alone, where there is neither.
suite "$1" "$work/wheel" without-pandas
suite "$1" "$work/wheel" without-extras
suite "$1" "$work/wheel-sqlite" sqlite-only
begin "the tests on $1, the in-place install" tested_in_place
settle

echo "python package: the wheel on $# interpreters ($oldest), the wheel without pandas, the wheel without its extras, the sqlite-only wheel and the in-place install passed, $stores"
