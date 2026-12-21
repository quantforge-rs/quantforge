//! Holds `.github/workflows/` to the runner policy of `docs/ci.md` ("Runners
//! and untrusted code"): no workflow runs on `pull_request_target` or
//! `workflow_run`, a workflow's token reads unless a job asks for more, and
//! every job of a workflow that can run a fork's code sends a fork's pull
//! request to GitHub's runners. And to its capacity ("Capacity"): every job
//! states how long it may run, every RunsOn runner a workflow names has two
//! vCPUs of Linux, and the page's table states each job's `max-parallel`
//! and `timeout-minutes` as its workflow sets them.
//!
//! The workflows are read line by line, not parsed as YAML: the rules need
//! only the top-level keys, the events `on` names and each job's block. The
//! reader fails closed: an event or a job it cannot read, such as one
//! spelled with an escape that YAML would decode, fails each rule that
//! needs it. The third rule spares only a workflow whose every event it
//! reads as one that runs no fork's code, and a job passes only where its
//! `runs-on` shows that a fork gets one of GitHub's images: a RunsOn label
//! in any of its forms, or a label from a variable, fails it.
//! The crate is packaged without `.github/`, so there these tests skip.

use std::iter::Peekable;
use std::path::Path;
use std::str::CharIndices;

/// The labels of GitHub's own runner images for a public repository, as
/// <https://docs.github.com/en/actions/reference/runners/github-hosted-runners>
/// lists them on 2026-11-16 (its standard runners and `ubuntu-slim`). A label
/// that only looks like one, such as `ubuntu-custom`, can name a self-hosted
/// runner, so an image GitHub adds joins this list before a workflow takes
/// it.
const GITHUB_IMAGES: [&str; 20] = [
    "ubuntu-latest",
    "ubuntu-26.04",
    "ubuntu-24.04",
    "ubuntu-22.04",
    "ubuntu-26.04-arm",
    "ubuntu-24.04-arm",
    "ubuntu-22.04-arm",
    "ubuntu-slim",
    "windows-latest",
    "windows-2025",
    "windows-2025-vs2026",
    "windows-2022",
    "windows-11-arm",
    "windows-11-vs2026-arm",
    "macos-latest",
    "macos-26",
    "macos-15",
    "macos-26-intel",
    "macos-15-intel",
    "xcode-27",
];

/// What a job's `runs-on` asks before it may take another runner, word for
/// word as `docs/ci.md` gives it: whether the run is a pull request from
/// another repository, a fork.
const FROM_A_FORK: &str = "github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name != github.repository";

/// The events that run no fork's code: a push to this repository, a schedule
/// and a dispatch. A workflow on these alone may take any runner. Every other
/// event counts as one that can, so an event joins this list only once a
/// review finds that it runs no fork's code.
const TRUSTED_EVENTS: [&str; 3] = ["push", "schedule", "workflow_dispatch"];

/// The events on which a job may take a runner other than GitHub's if it asks
/// [`FROM_A_FORK`] first: a pull request, and a call from another workflow,
/// which runs on its caller's event. On any other event but a trusted one,
/// `pull_request_review` for one, which runs a fork's code too, the check
/// catches nothing, and every job runs on one of GitHub's images.
const CHECKED_EVENTS: [&str; 2] = ["pull_request", "workflow_call"];

/// The triggers that run with the base repository's secrets and a token that
/// can write, on behalf of a fork's pull request.
const PRIVILEGED_TRIGGERS: [&str; 2] = ["pull_request_target", "workflow_run"];

/// The one RunsOn runner a job may take, as `docs/ci.md` counts each of
/// them against the account's vCPU quotas ("Capacity"): two vCPUs of Linux
/// on x86-64. A larger runner joins this rule only once the page has read
/// the quotas again and holds it.
const RUNS_ON_RUNNER: &str = "2cpu-linux-x64";

/// RunsOn's labels that size a runner without naming one, and the one that
/// takes a runner from a warm pool, whose instances hold vCPUs while they
/// wait: none of them has a place in the page's count.
const SIZING_LABELS: [&str; 4] = ["cpu", "ram", "family", "pool"];

/// The longest a job may run, in minutes, so that a job that hangs gives
/// its runner back long before GitHub's six hours and RunsOn's twelve.
const LONGEST_TIMEOUT: u32 = 120;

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

/// A line without its comment, as YAML reads one ([`scan`]).
fn code(line: &str) -> &str {
    scan(line).0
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

/// Whether what follows a `:` or a `-` separates it as YAML reads one: a
/// space, a tab or the line's end.
fn separates(rest: &str) -> bool {
    rest.is_empty() || rest.starts_with([' ', '\t'])
}

/// Whether a line is a list's: a `-`, then a space, a tab or the line's end.
fn list_item(line: &str) -> bool {
    line.trim_start().strip_prefix('-').is_some_and(separates)
}

/// A line without its indent and, if it is a list's, without its `- `.
fn item(line: &str) -> &str {
    let mut item = line.trim();
    while let Some(rest) = item.strip_prefix('-').filter(|rest| separates(rest)) {
        item = rest.trim_start();
    }
    item
}

/// A key and what follows its colon, if `item` is a mapping's line, as YAML
/// reads one: a quoted key, its colon after it, spaces between or none, or a
/// plain key, its colon followed by a space, a tab or the line's end. A
/// list's `- value` is no key's.
fn key_of(item: &str) -> Option<(&str, &str)> {
    let (key, rest) = match item.chars().next() {
        Some(quote @ ('"' | '\'')) => {
            let end = item[1..].find(quote)? + 1;
            (&item[1..end], &item[end + 1..])
        }
        _ => {
            let colon = item
                .match_indices(':')
                .map(|(at, _)| at)
                .find(|at| separates(&item[at + 1..]))?;
            (item[..colon].trim_end(), &item[colon..])
        }
    };
    Some((key, rest.trim_start().strip_prefix(':')?))
}

/// An entry of a block: its name (a key's, or a list item's value), the line
/// it stands on, and the lines below it.
type Entry<'a> = (&'a str, &'a str, Vec<&'a str>);

/// The entries of a block, each one level below the block's key: a
/// mapping's keys, or a list's items. The lines are without their comments,
/// blank ones left out. A list item at the depth of a key that holds nothing
/// on its own line belongs to that key, as YAML allows.
fn entries<'a>(lines: &[&'a str]) -> Vec<Entry<'a>> {
    let Some(depth) = lines.iter().map(|line| indent(line)).min() else {
        return Vec::new();
    };
    let mut entries: Vec<Entry<'a>> = Vec::new();
    for &line in lines {
        let holds_list = entries
            .last()
            .is_some_and(|(_, head, _)| !list_item(head) && value(head).is_empty());
        if indent(line) == depth && !(list_item(line) && holds_list) {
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

/// The events the workflow's `on` names, in YAML's forms: a scalar or a
/// list, quoted or not, or keys or items of their own below it. What the
/// reader cannot take for an event's name stays as it stands, `*events` for
/// one, an alias, so it counts as an event that can run a fork's code.
/// `None` where the reader finds no `on`, or nothing in it.
fn events<'a>(top: &[Entry<'a>]) -> Option<Vec<&'a str>> {
    let (_, line, below) = top.iter().find(|(name, _, _)| *name == "on")?;
    let events: Vec<&str> = labels(value(line))
        .into_iter()
        .chain(
            entries(below)
                .into_iter()
                .map(|(name, _, _)| name.trim_matches(['"', '\''])),
        )
        .collect();
    (!events.is_empty()).then_some(events)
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

/// Every value a matrix's variable `key` is given among `lines`, under its
/// name in any case, as GitHub reads a matrix's variables: what follows its
/// colon, with the lines below it, deeper or, as a list under an empty key,
/// at its own depth.
fn key_values<'a>(lines: &[&'a str], key: &str) -> Vec<(&'a str, Vec<&'a str>)> {
    let mut values: Vec<(&'a str, Vec<&'a str>)> = Vec::new();
    let mut under: Option<(usize, bool)> = None;
    for &line in lines {
        if let Some((depth, empty)) = under {
            let same_depth_item = empty && indent(line) == depth && list_item(line);
            if indent(line) > depth || same_depth_item {
                if let Some((_, below)) = values.last_mut() {
                    below.push(line);
                }
                continue;
            }
        }
        under = None;
        let item = item(line);
        if let Some((_, value)) = key_of(item).filter(|(name, _)| name.eq_ignore_ascii_case(key)) {
            values.push((value.trim(), Vec::new()));
            under = Some((line.len() - item.len(), value.trim().is_empty()));
        }
    }
    values
}

