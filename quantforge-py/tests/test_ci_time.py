"""`scripts/ci-time.py`, the report of how long a push waited for its checks
(`docs/ci.md`, "How long they take"), against answers of GitHub's API that
each test writes: no test asks GitHub anything."""

import datetime
import importlib.util
import json
import subprocess
import types

import pytest

ACTIONS, CODERABBIT = 15368, 347564
REQUIRED = [("python", ACTIONS), ("wheels", ACTIONS), ("CodeRabbit", CODERABBIT)]
RUNS_ON = "runs-on=1-python/runner=2cpu-linux-x64"
BRANCH = "feature/a+b"
SHA = "a" * 40


@pytest.fixture(scope="module")
def ci_time(repository):
    script = repository / "scripts" / "ci-time.py"
    spec = importlib.util.spec_from_file_location("ci_time", script)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def at(minutes: float | None) -> str | None:
    """A time as GitHub writes it, so many minutes after ten o'clock."""
    if minutes is None:
        return None
    start = datetime.datetime(2026, 12, 23, 10, tzinfo=datetime.UTC)
    return f"{start + datetime.timedelta(minutes=minutes):%Y-%m-%dT%H:%M:%SZ}"


def job(name, created, started, ended, outcome="success", attempt=1, label=RUNS_ON, steps=()):
    return {
        "name": name,
        "run_attempt": attempt,
        "status": "completed" if outcome else "in_progress",
        "conclusion": outcome,
        "created_at": at(created),
        "started_at": at(started),
        "completed_at": at(ended),
        "labels": [label],
        "steps": [
            {"name": step, "started_at": at(begun), "completed_at": at(done)}
            for step, begun, done in steps
        ],
    }


def review(started, ended, outcome="success", app=CODERABBIT, name="CodeRabbit"):
    return {
        "name": name,
        "app": {"id": app},
        "status": "completed",
        "conclusion": outcome,
        "started_at": at(started),
        "completed_at": at(ended),
    }


JOBS = (job("python", 0.5, 1, 20), job("wheels", 12, 12.5, 13))


class GitHub:
    """The answers of GitHub's API on a repository's pushes, page by page."""

    def __init__(self, ci_time):
        self.repo, self.required = ci_time.REPO, REQUIRED
        self.runs, self.jobs, self.checks, self.activity = [], {}, {}, []
        self.pulls = [
            {"number": 125, "created_at": at(-600), "head": {"sha": SHA}},
            # One the branch had before, and one it had after.
            {"number": 99, "created_at": at(-9000), "head": {"sha": "b" * 40}},
            {"number": 200, "created_at": at(9000), "head": {"sha": "c" * 40}},
        ]

    def push(self, sha=SHA, jobs=JOBS, reviews=(review(0.2, 5),), pushed=0, first=0.1, **run):
        number = len(self.runs) + 1
        self.runs.append(
            {
                "id": number,
                "head_sha": sha,
                "head_branch": BRANCH,
                "head_repository": {"full_name": self.repo},
                "created_at": at(first),
                "run_attempt": 1,
                "status": "completed",
                "conclusion": "success",
            }
            | run
        )
        self.jobs[number] = list(jobs)
        self.checks[sha] = list(reviews)
        if pushed is not None:
            self.activity.append({"after": sha, "timestamp": at(pushed)})
        return self

    def __call__(self, path, **query):
        assert path.startswith(f"repos/{self.repo}/")
        match path.removeprefix(f"repos/{self.repo}/").split("/"):
            case ["branches", "main"]:
                checks = [{"context": name, "app_id": app} for name, app in self.required]
                return [{"protection": {"required_status_checks": {"checks": checks}}}]
            case ["actions", "runs"]:
                assert query.pop("event") == "pull_request"
                sha = query.pop("head_sha", None)
                _, _, until = query.pop("created", "").partition("..")
                runs = [
                    run
                    for run in self.runs
                    if sha in (None, run["head_sha"]) and run["created_at"] <= (until or "9")
                ]
                return [{"total_count": len(runs), "workflow_runs": [run]} for run in runs]
            case ["actions", "runs", number, "jobs"]:
                assert query == {"filter": "all"}
                return [{"jobs": [job]} for job in self.jobs[int(number)]]
            case ["commits", sha, "check-runs"]:
                assert query == {"filter": "all"}
                return [{"check_runs": self.checks[sha]}]
            case ["commits", short]:
                return [{"sha": next(sha for sha in self.checks if sha.startswith(short))}]
            case ["pulls"]:
                owner = self.repo.partition("/")[0]
                assert query == {"state": "all", "head": f"{owner}:{BRANCH}"}
                return [self.pulls]
            case ["pulls", number]:
                return [next(pull for pull in self.pulls if pull["number"] == int(number))]
            case ["activity"]:
                assert query == {"ref": f"refs/heads/{BRANCH}"}
                return [self.activity]
        raise AssertionError(path)


