#!/usr/bin/env python3
"""How long a push waits for its checks (docs/ci.md, "How long they take"):
the time from the push to the last check branch protection requires, then
each job's queue time, run time and slowest steps.

    scripts/ci-time.py 125                  a pull request's last commit
    scripts/ci-time.py 50ccea8              a commit of a pull request
    scripts/ci-time.py --since 2026-12-22   p50 and p95 over many pushes

It asks GitHub's API through `gh`, which has to be signed in, and only
reads. The number is there once every required check has passed; before
that the script names what it waits for, and exits 1.

- The clock starts at the push, as the repository's activity has it, or as
  the pull request opened, where that came later: no check starts before.
  A push the activity does not list, as a fork's may be, counts from its
  first workflow run, seconds after, and the script says so.
- A check counts from the first time it passed. A job run again until it
  passed has the time of the run that did, and one that passed and ran
  again, or was reviewed again hours later, has its first.
- The required checks are those branch protection names today, whatever it
  named as the commit was pushed.
- `--since` takes the pushes whose workflow runs all passed at the first
  attempt, with every required job on a RunsOn runner, and counts the rest
  by why they are left out. A push is in the window if GitHub made one of its
  runs there, seconds after it. A percentile between two pushes is
  interpolated.
"""

from __future__ import annotations

import argparse
import collections
import concurrent.futures
import datetime
import json
import math
import re
import subprocess
import sys
import typing
import urllib.parse

REPO = "quantforge-rs/quantforge"
BRANCH = "main"
# The app whose checks are the jobs of workflows.
ACTIONS = 15368
# What branch protection takes for a pass.
PASSED = ("success", "neutral", "skipped")
# GitHub lists no more runs than this for one search.
MOST_RUNS = 1000
# How many pushes are read at a time.
AT_ONCE = 8
SLOWEST = 3


class Failure(Exception):
    """What ends the script with a message and no number."""


def gh(path: str, **query) -> list:
    """Every page of a GET, and of nothing else."""
    asked = f"{path}?{urllib.parse.urlencode({**query, 'per_page': 100})}"
    command = ["gh", "api", "--method", "GET", "--paginate", "--slurp", asked]
    try:
        answer = subprocess.run(command, check=True, capture_output=True, text=True)
    except FileNotFoundError:
        raise Failure("the script asks github through `gh`, which is not installed") from None
    except subprocess.CalledProcessError as error:
        raise Failure(f"{asked}: {error.stderr.strip()}") from None
    return json.loads(answer.stdout)


def moment(text: str | None) -> datetime.datetime | None:
    return datetime.datetime.fromisoformat(text.replace("Z", "+00:00")) if text else None


def seconds(start: datetime.datetime, end: datetime.datetime) -> float:
    # A check that never ran can end a second before it started.
    return max(0.0, (end - start).total_seconds())


class Check(typing.NamedTuple):
    """A job, or a check another app reports, which has no queue and no steps."""

    name: str
    app: int
    attempt: int
    outcome: str
    created: datetime.datetime | None
    started: datetime.datetime | None
    ended: datetime.datetime | None
    steps: list
    runs_on: bool


def meets(check: Check, name: str, app: int | None) -> bool:
    """Whether the check is the one required: of any app, where branch
    protection names none."""
    return check.name == name and app in (None, -1, check.app)


class Push(typing.NamedTuple):
    """A commit's checks, from the time they could start."""

    sha: str
    runs: list
    pull: int | None
    start: datetime.datetime
    source: str
    checks: list
    required: list

    def last(self) -> tuple[list, list]:
        """The required checks that passed, each with when it first did, the
        last one last, and the names of those that have not."""
        passed, waiting = [], []
        for name, app in self.required:
            ends = [
                check.ended
                for check in self.checks
                if meets(check, name, app) and check.outcome in PASSED and check.ended
            ]
            if ends:
                passed.append((min(ends), name))
            else:
                waiting.append(name)
        return sorted(passed), waiting

    def requires(self, check: Check) -> bool:
        return any(meets(check, name, app) for name, app in self.required)

    def minutes(self, end: datetime.datetime) -> float:
        return seconds(self.start, end) / 60


def required_checks(api) -> list:
    (branch,) = api(f"repos/{REPO}/branches/{BRANCH}")
    return [
        (check["context"], check["app_id"])
        for check in branch["protection"]["required_status_checks"]["checks"]
    ]


def runs_of(api, sha: str) -> list:
    pages = api(f"repos/{REPO}/actions/runs", event="pull_request", head_sha=sha)
    runs = [run for page in pages for run in page["workflow_runs"]]
    if not runs:
        raise Failure(f"no pull request ran a workflow on {sha}")
    return runs


def jobs_of(api, run: dict) -> list:
    pages = api(f"repos/{REPO}/actions/runs/{run['id']}/jobs", filter="all")
    listed = [job for page in pages for job in page["jobs"]]
    jobs = {}
    # A run whose failed jobs ran again lists the others once more under the
    # new attempt, with new ids and their first times.
    for job in sorted(listed, key=lambda job: job["run_attempt"]):
        jobs.setdefault((job["name"], job["started_at"], job["completed_at"]), job)
    return [
        Check(
            job["name"],
            ACTIONS,
            job["run_attempt"],
            job["conclusion"] or job["status"],
            moment(job["created_at"]),
            moment(job["started_at"]),
            moment(job["completed_at"]),
            job.get("steps") or [],
            any(label.startswith("runs-on") for label in job["labels"]),
        )
        for job in jobs.values()
    ]