/// A scalar without the one pair of quotes, of either kind, that YAML may
/// write around it. What is inside stays as written, escapes and all.
fn unquote(scalar: &str) -> &str {
    let scalar = scalar.trim();
    ['"', '\'']
        .into_iter()
        .find_map(|quote| scalar.strip_prefix(quote)?.strip_suffix(quote))
        .unwrap_or(scalar)
}

/// The labels a value gives, each whole, as GitHub reads them: the items of
/// `[a, b]`, or the value as one scalar, a list's `- a` among them, quoted
/// or not. A scalar with a space in it, `'ubuntu-latest windows-latest'`, is
/// one label, not two.
fn labels(value: &str) -> Vec<&str> {
    let value = item(value);
    let labels: Vec<&str> = match value
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
    {
        Some(inner) => inner.split(',').map(unquote).collect(),
        None => vec![unquote(value)],
    };
    labels
        .into_iter()
        .filter(|label| !label.is_empty())
        .collect()
}

/// The labels a key's value gives, as [`labels`] reads them: the value on
/// the key's line, or the items of a list below it. `None` for any other
/// value: a scalar that goes on below its key's line, which YAML joins into
/// one label, or lines below an empty key that are not all a list's.
fn value_labels<'a>(head: &'a str, below: &[&'a str]) -> Option<Vec<&'a str>> {
    match (head, below) {
        ("", below) if below.iter().all(|line| list_item(line)) => {
            Some(below.iter().flat_map(|&line| labels(line)).collect())
        }
        (head, []) => Some(labels(head)),
        _ => None,
    }
}

/// What a value holds as one expression, if it holds one and nothing else:
/// `${{ <expression> }}`, with no `}}` in it before its end. GitHub joins
/// what several expressions give, and any text around them, into one label.
fn expression(value: &str) -> Option<&str> {
    value
        .strip_prefix("${{ ")?
        .strip_suffix(" }}")
        .filter(|inner| !inner.contains("}}"))
}

/// What a job's `runs-on` holds, as YAML reads it: its scalar ([`scalar`]),
/// each run of whitespace folded to one space, and without the one pair of
/// quotes a quoted scalar is written in. Quotes inside that pair, or in a
/// block scalar (`>-`, `|`), are part of the label, and so is a space just
/// inside the pair: `"'${{ matrix.os }}'"` gives `'ubuntu-latest'`, quotes
/// and all.
fn runs_on_scalar(line: &str, below: &[&str]) -> String {
    let folded = scalar(line, below)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if value(line).starts_with(['>', '|']) {
        folded
    } else {
        unquote(&folded).to_string()
    }
}

/// Whether a label names one of GitHub's own runner images.
fn github_image(label: &str) -> bool {
    GITHUB_IMAGES.contains(&label)
}

/// Whether an operand is one of GitHub's images in single quotes.
fn quoted_github_image(operand: &str) -> bool {
    operand
        .strip_prefix('\'')
        .and_then(|label| label.strip_suffix('\''))
        .is_some_and(github_image)
}

/// Whether a key is spelled in ASCII letters, digits, `_` and `-` alone, so
/// that the reader compares it as GitHub does. A quoted key may hold an
/// escape, as `"\u006fs"` does, which YAML reads as `os`, and a letter
/// outside ASCII may match another under a comparison that ignores case.
fn plain_key(key: &str) -> bool {
    !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

/// The key a line holds, if the reader can take the line for a mapping's:
/// no list's item, and a key spelled plainly ([`plain_key`]), quoted or not.
/// A flow collection's `{` on a line of its own holds none, and neither does
/// `"\u0070ermissions"`, which YAML reads as `permissions`.
fn mapping_key(line: &str) -> Option<&str> {
    if list_item(line) {
        return None;
    }
    key_of(item(line))
        .map(|(key, _)| key)
        .filter(|key| plain_key(key))
}

/// Whether the job's matrix gives `key` one of GitHub's images at least, and
/// nothing else: the job's `strategy` writes each value out, spells each key
/// plainly, quoted or not, and takes no part of the matrix from an
/// expression, an alias, an anchor, a tag, an explicit key or a flow
/// collection, which could give another. Each value counts whole
/// ([`value_labels`]). A matrix in which the reader finds no value of `key`,
/// or no matrix, fails, as one it cannot read would.
fn matrix_gives_github_images(job: &[&str], key: &str) -> bool {
    let Some((_, line, strategy)) = entries(job)
        .into_iter()
        .find(|(name, _, _)| *name == "strategy")
    else {
        return false;
    };
    let written_out = value(line).is_empty()
        && strategy.iter().all(|line| {
            let item = item(line);
            !item.starts_with(['{', '[', '*', '&', '!', '?', '<'])
                && key_of(item).is_none_or(|(name, head)| {
                    plain_key(name)
                        && (!matches!(name, "matrix" | "include") || head.trim().is_empty())
                })
        });
    let mut images = Vec::new();
    for (head, below) in key_values(&strategy, key) {
        let Some(labels) = value_labels(head, &below) else {
            return false;
        };
        images.extend(labels);
    }
    written_out && !images.is_empty() && images.into_iter().all(github_image)
}

/// Whether a job's `runs-on`, as [`runs_on_scalar`] reads it, sends a fork's
/// pull request to GitHub's runners: `${{ FROM_A_FORK && <a fork's runner>
/// || <the others'> }}`, one expression and nothing else ([`expression`]). A
/// fork's runner is one of GitHub's images, quoted, or `(matrix.<key> ||
/// '<image>')` where the job's matrix gives `<key>` only GitHub's images: a
/// leg whose `<key>` is empty takes `<image>`, not the others' runner.
fn sends_forks_to_github(runs_on: &str, job: &[&str]) -> bool {
    let Some(fork_runner) = expression(runs_on)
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

/// Whether a job's `runs-on`, the key's `line` and the lines `below` it,
/// names GitHub's images and nothing else: one or a list, quoted or not,
/// each label whole ([`value_labels`]), or `${{ matrix.<key> }}` alone, as
/// [`runs_on_scalar`] reads it, where the job's matrix gives `<key>` only
/// GitHub's images. A leg whose `<key>` is empty has no runner, and does not
/// start.
fn github_runner(line: &str, below: &[&str], job: &[&str]) -> bool {
    let runs_on = runs_on_scalar(line, below);
    if let Some(key) =
        expression(&runs_on).and_then(|expression| expression.strip_prefix("matrix."))
    {
        return matrix_gives_github_images(job, key);
    }
    value_labels(value(line), below)
        .is_some_and(|labels| !labels.is_empty() && labels.into_iter().all(github_image))
}

/// Why a job of a workflow on an event that can bring a fork's code could
/// run that code on a runner other than GitHub's, if it could. `uncaught`
/// says why [`FROM_A_FORK`] cannot vouch for the workflow's jobs, if it
/// cannot: an event it does not catch, or an `on` the reader cannot read.
fn fork_breach(job: &[&str], uncaught: Option<&str>) -> Option<String> {
    let keys = entries(job);
    let key = |name: &str| keys.iter().find(|(key, _, _)| *key == name);
    let breach = if let Some((_, line, below)) = key("runs-on") {
        if github_runner(line, below, job) {
            return None;
        }
        match uncaught {
            Some(why) => format!("can run on a runner other than GitHub's, but {why}"),
            None if sends_forks_to_github(&runs_on_scalar(line, below), job) => return None,
            None => "can run on a runner other than GitHub's, but its `runs-on` does not send a fork's pull request to GitHub's runners".to_string(),
        }
    } else if let Some((_, line, _)) = key("uses") {
        match uncaught {
            Some(why) => format!("calls another workflow, but {why}"),
            None if unquote(value(line)).starts_with("./") => return None,
            None => "calls a workflow of another repository, whose runners the check cannot see"
                .to_string(),
        }
    } else {
        "names no runner the check can read".to_string()
    };
    Some(breach)
}

/// Whether an event's name is spelled as GitHub spells one: lowercase ASCII
/// letters, digits and `_`. A name with an escape, as `"workflow\u005frun"`,
/// which YAML reads as `workflow_run`, in another case, or an alias, is not.
fn plain_event(event: &str) -> bool {
    !event.is_empty()
        && event
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The workflow's jobs that the reader can read, as entries, and why it
/// cannot read the others: no `jobs`, `jobs` or a job written on one line,
/// an entry of `jobs` that holds no key it can read ([`mapping_key`]), such
/// as a flow mapping's `{` on a line of its own, and a job with such an
/// entry among its own keys, as `"\u0070ermissions"` would be.
fn jobs<'a>(top: &[Entry<'a>]) -> (Vec<Entry<'a>>, Vec<String>) {
    let Some((_, line, jobs)) = top.iter().find(|(name, _, _)| *name == "jobs") else {
        return (
            Vec::new(),
            vec!["has no `jobs` the check can read".to_string()],
        );
    };
    if !value(line).is_empty() {
        let breach = "writes its `jobs` on one line, which the check cannot read";
        return (Vec::new(), vec![breach.to_string()]);
    }
    let mut readable = Vec::new();
    let mut breaches = Vec::new();
    for (job, line, lines) in entries(jobs) {
        let breach = if mapping_key(line).is_none() {
            let line = line.trim();
            format!("holds `{line}` among its jobs, which the check cannot read")
        } else if !value(line).is_empty() {
            format!("job `{job}` is written on one line, which the check cannot read")
        } else if let Some((_, key, _)) = entries(&lines)
            .into_iter()
            .find(|(_, key, _)| mapping_key(key).is_none())
        {
            let key = key.trim();
            format!("job `{job}` holds `{key}`, which the check cannot read")
        } else {
            readable.push((job, line, lines));
            continue;
        };
        breaches.push(breach);
    }
    (readable, breaches)
}

/// The workflow's breaches of the first rule: the privileged triggers it
/// names, even in an expression, and an event in its `on` that the reader
/// cannot read, which could be one of them.
fn privileged_triggers(text: &str) -> Vec<String> {
    let mut breaches: Vec<String> = PRIVILEGED_TRIGGERS
        .iter()
        .filter(|trigger| text.lines().map(code).any(|line| names(line, trigger)))
        .map(|trigger| format!("names `{trigger}`"))
        .collect();
    match events(&top_level(text)) {
        None => breaches.push("has no `on` the check can read".to_string()),
        Some(events) => breaches.extend(
            events
                .into_iter()
                .filter(|event| !plain_event(event))
                .map(|event| format!("names an event the check cannot read: `{event}`")),
        ),
    }
    breaches
}

/// Whether a line of a job's `permissions` block grants one scope as the
/// reader can read it: `<scope>: read`, `write` or `none`. A line it cannot
/// read so could grant any, as `"write\u002dall"` alone on its line below
/// the key does, which YAML reads as the key's value.
fn scope_grant(line: &str) -> bool {
    matches!(value(line), "read" | "write" | "none")
}

/// The workflow's breaches of the second rule: a token that may write unless
/// a job asks for more, scope by scope, and jobs the reader cannot read.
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
    let (jobs, unreadable) = jobs(&top);
    breaches.extend(unreadable);
    for (job, _, lines) in jobs {
        let keys = entries(&lines);
        if let Some((_, line, below)) = keys.iter().find(|(key, _, _)| *key == "permissions") {
            match value(line) {
                "" => breaches.extend(below.iter().filter(|line| !scope_grant(line)).map(|line| {
                    let line = line.trim();
                    format!("job `{job}` asks for `{line}`, which the check cannot read")
                })),
                "{}" | "read-all" => {}
                other => breaches.push(format!("job `{job}` sets `permissions: {other}`")),
            }
        }
    }
    if text.lines().map(code).any(|line| names(line, "write-all")) {
        breaches.push("grants `write-all`".to_string());
    }
    breaches
}

/// The workflow's breaches of the third rule, unless each event it runs on
/// is a trusted one: a job whose `runs-on` does not show that a fork gets
/// one of GitHub's images, a job that calls a workflow the check cannot read
/// on such an event, and jobs the reader cannot read.
fn fork_routing(text: &str) -> Vec<String> {
    let top = top_level(text);
    let events = events(&top);
    let untrusted: Vec<&str> = events
        .iter()
        .flatten()
        .copied()
        .filter(|event| !TRUSTED_EVENTS.contains(event))
        .collect();
    let uncaught = match &events {
        None => Some("the check cannot read the workflow's `on`".to_string()),
        Some(_) if untrusted.is_empty() => return Vec::new(),
        Some(_) => untrusted
            .iter()
            .find(|event| !CHECKED_EVENTS.contains(event))
            .map(|event| {
                format!("the workflow runs on `{event}`, which the fork check does not cover")
            }),
    };
    let (jobs, mut breaches) = jobs(&top);
    breaches.extend(jobs.into_iter().filter_map(|(job, _, lines)| {
        fork_breach(&lines, uncaught.as_deref()).map(|breach| format!("job `{job}` {breach}"))
    }));
    breaches
}

/// A whole number of minutes, as a key's value gives one on its own line:
/// digits alone, with no `0` before them, which YAML 1.1 could read as
/// octal, and no lines below them. A quoted number, a block scalar or an
/// expression gives none.
fn minutes(value: &str, below: &[&str]) -> Option<u32> {
    let plain = below.is_empty()
        && !value.starts_with('0')
        && !value.is_empty()
        && value.chars().all(|c| c.is_ascii_digit());
    plain.then(|| value.parse().ok()).flatten()
}

/// The workflow's breaches of the fourth rule: a job that does not state
/// `timeout-minutes` as a whole number of minutes ([`minutes`]), from 1 to
/// [`LONGEST_TIMEOUT`], and jobs the reader cannot read. A job that calls
/// another workflow states none, since GitHub takes none there: the called
/// workflow's jobs state theirs.
fn timeouts(text: &str) -> Vec<String> {
    let top = top_level(text);
    let (jobs, mut breaches) = jobs(&top);
    for (job, _, lines) in jobs {
        let keys = entries(&lines);
        let key = |name: &str| keys.iter().find(|(key, _, _)| *key == name);
        if key("uses").is_some() {
            continue;
        }
        let breach = match key("timeout-minutes") {
            None => "states no `timeout-minutes`".to_string(),
            Some((_, line, below)) => match minutes(value(line), below) {
                Some(minutes) if (1..=LONGEST_TIMEOUT).contains(&minutes) => continue,
                _ => format!(
                    "sets `timeout-minutes: {}`, not a whole number of minutes from 1 to {LONGEST_TIMEOUT}",
                    value(line)
                ),
            },
        };
        breaches.push(format!("job `{job}` {breach}"));
    }
    breaches
}

/// The RunsOn labels a line sets, as `key=value` pairs, in each of the
/// forms a label takes (`runs-on=…/runner=…`, `runs-on/runner=…`, or a
/// list's item): each key `runner` or one of [`SIZING_LABELS`], where no
/// letter, digit, `_`, `-` or `.` comes before it, and its value what
/// follows the `=` up to a `/`, a comma, a quote, a `]` or a `}` that
/// closes a list or a mapping, a space or the line's end. A value from an
/// expression, such as `runner=${{ matrix.size }}`, is cut at its first
/// space: `${{`.
fn runs_on_labels(line: &str) -> Vec<(&'static str, &str)> {
    let mut labels = Vec::new();
    for key in std::iter::once("runner").chain(SIZING_LABELS) {
        let label = format!("{key}=");
        for (at, _) in line.match_indices(&label) {
            let before = line[..at].chars().next_back();
            if before.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.')) {
                continue;
            }
            let rest = &line[at + label.len()..];
            let end = rest
                .find(|c: char| {
                    matches!(c, '/' | ',' | '\'' | '"' | ']' | '}') || c.is_whitespace()
                })
                .unwrap_or(rest.len());
            labels.push((key, &rest[..end]));
        }
    }
    labels
}