@pytest.fixture
def github(ci_time):
    return GitHub(ci_time)


@pytest.fixture
def run(ci_time, capsys):
    """What the script prints for its arguments, and how it exits."""

    def run(github, *arguments):
        code = ci_time.main(list(arguments), github)
        return code, capsys.readouterr().out.splitlines()

    return run


def row(lines, name):
    (found,) = [line for line in lines if line.startswith(f"{name} ")]
    return found.split()


def test_a_push_counts_to_the_last_required_check_and_to_no_check_after_it(github, run):
    steps = [("check", 2, 19), ("cache", 1, 2), ("clone", 1, 1.5), ("lint", 19, 19.2)]
    python = job("python", 0.5, 1, 20, steps=steps)
    windows = job("checks (windows-latest)", 0.5, 0.6, 30, label="windows-latest")
    github.push(jobs=[python, windows, JOBS[1]])
    code, lines = run(github, "125")
    assert code == 0
    assert lines[:4] == [
        f"commit: {SHA}",
        "pull request: 125",
        "counted from: 2026-12-23T10:00:00Z, the push",
        "last required check: python, 20.0 min after",
    ]
    # Its wait for a runner, its run, its end and its three slowest steps.
    assert row(lines, "python") == (
        "python yes 1 success 30 19.0 20.0 check 17.0, cache 1.0, clone 0.5".split()
    )
    assert row(lines, "checks (windows-latest)")[2:7] == ["no", "1", "success", "6", "29.4"]
    assert row(lines, "CodeRabbit") == "CodeRabbit yes 1 success - 4.8 5.0".split()
    # The same push, by its commit.
    assert run(github, SHA[:7]) == (code, lines)


def test_a_first_push_counts_from_the_pull_request_where_that_opened_later(github, run):
    github.pulls[0]["created_at"] = at(4)
    _, lines = run(github.push(first=4.1), "125")
    assert lines[2] == "counted from: 2026-12-23T10:04:00Z, the pull request opened, after the push"
    assert lines[3] == "last required check: python, 16.0 min after"


@pytest.mark.parametrize("fork", [False, True])
def test_a_push_that_is_not_listed_counts_from_its_first_run_and_says_so(github, run, fork):
    if fork:
        # A fork since deleted: neither its push nor its branch can be read.
        github.push(first=2, head_repository=None)
    else:
        github.push(first=2, pushed=None)
    _, lines = run(github, SHA)
    assert lines[1] == ("pull request: unknown" if fork else "pull request: 125")
    assert lines[2].endswith("10:02:00Z, its first workflow run, as its push is not listed")
    assert lines[3] == "last required check: python, 18.0 min after"


def test_a_job_run_again_counts_by_the_attempt_that_passed_and_the_others_once(github, run):
    jobs = [
        JOBS[0],
        job("wheels", 12, 12.5, 13, outcome="failure"),
        # The attempt that ran `wheels` again lists `python` once more.
        job("python", 25, 1, 20, attempt=2),
        job("wheels", 25, 25.5, 26, attempt=2),
    ]
    github.push(jobs=jobs, run_attempt=2)
    code, lines = run(github, "125")
    assert (code, lines[3]) == (0, "last required check: wheels, 26.0 min after")
    assert row(lines, "python")[2] == "1"
    assert [line.split()[2:4] for line in lines if line.startswith("wheels ")] == [
        ["2", "success"],
        ["1", "failure"],
    ]


def test_a_check_that_passed_twice_counts_by_the_first(github, run):
    reviews = [review(0.2, 0.2, outcome="skipped"), review(480, 490)]
    _, lines = run(github.push(reviews=reviews), "125")
    assert lines[3] == "last required check: python, 20.0 min after"


def test_a_push_has_no_number_until_every_required_check_passed(github, run):
    jobs = [job("python", 0.5, 1, None, outcome=None), job("wheels", 12, 12.5, 13, "failure")]
    # A check of the required name, from another app than the one required.
    github.push(jobs=jobs, reviews=[review(0.2, 5, app=1)])
    code, lines = run(github, "125")
    assert code == 1
    assert lines[3] == "last required check: none yet, not passed: python, wheels, CodeRabbit"
    # What has not ended comes first.
    assert lines[6].split()[:7] == ["python", "yes", "1", "in_progress", "30", "-", "-"]
    assert row(lines, "CodeRabbit")[1] == "no"


def test_a_job_whose_steps_github_leaves_out_is_reported_without_them(github, run):
    bare, untimed = job("python", 0.5, 1, 20), job("wheels", 12, 12.5, 13)
    del bare["steps"]
    untimed["steps"] = [{"name": "build", "number": 1}]
    code, lines = run(github.push(jobs=[bare, untimed]), "125")
    assert (code, lines[3]) == (0, "last required check: python, 20.0 min after")
    assert row(lines, "python") == "python yes 1 success 30 19.0 20.0".split()
    assert row(lines, "wheels") == "wheels yes 1 success 30 0.5 13.0".split()