def other_checks(api, sha: str) -> list:
    pages = api(f"repos/{REPO}/commits/{sha}/check-runs", filter="all")
    return [
        Check(
            run["name"],
            run["app"]["id"],
            1,
            run["conclusion"] or run["status"],
            None,
            moment(run["started_at"]),
            moment(run["completed_at"]),
            [],
            False,
        )
        for page in pages
        for run in page["check_runs"]
        if run["app"]["id"] != ACTIONS
    ]


def start_of(api, sha: str, runs: list) -> tuple:
    """When the commit's checks could start, what says so, and the number of
    the pull request it was pushed to."""
    run = min(runs, key=lambda run: run["created_at"])
    first, branch = run["created_at"], run["head_branch"]
    # A fork can be gone since.
    repository = (run["head_repository"] or {}).get("full_name", "")
    owner = repository.partition("/")[0]
    # By the branch: a commit that was pushed over is in no pull request now.
    pages = api(f"repos/{REPO}/pulls", state="all", head=f"{owner}:{branch}") if owner else []
    pulls = [
        (pull["created_at"], pull["number"])
        for page in pages
        for pull in page
        if pull["created_at"] <= first
    ]
    opened, number = max(pulls, default=("", None))
    pages = []
    if repository == REPO:
        pages = api(f"repos/{REPO}/activity", ref=f"refs/heads/{branch}")
    pushes = [
        event["timestamp"]
        for page in pages
        for event in page
        if event["after"] == sha and event["timestamp"] <= first
    ]
    if not pushes:
        return moment(first), "its first workflow run, as its push is not listed", number
    if opened > max(pushes):
        return moment(opened), "the pull request opened, after the push", number
    return moment(max(pushes)), "the push", number


def push_of(api, sha: str, required: list) -> Push:
    runs = runs_of(api, sha)
    start, source, pull = start_of(api, sha, runs)
    checks = [check for run in runs for check in jobs_of(api, run)] + other_checks(api, sha)
    return Push(sha, runs, pull, start, source, checks, required)


def commit_of(api, target: str) -> str:
    # A short sha has seven digits at least, and no pull request's number has.
    if re.fullmatch(r"#?[0-9]{1,6}", target):
        (pull,) = api(f"repos/{REPO}/pulls/{target.lstrip('#')}")
        return pull["head"]["sha"]
    if re.fullmatch(r"[0-9a-f]{7,40}", target):
        (commit,) = api(f"repos/{REPO}/commits/{target}")
        return commit["sha"]
    raise Failure(f"{target} is neither a pull request's number nor a commit")


def table(rows: list) -> list:
    """The rows in columns, every one but the first and the last to the right."""
    widths = [max(map(len, column)) for column in zip(*rows)]
    last = len(widths) - 1
    return [
        "  ".join(
            cell.ljust(width) if at in (0, last) else cell.rjust(width)
            for at, (cell, width) in enumerate(zip(row, widths))
        ).rstrip()
        for row in rows
    ]


def slowest(check: Check) -> str:
    timed = [
        (seconds(moment(step["started_at"]), moment(step["completed_at"])), step["name"])
        for step in check.steps
        if step.get("started_at") and step.get("completed_at")
    ]
    timed.sort(key=lambda step: -step[0])
    shown = [(name, f"{took / 60:.1f}") for took, name in timed[:SLOWEST]]
    return ", ".join(f"{name} {took}" for name, took in shown if took != "0.0")


def report(push: Push) -> tuple[list, bool]:
    """The lines on one push, and whether every required check has passed."""
    passed, waiting = push.last()
    lines = [
        f"commit: {push.sha}",
        f"pull request: {push.pull or 'unknown'}",
        f"counted from: {push.start:%Y-%m-%dT%H:%M:%SZ}, {push.source}",
    ]
    if waiting:
        lines.append(f"last required check: none yet, not passed: {', '.join(waiting)}")
    else:
        end, name = passed[-1]
        lines.append(f"last required check: {name}, {push.minutes(end):.1f} min after")
    rows = [
        ("check", "required", "attempt", "outcome", "queued s", "ran min", "ended at min")
        + ("slowest steps, min",)
    ]
    # The last to end first, and what has not ended before it.
    never = datetime.datetime.max.replace(tzinfo=datetime.timezone.utc)
    for check in sorted(push.checks, key=lambda check: check.ended or never, reverse=True):
        queued = ran = ended = "-"
        if check.created and check.started:
            queued = f"{seconds(check.created, check.started):.0f}"
        if check.started and check.ended:
            ran = f"{seconds(check.started, check.ended) / 60:.1f}"
        if check.ended:
            ended = f"{push.minutes(check.ended):.1f}"
        required = "yes" if push.requires(check) else "no"
        about = (check.name, required, str(check.attempt), check.outcome)
        rows.append(about + (queued, ran, ended, slowest(check)))
    return lines + [""] + table(rows), not waiting