/// The depth below which a line's block scalar (`|`, `>`) goes on, if the
/// line opens one: its key's column, or the column of a list's `-` whose
/// item is the scalar, with an anchor (`&a`) or a tag (`!!str`) before its
/// indicator or not. YAML takes each line below that is deeper, or blank,
/// for the scalar's text.
fn block_scalar(line: &str) -> Option<usize> {
    let item = item(line);
    let (depth, mut value) = match key_of(item) {
        Some((_, value)) => (line.len() - item.len(), value.trim()),
        None => (indent(line), item),
    };
    while let Some(property) = value.strip_prefix(['&', '!']) {
        value = property
            .split_once([' ', '\t'])
            .map_or("", |(_, rest)| rest.trim_start());
    }
    value.starts_with(['|', '>']).then_some(depth)
}

/// The character a double-quoted scalar's escape stands for, read after
/// its `\`: one of YAML's escapes, or `None` for any other, and for an
/// escape that the line ends inside.
fn escape(chars: &mut Peekable<CharIndices<'_>>) -> Option<char> {
    let (_, c) = chars.next()?;
    let digits = match c {
        'x' => 2,
        'u' => 4,
        'U' => 8,
        _ => {
            let code = match c {
                '0' => 0,
                'a' => 7,
                'b' => 8,
                't' | '\t' => 9,
                'n' => 10,
                'v' => 11,
                'f' => 12,
                'r' => 13,
                'e' => 27,
                ' ' | '"' | '/' | '\\' => u32::from(c),
                'N' => 0x85,
                '_' => 0xa0,
                'L' => 0x2028,
                'P' => 0x2029,
                _ => return None,
            };
            return char::from_u32(code);
        }
    };
    let mut code = 0;
    for _ in 0..digits {
        let (_, digit) = chars.next_if(|&(_, c)| c.is_ascii_hexdigit())?;
        code = code * 16 + digit.to_digit(16)?;
    }
    char::from_u32(code)
}

