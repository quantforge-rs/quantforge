//! Holds `.github/workflows/` to the runner policy of `docs/ci.md` ("Runners
//! and untrusted code"): no workflow runs on `pull_request_target` or
//! `workflow_run`, a workflow's token reads unless a job asks for more, and a
//! pull request's job that can run on a RunsOn runner sends a fork's pull
//! request to GitHub's runners instead.
//!
//! The workflows are read line by line, not parsed as YAML: the rules need
//! only the top-level keys, the triggers and each job's block. A RunsOn runner
//! is named by a label that starts `runs-on=`, as `docs/ci.md` writes it. The
//! crate is packaged without `.github/`, so there these tests skip.

use std::path::Path;

/// How a RunsOn runner's label starts: `runs-on=${{ github.run_id }}/…`.
const RUNS_ON_LABEL: &str = "runs-on=";

/// What a job's `runs-on` asks before it may pick a RunsOn runner: which
/// repository the pull request comes from.
const HEAD_REPOSITORY: &str = "github.event.pull_request.head.repo.full_name";

/// The triggers that run with the base repository's secrets and a token that
/// can write, on behalf of a fork's pull request.
const PRIVILEGED_TRIGGERS: [&str; 2] = ["pull_request_target", "workflow_run"];

/// Every workflow, by file name, with its text; `None` in the packaged crate.
fn workflows() -> Option<Vec<(String, String)>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    if !root.join(".github").exists() {
        eprintln!("skipping: the packaged crate has no .github/");
        return None;
    }
    let directory = root.join(".github").join("workflows");
    let mut workflows: Vec<(String, String)> = std::fs::read_dir(&directory)
        .expect("the workflows directory")
        .map(|entry| entry.expect("a directory entry").path())
        .filter(|path| {
            matches!(
                path.extension().and_then(|extension| extension.to_str()),
                Some("yml" | "yaml")
            )
        })
        .map(|path| {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .expect("a file name")
                .to_string();
            (name, std::fs::read_to_string(&path).expect("a workflow"))
        })
        .collect();
    workflows.sort();
    let names: Vec<&str> = workflows.iter().map(|(name, _)| name.as_str()).collect();
    assert!(names.contains(&"ci.yml"), "no ci.yml among {names:?}");
    Some(workflows)
}

/// A line without its comment: a `#` at the line's start or after a space,
/// outside quotes, starts one.
fn code(line: &str) -> &str {
    let mut quote = None;
    let mut after_space = true;
    for (at, c) in line.char_indices() {
        match quote {
            Some(open) if c == open => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == '#' && after_space => return line[..at].trim_end(),
            None => {}
        }
        after_space = c == ' ' || c == '\t';
    }
    line.trim_end()
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// Whether `word` stands in `line` as a word of its own: no letter, digit or
/// `_` touches it.
fn names(line: &str, word: &str) -> bool {
    line.match_indices(word).any(|(at, _)| {
        let before = line[..at].chars().next_back();
        let after = line[at + word.len()..].chars().next();
        ![before, after]
            .into_iter()
            .flatten()
            .any(|c| c.is_alphanumeric() || c == '_')
    })
}

/// An entry of a block: its name (a key's, or a list item's value), the line
/// it stands on, and the lines below it.
type Entry<'a> = (&'a str, &'a str, Vec<&'a str>);

/// The entries of a block, each one level below the block's key. The lines
/// are without their comments, blank ones left out.
fn entries<'a>(lines: &[&'a str]) -> Vec<Entry<'a>> {
    let Some(depth) = lines.iter().map(|line| indent(line)).min() else {
        return Vec::new();
    };
    let mut entries: Vec<Entry<'a>> = Vec::new();
    for &line in lines {
        if indent(line) == depth {
            let item = line.trim().trim_start_matches("- ");
            let name = item.split_once(':').map_or(item, |(name, _)| name);
            entries.push((name.trim_matches(['"', '\'']), line, Vec::new()));
        } else if let Some((_, _, below)) = entries.last_mut() {
            below.push(line);
        }
    }
    entries
}

