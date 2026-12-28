"""`docs/python-package.md` and the manifests, held to the package: the
page's tables and its tree are the package's own, and the workspace is wired
as the page says. Each table and the tree sit between `<!-- begin: name -->`
and `<!-- end: name -->` markers."""

import ast
import os
import re
import subprocess
import sys
import tomllib

import pytest

import quantforge_py
import stores
from quantforge_py import _native

PAGE = "docs/python-package.md"
CI_PAGE = "docs/ci.md"
GOLDENS_PAGE = "docs/golden-parity.md"
PARITY = "quantforge-py/tests/test_parity.py"


def documented_files(page) -> dict[str, str]:
    """The page's tree of `quantforge-py/`: each file's path to its note."""
    lines = page(PAGE).section("layout")
    assert (lines[0], lines[1], lines[-1]) == ("```text", "quantforge-py/", "```")
    files, parents = {}, []
    for line in lines[2:-1]:
        name_at = re.search(r"[^│├└─ ]", line).start()
        depth = name_at // 4
        assert depth * 4 == name_at and 1 <= depth <= len(parents) + 1, line
        del parents[depth - 1 :]
        name, _, note = line[name_at:].partition(" ")
        path = "".join(f"{parent}/" for parent in parents) + name
        if name.endswith("/"):
            parents.append(name.removesuffix("/"))
        else:
            assert note.strip(), f"{PAGE}: {path} has no note"
            assert path not in files, f"{PAGE} lists {path} twice"
            files[path] = note.strip()
    return files


def files_of_the_package(repository) -> set[str]:
    """What git holds of `quantforge-py/`, with what it would take: the
    extension `maturin develop` builds in place, a virtualenv and the caches
    are ignored, and so left out."""
    listed = subprocess.run(
        ["git", "ls-files", "--cached", "--others", "--exclude-standard", "--", "quantforge-py"],
        cwd=repository,
        check=True,
        capture_output=True,
        text=True,
    )
    return {path.removeprefix("quantforge-py/") for path in listed.stdout.splitlines()}


def test_the_page_names_the_package_as_the_manifests_do(page, package_dir, pyproject, crate):
    names = {what: name.strip("`") for what, name in page(PAGE).rows("names")}
    assert names == {
        "The distribution, as `pip` installs it": pyproject["project"]["name"],
        "The package, as Python imports it": quantforge_py.__name__,
        "The compiled extension module, which is private": _native.__name__,
        "The Cargo package that builds it": crate["package"]["name"],
    }
    built = pyproject["tool"]["maturin"]
    assert built["module-name"] == _native.__name__
    package = package_dir / built["python-source"] / quantforge_py.__name__
    assert (package / "__init__.py").is_file()


def test_the_page_lists_the_names_the_package_publishes(page):
    listed = [name.strip("`") for name, _ in page(PAGE).rows("public names")]
    assert listed == quantforge_py.__all__


def test_the_page_states_the_oldest_python_the_distribution_requires(page, pyproject):
    stated = [line.strip() for line in page(PAGE).section("oldest python") if line.strip()]
    assert [f">={oldest}" for oldest in stated] == [pyproject["project"]["requires-python"]]


def test_the_page_maps_every_file_of_the_package(page, repository):
    assert set(documented_files(page)) == files_of_the_package(repository)


def test_the_page_states_the_extras_the_distribution_offers(page, quoted, pyproject):
    project = pyproject["project"]
    # The package requires nothing, and NumPy and pandas are its extras.
    assert "dependencies" not in project
    rows = [
        [quoted(extra), [quoted(one) for one in requires.split(", ")], quoted(installed)]
        for extra, requires, installed in page(PAGE).rows("extras")
    ]
    assert rows == [
        [extra, required, f'pip install "{project["name"]}[{extra}]"']
        for extra, required in project["optional-dependencies"].items()
    ]
    assert rows == [
        ["numpy", ["numpy>=2.0,<3"], 'pip install "quantforge-py[numpy]"'],
        # A frame is made of a batch's arrays: the NumPy they need, and pandas.
        ["pandas", ["numpy>=2.0,<3", "pandas>=2.2.2,<4"], 'pip install "quantforge-py[pandas]"'],
    ]