/// Whether `next`, the character after an indicator or a node's property,
/// ends it as YAML reads one: a space, a tab or the line's end, or within a
/// flow collection one of its indicators.
fn ends(next: Option<char>, flow: usize) -> bool {
    next.is_none_or(|next| {
        matches!(next, ' ' | '\t') || flow > 0 && matches!(next, ',' | '[' | ']' | '{' | '}')
    })
}

/// A line as YAML reads it: without its comment, and its text before the
/// comment with each escape in double quotes decoded, so that
/// `"runner\u003d4cpu-linux-x64"` names the runner it spells, and `''` in
/// single quotes read as one `'`. A quote opens a quoted scalar only where
/// a node starts: first on the line or after a document's `---`, after a
/// key's `:`, a list's `-` or a `?`, after a flow collection's `[`, `{` or
/// `,`, or after an anchor (`&a`) or a tag (`!!str`). In a plain scalar, as
/// in `run: echo -- "\q"`, quotes and backslashes are its text. A `#` at
/// the line's start or after a space starts a comment outside quoted
/// scalars alone, so that `run: "echo \" # heading\""` has none. The text
/// is instead what the reader cannot read so: an escape YAML does not
/// define, or a quoted scalar or a flow collection that goes on below its
/// line, whose next lines the reader would take one by one.
fn scan(line: &str) -> (&str, Result<String, &'static str>) {
    const GOES_ON: &str = "a quoted scalar that goes on below its line";
    let mut text = String::new();
    let mut unreadable = None;
    let mut quote = None;
    // Whether a node may start here, whether a plain scalar is being read,
    // and how many flow collections are open.
    let mut node = true;
    let mut plain = false;
    let mut flow = 0;
    let mut after_space = true;
    let mut end = line.len();
    let mut chars = line.char_indices().peekable();
    if line.strip_prefix("---").is_some_and(separates) {
        text.push_str("---");
        chars.nth(2);
    }
    while let Some((at, c)) = chars.next() {
        let separated = ends(chars.peek().map(|&(_, next)| next), flow);
        match quote {
            Some('"') if c == '\\' => {
                match escape(&mut chars) {
                    Some(c) => text.push(c),
                    None => {
                        unreadable = unreadable.or(Some(match chars.peek() {
                            None => GOES_ON,
                            Some(_) => "an escape in double quotes that YAML does not define",
                        }));
                    }
                }
                continue;
            }
            Some(open) if c == open => {
                // `''` stands for one `'` inside single quotes
                if open == '"' || chars.next_if(|&(_, next)| next == '\'').is_none() {
                    quote = None;
                }
            }
            Some(_) => {}
            None if c == '#' && after_space => {
                end = at;
                break;
            }
            // a plain scalar goes on to a key's `:` and, in a flow
            // collection, to a `,` or the collection's end
            None if plain => match c {
                ':' if separated => {
                    plain = false;
                    node = true;
                }
                ',' if flow > 0 => {
                    plain = false;
                    node = true;
                }
                ']' | '}' if flow > 0 => {
                    plain = false;
                    flow -= 1;
                }
                _ => {}
            },
            None if matches!(c, ' ' | '\t') => {}
            None if node => match c {
                '"' | '\'' => {
                    quote = Some(c);
                    node = false;
                }
                '[' | '{' => flow += 1,
                '-' | '?' | ':' if separated => {}
                ',' if flow > 0 => {}
                ']' | '}' if flow > 0 => {
                    flow -= 1;
                    node = false;
                }
                // an anchor or a tag, before the node it names
                '&' | '!' => {
                    text.push(c);
                    while let Some((_, c)) = chars.next_if(|&(_, next)| !ends(Some(next), flow)) {
                        text.push(c);
                    }
                    after_space = false;
                    continue;
                }
                _ => {
                    plain = true;
                    node = false;
                }
            },
            // after a quoted scalar or a flow collection
            None => match c {
                ':' => node = true,
                ',' if flow > 0 => node = true,
                ']' | '}' if flow > 0 => flow -= 1,
                _ => {}
            },
        }
        after_space = matches!(c, ' ' | '\t');
        text.push(c);
    }
    if quote.is_some() {
        unreadable = unreadable.or(Some(GOES_ON));
    } else if flow > 0 {
        unreadable = unreadable.or(Some("a flow collection that goes on below its line"));
    }
    (line[..end].trim_end(), unreadable.map_or(Ok(text), Err))
}

/// The workflow's breaches of the fifth rule, anywhere outside a comment, in
/// a `runs-on` or in a matrix one reads: a RunsOn runner other than
/// [`RUNS_ON_RUNNER`], a runner sized by a label rather than named, and a
/// runner taken from a pool ([`runs_on_labels`]). A runner the check cannot
/// read, one from an expression among them, counts as another. Each line
/// counts as YAML reads it: a block scalar's text ([`block_scalar`]) whole,
/// since YAML takes its `#` for text, and any other line without its
/// comment and with its quoted scalars decoded ([`scan`]). A line the
/// reader cannot decode is a breach of its own.
fn runner_sizes(text: &str) -> Vec<String> {
    let mut breaches = Vec::new();
    let mut block = None;
    for line in text.lines() {
        let line = match block {
            Some(depth) if line.trim().is_empty() || indent(line) > depth => line.to_string(),
            _ => {
                let (code, decoded) = scan(line);
                block = block_scalar(code);
                match decoded {
                    Ok(decoded) => decoded,
                    Err(unreadable) => {
                        let code = code.trim();
                        breaches.push(format!(
                            "writes {unreadable}, which the check cannot read: `{code}`"
                        ));
                        continue;
                    }
                }
            }
        };
        for (key, value) in runs_on_labels(&line) {
            let named =
                !value.is_empty() && value.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
            breaches.push(match key {
                "runner" if value == RUNS_ON_RUNNER => continue,
                "runner" if named => {
                    format!("names the RunsOn runner `{value}`, not `{RUNS_ON_RUNNER}`")
                }
                "runner" => {
                    format!("names a RunsOn runner the check cannot read: `runner={value}`")
                }
                "pool" => format!("takes a RunsOn runner from a pool: `pool={value}`"),
                _ => format!("sizes a RunsOn runner by a label: `{key}={value}`"),
            });
        }
    }
    breaches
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

#[test]
fn every_job_states_how_long_it_may_run_in_whole_minutes() {
    let breaches = breaches(timeouts);
    assert!(breaches.is_empty(), "{}", breaches.join("\n"));
}

#[test]
fn every_runs_on_runner_a_workflow_names_has_two_vcpus_of_linux() {
    let breaches = breaches(runner_sizes);
    assert!(breaches.is_empty(), "{}", breaches.join("\n"));
}

/// The rows of a table of `docs/ci.md` marked `<!-- begin: name -->` and
/// `<!-- end: name -->`, after its header and separator, cell by cell. No
/// cell of these tables holds a `|`.
fn page_rows(page: &str, name: &str) -> Vec<Vec<String>> {
    let lines: Vec<&str> = page.lines().collect();
    let marker = |kind: &str| {
        let marker = format!("<!-- {kind}: {name} -->");
        let found: Vec<usize> = (0..lines.len())
            .filter(|at| lines[*at].trim() == marker)
            .collect();
        assert_eq!(found.len(), 1, "docs/ci.md has one {marker}");
        found[0]
    };
    lines[marker("begin") + 3..marker("end")]
        .iter()
        .map(|row| {
            row.trim()
                .trim_matches('|')
                .split('|')
                .map(|cell| cell.trim().to_string())
                .collect()
        })
        .collect()
}

#[test]
fn the_capacity_table_states_each_jobs_cap_and_timeout_as_its_workflow_sets_them() {
    let Some(workflows) = workflows() else {
        return;
    };
    let page = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("docs")
            .join("ci.md"),
    )
    .expect("docs/ci.md");
    // Each job of each workflow, with its `max-parallel` and its
    // `timeout-minutes` as written, or `none`.
    let mut set = Vec::new();
    for (name, text) in &workflows {
        let top = top_level(text);
        let (jobs, unreadable) = jobs(&top);
        assert!(unreadable.is_empty(), "{name}: {unreadable:?}");
        for (job, _, lines) in jobs {
            let keys = entries(&lines);
            let written = |entries: &[Entry<'_>], key: &str| {
                entries
                    .iter()
                    .find(|(name, _, _)| *name == key)
                    .map_or("none".to_string(), |(_, line, _)| value(line).to_string())
            };
            let cap = keys
                .iter()
                .find(|(key, _, _)| *key == "strategy")
                .map_or("none".to_string(), |(_, _, strategy)| {
                    written(&entries(strategy), "max-parallel")
                });
            set.push((
                name.clone(),
                job.to_string(),
                cap,
                written(&keys, "timeout-minutes"),
            ));
        }
    }
    let mut listed: Vec<(String, String, String, String)> = page_rows(&page, "capacity")
        .into_iter()
        .map(|row| {
            let [workflow, job, _, cap, _, timeout] = row.as_slice() else {
                panic!("a row of a workflow, a job, its runners, its cap, its longest run and its timeout, not {row:?}");
            };
            let quoted = |cell: &str| cell.trim_matches('`').to_string();
            (quoted(workflow), quoted(job), cap.clone(), timeout.clone())
        })
        .collect();
    set.sort();
    listed.sort();
    assert_eq!(listed, set, "docs/ci.md's capacity table and the workflows");
}