def percentile(values: list, share: float) -> float:
    ordered = sorted(values)
    at = (len(ordered) - 1) * share
    below, above = ordered[math.floor(at)], ordered[math.ceil(at)]
    return below + (above - below) * (at - math.floor(at))


def not_at_once(runs: list) -> str | None:
    """Why a push with these runs did not pass at the first attempt."""
    if any(run["status"] != "completed" for run in runs):
        return "a run that has not ended"
    if any(run["run_attempt"] > 1 for run in runs):
        return "a run that ran again"
    if any(run["conclusion"] != "success" for run in runs):
        return "a run that failed or was cancelled"
    return None


def left_out(push: Push) -> str | None:
    """Why a push is no part of the percentiles."""
    # Of all its runs: the window can hold some of them and not the others.
    if why := not_at_once(push.runs):
        return why
    if push.last()[1]:
        return "a required check that never passed"
    jobs = [check for check in push.checks if check.app == ACTIONS and push.requires(check)]
    if not all(job.runs_on for job in jobs):
        return "a required job on a runner that is not RunsOn's"
    return None


def baseline(api, since: str, until: str | None) -> tuple[list, bool]:
    """The lines on every push with a run made from `since` on, and whether
    any counted."""
    created = f"{since}..{until}" if until else f">={since}"
    pages = api(f"repos/{REPO}/actions/runs", event="pull_request", created=created)
    if pages[0]["total_count"] > MOST_RUNS:
        raise Failure(f"more than {MOST_RUNS} runs, which github does not list: narrow the window")
    commits = collections.defaultdict(list)
    for page in pages:
        for run in page["workflow_runs"]:
            commits[run["head_sha"]].append(run)
    passed_at_once, others = [], collections.Counter()
    for sha, runs in commits.items():
        if why := not_at_once(runs):
            others[why] += 1
        else:
            passed_at_once.append(sha)
    required = required_checks(api)
    pushes = []
    with concurrent.futures.ThreadPoolExecutor(AT_ONCE) as readers:
        for push in readers.map(lambda sha: push_of(api, sha, required), passed_at_once):
            why = left_out(push)
            if why:
                others[why] += 1
            else:
                pushes.append(push)
    lines = [f"pushes: {len(commits)}, of which {len(pushes)} count"]
    lines += [f"left out, for {why}: {count}" for why, count in others.most_common()]
    if not pushes:
        return lines, False
    rows = [("commit", "pull request", "counted from", "min", "last required check")]
    totals, ends = [], collections.defaultdict(list)
    for push in sorted(pushes, key=lambda push: push.start):
        passed, _ = push.last()
        for end, name in passed:
            ends[name].append(push.minutes(end))
        end, name = passed[-1]
        totals.append(push.minutes(end))
        about = (push.sha[:8], str(push.pull or "unknown"), f"{push.start:%Y-%m-%dT%H:%M:%SZ}")
        rows.append(about + (f"{totals[-1]:.1f}", name))
    lines += [""] + table(rows)
    slowest_first = sorted(ends.items(), key=lambda check: -percentile(check[1], 0.5))
    rows = [("passed after, min", "p50", "p95", "")]
    for name, values in [("last required check", totals)] + slowest_first:
        rows.append((name, f"{percentile(values, 0.5):.1f}", f"{percentile(values, 0.95):.1f}", ""))
    return lines + [""] + table(rows), True


def utc(text: str) -> str:
    """A date or a time as GitHub's search takes it: of any other text it
    finds no run, and says nothing."""
    if not re.fullmatch(r"\d{4}-\d\d-\d\d(T\d\d:\d\d:\d\dZ)?", text):
        raise argparse.ArgumentTypeError(f"{text} is not like 2026-12-22 or 2026-12-22T13:00:00Z")
    try:
        moment(text)
    except ValueError as error:
        raise argparse.ArgumentTypeError(f"{text}: {error}") from None
    return text


def main(arguments: list, api=gh) -> int:
    parser = argparse.ArgumentParser(
        description="how long a push waited for its last required check, and what each job took"
    )
    parser.add_argument(
        "target", nargs="?", help="a pull request's number, for its last commit, or a commit"
    )
    parser.add_argument(
        "--since",
        type=utc,
        help="p50 and p95 over the pushes whose runs github made from this utc date or time on",
    )
    parser.add_argument(
        "--until", type=utc, help="with --since, up to this one, a date's day with it"
    )
    asked = parser.parse_args(arguments)
    if (asked.target is None) == (asked.since is None) or (asked.until and not asked.since):
        parser.error("give a pull request or a commit, or --since, which alone takes --until")
    try:
        if asked.since:
            lines, complete = baseline(api, asked.since, asked.until)
        else:
            push = push_of(api, commit_of(api, asked.target), required_checks(api))
            lines, complete = report(push)
    except Failure as failure:
        print(f"error: {failure}", file=sys.stderr)
        return 1
    print("\n".join(lines))
    return 0 if complete else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
