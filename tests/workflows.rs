//! Holds `.github/workflows/` to the runner policy of `docs/ci.md` ("Runners
//! and untrusted code"): no workflow runs on `pull_request_target` or
//! `workflow_run`, a workflow's token reads unless a job asks for more, and
//! every job of a pull request's workflow sends a fork's pull request to
//! GitHub's runners.
//!
//! The workflows are read line by line, not parsed as YAML: the rules need
//! only the top-level keys, the events `on` names and each job's block. The
//! third rule asks no job to name its runner in any one form: a job passes
//! only where its `runs-on` shows that a fork gets one of GitHub's images, so
//! a RunsOn label in any of its forms, or a label from a variable, fails it.
//! The crate is packaged without `.github/`, so there these tests skip.

use std::path::Path;

/// How the labels of GitHub's own runner images start: `ubuntu-latest`,
/// `windows-2025`, `macos-15`.
const GITHUB_IMAGES: [&str; 3] = ["ubuntu-", "windows-", "macos-"];

/// What a job's `runs-on` asks before it may take another runner, word for
/// word as `docs/ci.md` gives it: whether the run is a pull request from
/// another repository, a fork.
const FROM_A_FORK: &str = "github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name != github.repository";

/// The events on which a job may take a runner other than GitHub's if it asks
/// [`FROM_A_FORK`] first: a pull request, and a call from another workflow,
/// which runs on its caller's event.
const CHECKED_EVENTS: [&str; 2] = ["pull_request", "workflow_call"];

/// The events that run a fork's code too, but that [`FROM_A_FORK`] does not
/// catch: every job of a workflow on them runs on one of GitHub's images.
const UNCHECKED_EVENTS: [&str; 2] = ["pull_request_review", "pull_request_review_comment"];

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

/// A line without its indent and, if it is a list's, without its `- `.
fn item(line: &str) -> &str {
    line.trim().trim_start_matches("- ").trim_start()
}

/// A key and what follows its colon, if `item` is a mapping's line, as YAML
/// reads one: a quoted key, its colon after it, spaces between or none, or a
/// plain key, its colon followed by a space or the line's end. A list's
/// `- value` is no key's.
fn key_of(item: &str) -> Option<(&str, &str)> {
    let (key, rest) = match item.chars().next() {
        Some(quote @ ('"' | '\'')) => {
            let end = item[1..].find(quote)? + 1;
            (&item[1..end], &item[end + 1..])
        }
        _ => {
            let colon = item
                .find(": ")
                .or_else(|| item.ends_with(':').then(|| item.len() - 1))?;
            (item[..colon].trim_end(), &item[colon..])
        }
    };
    Some((key, rest.trim_start().strip_prefix(':')?))
}

/// An entry of a block: its name (a key's, or a list item's value), the line
/// it stands on, and the lines below it.
type Entry<'a> = (&'a str, &'a str, Vec<&'a str>);

/// The entries of a mapping's block, each one level below the block's key.
/// The lines are without their comments, blank ones left out. A list item at
/// an entry's own depth belongs to that entry, as YAML allows.
fn entries<'a>(lines: &[&'a str]) -> Vec<Entry<'a>> {
    let Some(depth) = lines.iter().map(|line| indent(line)).min() else {
        return Vec::new();
    };
    let mut entries: Vec<Entry<'a>> = Vec::new();
    for &line in lines {
        let list_item = line.trim_start().starts_with("- ");
        if indent(line) == depth && !(list_item && !entries.is_empty()) {
            let item = item(line);
            entries.push((key_of(item).map_or(item, |(key, _)| key), line, Vec::new()));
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
    key_of(item(line)).map_or("", |(_, value)| value.trim())
}

/// Those of `events` that the workflow's `on` names, in any of YAML's forms:
/// a scalar or a list, quoted or not, or keys of their own below it.
fn named_events<'a>(top: &[Entry<'_>], events: &[&'a str]) -> Vec<&'a str> {
    let Some((_, line, below)) = top.iter().find(|(name, _, _)| *name == "on") else {
        return Vec::new();
    };
    events
        .iter()
        .copied()
        .filter(|event| names(value(line), event) || below.iter().any(|line| names(line, event)))
        .collect()
}

/// The scalar a key holds, its lines joined by spaces: on the key's own
/// line, or below it, as a folded or literal block (`>-`, `|`) writes it.
fn scalar(line: &str, below: &[&str]) -> String {
    let head = value(line);
    let head = if head.starts_with(['>', '|']) {
        ""
    } else {
        head
    };
    std::iter::once(head)
        .chain(below.iter().map(|line| line.trim()))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Every value a key is given among `lines`: what follows its colon, and the
/// lines below it, as a list writes them, deeper or, under an empty key, at
/// its own depth.
fn key_values<'a>(lines: &[&'a str], key: &str) -> Vec<&'a str> {
    let mut values = Vec::new();
    let mut under: Option<(usize, bool)> = None;
    for &line in lines {
        if let Some((depth, empty)) = under {
            let list_item = empty && indent(line) == depth && line.trim_start().starts_with("- ");
            if indent(line) > depth || list_item {
                values.push(line);
                continue;
            }
        }
        under = None;
        let item = item(line);
        if let Some((_, value)) = key_of(item).filter(|(name, _)| *name == key) {
            values.push(value);
            under = Some((line.len() - item.len(), value.trim().is_empty()));
        }
    }
    values
}