/// The policy `docs/ci.md` prescribes, kept: the five rules find nothing.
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
    timeout-minutes: 30
    runs-on: ${{ github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name != github.repository && 'ubuntu-latest' || format('runs-on={0}/runner=2cpu-linux-x64', github.run_id) }}
    steps:
      - run: "echo a # in quotes starts no comment"
  matrix:
    timeout-minutes: 120 # the longest a job may run
    strategy:
      max-parallel: 1
      matrix:
        os: [ubuntu-latest, macos-latest]
        include:
          - os: ubuntu-latest
            runner: runs-on=${{ github.run_id }}/runner=2cpu-linux-x64
    runs-on: ${{ github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name != github.repository && (matrix.os || 'ubuntu-latest') || matrix.runner || matrix.os }}
    steps:
      # runner=4cpu-linux-x64 in a comment names no runner, and neither
      # does a command's flag
      - run: cargo test --runner=any
  folded:
    timeout-minutes: 1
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
    timeout-minutes: 60
    steps:
    - uses: actions/checkout@v4
  scan:
    runs-on: ubuntu-latest
    timeout-minutes: 15
    permissions:
      contents: read
      security-events: write
    steps:
      - run: gitleaks git .
      - run: printf "%s\n" "a plain scalar's \q is its text"
      - run: "printf 'hello\\n'"
      - run: echo -- "\q"
      - run: "echo \" # heading\""
      - run: |
          printf '%s\n' \
            "a block scalar's \q and # are its text" > report.txt
  reusable:
    uses: ./.github/workflows/reusable.yml
"##;