def test_the_percentiles_take_the_pushes_that_passed_at_once_on_runson(github, run):
    for number, ended in enumerate([20, 30, 22]):
        jobs = [job("python", 0.5, 1, ended), JOBS[1]]
        github.push(sha=f"{number}" * 40, jobs=jobs)
    hosted = [job("python", 0.5, 1, 90, label="ubuntu-latest"), JOBS[1]]
    github.push(sha="3" * 40, jobs=hosted)
    github.push(sha="4" * 40, reviews=[])
    github.push(sha="5" * 40, run_attempt=2)
    github.push(sha="6" * 40, conclusion="cancelled")
    github.push(sha="7" * 40, status="in_progress", conclusion=None)
    code, lines = run(github, "--since", "2026-12-23")
    assert code == 0
    assert lines[0] == "pushes: 8, of which 3 count"
    assert sorted(lines[1:6]) == [
        "left out, for a required check that never passed: 1",
        "left out, for a required job on a runner that is not RunsOn's: 1",
        "left out, for a run that failed or was cancelled: 1",
        "left out, for a run that has not ended: 1",
        "left out, for a run that ran again: 1",
    ]
    assert row(lines, "00000000") == ["00000000", "125", "2026-12-23T10:00:00Z", "20.0", "python"]
    # Between the second push and the third, nine tenths of the way.
    assert row(lines, "last required check") == "last required check 22.0 29.2".split()
    assert row(lines, "wheels") == ["wheels", "13.0", "13.0"]


def test_a_job_required_of_any_app_has_to_run_on_runson_too(github, run):
    github.required = [("python", None), *REQUIRED[1:]]
    github.push(jobs=[job("python", 0.5, 1, 90, label="ubuntu-latest"), JOBS[1]])
    code, lines = run(github, "--since", "2026-12-23")
    assert code == 1
    assert lines[1:] == ["left out, for a required job on a runner that is not RunsOn's: 1"]


def test_a_push_is_left_out_for_a_run_the_window_does_not_hold(github, run):
    github.push(first=1)
    github.push(first=2, jobs=[], pushed=None, run_attempt=2)
    code, lines = run(github, "--since", "2026-12-23", "--until", at(1))
    assert code == 1
    assert lines == ["pushes: 1, of which 0 count", "left out, for a run that ran again: 1"]


def test_no_push_that_counts_is_no_percentile(github, run):
    github.push(conclusion="failure")
    code, lines = run(github, "--since", "2026-12-23")
    assert code == 1
    assert lines == [
        "pushes: 1, of which 0 count",
        "left out, for a run that failed or was cancelled: 1",
    ]


@pytest.mark.parametrize(
    "arguments",
    [[], ["125", "--since", "2026-12-23"], ["125", "--until", "2026-12-23"]],
)
def test_the_script_takes_one_push_or_a_window(ci_time, github, arguments, capsys):
    with pytest.raises(SystemExit) as refused:
        ci_time.main(arguments, github)
    assert refused.value.code == 2
    assert "--since, which alone takes --until" in capsys.readouterr().err


@pytest.mark.parametrize("date", ["yesterday", "2026-12-23T13:50", "2026-13-40"])
def test_a_date_github_would_find_no_run_for_is_refused(ci_time, github, date, capsys):
    with pytest.raises(SystemExit) as refused:
        ci_time.main(["--since", date], github)
    assert refused.value.code == 2
    assert f"argument --since: {date}" in capsys.readouterr().err


def test_the_script_only_reads(ci_time, repository, monkeypatch):
    asked = []

    def answer(command, **_):
        asked.append(command)
        return types.SimpleNamespace(stdout=json.dumps([{}]))

    monkeypatch.setattr(subprocess, "run", answer)
    assert ci_time.gh("repos/a/b/activity", ref="refs/heads/a+b") == [{}]
    # A GET whatever its parameters, and the one place that runs a command.
    path = "repos/a/b/activity?ref=refs%2Fheads%2Fa%2Bb&per_page=100"
    assert asked == [["gh", "api", "--method", "GET", "--paginate", "--slurp", path]]
    script = (repository / "scripts" / "ci-time.py").read_text(encoding="utf-8")
    assert script.count("subprocess.run(") == 1


def test_a_request_that_fails_ends_the_script_with_what_github_said(ci_time, monkeypatch, capsys):
    def refuse(command, **_):
        raise subprocess.CalledProcessError(1, command, stderr="gh: Not Found (HTTP 404)\n")

    monkeypatch.setattr(subprocess, "run", refuse)
    assert ci_time.main(["999"]) == 1
    printed = capsys.readouterr()
    assert printed.out == ""
    assert printed.err.startswith("error: repos/") and "HTTP 404" in printed.err