/// The labels a value gives: `a`, `[a, b]` or a list's `- a`, quoted or not.
fn labels(value: &str) -> impl Iterator<Item = &str> {
    value
        .split(|c: char| matches!(c, ',' | '[' | ']') || c.is_whitespace())
        .map(|label| label.trim_matches(['"', '\'']))
        .filter(|label| !label.is_empty() && *label != "-")
}

/// Whether a label names one of GitHub's own runner images.
fn github_image(label: &str) -> bool {
    GITHUB_IMAGES.iter().any(|family| {
        label.strip_prefix(family).is_some_and(|version| {
            !version.is_empty()
                && version
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        })
    })
}

/// Whether an operand is one of GitHub's images in single quotes.
fn quoted_github_image(operand: &str) -> bool {
    operand
        .strip_prefix('\'')
        .and_then(|label| label.strip_suffix('\''))
        .is_some_and(github_image)
}

/// Whether every value the job's matrix can give `key` is one of GitHub's
/// images: the job's `strategy` writes each out, and takes no part of the
/// matrix from an expression, an alias, an anchor, a tag, an explicit key or
/// a flow collection, which could give another. Without a matrix, the key is
/// empty.
fn matrix_gives_github_images(job: &[&str], key: &str) -> bool {
    let valid_key = !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    let Some((_, line, strategy)) = entries(job)
        .into_iter()
        .find(|(name, _, _)| *name == "strategy")
    else {
        return valid_key;
    };
    let written_out = value(line).is_empty()
        && strategy.iter().all(|line| {
            let item = item(line);
            !item.starts_with(['{', '[', '*', '&', '!', '?', '<'])
                && key_of(item).is_none_or(|(name, head)| {
                    !matches!(name, "matrix" | "include") || head.trim().is_empty()
                })
        });
    valid_key
        && written_out
        && key_values(&strategy, key)
            .iter()
            .all(|value| labels(value).all(github_image))
}

/// Whether a job's `runs-on` sends a fork's pull request to GitHub's
/// runners: `${{ FROM_A_FORK && <a fork's runner> || <the others'> }}`. A
/// fork's runner is one of GitHub's images, quoted, or `(matrix.<key> ||
/// '<image>')` where the job's matrix gives `<key>` only GitHub's images: a
/// leg whose `<key>` is empty takes `<image>`, not the others' runner.
fn sends_forks_to_github(runs_on: &str, job: &[&str]) -> bool {
    let runs_on = runs_on
        .trim_matches('"')
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let Some(fork_runner) = runs_on
        .strip_prefix("${{ ")
        .and_then(|expression| expression.strip_suffix(" }}"))
        .and_then(|expression| expression.strip_prefix(FROM_A_FORK))
        .and_then(|rest| rest.strip_prefix(" && "))
    else {
        return false;
    };
    if let Some((matrix, _)) = fork_runner
        .strip_prefix("(matrix.")
        .and_then(|rest| rest.split_once(") || "))
    {
        return matrix.split_once(" || ").is_some_and(|(key, image)| {
            quoted_github_image(image) && matrix_gives_github_images(job, key)
        });
    }
    fork_runner
        .split_once(" || ")
        .is_some_and(|(image, _)| quoted_github_image(image))
}

/// Whether a job's `runs-on` names GitHub's images and nothing else: one or
/// a list, quoted or not, or `${{ matrix.<key> }}` where the job's matrix
/// gives `<key>` only GitHub's images. A leg whose `<key>` is empty has no
/// runner, and does not start.
fn github_runner(runs_on: &str, job: &[&str]) -> bool {
    let runs_on = runs_on.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some(key) = runs_on
        .trim_matches(['"', '\''])
        .strip_prefix("${{ matrix.")
        .and_then(|rest| rest.strip_suffix(" }}"))
    {
        return matrix_gives_github_images(job, key);
    }
    let mut labels = labels(&runs_on).peekable();
    labels.peek().is_some() && labels.all(github_image)
}