#[test]
fn the_rules_find_nothing_in_a_workflow_that_keeps_the_policy_and_each_breach_in_one_that_does_not()
{
    let rules: [Rule; 5] = [
        privileged_triggers,
        token_grants,
        fork_routing,
        timeouts,
        runner_sizes,
    ];
    for rule in rules {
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
    let uncovered = |job: &str, event: &str| {
        format!(
            "job `{job}` can run on a runner other than GitHub's, but the workflow runs on `{event}`, which the fork check does not cover"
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
        // a name counts after a `#` that double quotes hold, behind an
        // escaped quote
        (
            format!("{header}on: [push, \"x\\\" #\", pull_request_target]\n{unguarded}"),
            privileged_triggers,
            says(&[
                "names `pull_request_target`",
                "names an event the check cannot read: `x\\\" #`",
            ]),
        ),
        // an event the reader cannot read could be one of them: one with an
        // escape, as a scalar or a key, in another case, or from an alias,
        // and an `on` the reader cannot find
        (
            format!("{header}on: \"pull\\u005frequest\\u005ftarget\"\n{unguarded}"),
            privileged_triggers,
            says(&["names an event the check cannot read: `pull\\u005frequest\\u005ftarget`"]),
        ),
        (
            format!("{header}on:\n  \"workflow\\u005frun\":\n    workflows: [ci]\n{unguarded}"),
            privileged_triggers,
            says(&["names an event the check cannot read: `workflow\\u005frun`"]),
        ),
        (
            format!("{header}on: [push, PULL_REQUEST_TARGET]\n{unguarded}"),
            privileged_triggers,
            says(&["names an event the check cannot read: `PULL_REQUEST_TARGET`"]),
        ),
        (
            format!(
                "name: &trigger \"workflow\\u005frun\"\n\npermissions:\n  contents: read\n\non: *trigger\n{unguarded}"
            ),
            privileged_triggers,
            says(&["names an event the check cannot read: `*trigger`"]),
        ),
        (
            format!(
                "name: &trigger on\n\npermissions:\n  contents: read\n\n*trigger : push\n{unguarded}"
            ),
            privileged_triggers,
            says(&["has no `on` the check can read"]),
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
        // a job asks for more scope by scope: a one-word grant but
        // `read-all` or `{}` fails, `write-all` spelled with an escape too,
        // and so do jobs the reader cannot read
        (
            format!(
                "{header}on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    permissions: write-all\n"
            ),
            token_grants,
            says(&["job `build` sets `permissions: write-all`", "grants `write-all`"]),
        ),
        (
            format!(
                "{header}on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    permissions: \"write\\u002dall\"\n  lint:\n    runs-on: ubuntu-latest\n    permissions: read-all\n"
            ),
            token_grants,
            says(&["job `build` sets `permissions: \"write\\u002dall\"`"]),
        ),
        (
            format!(
                "{header}on: push\njobs: {{build: {{runs-on: ubuntu-latest, permissions: \"write\\u002dall\"}}}}\n"
            ),
            token_grants,
            says(&["writes its `jobs` on one line, which the check cannot read"]),
        ),
        // nor can it read a job whose key YAML would decode, jobs written as
        // a flow mapping or a list, or a grant alone on its line below a
        // job's `permissions:`, while a key or a scope quoted plainly reads
        (
            format!(
                "{header}on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    \"\\u0070ermissions\": \"write\\u002dall\"\n"
            ),
            token_grants,
            says(&[
                "job `build` holds `\"\\u0070ermissions\": \"write\\u002dall\"`, which the check cannot read",
            ]),
        ),
        (
            format!(
                "{header}on: push\njobs:\n  {{\n    build: {{\n      runs-on: ubuntu-latest,\n      permissions: \"write\\u002dall\"\n    }}\n  }}\n"
            ),
            token_grants,
            says(&[
                "holds `{` among its jobs, which the check cannot read",
                "holds `}` among its jobs, which the check cannot read",
            ]),
        ),
        (
            format!("{header}on: push\njobs:\n  - build:\n      runs-on: ubuntu-latest\n"),
            token_grants,
            says(&["holds `- build:` among its jobs, which the check cannot read"]),
        ),
        (
            format!(
                "{header}on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n    permissions:\n      \"write\\u002dall\"\n"
            ),
            token_grants,
            says(&["job `build` asks for `\"write\\u002dall\"`, which the check cannot read"]),
        ),
        (
            format!(
                "{header}on: push\njobs:\n  \"build\":\n    runs-on: ubuntu-latest\n    \"permissions\":\n      contents: read\n      actions: none\n      'security-events': write\n"
            ),
            token_grants,
            vec![],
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
        // each label counts whole, as GitHub reads it: a scalar with a space
        // in it, quoted or not, one quoted twice over, or one that goes on
        // below its key's line, is one label, and no image's, and an empty
        // `runs-on` names none, while `[ubuntu-latest]` and `'ubuntu-latest'`
        // are one of GitHub's images
        (
            format!(
                "{header}on: pull_request\njobs:\n  build:\n    runs-on: 'ubuntu-latest windows-latest'\n  test:\n    runs-on: ubuntu-latest windows-latest\n  lint:\n    runs-on: \"'ubuntu-latest'\"\n  docs:\n    runs-on:\n      ubuntu-latest\n      windows-latest\n  empty:\n    runs-on:\n"
            ),
            fork_routing,
            vec![
                unsent("build"),
                unsent("test"),
                unsent("lint"),
                unsent("docs"),
                unsent("empty"),
            ],
        ),
        (
            format!(
                "{header}on: pull_request\njobs:\n  lint:\n    runs-on: [ubuntu-latest]\n  docs:\n    runs-on: 'ubuntu-latest'\n"
            ),
            fork_routing,
            vec![],
        ),
        (
            KEPT.replace(
                "        os: [ubuntu-latest, macos-latest, windows-latest]\n",
                "        os: ['ubuntu-latest windows-latest']\n",
            ),
            fork_routing,
            vec![unsent("checks")],
        ),
        (
            KEPT.replace(
                "        os: [ubuntu-latest, macos-latest]\n",
                "        os: ubuntu-latest\n          windows-latest\n",
            ),
            fork_routing,
            vec![unsent("matrix")],
        ),
        // the check is all a `runs-on` holds: GitHub joins what a second
        // `${{ }}` gives to the first's, so a fork could get
        // `ubuntu-latest-custom`, in either of the check's forms
        (
            KEPT.replace(
                "github.run_id) }}\n    steps:\n      - run: \"echo",
                "github.run_id) }}${{ '-custom' }}\n    steps:\n      - run: \"echo",
            ),
            fork_routing,
            vec![unsent("build")],
        ),
        (
            KEPT.replace(
                "|| matrix.runner || matrix.os }}\n",
                "|| matrix.runner || matrix.os }}${{ '-custom' }}\n",
            ),
            fork_routing,
            vec![unsent("matrix")],
        ),
        // only a quoted scalar's own pair of quotes comes off, as YAML reads
        // it: a pair inside it, a space just inside it, or a pair in a block
        // scalar stays part of the label, so a fork would get
        // `'ubuntu-latest'`, quotes and all, and a `uses` quoted twice over
        // names no workflow of this repository, while the expression, the
        // check and a local `uses`, in either kind of quotes, keep the policy
        (
            KEPT.replace(
                "    runs-on: ${{ matrix.os }}\n",
                "    runs-on: \"'${{ matrix.os }}'\"\n",
            ),
            fork_routing,
            vec![unsent("checks")],
        ),
        (
            KEPT.replace(
                "    runs-on: ${{ matrix.os }}\n",
                "    runs-on: \" ${{ matrix.os }}\"\n",
            ),
            fork_routing,
            vec![unsent("checks")],
        ),
        (
            KEPT.replace(
                "    runs-on: ${{ matrix.os }}\n",
                "    runs-on: >-\n      '${{ matrix.os }}'\n",
            ),
            fork_routing,
            vec![unsent("checks")],
        ),
        (
            KEPT.replace(
                "      ${{ github.event_name == 'pull_request'\n",
                "      \"${{ github.event_name == 'pull_request'\n",
            )
            .replace(
                "github.run_id) }}\n    steps:\n      - run: cargo doc",
                "github.run_id) }}\"\n    steps:\n      - run: cargo doc",
            ),
            fork_routing,
            vec![unsent("folded")],
        ),
        (
            KEPT.replace(
                "    uses: ./.github/workflows/reusable.yml\n",
                "    uses: \"'./.github/workflows/reusable.yml'\"\n",
            ),
            fork_routing,
            says(&[
                "job `reusable` calls a workflow of another repository, whose runners the check cannot see",
            ]),
        ),
        (
            KEPT.replace(
                "    runs-on: ${{ matrix.os }}\n",
                "    runs-on: \"${{ matrix.os }}\"\n",
            )
            .replace(
                "    runs-on: ${{ github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name != github.repository && 'ubuntu-latest'",
                "    runs-on: \"${{ github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name != github.repository && 'ubuntu-latest'",
            )
            .replace(
                "github.run_id) }}\n    steps:\n      - run: \"echo",
                "github.run_id) }}\"\n    steps:\n      - run: \"echo",
            )
            .replace(
                "    uses: ./.github/workflows/reusable.yml\n",
                "    uses: \"./.github/workflows/reusable.yml\"\n",
            ),
            fork_routing,
            vec![],
        ),
        (
            KEPT.replace(
                "    runs-on: ${{ matrix.os }}\n",
                "    runs-on: '${{ matrix.os }}'\n",
            )
            .replace(
                "    uses: ./.github/workflows/reusable.yml\n",
                "    uses: './.github/workflows/reusable.yml'\n",
            ),
            fork_routing,
            vec![],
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
                "          - os: ubuntu-latest\n            runner: runs-on=${{ github.run_id }}/runner=2cpu-linux-x64\n",
                "          - {os: runs-on=${{ github.run_id }}/runner=2cpu-linux-x64}\n",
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
                uncovered("build", "pull_request_review"),
                uncovered("matrix", "pull_request_review"),
                uncovered("folded", "pull_request_review"),
                "job `reusable` calls another workflow, but the workflow runs on `pull_request_review`, which the fork check does not cover".to_string(),
            ],
        ),
        (
            format!(
                "{header}on: pull_request_review_comment\njobs:\n  test:\n    uses: ./.github/workflows/ci.yml\n"
            ),
            fork_routing,
            says(&[
                "job `test` calls another workflow, but the workflow runs on `pull_request_review_comment`, which the fork check does not cover",
            ]),
        ),
        // events the reader cannot read count as ones that bring a fork's
        // code: an alias, and an `on` an alias names
        (
            KEPT.replace("name: kept\n", "name: &events pull_request\n")
                .replace(
                    "on:\n  pull_request:\n    branches: [main]\n  push:\n    branches: [main]\n",
                    "on: *events\n",
                ),
            fork_routing,
            vec![
                uncovered("build", "*events"),
                uncovered("matrix", "*events"),
                uncovered("folded", "*events"),
                "job `reusable` calls another workflow, but the workflow runs on `*events`, which the fork check does not cover".to_string(),
            ],
        ),
        (
            format!("name: &trigger on\n\npermissions:\n  contents: read\n\n*trigger : pull_request\n{unguarded}"),
            fork_routing,
            says(&[
                "job `build` can run on a runner other than GitHub's, but the check cannot read the workflow's `on`",
            ]),
        ),
        // jobs the reader cannot read
        (
            format!("{header}on: pull_request\njobs: {{build: {{runs-on: runs-on/pool=small-x64}}}}\n"),
            fork_routing,
            says(&["writes its `jobs` on one line, which the check cannot read"]),
        ),
        (
            format!("{header}on: pull_request\njobs:\n  build: {{runs-on: runs-on/pool=small-x64}}\n  lint:\n    runs-on: ubuntu-latest\n"),
            fork_routing,
            says(&["job `build` is written on one line, which the check cannot read"]),
        ),
        (
            format!("{header}on: pull_request\njobs:\n  build:\n    \"\\u0072uns-on\": self-hosted\n"),
            fork_routing,
            says(&["job `build` holds `\"\\u0072uns-on\": self-hosted`, which the check cannot read"]),
        ),
        (
            "name: &work jobs\n\npermissions:\n  contents: read\n\non: pull_request\n*work :\n  build:\n    runs-on: runs-on/pool=small-x64\n".to_string(),
            fork_routing,
            says(&["has no `jobs` the check can read"]),
        ),
        // a label that only looks like one of GitHub's images
        (
            format!("{header}on: pull_request\njobs:\n  build:\n    runs-on: ubuntu-custom\n"),
            fork_routing,
            vec![unsent("build")],
        ),
        (
            KEPT.replacen("&& 'ubuntu-latest' ||", "&& 'ubuntu-custom' ||", 1),
            fork_routing,
            vec![unsent("build")],
        ),
        (
            KEPT.replace(
                "[ubuntu-latest, macos-latest, windows-latest]",
                "[ubuntu-latest, macos-custom]",
            ),
            fork_routing,
            vec![unsent("checks")],
        ),
        // a matrix's variable in another case is the same variable, guarded
        // or not
        (
            KEPT.replace(
                "        os: [ubuntu-latest, macos-latest, windows-latest]\n",
                "        OS: [ubuntu-latest, runs-on/pool=small-x64]\n",
            ),
            fork_routing,
            vec![unsent("checks")],
        ),
        (
            KEPT.replace(
                "        os: [ubuntu-latest, macos-latest]\n",
                "        OS: [ubuntu-latest, runs-on/pool=small-x64]\n",
            ),
            fork_routing,
            vec![unsent("matrix")],
        ),
        // a tab separates a key's colon from its value as a space does
        (
            KEPT.replace(
                "        os: [ubuntu-latest, macos-latest, windows-latest]\n",
                "        os:\t[ubuntu-latest, runs-on/pool=small-x64]\n",
            ),
            fork_routing,
            vec![unsent("checks")],
        ),
        // a key with an escape, which YAML reads as `os`, guarded or not, or
        // with a letter outside ASCII, is one the reader cannot compare
        (
            KEPT.replace(
                "        os: [ubuntu-latest, macos-latest, windows-latest]\n",
                "        os: [ubuntu-latest]\n        include:\n          - \"\\u006fs\": self-hosted\n",
            ),
            fork_routing,
            vec![unsent("checks")],
        ),
        (
            KEPT.replace(
                "          - os: ubuntu-latest\n",
                "          - \"\\u006fs\": self-hosted\n",
            ),
            fork_routing,
            vec![unsent("matrix")],
        ),
        (
            KEPT.replace(
                "        os: [ubuntu-latest, macos-latest, windows-latest]\n",
                "        os: [ubuntu-latest]\n        include:\n          - oſ: self-hosted\n",
            ),
            fork_routing,
            vec![unsent("checks")],
        ),
        // a matrix that gives its variable no value the reader can find
        (
            KEPT.replace(
                "        os: [ubuntu-latest, macos-latest, windows-latest]\n",
                "        python: ['3.11', '3.15']\n",
            ),
            fork_routing,
            vec![unsent("checks")],
        ),
        (
            format!("{header}on: pull_request\njobs:\n  build:\n    runs-on: ${{{{ matrix.os }}}}\n"),
            fork_routing,
            vec![unsent("build")],
        ),
        // each of a list's items at the depth of `on` is an event, a tab
        // after its `-` or quotes around it as good as a space or none; an
        // `on` that names none is one the reader cannot read
        (
            format!("{header}on:\n- push\n- pull_request\n{unguarded}"),
            fork_routing,
            vec![unsent("build")],
        ),
        (
            format!("{header}on:\n-\tpush\n- \"workflow_dispatch\"\n{unguarded}"),
            fork_routing,
            vec![],
        ),
        (
            format!("{header}on: []\n{unguarded}"),
            fork_routing,
            says(&[
                "job `build` can run on a runner other than GitHub's, but the check cannot read the workflow's `on`",
            ]),
        ),
        // GitHub's images written in each of those ways keep the policy, a
        // plain key in quotes among them, and so does an `include` entry
        // without an `os`: a fork's leg without one takes `'ubuntu-latest'`
        (
            KEPT.replace(
                "        os: [ubuntu-latest, macos-latest, windows-latest]\n",
                "        OS:\t[ubuntu-latest, windows-11-arm, xcode-27]\n",
            ),
            fork_routing,
            vec![],
        ),
        (
            KEPT.replace(
                "        os: [ubuntu-latest, macos-latest, windows-latest]\n",
                "        'os': [ubuntu-latest, macos-latest]\n        include:\n          - \"os\": windows-latest\n",
            ),
            fork_routing,
            vec![],
        ),
        (
            KEPT.replace(
                "        os: [ubuntu-latest, macos-latest]\n",
                "        os:\n        -\tubuntu-24.04-arm\n        -\tmacos-15-intel\n",
            ),
            fork_routing,
            vec![],
        ),
        (
            KEPT.replace(
                "          - os: ubuntu-latest\n            runner: ",
                "          - runner: ",
            ),
            fork_routing,
            vec![],
        ),
    ];
    for (workflow, rule, expected) in cases {
        assert_ne!(
            workflow, KEPT,
            "a case that leaves KEPT as it is tests nothing"
        );
        assert_eq!(rule(&workflow), expected, "{workflow}");
    }
    // A workflow that runs on trusted events alone may name any runner
    // without the check: only a pull request's code can come from a fork.
    let scheduled = format!(
        "{header}on:\n  schedule:\n    - cron: \"43 4 * * *\"\n  workflow_dispatch:\n{unguarded}"
    );
    assert_eq!(fork_routing(&scheduled), Vec::<String>::new());
}

#[test]
fn the_capacity_rules_find_each_breach_in_a_workflow_that_has_one() {
    let says = |breaches: &[&str]| breaches.iter().map(|b| b.to_string()).collect::<Vec<_>>();
    let build_lasts = |minutes: &str| {
        KEPT.replace(
            "  build:\n    timeout-minutes: 30\n",
            &format!("  build:\n    timeout-minutes: {minutes}\n"),
        )
    };
    let not_whole = |minutes: &str| {
        format!(
            "job `build` sets `timeout-minutes: {minutes}`, not a whole number of minutes from 1 to 120"
        )
    };
    let build_takes = |runner: &str| {
        KEPT.replace(
            "format('runs-on={0}/runner=2cpu-linux-x64', github.run_id) }}\n    steps:\n      - run: \"echo",
            &format!("format('runs-on={{0}}/{runner}', github.run_id) }}}}\n    steps:\n      - run: \"echo"),
        )
    };
    let leg_takes = |runner: &str| {
        KEPT.replace(
            "            runner: runs-on=${{ github.run_id }}/runner=2cpu-linux-x64\n",
            &format!("            runner: runs-on=${{{{ github.run_id }}}}/{runner}\n"),
        )
    };
    let scheduled = |runs_on: &str| {
        format!(
            "name: nightly\n\non:\n  schedule:\n    - cron: \"43 4 * * *\"\n\npermissions:\n  contents: read\n\njobs:\n  nightly:\n    timeout-minutes: 30\n    runs-on: {runs_on}\n    steps:\n      - run: cargo test\n"
        )
    };
    let cases: Vec<(String, Rule, Vec<String>)> = vec![
        // a job that states no timeout, or one that is no whole number of
        // minutes from 1 to the longest, or that the reader cannot read
        (
            KEPT.replace("  build:\n    timeout-minutes: 30\n", "  build:\n"),
            timeouts,
            says(&["job `build` states no `timeout-minutes`"]),
        ),
        (build_lasts("0"), timeouts, vec![not_whole("0")]),
        (build_lasts("121"), timeouts, vec![not_whole("121")]),
        (build_lasts("360"), timeouts, vec![not_whole("360")]),
        (build_lasts("030"), timeouts, vec![not_whole("030")]),
        (build_lasts("30.5"), timeouts, vec![not_whole("30.5")]),
        (build_lasts("\"30\""), timeouts, vec![not_whole("\"30\"")]),
        (
            build_lasts("${{ matrix.minutes }}"),
            timeouts,
            vec![not_whole("${{ matrix.minutes }}")],
        ),
        (build_lasts(">-\n      30"), timeouts, vec![not_whole(">-")]),
        (
            "name: breach\n\non: push\n\npermissions:\n  contents: read\n\njobs: {build: {runs-on: ubuntu-latest}}\n".to_string(),
            timeouts,
            says(&["writes its `jobs` on one line, which the check cannot read"]),
        ),
        // a runner other than the two-vCPU Linux one, in each form a label
        // takes, or one the reader cannot read, a runner sized by a label
        // or taken from a pool
        (
            build_takes("runner=8cpu-linux-x64"),
            runner_sizes,
            says(&["names the RunsOn runner `8cpu-linux-x64`, not `2cpu-linux-x64`"]),
        ),
        (
            leg_takes("runner=4cpu-linux-x64"),
            runner_sizes,
            says(&["names the RunsOn runner `4cpu-linux-x64`, not `2cpu-linux-x64`"]),
        ),
        // the same runner behind an escape that YAML decodes, after a key's
        // colon, a list's `-`, an anchor and a tag, an explicit key's `?` or
        // `:`, a document's `---` before a mapping in JSON's form, a flow
        // mapping's key, or an anchor that a flow collection's `]` or `,`
        // ends, or beside an escaped quote and a `#` that double quotes hold
        (
            scheduled("\"runs-on=123/runner\\u003d4cpu-linux-x64\""),
            runner_sizes,
            says(&["names the RunsOn runner `4cpu-linux-x64`, not `2cpu-linux-x64`"]),
        ),
        (
            scheduled("\n      - runs-on\n      - \"r\\u0075nner=4cpu-linux-x64\""),
            runner_sizes,
            says(&["names the RunsOn runner `4cpu-linux-x64`, not `2cpu-linux-x64`"]),
        ),
        (
            scheduled("[runs-on, &size !!str \"runner\\u003d4cpu-linux-x64\"]"),
            runner_sizes,
            says(&["names the RunsOn runner `4cpu-linux-x64`, not `2cpu-linux-x64`"]),
        ),
        (
            scheduled("\"runs-on=123/runner\\x3d4cpu-linux-x64\""),
            runner_sizes,
            says(&["names the RunsOn runner `4cpu-linux-x64`, not `2cpu-linux-x64`"]),
        ),
        (
            scheduled("\"runs-on=123/runner\\u003d4cpu-linux-x64\"")
                .replace("    runs-on: ", "    ? runs-on\n    : "),
            runner_sizes,
            says(&["names the RunsOn runner `4cpu-linux-x64`, not `2cpu-linux-x64`"]),
        ),
        (
            scheduled("\"runs-on=123/runner\\u003d4cpu-linux-x64\"")
                .replace("    runs-on: ", "    ? "),
            runner_sizes,
            says(&["names the RunsOn runner `4cpu-linux-x64`, not `2cpu-linux-x64`"]),
        ),
        (
            r#"--- {"name":"nightly","on":{"schedule":[{"cron":"43 4 * * *"}]},"permissions":{"contents":"read"},"jobs":{"nightly":{"timeout-minutes":30,"runs-on":"runs-on=123/runner\u003d4cpu-linux-x64","steps":[{"run":"cargo test"}]}}}"#.to_string(),
            runner_sizes,
            says(&["names the RunsOn runner `4cpu-linux-x64`, not `2cpu-linux-x64`"]),
        ),
        (
            scheduled("[runs-on=123, size:[2], \"runner\\u003d4cpu-linux-x64\"]"),
            runner_sizes,
            says(&["names the RunsOn runner `4cpu-linux-x64`, not `2cpu-linux-x64`"]),
        ),
        (
            scheduled("[runs-on, [&size], &label, \"runner\\u003d4cpu-linux-x64\"]"),
            runner_sizes,
            says(&["names the RunsOn runner `4cpu-linux-x64`, not `2cpu-linux-x64`"]),
        ),
        (
            scheduled("\"runs-on=123/x\\\" #/runner\\u003d4cpu-linux-x64\""),
            runner_sizes,
            says(&["names the RunsOn runner `4cpu-linux-x64`, not `2cpu-linux-x64`"]),
        ),
        // behind an escape YAML does not define, before a comment or not,
        // or one that a quote cuts short, or in a quoted scalar or a flow
        // collection that goes on below its line, after `''` or an escaped
        // line break
        (
            scheduled("\"runs-on=123/runner\\q4cpu-linux-x64\" # four vCPUs"),
            runner_sizes,
            says(&[
                "writes an escape in double quotes that YAML does not define, which the check cannot read: `runs-on: \"runs-on=123/runner\\q4cpu-linux-x64\"`",
            ]),
        ),
        (
            scheduled("\"runs-on=123/runner=2cpu-linux-x64\\x2\""),
            runner_sizes,
            says(&[
                "writes an escape in double quotes that YAML does not define, which the check cannot read: `runs-on: \"runs-on=123/runner=2cpu-linux-x64\\x2\"`",
            ]),
        ),
        (
            scheduled("'runs-on=123/it''s\n      x #/runner=4cpu-linux-x64'"),
            runner_sizes,
            says(&[
                "writes a quoted scalar that goes on below its line, which the check cannot read: `runs-on: 'runs-on=123/it''s`",
            ]),
        ),
        (
            scheduled("\"runs-on=123/run\\\n      ner=4cpu-linux-x64\""),
            runner_sizes,
            says(&[
                "writes a quoted scalar that goes on below its line, which the check cannot read: `runs-on: \"runs-on=123/run\\`",
            ]),
        ),
        (
            scheduled("[runs-on=123,\n      x:y, \"runner\\u003d4cpu-linux-x64\"]"),
            runner_sizes,
            says(&[
                "writes a flow collection that goes on below its line, which the check cannot read: `runs-on: [runs-on=123,`",
            ]),
        ),
        // after a `#` that a block scalar takes for text, under its key,
        // after an anchor or under a `-`
        (
            scheduled(">-\n      runs-on=123 #/runner=4cpu-linux-x64"),
            runner_sizes,
            says(&["names the RunsOn runner `4cpu-linux-x64`, not `2cpu-linux-x64`"]),
        ),
        (
            scheduled("&runner >-\n      runs-on=123 #/runner=4cpu-linux-x64"),
            runner_sizes,
            says(&["names the RunsOn runner `4cpu-linux-x64`, not `2cpu-linux-x64`"]),
        ),
        (
            scheduled("\n      - >-\n        runs-on=123 #/runner=4cpu-linux-x64"),
            runner_sizes,
            says(&["names the RunsOn runner `4cpu-linux-x64`, not `2cpu-linux-x64`"]),
        ),
        (
            leg_takes("runner=2cpu-linux-arm64"),
            runner_sizes,
            says(&["names the RunsOn runner `2cpu-linux-arm64`, not `2cpu-linux-x64`"]),
        ),
        (
            leg_takes("runner=2cpu-windows-x64"),
            runner_sizes,
            says(&["names the RunsOn runner `2cpu-windows-x64`, not `2cpu-linux-x64`"]),
        ),
        (
            leg_takes("runner=2cpu-linux-x64-large"),
            runner_sizes,
            says(&["names the RunsOn runner `2cpu-linux-x64-large`, not `2cpu-linux-x64`"]),
        ),
        (
            leg_takes("runner=${{ matrix.size }}"),
            runner_sizes,
            says(&["names a RunsOn runner the check cannot read: `runner=${{`"]),
        ),
        (
            build_takes("runner={1}"),
            runner_sizes,
            says(&["names a RunsOn runner the check cannot read: `runner={1`"]),
        ),
        (
            build_takes("runner=2cpu-linux-x64/cpu=4"),
            runner_sizes,
            says(&["sizes a RunsOn runner by a label: `cpu=4`"]),
        ),
        (
            leg_takes("family=c7"),
            runner_sizes,
            says(&["sizes a RunsOn runner by a label: `family=c7`"]),
        ),
        (
            leg_takes("runner=4cpu-linux-x64/ram=32"),
            runner_sizes,
            says(&[
                "names the RunsOn runner `4cpu-linux-x64`, not `2cpu-linux-x64`",
                "sizes a RunsOn runner by a label: `ram=32`",
            ]),
        ),
        (
            scheduled("runs-on/runner=16cpu-linux-x64"),
            runner_sizes,
            says(&["names the RunsOn runner `16cpu-linux-x64`, not `2cpu-linux-x64`"]),
        ),
        (
            scheduled("[runs-on, runner=2cpu-linux-x64, \"run-id=${{ github.run_id }}\", pool=small-x64]"),
            runner_sizes,
            says(&["takes a RunsOn runner from a pool: `pool=small-x64`"]),
        ),
        (
            scheduled("[runs-on, runner=2cpu-linux-x64, \"run-id=${{ github.run_id }}\"]"),
            runner_sizes,
            vec![],
        ),
    ];
    for (workflow, rule, expected) in cases {
        assert_ne!(
            workflow, KEPT,
            "a case that leaves KEPT as it is tests nothing"
        );
        assert_eq!(rule(&workflow), expected, "{workflow}");
    }
}