/// The workflow's top-level keys, as entries: `name`, `on`, `permissions`,
/// `jobs` and the others.
fn top_level(text: &str) -> Vec<Entry<'_>> {
    let lines: Vec<&str> = text
        .lines()
        .map(code)
        .filter(|line| !line.trim().is_empty())
        .collect();
    entries(&lines)
}

/// What follows a key's colon on its own line.
fn value(line: &str) -> &str {
    line.split_once(':').map_or("", |(_, value)| value.trim())
}

/// The events the workflow runs on.
fn triggers<'a>(top: &[Entry<'a>]) -> Vec<&'a str> {
    let Some((_, line, below)) = top.iter().find(|(name, _, _)| *name == "on") else {
        return Vec::new();
    };
    if value(line).is_empty() {
        entries(below)
            .into_iter()
            .map(|(name, _, _)| name)
            .collect()
    } else {
        value(line)
            .trim_matches(['[', ']'])
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .collect()
    }
}

/// The workflow's breaches of the first rule: the privileged triggers it
/// names, even in an expression.
fn privileged_triggers(text: &str) -> Vec<String> {
    PRIVILEGED_TRIGGERS
        .iter()
        .filter(|trigger| text.lines().map(code).any(|line| names(line, trigger)))
        .map(|trigger| format!("names `{trigger}`"))
        .collect()
}

/// The workflow's breaches of the second rule: a token that may write unless
/// a job asks for more.
fn token_grants(text: &str) -> Vec<String> {
    let top = top_level(text);
    let mut breaches = Vec::new();
    match top.iter().find(|(name, _, _)| *name == "permissions") {
        None => breaches.push("declares no `permissions:` at the top".to_string()),
        Some((_, line, below)) => match value(line) {
            "" => {
                for line in below {
                    let line = line.trim();
                    let (scope, level) = line.split_once(':').unwrap_or((line, ""));
                    if !matches!(level.trim(), "read" | "none") {
                        breaches.push(format!("grants `{scope}: {}` at the top", level.trim()));
                    }
                }
            }
            "{}" | "read-all" => {}
            other => breaches.push(format!("sets `permissions: {other}` at the top")),
        },
    }
    if text.lines().map(code).any(|line| names(line, "write-all")) {
        breaches.push("grants `write-all`".to_string());
    }
    breaches
}

/// The workflow's breaches of the third rule: a job of a pull request's
/// workflow that can run on a RunsOn runner without asking where the pull
/// request comes from.
fn fork_routing(text: &str) -> Vec<String> {
    let top = top_level(text);
    if !triggers(&top).contains(&"pull_request") {
        return Vec::new();
    }
    let Some((_, _, jobs)) = top.iter().find(|(name, _, _)| *name == "jobs") else {
        return Vec::new();
    };
    entries(jobs)
        .into_iter()
        .filter(|(_, _, job)| job.iter().any(|line| line.contains(RUNS_ON_LABEL)))
        .filter(|(_, _, job)| {
            !entries(job)
                .iter()
                .any(|(name, line, _)| *name == "runs-on" && line.contains(HEAD_REPOSITORY))
        })
        .map(|(job, _, _)| {
            format!(
                "job `{job}` can run on a RunsOn runner, but its `runs-on` does not send a fork's pull request to GitHub's runners"
            )
        })
        .collect()
}

/// A rule: a workflow's text in, its breaches out.
type Rule = fn(&str) -> Vec<String>;

/// Each workflow's breaches of one rule, by file name.
fn breaches(rule: Rule) -> Vec<String> {
    workflows()
        .unwrap_or_default()
        .iter()
        .flat_map(|(name, text)| {
            rule(text)
                .into_iter()
                .map(move |breach| format!("{name}: {breach}"))
        })
        .collect()
}

#[test]
fn no_workflow_runs_on_pull_request_target_or_workflow_run() {
    let breaches = breaches(privileged_triggers);
    assert!(breaches.is_empty(), "{}", breaches.join("\n"));
}