/// Why a job of a workflow on an event that brings a fork's code could run
/// that code on a runner other than GitHub's, if it could. `uncaught` is the
/// workflow's event that [`FROM_A_FORK`] does not catch, if it has one.
fn fork_breach(job: &[&str], uncaught: Option<&str>) -> Option<String> {
    let keys = entries(job);
    let key = |name: &str| keys.iter().find(|(key, _, _)| *key == name);
    let breach = if let Some((_, line, below)) = key("runs-on") {
        let runs_on = scalar(line, below);
        if github_runner(&runs_on, job) {
            return None;
        }
        match uncaught {
            Some(event) => format!(
                "can run on a runner other than GitHub's, but the workflow runs on `{event}`, whose forks the check does not catch"
            ),
            None if sends_forks_to_github(&runs_on, job) => return None,
            None => "can run on a runner other than GitHub's, but its `runs-on` does not send a fork's pull request to GitHub's runners".to_string(),
        }
    } else if let Some((_, line, _)) = key("uses") {
        match uncaught {
            Some(event) => format!(
                "calls another workflow, but the workflow runs on `{event}`, whose forks the check does not catch"
            ),
            None if value(line).trim_matches(['"', '\'']).starts_with("./") => return None,
            None => "calls a workflow of another repository, whose runners the check cannot see"
                .to_string(),
        }
    } else {
        "names no runner the check can read".to_string()
    };
    Some(breach)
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

/// The workflow's breaches of the third rule, on an event that can bring a
/// fork's code: a job whose `runs-on` does not show that a fork gets one of
/// GitHub's images, or that calls a workflow the check cannot read on such an
/// event.
fn fork_routing(text: &str) -> Vec<String> {
    let top = top_level(text);
    let checked = named_events(&top, &CHECKED_EVENTS);
    let unchecked = named_events(&top, &UNCHECKED_EVENTS);
    if checked.is_empty() && unchecked.is_empty() {
        return Vec::new();
    }
    let Some((_, _, jobs)) = top.iter().find(|(name, _, _)| *name == "jobs") else {
        return Vec::new();
    };
    entries(jobs)
        .into_iter()
        .filter_map(|(job, _, lines)| {
            fork_breach(&lines, unchecked.first().copied())
                .map(|breach| format!("job `{job}` {breach}"))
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
fn every_pull_request_job_sends_a_fork_to_githubs_runners() {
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
        os: [ubuntu-latest, macos-latest]
        include:
          - os: ubuntu-latest
            runner: runs-on=${{ github.run_id }}/runner=4cpu-linux-x64
    runs-on: ${{ github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name != github.repository && (matrix.os || 'ubuntu-latest') || matrix.runner || matrix.os }}
    steps:
      - run: cargo test
  folded:
    runs-on: >-
      ${{ github.event_name == 'pull_request'
      && github.event.pull_request.head.repo.full_name != github.repository
      && 'ubuntu-latest'
      || format('runs-on={0}/runner=2cpu-linux-x64', github.run_id) }}
    steps:
      - run: cargo doc
  checks:
    strategy:
      matrix:
        os: [ubuntu-latest, macos-latest, windows-latest]
    runs-on: ${{ matrix.os }}
    steps:
    - uses: actions/checkout@v4
  scan:
    runs-on: ubuntu-latest
    permissions:
      contents: read
      security-events: write
    steps:
      - run: gitleaks git .
  reusable:
    uses: ./.github/workflows/reusable.yml
"##;

#[test]
fn the_rules_find_nothing_in_a_workflow_that_keeps_the_policy_and_each_breach_in_one_that_does_not()
{
    for rule in [privileged_triggers, token_grants, fork_routing] {
        assert_eq!(rule(KEPT), Vec::<String>::new());
    }
    let header = "name: breach\n\npermissions:\n  contents: read\n\n";
    let unguarded = "jobs:\n  build:\n    runs-on: runs-on=${{ github.run_id }}/runner=2cpu-linux-x64\n    steps:\n      - run: cargo test\n";
    let says = |breaches: &[&str]| breaches.iter().map(|b| b.to_string()).collect::<Vec<_>>();
    let unsent = |job: &str| {
        format!(
            "job `{job}` can run on a runner other than GitHub's, but its `runs-on` does not send a fork's pull request to GitHub's runners"
        )
    };
    let uncaught = |job: &str| {
        format!(
            "job `{job}` can run on a runner other than GitHub's, but the workflow runs on `pull_request_review`, whose forks the check does not catch"
        )
    };
    let cases: Vec<(String, Rule, Vec<String>)> = vec![
        (
            format!("{header}on: [push, pull_request_target]\n{unguarded}"),
            privileged_triggers,
            says(&["names `pull_request_target`"]),
        ),
        (
            format!("{header}on:\n  workflow_run:\n    workflows: [ci]\n{unguarded}"),
            privileged_triggers,
            says(&["names `workflow_run`"]),
        ),
        (
            format!("name: breach\non: push\n{unguarded}"),
            token_grants,
            says(&["declares no `permissions:` at the top"]),
        ),
        (
            format!(
                "name: breach\non: push\npermissions:\n  contents: write\n  pull-requests: read\n{unguarded}"
            ),
            token_grants,
            says(&["grants `contents: write` at the top"]),
        ),
        (
            format!("name: breach\non: push\npermissions: write-all\n{unguarded}"),
            token_grants,
            says(&[
                "sets `permissions: write-all` at the top",
                "grants `write-all`",
            ]),
        ),
        (
            format!(
                "{header}on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    permissions: write-all\n"
            ),
            token_grants,
            says(&["grants `write-all`"]),
        ),
        // `on` in each of YAML's forms, the event quoted or not
        (
            format!("{header}on:\n  pull_request:\n    branches: [main]\n{unguarded}"),
            fork_routing,
            vec![unsent("build")],
        ),
        (
            format!("{header}on: [\"pull_request\"]\n{unguarded}"),
            fork_routing,
            vec![unsent("build")],
        ),
        (
            format!("{header}on: \"pull_request\"\n{unguarded}"),
            fork_routing,
            vec![unsent("build")],
        ),
        (
            format!("{header}on:\n- pull_request\n{unguarded}"),
            fork_routing,
            vec![unsent("build")],
        ),
        // a workflow another calls runs on its caller's event
        (
            format!("{header}on: workflow_call\n{unguarded}"),
            fork_routing,
            vec![unsent("build")],
        ),
        // no check, folded
        (
            format!(
                "{header}on: pull_request\njobs:\n  build:\n    runs-on: >-\n      runs-on=${{{{ github.run_id }}}}/runner=2cpu-linux-x64\n"
            ),
            fork_routing,
            vec![unsent("build")],
        ),
        // no check, a RunsOn label in its other forms, and one from a variable
        (
            format!(
                "{header}on: pull_request\njobs:\n  slash:\n    runs-on: runs-on/runner=2cpu-linux-x64\n  bare:\n    runs-on: [runs-on, cpu=4]\n  variable:\n    runs-on: ${{{{ vars.LINUX_RUNNER }}}}\n"
            ),
            fork_routing,
            vec![unsent("slash"), unsent("bare"), unsent("variable")],
        ),
        // a list at its key's own depth is that key's: one of GitHub's images,
        // and a step of RunsOn's that is no runner
        (
            format!(
                "{header}on: pull_request\njobs:\n  lint:\n    runs-on:\n    - ubuntu-latest\n    steps:\n    - uses: runs-on/action@v2\n"
            ),
            fork_routing,
            vec![],
        ),
        // a workflow of another repository, and a job with no runner to read
        (
            format!(
                "{header}on: pull_request\njobs:\n  call:\n    uses: octo-org/ci/.github/workflows/build.yml@v1\n  odd:\n    steps:\n      - run: cargo test\n"
            ),
            fork_routing,
            says(&[
                "job `call` calls a workflow of another repository, whose runners the check cannot see",
                "job `odd` names no runner the check can read",
            ]),
        ),
        // a matrix of runners without the check, one of them no image of GitHub's
        (
            KEPT.replace(
                "[ubuntu-latest, macos-latest, windows-latest]",
                "[ubuntu-latest, runs-on/pool=small-x64]",
            ),
            fork_routing,
            vec![unsent("checks")],
        ),
        // no check, a matrix
        (
            KEPT.replace(
                &format!("{FROM_A_FORK} && (matrix.os || 'ubuntu-latest') || "),
                "",
            ),
            fork_routing,
            vec![unsent("matrix")],
        ),
        // the check, turned around: a fork would take the RunsOn runner
        (
            KEPT.replacen(
                "full_name != github.repository",
                "full_name == github.repository",
                1,
            ),
            fork_routing,
            vec![unsent("build")],
        ),
        (
            KEPT.replace(
                "(matrix.os || 'ubuntu-latest') || matrix.runner",
                "(matrix.runner || 'ubuntu-latest') || matrix.os",
            ),
            fork_routing,
            vec![unsent("matrix")],
        ),
        // a fork's runner that is no image of GitHub's
        (
            KEPT.replacen(
                "&& 'ubuntu-latest' ||",
                "&& 'runs-on=1/runner=2cpu-linux-x64' ||",
                1,
            ),
            fork_routing,
            vec![unsent("build")],
        ),
        (
            KEPT.replace(
                "(matrix.os || 'ubuntu-latest')",
                "(matrix.os || 'runs-on=1/runner=2cpu-linux-x64')",
            ),
            fork_routing,
            vec![unsent("matrix")],
        ),
        (
            KEPT.replace(
                "          - os: ubuntu-latest\n",
                "          - os: runs-on=${{ github.run_id }}/runner=2cpu-linux-x64\n",
            ),
            fork_routing,
            vec![unsent("matrix")],
        ),
        (
            KEPT.replace(
                "[ubuntu-latest, macos-latest]",
                "[ubuntu-latest, self-hosted]",
            ),
            fork_routing,
            vec![unsent("matrix")],
        ),
        // a key quoted, or with a space before its colon, is the same key
        (
            KEPT.replace(
                "          - os: ubuntu-latest\n",
                "          - \"os\": runs-on/runner=2cpu-linux-x64\n",
            ),
            fork_routing,
            vec![unsent("matrix")],
        ),
        (
            KEPT.replace(
                "        os: [ubuntu-latest, macos-latest]\n",
                "        os : [ubuntu-latest, self-hosted]\n",
            ),
            fork_routing,
            vec![unsent("matrix")],
        ),
        (
            KEPT.replace(
                "        os: [ubuntu-latest, macos-latest]\n",
                "        os:\n        - ubuntu-latest\n        - runs-on=1/runner=2cpu-linux-x64\n",
            ),
            fork_routing,
            vec![unsent("matrix")],
        ),
        // a matrix leg without `os` would fall through to the RunsOn runner
        (
            KEPT.replace("(matrix.os || 'ubuntu-latest')", "matrix.os"),
            fork_routing,
            vec![unsent("matrix")],
        ),
        // a fork's leg on Linux would take `matrix.runner`
        (
            KEPT.replace(
                "(matrix.os || 'ubuntu-latest')",
                "(matrix.os && matrix.runner || 'ubuntu-latest')",
            ),
            fork_routing,
            vec![unsent("matrix")],
        ),
        // a matrix that takes `os` from an expression or a flow mapping could
        // give it any runner
        (
            KEPT.replace(
                "[ubuntu-latest, macos-latest]",
                "${{ fromJSON(vars.OSES) }}",
            ),
            fork_routing,
            vec![unsent("matrix")],
        ),
        (
            KEPT.replace(
                "          - os: ubuntu-latest\n            runner: runs-on=${{ github.run_id }}/runner=4cpu-linux-x64\n",
                "          - {os: runs-on=${{ github.run_id }}/runner=4cpu-linux-x64}\n",
            ),
            fork_routing,
            vec![unsent("matrix")],
        ),
        (
            format!(
                "{header}on: pull_request\njobs:\n  matrix:\n    strategy:\n      matrix:\n        'include': ${{{{ fromJSON(vars.LEGS) }}}}\n    runs-on: ${{{{ {FROM_A_FORK} && (matrix.os || 'ubuntu-latest') || format('runs-on={{0}}/runner=2cpu-linux-x64', github.run_id) }}}}\n"
            ),
            fork_routing,
            vec![unsent("matrix")],
        ),
        // an event that brings a fork's code, which the check does not catch
        (
            KEPT.replace(
                "  pull_request:\n    branches: [main]\n",
                "  pull_request_review:\n",
            ),
            fork_routing,
            vec![
                uncaught("build"),
                uncaught("matrix"),
                uncaught("folded"),
                "job `reusable` calls another workflow, but the workflow runs on `pull_request_review`, whose forks the check does not catch".to_string(),
            ],
        ),
        (
            format!(
                "{header}on: pull_request_review_comment\njobs:\n  test:\n    uses: ./.github/workflows/ci.yml\n"
            ),
            fork_routing,
            says(&[
                "job `test` calls another workflow, but the workflow runs on `pull_request_review_comment`, whose forks the check does not catch",
            ]),
        ),
    ];
    for (workflow, rule, expected) in cases {
        assert_eq!(rule(&workflow), expected, "{workflow}");
    }
    // A workflow that runs on trusted events alone may name any runner
    // without the check: only a pull request's code can come from a fork.
    let scheduled = format!(
        "{header}on:\n  schedule:\n    - cron: \"43 4 * * *\"\n  workflow_dispatch:\n{unguarded}"
    );
    assert_eq!(fork_routing(&scheduled), Vec::<String>::new());
}