def test_ci_names_the_oldest_python_first_where_the_oldest_extras_are_tested(repository, pyproject):
    # The check script tests the oldest NumPy and the oldest pandas on the
    # first Python it is given, if that is the oldest the package supports:
    # each has a wheel for it, and none for the newest Python. CI is where
    # that has to hold.
    workflow = (repository / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
    (named,) = re.findall(r"^\s+run: \./scripts/python-package-check\.sh (.+)$", workflow, re.M)
    interpreters = named.split()
    oldest = pyproject["project"]["requires-python"].removeprefix(">=")
    assert interpreters[0] == f"python{oldest}"
    assert len(interpreters) >= 2, "the oldest Python and the newest"
    script = (repository / "scripts" / "python-package-check.sh").read_text(encoding="utf-8")
    assert 'if [[ $first_python == "$oldest_python" ]]; then' in script
    assert 'suite "$1" "$work/wheel" oldest-extras' in script
    # That run installs both pins, and tells the tests of both.
    assert "requirements+=$'\\n'$oldest_numpy$'\\n'$oldest_pandas" in script
    assert (
        "QUANTFORGE_PY_TEST_OLDEST_NUMPY=1 QUANTFORGE_PY_TEST_OLDEST_PANDAS=1 \\\n"
        '                "$environment/bin/python" -m pytest "${parallel[@]}"'
    ) in script
    assert sorted(pyproject["dependency-groups"]) == ["oldest-numpy", "oldest-pandas", "test"]


def test_every_run_of_the_suite_ends_with_its_slowest_tests(page, pyproject):
    # In the manifest, so that each run of either check script has it.
    option = "--durations=25"
    assert option in pyproject["tool"]["pytest"]["ini_options"]["addopts"]
    assert f"(`{option}` in `quantforge-py/pyproject.toml`)" in page(CI_PAGE).text


def test_the_check_script_tests_the_package_without_its_extras(repository, pyproject):
    # One run installs the wheel alone, and is told that it has no NumPy and
    # no pandas. Every other run installs it with the extras pyproject.toml
    # names, as the in-place install does.
    script = (repository / "scripts" / "python-package-check.sh").read_text(encoding="utf-8")
    assert 'suite "$1" "$work/wheel" without-extras' in script
    assert (
        "QUANTFORGE_PY_TEST_WITHOUT_NUMPY=1 QUANTFORGE_PY_TEST_WITHOUT_PANDAS=1 \\\n"
        '                "$environment/bin/python" -m pytest "${parallel[@]}"'
    ) in script
    assert 'virtualenv "$python" "$environment" "$requirements" "${wheel}[${extras}]"' in script
    assert 'maturin develop --extras "$extras"' in script
    assert list(pyproject["project"]["optional-dependencies"]) == ["numpy", "pandas"]
    # Neither is ever compiled where the tests run: each comes as a wheel.
    assert "--only-binary numpy,pandas" in script


def test_the_check_script_tests_the_package_with_numpy_and_without_pandas(repository, pyproject):
    # One run installs the wheel with its `numpy` extra alone, as whoever
    # asked for the arrays and not for the frames has it, and is told that it
    # has no pandas: the tests of the frames are skipped there, and the rest
    # hold the package to working with NumPy and without pandas.
    script = (repository / "scripts" / "python-package-check.sh").read_text(encoding="utf-8")
    assert 'suite "$1" "$work/wheel" without-pandas' in script
    assert 'virtualenv "$python" "$environment" "$requirements" "${wheel}[numpy]"' in script
    assert (
        "        without-pandas)\n"
        '            QUANTFORGE_PY_TEST_WITHOUT_PANDAS=1 "$environment/bin/python" -m pytest '
        '"${parallel[@]}"\n'
    ) in script
    # The extra it names is the one that brings NumPy alone.
    assert pyproject["project"]["optional-dependencies"]["numpy"] == ["numpy>=2.0,<3"]
    # Seven runs of the tests in all, for two Pythons: each Python with both
    # extras, the oldest of both, NumPy alone, neither, the SQLite-only
    # wheel, and the in-place install.
    assert script.count("\nsuite ") + script.count("\n    suite ") == 5
    assert script.count('    python -m pytest "${parallel[@]}"\n') == 1
    # As many as share the workers where they go at once.
    assert "\n    at_once=$(($# + 4))\n" in script
    assert "        at_once=$((at_once + 1))\n" in script


@pytest.mark.parametrize("name", ["python-package-check.sh", "python-wheel-check.sh"])
def test_the_check_scripts_spread_every_run_of_the_tests_over_worker_processes(
    repository, pyproject, name
):
    script = (repository / "scripts" / name).read_text(encoding="utf-8")
    # Twice as many as the machine has CPUs and eight at most, or as many as
    # the variable says.
    ((count, given),) = re.findall(
        r'^workers=\$\{QUANTFORGE_PY_TEST_WORKERS:-\$\("\$\w+" -c \'(.+)\'( "\$at_once")?\)\}$',
        script,
        re.M,
    )

    def workers(*at_once) -> int:
        counted = subprocess.run(
            [sys.executable, "-c", count, *at_once], capture_output=True, text=True, check=True
        )
        return int(counted.stdout)

    twice = 2 * (os.cpu_count() or 1)
    assert '\nparallel=(-n "$workers" --dist worksteal)\n' in script
    # The wheel's runs go side by side, and share them, as the package's do
    # where they go at once.
    shared = "\nworkers=$(((workers + $# - 1) / $#))\nparallel=" in script
    if name == "python-wheel-check.sh":
        assert shared and not given
        assert workers() == min(8, twice)
    else:
        assert given and not shared
        assert workers("1") == min(8, twice)
        assert workers("7") == max(1, min(8, twice // 7))
    # No run goes without them.
    assert script.count("-m pytest") == script.count('-m pytest "${parallel[@]}"\n') > 0
    # And only a script's: `pytest` alone runs one test at a time.
    addopts = pyproject["tool"]["pytest"]["ini_options"]["addopts"]
    assert not [option for option in addopts if option.startswith(("-n", "--num", "--dist"))]


def test_a_line_a_test_measured_reaches_the_log_of_a_run_on_workers(tmp_path, package_dir):
    # What a test prints is lost with its worker's standard output, so the
    # line goes with its report, and the package's conftest.py prints it.
    (tmp_path / "test_measuring.py").write_text(
        "from conftest import MEASURED\n\n\n"
        "def test_measures(record_property):\n"
        "    record_property(MEASURED, 'job start: 15 ms')\n",
        encoding="utf-8",
    )
    # Without what the run these tests are in was told, or tells its workers.
    clean = {name: value for name, value in os.environ.items() if not name.startswith("PYTEST_")}
    for workers in ("0", "2"):
        ran = subprocess.run(
            [sys.executable, "-m", "pytest", "-p", "conftest", "-p", "no:cacheprovider"]
            + ["-n", workers, "--dist", "worksteal", "--rootdir", str(tmp_path), str(tmp_path)],
            capture_output=True,
            text=True,
            timeout=60,
            cwd=tmp_path,
            env={**clean, "PYTHONPATH": str(package_dir / "tests")},
        )
        assert ran.returncode == 0, ran.stdout + ran.stderr
        assert ran.stdout.splitlines().count("job start: 15 ms") == 1, ran.stdout


def test_the_check_script_goes_one_after_another_unless_it_is_told_to_go_side_by_side(
    repository, page
):
    script = (repository / "scripts" / "python-package-check.sh").read_text(encoding="utf-8")
    variable = "QUANTFORGE_PY_CHECK_SIDE_BY_SIDE"
    assert f"\nside_by_side=${{{variable}:-}}\n" in script
    # Neither the lints nor the oldest Rust nor the extension waits for the
    # binary's build: each has a target directory of its own.
    commands = script.replace("\\\n", " ")
    cargos = re.findall(r"^ +(?:cargo |maturin |\S+/maturin\" ).+$", commands, re.M)
    directories = [re.findall(r'--target-dir "\$target/(\w+)"', cargo) for cargo in cargos]
    assert directories == [
        ["lints"],
        ["lints"],
        ["msrv"],
        [],
        ["extension"],
        ["extension"],
        ["extension"],
    ], cargos
    # The in-place install writes into the checkout, so it is over before the
    # first run of the tests starts, and after the builds it takes from.
    built = script.index('\nbegin "the wheels" wheels "$1"\n')
    in_place = script.index("    maturin develop ")
    assert built < script.index("\nsettle\n") < in_place < script.index("\n    suite ")
    # CI says so on RunsOn's runner alone: on GitHub's, a fork's or after a
    # rollback, seven runs at once would share four CPUs.
    said = f"          {variable}: ${{{{ runner.environment == 'self-hosted' && '1' || '' }}}}\n"
    assert said in workflow_job(repository, "python")
    assert variable not in workflow_job(repository, "python", "cache.yml")
    assert variable in page(PAGE).text and variable in page(CI_PAGE).text


@pytest.mark.skipif(sys.platform == "win32", reason="the script is for Linux and macOS")
@pytest.mark.parametrize("side_by_side", ["", "1"])
def test_what_the_check_script_runs_is_printed_in_order_and_fails_it_by_name(
    repository, tmp_path, side_by_side
):
    # The script's own functions, over commands that take no time to speak of.
    script = (repository / "scripts" / "python-package-check.sh").read_text(encoding="utf-8")
    functions = script[script.index("\nwork=$(mktemp -d)\n") : script.index("\n# Where cargo puts")]
    trial = tmp_path / "trial.sh"
    trial.write_text(
        "set -euo pipefail\nside_by_side=$1\n"
        + functions
        + """
slow() { sleep 0.5; echo "slow is done"; }
broken() { echo "broken starts"; false; echo "broken goes on"; }
begin first slow
settle
begin second slow
begin third broken
begin fourth slow
settle
echo "the script goes on"
""",
        encoding="utf-8",
    )
    ran = subprocess.run(
        ["bash", str(trial), side_by_side],
        capture_output=True,
        text=True,
        timeout=60,
        env={**os.environ, "TMPDIR": str(tmp_path)},
    )
    assert ran.returncode == 1, ran.stdout + ran.stderr
    printed = [re.sub(r": \d+ s$", ": some s", line) for line in ran.stdout.splitlines()]
    if side_by_side:
        # One that fails stops no other, and the script names it.
        assert printed == [
            "== first: some s",
            "slow is done",
            "== second: some s",
            "slow is done",
            "== third: some s",
            "broken starts",
            "== fourth: some s",
            "slow is done",
        ]
        assert ran.stderr == "error: 1 of 3 failed:\n  third (exit status 1)\n"
    else:
        # The first that fails ends it, as it always did.
        assert printed == [
            "== first",
            "slow is done",
            "== second",
            "slow is done",
            "== third",
            "broken starts",
        ]
        assert ran.stderr == ""
    # And it leaves nothing behind.
    assert [path.name for path in tmp_path.iterdir()] == ["trial.sh"]


def test_the_check_script_builds_the_binary_and_ci_has_the_server_the_readers_tests_need(
    repository,
):
    # The reader's tests read stores the command line wrote: the script
    # builds it before any run of the tests, and tells each where it is.
    script = (repository / "scripts" / "python-package-check.sh").read_text(encoding="utf-8")
    built = "\n    cargo build --locked\n"
    named = f"\nexport {stores.CLI}=$target/debug/quantforge\n"
    assert built in script and named in script
    assert script.index(built) < script.index(named) < script.index('\nfor python in "$@"; do\n')
    # Where cargo put it, which CARGO_TARGET_DIR can move out of ./target.
    assert "\ntarget=$(cargo metadata --format-version 1 --no-deps |\n" in script
    assert """print(json.load(sys.stdin)["target_directory"])')\n""" in script
    # No run is told to go without PostgreSQL: what the caller exported
    # reaches every one of them.
    assert f"unset {stores.POSTGRES_URL}" not in script
    assert stores.POSTGRES_URL in script and stores.POSTGRES_REQUIRED in script
    # CI's job has a server for them, and says that it has to be tested, so
    # a test that could not reach it fails where it would otherwise skip.
    workflow = (repository / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
    (job,) = re.findall(r"^  python:\n(?:(?:    .*)?\n)+", workflow, re.M)
    assert "    services:\n" in job and "        image: postgres:18\n" in job
    assert f'          {stores.POSTGRES_REQUIRED}: "1"\n' in job
    served = rf"          {stores.POSTGRES_URL}: postgres://\S+@127\.0\.0\.1:5432/postgres\?sslmode=disable\n"
    assert re.search(served, job)
    assert job.index("run: ./scripts/python-package-check.sh") < job.index(stores.POSTGRES_REQUIRED)


def workflow_job(repository, name: str, workflow_file: str = "ci.yml") -> str:
    """A job of CI's workflow, or of another, as written: its line and every
    line under it."""
    workflow = (repository / ".github" / "workflows" / workflow_file).read_text(encoding="utf-8")
    (job,) = re.findall(rf"^  {name}:\n(?:(?:    .*)?\n)+", workflow, re.M)
    return job


def test_the_page_declares_the_two_builds_the_crate_has(page, quoted, crate):
    # The crate's one feature, PostgreSQL, is its default one: a build has
    # it or is the SQLite-only one, and there is no third to declare.
    assert crate["features"] == {"default": ["postgres"], "postgres": ["quantforge/postgres"]}
    builds = page(PAGE).rows("builds")
    assert [build[0] for build in builds] == ["The package", "The SQLite-only package"]
    features = [re.findall(r"`([^`]+)`", build[1]) for build in builds]
    assert features == [crate["features"]["default"], ["--no-default-features"]]
    stated = [ast.literal_eval(quoted(build[2])) for build in builds]
    assert stated == [("sqlite", "postgres"), ("sqlite",)]
    # The build under test is one of the two, and the package alone is
    # published.
    assert quantforge_py.STORAGE_BACKENDS in stated
    assert [build[3] == "Never" for build in builds] == [False, True]


def test_ci_builds_the_wheel_of_each_platform_as_a_release_would_publish_it(
    repository, page, quoted, crate
):
    job = workflow_job(repository, "wheel")
    macos = workflow_job(repository, "wheel", "macos.yml")
    windows = workflow_job(repository, "wheel", "windows.yml")
    # A leg for each platform, each a check of its own, as the page lists
    # them: macOS and Windows in workflows that a maintainer starts.
    (platforms,) = re.findall(r"^        os: \[(.+)\]$", job, re.M)
    legs = [f"wheel ({platform})" for platform in platforms.split(", ")]
    legs += re.findall(r"^    name: (.+)$", macos + windows, re.M)
    assert legs == ["wheel (ubuntu-latest)", "wheel (macos-latest)", "wheel (windows-latest)"]
    assert "    name: wheel (${{ matrix.os }})\n" in job
    listed = page(CI_PAGE).rows("wheels")
    assert [quoted(leg) for leg, _, _ in listed] == legs
    # Built for release, with the crate's default features, both stores,
    # into the directory the tests take it from, and only with a tag PyPI
    # takes.
    (args,) = re.findall(r"^          args: (.+)$", job, re.M)
    built = args.split()
    assert "--release" in built
    assert built[built.index("--manifest-path") + 1] == "quantforge-py/Cargo.toml"
    assert built[built.index("--out") + 1] == "dist"
    assert built[built.index("--compatibility") + 1] == "pypi"
    assert not {"--features", "-F", "--no-default-features", "--all-features"} & set(built)
    assert crate["features"]["default"] == ["postgres"]
    # On macOS and Windows as on Linux.
    for by_hand in (macos, windows):
        assert re.findall(r"^          args: (.+)$", by_hand, re.M) == [args]
    # The Linux wheel in the manylinux container the page names.
    assert '          manylinux: "2_28"\n' in job
    assert listed[0][1] == "In a `manylinux_2_28` container"


@pytest.mark.parametrize("workflow_file", ["ci.yml", "macos.yml", "windows.yml"])
def test_ci_tests_each_wheel_where_it_was_built_before_it_keeps_it(
    repository, pyproject, workflow_file
):
    job = workflow_job(repository, "wheel", workflow_file)
    # The oldest Python the package supports and the newest the python job
    # names, each named to the check by the path its setup gives.
    workflow = (repository / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
    (named,) = re.findall(r"^\s+run: \./scripts/python-package-check\.sh (.+)$", workflow, re.M)
    oldest = pyproject["project"]["requires-python"].removeprefix(">=")
    newest = named.split()[-1].removeprefix("python")
    assert re.findall(r'^          python-version: "(.+)"$', job, re.M) == [oldest, newest]
    assert re.findall(r"^        id: (\w+)$", job, re.M) == ["oldest", "newest"]
    tested = '        run: ./scripts/python-wheel-check.sh dist "$OLDEST" "$NEWEST"\n'
    assert tested in job
    assert "          OLDEST: ${{ steps.oldest.outputs.python-path }}\n" in job
    assert "          NEWEST: ${{ steps.newest.outputs.python-path }}\n" in job
    # One script on every leg, Windows' among them.
    assert "    defaults:\n      run:\n        shell: bash\n" in job
    # Built, then tested, and kept only once it passed.
    built = job.index("        uses: PyO3/maturin-action@")
    kept = job.index("      - uses: actions/upload-artifact@")
    assert built < job.index(tested) < kept
    # The binary the tests run is built beside the wheel, and one that did
    # not build fails the job before any test.
    binary = job.index("        run: cargo build --locked\n        background: true\n")
    assert binary < built < job.index("        wait-all:\n") < job.index(tested)
    assert "          path: dist/*.whl\n" in job
    assert "          if-no-files-found: error\n" in job


def test_ci_tests_the_linux_wheel_on_postgresql(repository):
    job = workflow_job(repository, "wheel")
    # GitHub runs service containers on Linux alone: the Linux leg has a
    # server and has to test it, and another would have an empty image, which
    # starts none, and empty variables, which the tests take for unset.
    assert "          - os: ubuntu-latest\n            postgres: postgres:16\n" in job
    assert "        image: ${{ matrix.postgres }}\n" in job
    required = f"          {stores.POSTGRES_REQUIRED}: " + "${{ matrix.postgres && '1' || '' }}\n"
    assert required in job
    (served,) = re.findall(
        rf"^          {stores.POSTGRES_URL}: \$\{{\{{ matrix\.postgres && '(\S+)' \|\| '' \}}\}}$",
        job,
        re.M,
    )
    assert re.fullmatch(r"postgres://\S+@127\.0\.0\.1:5432/postgres\?sslmode=disable", served)


def test_the_parity_contract_runs_whole_in_required_checks_on_both_stores_and_two_majors(
    repository, page, quoted, pyproject
):
    # The contract is one module of the suite, and both scripts run the
    # suite whole: neither names a test to run or one to leave out.
    assert (repository / PARITY).is_file()
    assert pyproject["tool"]["pytest"]["ini_options"]["testpaths"] == ["tests"]
    for script in ("python-package-check.sh", "python-wheel-check.sh"):
        written = (repository / "scripts" / script).read_text(encoding="utf-8")
        runs = re.findall(r"^.*-m pytest.*$", written, re.M)
        assert runs and all(run.endswith(' -m pytest "${parallel[@]}"') for run in runs), script
        # Which says how many processes run it, and nothing of what they run.
        assert re.findall(r"^ *parallel=.*$", written, re.M) == [
            'parallel=(-n "$workers" --dist worksteal)'
        ]
        assert not re.search(r"--deselect|--ignore|PYTEST_ADDOPTS", written), script
    # Where it runs: every check that runs the suite, each with the
    # PostgreSQL server its job has, or with none.
    python, wheel = workflow_job(repository, "python"), workflow_job(repository, "wheel")
    (newest,) = re.findall(r"^        image: postgres:(\d+)$", python, re.M)
    (oldest,) = re.findall(r"^            postgres: postgres:(\d+)$", wheel, re.M)
    (platforms,) = re.findall(r"^        os: \[(.+)\]$", wheel, re.M)
    runs = {"python": newest}
    for platform in platforms.split(", "):
        runs[f"wheel ({platform})"] = oldest if platform == "ubuntu-latest" else None
    merged_on = list(runs)
    # And on macOS and Windows, each in a workflow of its own, with no server.
    for workflow_file in ("macos.yml", "windows.yml"):
        by_hand = workflow_job(repository, "wheel", workflow_file)
        (started,) = re.findall(r"^    name: (.+)$", by_hand, re.M)
        assert "    services:\n" not in by_hand and stores.POSTGRES_URL not in by_hand
        runs[started] = None
    listed = [
        (quoted(check), on, None if major == "none" else quoted(major))
        for check, on, major in page(CI_PAGE).rows("parity runs")
    ]
    assert listed == [
        (check, "SQLite and PostgreSQL" if major else "SQLite", major)
        for check, major in runs.items()
    ]
    # Where a job has a server its PostgreSQL legs fail sooner than skip.
    assert f'          {stores.POSTGRES_REQUIRED}: "1"\n' in python
    assert (
        f"          {stores.POSTGRES_REQUIRED}: " + "${{ matrix.postgres && '1' || '' }}\n" in wheel
    )
    # Between them the two servers are the majors the parity matrix takes
    # its real-store evidence on: the oldest PostgreSQL the `postgres` legs
    # cover, and the newest.
    matrix = tomllib.loads((repository / "docs" / "parity" / "matrix.toml").read_text("utf-8"))
    assert [oldest, newest] == matrix["policy"]["evidence"]["postgres_versions"] == ["16", "18"]
    (covered,) = re.findall(
        r"^        version: \[(.+)\]$", workflow_job(repository, "postgres"), re.M
    )
    majors = [major.strip('"') for major in covered.split(", ")]
    assert (majors[0], majors[-1]) == (oldest, newest)
    # Each of those checks is one a merge requires, but the ones on macOS and
    # Windows, which a maintainer starts.
    required = [quoted(check) for check, _, _ in page(CI_PAGE).rows("required checks")]
    assert [check for check in runs if check in required] == merged_on
    # And the pages that state the contract say where it runs as the
    # workflow has it.
    goldens = " ".join(page(GOLDENS_PAGE).text.split())
    assert f"in `python`, on Linux, on SQLite and on PostgreSQL {newest}," in goldens
    assert f"in `wheel (ubuntu-latest)`, on SQLite and on PostgreSQL {oldest}," in goldens
    assert "in `wheel (macos-latest)`, on SQLite," in goldens
    assert "in `wheel (windows-latest)`, on SQLite for the same reason, when a" in goldens
    readme = " ".join(page("quantforge-py/README.md").text.split())
    assert f"on Linux on both stores, on PostgreSQL {oldest} and on {newest}," in readme


def test_the_wheel_check_tests_the_wheel_as_the_package_is_published(repository, package_dir):
    script = (repository / "scripts" / "python-wheel-check.sh").read_text(encoding="utf-8")
    # The tests are told nothing of the build or of the extras, whatever the
    # caller exported: a wheel without PostgreSQL fails, as the package.
    told = re.findall(
        r'^\w+ = "(QUANTFORGE_PY_TEST_\w+)"$',
        (package_dir / "tests" / "conftest.py").read_text(encoding="utf-8"),
        re.M,
    )
    (unset,) = re.findall(r"^unset ((?:.*\\\n)*.*)$", script, re.M)
    assert sorted(unset.replace("\\\n", " ").split()) == sorted(told) and len(told) == 5
    # With both extras, which come as wheels or not at all.
    assert '        "${wheel}[${extras}]"\n' in script
    assert "--only-binary numpy,pandas" in script
    # The binary is built before any run of the tests, and each is told where
    # it is; and what the caller exported of PostgreSQL reaches every one.
    built = "\ncargo build --locked\n"
    named = f"\nexport {stores.CLI}=$binary\n"
    assert built in script and named in script
    assert script.index(built) < script.index(named) < script.index('\nfor python in "$@"; do\n')
    assert stores.POSTGRES_URL in script and f"unset {stores.POSTGRES_URL}" not in script


def test_the_binary_the_tests_write_stores_with_is_of_the_engine_the_package_has():
    said = subprocess.run(
        [str(stores.binary()), "--version"], check=True, capture_output=True, text=True
    )
    assert said.stdout == f"quantforge {quantforge_py.ENGINE_VERSION}\n"


def test_a_binary_named_by_a_relative_path_is_found_from_where_the_tests_started(
    monkeypatch, tmp_path
):
    found = stores.binary()
    monkeypatch.setenv(stores.CLI, os.path.relpath(found, stores.STARTED_IN))
    # A test that moved elsewhere still writes with it.
    monkeypatch.chdir(tmp_path)
    assert stores.binary().resolve() == found.resolve()
    said = subprocess.run(
        [str(stores.binary()), "--version"], check=True, capture_output=True, text=True
    )
    assert said.stdout == f"quantforge {quantforge_py.ENGINE_VERSION}\n"


def test_the_readme_shows_only_names_the_package_publishes_and_its_example_runs(
    page, pyproject, without_numpy, without_pandas, tmp_path
):
    readme = page("quantforge-py/README.md")
    shown = re.findall(r"\bqf\.(\w+)", readme.text)
    assert shown, "the readme shows the package at work"
    assert set(shown) <= set(quantforge_py.__all__)
    # What PyPI shows is what a reader copies: every example runs as it is
    # written, one after another. The last three are of the client, of a
    # backtest it submits and of that job followed, the only ones that need
    # a server, which their own tests give them (`test_client_jobs.py`,
    # `test_submit_jobs.py`, `test_handle_jobs.py`). The two before them are
    # of the arrays and of the frames, the only ones that need NumPy, and
    # pandas with it, and the one before them is of the candle reader, the
    # only one that needs a store.
    (
        *examples,
        of_the_reader,
        of_the_arrays,
        of_the_frames,
        of_the_client,
        of_a_submission,
        of_a_job,
    ) = readme.fences("python")
    assert "qf.Client(" in of_the_client and "backtest.submit" not in of_the_client
    assert "client.backtest.submit(" in of_a_submission and "qf.Client(" not in of_a_submission
    for call in ("job.stream_logs()", "job.wait()", "job.result()", "job.provenance()"):
        assert call in of_a_job and call not in of_a_submission, call
    assert "Client" not in of_a_job and "backtest.submit" not in of_a_job
    assert not any(
        "Client" in example or "backtest.submit" in example
        for example in [*examples, of_the_reader, of_the_arrays, of_the_frames]
    )
    assert examples and "to_numpy" in of_the_arrays and "to_dataframe" in of_the_frames
    assert not any("numpy" in example or "dataframe" in example for example in examples)
    assert "dataframe" not in of_the_arrays and "numpy" not in of_the_frames
    assert "qf.CandleReader()" in of_the_reader
    assert not any(
        "CandleReader" in example for example in [*examples, of_the_arrays, of_the_frames]
    )
    names = {}
    for example in examples:
        exec(compile(example, readme.name, "exec"), names)
    # The reader's example reads the store the command line wrote where it
    # runs, at its default path, of the market the examples before it named.
    closes = ["81940.01000000", "81955.25000000", "81900.00000000", "81912.50000000"]
    klines = [stores.kline(index, close) for index, close in enumerate(closes)]
    with stores.Exchange({("BTCUSDT", "1m"): klines}) as exchange:
        stores.sync(exchange, "BTCUSDT", "1m", cwd=tmp_path)
    with pytest.MonkeyPatch.context() as patched:
        patched.chdir(tmp_path)
        exec(compile(of_the_reader, readme.name, "exec"), names)
    stored = names["stored"]
    assert type(stored) is quantforge_py.CandleBatch and stored.market == names["market"]
    assert [format(close, "f") for close in stored.close] == closes
    assert f"such as {stored.close[0]!r}" in readme.text
    assert names["reader"].closed and type(names["rerun"]) is quantforge_py.BacktestResult
    assert names["rerun"] == quantforge_py.run_backtest(
        stored, names["EnterThenExit"](), names["config"], market=names["market"]
    )
    # The readme says how the package is installed with each extra, as
    # pyproject.toml names them.
    install = f'pip install "{pyproject["project"]["name"]}[numpy]"'
    with_pandas = f'pip install "{pyproject["project"]["name"]}[pandas]"'
    assert f"`{install}`" in readme.text and f"`{with_pandas}`" in readme.text
    if without_numpy:
        # Installed without the extra, the example of the arrays says what
        # to install, at its first conversion.
        with pytest.raises(ModuleNotFoundError) as caught:
            exec(compile(of_the_arrays, readme.name, "exec"), names)
        assert str(caught.value).endswith(f": {install}")
        assert "arrays" not in names and "batch" in names
    else:
        exec(compile(of_the_arrays, readme.name, "exec"), names)
    if without_pandas:
        # And the example of the frames, at its first frame.
        with pytest.raises(ModuleNotFoundError) as caught:
            exec(compile(of_the_frames, readme.name, "exec"), names)
        assert str(caught.value).endswith(f": {with_pandas}")
        assert "frame" not in names
    else:
        exec(compile(of_the_frames, readme.name, "exec"), names)
    # The run it shows brings what it says beside it.
    result = names["result"]
    assert type(result) is quantforge_py.BacktestResult
    shown = dict(re.findall(r"^result\.([\w.\[\]]+) +# (Decimal\('[\d.]+'\))", readme.text, re.M))
    assert set(shown) == {
        "final_equity",
        "total_return_pct",
        "trades[0].entry_price",
        "trades[0].exit_price",
    }
    for field, value in shown.items():
        assert repr(eval(f"result.{field}", {"result": result})) == value, field
    if without_numpy:
        return
    # And the arrays it shows are what it says beside them.
    arrays, batch = names["arrays"], names["batch"]
    assert f'arrays["close"]             # float64: {arrays["close"]!r}' in readme.text
    assert [str(arrays[column].dtype) for column in ("close", "open_time_ms", "trades")] == [
        "float64",
        "int64",
        "uint64",
    ]
    assert arrays["trades"].mask.all(), "no candle of the example has a trade count"
    assert names["again"] == batch and names["again"].market == batch.market
    assert (
        quantforge_py.run_backtest(names["again"], names["EnterThenExit"](), names["config"])
        == result
    )
    if without_pandas:
        return
    # And so are the frames: each line that shows a value shows the value.
    frame, trades, equity = names["frame"], names["trades"], names["equity"]
    shown = dict(re.findall(r"^(\w+\[\"\w+\"\]\.tolist\(\)) +# (\[[\d., ]+\])", readme.text, re.M))
    assert set(shown) == {
        'frame["close"].tolist()',
        'trades["gross_quote_pnl"].tolist()',
        'equity["equity"].tolist()',
    }
    for written, value in shown.items():
        assert repr(eval(written, {"frame": frame, "trades": trades, "equity": equity})) == value
    assert frame.index.name == "open_time" and str(frame.index.dtype) == "datetime64[ms, UTC]"
    assert quantforge_py.dataframe_to_candles(frame, market=batch.market) == batch
    assert len(trades) == len(result.trades) and len(equity) == len(result.equity_curve)
    assert equity.index.equals(frame.index)


def test_the_crate_and_the_distribution_are_described_alike(crate, pyproject):
    assert crate["package"]["description"] == pyproject["project"]["description"]


def test_the_crate_never_goes_to_crates_io(crate):
    assert crate["package"]["publish"] is False


def test_the_quantforge_crate_is_packaged_without_the_python_package(core_crate):
    assert "quantforge-py/" in core_crate["package"]["exclude"]


def test_cargo_at_the_root_acts_on_the_quantforge_crate_alone(core_crate):
    workspace = core_crate["workspace"]
    assert workspace["members"] == ["quantforge-py"]
    # With no default members named, a command without `-p` takes the root
    # package only.
    assert "default-members" not in workspace


def test_a_build_follows_the_lock_file_as_it_is(pyproject):
    assert pyproject["tool"]["maturin"]["locked"] is True


def test_a_test_that_waits_for_good_ends_the_run(pyproject, pytestconfig):
    # Some tests wait on another thread, which a fault in how the
    # interpreter is held would leave waiting. pytest ends a run on a
    # timeout from 9.0 on, so that is the oldest the tests take.
    settings = pyproject["tool"]["pytest"]["ini_options"]
    assert settings["faulthandler_exit_on_timeout"] is True
    assert 0 < settings["faulthandler_timeout"] <= 120
    assert settings["minversion"] == "9"
    assert "pytest>=9" in pyproject["dependency-groups"]["test"]
    # And the run these tests are in has the limit.
    assert pytestconfig.getini("faulthandler_exit_on_timeout") is True
    assert float(pytestconfig.getini("faulthandler_timeout")) == settings["faulthandler_timeout"]