#[test]
fn every_workflow_token_reads_unless_a_job_asks_for_more() {
    let breaches = breaches(token_grants);
    assert!(breaches.is_empty(), "{}", breaches.join("\n"));
}

#[test]
fn a_pull_request_job_that_can_run_on_runs_on_sends_a_fork_to_githubs_runners() {
    let breaches = breaches(fork_routing);
    assert!(breaches.is_empty(), "{}", breaches.join("\n"));
}

/// The policy `docs/ci.md` prescribes, kept: the three rules find nothing.
const KEPT: &str = r##"name: kept

on:
  pull_request:
    branches: [main]
  push:
    branches: [main]

# pull_request_target and workflow_run named in a comment trigger nothing
permissions:
  contents: read

jobs:
  build:
    runs-on: ${{ github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name != github.repository && 'ubuntu-latest' || format('runs-on={0}/runner=2cpu-linux-x64', github.run_id) }}
    steps:
      - run: echo "a # in quotes starts no comment"
  matrix:
    strategy:
      matrix:
        include:
          - os: ubuntu-latest
            runner: runs-on=${{ github.run_id }}/runner=4cpu-linux-x64
    runs-on: ${{ github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name != github.repository && matrix.os || matrix.runner }}
    steps:
      - run: cargo test
  scan:
    runs-on: ubuntu-latest
    permissions:
      contents: read
      security-events: write
    steps:
      - run: gitleaks git .
"##;

#[test]
fn the_rules_find_nothing_in_a_workflow_that_keeps_the_policy_and_each_breach_in_one_that_does_not()
{
    for rule in [privileged_triggers, token_grants, fork_routing] {
        assert_eq!(rule(KEPT), Vec::<String>::new());
    }
    let header = "name: breach\n\npermissions:\n  contents: read\n\n";
    let unguarded = "jobs:\n  build:\n    runs-on: runs-on=${{ github.run_id }}/runner=2cpu-linux-x64\n    steps:\n      - run: cargo test\n";
    let cases: [(String, Rule, &[&str]); 8] = [
        (
            format!("{header}on: [push, pull_request_target]\n{unguarded}"),
            privileged_triggers,
            &["names `pull_request_target`"],
        ),
        (
            format!("{header}on:\n  workflow_run:\n    workflows: [ci]\n{unguarded}"),
            privileged_triggers,
            &["names `workflow_run`"],
        ),
        (
            format!("name: breach\non: push\n{unguarded}"),
            token_grants,
            &["declares no `permissions:` at the top"],
        ),
        (
            format!("name: breach\non: push\npermissions:\n  contents: write\n  pull-requests: read\n{unguarded}"),
            token_grants,
            &["grants `contents: write` at the top"],
        ),
        (
            format!("name: breach\non: push\npermissions: write-all\n{unguarded}"),
            token_grants,
            &["sets `permissions: write-all` at the top", "grants `write-all`"],
        ),
        (
            format!("{header}on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    permissions: write-all\n"),
            token_grants,
            &["grants `write-all`"],
        ),
        (
            format!("{header}on:\n  pull_request:\n    branches: [main]\n{unguarded}"),
            fork_routing,
            &["job `build` can run on a RunsOn runner, but its `runs-on` does not send a fork's pull request to GitHub's runners"],
        ),
        (
            KEPT.replace(
                "github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name != github.repository && matrix.os || ",
                "",
            ),
            fork_routing,
            &["job `matrix` can run on a RunsOn runner, but its `runs-on` does not send a fork's pull request to GitHub's runners"],
        ),
    ];
    for (workflow, rule, expected) in cases {
        assert_eq!(rule(&workflow), expected, "{workflow}");
    }
    // A workflow that runs on trusted events alone may name a RunsOn runner
    // without the check: only a pull request's code can come from a fork.
    let scheduled = format!(
        "{header}on:\n  schedule:\n    - cron: \"43 4 * * *\"\n  workflow_dispatch:\n{unguarded}"
    );
    assert_eq!(fork_routing(&scheduled), Vec::<String>::new());
}
