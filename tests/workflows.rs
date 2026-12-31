//! Holds `.github/workflows/` to the runner policy of `docs/ci.md` ("Runners
//! and untrusted code"): no workflow runs on `pull_request_target` or
//! `workflow_run`, a workflow's token reads unless a job asks for more, and
//! every job of a workflow that can run a fork's code sends a fork's pull
//! request to GitHub's runners. And to its capacity ("Capacity"): every job
//! states how long it may run, every RunsOn runner a job can take is the one
//! the page's table of sizes gives that job, or has two vCPUs of Linux or is
//! the one Windows runner, two pushes at once fit the quotas the page states,
//! and its table states each job's `max-parallel` and `timeout-minutes` as its
//! workflow sets them. And to its move ("Moving
//! a job to RunsOn"): the page's table states what each job on RunsOn asks
//! of it, as the job's `runs-on` does, and a job that checks the repository
//! out there fails first where its runner holds an exchange's keys ("The
//! workers' sandbox"). And to the checks branch
//! protection requires, as the page lists them ("Required checks"): each is
//! the name of one leg of the job the page names, in a workflow on
//! `pull_request`, so that moving a job to another runner keeps its name,
//! and a job with one leg required has every leg required.
//! And to its guard on GitHub's runners ("GitHub's runners"): on a run that
//! is no fork's pull request, no leg of a job takes a runner GitHub hosts,
//! or one the check does not know, but the legs the page's table lists, and
//! no Dependabot configuration starts updates on GitHub's runners.
//!
//! The workflows are read line by line, not parsed as YAML: the rules need
//! only the top-level keys, the events `on` names and each job's block. The
//! reader fails closed: an event or a job it cannot read, such as one
//! spelled with an escape that YAML would decode, fails each rule that
//! needs it, and a workflow whose lines it cannot follow fails them all.
//! The third rule spares only a workflow whose every event it reads as one
//! that runs no fork's code, and a job passes only where its `runs-on` shows
//! that a fork gets one of GitHub's images: a RunsOn label in any of its
//! forms, or a label from a variable, fails it. A job whose legs' names it
//! cannot work out could report any name its `name` allows, so a required
//! check such a name could be fails, as does a row of the page's table the
//! reader cannot read.
//! The crate is packaged without `.github/`, so there these tests skip.

use std::path::Path;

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

/// The Linux runner of RunsOn's a job takes where the table of sizes of
/// `docs/ci.md` ("Capacity") gives it no other: two vCPUs on x86-64. The page
/// counts each runner against the account's vCPU quotas, so a job takes
/// another only by a row of that table ([`Sizes`]).
const RUNS_ON_RUNNER: &str = "2cpu-linux-x64";

/// The vCPUs a runner of the table of sizes may have, by RunsOn's names for
/// its Linux runners on x86-64.
const RUNNER_SIZES: [(&str, u32); 4] = [
    ("2cpu-linux-x64", 2),
    ("4cpu-linux-x64", 4),
    ("8cpu-linux-x64", 8),
    ("16cpu-linux-x64", 16),
];

/// The one Windows runner of RunsOn's a job may take, which the page counts
/// beside the Linux ones. RunsOn has no name for a Windows runner, so a label
/// asks for it by these three parts, all in the one label: the image, the
/// vCPUs and the family. Another size joins this rule only once the page has
/// read the quotas again and holds it.
const WINDOWS_RUNNER: [(&str, &str); 3] = [
    ("image", "windows25-full-x64"),
    ("cpu", "4"),
    ("family", "m8i"),
];

/// RunsOn's labels that size a runner without naming one, and the one that
/// takes a runner from a warm pool, whose instances hold vCPUs while they
/// wait: but for [`WINDOWS_RUNNER`]'s, none of them has a place in the page's
/// count.
const SIZING_LABELS: [&str; 4] = ["cpu", "ram", "family", "pool"];

/// The contexts that give a number, with which a RunsOn label tells one run,
/// and one leg of its matrix, from another
/// (`runs-on=${{ github.run_id }}-${{ strategy.job-index }}`). Another joins
/// this list before a workflow takes it.
const NUMBERS: [&str; 2] = ["github.run_id", "strategy.job-index"];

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

/// What YAML makes of the lines read so far, for the line that follows them.
#[derive(Default)]
struct Scan {
    /// The quote and the brackets still open, the innermost last.
    open: Vec<char>,
    /// Whether a plain scalar is in hand, whose quotes and brackets are text.
    plain: bool,
    /// The column of the last key or dash outside a flow collection: what
    /// follows is its value, as far as the lines stand further in.
    key: usize,
    /// Whether that value is a block scalar (`>-`, `|`).
    block: bool,
}

impl Scan {
    /// A line without its comment, if YAML's parsers all read it alike. A quote
    /// or a bracket opens a quoted scalar or a flow collection only where a
    /// node starts: at the line's start, or after the `---` of a document, a
    /// dash, a key's colon, a comma or another bracket, behind an anchor or not.
    /// In a plain scalar, as in `it's`, it is text, on the lines that the scalar
    /// goes on in too. A `#` starts a comment outside quotes, but not within a
    /// plain scalar's word.
    ///
    /// `None` where parsers differ: over the end of a tag, or of the name of an
    /// anchor or an alias that holds more than letters, digits, `-` and `_`,
    /// and, in a flow collection, over a `?` or a `:` that starts a plain
    /// scalar, or a `:` between one and a bracket.
    fn read<'a>(&mut self, line: &'a str) -> Option<&'a str> {
        self.plain &= indent(line) > self.key;
        self.block = false;
        // the column of the node in hand, a key's if a colon follows it
        let mut node = None;
        // a node can stand behind the `---` that starts a document
        let mut next = if line.starts_with("---") { 3 } else { 0 };
        while let Some(c) = line[next..].chars().next() {
            let at = next;
            next += c.len_utf8();
            let (before, after) = (&line[..at], &line[next..]);
            let in_flow = !self.open.is_empty();
            match self.open.last().copied() {
                Some('"') if c == '\\' => next += after.chars().next().map_or(0, char::len_utf8),
                Some(quote @ ('"' | '\'')) => {
                    if c == quote {
                        self.open.pop();
                    }
                }
                _ if matches!(c, ' ' | '\t') => {}
                _ if c == '#' && (!self.plain || before.ends_with([' ', '\t'])) => {
                    return Some(before);
                }
                Some(_) if matches!(c, ',' | ']' | '}') => {
                    self.plain = false;
                    if c != ',' {
                        self.open.pop();
                    }
                }
                // a key's, which needs no space after it where the key is quoted
                _ if c == ':'
                    && (separates(after) || !self.plain && before.ends_with(['"', '\''])) =>
                {
                    self.plain = false;
                    if !in_flow {
                        self.key = node.take().unwrap_or(at);
                    }
                }
                _ if in_flow && c == ':' && (!self.plain || after.starts_with(['[', '{'])) => {
                    return None;
                }
                _ if self.plain => {}
                _ if matches!(c, '-' | '?') && separates(after) => {
                    if !in_flow {
                        self.key = at;
                    }
                }
                _ => {
                    node.get_or_insert(at);
                    match c {
                        '"' | '\'' | '[' | '{' => self.open.push(c),
                        '&' | '*' => {
                            let end = after.find([' ', '\t', ',', ']', '}']);
                            let name = &after[..end.unwrap_or(after.len())];
                            if !plain_key(name) {
                                return None;
                            }
                            next += name.len();
                        }
                        '!' => return None,
                        '?' if in_flow => return None,
                        _ => {
                            self.plain = true;
                            self.block = matches!(c, '>' | '|');
                        }
                    }
                }
            }
        }
        Some(line)
    }
}

/// A line without its comment, read on its own ([`Scan::read`]), or the whole
/// line where that cannot read it.
fn code(line: &str) -> &str {
    Scan::default().read(line).unwrap_or(line)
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

/// Whether a line starts with the `]` or the `}` that ends a flow collection,
/// which belongs to the collection's key at whatever depth it stands.
fn ends_flow(line: &str) -> bool {
    line.trim_start().starts_with([']', '}'])
}

/// The entries of a block, each one level below the block's key, at the depth
/// of its first line: a mapping's keys, or a list's items. The lines are
/// without their comments, blank ones left out. A list item at the depth of a
/// key that holds nothing on its own line belongs to that key, as YAML
/// allows, and so does the end of its flow collection ([`ends_flow`]).
fn entries<'a>(lines: &[&'a str]) -> Vec<Entry<'a>> {
    let depth = lines.first().map_or(0, |line| indent(line));
    let mut entries: Vec<Entry<'a>> = Vec::new();
    for &line in lines {
        let holds_list = entries
            .last()
            .is_some_and(|(_, head, _)| !list_item(head) && value(head).is_empty());
        if indent(line) == depth && !(list_item(line) && holds_list) && !ends_flow(line) {
            let item = item(line);
            entries.push((key_of(item).map_or(item, |(key, _)| key), line, Vec::new()));
        } else if let Some((_, _, below)) = entries.last_mut() {
            below.push(line);
        }
    }
    entries
}

/// Whether the reader could take a character for something else than YAML's
/// parsers do: whitespace other than a space and a tab, or a byte order mark.
/// Parsers end a line at a lone carriage return, and some at U+2028 too,
/// where the reader would leave out a job as part of a comment, and a
/// no-break space at a value's end is part of it, where the reader trims it.
fn read_otherwise(c: char) -> bool {
    (c.is_whitespace() || c == '\u{feff}') && !matches!(c, ' ' | '\t')
}

/// The workflow's lines without their comments and the blanks at their ends,
/// blank ones left out. Those of a block scalar (`>-`, `|`) are its text, `#`
/// and all, and what a scalar or a flow collection leaves open on one line goes
/// on in the next ([`Scan`]).
///
/// The error says why the reader, which goes by lines and by their indents,
/// cannot follow the workflow: a character it would read in another way than
/// YAML ([`read_otherwise`]), a line that YAML's parsers do not all read alike
/// ([`Scan::read`]), or one in which a quoted scalar or a flow collection goes
/// on at or left of the column of its key, or of its item's dash. YAML's
/// specification indents each of its lines further than that, but parsers read
/// on to the closing quote or bracket wherever a line starts. The reader would
/// take such a line for a key of its own, and the lines below it, jobs among
/// them, for that key's. Only the end of a flow collection may stand there
/// ([`ends_flow`]).
fn code_lines(text: &str) -> Result<Vec<&str>, String> {
    let mut lines = Vec::new();
    let mut scan = Scan::default();
    for line in text.lines() {
        if let Some(c) = line.chars().find(|&c| read_otherwise(c)) {
            let c = c.escape_unicode();
            return Err(format!(
                "holds the character `{c}`, which the check cannot read"
            ));
        }
        if line.trim().is_empty() {
            continue;
        }
        if scan.block && indent(line) > scan.key {
            lines.push(line);
            continue;
        }
        let goes_on = !scan.open.is_empty();
        let Some(line) = scan.read(line).map(str::trim_end) else {
            let line = line.trim();
            return Err(format!("holds `{line}`, which the check cannot read"));
        };
        if line.is_empty() {
            continue;
        }
        if goes_on && indent(line) <= scan.key && !ends_flow(line) {
            let line = line.trim();
            return Err(format!(
                "goes on with a value at or left of its key, which the check cannot read: `{line}`"
            ));
        }
        lines.push(line);
    }
    Ok(lines)
}

/// The workflow's top-level keys, as entries: `name`, `on`, `permissions`,
/// `jobs` and the others. The error says why the reader cannot follow the
/// workflow ([`code_lines`]).
fn top_level(text: &str) -> Result<Vec<Entry<'_>>, String> {
    Ok(entries(&code_lines(text)?))
}

/// What follows a key's colon on its own line.
fn value(line: &str) -> &str {
    key_of(item(line)).map_or("", |(_, value)| value.trim())
}

/// The events the workflow's `on` names, in YAML's forms: a scalar or a
/// list, quoted or not, or keys or items of their own below it. What the
/// reader cannot take for an event's name stays as it stands, `*events` for
/// one, an alias, so it counts as an event that can run a fork's code.
/// `None` where the reader finds no `on`, or nothing in it, or cannot follow
/// the workflow ([`code_lines`]).
fn events(text: &str) -> Option<Vec<&str>> {
    let top = top_level(text).ok()?;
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
/// one label, or lines below an empty key that are not all a list's, at one
/// depth. YAML joins a `- ` further in to the item above it.
fn value_labels<'a>(head: &'a str, below: &[&'a str]) -> Option<Vec<&'a str>> {
    match (head, below) {
        ("", below)
            if below
                .iter()
                .all(|line| list_item(line) && indent(line) == indent(below[0])) =>
        {
            Some(below.iter().flat_map(|&line| labels(line)).collect())
        }
        (head, []) => Some(labels(head)),
        _ => None,
    }
}

/// What a value holds as one expression, if it holds one and nothing else:
/// `${{ <expression> }}`, with spaces inside the braces or none, and no `}}`
/// before its end. GitHub joins what several expressions give, and any text
/// around them, into one label.
fn expression(value: &str) -> Option<&str> {
    value
        .strip_prefix("${{")?
        .strip_suffix("}}")
        .filter(|inner| !inner.contains("}}"))
        .map(str::trim)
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

/// What an operand holds as a literal, between single quotes, if it is one.
fn quoted(operand: &str) -> Option<&str> {
    operand.strip_prefix('\'')?.strip_suffix('\'')
}

/// Whether an operand is one of GitHub's images in single quotes.
fn quoted_github_image(operand: &str) -> bool {
    quoted(operand).is_some_and(github_image)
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

/// Each value the job's matrix gives `key`, whole ([`value_labels`]), if the
/// reader can tell: the job's `strategy` writes each value out, spells each
/// key plainly, quoted or not, and takes no part of the matrix from an
/// expression, an alias, an anchor, a tag, an explicit key or a flow
/// collection, which could give another. `None` where it cannot tell, or
/// finds no `strategy`.
fn matrix_labels<'a>(job: &[&'a str], key: &str) -> Option<Vec<&'a str>> {
    let (_, line, strategy) = entries(job)
        .into_iter()
        .find(|(name, _, _)| *name == "strategy")?;
    let written_out = value(line).is_empty()
        && strategy.iter().all(|line| {
            let item = item(line);
            !item.starts_with(['{', '[', '*', '&', '!', '?', '<'])
                && key_of(item).is_none_or(|(name, head)| {
                    plain_key(name)
                        && (!matches!(name, "matrix" | "include") || head.trim().is_empty())
                })
        });
    let mut labels = Vec::new();
    for (head, below) in key_values(&strategy, key) {
        labels.extend(value_labels(head, &below)?);
    }
    written_out.then_some(labels)
}

/// Whether the job's matrix gives `key` one of GitHub's images at least, and
/// nothing else ([`matrix_labels`]). A matrix in which the reader finds no
/// value of `key`, or no matrix, fails, as one it cannot read would.
fn matrix_gives_github_images(job: &[&str], key: &str) -> bool {
    matrix_labels(job, key)
        .is_some_and(|images| !images.is_empty() && images.into_iter().all(github_image))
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
/// cannot read the others: a workflow it cannot follow ([`code_lines`]), no
/// `jobs`, `jobs` or a job written on one line, an entry of `jobs` that holds
/// no key it can read ([`mapping_key`]), such as a flow mapping's `{` on a
/// line of its own, and a job with such an entry among its own keys, as
/// `"\u0070ermissions"` would be.
fn jobs(text: &str) -> (Vec<Entry<'_>>, Vec<String>) {
    let top = match top_level(text) {
        Ok(top) => top,
        Err(breach) => return (Vec::new(), vec![breach]),
    };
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
    match events(text) {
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
    let top = match top_level(text) {
        Ok(top) => top,
        Err(breach) => return vec![breach],
    };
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
    let (jobs, unreadable) = jobs(text);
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
    let events = events(text);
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
    let (jobs, mut breaches) = jobs(text);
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
/// another workflow breaks it by stating one, since GitHub takes none there:
/// the called workflow's jobs state theirs.
fn timeouts(text: &str) -> Vec<String> {
    let (jobs, mut breaches) = jobs(text);
    for (job, _, lines) in jobs {
        let keys = entries(&lines);
        let key = |name: &str| keys.iter().find(|(key, _, _)| *key == name);
        let breach = match (key("timeout-minutes"), key("uses")) {
            (None, Some(_)) => continue,
            (Some(_), Some(_)) => {
                "calls another workflow, and GitHub takes no `timeout-minutes` there".to_string()
            }
            (None, None) => "states no `timeout-minutes`".to_string(),
            (Some((_, line, below)), None) => match minutes(value(line), below) {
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

/// The labels of RunsOn's that name or size a runner, or give it Windows, as
/// `key=value` pairs, among those a label holds: all of them in one, a `/` or
/// a `,` between two (`runs-on=1/runner=2cpu-linux-x64`), or one of a list's.
fn runs_on_labels(label: &str) -> impl Iterator<Item = (&str, &str)> {
    label
        .split(['/', ','])
        .filter_map(|pair| pair.split_once('='))
        .filter(|pair| pair.0 == "runner" || SIZING_LABELS.contains(&pair.0) || windows_image(pair))
}

/// Whether a part of a label boots one of RunsOn's Windows images, whose
/// names all start so.
fn windows_image((key, value): &(&str, &str)) -> bool {
    *key == "image" && value.starts_with("windows")
}

/// Parts of a label, as RunsOn's labels are written.
fn written(parts: &[(&str, &str)]) -> String {
    let parts: Vec<String> = parts
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    parts.join("/")
}

/// How one label breaks the fifth rule: by a runner of RunsOn's other than
/// [`RUNS_ON_RUNNER`] and [`WINDOWS_RUNNER`], by a size, or by a pool. A label
/// that boots Windows is one of `WINDOWS_RUNNER`'s three parts and no other,
/// in any order, or a breach whole: a part of it alone, such as `cpu=4`, sizes
/// a runner of another system. A job the page sizes takes the runner `sized`
/// gives and no other: all of its parts, in any order, in the one label.
fn label_breaches(label: &str, sized: Option<&str>) -> Vec<String> {
    let asked: Vec<(&str, &str)> = runs_on_labels(label).collect();
    if let Some(sized) = sized {
        let parts: Vec<(&str, &str)> = runs_on_labels(sized).collect();
        let kept = asked.len() == parts.len() && parts.iter().all(|part| asked.contains(part))
            || asked.is_empty() && !label.starts_with("runs-on");
        let breach = || {
            format!(
                "asks for the RunsOn runner `{}`, not `{sized}`",
                written(&asked)
            )
        };
        return (!kept).then(breach).into_iter().collect();
    }
    if asked.iter().any(windows_image) {
        let kept = asked.len() == WINDOWS_RUNNER.len()
            && WINDOWS_RUNNER.iter().all(|part| asked.contains(part));
        let breach = || {
            format!(
                "asks for the Windows runner `{}`, not `{}`",
                written(&asked),
                written(&WINDOWS_RUNNER)
            )
        };
        return (!kept).then(breach).into_iter().collect();
    }
    asked
        .into_iter()
        .filter(|part| *part != ("runner", RUNS_ON_RUNNER))
        .map(|(key, value)| match key {
            "runner" => format!("names the RunsOn runner `{value}`, not `{RUNS_ON_RUNNER}`"),
            "pool" => format!("takes a RunsOn runner from a pool: `pool={value}`"),
            _ => format!("sizes a RunsOn runner by a label: `{key}={value}`"),
        })
        .collect()
}

/// Whether a text holds nothing but what RunsOn's labels are written in:
/// ASCII letters, digits and the marks of `runs-on=1-2/family=m8a+m8i-flex`
/// and `volume=80gb:gp3`, and the `.*` that ends a family, as in
/// `family=m8a.*+c8a.*`. What YAML or GitHub reads as more than text, such
/// as an escape, a quote, an alias, a tag, a flow collection or an
/// expression, fails it, and so do a space, a `#` and any other `*`.
fn plain_label(text: &str) -> bool {
    let family_ends = |at: usize| {
        text[..at].ends_with('.')
            && (at + 1 == text.len() || text[at + 1..].starts_with(['+', '/', ',']))
    };
    text.char_indices().all(|(at, c)| {
        c.is_ascii_alphanumeric() || "-_./=,+:".contains(c) || c == '*' && family_ends(at)
    })
}

/// An expression's parts, without the spaces around them: it is cut at each
/// `mark`, an operator or a comma, outside quotes and parentheses. `None`
/// where a parenthesis closes that none opened, as between two groups.
fn parts<'a>(expression: &'a str, mark: &str) -> Option<Vec<&'a str>> {
    let mut parts = Vec::new();
    let (mut start, mut depth, mut in_quotes) = (0, 0_usize, false);
    for (at, c) in expression.char_indices() {
        match c {
            '\'' => in_quotes = !in_quotes,
            _ if in_quotes => {}
            '(' => depth += 1,
            ')' => depth = depth.checked_sub(1)?,
            _ if depth == 0 && at >= start && expression[at..].starts_with(mark) => {
                parts.push(expression[start..at].trim());
                start = at + mark.len();
            }
            _ => {}
        }
    }
    parts.push(expression[start..].trim());
    Some(parts)
}

/// Every text an expression can give, if the check can tell. GitHub gives
/// `X && Y` as `Y`, unless `X` counts as false: then as `X`, which leaves it to
/// the `||` after it. So the check reads no condition, whatever it asks: where
/// the last one fails, it gives nothing, `0` or `false`. The error is the part
/// the check cannot read.
fn expression_texts(expression: &str, job: &[&str]) -> Result<Vec<String>, String> {
    let mut all: Vec<String> = Vec::new();
    let mut conditional = false;
    for alternative in parts(expression, "||").ok_or(expression)? {
        let operands = parts(alternative, "&&").ok_or(alternative)?;
        let (operand, conditions) = operands.split_last().ok_or(alternative)?;
        conditional = !conditions.is_empty();
        all.retain(|text| !text.is_empty());
        all.extend(operand_texts(operand, job)?);
    }
    if conditional {
        all.extend(["", "0", "false"].map(str::to_string));
    }
    Ok(all)
}

/// Every text an operand of an expression can give, if the check can tell: an
/// expression in parentheses; one of [`NUMBERS`], as `0`; a variable of the
/// job's matrix, as each value the matrix gives it ([`matrix_labels`]), and as
/// nothing, since a leg can lack it; `format` of a literal, with each text of
/// each argument in its place; and a literal. Anything else, such as
/// `vars.RUNNER` or `fromJSON(…)`, could give any label.
///
/// The check does not tell a matrix's legs apart: it would have to fit each
/// `include` and `exclude` to them as GitHub does, which takes `3.10` for
/// `'3.1'`, and a wrong guess would miss a runner. So a label put together from
/// parts fails where any of their texts would make another runner, though no
/// leg has them together. A matrix that gives a label whole has no such parts.
fn operand_texts(operand: &str, job: &[&str]) -> Result<Vec<String>, String> {
    if let Some(expression) = in_parentheses(operand) {
        return expression_texts(expression, job);
    }
    if NUMBERS.contains(&operand) {
        return Ok(vec!["0".to_string()]);
    }
    if let Some(key) = operand.strip_prefix("matrix.").filter(|key| plain_key(key)) {
        let mut all = vec![String::new()];
        for label in matrix_labels(job, key).ok_or(operand)? {
            // GitHub gives a matrix's own values no matrix to read
            all.extend(texts(label, &[])?);
        }
        return Ok(all);
    }
    if let Some(arguments) = operand.strip_prefix("format").and_then(in_parentheses) {
        return format_texts(operand, arguments, &|argument| {
            expression_texts(argument, job)
        });
    }
    let literal = quoted(operand).filter(|text| plain_label(text));
    Ok(vec![literal.ok_or(operand)?.to_string()])
}

/// How the check reads an expression's texts: every text that any leg of
/// its job's matrix could give ([`expression_texts`]), or one leg's own
/// ([`leg_expression_texts`]). The error is the part it cannot read.
type Reads<'a> = &'a dyn Fn(&str) -> Result<Vec<String>, String>;

/// Every text the `operand` `format(<arguments>)` gives: its template, a
/// literal, with each text that `reads` gives each argument in its place.
fn format_texts(operand: &str, arguments: &str, reads: Reads<'_>) -> Result<Vec<String>, String> {
    let arguments = parts(arguments, ",").ok_or(operand)?;
    let (template, arguments) = arguments.split_first().ok_or(operand)?;
    let mut all = vec![quoted(template).ok_or(operand)?.to_string()];
    for (at, argument) in arguments.iter().enumerate() {
        let place = format!("{{{at}}}");
        let given = reads(argument)?;
        all = all
            .iter()
            .flat_map(|text| given.iter().map(|given| text.replace(&place, given)))
            .collect();
    }
    Ok(all)
}

/// What stands in an operand's parentheses, or in a call's, if they are all it
/// holds.
fn in_parentheses(operand: &str) -> Option<&str> {
    operand.trim_start().strip_prefix('(')?.strip_suffix(')')
}

/// Every text a scalar can give: each `${{ … }}` in it as every text that the
/// expression can give ([`expression_texts`]), and the rest as it stands. The
/// error is the part the check cannot read: in the end, a text that is not
/// plain ([`plain_label`]).
fn texts(scalar: &str, job: &[&str]) -> Result<Vec<String>, String> {
    texts_read(scalar, &|expression| expression_texts(expression, job))
}

/// Every text a scalar can give, as [`texts`] has it, each expression in it
/// read by `reads`.
fn texts_read(scalar: &str, reads: Reads<'_>) -> Result<Vec<String>, String> {
    let mut all = vec![String::new()];
    let mut rest = scalar;
    while let Some((before, after)) = rest.split_once("${{") {
        let (expression, after) = after.split_once("}}").ok_or(scalar)?;
        let given = reads(expression.trim())?;
        all = all
            .iter()
            .flat_map(|text| {
                given
                    .iter()
                    .map(move |given| format!("{text}{before}{given}"))
            })
            .collect();
        rest = after;
    }
    let all: Vec<String> = all.into_iter().map(|text| text + rest).collect();
    match all.iter().find(|text| !plain_label(text)) {
        Some(text) => Err(text.clone()),
        None => Ok(all),
    }
}

/// Every label a job's `runs-on`, the key's `line` and the lines `below` it,
/// can give ([`texts`]): one expression, on one line or folded, or a label or
/// a list of them, as [`value_labels`] reads them. Each is in lowercase, since
/// RunsOn does not say that it reads `CPU=4` in another way than `cpu=4`. The
/// error is the part the check cannot read.
fn runner_labels(line: &str, below: &[&str], job: &[&str]) -> Result<Vec<String>, String> {
    let runs_on = runs_on_scalar(line, below);
    let written = match expression(&runs_on) {
        Some(_) => vec![runs_on.as_str()],
        None => value_labels(value(line), below).ok_or(line.trim())?,
    };
    let mut labels = Vec::new();
    for label in written {
        let given = texts(label, job)?;
        labels.extend(given.iter().map(|label| label.to_ascii_lowercase()));
    }
    Ok(labels)
}

/// How a job breaks the fifth rule: with a label its `runs-on` can give
/// ([`runner_labels`]) that asks for another RunsOn runner than the page
/// gives it, `sized`, or, where that is none, than the rule's two
/// ([`label_breaches`]), or with a runner the check cannot read, which could
/// be any.
fn runner_breaches(job: &[&str], sized: Option<&str>) -> Vec<String> {
    let keys = entries(job);
    let key = |name: &str| keys.iter().find(|(key, _, _)| *key == name);
    let labels = if let Some((_, line, below)) = key("runs-on") {
        runner_labels(line, below, job)
    } else if let Some((_, line, _)) = key("uses") {
        if unquote(value(line)).starts_with("./") {
            return Vec::new();
        }
        let breach = "calls a workflow of another repository, whose runners the check cannot see";
        return vec![breach.to_string()];
    } else {
        Ok(Vec::new())
    };
    let labels = match labels {
        Err(part) => {
            return vec![format!(
                "takes a runner from `{part}`, which the check cannot read"
            )];
        }
        Ok(labels) if labels.iter().all(String::is_empty) => {
            return vec!["names no runner the check can read".to_string()];
        }
        Ok(labels) => labels,
    };
    let mut breaches: Vec<String> = labels
        .iter()
        .flat_map(|label| label_breaches(label, sized))
        .collect();
    // two operands, or two of a matrix's legs, can give one label
    breaches.sort();
    breaches.dedup();
    breaches
}

/// The page's table of sizes: each job that takes another Linux runner than
/// [`RUNS_ON_RUNNER`], by its workflow and its id, with the parts of a label
/// that ask for it, such as `runner=4cpu-linux-x64/family=m8a.*+c8a.*`.
type Sizes = Vec<(String, String, String)>;

/// The runner the page gives a job, if it is not the one every other takes.
fn sized<'a>(sizes: &'a Sizes, workflow: &str, job: &str) -> Option<&'a str> {
    sizes
        .iter()
        .find(|row| row.0 == workflow && row.1 == job)
        .map(|row| row.2.as_str())
}

/// The workflow's breaches of the fifth rule where the page sizes none of its
/// jobs.
fn runner_sizes(text: &str) -> Vec<String> {
    sized_runners("", text, &Vec::new())
}

/// The breaches of the fifth rule of the workflow of that file name, job by
/// job ([`runner_breaches`]), and jobs the reader cannot read. Nothing else in
/// a workflow chooses a runner, so nothing else is read for one: a step's
/// `cpu=4` is its own.
fn sized_runners(workflow: &str, text: &str, sizes: &Sizes) -> Vec<String> {
    let (jobs, mut breaches) = jobs(text);
    breaches.extend(jobs.into_iter().flat_map(|(job, _, lines)| {
        runner_breaches(&lines, sized(sizes, workflow, job))
            .into_iter()
            .map(move |breach| format!("job `{job}` {breach}"))
    }));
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

/// `docs/ci.md`, which the packaged crate has too.
fn ci_page() -> String {
    let page = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("docs")
        .join("ci.md");
    std::fs::read_to_string(page).expect("docs/ci.md")
}

/// The page's table of sizes, each cell without its code span.
fn page_sizes(page: &str) -> Sizes {
    page_rows(page, "sizes")
        .into_iter()
        .map(|row| {
            let [workflow, job, runner, _] = row.as_slice() else {
                panic!("a row of a workflow, a job, its runner and why, not {row:?}");
            };
            let quoted = |cell: &str| cell.trim_matches('`').to_string();
            (quoted(workflow), quoted(job), quoted(runner))
        })
        .collect()
}

/// The vCPUs of a runner of the table of sizes, or what is wrong with it: it
/// is one of [`RUNNER_SIZES`] and then two families or more, so that Spot has
/// a choice, and nothing else.
fn vcpus(runner: &str) -> Result<u32, String> {
    let parts: Vec<(&str, &str)> = runner
        .split('/')
        .filter_map(|part| part.split_once('='))
        .collect();
    let [("runner", name), ("family", families)] = parts.as_slice() else {
        return Err(format!("`{runner}` is not a runner and its families"));
    };
    let Some((_, vcpus)) = RUNNER_SIZES.iter().find(|(size, _)| size == name) else {
        return Err(format!("`{runner}` names no Linux runner the check knows"));
    };
    let mut families: Vec<&str> = families.split('+').collect();
    families.sort_unstable();
    families.dedup();
    if families.len() < 2 || families.contains(&"") || written(&parts) != runner {
        return Err(format!("`{runner}` does not name two families"));
    }
    Ok(*vcpus)
}

#[test]
fn every_runs_on_runner_a_job_can_take_is_the_one_the_page_gives_it_two_vcpus_or_the_windows_one() {
    let sizes = page_sizes(&ci_page());
    let breaches: Vec<String> = workflows()
        .unwrap_or_default()
        .iter()
        .flat_map(|(name, text)| {
            sized_runners(name, text, &sizes)
                .into_iter()
                .map(move |breach| format!("{name}: {breach}"))
        })
        .collect();
    assert!(breaches.is_empty(), "{}", breaches.join("\n"));
}

#[test]
fn each_row_of_the_table_of_sizes_is_a_known_runner_of_two_families_that_its_one_job_takes() {
    let Some(workflows) = workflows() else {
        return;
    };
    let sizes = page_sizes(&ci_page());
    for (at, (workflow, job, runner)) in sizes.iter().enumerate() {
        assert_eq!(vcpus(runner).err(), None, "{workflow}: job `{job}`");
        let again = sizes[..at]
            .iter()
            .any(|row| row.0 == *workflow && row.1 == *job);
        assert!(!again, "{workflow}: job `{job}` has two rows");
        let taken = workflows
            .iter()
            .filter(|(name, _)| name == workflow)
            .flat_map(|(_, text)| jobs(text).0)
            .filter(|(name, _, _)| name == job)
            .flat_map(|(_, _, lines)| runs_on_asks(&lines).unwrap_or_default())
            .any(|ask| label_breaches(&ask, Some(runner)).is_empty());
        assert!(taken, "{workflow}: no job `{job}` takes `{runner}`");
    }
}

/// The vCPUs one push holds at once: a runner for each check the page
/// requires of a job, of the size it gives that job, or of two.
fn push_vcpus(page: &str) -> u32 {
    let sizes = page_sizes(page);
    page_rows(page, "required checks")
        .iter()
        .filter(|row| row[1] != "None")
        .map(|row| {
            let quoted = |cell: &str| cell.trim_matches('`').to_string();
            sized(&sizes, &quoted(&row[1]), &quoted(&row[2]))
                .map_or(2, |runner| vcpus(runner).expect("a runner of the table"))
        })
        .sum()
}

#[test]
fn two_pushes_at_once_fit_each_vcpu_quota_the_page_states() {
    let page = ci_page();
    let push = push_vcpus(&page);
    let quotas: Vec<u32> = page
        .lines()
        .filter(|line| line.contains("`L-1216C47A` |") || line.contains("`L-34B43A08` |"))
        .map(|line| {
            let applied = line.split('|').nth(3).expect("an applied quota").trim();
            let vcpus = applied.strip_suffix(" vCPUs").expect("a quota of vcpus");
            vcpus.parse().expect("a whole number of vcpus")
        })
        .collect();
    assert_eq!(quotas.len(), 2, "docs/ci.md states both quotas once");
    for quota in quotas {
        assert!(2 * push <= quota, "two pushes of {push} vCPUs in {quota}");
    }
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
    let page = ci_page();
    // Each job of each workflow, with its `max-parallel` and its
    // `timeout-minutes` as written, or `none`.
    let mut set = Vec::new();
    for (name, text) in &workflows {
        let (jobs, unreadable) = jobs(text);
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

/// What a job asks of RunsOn: each of RunsOn's labels that its `runs-on` can
/// give ([`runner_labels`]), after the part that names the run and the job
/// (`runs-on=<run>-<job>/`), such as `runner=2cpu-linux-x64/extras=real-fsync`.
/// None for a job that takes no runner of RunsOn's. The error is a label of
/// RunsOn's that the check cannot read so, whose parts stand elsewhere: after
/// a comma, in a list, or behind a bare `runs-on`. Any other label that holds
/// a `=` is such a part, an `extras=real-fsync` beside the label in a list
/// among them: GitHub's own labels hold none.
fn runs_on_asks(job: &[&str]) -> Result<Vec<String>, String> {
    let keys = entries(job);
    let Some((_, line, below)) = keys.iter().find(|(key, _, _)| *key == "runs-on") else {
        return Ok(Vec::new());
    };
    let mut asks = Vec::new();
    for label in runner_labels(line, below, job)? {
        let ask = label
            .strip_prefix("runs-on=")
            .and_then(|rest| rest.split_once('/'))
            .map(|(_, ask)| ask.to_string());
        match ask {
            Some(ask) => asks.push(ask),
            None if label.starts_with("runs-on") || label.contains('=') => return Err(label),
            None => {}
        }
    }
    asks.sort();
    asks.dedup();
    Ok(asks)
}

#[test]
fn the_runs_on_table_states_what_each_job_asks_of_runs_on_as_its_workflow_sets_it() {
    let Some(workflows) = workflows() else {
        return;
    };
    let page = ci_page();
    // Each job that can take a runner of RunsOn's, with what it asks of it.
    let mut set = Vec::new();
    for (name, text) in &workflows {
        let (jobs, unreadable) = jobs(text);
        assert!(unreadable.is_empty(), "{name}: {unreadable:?}");
        for (job, _, lines) in jobs {
            match runs_on_asks(&lines) {
                Ok(asks) if asks.is_empty() => {}
                Ok(asks) => set.push((name.clone(), job.to_string(), asks)),
                Err(label) => panic!(
                    "{name}: job `{job}` takes a RunsOn runner by `{label}`, which the check cannot read"
                ),
            }
        }
    }
    let mut listed: Vec<(String, String, Vec<String>)> = page_rows(&page, "runs-on")
        .into_iter()
        .map(|row| {
            let [workflow, job, _, asks] = row.as_slice() else {
                panic!(
                    "a row of a workflow, a job, its legs on RunsOn and what they ask, not {row:?}"
                );
            };
            let quoted = |cell: &str| cell.trim_matches('`').to_string();
            let mut asks: Vec<String> = asks.split(", ").map(quoted).collect();
            asks.sort();
            (quoted(workflow), quoted(job), asks)
        })
        .collect();
    set.sort();
    listed.sort();
    assert_eq!(
        listed, set,
        "docs/ci.md's table of the jobs on RunsOn and the workflows"
    );
}

/// The script that fails a runner holding an exchange's keys, as a step runs
/// it (`docs/ci.md`, "The workers' sandbox").
const KEY_CHECK: &str = "./scripts/no-exchange-keys.sh";

/// A step's own lines: the line of its `-`, and each line below it at the
/// depth of that line's key. Deeper lines are a value's, a `run` block's or a
/// `with`'s.
fn step_lines<'a>((_, line, below): &Entry<'a>) -> Vec<&'a str> {
    let depth = line.len() - item(line).len();
    std::iter::once(*line)
        .chain(below.iter().copied().filter(|line| indent(line) == depth))
        .collect()
}

/// Whether the check can read a line of a step's ([`step_lines`]): it holds
/// a key spelled in ASCII letters, digits, `-` and `_`, quoted or not, and
/// under `uses` an action written out on that line, in the characters of
/// `actions/checkout@v4`, `./.github/actions/setup` and `docker://alpine:3`.
/// A step written as a flow mapping (`- { uses: … }`), an alias (`- *step`)
/// or a merge (`<<: *step`) is not read: it could hold any key. Neither is
/// an action in a block scalar, behind an alias or with an escape.
fn step_line_read(line: &str) -> bool {
    key_of(item(line)).is_some_and(|(key, value)| {
        let action = unquote(value);
        let written_out = !action.is_empty()
            && action
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_./@:".contains(c));
        plain_key(key) && (key != "uses" || written_out)
    })
}

/// What a step holds under `key`, without its quotes: on the line of its `-`
/// or below it.
fn step_value<'a>(step: &Entry<'a>, key: &str) -> Option<&'a str> {
    step_lines(step)
        .into_iter()
        .find(|line| key_of(item(line)).is_some_and(|(name, _)| name == key))
        .map(|line| unquote(value(line)))
}

/// Whether a block's `defaults`, a job's or a workflow's, leave a step's
/// `run` as the step writes it: there are none, or `run: shell: bash` alone.
/// A `working-directory` there would run [`KEY_CHECK`] from another
/// directory, and another shell might not run it at all.
fn defaults_kept(block: &[Entry<'_>]) -> bool {
    let Some((_, line, below)) = block.iter().find(|(key, _, _)| *key == "defaults") else {
        return true;
    };
    let pair = |line: &str, key: &str, value: &str| {
        key_of(line.trim()).is_some_and(|(name, held)| name == key && unquote(held) == value)
    };
    let [run, shell] = below.as_slice() else {
        return false;
    };
    value(line).is_empty() && pair(run, "run", "") && pair(shell, "shell", "bash")
}

/// How a job leaves a runner of RunsOn's unchecked for an exchange's keys, if
/// it does: its `runs-on` can give a label of RunsOn's, or one the check
/// cannot read ([`runs_on_asks`]), it checks the repository out, and the step
/// after its checkout is not [`KEY_CHECK`] alone, in the runner's own shell
/// or `bash`: a step that an `if` could skip, that `continue-on-error` lets
/// fail, or that gives the script an `env` or a directory of its own, is not
/// that. So nothing of the repository's runs there before the check has
/// passed on what the job was given. A job that checks nothing out runs none of
/// the repository's files, the script among them. A step's line the check
/// cannot read ([`step_line_read`]), or steps that are not a list below
/// `steps`, could hold a checkout, so they are a breach too, and so are
/// `defaults`, the job's or the workflow's (`workflow_defaults_kept`), that
/// could run the step otherwise than it says ([`defaults_kept`]).
fn key_check_breach(job: &[&str], workflow_defaults_kept: bool) -> Option<String> {
    if runs_on_asks(job).is_ok_and(|asks| asks.is_empty()) {
        return None;
    }
    let keys = entries(job);
    let (_, line, steps) = keys.iter().find(|(key, _, _)| *key == "steps")?;
    let steps = entries(steps);
    let unread = (!value(line).is_empty()).then_some(*line).or_else(|| {
        steps
            .iter()
            .flat_map(step_lines)
            .find(|line| !step_line_read(line))
    });
    if let Some(line) = unread {
        return Some(format!(
            "can take a RunsOn runner, and the check cannot read its steps for a checkout: `{}`",
            line.trim()
        ));
    }
    let checkout = steps.iter().position(|step| {
        step_value(step, "uses")
            .is_some_and(|action| action.to_ascii_lowercase().starts_with("actions/checkout@"))
    })?;
    if !(workflow_defaults_kept && defaults_kept(&keys)) {
        let breach = "can take a RunsOn runner, and `defaults` could run the step after its checkout in another directory or shell";
        return Some(breach.to_string());
    }
    let checked = steps.get(checkout + 1).is_some_and(|step| {
        let alone = step_lines(step).into_iter().all(|line| {
            key_of(item(line)).is_some_and(|(key, _)| ["name", "id", "run", "shell"].contains(&key))
        });
        let shell = step_value(step, "shell");
        alone
            && step_value(step, "run") == Some(KEY_CHECK)
            && shell.is_none_or(|shell| shell == "bash")
    });
    (!checked).then(|| {
        format!("can take a RunsOn runner, and the step after its checkout is not `{KEY_CHECK}`")
    })
}

/// The workflow's jobs that leave a runner of RunsOn's unchecked for an
/// exchange's keys ([`key_check_breach`]), and jobs the reader cannot read.
fn key_checks(text: &str) -> Vec<String> {
    let (jobs, mut breaches) = jobs(text);
    let workflow_defaults_kept = top_level(text).is_ok_and(|top| defaults_kept(&top));
    breaches.extend(jobs.into_iter().filter_map(|(job, _, lines)| {
        key_check_breach(&lines, workflow_defaults_kept)
            .map(|breach| format!("job `{job}` {breach}"))
    }));
    breaches
}

#[test]
fn every_job_that_checks_out_on_a_runs_on_runner_checks_it_for_exchange_keys_first() {
    let breaches = breaches(key_checks);
    assert!(breaches.is_empty(), "{}", breaches.join("\n"));
}

/// What a key holds, without its quotes, where all of it stands on the key's
/// line. A block scalar (`|`, `>-`), or a value that goes on below its line, is
/// not read: what YAML makes of its indentation and its blank lines is no
/// matter for a comparison of lines.
fn one_line<'a>(line: &'a str, below: &[&str]) -> Result<&'a str, String> {
    if below.is_empty() && !value(line).starts_with(['|', '>']) {
        return Ok(unquote(value(line)));
    }
    let line = line.trim();
    Err(format!(
        "`{line}` goes on below its line, which the check cannot compare"
    ))
}

/// The workflows that repeat two jobs of `ci.yml` for another platform, which
/// a maintainer starts (`docs/ci.md`, "Windows and macOS"), each with the `os`
/// its checks are named after.
const BY_HAND: [(&str, &str); 2] = [
    ("macos.yml", "macos-latest"),
    ("windows.yml", "windows-latest"),
];

/// The keys of a step that say what it does and when, which a workflow of
/// [`BY_HAND`] has to repeat.
const STEP_KEYS: [&str; 11] = [
    "name",
    "id",
    "uses",
    "run",
    "if",
    "continue-on-error",
    "background",
    "wait",
    "wait-all",
    "cancel",
    "parallel",
];

/// A step as a workflow of [`BY_HAND`] has to repeat it, in one line: its name,
/// the action or the command it runs, whether later steps run beside it or
/// wait for it, and each input it gives the action, with the matrix's `os`
/// written out. Its `env` and its shell are left out, which
/// differ where a platform has no server or sandbox, and so is `manylinux`,
/// which names a container for Linux. The error names a value that is not on
/// one line ([`one_line`]).
fn step_on((_, line, below): &Entry<'_>, os: &str) -> Result<String, String> {
    // The step's keys as a mapping's, the one on the line of its `-` too.
    let depth = line.len() - item(line).len();
    let first = format!("{}{}", " ".repeat(depth), item(line));
    let lines: Vec<&str> = std::iter::once(first.as_str())
        .chain(below.iter().copied())
        .collect();
    let mut parts = Vec::new();
    for (key, line, below) in entries(&lines) {
        if STEP_KEYS.contains(&key) {
            parts.push(format!("{key}: {}", one_line(line, &below)?));
        } else if key == "with" {
            for (input, line, below) in entries(&below) {
                if input != "manylinux" {
                    parts.push(format!("{input}: {}", one_line(line, &below)?));
                }
            }
        }
    }
    Ok(parts.join("; ").replace("${{ matrix.os }}", os))
}

/// The steps of a workflow's job as another platform than Linux has to run
/// them ([`step_on`]), in order: those that run on Linux alone left out.
fn steps_on(text: &str, job: &str, os: &str) -> Result<Vec<String>, String> {
    let (jobs, _) = jobs(text);
    let (_, _, lines) = jobs
        .iter()
        .find(|(name, _, _)| *name == job)
        .ok_or_else(|| format!("no job `{job}`"))?;
    let keys = entries(lines);
    let (_, _, steps) = keys
        .iter()
        .find(|(key, _, _)| *key == "steps")
        .ok_or_else(|| format!("no steps in job `{job}`"))?;
    entries(steps)
        .iter()
        .filter(|step| step_value(step, "if") != Some("runner.os == 'Linux'"))
        .map(|step| step_on(step, os))
        .collect()
}

/// `macos.yml` and `windows.yml` repeat two jobs of `ci.yml`, and no pull
/// request runs them, so a step changed in one file alone would go unseen
/// until the next dispatch.
#[test]
fn macos_and_windows_run_the_steps_ci_runs_but_for_those_of_linux_alone() {
    let Some(workflows) = workflows() else {
        return;
    };
    let text = |name: &str| {
        workflows
            .iter()
            .find(|(file, _)| file == name)
            .map(|(_, text)| text.as_str())
            .unwrap_or_else(|| panic!("no {name}"))
    };
    for (file, os) in BY_HAND {
        for job in ["checks", "wheel"] {
            let steps = steps_on(text(file), job, os).expect("the steps of the platform");
            assert!(
                steps.len() > 5,
                "{file}: too few steps read in `{job}`: {steps:?}"
            );
            assert_eq!(
                steps,
                steps_on(text("ci.yml"), job, os).expect("the steps of ci.yml"),
                "job `{job}`: {file} is to run the steps of ci.yml's"
            );
        }
    }
}

/// A step that differs in what it runs, or in what it gives its action, is
/// seen, and one of Linux alone, an `env` and `manylinux` are not.
#[test]
fn a_step_another_platform_would_run_otherwise_is_seen_and_what_linux_alone_has_is_not() {
    let steps = |steps: &str| {
        let workflow = format!("name: steps\non: push\njobs:\n  wheel:\n    steps:\n{steps}");
        steps_on(&workflow, "wheel", "windows-latest")
    };
    let read = |text: &str| steps(text).expect("steps on one line each");
    let linux = "      - name: size\n        if: runner.os == 'Linux'\n        run: ./size.sh\n      - name: build\n        uses: a/build@v1\n        with:\n          args: --release\n          manylinux: \"2_28\"\n      - run: ./cli.sh\n        background: true\n      - wait-all:\n      - run: ./test.sh\n        env:\n          SERVER: \"1\"\n      - uses: a/keep@v1\n        with:\n          name: wheel-${{ matrix.os }}\n";
    let windows = "      - name: build\n        uses: a/build@v1\n        with:\n          args: --release\n      - run: ./cli.sh\n        background: true\n      - wait-all:\n      - run: ./test.sh\n      - uses: a/keep@v1\n        with:\n          name: wheel-windows-latest\n";
    assert_eq!(read(windows), read(linux));
    assert_eq!(
        read(windows),
        [
            "name: build; uses: a/build@v1; args: --release",
            "run: ./cli.sh; background: true",
            "wait-all: ",
            "run: ./test.sh",
            "uses: a/keep@v1; name: wheel-windows-latest",
        ]
    );
    for (written, changed) in [
        ("args: --release", "args: --debug"),
        ("a/build@v1", "a/build@v2"),
        ("./test.sh", "./test.sh --quick"),
        ("      - run: ./test.sh\n", ""),
        ("        background: true\n", ""),
        ("      - wait-all:\n", ""),
        ("wheel-windows-latest", "wheel"),
    ] {
        assert_ne!(
            read(&windows.replace(written, changed)),
            read(linux),
            "`{changed}` for `{written}`"
        );
    }

    // A value of more than one line fails, in either file, rather than being
    // read as other text than YAML's: its indentation and its blank lines
    // could make another command of the same words.
    for (written, on_more_lines, named) in [
        (
            "run: ./test.sh",
            "run: |\n          ./test.sh\n          ./more.sh",
            "run: |",
        ),
        (
            "run: ./test.sh",
            "run: ./test.sh\n          --quick",
            "run: ./test.sh",
        ),
        (
            "args: --release",
            "args: >-\n            --release\n\n            --locked",
            "args: >-",
        ),
    ] {
        assert_eq!(
            steps(&windows.replace(written, on_more_lines)),
            Err(format!(
                "`{named}` goes on below its line, which the check cannot compare"
            ))
        );
    }
}

/// The workflow that saves on `main` the entries `ci.yml`'s jobs restore
/// (`docs/ci.md`, "The build cache").
const SEED: &str = "cache.yml";

/// The part of a RunsOn label that puts the job's cache in the stack's bucket,
/// once [`S3_CACHE_ACTION`] has run.
const S3_CACHE: &str = "s3-cache";

/// The action that points a job's cache steps at that bucket.
const S3_CACHE_ACTION: &str = "runs-on/action@v2";

/// How the names of the variables start that `Swatinem/rust-cache` puts in an
/// entry's key, with their values. Its `env-vars` input, which no step sets,
/// would add others.
const KEYED_VARIABLES: [&str; 6] = ["CARGO", "CC", "CFLAGS", "CXX", "CMAKE", "RUST"];

/// How the scripts start that build what a job tests and then test it: the
/// Python package's two and the container profile's. Each but the wheel's
/// check, which builds no dependency of its own, stops after its builds
/// where it is told `--build-only`, as a seed tells it.
const CHECK_SCRIPTS: [&str; 2] = ["./scripts/python-", "./scripts/container-profile-check.sh"];

/// Whether a step's command runs one of [`CHECK_SCRIPTS`].
fn check_script(run: &str) -> bool {
    CHECK_SCRIPTS.iter().any(|script| run.starts_with(script))
}

/// What a job of `ci.yml` or of [`SEED`] keeps its cache entry by, and what it
/// builds into it.
#[derive(Debug, PartialEq)]
struct Cached {
    /// Its `prefix-key`, if it sets one, and its `shared-key`, which has to
    /// hold the job's name and the kind of runner: `key` counts for nothing
    /// beside it.
    key: String,
    /// The toolchains it installs before the cache step, in order: the
    /// action's key holds the version of each.
    toolchains: Vec<String>,
    /// The variables the action's key holds ([`KEYED_VARIABLES`]) that the
    /// workflow, the job or its cache step sets, sorted. An `env` written on
    /// one line stands whole.
    variables: Vec<String>,
    /// Its cargo commands, its script's and its wheel's build, in order, as
    /// `ci.yml` runs them: without the flags that keep a seed from testing.
    builds: Vec<String>,
}

/// The jobs of a workflow that keep a cache entry, by name, and what is wrong
/// with how they do: a `shared-key` that is not the job's, a RunsOn label that
/// does not ask for the stack's bucket, no step that points the cache at it,
/// or, in [`SEED`], a restore, a run of the tests, or a build where the entry
/// is there already.
fn cached_jobs(text: &str, seed: bool) -> (Vec<(String, Cached)>, Vec<String>) {
    let (jobs, mut breaches) = jobs(text);
    let top = top_level(text).unwrap_or_default();
    let mut cached = Vec::new();
    for (job, _, lines) in &jobs {
        let keys = entries(lines);
        let Some((_, _, steps)) = keys.iter().find(|(key, _, _)| *key == "steps") else {
            continue;
        };
        let steps = entries(steps);
        let uses = |step: &Entry<'_>, action: &str| {
            step_value(step, "uses").is_some_and(|used| used.starts_with(action))
        };
        let Some(at) = steps
            .iter()
            .position(|step| uses(step, "Swatinem/rust-cache@"))
        else {
            continue;
        };
        let mut breach = |what: &str| breaches.push(format!("job `{job}` {what}"));
        let asks = runs_on_asks(lines).unwrap_or_default();
        // A job that a rollback sent to GitHub's runner has no label of
        // RunsOn's to ask with, and caches on GitHub's side.
        if !asks.iter().all(|ask| {
            ask.split('/')
                .filter_map(|part| part.strip_prefix("extras="))
                .any(|extras| extras.split('+').any(|extra| extra == S3_CACHE))
        }) {
            breach("keeps a cache entry, and its label does not ask for `s3-cache`");
        }
        if !steps[..at].iter().any(|step| uses(step, S3_CACHE_ACTION)) {
            breach("does not run `runs-on/action@v2` before its cache step");
        }
        let shared_key = step_input(&steps[at], "shared-key").unwrap_or_default();
        if shared_key != format!("{job}-${{{{ runner.environment }}}}") {
            breach("does not name itself and the kind of its runner in its `shared-key`");
        }
        if seed && step_input(&steps[at], "lookup-only") != Some("true") {
            breach("restores an entry where it is to look one up");
        }
        let toolchains = steps[..at]
            .iter()
            .filter(|step| uses(step, "dtolnay/rust-toolchain@"))
            .map(|step| step_on(step, "").expect("a toolchain on one line each"))
            .collect();
        let mut variables: Vec<String> = [&top, &keys, &entries(&steps[at].2)]
            .into_iter()
            .flatten()
            .filter(|(key, _, _)| *key == "env")
            .flat_map(|(_, line, below)| {
                let whole = Some(value(line)).filter(|value| !value.is_empty());
                let set = entries(below).into_iter().filter(|(name, _, _)| {
                    KEYED_VARIABLES
                        .iter()
                        .any(|start| unquote(name).starts_with(start))
                });
                whole
                    .map(str::to_string)
                    .into_iter()
                    .chain(set.map(|(name, line, below)| {
                        format!("{}={}", unquote(name), unquote(&scalar(line, &below)))
                    }))
            })
            .collect();
        variables.sort();
        let mut builds = Vec::new();
        for step in &steps {
            let run = step_value(step, "run").unwrap_or_default();
            let build = if uses(step, "PyO3/maturin-action@") {
                let input = |name: &str| step_input(step, name).unwrap_or_default();
                format!("maturin {} in {}", input("args"), input("manylinux"))
            } else if run.starts_with("cargo ") || check_script(run) {
                run.replace(" --no-run", "").replace(" --build-only", "")
            } else {
                continue;
            };
            let missed = step_value(step, "if") == Some("steps.cache.outputs.cache-hit != 'true'");
            if seed && !missed {
                breach("builds where `main` has the entry already");
            }
            // A seed that ran the tests would take the time it is to save.
            if seed
                && ((run.starts_with("cargo test") || run.starts_with("cargo nextest"))
                    && !run.contains(" --no-run")
                    || check_script(run) && !run.contains(" --build-only"))
            {
                breach("runs tests");
            }
            builds.push(build);
        }
        cached.push((
            job.to_string(),
            Cached {
                key: format!(
                    "{} {shared_key}",
                    step_input(&steps[at], "prefix-key").unwrap_or_default()
                ),
                toolchains,
                variables,
                builds,
            },
        ));
    }
    (cached, breaches)
}

/// How [`SEED`] and `ci.yml` differ in an entry one saves and the other
/// restores. A command `ci.yml` runs that builds no dependency (`cargo fmt`),
/// or none that the tests' build does not (`cargo test --doc`), is not the
/// seed's to run, nor is the wheel's check, which finds the binary its job has
/// built. cargo-nextest builds what `cargo test` does, by that command, and
/// the other script takes a Python more to test on.
fn unseeded(ci: &str, seed: &str) -> Vec<String> {
    let (restored, mut breaches) = cached_jobs(ci, false);
    let (saved, more) = cached_jobs(seed, true);
    breaches.extend(more);
    for (job, wanted) in &restored {
        let Some((_, seeded)) = saved.iter().find(|(name, _)| name == job) else {
            breaches.push(format!("job `{job}` has no entry from `main`"));
            continue;
        };
        if (&seeded.key, &seeded.toolchains, &seeded.variables)
            != (&wanted.key, &wanted.toolchains, &wanted.variables)
        {
            breaches.push(format!(
                "job `{job}` restores another entry than `main` saves"
            ));
        }
        let builds: Vec<String> = wanted
            .builds
            .iter()
            .filter(|build| {
                !build.starts_with("cargo fmt")
                    && !build.starts_with("cargo test --doc ")
                    && !build.starts_with("./scripts/python-wheel-check.sh ")
            })
            .map(|build| {
                if build.starts_with("./scripts/python-package-check.sh ") {
                    build.split(' ').take(2).collect::<Vec<_>>().join(" ")
                } else {
                    build.replace("cargo nextest run --profile ci ", "cargo test ")
                }
            })
            .collect();
        if seeded.builds != builds {
            breaches.push(format!(
                "job `{job}` builds {builds:?}, and its seed {:?}",
                seeded.builds
            ));
        }
    }
    for (job, _) in &saved {
        if !restored.iter().any(|(name, _)| name == job) {
            breaches.push(format!("job `{job}` saves an entry no job restores"));
        }
    }
    breaches
}

/// The text of `ci.yml` and of [`SEED`], or none in the packaged crate.
fn ci_and_seed() -> Option<(String, String)> {
    let workflows = workflows()?;
    let text = |name: &str| {
        workflows
            .iter()
            .find(|(file, _)| file == name)
            .map(|(_, text)| text.clone())
            .unwrap_or_else(|| panic!("no {name}"))
    };
    Some((text("ci.yml"), text(SEED)))
}

#[test]
fn main_saves_the_cache_entry_of_each_ci_job_that_builds_under_its_key_from_its_builds() {
    let Some((ci, seed)) = ci_and_seed() else {
        return;
    };
    let (restored, _) = cached_jobs(&ci, false);
    let names: Vec<&str> = restored.iter().map(|(job, _)| job.as_str()).collect();
    assert_eq!(
        names,
        [
            "checks",
            "package",
            "postgres",
            "python",
            "container",
            "wheel"
        ]
    );
    let breaches = unseeded(&ci, &seed);
    assert!(breaches.is_empty(), "{}", breaches.join("\n"));
    // On `main`, whose entries every pull request can read, and never on a
    // pull request, whose own run would save them under its own scope.
    assert_eq!(
        events(&seed),
        Some(vec!["push", "schedule", "workflow_dispatch"])
    );
}

#[test]
fn a_seed_that_would_save_an_entry_no_job_restores_or_miss_a_build_is_a_breach() {
    let Some((ci, seed)) = ci_and_seed() else {
        return;
    };
    // A rollback to GitHub's runners changes `ci.yml` alone, and has to pass
    // while RunsOn is down (`docs/ci.md`, "Rolling back to GitHub's runners").
    let rolled_back: String = ci
        .lines()
        .filter(|line| !line.trim_start().starts_with("runner: runs-on="))
        .map(|line| match line.split_once("runs-on: ${{") {
            Some((indent, rest)) if rest.contains("format('runs-on=") => {
                format!("{indent}runs-on: ubuntu-latest\n")
            }
            _ => format!("{line}\n"),
        })
        .collect();
    assert!(!rolled_back.contains("cpu-linux-x64"));
    assert_eq!(unseeded(&rolled_back, &seed), Vec::<String>::new());

    let hit = "        if: steps.cache.outputs.cache-hit != 'true'\n";
    for (in_ci, written, changed, breach) in [
        // the key, on either side
        (
            false,
            "shared-key: package-",
            "shared-key: pack-",
            "in its `shared-key`",
        ),
        (
            true,
            "shared-key: python-${{ runner.environment }}",
            "key: python",
            "in its `shared-key`",
        ),
        (
            false,
            "          shared-key: wheel-",
            "          prefix-key: v1-rust\n          shared-key: wheel-",
            "restores another entry",
        ),
        // a toolchain the other side does not have
        (
            false,
            "      - uses: dtolnay/rust-toolchain@1.89\n",
            "",
            "restores another entry",
        ),
        (
            true,
            "rust-toolchain@1.89",
            "rust-toolchain@1.90",
            "restores another entry",
        ),
        // a variable of the key set otherwise, or on one side alone
        (
            false,
            "CARGO_PROFILE_DEV_DEBUG: \"0\"",
            "CARGO_PROFILE_DEV_DEBUG: \"1\"",
            "restores another entry",
        ),
        (
            true,
            "      CARGO_PROFILE_TEST_DEBUG: \"0\"\n",
            "",
            "restores another entry",
        ),
        (
            false,
            "\njobs:\n",
            "\nenv:\n  RUSTFLAGS: -Dwarnings\n\njobs:\n",
            "restores another entry",
        ),
        (
            true,
            "\njobs:\n",
            "\nenv: { RUSTFLAGS: -Dwarnings }\n\njobs:\n",
            "restores another entry",
        ),
        // a build changed on one side
        (
            true,
            "check --locked --all-targets\n",
            "check --all-targets\n",
            "and its seed",
        ),
        (false, "target/wheel", "target/other", "and its seed"),
        (
            true,
            "run: cargo build --locked\n",
            "run: mkdir -p target\n",
            "and its seed",
        ),
        (false, "\"2_28\"", "\"2_34\"", "and its seed"),
        (
            false,
            " --no-default-features --locked --no-run",
            " --locked --no-run",
            "and its seed",
        ),
        // the bucket, asked for by the label and by the step
        (
            true,
            "/extras=s3-cache'",
            "'",
            "does not ask for `s3-cache`",
        ),
        (false, "extras=s3-cache/", "", "does not ask for `s3-cache`"),
        (
            false,
            "      - uses: runs-on/action@v2\n",
            "",
            "before its cache step",
        ),
        // a seed that works for nothing
        (false, " --no-run", "", "runs tests"),
        (false, " --build-only", "", "runs tests"),
        (
            false,
            "container-profile-check.sh --build-only",
            "container-profile-check.sh",
            "runs tests",
        ),
        // a script's build changed on one side
        (
            true,
            "container-profile-check.sh python3.11",
            "container-profile-check.sh python3.12",
            "and its seed",
        ),
        (false, hit, "", "has the entry already"),
        (
            false,
            "lookup-only: true",
            "lookup-only: false",
            "look one up",
        ),
        // a job on one side alone
        (
            false,
            "\n  python:\n",
            "\n  snake:\n",
            "has no entry from `main`",
        ),
        (false, "\n  python:\n", "\n  snake:\n", "no job restores"),
    ] {
        let text = if in_ci { &ci } else { &seed };
        // a rollback's own `ci.yml` has no label to take the bucket from
        if in_ci && written.contains("s3-cache") && !ci.contains("cpu-linux-x64") {
            continue;
        }
        assert!(text.contains(written), "`{written}` is in the workflow");
        let other = text.replace(written, changed);
        let found = if in_ci {
            unseeded(&other, &seed)
        } else {
            unseeded(&ci, &other)
        };
        assert!(
            found.iter().any(|found| found.contains(breach)),
            "`{changed}` for `{written}`: {found:?}"
        );
    }
}

/// The revision a scan takes its runner check from: a pull request's base,
/// or the commit of any other run (`docs/ci.md`, "Runners and untrusted
/// code").
const BASE_REVISION: &str = "${{ github.event.pull_request.base.sha || github.sha }}";

/// What a step's `with` gives `input`, without its quotes, if it gives it.
fn step_input<'a>((_, _, below): &Entry<'a>, input: &str) -> Option<&'a str> {
    let keys = entries(below);
    let (_, _, with) = keys.iter().find(|(key, _, _)| *key == "with")?;
    entries(with)
        .into_iter()
        .find(|(key, _, _)| *key == input)
        .map(|(_, line, _)| unquote(value(line)))
}

#[test]
fn each_scan_checks_its_runner_with_the_base_revisions_script_before_it_checks_out_the_revision_it_scans()
 {
    let Some(workflows) = workflows() else {
        return;
    };
    for (workflow, scan) in [("codeql.yml", "analyze"), ("gitleaks.yml", "scan")] {
        let (_, text) = workflows
            .iter()
            .find(|(name, _)| name == workflow)
            .expect("the scan's workflow");
        let (jobs, unreadable) = jobs(text);
        assert!(unreadable.is_empty(), "{workflow}: {unreadable:?}");
        let (_, _, lines) = jobs
            .iter()
            .find(|(job, _, _)| *job == scan)
            .expect("the scan's job");
        let keys = entries(lines);
        let (_, _, steps) = keys
            .iter()
            .find(|(key, _, _)| *key == "steps")
            .expect("the job's steps");
        let steps = entries(steps);
        let checkouts: Vec<usize> = (0..steps.len())
            .filter(|at| {
                step_value(&steps[*at], "uses")
                    .is_some_and(|action| action.starts_with("actions/checkout@"))
            })
            .collect();
        // The base revision, the check its script makes, then the revision
        // to scan, before any other step: nothing of that revision runs
        // before the scan that judges it.
        assert_eq!(
            checkouts,
            [0, 2],
            "{workflow}: `{scan}` checks out first and third"
        );
        assert_eq!(
            step_input(&steps[0], "ref"),
            Some(BASE_REVISION),
            "{workflow}: `{scan}` checks out the base revision first"
        );
        assert_eq!(
            step_value(&steps[1], "run"),
            Some(KEY_CHECK),
            "{workflow}: `{scan}` checks its runner from the base revision"
        );
        assert_eq!(
            step_input(&steps[2], "ref"),
            None,
            "{workflow}: `{scan}` scans the revision its run is for"
        );
    }
}

/// The policy `docs/ci.md` prescribes, kept: the five rules find nothing.
const KEPT: &str = r##"name: kept

on:
  pull_request:
    branches: [main]
  push:
    branches: [main]
    paths: [
      "src/**",
      "Cargo.toml"
    ]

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
      # does a command's flag or variable
      - run: cargo test --runner=any
      - run: cpu=4 pool=small ./bench.sh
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
    needs: [
      build,
      matrix
    ]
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
        (
            format!("{header}on: [push, !!str pull_request_target] # a tag\n{unguarded}"),
            privileged_triggers,
            says(&[
                "names `pull_request_target`",
                "has no `on` the check can read",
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
            says(&["holds `{` among its jobs, which the check cannot read"]),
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
        // a line of a block scalar is its text, though it starts with a `#`, and
        // YAML joins a `- ` further in to the item above it
        (
            KEPT.replace(
                "    runs-on: ${{ matrix.os }}\n",
                "    runs-on: >-\n      # a runner\n      ${{ matrix.os }}\n",
            ),
            fork_routing,
            vec![unsent("checks")],
        ),
        (
            KEPT.replace(
                "        os: [ubuntu-latest, macos-latest, windows-latest]\n",
                "        os:\n          - ubuntu-latest\n            - macos-latest\n",
            ),
            fork_routing,
            vec![unsent("checks")],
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
                    "on:\n  pull_request:\n    branches: [main]\n  push:\n    branches: [main]\n    paths: [\n      \"src/**\",\n      \"Cargo.toml\"\n    ]\n",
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

/// Values on several lines, as YAML lets a workflow lay them out: each goes on
/// right of its key, but for the end of a list.
const LAID_OUT: &str = r##"--- # a comment's "quote" and { open nothing
name:
    "a value on a line of its own
  goes on left of where it starts"

on:
  push:
    branches: [ # a comment's "quote" and [ open nothing
      main,
# and nor do these: " [
      "release/**"
]

permissions:
  contents: read

jobs:
  build:
    name: the crate's [first job
      "and its name goes on
    runs-on: ubuntu-latest
    timeout-minutes: 5
    env: {
      A: "b [
        c # in quotes",
      D: 'it''s [',
      E: it's # text
      , F: a plain scalar
      'goes on,
      "G":"h # in quotes", 'I':'j # in quotes',
      ? 'k # in quotes' : &k, L: [&l], M: {N: &n}
    }
    steps:
      - run: |
          "a block scalar's quotes and [ are its text

          and: 'so are these
      - run: >-
          "and those of a folded one
      - run: &script |
          'and those of one behind an anchor
      - run: echo it goes on

          "after a blank line
      - name: ?a
        run: :b:[ "c":'d
      - env:
          &key KEY: "a value
            that goes on right of the anchor"
      - name: 'it''s
          one name \'
        run: "echo \"a \
          b\""
  test:
    runs-on: ubuntu-latest
    timeout-minutes: 5
    env: { MESSAGE: hello 'world }
    steps:
      - run: cargo test
"##;

/// A workflow whose job `build` holds `keys` among its own.
fn build_holds(keys: &str) -> String {
    format!(
        "name: astray\n\non: push\n\npermissions:\n  contents: read\n\njobs:\n  build:\n    runs-on: ubuntu-latest\n    timeout-minutes: 5\n    {keys}\n"
    )
}

/// Holds each rule to fail a workflow: with `breach` alone, and the rule that
/// reads only the workflow's `on` with that it has none.
fn assert_no_rule_follows(workflow: &str, breach: &str) {
    let rules: [Rule; 4] = [token_grants, fork_routing, timeouts, runner_sizes];
    for rule in rules {
        assert_eq!(rule(workflow), [breach], "{workflow}");
    }
    let found = privileged_triggers(workflow);
    assert_eq!(found, ["has no `on` the check can read"], "{workflow}");
}

#[test]
fn a_value_that_goes_on_at_or_left_of_its_key_fails_the_rules_and_one_right_of_it_does_not() {
    // a line of spaces alone within a block scalar is no line of the workflow
    let spaced = LAID_OUT.replace("are its text\n\n", "are its text\n            \n");
    assert_ne!(spaced, LAID_OUT);
    let rules: [Rule; 5] = [
        privileged_triggers,
        token_grants,
        fork_routing,
        timeouts,
        runner_sizes,
    ];
    for workflow in [LAID_OUT, &spaced] {
        for rule in rules {
            assert_eq!(rule(workflow), Vec::<String>::new());
        }
        let (read, _) = jobs(workflow);
        let read: Vec<&str> = read.into_iter().map(|(job, _, _)| job).collect();
        assert_eq!(read, ["build", "test"]);
    }
    let goes_on = |line: &str| {
        format!("goes on with a value at or left of its key, which the check cannot read: `{line}`")
    };
    // each line reads as a key of the job's, of the workflow's or of `jobs`,
    // though YAML takes it for part of the value above it: in quotes, behind
    // an anchor, in a list's item, or one within another, in an explicit key,
    // or its value, under a key with a quote in it, in a flow collection, after
    // an item whose quote ends behind a `#`, a comment with a bracket in it, a
    // quote that is text, a key in quotes or an explicit key's `?`, and in a
    // key in quotes beside a block scalar's
    for (keys, line) in [
        ("name: \"it's\nenv: #\"", "env: #\""),
        ("name: &a\t'a\n  test: #'", "test: #'"),
        (
            "name: 'a\n    runs-on: ubuntu-latest #'",
            "runs-on: ubuntu-latest #'",
        ),
        (
            "env:\n      ? \"a: b\n    needs: #\"\n      : c",
            "needs: #\"",
        ),
        (
            "env:\n      ? a\n      : \"b\n    strategy: #\"",
            "strategy: #\"",
        ),
        ("needs:\n      - a\n      - \"b\n      - c #\"", "- c #\""),
        ("needs:\n      - - \"a\n        b #\"", "b #\""),
        ("env:\n      A \"B: \"c\n    if: #\"", "if: #\""),
        (
            "env:\n      {A: b,\n    timeout-minutes: 5,\n      C: d}",
            "timeout-minutes: 5,",
        ),
        (
            "needs: [\"a\n      b #\"\n      , \"c ]\n    uses: ./d.yml #\"]",
            "uses: ./d.yml #\"]",
        ),
        ("needs: [a\t# ]\n      ,\n    if: b]", "if: b]"),
        ("needs: [a,# ]\n    if: b]", "if: b]"),
        ("env: {A: it's, B: 'c\n    name: #'}", "name: #'}"),
        ("env: {\"A\":\"b\n    if: #\"}", "if: #\"}"),
        ("env: {? \"a\n    needs: #\" : b}", "needs: #\" : b}"),
        (
            "steps:\n      - run: |\n          a\n        \"env\":\n          B: \"c\n    permissions: {} #\"",
            "permissions: {} #\"",
        ),
    ] {
        assert_no_rule_follows(&build_holds(keys), &goes_on(line));
    }
    // and so does one of a list at the workflow's left edge, or the whole
    // workflow, in a mapping behind its `---`
    let workflow = build_holds("needs: a #\"}");
    for (key, value, line) in [
        ("on: push", "on:\n- \"a\n- push #\"", "- push #\""),
        ("name: astray", "--- {\"name\":\"astray", "on: push"),
    ] {
        assert_no_rule_follows(&workflow.replace(key, value), &goes_on(line));
    }
}

#[test]
fn what_parsers_read_in_ways_of_their_own_fails_the_rules() {
    // a job behind a comment that ends at another break than a newline, one
    // behind a byte order mark, and a name that ends in a no-break space
    for (keys, character) in [
        ("# a\r  test:\n    runs-on: self-hosted", "\\u{d}"),
        ("# a\u{85}  test:\n    runs-on: self-hosted", "\\u{85}"),
        ("# a\u{2028}  test:\n    runs-on: self-hosted", "\\u{2028}"),
        ("# a\u{2029}  test:\n    runs-on: self-hosted", "\\u{2029}"),
        ("\n\u{feff} test:\n    runs-on: self-hosted", "\\u{feff}"),
        ("environment: ubuntu-latest\u{a0}", "\\u{a0}"),
    ] {
        assert_no_rule_follows(
            &build_holds(keys),
            &format!("holds the character `{character}`, which the check cannot read"),
        );
    }
    // a tag, which YAML takes a condition's `!` for too, an anchor or an alias
    // with a colon in its name, and, in a flow collection, a `?` or a `:` that
    // nothing separates from a quote or a bracket
    for node in [
        "if: !cancelled()",
        "name: !!str \"a # b\"",
        "needs: [!<tag:yaml.org,2002:str> \"a, b\"]",
        "env: {&a:'b' : c}",
        "env: {A: *a:'b'}",
        "env: {?'a' : b}",
        "needs: [:'a']",
        "env: {A:['b']}",
        "env: {A:{'b': c}}",
    ] {
        assert_no_rule_follows(
            &build_holds(node),
            &format!("holds `{node}`, which the check cannot read"),
        );
    }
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
    let windows_not = |asked: &str| {
        vec![format!(
            "job `matrix` asks for the Windows runner `{asked}`, not `image=windows25-full-x64/cpu=4/family=m8i`"
        )]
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
        // a job that calls another workflow and states one, where GitHub
        // takes none
        (
            KEPT.replace("  reusable:\n", "  reusable:\n    timeout-minutes: 30\n"),
            timeouts,
            says(&[
                "job `reusable` calls another workflow, and GitHub takes no `timeout-minutes` there",
            ]),
        ),
        (
            "name: breach\n\non: push\n\npermissions:\n  contents: read\n\njobs: {build: {runs-on: ubuntu-latest}}\n".to_string(),
            timeouts,
            says(&["writes its `jobs` on one line, which the check cannot read"]),
        ),
        // a runner other than the two-vCPU Linux one, from `format`, a matrix
        // or the literal a fork gets, one sized by a label or taken from a
        // pool, and each once, though two operands read the matrix's `os`
        (
            build_takes("runner=8cpu-linux-x64"),
            runner_sizes,
            says(&["job `build` names the RunsOn runner `8cpu-linux-x64`, not `2cpu-linux-x64`"]),
        ),
        (
            leg_takes("runner=2cpu-linux-arm64"),
            runner_sizes,
            says(&[
                "job `matrix` names the RunsOn runner `2cpu-linux-arm64`, not `2cpu-linux-x64`",
            ]),
        ),
        (
            leg_takes("runner=2cpu-windows-x64"),
            runner_sizes,
            says(&[
                "job `matrix` names the RunsOn runner `2cpu-windows-x64`, not `2cpu-linux-x64`",
            ]),
        ),
        (
            leg_takes("runner=2cpu-linux-x64-large"),
            runner_sizes,
            says(&[
                "job `matrix` names the RunsOn runner `2cpu-linux-x64-large`, not `2cpu-linux-x64`",
            ]),
        ),
        (
            KEPT.replace(
                "(matrix.os || 'ubuntu-latest')",
                "(matrix.os || 'runs-on/runner=4cpu-linux-x64')",
            ),
            runner_sizes,
            says(&["job `matrix` names the RunsOn runner `4cpu-linux-x64`, not `2cpu-linux-x64`"]),
        ),
        (
            KEPT.replace(
                "[ubuntu-latest, macos-latest]",
                "[runs-on/runner=4cpu-linux-x64, runs-on/cpu=8]",
            ),
            runner_sizes,
            says(&[
                "job `matrix` names the RunsOn runner `4cpu-linux-x64`, not `2cpu-linux-x64`",
                "job `matrix` sizes a RunsOn runner by a label: `cpu=8`",
            ]),
        ),
        (
            build_takes("runner=2cpu-linux-x64/cpu=4"),
            runner_sizes,
            says(&["job `build` sizes a RunsOn runner by a label: `cpu=4`"]),
        ),
        (
            leg_takes("family=c7"),
            runner_sizes,
            says(&["job `matrix` sizes a RunsOn runner by a label: `family=c7`"]),
        ),
        (
            leg_takes("runner=4cpu-linux-x64/ram=32"),
            runner_sizes,
            says(&[
                "job `matrix` names the RunsOn runner `4cpu-linux-x64`, not `2cpu-linux-x64`",
                "job `matrix` sizes a RunsOn runner by a label: `ram=32`",
            ]),
        ),
        (
            leg_takes("pool=small-x64"),
            runner_sizes,
            says(&["job `matrix` takes a RunsOn runner from a pool: `pool=small-x64`"]),
        ),
        // Windows on another runner than the one the page counts: of another
        // size or family, on another image, of a size or a family it leaves
        // to RunsOn, with a part beside the three, or on the Linux runner
        (
            leg_takes("image=windows25-full-x64/cpu=8/family=m8i"),
            runner_sizes,
            windows_not("image=windows25-full-x64/cpu=8/family=m8i"),
        ),
        (
            leg_takes("image=windows25-full-x64/cpu=4/family=m8i+c8i"),
            runner_sizes,
            windows_not("image=windows25-full-x64/cpu=4/family=m8i+c8i"),
        ),
        (
            leg_takes("image=windows22-full-x64/cpu=4/family=m8i"),
            runner_sizes,
            windows_not("image=windows22-full-x64/cpu=4/family=m8i"),
        ),
        (
            leg_takes("image=windows25-full-x64/family=m8i"),
            runner_sizes,
            windows_not("image=windows25-full-x64/family=m8i"),
        ),
        (
            leg_takes("image=windows25-full-x64/cpu=4"),
            runner_sizes,
            windows_not("image=windows25-full-x64/cpu=4"),
        ),
        (
            leg_takes("image=windows25-full-x64/cpu=4/family=m8i/ram=64"),
            runner_sizes,
            windows_not("image=windows25-full-x64/cpu=4/family=m8i/ram=64"),
        ),
        (
            leg_takes("image=windows25-full-x64/cpu=4/family=m8i/cpu=8"),
            runner_sizes,
            windows_not("image=windows25-full-x64/cpu=4/family=m8i/cpu=8"),
        ),
        (
            leg_takes("image=windows25-full-x64/cpu=4/family=m8i/pool=windows"),
            runner_sizes,
            windows_not("image=windows25-full-x64/cpu=4/family=m8i/pool=windows"),
        ),
        (
            leg_takes("runner=2cpu-linux-x64/image=windows25-full-x64"),
            runner_sizes,
            windows_not("runner=2cpu-linux-x64/image=windows25-full-x64"),
        ),
        // the Windows runner's size and family without its image, which would
        // size a Linux one
        (
            leg_takes("cpu=4/family=m8i"),
            runner_sizes,
            says(&[
                "job `matrix` sizes a RunsOn runner by a label: `cpu=4`",
                "job `matrix` sizes a RunsOn runner by a label: `family=m8i`",
            ]),
        ),
        // a label put together from a matrix's values, though its legs make the
        // two-vCPU runner alone: a value counts beside each of another's, and
        // beside none
        (
            KEPT.replace(
                "[ubuntu-latest, macos-latest, windows-latest]\n    runs-on: ${{ matrix.os }}",
                "[2cpu-linux-x64]\n    runs-on: runs-on/runner=${{ matrix.os }}",
            ),
            runner_sizes,
            says(&["job `checks` names the RunsOn runner ``, not `2cpu-linux-x64`"]),
        ),
        (
            KEPT.replace(
                "        os: [ubuntu-latest, macos-latest, windows-latest]\n    runs-on: ${{ matrix.os }}",
                "        include:\n          - head: runs-on/runner=2\n            tail: cpu-linux-x64\n          - head: runs-on/runner=\n            tail: 2cpu-linux-x64\n    runs-on: ${{ format('{0}{1}', matrix.head || 'runs-on/runner=', matrix.tail || '2cpu-linux-x64') }}",
            ),
            runner_sizes,
            says(&[
                "job `checks` names the RunsOn runner `22cpu-linux-x64`, not `2cpu-linux-x64`",
                "job `checks` names the RunsOn runner `cpu-linux-x64`, not `2cpu-linux-x64`",
            ]),
        ),
        // a list at the depth of a key whose line ends in a space
        (
            KEPT.replace(
                "        os: [ubuntu-latest, macos-latest, windows-latest]\n",
                "        os: \n        - runs-on/cpu=4\n",
            ),
            runner_sizes,
            says(&["job `checks` sizes a RunsOn runner by a label: `cpu=4`"]),
        ),
        // the texts an expression gives where its last condition fails
        (
            build_takes("runner=2cpu-linux-x64").replacen(
                "github.run_id) }}\n",
                "github.run_id) }}${{ vars.FAST && '' }}\n",
                1,
            ),
            runner_sizes,
            says(&[
                "job `build` names the RunsOn runner `2cpu-linux-x640`, not `2cpu-linux-x64`",
                "job `build` names the RunsOn runner `2cpu-linux-x64false`, not `2cpu-linux-x64`",
            ]),
        ),
        // a job that holds a list whose end stands at the file's left edge
        (
            KEPT.replace("      matrix\n    ]\n", "      matrix\n]\n").replace(
                "  scan:\n    runs-on: ubuntu-latest\n",
                "  scan:\n    runs-on: runs-on/runner=4cpu-linux-x64\n",
            ),
            runner_sizes,
            says(&["job `scan` names the RunsOn runner `4cpu-linux-x64`, not `2cpu-linux-x64`"]),
        ),
        // a matrix the reader cannot read, or a value in it, and a job that
        // names no runner, or whose runners are another repository's to name
        (
            KEPT.replace(
                "[ubuntu-latest, macos-latest, windows-latest]",
                "${{ fromJSON(vars.OSES) }}",
            ),
            runner_sizes,
            says(&[
                "job `checks` takes a runner from `fromJSON(vars.OSES)`, which the check cannot read",
            ]),
        ),
        (
            KEPT.replace(
                "          - os: ubuntu-latest\n",
                "          - {os: runs-on/runner=4cpu-linux-x64}\n          - os: ubuntu-latest\n",
            ),
            runner_sizes,
            says(&["job `matrix` takes a runner from `matrix.os`, which the check cannot read"]),
        ),
        (
            leg_takes("runner=${{ matrix.size }}"),
            runner_sizes,
            says(&["job `matrix` takes a runner from `matrix.size`, which the check cannot read"]),
        ),
        (
            KEPT.replace("  scan:\n    runs-on: ubuntu-latest\n", "  scan:\n"),
            runner_sizes,
            says(&["job `scan` names no runner the check can read"]),
        ),
        (
            KEPT.replace(
                "    uses: ./.github/workflows/reusable.yml\n",
                "    uses: octo-org/ci/.github/workflows/build.yml@v1\n",
            ),
            runner_sizes,
            says(&[
                "job `reusable` calls a workflow of another repository, whose runners the check cannot see",
            ]),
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

#[test]
fn the_runner_rule_reads_every_label_a_runs_on_can_give_and_fails_one_it_cannot_read() {
    // on a schedule alone, so that the third rule lets the job take any runner
    let nightly = |runs_on: &str| {
        format!(
            "name: nightly\n\non:\n  schedule:\n    - cron: \"43 4 * * *\"\n\npermissions:\n  contents: read\n\njobs:\n  nightly:\n    timeout-minutes: 30\n    runs-on: {runs_on}\n    steps:\n      - run: cargo test\n"
        )
    };
    let legs = |runs_on: &str, pilot: &str| {
        nightly(&format!(
            "{runs_on}\n    strategy:\n      matrix:\n        include:\n          - os: macos-latest\n          - os: ubuntu-latest\n            {pilot}"
        ))
    };
    // the four-vCPU runner in each form a label takes, or put together by an
    // expression, however it is spaced: from a literal, by `format`, behind a
    // condition, where one fails, or on the leg that has no `size`
    for workflow in [
        nightly("runs-on/runner=4cpu-linux-x64"),
        nightly("runs-on/Runner=4CPU-linux-x64"),
        nightly("runs-on=${{ github.run_id }},runner=4cpu-linux-x64"),
        nightly("[runs-on, \"runner=4cpu-linux-x64\"] # two vCPUs"),
        nightly("\n      - runs-on\n      - runner=4cpu-linux-x64"),
        nightly("runs-on/${{ 'run' }}ner=4cpu-linux-x64"),
        nightly("${{ format('runs-on={0}/{1}ner=4cpu-linux-x64', github.run_id, 'run') }}"),
        nightly("${{format('runs-on={0}/{1}ner=4cpu-linux-x64',github.run_id,'run')}}"),
        nightly("${{ format ( 'runs-on/{0}' , ( 'runner=4cpu-linux-x64' ) ) }}"),
        nightly(">-\n      ${{format('runs-on={0}/runner=4cpu-linux-x64',\n      github.run_id)}}"),
        nightly("${{github.ref=='a||b'&&'runs-on/runner=4cpu-linux-x64'||'ubuntu-latest'}}"),
        nightly("runs-on/${{ vars.FAST && 'x' }}runner=4cpu-linux-x64"),
        legs("runs-on/run${{ matrix.size }}ner=4cpu-linux-x64", "size: x"),
        legs(
            "${{ format('runs-on/{0}ner=4cpu-linux-x64', matrix.size || 'run') }}",
            "size: x",
        ),
    ] {
        let found = runner_sizes(&workflow);
        let expected =
            ["job `nightly` names the RunsOn runner `4cpu-linux-x64`, not `2cpu-linux-x64`"];
        assert_eq!(found, expected, "{workflow}");
    }
    // each part the reader refuses, since it could be any runner
    for (workflow, part) in [
        // a label with an escape, alone or in a list
        (
            nightly("\"runs-on=1/runner\\u003d4cpu-linux-x64\""),
            "runs-on=1/runner\\u003d4cpu-linux-x64",
        ),
        (
            nightly("\n      - runs-on\n      - \"r\\u0075nner=4cpu-linux-x64\""),
            "r\\u0075nner=4cpu-linux-x64",
        ),
        // an anchor, an alias, a list in a list, a space, and a `#` that starts
        // no comment, in quotes or within a word
        (nightly("&size cpu=4"), "&size cpu=4"),
        (nightly("*size"), "*size"),
        (nightly("[[cpu=4]]"), "[cpu=4]"),
        (nightly("'runs-on /cpu=4'"), "runs-on /cpu=4"),
        (nightly("\"runs-on /x=1 #/cpu=4\""), "runs-on /x=1 #/cpu=4"),
        // a value that goes on below its line, quoted, in a list or in a
        // block scalar, whose `#` is text, an item further in than the first,
        // which YAML joins to it, and a runner group
        (
            nightly("\"runs-on/run\\\n      ner=4cpu-linux-x64\""),
            "runs-on: \"runs-on/run\\",
        ),
        (
            nightly("[runs-on,\n      runner=4cpu-linux-x64]"),
            "runs-on: [runs-on,",
        ),
        (nightly("|\n      runs-on #/cpu=4"), "runs-on: |"),
        (
            nightly(">-\n      ${{ 'ubuntu-latest' }}\n\n      # /cpu=4"),
            "runs-on: >-",
        ),
        (nightly("\n      - >-\n        runs-on #/cpu=4"), "runs-on:"),
        (
            nightly("\n      - runs-on\n        - runner=2cpu-linux-x64"),
            "runs-on:",
        ),
        (nightly("\n      group: large"), "runs-on:"),
        // an expression that reads what the check does not, behind a condition,
        // before an alternative or in a `format`, a literal that holds more
        // than a label, a comparison, of two groups too, a `format` of no
        // literal or short of an argument, an operator, a quote or a parenthesis
        // too many, and an expression without its end
        (nightly("${{ vars.LINUX_RUNNER }}"), "vars.LINUX_RUNNER"),
        (
            nightly("runs-on=${{ github.run_id }}/runner=${{ inputs.size }}"),
            "inputs.size",
        ),
        (
            nightly("${{ github.event_name == 'push' && needs.plan.outputs.size || 'cpu=2' }}"),
            "needs.plan.outputs.size",
        ),
        (nightly("${{ inputs.size||'cpu=2' }}"), "inputs.size"),
        (
            nightly("${{ format('runs-on/{0}', fromJSON(vars.SIZE)) }}"),
            "fromJSON(vars.SIZE)",
        ),
        (nightly("${{ 'cpu=4 == 4' }}"), "'cpu=4 == 4'"),
        (
            nightly("runs-on=${{ github.event_name == 'push' }}/runner=2cpu-linux-x64"),
            "github.event_name == 'push'",
        ),
        (
            nightly("${{ (vars.A || 'x') == ('y' && 'cpu=2') }}"),
            "vars.A || 'x') == ('y' && 'cpu=2'",
        ),
        (
            nightly("${{ format(vars.LABEL, github.run_id) }}"),
            "format(vars.LABEL, github.run_id)",
        ),
        (
            nightly("${{ format('runs-on={0}/runner={1}', github.run_id) }}"),
            "runs-on=0/runner={1}",
        ),
        (nightly("${{ 'cpu=2'|||'cpu=2' }}"), "|'cpu=2'"),
        (nightly("${{ 'cpu=2 }}"), "'cpu=2"),
        (nightly("${{ 'cpu=2') }}"), "'cpu=2')"),
        (nightly("runs-on/${{ 'cpu=2'"), "runs-on/${{ 'cpu=2'"),
        // a matrix's variable where the job has no matrix, or below another
        (nightly("${{ matrix.os }}"), "matrix.os"),
        (
            legs(
                "${{ matrix.target.runner }}",
                "target:\n              runner: cpu=4",
            ),
            "matrix.target.runner",
        ),
    ] {
        let found = runner_sizes(&workflow);
        let expected = [format!(
            "job `nightly` takes a runner from `{part}`, which the check cannot read"
        )];
        assert_eq!(found, expected, "{workflow}");
    }
    // a mark that RunsOn's labels do not hold
    for mark in "#&*!|'\"\\[]{}$ ".chars() {
        let label = format!("runs-on/x=a{mark}b");
        let expected = [format!(
            "job `nightly` takes a runner from `{label}`, which the check cannot read"
        )];
        assert_eq!(runner_sizes(&nightly(&label)), expected);
    }
    // a `runs-on` that holds nothing, one a matrix gives nothing, and one
    // under an explicit key
    for (workflow, breach) in [
        (nightly(""), "names no runner the check can read"),
        (
            legs("${{ matrix.runner }}", "size: x"),
            "names no runner the check can read",
        ),
        (
            nightly("cpu=4").replace("    runs-on: ", "    ? runs-on\n    : "),
            "holds `? runs-on`, which the check cannot read",
        ),
    ] {
        let found = runner_sizes(&workflow);
        assert_eq!(found, [format!("job `nightly` {breach}")], "{workflow}");
    }
    // the Windows runner's parts in a list, each a label of its own, which the
    // rule does not put together
    assert_eq!(
        runner_sizes(&nightly(
            "[runs-on, image=windows25-full-x64, cpu=4, family=m8i]"
        )),
        [
            "job `nightly` asks for the Windows runner `image=windows25-full-x64`, not `image=windows25-full-x64/cpu=4/family=m8i`",
            "job `nightly` sizes a RunsOn runner by a label: `cpu=4`",
            "job `nightly` sizes a RunsOn runner by a label: `family=m8i`",
        ]
    );
    // a `*` that ends no family, or stands for a whole one
    for label in ["family=*", "family=m8a*", "family=m8.*a", "family=m8a.**"] {
        let label = format!("runs-on/{label}");
        let expected = [format!(
            "job `nightly` takes a runner from `{label}`, which the check cannot read"
        )];
        assert_eq!(runner_sizes(&nightly(&label)), expected);
    }
    // GitHub's runners, the two-vCPU one and the Windows one, its parts in any
    // order and case, keep the rule: as RunsOn's
    // documentation writes its label, with a number for the run and the leg, or
    // a value of the matrix that tells the leg, from an expression however it is
    // spaced and whatever its conditions ask, for an alternative that gives
    // nothing or fails leaves it to the next, and beside a leg's `os`, whose
    // entry may lose it again, with a value that `runs-on` does not read
    for workflow in [
        nightly("ubuntu-24.04"),
        nightly("runs-on/runner=2cpu-linux-x64/image=ubuntu24_full"),
        nightly("runs-on=${{github.run_id}}/runner=2cpu-linux-x64/extras=s3-cache+tmpfs"),
        nightly("[runs-on, \"run-id=${{ github.run_id }}\", runner=2cpu-linux-x64]"),
        nightly("${{ format('runs-on={0}/runner=2cpu-linux-x64',github.run_id) }}"),
        nightly(
            ">-\n      ${{format( 'runs-on={0}/runner=2cpu-linux-x64',\n      github.run_id )}}",
        ),
        nightly("runs-on/runner=${{ github.ref=='a'&&'2cpu-linux-x64'||'2cpu-linux-x64' }}"),
        nightly(
            "${{ contains(fromJSON('[\"a, b\"]'), github.ref) && !vars.FAST && 'ubuntu-latest' || 'runs-on/runner=2cpu-linux-x64' }}",
        ),
        legs(
            "runs-on/runner=${{ matrix.size || '2cpu-linux-x64' }}",
            "size: 2cpu-linux-x64",
        ),
        legs(
            "runs-on=${{ github.run_id }}-${{ strategy.job-index }}/runner=2cpu-linux-x64/volume=80gb:gp3",
            "size: cpu=4",
        ),
        legs(
            "runs-on=${{ github.run_id }}-${{ matrix.os }}/runner=2cpu-linux-x64",
            "size: cpu=4",
        ),
        legs(
            "${{ matrix.runner || matrix.os }}",
            "runner: runs-on=${{ github.run_id }}/runner=2cpu-linux-x64",
        ),
        nightly("runs-on=${{ github.run_id }}-nightly/image=windows25-full-x64/cpu=4/family=m8i"),
        nightly(
            "runs-on=${{ github.run_id }}/family=m8i/Image=Windows25-full-x64/spot=false/cpu=4",
        ),
        legs(
            "${{ matrix.runner || matrix.os }}",
            "runner: runs-on=${{ github.run_id }}/image=windows25-full-x64/cpu=4/family=m8i",
        ),
        legs("${{ matrix.runner || matrix.os }}", "size: cpu=4"),
        legs(
            "${{ matrix.os == 'ubuntu-latest' && format('runs-on={0}-{1}/runner=2cpu-linux-x64', github.run_id, strategy.job-index) || matrix.os }}",
            "size: cpu=4",
        ),
    ] {
        assert_eq!(runner_sizes(&workflow), Vec::<String>::new(), "{workflow}");
    }
}

#[test]
fn a_job_the_page_sizes_takes_that_runner_whole_and_no_other_job_does() {
    const SIZED: &str = "runner=4cpu-linux-x64/family=m8a.*+c8a.*";
    let sizes: Sizes = vec![("ci.yml".into(), "build".into(), SIZED.into())];
    let takes = |job: &str, label: &str| {
        format!(
            "name: sized\n\non: push\n\npermissions:\n  contents: read\n\njobs:\n  {job}:\n    timeout-minutes: 30\n    runs-on: {label}\n    steps:\n      - run: cargo test\n"
        )
    };
    // its parts in any order and case, beside others that size nothing, or
    // one of GitHub's runners
    for label in [
        "runs-on=1-build/runner=4cpu-linux-x64/family=m8a.*+c8a.*/volume=80gb",
        "runs-on=1-build/Family=M8a.*+c8a.*/extras=s3-cache/runner=4cpu-linux-x64",
        "${{ github.ref == 'a' && 'ubuntu-latest' || format('runs-on={0}-build/runner=4cpu-linux-x64/family=m8a.*+c8a.*', github.run_id) }}",
    ] {
        let found = sized_runners("ci.yml", &takes("build", label), &sizes);
        assert_eq!(found, Vec::<String>::new(), "{label}");
    }
    // another size, the one of two vCPUs too, none, the Windows runner, a
    // family less, or two in another order, a part twice, one beside them, and a label for each part
    for (label, asked) in [
        ("runner=2cpu-linux-x64", "runner=2cpu-linux-x64"),
        ("extras=s3-cache", ""),
        (
            "image=windows25-full-x64/cpu=4/family=m8i",
            "image=windows25-full-x64/cpu=4/family=m8i",
        ),
        ("runner=4cpu-linux-x64", "runner=4cpu-linux-x64"),
        (
            "runner=8cpu-linux-x64/family=m8a.*+c8a.*",
            "runner=8cpu-linux-x64/family=m8a.*+c8a.*",
        ),
        (
            "runner=4cpu-linux-x64/family=m8a.*",
            "runner=4cpu-linux-x64/family=m8a.*",
        ),
        (
            "runner=4cpu-linux-x64/family=c8a.*+m8a.*",
            "runner=4cpu-linux-x64/family=c8a.*+m8a.*",
        ),
        (
            "runner=4cpu-linux-x64/family=m8a.*+c8a.*/cpu=8",
            "runner=4cpu-linux-x64/family=m8a.*+c8a.*/cpu=8",
        ),
        (
            "runner=4cpu-linux-x64/runner=4cpu-linux-x64",
            "runner=4cpu-linux-x64/runner=4cpu-linux-x64",
        ),
        (
            "runner=4cpu-linux-x64/family=m8a.*+c8a.*/pool=warm",
            "runner=4cpu-linux-x64/family=m8a.*+c8a.*/pool=warm",
        ),
    ] {
        let workflow = takes("build", &format!("runs-on=1-build/{label}"));
        let expected = [format!(
            "job `build` asks for the RunsOn runner `{asked}`, not `{SIZED}`"
        )];
        let found = sized_runners("ci.yml", &workflow, &sizes);
        assert_eq!(found, expected, "{label}");
    }
    let listed = takes(
        "build",
        "[runs-on, runner=4cpu-linux-x64, \"family=m8a.*+c8a.*\"]",
    );
    assert_eq!(sized_runners("ci.yml", &listed, &sizes).len(), 3);
    // the runner on another job of the workflow, or on that job of another
    for (workflow, job) in [("ci.yml", "test"), ("codeql.yml", "build")] {
        let label = format!("runs-on=1/{SIZED}");
        let found = sized_runners(workflow, &takes(job, &label), &sizes);
        let expected = [
            format!("job `{job}` names the RunsOn runner `4cpu-linux-x64`, not `2cpu-linux-x64`"),
            format!("job `{job}` sizes a RunsOn runner by a label: `family=m8a.*+c8a.*`"),
        ];
        assert_eq!(found, expected);
    }
}

#[test]
fn a_row_of_the_table_of_sizes_names_a_size_the_check_knows_and_two_families() {
    assert_eq!(vcpus("runner=2cpu-linux-x64/family=m8a.*+c8a.*"), Ok(2));
    assert_eq!(vcpus("runner=16cpu-linux-x64/family=m8+c8+r8"), Ok(16));
    for runner in [
        "",
        "runner=4cpu-linux-x64",
        "family=m8a.*+c8a.*",
        "cpu=4/family=m8a.*+c8a.*",
        "runner=32cpu-linux-x64/family=m8a.*+c8a.*",
        "runner=4cpu-linux-arm64/family=m8g+c8g",
        "runner=4cpu-linux-x64/family=m8a.*",
        "runner=4cpu-linux-x64/family=m8a.*+m8a.*",
        "runner=4cpu-linux-x64/family=m8a.*+",
        "runner=4cpu-linux-x64/family=m8a.*+c8a.*/spot=false",
        "runner=4cpu-linux-x64/large/family=m8a.*+c8a.*",
    ] {
        assert!(vcpus(runner).is_err(), "{runner}");
    }
}

#[test]
fn a_job_asks_of_runs_on_what_follows_its_runs_name_and_a_label_in_another_form_is_not_read() {
    // what each job of a workflow asks, by its id
    let asked = |workflow: &str| -> Vec<(String, Result<Vec<String>, String>)> {
        let (jobs, unreadable) = jobs(workflow);
        assert!(unreadable.is_empty(), "{unreadable:?}");
        jobs.into_iter()
            .map(|(job, _, lines)| (job.to_string(), runs_on_asks(&lines)))
            .collect()
    };
    let asks = |asks: &[&str]| Ok(asks.iter().map(|ask| ask.to_string()).collect());
    // the policy's own workflow: a job, a leg beside its `os` and a folded
    // expression ask for the runner alone, and a job on GitHub's runners or
    // one that calls a workflow asks nothing
    let two_vcpus = ["runner=2cpu-linux-x64"];
    assert_eq!(
        asked(KEPT),
        [
            ("build".to_string(), asks(&two_vcpus)),
            ("matrix".to_string(), asks(&two_vcpus)),
            ("folded".to_string(), asks(&two_vcpus)),
            ("checks".to_string(), asks(&[])),
            ("scan".to_string(), asks(&[])),
            ("reusable".to_string(), asks(&[])),
        ]
    );
    let nightly = |strategy: &str, runs_on: &str| {
        format!(
            "name: nightly\n\non:\n  schedule:\n    - cron: \"43 4 * * *\"\n\npermissions:\n  contents: read\n\njobs:\n  nightly:\n    timeout-minutes: 30\n{strategy}    runs-on: {runs_on}\n    steps:\n      - run: cargo test\n"
        )
    };
    let versions = "    strategy:\n      matrix:\n        version: [\"16\", \"17\"]\n";
    let legs = "    strategy:\n      matrix:\n        os: [ubuntu-latest, macos-latest]\n        include:\n          - os: ubuntu-latest\n            runner: runs-on=${{ github.run_id }}-a/runner=2cpu-linux-x64/extras=real-fsync\n          - os: macos-latest\n            runner: runs-on=${{ github.run_id }}-b/runner=2cpu-linux-x64\n";
    for (workflow, expected) in [
        // what follows the run's name, whole, extras and all
        (
            nightly(
                "",
                "runs-on=${{ github.run_id }}-nightly/runner=2cpu-linux-x64/extras=real-fsync",
            ),
            asks(&["runner=2cpu-linux-x64/extras=real-fsync"]),
        ),
        // once, where each leg's label differs by its run's name alone
        (
            nightly(
                versions,
                "${{ format('runs-on={0}-nightly-{1}/runner=2cpu-linux-x64/extras=real-fsync', github.run_id, matrix.version) }}",
            ),
            asks(&["runner=2cpu-linux-x64/extras=real-fsync"]),
        ),
        // each, where two legs ask for different things
        (
            nightly(legs, "${{ matrix.runner || matrix.os }}"),
            asks(&[
                "runner=2cpu-linux-x64",
                "runner=2cpu-linux-x64/extras=real-fsync",
            ]),
        ),
        (
            nightly(
                &legs.replace(
                    "-b/runner=2cpu-linux-x64",
                    "-b/image=windows25-full-x64/cpu=4/family=m8i",
                ),
                "${{ matrix.runner || matrix.os }}",
            ),
            asks(&[
                "image=windows25-full-x64/cpu=4/family=m8i",
                "runner=2cpu-linux-x64/extras=real-fsync",
            ]),
        ),
        // GitHub's runner asks nothing of RunsOn
        (nightly("", "ubuntu-latest"), asks(&[])),
        // a label of RunsOn's in another form, whose parts the check would
        // have to put together: after a comma, in a list, behind a bare
        // `runs-on`, or with no name for its run
        (
            nightly("", "runs-on=${{ github.run_id }},runner=2cpu-linux-x64"),
            Err("runs-on=0,runner=2cpu-linux-x64".to_string()),
        ),
        (
            nightly("", "[runs-on, runner=2cpu-linux-x64]"),
            Err("runs-on".to_string()),
        ),
        (
            nightly("", "[extras=real-fsync, runner=2cpu-linux-x64]"),
            Err("extras=real-fsync".to_string()),
        ),
        // and a part beside a label that the check reads, which would
        // otherwise go unread: the runner alone, where the job asks for more
        (
            nightly(
                "",
                "[runs-on=${{ github.run_id }}-nightly/runner=2cpu-linux-x64, extras=real-fsync]",
            ),
            Err("extras=real-fsync".to_string()),
        ),
        (
            nightly(
                "",
                "[volume=80gb, runs-on=${{ github.run_id }}-nightly/runner=2cpu-linux-x64]",
            ),
            Err("volume=80gb".to_string()),
        ),
        // a list that holds the label whole, alone or beside labels that
        // are not RunsOn's, asks what the label asks
        (
            nightly(
                "",
                "[runs-on=${{ github.run_id }}-nightly/runner=2cpu-linux-x64/extras=real-fsync]",
            ),
            asks(&["runner=2cpu-linux-x64/extras=real-fsync"]),
        ),
        (
            nightly(
                "",
                "[self-hosted, runs-on=${{ github.run_id }}-nightly/runner=2cpu-linux-x64]",
            ),
            asks(&["runner=2cpu-linux-x64"]),
        ),
        (nightly("", "[self-hosted, linux]"), asks(&[])),
        (
            nightly("", "runs-on/runner=2cpu-linux-x64"),
            Err("runs-on/runner=2cpu-linux-x64".to_string()),
        ),
        (
            nightly("", "runs-on=${{ github.run_id }}"),
            Err("runs-on=0".to_string()),
        ),
        // a runner the check cannot read at all
        (
            nightly("", "${{ vars.LINUX_RUNNER }}"),
            Err("vars.LINUX_RUNNER".to_string()),
        ),
    ] {
        assert_eq!(
            asked(&workflow),
            [("nightly".to_string(), expected)],
            "{workflow}"
        );
    }
}

#[test]
fn a_job_that_checks_out_on_a_runs_on_runner_is_a_breach_unless_its_next_step_is_the_key_check() {
    // the policy's own workflow: its jobs on RunsOn check nothing out, and
    // the one that does runs on GitHub's runners
    assert_eq!(key_checks(KEPT), Vec::<String>::new());
    let job = |runs_on: &str, steps: &str| {
        format!(
            "name: nightly\n\non:\n  schedule:\n    - cron: \"43 4 * * *\"\n\npermissions:\n  contents: read\n\njobs:\n  nightly:\n    timeout-minutes: 30\n    runs-on: {runs_on}\n    steps:\n{steps}"
        )
    };
    let runs_on = "runs-on=${{ github.run_id }}-nightly/runner=2cpu-linux-x64";
    let checkout = "      - uses: actions/checkout@v4\n";
    let check = "      - name: no exchange keys\n        run: ./scripts/no-exchange-keys.sh\n";
    let test = "      - run: cargo test\n";
    let kept: [(&str, String); 7] = [
        // the check right after the checkout, by name or not, in a shell
        // of the step's own, and after a step that came before the checkout
        (runs_on, format!("{checkout}{check}{test}")),
        (
            runs_on,
            format!(
                "{checkout}      - run: \"./scripts/no-exchange-keys.sh\"\n        shell: bash\n{test}"
            ),
        ),
        (
            runs_on,
            format!(
                "      - run: nproc\n      - name: checkout\n        uses: \"actions/checkout@v4\"\n{check}"
            ),
        ),
        // a job that checks nothing out, which holds no script to run, and
        // one whose step holds a block and keys below it
        (runs_on, test.to_string()),
        (
            runs_on,
            format!(
                "      - run: |\n          mkdir -p report\n          echo uses: actions/checkout@v4\n        env:\n          LEG: nightly\n{test}"
            ),
        ),
        // a job that takes no runner of RunsOn's, by one label or a list
        ("ubuntu-latest", format!("{checkout}{test}")),
        ("[self-hosted, linux]", format!("{checkout}{test}")),
    ];
    for (runs_on, steps) in kept {
        let workflow = job(runs_on, &steps);
        assert_eq!(key_checks(&workflow), Vec::<String>::new(), "{workflow}");
    }
    let broken: [(&str, String); 11] = [
        // no check, or a checkout that ends the job
        (runs_on, format!("{checkout}{test}")),
        (runs_on, checkout.to_string()),
        // the check after another step of the repository's, or before the
        // checkout that brings its script
        (runs_on, format!("{checkout}{test}{check}")),
        (runs_on, format!("{check}{checkout}{test}")),
        // a check that may not run, or whose failure the job goes on from
        (
            runs_on,
            format!("{checkout}{check}        if: runner.os == 'Linux'\n{test}"),
        ),
        (
            runs_on,
            format!("{checkout}{check}        continue-on-error: true\n{test}"),
        ),
        // a check that reads an environment or a directory of its own, or
        // that a shell of the step's does not run
        (
            runs_on,
            format!("{checkout}{check}        env:\n          QF_API_KEY: \"\"\n{test}"),
        ),
        (
            runs_on,
            format!("{checkout}{check}        working-directory: spikes\n{test}"),
        ),
        (
            runs_on,
            format!("{checkout}{check}        shell: echo {{0}}\n{test}"),
        ),
        // the script among other commands, which could hide its failure
        (
            runs_on,
            format!("{checkout}      - run: ./scripts/no-exchange-keys.sh || true\n{test}"),
        ),
        // a runner the check cannot read could be RunsOn's
        ("${{ vars.LINUX_RUNNER }}", format!("{checkout}{test}")),
    ];
    for (runs_on, steps) in broken {
        let workflow = job(runs_on, &steps);
        assert_eq!(
            key_checks(&workflow),
            [format!(
                "job `nightly` can take a RunsOn runner, and the step after its checkout is not `{KEY_CHECK}`"
            )],
            "{workflow}"
        );
    }
    // steps the check cannot read could hold a checkout: one written as a
    // flow mapping, on one line or more, an alias, a merge, a key with an
    // escape, an action that is not written out on its key's line, and
    // steps that are no list below their key
    let unread: [(String, &str); 8] = [
        (
            format!("      - uses: >-\n          actions/checkout@v4\n{test}"),
            "- uses: >-",
        ),
        (
            format!("      - name: checkout\n        uses: \"actions/ch\\u0065ckout@v4\"\n{test}"),
            "uses: \"actions/ch\\u0065ckout@v4\"",
        ),
        (
            format!("      - {{ uses: actions/checkout@v4 }}\n{test}"),
            "- { uses: actions/checkout@v4 }",
        ),
        (
            format!("      - {{\n          uses: actions/checkout@v4\n        }}\n{test}"),
            "- {",
        ),
        (format!("      - *checkout\n{test}"), "- *checkout"),
        (
            format!("      - name: checkout\n        <<: *checkout\n{test}"),
            "<<: *checkout",
        ),
        (
            format!("      - \"\\u0075ses\": actions/checkout@v4\n{test}"),
            "- \"\\u0075ses\": actions/checkout@v4",
        ),
        (
            "[{uses: actions/checkout@v4}, {run: cargo test}]".to_string(),
            "steps: [{uses: actions/checkout@v4}, {run: cargo test}]",
        ),
    ];
    for (steps, line) in unread {
        let workflow = if steps.starts_with('[') {
            job(runs_on, "").replace("    steps:\n", &format!("    steps: {steps}\n"))
        } else {
            job(runs_on, &steps)
        };
        assert_eq!(
            key_checks(&workflow),
            [format!(
                "job `nightly` can take a RunsOn runner, and the check cannot read its steps for a checkout: `{line}`"
            )],
            "{workflow}"
        );
        // on GitHub's runners the same steps are nobody's to check
        let hosted = workflow.replace(runs_on, "ubuntu-latest");
        assert_eq!(key_checks(&hosted), Vec::<String>::new(), "{hosted}");
    }
    // `defaults` that could run the check from another directory, or in a
    // shell that does not run it, at the job or at the workflow: only
    // `run: shell: bash` leaves the step as it is written
    let steps = format!("{checkout}{check}{test}");
    let at_job = |defaults: &str| {
        job(
            &format!("{runs_on}\n    defaults:\n      run:\n{defaults}"),
            &steps,
        )
    };
    let at_workflow = |defaults: &str| {
        job(runs_on, &steps).replace(
            "permissions:",
            &format!("defaults:\n  run:\n{defaults}\npermissions:"),
        )
    };
    for workflow in [
        at_job("        shell: bash"),
        at_job("        shell: \"bash\""),
        at_workflow("    shell: bash\n"),
    ] {
        assert_eq!(key_checks(&workflow), Vec::<String>::new(), "{workflow}");
    }
    for workflow in [
        at_job("        working-directory: spikes"),
        at_job("        shell: bash\n        working-directory: spikes"),
        at_job("        shell: echo {0}"),
        at_workflow("    working-directory: spikes\n"),
        job(
            &format!("{runs_on}\n    defaults: {{ run: {{ working-directory: spikes }} }}"),
            &steps,
        ),
    ] {
        assert_eq!(
            key_checks(&workflow),
            [
                "job `nightly` can take a RunsOn runner, and `defaults` could run the step after its checkout in another directory or shell"
            ],
            "{workflow}"
        );
        // a job that checks nothing out has no check to run elsewhere
        let bare = workflow.replace(&steps, test);
        assert_eq!(key_checks(&bare), Vec::<String>::new(), "{bare}");
    }
}

/// A check branch protection requires: its name, with the workflow and the
/// job that report it, or `None` where no job reports it by that name, as
/// code scanning and CodeRabbit do.
type Required = (String, Option<(String, String)>);

/// The checks branch protection requires, as the table of `docs/ci.md`
/// ("Required checks") lists them. `None` in the packaged crate.
fn required_checks() -> Option<Vec<Required>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    if !root.join(".github").exists() {
        eprintln!("skipping: the packaged crate has no .github/");
        return None;
    }
    let page = std::fs::read_to_string(root.join("docs").join("ci.md")).expect("docs/ci.md");
    Some(required_checks_in(&page).unwrap_or_else(|error| panic!("docs/ci.md: {error}")))
}

/// The rows of the table between a page's `required checks` markers. The
/// table opens with its header, `Check`, `Workflow` and `Job`, and the line
/// under it, and every other line that is not blank is a row, its outer `|`
/// written or not, as GitHub reads a table. A row gives its check in a code
/// span, and either `None` for its workflow, where no job reports the check,
/// or its workflow and its job, each in a code span. Any other line is an
/// error, so that a row the reader cannot read fails the test rather than
/// leaving its check unchecked.
fn required_checks_in(page: &str) -> Result<Vec<Required>, String> {
    let table = page
        .split_once("<!-- begin: required checks -->")
        .and_then(|(_, rest)| rest.split_once("<!-- end: required checks -->"))
        .map(|(table, _)| table)
        .ok_or_else(|| "the page has no table of required checks".to_string())?;
    let span = |cell: &str| {
        cell.strip_prefix('`')
            .and_then(|cell| cell.strip_suffix('`'))
            .filter(|inner| !inner.is_empty() && !inner.contains('`'))
            .map(str::to_string)
    };
    let cells = |line: &str| -> Vec<String> {
        let line = line.strip_prefix('|').unwrap_or(line);
        let line = line.strip_suffix('|').unwrap_or(line);
        line.split('|')
            .map(|cell| cell.trim().to_string())
            .collect()
    };
    let mut lines = table.lines().map(str::trim).filter(|line| !line.is_empty());
    if lines.next().map(cells) != Some(vec!["Check".into(), "Workflow".into(), "Job".into()]) {
        return Err("the table does not open with `| Check | Workflow | Job |`".to_string());
    }
    let separator = |cells: Vec<String>| {
        cells.len() == 3
            && cells.iter().all(|cell| {
                let dashes = cell.strip_prefix(':').unwrap_or(cell);
                let dashes = dashes.strip_suffix(':').unwrap_or(dashes);
                !dashes.is_empty() && dashes.chars().all(|c| c == '-')
            })
    };
    if !lines.next().map(cells).is_some_and(separator) {
        return Err("the table's header has no line of dashes under it".to_string());
    }
    lines
        .map(|row| {
            let cells = cells(row);
            let [check, workflow, job] = cells.as_slice() else {
                return Err(format!("`{row}` is not a row of three cells"));
            };
            let check = span(check).ok_or_else(|| format!("`{row}` gives no check"))?;
            if *workflow == "None" {
                return Ok((check, None));
            }
            match (span(workflow), span(job)) {
                (Some(workflow), Some(job)) => Ok((check, Some((workflow, job)))),
                _ => Err(format!(
                    "`{row}` gives neither `None` nor a workflow and a job, each in a code span"
                )),
            }
        })
        .collect()
}

/// A leg of a job's matrix: the value it gives each of its variables.
type Leg = Vec<(String, LegValue)>;

/// A value a leg gives one of its variables: its `text`, as YAML decodes it
/// and GitHub writes it ([`exact_scalar`]), and whether YAML reads it as
/// other than text: a bare `true`, `false` or whole number, as `16` is. In
/// quotes, each is text.
#[derive(Clone, Debug)]
struct LegValue {
    text: String,
    typed: bool,
}

impl LegValue {
    /// Whether GitHub's `||` and `&&` take the value for false: the empty
    /// text, and a bare `false` or `0`, which GitHub reads as a boolean and a
    /// number. In quotes, each is text, and true.
    fn falsy(&self) -> bool {
        self.text.is_empty() || self.typed && matches!(self.text.as_str(), "false" | "0")
    }
}

/// The value a scalar gives a leg ([`LegValue`]), where the reader can read
/// it exactly ([`exact_scalar`]).
fn leg_value(scalar: &str) -> Option<LegValue> {
    let text = exact_scalar(scalar)?;
    let bare = !scalar.trim_start().starts_with(['"', '\'']);
    let digits = text.strip_prefix('-').unwrap_or(&text);
    let number = !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit());
    let typed = bare && (matches!(text.as_str(), "true" | "false") || number);
    Some(LegValue { text, typed })
}

/// A scalar as YAML decodes it and GitHub writes it, where the reader can
/// read it exactly: in single quotes, `''` being one quote; in double
/// quotes, with neither a backslash, which starts an escape the reader does
/// not decode, nor a quote inside; or bare, starting with no character YAML
/// gives a meaning there, as `*` starts an alias, holding no `: ` and no
/// ` #`, and written as GitHub writes it ([`written_as_read`]). `None`
/// otherwise.
fn exact_scalar(scalar: &str) -> Option<String> {
    let scalar = scalar.trim();
    let inside = |quote: char| scalar.strip_prefix(quote)?.strip_suffix(quote);
    match scalar.chars().next()? {
        '"' => inside('"')
            .filter(|inner| !inner.contains(['\\', '"']))
            .map(str::to_string),
        '\'' => inside('\'')
            .filter(|inner| !inner.replace("''", "").contains('\''))
            .map(|inner| inner.replace("''", "'")),
        first if "*&!|>[]{}%@`#,?:".contains(first) => None,
        '-' if scalar == "-" || scalar.starts_with("- ") => None,
        // a ` #` still there, where YAML starts a comment, is one the reader
        // took for text inside a quote
        _ if scalar.contains(": ") || scalar.contains(" #") || scalar.ends_with(':') => None,
        _ => written_as_read(scalar).then(|| scalar.to_string()),
    }
}

/// The text of a scalar: a block's (`>-`, `|`) as it stands, quotes and
/// all, and any other as YAML decodes it and GitHub writes it, where the
/// reader can read it exactly ([`exact_scalar`]).
fn scalar_text(line: &str, below: &[&str]) -> Option<String> {
    let text = scalar(line, below);
    if value(line).starts_with(['>', '|']) {
        Some(text)
    } else {
        exact_scalar(&text)
    }
}

/// Whether GitHub writes a bare scalar as it stands: any text that YAML
/// reads as no number, boolean or null, and of those `true`, `false` and a
/// whole number in its shortest form, as `16` is. GitHub reads a bare number
/// as a double and writes the double: `3.10` comes out as `3.1`,
/// `16.0000000000000001` as `16` and `016` as `16`. The reader takes no bare
/// number with a fraction, not even `1.89`, which comes out as it stands:
/// quoted, it is text. `True` comes out as `true`, and a null as nothing.
fn written_as_read(bare: &str) -> bool {
    if matches!(bare, "true" | "false") {
        return true;
    }
    let unsigned = bare.strip_prefix(['+', '-']).unwrap_or(bare);
    if ["true", "false", "null", "~"]
        .iter()
        .any(|word| bare.eq_ignore_ascii_case(word))
        || [".inf", ".nan"]
            .iter()
            .any(|word| unsigned.eq_ignore_ascii_case(word))
    {
        return false;
    }
    // what YAML may read as a number, one with a fraction, an exponent or a
    // hexadecimal or octal one among them
    let numeric = unsigned.starts_with(|c: char| c.is_ascii_digit() || c == '.')
        && unsigned.chars().all(|c| {
            c.is_ascii_hexdigit() || matches!(c, '.' | '_' | 'x' | 'X' | 'o' | 'O' | '+' | '-')
        });
    !numeric
        || (unsigned.chars().all(|c| c.is_ascii_digit())
            && unsigned.len() <= 15
            && !bare.starts_with('+')
            && (unsigned == "0" || !unsigned.starts_with('0'))
            && bare != "-0")
}

/// The items of a flow list, what stands between its `[` and `]`: its
/// commas outside quotes stand between items, and one after the last is as
/// if not there. `None` where the reader cannot tell the items: a quote that
/// opens after an item has begun or never closes, or a list or a mapping
/// among them.
fn flow_items(inner: &str) -> Option<Vec<String>> {
    let mut items = vec![String::new()];
    let mut quote = None;
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        let item = items.last_mut()?;
        match quote {
            // a quote doubled inside single quotes closes nothing
            Some('\'') if c == '\'' && chars.peek() == Some(&'\'') => {
                item.push_str("''");
                chars.next();
            }
            Some(open) => {
                item.push(c);
                if c == open {
                    quote = None;
                }
            }
            None if matches!(c, '"' | '\'') => {
                if !item.trim().is_empty() {
                    return None;
                }
                item.push(c);
                quote = Some(c);
            }
            None if matches!(c, '[' | ']' | '{' | '}') => return None,
            None if c == ',' => items.push(String::new()),
            None => item.push(c),
        }
    }
    if quote.is_some() {
        return None;
    }
    if items.len() > 1 && items.last().is_some_and(|item| item.trim().is_empty()) {
        items.pop();
    }
    Some(items)
}

/// The values a key gives, where the reader can read every one exactly
/// ([`exact_scalar`]): one on the key's line, a list there, `[a, b]`
/// ([`flow_items`]), or a list's items, each on a line of its own below it.
/// `None` otherwise, as for a list that goes on below its line, an item in
/// quotes with a comma in it where it is cut, or a list inside the list.
fn exact_values(line: &str, below: &[&str]) -> Option<Vec<String>> {
    values_read(line, below, exact_scalar)
}

/// The values a key gives, as [`exact_values`] reads them, each item read
/// by `read`.
fn values_read<T>(line: &str, below: &[&str], read: fn(&str) -> Option<T>) -> Option<Vec<T>> {
    let head = value(line);
    if head.is_empty() {
        return below
            .iter()
            .map(|line| {
                let rest = line
                    .trim()
                    .strip_prefix('-')
                    .filter(|rest| separates(rest))?;
                read(rest)
            })
            .collect();
    }
    if !below.is_empty() {
        return None;
    }
    match head.strip_prefix('[') {
        Some(inner) => flow_items(inner.strip_suffix(']')?)?
            .iter()
            .map(|item| read(item))
            .collect(),
        None => Some(vec![read(head)?]),
    }
}

/// The values of a key that takes a list, as a matrix's variable does, each
/// read exactly ([`exact_values`]), as values of legs ([`leg_value`]).
/// `None` where the key gives a scalar or nothing at all, which GitHub
/// refuses there, and where the reader cannot read the list.
fn exact_list(line: &str, below: &[&str]) -> Option<Vec<LegValue>> {
    let head = value(line);
    let listed = head.starts_with('[') || head.is_empty() && !below.is_empty();
    listed
        .then(|| values_read(line, below, leg_value))
        .flatten()
}

/// The pairs an `include` entry gives: those of its first line, after the
/// `- `, and of the lines below it, each value read exactly, as a leg's
/// ([`leg_value`]). `None` where a line holds no key the reader can read,
/// or a value it cannot.
fn include_pairs(head: &str, below: &[&str]) -> Option<Leg> {
    std::iter::once(head)
        .chain(below.iter().copied())
        .map(|line| {
            let (key, value) = key_of(item(line))?;
            plain_key(key).then_some(())?;
            Some((key.to_string(), leg_value(value)?))
        })
        .collect()
}

/// The legs of a job's matrix, as GitHub makes them, where the reader can
/// tell. A `strategy` with no matrix makes one leg. A matrix of one
/// variable makes a leg for each value it writes out, and each `include`
/// entry is added to every one of those legs whose value of the variable it
/// gives, or to all of them where it gives none, or makes a leg of its own
/// where it gives a value none of them has. A matrix of `include` alone
/// makes a leg of each entry. `None` for any other matrix: one written as an
/// expression or on its key's line, with two variables or more, with an
/// `exclude`, giving its variable no list or a value from an expression,
/// which could make any number of legs, or making no leg at all.
///
/// An entry fits a leg whose value has its text. GitHub does not say
/// whether one in quotes fits a bare value of the same text, as `'true'`
/// fits `true` ([`LegValue`]). The names of the other legs are the same
/// either way, but a runner the entry gives the wrong leg could hide one
/// GitHub hosts: [`runner_legs`] gives no legs for such a matrix.
fn matrix_legs(strategy: &[&str]) -> Option<Vec<Leg>> {
    legs_fitting(strategy, false)
}

/// The legs of a job's matrix as [`matrix_legs`] makes them, but `None`
/// where an entry gives the variable the text of a value it writes out, in
/// quotes where that one is bare or bare where it is quoted: the legs whose
/// runners the sixth rule reads.
fn runner_legs(strategy: &[&str]) -> Option<Vec<Leg>> {
    legs_fitting(strategy, true)
}

/// The legs of a job's matrix ([`matrix_legs`]), or `None` where `exact`
/// and an entry could fit a value of another type ([`runner_legs`]).
fn legs_fitting(strategy: &[&str], exact: bool) -> Option<Vec<Leg>> {
    let Some((_, line, matrix)) = entries(strategy)
        .into_iter()
        .find(|(key, _, _)| *key == "matrix")
    else {
        return Some(vec![Vec::new()]);
    };
    if !value(line).is_empty() {
        return None;
    }
    let mut variable: Option<(String, Vec<LegValue>)> = None;
    let mut include = Vec::new();
    for (key, line, below) in entries(&matrix) {
        if key == "include" {
            if !value(line).is_empty() {
                return None;
            }
            for (_, head, rest) in entries(&below) {
                if !list_item(head) {
                    return None;
                }
                include.push(include_pairs(head, &rest)?);
            }
        } else if variable.is_none() && key != "exclude" && plain_key(key) {
            variable = Some((key.to_string(), exact_list(line, &below)?));
        } else {
            return None;
        }
    }
    let mut legs: Vec<Leg> = variable
        .iter()
        .flat_map(|(key, values)| {
            values
                .iter()
                .map(|value| vec![(key.clone(), value.clone())])
        })
        .collect();
    // an entry is added to the variable's own legs alone, never to a leg
    // another entry made
    let written = legs.len();
    for entry in include {
        let given = match &variable {
            Some((key, _)) => entry
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(key))
                .map(|(_, value)| value.clone()),
            None => None,
        };
        // GitHub does not say whether a value in quotes fits a bare one of
        // the same text, as `'true'` fits `true`
        let across_types = given.as_ref().is_some_and(|given| {
            legs[..written].iter().any(|leg| {
                leg.first().is_some_and(|(_, value)| {
                    value.text == given.text && value.typed != given.typed
                })
            })
        });
        if exact && across_types {
            return None;
        }
        let fits = |leg: &Leg| {
            given.as_ref().is_none_or(|given| {
                leg.first()
                    .is_some_and(|(_, value)| value.text == given.text)
            })
        };
        if !legs[..written].iter().any(fits) {
            legs.push(entry);
            continue;
        }
        for leg in legs[..written].iter_mut().filter(|leg| fits(leg)) {
            for (name, value) in &entry {
                match leg
                    .iter_mut()
                    .find(|(known, _)| known.eq_ignore_ascii_case(name))
                {
                    Some((_, known)) => known.clone_from(value),
                    None => leg.push((name.clone(), value.clone())),
                }
            }
        }
    }
    let from_expressions = legs.iter().flatten().any(|(name, value)| {
        variable
            .as_ref()
            .is_some_and(|(key, _)| name.eq_ignore_ascii_case(key))
            && value.text.contains("${{")
    });
    (!from_expressions && !legs.is_empty()).then_some(legs)
}

/// A job's `name` with each `${{ matrix.<key> }}` in it given the leg's
/// value of `<key>`, or nothing where the leg gives none, as GitHub writes
/// it. `None` where an expression the reader cannot read stays in it, or
/// where the value it would take is an expression.
fn leg_name(name: &str, leg: &Leg) -> Option<String> {
    let mut named = String::new();
    let mut rest = name;
    while let Some(start) = rest.find("${{") {
        let (before, expression) = rest.split_at(start);
        let end = expression_end(expression)?;
        let key = expression[..end]
            .strip_prefix("${{ matrix.")?
            .strip_suffix(" }}")
            .filter(|key| plain_key(key))?;
        named.push_str(before);
        if let Some((_, value)) = leg.iter().find(|(name, _)| name.eq_ignore_ascii_case(key)) {
            // GitHub evaluates a matrix's expressions before it names a leg:
            // a value that is one could give any name
            if value.text.contains("${{") {
                return None;
            }
            named.push_str(&value.text);
        }
        rest = &expression[end..];
    }
    named.push_str(rest);
    Some(named)
}

/// Where the expression that opens `text` with `${{` ends, just past its
/// `}}`, as GitHub reads one: a `}}` inside a string, between single
/// quotes, where `''` stands for a quote, ends nothing. `None` where it
/// never ends.
fn expression_end(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut quoted = false;
    let mut at = "${{".len();
    while at < bytes.len() {
        match bytes[at] {
            b'\'' => quoted = !quoted,
            b'}' if !quoted && bytes.get(at + 1) == Some(&b'}') => return Some(at + 2),
            _ => {}
        }
        at += 1;
    }
    None
}

/// What a leg reports as its check: the name the reader worked out, or,
/// for a job whose legs it cannot work out, the pattern their names follow.
#[derive(Debug, PartialEq)]
enum Reported {
    Name(String),
    /// The literal parts of the names, with any text between two parts
    /// ([`name_pattern`], [`follows`]).
    Pattern(Vec<String>),
}

/// The pattern a `name` gives the legs it names where the reader cannot
/// work them out: its literal parts, with any text where each expression
/// stands. A gap beside a gap adds nothing, so the parts between come out
/// where they are empty, and the first and the last stay.
fn name_pattern(name: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut rest = name;
    while let Some(start) = rest.find("${{") {
        if let Some(part) = parts.last_mut() {
            part.push_str(&rest[..start]);
        }
        rest = expression_end(&rest[start..]).map_or("", |end| &rest[start + end..]);
        parts.push(String::new());
    }
    if let Some(part) = parts.last_mut() {
        part.push_str(rest);
    }
    let last = parts.len() - 1;
    parts
        .into_iter()
        .enumerate()
        .filter(|(at, part)| *at == 0 || *at == last || !part.is_empty())
        .map(|(_, part)| part)
        .collect()
}

/// Whether a name could be one a pattern gives: the pattern's first part at
/// its start, its last at its end, and the parts between in order, or the
/// name itself where the pattern has one part alone.
fn follows(name: &str, parts: &[String]) -> bool {
    let [first, between @ .., last] = parts else {
        return parts.iter().all(|part| part == name);
    };
    let Some(mut rest) = name
        .strip_prefix(first.as_str())
        .and_then(|rest| rest.strip_suffix(last.as_str()))
    else {
        return false;
    };
    for part in between {
        let Some(at) = rest.find(part.as_str()) else {
            return false;
        };
        rest = &rest[at + part.len()..];
    }
    true
}

/// The check each leg of each of a workflow's jobs reports, with its job:
/// the job's `name` for each leg of its matrix ([`matrix_legs`],
/// [`leg_name`]), or its id where it has neither. Where the reader cannot
/// work out what a job's legs report, the job reports the pattern their
/// names follow: its `name`'s ([`name_pattern`]), any name at all where it
/// cannot decode that, or `<job> (…)` for a matrix's job with no `name`,
/// whose legs GitHub names after their values, and its id beside it where
/// the reader cannot tell whether it has a matrix. A job that calls another
/// workflow reports that one's jobs, `<name> / <job>`, and a job the reader
/// cannot read could report any name.
fn check_names(file: &str, text: &str) -> Vec<(String, Reported)> {
    let (jobs, unread) = jobs(text);
    let any = || Reported::Pattern(vec![String::new(), String::new()]);
    let mut names: Vec<(String, Reported)> = unread
        .iter()
        .map(|_| (format!("a job of {file} the check cannot read"), any()))
        .collect();
    for (job, _, lines) in jobs {
        let keys = entries(&lines);
        let key = |name: &str| keys.iter().find(|(key, _, _)| *key == name);
        // the reader can tell whether a job has a matrix where it has no
        // `strategy`, or one in a block whose every key it can read
        let strategy = key("strategy");
        let told = strategy.is_none_or(|(_, line, below)| {
            value(line).is_empty()
                && entries(below)
                    .iter()
                    .all(|(_, line, _)| mapping_key(line).is_some())
        });
        let legs = told
            .then(|| matrix_legs(strategy.map_or(&[][..], |(_, _, below)| below.as_slice())))
            .flatten();
        // `Some(None)` is a name the reader cannot read
        let name = key("name").map(|(_, line, below)| scalar_text(line, below));
        let mut reported = match (&name, legs) {
            (Some(Some(name)), legs) => legs
                .and_then(|legs| legs.iter().map(|leg| leg_name(name, leg)).collect())
                .map_or_else(
                    || vec![Reported::Pattern(name_pattern(name))],
                    |names: Vec<String>| names.into_iter().map(Reported::Name).collect(),
                ),
            (Some(None), _) => vec![any()],
            (None, Some(legs)) if legs.iter().all(Vec::is_empty) => {
                vec![Reported::Name(job.to_string())]
            }
            (None, _) => (!told)
                .then(|| Reported::Pattern(vec![job.to_string()]))
                .into_iter()
                .chain([Reported::Pattern(vec![format!("{job} ("), ")".to_string()])])
                .collect(),
        };
        // a job that calls another workflow reports each of that one's jobs,
        // as `<name> / <job>`, and nothing under its own name
        if key("uses").is_some() {
            for leg in &mut reported {
                let mut parts = match leg {
                    Reported::Name(name) => vec![std::mem::take(name)],
                    Reported::Pattern(parts) => std::mem::take(parts),
                };
                if let Some(last) = parts.last_mut() {
                    last.push_str(" / ");
                }
                parts.push(String::new());
                *leg = Reported::Pattern(parts);
            }
        }
        names.extend(
            reported
                .into_iter()
                .map(|reported| (format!("job `{job}` of {file}"), reported)),
        );
    }
    names
}

/// Why a pull request to `main` might start no run of a workflow, where a
/// merge would wait forever for the checks it reports: its `on` names no
/// `pull_request`, or gives it a filter other than a `branches` that names
/// `main`, or one the check cannot read. `None` where every pull request to
/// `main` starts one.
fn misses_main(text: &str) -> Option<String> {
    let top = match top_level(text) {
        Ok(top) => top,
        Err(why) => return Some(why),
    };
    let Some((_, line, below)) = top.iter().find(|(name, _, _)| *name == "on") else {
        return Some("has no `on` the check can read".to_string());
    };
    if labels(value(line)).contains(&"pull_request") {
        return None;
    }
    let events = entries(below);
    let Some((_, line, filters)) = events
        .iter()
        .find(|(name, _, _)| name.trim_matches(['"', '\'']) == "pull_request")
    else {
        return Some("does not run on `pull_request`".to_string());
    };
    if !value(line).is_empty() {
        return Some("filters `pull_request` in a form the check cannot read".to_string());
    }
    entries(filters).iter().find_map(|(filter, line, below)| {
        if *filter != "branches" {
            return Some(format!(
                "filters `pull_request` by `{filter}`, which could start no run"
            ));
        }
        let Some(branches) = exact_values(line, below) else {
            return Some(
                "filters `pull_request` by `branches` in a form the check cannot read".to_string(),
            );
        };
        let names_main = branches.iter().all(|branch| !branch.starts_with('!'))
            && branches
                .iter()
                .any(|branch| matches!(branch.as_str(), "main" | "*" | "**"));
        (!names_main)
            .then(|| "filters `pull_request` by `branches` that do not name `main`".to_string())
    })
}

/// Why GitHub might skip a job on a pull request, which it counts as a pass
/// where a merge requires the job's check: its `if`, unless that is
/// `always()` ([`scalar_text`]: quotes in a block are text, which GitHub
/// takes for a string and no function), or, for a job that `needs` another, no `if: always()`, since
/// GitHub skips it once one of them fails. `None` where every pull request
/// that starts the workflow runs the job.
fn may_be_skipped(text: &str, job: &str) -> Option<String> {
    let (jobs, _) = jobs(text);
    let (_, _, lines) = jobs.into_iter().find(|(id, _, _)| *id == job)?;
    let keys = entries(&lines);
    let key = |name: &str| keys.iter().find(|(key, _, _)| *key == name);
    if let Some((_, line, below)) = key("if") {
        let Some(condition) = scalar_text(line, below) else {
            return Some(
                "runs only an `if` the check cannot read, and GitHub counts a skipped required check as passed".to_string(),
            );
        };
        let condition = expression(&condition).unwrap_or(&condition);
        return (condition != "always()").then(|| {
            format!(
                "runs only `if: {condition}`, and GitHub counts a skipped required check as passed"
            )
        });
    }
    let (_, line, below) = key("needs")?;
    Some(format!(
        "needs `{}` and does not run `if: always()`, so a failure there skips it, and GitHub counts a skipped required check as passed",
        scalar(line, below)
    ))
}

/// The breaches of the required checks the page lists, for the workflows by
/// file name: a check that no leg of the job the page names reports, that
/// another leg reports as well or could report where the reader cannot work
/// out its legs, whose workflow a pull request to `main` might not start
/// ([`misses_main`]), where a merge waits for it, or whose job a pull request
/// might skip ([`may_be_skipped`]), where a merge takes it for passed.
fn unreported(workflows: &[(String, String)], required: &[Required]) -> Vec<String> {
    let reported: Vec<(String, Reported)> = workflows
        .iter()
        .flat_map(|(file, text)| check_names(file, text))
        .collect();
    let mut breaches = Vec::new();
    for (check, reporter) in required {
        let Some((file, job)) = reporter else {
            continue;
        };
        let named = format!("job `{job}` of {file}");
        let by = |reports: &dyn Fn(&Reported) -> bool| -> Vec<&str> {
            reported
                .iter()
                .filter(|(_, leg)| reports(leg))
                .map(|(by, _)| by.as_str())
                .collect()
        };
        let exact = by(&|leg| matches!(leg, Reported::Name(name) if name == check));
        let could = by(&|leg| matches!(leg, Reported::Pattern(parts) if follows(check, parts)));
        let mut said = match exact.as_slice() {
            [] => "no leg reports it".to_string(),
            [one] => format!("{one} reports it"),
            many => format!("{} report it", many.join(" and ")),
        };
        if !could.is_empty() {
            said = format!(
                "{said}, and the check cannot tell whether {} reports it as well",
                could.join(" or ")
            );
        }
        if exact != [named.as_str()] || !could.is_empty() {
            breaches.push(format!("`{check}`: the page names {named}, and {said}"));
        }
        let misses = workflows.iter().find(|(name, _)| name == file).map_or_else(
            || Some("does not run on `pull_request`".to_string()),
            |(_, text)| misses_main(text),
        );
        if let Some(why) = misses {
            breaches.push(format!("`{check}`: {file} {why}"));
        }
        let skipped = workflows
            .iter()
            .find(|(name, _)| name == file)
            .and_then(|(_, text)| may_be_skipped(text, job));
        if let Some(why) = skipped {
            breaches.push(format!("`{check}`: {named} {why}"));
        }
    }
    breaches
}

/// The legs the page leaves out of a job it requires another leg of: no job
/// stands for a matrix's legs, so one that branch protection does not name,
/// such as a PostgreSQL major added to `postgres` alone, blocks no merge when
/// it fails. A leg whose name the reader cannot work out is
/// [`unreported`]'s to refuse.
fn left_out(workflows: &[(String, String)], required: &[Required]) -> Vec<String> {
    workflows
        .iter()
        .flat_map(|(file, text)| check_names(file, text))
        .filter_map(|(by, leg)| match leg {
            Reported::Name(name) => Some((by, name)),
            Reported::Pattern(_) => None,
        })
        .filter(|(by, name)| {
            let named = required.iter().any(|(_, reporter)| {
                reporter
                    .as_ref()
                    .is_some_and(|(file, job)| *by == format!("job `{job}` of {file}"))
            });
            named && !required.iter().any(|(check, _)| check == name)
        })
        .map(|(by, name)| {
            format!("`{name}`: {by} reports it, and the page requires other legs of the job alone")
        })
        .collect()
}

#[test]
fn each_leg_of_a_job_with_a_required_check_is_required_itself() {
    let (Some(workflows), Some(required)) = (workflows(), required_checks()) else {
        return;
    };
    let breaches = left_out(&workflows, &required);
    assert!(breaches.is_empty(), "{}", breaches.join("\n"));
}

#[test]
fn a_leg_the_page_leaves_out_of_a_required_job_is_a_breach_and_a_job_it_names_nowhere_is_not() {
    let workflows = [("ci.yml".to_string(), NAMED.to_string())];
    let postgres = |version: &str| -> Required {
        (
            format!("postgres {version}"),
            Some(("ci.yml".to_string(), "postgres".to_string())),
        )
    };
    assert_eq!(
        left_out(&workflows, &[postgres("16"), postgres("18")]),
        Vec::<String>::new()
    );
    assert_eq!(
        left_out(&workflows, &[postgres("16")]),
        [
            "`postgres 18`: job `postgres` of ci.yml reports it, and the page requires other legs of the job alone"
        ]
    );
}

#[test]
fn each_required_check_is_one_leg_of_the_job_the_page_names_in_a_workflow_on_pull_request() {
    let (Some(workflows), Some(required)) = (workflows(), required_checks()) else {
        return;
    };
    assert!(
        required.iter().any(|(_, reporter)| reporter.is_some()),
        "the page gives no required check a job: {required:?}"
    );
    let breaches = unreported(&workflows, &required);
    assert!(breaches.is_empty(), "{}", breaches.join("\n"));
}

/// A workflow on `pull_request` whose jobs name their legs in each of the
/// ways the reader reads.
const NAMED: &str = r##"name: named

on:
  pull_request:

permissions:
  contents: read

jobs:
  checks:
    name: checks (${{ matrix.os }})
    strategy:
      fail-fast: false
      matrix:
        os: [ubuntu-latest, macos-latest]
        include:
          # a runner beside an os, and an os of its own
          - os: ubuntu-latest
            runner: runs-on=${{ github.run_id }}/runner=2cpu-linux-x64
          - os: windows-latest
    runs-on: ${{ matrix.runner || matrix.os }}
  postgres:
    name: postgres ${{ matrix.version }}
    strategy:
      matrix:
        version: ["16", "18"]
        include:
          - image: postgres
    runs-on: ubuntu-latest
  fmt:
    name: "fmt (${{ matrix.leg }}, ${{ matrix.size }})"
    strategy:
      matrix:
        include:
          - leg: baseline
            os: ubuntu-latest
          - leg: pilot
            os: ubuntu-latest
            size: 2cpu
            runner: 'runs-on=${{ github.run_id }}/runner=2cpu-linux-x64'
    runs-on: ${{ matrix.runner || matrix.os }}
  package:
    runs-on: ubuntu-latest
  storage:
    strategy:
      fail-fast: false
    runs-on: ubuntu-latest
"##;

#[test]
fn a_job_reports_its_name_for_each_leg_of_its_matrix_or_its_id_or_the_pattern_of_names_the_reader_cannot_work_out()
 {
    let names = |text: &str| -> Vec<String> {
        check_names("ci.yml", text)
            .into_iter()
            .map(|(_, reported)| match reported {
                Reported::Name(name) => name,
                Reported::Pattern(parts) => parts.join("…"),
            })
            .collect()
    };
    assert_eq!(
        names(NAMED),
        [
            "checks (ubuntu-latest)",
            "checks (macos-latest)",
            "checks (windows-latest)",
            "postgres 16",
            "postgres 18",
            "fmt (baseline, )",
            "fmt (pilot, 2cpu)",
            "package",
            "storage",
        ]
    );
    // two entries that each give the variable a value it does not write out
    // make two legs, under one name
    let twice = NAMED.replace(
        "          - os: windows-latest\n",
        "          - os: windows-latest\n          - os: windows-latest\n            runner: windows-2025\n",
    );
    assert_eq!(
        names(&twice)[..4],
        [
            "checks (ubuntu-latest)",
            "checks (macos-latest)",
            "checks (windows-latest)",
            "checks (windows-latest)",
        ]
    );
    // an entry in quotes beside a bare value of its text names each leg as
    // either way of fitting it would: the rule of runners alone refuses it
    let across = "name: ci\n\non:\n  pull_request:\n\njobs:\n  flags:\n    name: flags (${{ matrix.flag }})\n    strategy:\n      matrix:\n        flag: [true, false]\n        include:\n          - flag: 'true'\n            runner: runs-on/runner=2cpu-linux-x64\n    runs-on: ${{ matrix.runner || 'ubuntu-latest' }}\n";
    assert_eq!(names(across), ["flags (true)", "flags (false)"]);
    // the reader cannot tell what these report: a matrix's job with no name,
    // whose legs GitHub names after their values; a matrix of two variables,
    // with an exclude, written as an expression, or whose variable or
    // `include` is one; and a name with another expression in it
    let include = "        include:\n          # a runner beside an os, and an os of its own\n          - os: ubuntu-latest\n            runner: runs-on=${{ github.run_id }}/runner=2cpu-linux-x64\n          - os: windows-latest\n";
    for (from, to) in [
        ("    name: checks (${{ matrix.os }})\n", String::new()),
        (
            "        os: [ubuntu-latest, macos-latest]\n",
            "        os: [ubuntu-latest, macos-latest]\n        version: [\"16\"]\n".to_string(),
        ),
        (
            "        os: [ubuntu-latest, macos-latest]\n",
            "        os: [ubuntu-latest, macos-latest]\n        exclude:\n          - os: macos-latest\n"
                .to_string(),
        ),
        (
            "      matrix:\n        os: [ubuntu-latest, macos-latest]\n",
            "      matrix: ${{ fromJSON(vars.MATRIX) }}\n".to_string(),
        ),
        (
            "        os: [ubuntu-latest, macos-latest]\n",
            "        os: ${{ fromJSON(vars.OS) }}\n".to_string(),
        ),
        (include, "        include: ${{ fromJSON(vars.INCLUDE) }}\n".to_string()),
        (
            "    name: checks (${{ matrix.os }})\n",
            "    name: checks (${{ matrix.os }}${{ github.run_id }})\n".to_string(),
        ),
        // a number bare, which GitHub writes `3.1`, and an item in quotes
        // with a comma in it, which the reader does not cut
        (
            "        os: [ubuntu-latest, macos-latest]\n",
            "        os: [3.10, macos-latest]\n".to_string(),
        ),
        // a variable given a scalar, or nothing, where GitHub takes a list
        (
            "        os: [ubuntu-latest, macos-latest]\n",
            "        os: ubuntu-latest\n".to_string(),
        ),
        (
            "        os: [ubuntu-latest, macos-latest]\n",
            "        os:\n".to_string(),
        ),
        // the matrix's value, and an entry's, in an escape YAML decodes
        (
            "        os: [ubuntu-latest, macos-latest]\n",
            "        os: [\"ubuntu\\u002dlatest\", macos-latest]\n".to_string(),
        ),
        (
            "          - os: windows-latest\n",
            "          - os: \"windows\\u002dlatest\"\n".to_string(),
        ),
    ] {
        let mut workflow = NAMED.replacen(from, &to, 1);
        if from.starts_with("      matrix:") {
            workflow = workflow.replacen(include, "", 1);
        }
        assert_ne!(workflow, NAMED, "{from}");
        let read = names(&workflow);
        assert_eq!(read[0], "checks (…)", "{workflow}");
        assert_eq!(read[1..], names(NAMED)[3..], "{workflow}");
    }
    // a field the name takes, given by an expression that GitHub evaluates
    // first, and a quoted `}}` inside the name's expression, which ends
    // nothing: the reader cannot tell either job's names
    let valued = NAMED.replace(
        "            size: 2cpu\n",
        "            size: ${{ vars.SIZE }}\n",
    );
    assert_eq!(names(&valued)[5..7], ["fmt (…, …)", "package"]);
    let quoted = NAMED.replace(
        "    name: postgres ${{ matrix.version }}\n",
        "    name: ${{ '}}' && 'package' }}\n",
    );
    assert_eq!(names(&quoted)[3..5], ["…", "fmt (baseline, )"]);
    // a strategy written on its key's line, a flow mapping
    let strategy = format!(
        "    strategy:\n      fail-fast: false\n      matrix:\n        os: [ubuntu-latest, macos-latest]\n{include}"
    );
    let inline = NAMED.replace(
        &strategy,
        "    strategy: {matrix: {os: [ubuntu-latest, macos-latest]}}\n",
    );
    assert_ne!(inline, NAMED);
    assert_eq!(names(&inline)[0], "checks (…)");
    // a quote left open runs on into the lines below, so the check cannot
    // follow the workflow at all
    let open = NAMED.replace(
        "        os: [ubuntu-latest, macos-latest]\n",
        "        os: [\"ubuntu-latest, macos-latest\", 'x]\n",
    );
    assert_eq!(names(&open), ["…"]);
    // a name YAML decodes from an escape could be any, and one it decodes
    // from quotes alone the reader decodes too
    let escaped = NAMED.replace(
        "    name: checks (${{ matrix.os }})\n",
        "    name: \"check\\u0073 (${{ matrix.os }})\"\n",
    );
    assert_eq!(names(&escaped)[0], "…");
    // a job with no name whose strategy the reader cannot read reports its
    // id, if it has no matrix, or its legs' values after it, and a job
    // written on one line any name at all
    let last = names(NAMED).len();
    let flowed = NAMED.replace(
        "  storage:\n    strategy:\n      fail-fast: false\n",
        "  storage:\n    strategy: {fail-fast: false}\n",
    );
    assert_ne!(flowed, NAMED);
    assert_eq!(names(&flowed)[last - 1..], ["storage", "storage (…)"]);
    // a matrix that makes no leg
    let legless = format!(
        "{NAMED}  empty:\n    strategy:\n      matrix:\n        include:\n    runs-on: ubuntu-latest\n"
    );
    assert_eq!(names(&legless)[last..], ["empty (…)"]);
    // a job that calls another workflow, with a name or without one, a leg
    // of its matrix or not
    let calls = format!(
        "{NAMED}  call:\n    uses: ./.github/workflows/reusable.yml\n  build:\n    name: build (${{{{ matrix.os }}}})\n    strategy:\n      matrix:\n        os: [ubuntu-latest]\n    uses: ./.github/workflows/reusable.yml\n"
    );
    assert_eq!(
        names(&calls)[last..],
        ["call / …", "build (ubuntu-latest) / …"]
    );
    let unread = format!("{NAMED}  other: {{name: package, runs-on: ubuntu-latest}}\n");
    assert_eq!(names(&unread)[0], "…");
    let single = NAMED.replace(
        "    name: postgres ${{ matrix.version }}\n",
        "    name: 'it''s ${{ matrix.version }}'\n",
    );
    assert_eq!(names(&single)[3..5], ["it's 16", "it's 18"]);
}

#[test]
fn a_required_check_no_leg_reports_two_legs_report_a_leg_the_reader_cannot_work_out_could_report_or_a_workflow_off_pull_requests_reports_is_a_breach()
 {
    let required: [Required; 2] = [
        (
            "checks (ubuntu-latest)".to_string(),
            Some(("ci.yml".to_string(), "checks".to_string())),
        ),
        ("CodeRabbit".to_string(), None),
    ];
    let breaches = |workflows: &[(&str, String)]| {
        let workflows: Vec<(String, String)> = workflows
            .iter()
            .map(|(name, text)| (name.to_string(), text.clone()))
            .collect();
        unreported(&workflows, &required)
    };
    let pilot = "name: pilot\n\non: workflow_dispatch\n\npermissions:\n  contents: read\n\njobs:\n  fmt:\n    name: checks (ubuntu-latest)\n    runs-on: ubuntu-latest\n";
    // a matrix the reader cannot work out, as an exclude makes one: GitHub
    // still runs the leg it leaves, `checks (ubuntu-latest)` among them
    let excluded = NAMED.replace(
        "        os: [ubuntu-latest, macos-latest]\n",
        "        os: [ubuntu-latest, macos-latest]\n        exclude:\n          - os: macos-latest\n",
    );
    // NAMED with another `on`
    let on = |on: &str| NAMED.replacen("on:\n  pull_request:\n", on, 1);
    // a matrix's job with no name, whose legs GitHub names `testnet (…)`
    let unnamed = "name: conformance\n\non: workflow_dispatch\n\npermissions:\n  contents: read\n\njobs:\n  testnet:\n    strategy:\n      matrix:\n        include:\n          - exchange: binance\n    runs-on: ubuntu-latest\n";
    let cases = vec![
        (vec![("ci.yml", NAMED.to_string())], vec![]),
        (
            vec![
                ("ci.yml", NAMED.to_string()),
                ("conformance.yml", unnamed.to_string()),
            ],
            vec![],
        ),
        // another workflow's job whose legs the reader cannot work out, and
        // the page's own job made so
        (
            vec![
                ("ci.yml", NAMED.to_string()),
                ("other.yml", excluded.clone()),
            ],
            vec![
                "`checks (ubuntu-latest)`: the page names job `checks` of ci.yml, and job `checks` of ci.yml reports it, and the check cannot tell whether job `checks` of other.yml reports it as well"
                    .to_string(),
            ],
        ),
        // another workflow's job whose name, or the matrix value its name
        // takes, is an expression GitHub evaluates, a quoted `}}` in it or not
        (
            vec![
                ("ci.yml", NAMED.to_string()),
                (
                    "other.yml",
                    pilot.replace(
                        "    name: checks (ubuntu-latest)\n",
                        "    name: ${{ '}}' && 'checks (ubuntu-latest)' }}\n",
                    ),
                ),
            ],
            vec![
                "`checks (ubuntu-latest)`: the page names job `checks` of ci.yml, and job `checks` of ci.yml reports it, and the check cannot tell whether job `fmt` of other.yml reports it as well"
                    .to_string(),
            ],
        ),
        (
            vec![
                ("ci.yml", NAMED.to_string()),
                (
                    "other.yml",
                    pilot.replace(
                        "    name: checks (ubuntu-latest)\n",
                        "    name: ${{ matrix.check }}\n    strategy:\n      matrix:\n        include:\n          - check: ${{ 'checks (ubuntu-latest)' }}\n",
                    ),
                ),
            ],
            vec![
                "`checks (ubuntu-latest)`: the page names job `checks` of ci.yml, and job `checks` of ci.yml reports it, and the check cannot tell whether job `fmt` of other.yml reports it as well"
                    .to_string(),
            ],
        ),
        (
            vec![
                ("ci.yml", NAMED.to_string()),
                (
                    "other.yml",
                    pilot.replace(
                        "    name: checks (ubuntu-latest)\n",
                        "    name: checks (${{ matrix.os }})\n    strategy: {matrix: {os: [ubuntu-latest]}}\n",
                    ),
                ),
            ],
            vec![
                "`checks (ubuntu-latest)`: the page names job `checks` of ci.yml, and job `checks` of ci.yml reports it, and the check cannot tell whether job `fmt` of other.yml reports it as well"
                    .to_string(),
            ],
        ),
        (
            vec![
                ("ci.yml", NAMED.to_string()),
                (
                    "other.yml",
                    pilot.replace(
                        "    name: checks (ubuntu-latest)\n",
                        "    name: \"checks (ubuntu\\u002dlatest)\"\n",
                    ),
                ),
            ],
            vec![
                "`checks (ubuntu-latest)`: the page names job `checks` of ci.yml, and job `checks` of ci.yml reports it, and the check cannot tell whether job `fmt` of other.yml reports it as well"
                    .to_string(),
            ],
        ),
        // the event's filters: a pull request to main has to start a run
        (vec![("ci.yml", on("on: [push, pull_request]\n"))], vec![]),
        (
            vec![("ci.yml", on("on:\n  pull_request:\n    branches: [main, develop]\n"))],
            vec![],
        ),
        (
            vec![("ci.yml", on("on:\n  pull_request:\n    branches:\n      - '**'\n"))],
            vec![],
        ),
        (
            vec![("ci.yml", on("on:\n  pull_request:\n    branches: [develop]\n"))],
            vec![
                "`checks (ubuntu-latest)`: ci.yml filters `pull_request` by `branches` that do not name `main`"
                    .to_string(),
            ],
        ),
        (
            vec![("ci.yml", on("on:\n  pull_request:\n    branches: ['**', '!main']\n"))],
            vec![
                "`checks (ubuntu-latest)`: ci.yml filters `pull_request` by `branches` that do not name `main`"
                    .to_string(),
            ],
        ),
        (
            vec![("ci.yml", on("on:\n  pull_request:\n    branches: ['**', \"\\u0021main\"]\n"))],
            vec![
                "`checks (ubuntu-latest)`: ci.yml filters `pull_request` by `branches` in a form the check cannot read"
                    .to_string(),
            ],
        ),
        (
            vec![("ci.yml", on("on:\n  pull_request:\n    branches: [\"develop, main, release\"]\n"))],
            vec![
                "`checks (ubuntu-latest)`: ci.yml filters `pull_request` by `branches` that do not name `main`"
                    .to_string(),
            ],
        ),
        (
            vec![("ci.yml", on("on:\n  pull_request:\n    branches: [**]\n"))],
            vec![
                "`checks (ubuntu-latest)`: the page names job `checks` of ci.yml, and no leg reports it, and the check cannot tell whether a job of ci.yml the check cannot read reports it as well"
                    .to_string(),
                "`checks (ubuntu-latest)`: ci.yml holds `branches: [**]`, which the check cannot read"
                    .to_string(),
            ],
        ),
        (
            vec![("ci.yml", on("on:\n  pull_request:\n    paths: ['src/**']\n"))],
            vec![
                "`checks (ubuntu-latest)`: ci.yml filters `pull_request` by `paths`, which could start no run"
                    .to_string(),
            ],
        ),
        (
            vec![("ci.yml", on("on:\n  pull_request:\n    branches-ignore: [main]\n"))],
            vec![
                "`checks (ubuntu-latest)`: ci.yml filters `pull_request` by `branches-ignore`, which could start no run"
                    .to_string(),
            ],
        ),
        (
            vec![("ci.yml", on("on:\n  pull_request: {branches: [main]}\n"))],
            vec![
                "`checks (ubuntu-latest)`: ci.yml filters `pull_request` in a form the check cannot read"
                    .to_string(),
            ],
        ),
        (
            vec![("ci.yml", excluded)],
            vec![
                "`checks (ubuntu-latest)`: the page names job `checks` of ci.yml, and no leg reports it, and the check cannot tell whether job `checks` of ci.yml reports it as well"
                    .to_string(),
            ],
        ),
        // the os the check is named after, moved
        (
            vec![(
                "ci.yml",
                NAMED.replace("os: [ubuntu-latest, macos-latest]", "os: [ubuntu-24.04, macos-latest]")
                    .replace("          - os: ubuntu-latest\n", "          - os: ubuntu-24.04\n"),
            )],
            vec![
                "`checks (ubuntu-latest)`: the page names job `checks` of ci.yml, and no leg reports it"
                    .to_string(),
            ],
        ),
        // the job renamed
        (
            vec![("ci.yml", NAMED.replace("  checks:\n", "  check:\n"))],
            vec![
                "`checks (ubuntu-latest)`: the page names job `checks` of ci.yml, and job `check` of ci.yml reports it"
                    .to_string(),
            ],
        ),
        // a pilot that takes the check's name
        (
            vec![("ci.yml", NAMED.to_string()), ("pilot.yml", pilot.to_string())],
            vec![
                "`checks (ubuntu-latest)`: the page names job `checks` of ci.yml, and job `checks` of ci.yml and job `fmt` of pilot.yml report it"
                    .to_string(),
            ],
        ),
        // the workflow off pull requests, or gone
        (
            vec![("ci.yml", NAMED.replace("  pull_request:\n", "  push:\n"))],
            vec!["`checks (ubuntu-latest)`: ci.yml does not run on `pull_request`".to_string()],
        ),
        (
            vec![("pilot.yml", pilot.to_string())],
            vec![
                "`checks (ubuntu-latest)`: the page names job `checks` of ci.yml, and job `fmt` of pilot.yml reports it"
                    .to_string(),
                "`checks (ubuntu-latest)`: ci.yml does not run on `pull_request`".to_string(),
            ],
        ),
    ];
    for (workflows, expected) in cases {
        assert_eq!(breaches(&workflows), expected, "{workflows:?}");
    }
}

#[test]
fn a_row_of_the_required_checks_the_reader_cannot_read_fails_the_read_rather_than_leaving_its_check_out()
 {
    let page = |rows: &str| {
        format!(
            "<!-- begin: required checks -->\n| Check | Workflow | Job |\n| --- | --- | --- |\n{rows}<!-- end: required checks -->\n"
        )
    };
    assert_eq!(
        required_checks_in(&page(
            "| `package` | `ci.yml` | `package` |\n| `CodeRabbit` | None | The CodeRabbit app |\n"
        )),
        Ok(vec![
            (
                "package".to_string(),
                Some(("ci.yml".to_string(), "package".to_string()))
            ),
            ("CodeRabbit".to_string(), None),
        ])
    );
    let unread = |row: &str| {
        format!("`{row}` gives neither `None` nor a workflow and a job, each in a code span")
    };
    for (row, error) in [
        (
            "| `package` | `ci.yml` | package |",
            unread("| `package` | `ci.yml` | package |"),
        ),
        (
            "| `package` | ci.yml | `package` |",
            unread("| `package` | ci.yml | `package` |"),
        ),
        (
            "| `package` | | `package` |",
            unread("| `package` | | `package` |"),
        ),
        (
            "| `package` | none | `package` |",
            unread("| `package` | none | `package` |"),
        ),
        (
            "| `package` | `ci.yml` | `` |",
            unread("| `package` | `ci.yml` | `` |"),
        ),
        (
            "| package | `ci.yml` | `package` |",
            "`| package | `ci.yml` | `package` |` gives no check".to_string(),
        ),
        (
            "| `package` | `ci.yml` |",
            "`| `package` | `ci.yml` |` is not a row of three cells".to_string(),
        ),
    ] {
        assert_eq!(
            required_checks_in(&page(&format!("{row}\n"))),
            Err(error),
            "{row}"
        );
    }
    assert_eq!(
        required_checks_in("no table here"),
        Err("the page has no table of required checks".to_string())
    );
    // GitHub reads a row without its outer `|` as a row, so the reader does
    assert_eq!(
        required_checks_in(&page(
            "`package` | `ci.yml` | `package`\n| `python` | `ci.yml` | `python`\n\n`storage` | `ci.yml` | `storage` |\n"
        ))
        .map(|rows| rows.len()),
        Ok(3)
    );
    assert_eq!(
        required_checks_in(&page("some words\n")),
        Err("`some words` is not a row of three cells".to_string())
    );
    let unopened = "<!-- begin: required checks -->\n| `package` | `ci.yml` | `package` |\n<!-- end: required checks -->\n";
    assert_eq!(
        required_checks_in(unopened),
        Err("the table does not open with `| Check | Workflow | Job |`".to_string())
    );
    let unruled = "<!-- begin: required checks -->\n| Check | Workflow | Job |\n| `package` | `ci.yml` | `package` |\n<!-- end: required checks -->\n";
    assert_eq!(
        required_checks_in(unruled),
        Err("the table's header has no line of dashes under it".to_string())
    );
    // the dashes take a colon at either edge, and none between
    let ruled = |rule: &str| {
        required_checks_in(&format!(
            "<!-- begin: required checks -->\n| Check | Workflow | Job |\n{rule}\n| `package` | `ci.yml` | `package` |\n<!-- end: required checks -->\n"
        ))
        .map(|rows| rows.len())
    };
    assert_eq!(ruled("| :--- | ---: | :---: |"), Ok(1));
    for rule in [
        "| ---:--- | --- | --- |",
        "| :: | --- | --- |",
        "| --- | | --- |",
    ] {
        assert_eq!(
            ruled(rule),
            Err("the table's header has no line of dashes under it".to_string()),
            "{rule}"
        );
    }
}

#[test]
fn a_pattern_keeps_a_names_literal_parts_in_order_and_takes_any_text_where_an_expression_stood() {
    assert_eq!(name_pattern("checks (${{ matrix.os }})"), ["checks (", ")"]);
    assert_eq!(name_pattern("${{ matrix.os }} build"), ["", " build"]);
    assert_eq!(
        name_pattern("a ${{ x }}${{ y }} b ${{ z }} c"),
        ["a ", " b ", " c"]
    );
    assert_eq!(name_pattern("package"), ["package"]);
    assert_eq!(name_pattern("unclosed ${{ matrix.os"), ["unclosed ", ""]);
    assert_eq!(name_pattern("${{ '}}' && 'package' }}"), ["", ""]);
    assert_eq!(name_pattern("a ${{ 'it''s }}' }} b"), ["a ", " b"]);
    assert_eq!(expression_end("${{ matrix.os }} (x)"), Some(16));
    assert_eq!(expression_end("${{ '}}' }}"), Some(11));
    assert_eq!(expression_end("${{ '}}"), None);
    let parts =
        |parts: &[&str]| -> Vec<String> { parts.iter().map(|part| part.to_string()).collect() };
    assert!(follows(
        "checks (ubuntu-latest)",
        &parts(&["checks (", ")"])
    ));
    assert!(follows("checks ()", &parts(&["checks (", ")"])));
    assert!(!follows("checks", &parts(&["checks (", ")"])));
    assert!(!follows(
        "wheel (ubuntu-latest)",
        &parts(&["checks (", ")"])
    ));
    assert!(follows("a 1 b 2 c", &parts(&["a ", " b ", " c"])));
    assert!(!follows("a 1 c 2 b", &parts(&["a ", " b ", " c"])));
    assert!(follows("package", &parts(&["package"])));
    assert!(!follows("packages", &parts(&["package"])));
    // the first part and the last may not share the name's text
    assert!(!follows("ab", &parts(&["ab", "b"])));
    // an expression left open takes the rest of the name
    assert!(follows(
        "unclosed (ubuntu-latest)",
        &parts(&["unclosed ", ""])
    ));
    assert!(!follows(
        "closed (ubuntu-latest)",
        &parts(&["unclosed ", ""])
    ));
}

#[test]
fn a_value_is_read_only_where_yaml_and_github_leave_it_as_the_reader_reads_it() {
    let read = |scalar: &str| exact_scalar(scalar);
    for scalar in [
        "ubuntu-latest",
        "checks (${{ matrix.os }})",
        "runs-on=${{ github.run_id }}/runner=2cpu-linux-x64",
        "postgres:16",
        "2cpu",
        "-x",
        "16",
        "-16",
        "0",
        "true",
        "ubuntu-24.04",
    ] {
        assert_eq!(read(scalar), Some(scalar.to_string()), "{scalar}");
    }
    for (scalar, decoded) in [
        ("'**'", "**"),
        ("\"3.10\"", "3.10"),
        ("'it''s'", "it's"),
        ("' main '", " main "),
        ("\"a, b\"", "a, b"),
    ] {
        assert_eq!(read(scalar), Some(decoded.to_string()), "{scalar}");
    }
    for scalar in [
        "",
        "a #b",
        "1.89",
        "0.5",
        "16.0000000000000001",
        "3.10",
        "16.0",
        "016",
        "+16",
        "-0",
        "1e3",
        "0x1F",
        ".5",
        "True",
        "null",
        "~",
        ".inf",
        "**",
        "!main",
        "&anchor",
        "[a, b]",
        "{a: b}",
        ">-",
        "os: ubuntu-latest",
        "- a",
        "'a' b",
        "'it's'",
        "\"\\u0021main\"",
        "\"a\"b\"",
        "'unclosed",
    ] {
        assert_eq!(read(scalar), None, "{scalar}");
    }
    let items = |inner: &str| {
        flow_items(inner).map(|items| {
            items
                .iter()
                .map(|item| item.trim().to_string())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(
        items("a, 'b, c', \"d, e\""),
        Some(vec!["a".into(), "'b, c'".into(), "\"d, e\"".into()])
    );
    assert_eq!(
        items("'it''s, x', y,"),
        Some(vec!["'it''s, x'".into(), "y".into()])
    );
    for inner in ["it's, x", "'unclosed, x", "a, [b]", "a, {b: c}"] {
        assert_eq!(items(inner), None, "{inner}");
    }
    let values = |line: &str, below: &[&str]| exact_values(line, below);
    assert_eq!(
        values("branches: main", &[]),
        Some(vec!["main".to_string()])
    );
    assert_eq!(
        values("branches: ['**', main]", &[]),
        Some(vec!["**".to_string(), "main".to_string()])
    );
    assert_eq!(
        values("branches:", &["  - main", "  - 'release/**'"]),
        Some(vec!["main".to_string(), "release/**".to_string()])
    );
    for (line, below) in [
        ("branches: [main", &[][..]),
        ("branches: [main,", &["    release]"][..]),
        ("branches: [main, [release]]", &[][..]),
        ("branches:", &["  - - main"][..]),
        ("branches:", &["  - >-", "    main"][..]),
        ("branches: >-", &["  main"][..]),
        ("branches: [a, , b]", &[][..]),
    ] {
        assert_eq!(values(line, below), None, "{line} {below:?}");
    }
}

#[test]
fn a_job_the_reader_cannot_tell_the_name_of_is_a_breach_of_each_required_check_it_could_report() {
    let required: [Required; 2] = [
        (
            "package".to_string(),
            Some(("ci.yml".to_string(), "package".to_string())),
        ),
        (
            "postgres 16".to_string(),
            Some(("ci.yml".to_string(), "postgres".to_string())),
        ),
    ];
    let breaches = |job: &str| {
        let other = format!(
            "name: other\n\non: workflow_dispatch\n\npermissions:\n  contents: read\n\njobs:\n{job}"
        );
        unreported(
            &[
                ("ci.yml".to_string(), NAMED.to_string()),
                ("other.yml".to_string(), other),
            ],
            &required,
        )
    };
    let could = |check: &str, job: &str, by: &str| {
        format!(
            "`{check}`: the page names job `{job}` of ci.yml, and job `{job}` of ci.yml reports it, and the check cannot tell whether {by} reports it as well"
        )
    };
    // jobs whose names the reader works out, or that name no required check
    assert_eq!(
        breaches("  lint:\n    strategy:\n      fail-fast: false\n    runs-on: ubuntu-latest\n"),
        Vec::<String>::new()
    );
    // a strategy written on its key's line, with a matrix or without one
    assert_eq!(
        breaches("  package:\n    strategy: {fail-fast: false}\n    runs-on: ubuntu-latest\n"),
        [could("package", "package", "job `package` of other.yml")]
    );
    // a job written on one line
    assert_eq!(
        breaches("  other: {name: package, runs-on: ubuntu-latest}\n"),
        [
            could(
                "package",
                "package",
                "a job of other.yml the check cannot read"
            ),
            could(
                "postgres 16",
                "postgres",
                "a job of other.yml the check cannot read"
            ),
        ]
    );
    // a bare number GitHub reads as a double, and writes as `16`
    assert_eq!(
        breaches(
            "  db:\n    name: postgres ${{ matrix.version }}\n    strategy:\n      matrix:\n        version: [16.0000000000000001]\n    runs-on: ubuntu-latest\n"
        ),
        [could("postgres 16", "postgres", "job `db` of other.yml")]
    );
}

#[test]
fn a_required_checks_job_that_calls_a_workflow_or_that_a_pull_request_could_skip_is_a_breach() {
    let required: [Required; 2] = [
        (
            "checks (ubuntu-latest)".to_string(),
            Some(("ci.yml".to_string(), "checks".to_string())),
        ),
        (
            "package".to_string(),
            Some(("ci.yml".to_string(), "package".to_string())),
        ),
    ];
    let breaches =
        |workflow: &str| unreported(&[("ci.yml".to_string(), workflow.to_string())], &required);
    let package = |keys: &str| {
        let workflow = NAMED.replace(
            "  package:\n    runs-on: ubuntu-latest\n",
            &format!("  package:\n{keys}    runs-on: ubuntu-latest\n"),
        );
        assert_ne!(workflow, NAMED, "{keys}");
        breaches(&workflow)
    };
    // `always()` runs the job whatever came before it, however it is spelled
    for condition in [
        "always()",
        "${{ always() }}",
        "\"${{ always() }}\"",
        "'always()'",
        ">-\n      always()",
    ] {
        assert_eq!(
            package(&format!("    needs: checks\n    if: {condition}\n")),
            Vec::<String>::new(),
            "{condition}"
        );
    }
    let skipped = "GitHub counts a skipped required check as passed";
    assert_eq!(
        package("    if: github.event_name == 'push'\n"),
        [format!(
            "`package`: job `package` of ci.yml runs only `if: github.event_name == 'push'`, and {skipped}"
        )]
    );
    assert_eq!(
        package("    needs: [checks, postgres]\n"),
        [format!(
            "`package`: job `package` of ci.yml needs `[checks, postgres]` and does not run `if: always()`, so a failure there skips it, and {skipped}"
        )]
    );
    assert_eq!(
        package("    needs: checks\n    if: ${{ success() }}\n"),
        [format!(
            "`package`: job `package` of ci.yml runs only `if: success()`, and {skipped}"
        )]
    );
    // the quotes of a block are its text, so GitHub takes this for a string
    // and runs the job only where nothing before it failed, and one the
    // reader cannot decode could be any condition
    assert_eq!(
        package("    needs: checks\n    if: |-\n      'always()'\n"),
        [format!(
            "`package`: job `package` of ci.yml runs only `if: 'always()'`, and {skipped}"
        )]
    );
    assert_eq!(
        package("    if: \"\\u0061lways()\"\n"),
        [format!(
            "`package`: job `package` of ci.yml runs only an `if` the check cannot read, and {skipped}"
        )]
    );
    // a matrix's job too, each of whose legs is a check of its own
    let pushed = NAMED.replace(
        "    name: checks (${{ matrix.os }})\n",
        "    name: checks (${{ matrix.os }})\n    if: github.event_name == 'push'\n",
    );
    assert_ne!(pushed, NAMED);
    assert_eq!(
        breaches(&pushed),
        [format!(
            "`checks (ubuntu-latest)`: job `checks` of ci.yml runs only `if: github.event_name == 'push'`, and {skipped}"
        )]
    );
    // a job that calls another workflow reports `package / build`
    let called = NAMED.replace(
        "  package:\n    runs-on: ubuntu-latest\n",
        "  package:\n    uses: ./.github/workflows/build.yml\n",
    );
    assert_ne!(called, NAMED);
    assert_eq!(
        breaches(&called),
        ["`package`: the page names job `package` of ci.yml, and no leg reports it"]
    );
}

/// The organization's larger runners, which GitHub hosts and bills by the
/// minute, by the labels that `gh api orgs/quantforge-rs/actions/hosted-runners`
/// gave on 2026-12-22. Their runner group is open to every repository of the
/// organization, public ones too, so a job takes one by its label alone. A
/// larger runner the organization adds joins this list.
const LARGER_RUNNERS: [&str; 3] = ["ubuntu-latest-m", "ubuntu-latest-l", "windows-latest-l"];

/// Whether a label, in lowercase, is one of RunsOn's, in any of its forms:
/// `runs-on=…`, `runs-on/…`, `runs-on,…` or a bare `runs-on` in a list. The
/// fifth rule, and the page's table of the jobs on RunsOn, hold what it asks.
fn runs_on_label(label: &str) -> bool {
    label == "runs-on"
        || ["runs-on=", "runs-on/", "runs-on,"]
            .iter()
            .any(|form| label.starts_with(form))
}

/// Whether a label, in lowercase, names a runner that GitHub hosts: one of
/// its images ([`GITHUB_IMAGES`]) or one of the organization's larger runners
/// ([`LARGER_RUNNERS`]).
fn github_hosted(label: &str) -> bool {
    github_image(label) || LARGER_RUNNERS.contains(&label)
}

/// What a job's `runs-on` gives every run but a fork's pull request, where it
/// sends a fork's pull request to GitHub's runners as
/// [`sends_forks_to_github`] reads it: the expression after
/// `FROM_A_FORK && <a fork's runner> ||`. `None` where it does not, and every
/// run takes what the whole of it gives.
fn others_runner<'a>(runs_on: &'a str, job: &[&str]) -> Option<&'a str> {
    if !sends_forks_to_github(runs_on, job) {
        return None;
    }
    let fork_runner = expression(runs_on)?
        .strip_prefix(FROM_A_FORK)?
        .strip_prefix(" && ")?;
    match fork_runner.strip_prefix("(matrix.") {
        Some(rest) => rest.split_once(") || ").map(|(_, others)| others),
        None => fork_runner.split_once(" || ").map(|(_, others)| others),
    }
}

/// Every text an expression can give on one leg of its job's matrix, if the
/// check can tell ([`leg_expression_values`]).
fn leg_expression_texts(expression: &str, leg: &Leg) -> Result<Vec<String>, String> {
    let values = leg_expression_values(expression, leg)?;
    Ok(values.into_iter().map(|(text, _)| text).collect())
}

/// Every text an expression can give on one leg of its job's matrix, if the
/// check can tell, each with whether GitHub takes it for false, as GitHub
/// reads its operators: `X || Y` gives `X` unless `X` counts as false, and
/// `Y` then; `X && Y` gives `Y` unless `X` counts as false, and `X` then,
/// which leaves it to the `||` after it. The check reads no condition, so an
/// alternative behind one gives its text, and leaves it to the next as a
/// failed condition does, as nothing, `0` or `false` ([`expression_texts`]).
/// Where the last alternative leaves it, the expression gives what counts as
/// false there, as its text: a bare `false` of the matrix, which `format(…)`
/// writes as `false`. An operand reads as [`operand_texts`] reads it, but for
/// a variable of the matrix, which gives the leg's own value
/// ([`leg_operand_values`]). The error is the part the check cannot read.
fn leg_expression_values(expression: &str, leg: &Leg) -> Result<Vec<(String, bool)>, String> {
    let alternatives = parts(expression, "||").ok_or(expression)?;
    let mut given = Vec::new();
    for (at, alternative) in alternatives.iter().enumerate() {
        let operands = parts(alternative, "&&").ok_or(*alternative)?;
        let (operand, conditions) = operands.split_last().ok_or(*alternative)?;
        let mut values = leg_operand_values(operand, leg)?;
        if !conditions.is_empty() {
            values.extend(["", "0", "false"].map(|text| (text.to_string(), true)));
        }
        let leaves_it = values.iter().any(|(_, falsy)| *falsy);
        let last = at + 1 == alternatives.len();
        given.extend(values.into_iter().filter(|(_, falsy)| last || !falsy));
        if !leaves_it {
            break;
        }
    }
    Ok(given)
}

/// Every text an operand gives on one leg, and whether GitHub takes it for
/// false ([`leg_expression_values`]), as [`operand_texts`] reads it, but for
/// a variable of the matrix: the leg's value ([`LegValue`]), a scalar whose
/// own expressions read no matrix ([`texts`]), or nothing where the leg
/// gives it none; and for one of [`NUMBERS`], which differs from run to run
/// or from leg to leg: its name, which no runner the page lists may hold
/// ([`job_off_runs_on`]), and for `strategy.job-index`, `0` as well, which
/// it is on the first leg. Nothing counts as false, and `0` too.
fn leg_operand_values(operand: &str, leg: &Leg) -> Result<Vec<(String, bool)>, String> {
    if let Some(expression) = in_parentheses(operand) {
        return leg_expression_values(expression, leg);
    }
    if NUMBERS.contains(&operand) {
        let mut values = vec![(operand.to_string(), false)];
        if operand == "strategy.job-index" {
            values.push(("0".to_string(), true));
        }
        return Ok(values);
    }
    let texts = if let Some(key) = operand.strip_prefix("matrix.").filter(|key| plain_key(key)) {
        match leg.iter().find(|(name, _)| name.eq_ignore_ascii_case(key)) {
            Some((_, value)) if value.falsy() => return Ok(vec![(value.text.clone(), true)]),
            // GitHub gives a matrix's own values no matrix to read
            Some((_, value)) => texts(&value.text, &[])?,
            None => vec![String::new()],
        }
    } else if let Some(arguments) = operand.strip_prefix("format").and_then(in_parentheses) {
        format_texts(operand, arguments, &|argument| {
            leg_expression_texts(argument, leg)
        })?
    } else {
        operand_texts(operand, &[])?
    };
    Ok(texts
        .into_iter()
        .map(|text| {
            let falsy = text.is_empty();
            (text, falsy)
        })
        .collect())
}

/// What a job's `runs-on`, the key's `line` and the lines `below` it, gives a
/// run that is no fork's pull request, outcome by outcome: the labels a
/// runner has to hold, in lowercase, as GitHub matches them. That is what
/// follows a fork's runner where the `runs-on` sends a fork's pull request to
/// GitHub's runners ([`others_runner`]), and the whole of it otherwise: one
/// expression, on one line or folded, which gives a label for each text it
/// can give, or a label or a list of them ([`value_labels`]), each text of
/// each beside each of the others'. `reads` reads each expression
/// ([`Reads`]). The error is the part the check cannot read.
fn others_runners(
    line: &str,
    below: &[&str],
    job: &[&str],
    reads: Reads<'_>,
) -> Result<Vec<Vec<String>>, String> {
    let runs_on = runs_on_scalar(line, below);
    let written = match others_runner(&runs_on, job) {
        Some(others) => vec![format!("${{{{ {others} }}}}")],
        None if expression(&runs_on).is_some() => vec![runs_on.clone()],
        None => value_labels(value(line), below)
            .ok_or(line.trim())?
            .into_iter()
            .map(str::to_string)
            .collect(),
    };
    let mut outcomes = vec![Vec::new()];
    for label in &written {
        let given = texts_read(label, reads)?;
        outcomes = outcomes
            .iter()
            .flat_map(|outcome: &Vec<String>| {
                given.iter().map(move |text| {
                    let mut outcome = outcome.clone();
                    outcome.push(text.to_ascii_lowercase());
                    outcome
                })
            })
            .collect();
    }
    Ok(outcomes)
}

/// The runner an outcome of a `runs-on` names off RunsOn ([`others_runners`]),
/// if it does: its labels joined by `, `, where it holds one at least and
/// none of RunsOn's ([`runs_on_label`]). An outcome that holds no label is
/// the falsy end of an expression, which names no runner.
fn off_runner(outcome: &[String]) -> Option<String> {
    let labels: Vec<&str> = outcome
        .iter()
        .map(String::as_str)
        .filter(|label| !label.is_empty())
        .collect();
    let off = !labels.is_empty() && !labels.iter().any(|label| runs_on_label(label));
    off.then(|| labels.join(", "))
}

/// A leg that takes a runner other than RunsOn's on a run that is no fork's
/// pull request: its job, the check it reports, and the labels its runner
/// holds, joined by `, `, as the page's table of runners off RunsOn lists it.
type OffLeg = (String, String, String);

/// The check a leg of a job reports, as GitHub names it: the job's `name`,
/// `Some` of what the check decodes of it, with the leg's values in it
/// ([`leg_name`]); the job's id for a job of one leg with no `name`; and for
/// a matrix's leg with no `name`, the id with the leg's values after it, as
/// in `build (ubuntu-latest, 16)`. `None` where the check cannot work out
/// the name: one it cannot decode, or with an expression in it other than a
/// variable of the matrix, as `${{ github.ref_name }}`, whose check could be
/// named anything.
fn leg_check(job: &str, name: Option<Option<&str>>, leg: &Leg) -> Option<String> {
    match name {
        Some(name) => leg_name(name?, leg),
        None if leg.is_empty() => Some(job.to_string()),
        None => {
            let values: Vec<&str> = leg.iter().map(|(_, value)| value.text.as_str()).collect();
            Some(format!("{job} ({})", values.join(", ")))
        }
    }
}

/// How one job stands to the sixth rule: the legs it runs off RunsOn
/// ([`OffLeg`]), and why the check cannot tell of others. Each leg of its
/// matrix ([`runner_legs`]) takes what its `runs-on` gives that leg
/// ([`others_runners`], [`leg_expression_texts`]), and runs off RunsOn where
/// one outcome does ([`off_runner`]). Where the check cannot work out the
/// legs, it reads every label any leg could take ([`expression_texts`]), and
/// one off RunsOn among them is a breach, for which the page could name no
/// leg. A job that calls a workflow of this repository, one of `workflows`,
/// runs that one's jobs, which the check reads as that workflow's, and a job
/// that calls any other is a breach: a workflow the check does not find, or
/// another repository's, whose runners it cannot see.
fn job_off_runs_on(job: &str, lines: &[&str], workflows: &[&str]) -> (Vec<OffLeg>, Vec<String>) {
    let keys = entries(lines);
    let key = |name: &str| keys.iter().find(|(key, _, _)| *key == name);
    let Some((_, line, below)) = key("runs-on") else {
        let breach = match key("uses").map(|(_, line, _)| unquote(value(line))) {
            Some(called)
                if called
                    .strip_prefix("./.github/workflows/")
                    .is_some_and(|file| workflows.contains(&file)) =>
            {
                return (Vec::new(), Vec::new());
            }
            Some(called) => format!(
                "job `{job}` calls `{called}`, whose runners the check cannot see: a maintainer reviews it"
            ),
            None => format!("job `{job}` names no runner the check can read"),
        };
        return (Vec::new(), vec![breach]);
    };
    // the reader can tell whether a job has a matrix where it has no
    // `strategy`, or one in a block whose every key it can read
    let strategy = key("strategy");
    let told = strategy.is_none_or(|(_, line, below)| {
        value(line).is_empty()
            && entries(below)
                .iter()
                .all(|(_, line, _)| mapping_key(line).is_some())
    });
    let legs = told
        .then(|| runner_legs(strategy.map_or(&[][..], |(_, _, below)| below.as_slice())))
        .flatten();
    let unread = |part: String| {
        format!(
            "takes a runner from `{part}`, which the check cannot read: a maintainer reviews it"
        )
    };
    let job_text = format!("job `{job}`");
    let Some(legs) = legs else {
        let breaches = match others_runners(line, below, lines, &|expression| {
            expression_texts(expression, lines)
        }) {
            Err(part) => vec![format!("{job_text} {}", unread(part))],
            Ok(outcomes) => {
                let mut runners: Vec<String> = outcomes
                    .iter()
                    .filter_map(|outcome| off_runner(outcome))
                    .collect();
                runners.sort();
                runners.dedup();
                runners
                    .into_iter()
                    .map(|runner| {
                        format!("{job_text} can take `{runner}` off RunsOn on a leg of its matrix that the check cannot work out, and the page could name no leg for it")
                    })
                    .collect()
            }
        };
        return (Vec::new(), breaches);
    };
    // `Some(None)` is a name the reader cannot decode
    let name = key("name").map(|(_, line, below)| scalar_text(line, below));
    let mut off = Vec::new();
    let mut breaches = Vec::new();
    for leg in &legs {
        let check = leg_check(job, name.as_ref().map(Option::as_deref), leg);
        let job_as = match &check {
            Some(check) => format!("{job_text}, as `{check}`,"),
            None => job_text.clone(),
        };
        let mut found = Vec::new();
        match others_runners(line, below, lines, &|expression| {
            leg_expression_texts(expression, leg)
        }) {
            Err(part) => found.push(format!("{job_as} {}", unread(part))),
            Ok(outcomes) => {
                // a run that takes no label fails at GitHub, which reads an
                // empty `runs-on` as an unexpected value
                if outcomes.is_empty()
                    || outcomes
                        .iter()
                        .any(|outcome| outcome.iter().all(String::is_empty))
                {
                    found.push(format!("{job_as} names no runner"));
                }
                for runner in outcomes.iter().filter_map(|outcome| off_runner(outcome)) {
                    let number = NUMBERS.iter().find(|number| runner.contains(**number));
                    match (&check, number) {
                        // the page could list no runner that changes so
                        (_, Some(number)) => found.push(format!(
                            "{job_as} takes `{runner}` off RunsOn, whose `{number}` differs from run to run or from leg to leg, and the page could name no runner for it: a maintainer reviews it"
                        )),
                        (Some(check), None) => off.push((job.to_string(), check.clone(), runner)),
                        // the page could list a check of no leg's name
                        (None, None) => found.push(format!(
                            "{job_text} takes `{runner}` off RunsOn on a leg whose name the check cannot work out, and the page could name no check for it: a maintainer reviews it"
                        )),
                    }
                }
            }
        }
        for breach in found {
            if !breaches.contains(&breach) {
                breaches.push(breach);
            }
        }
    }
    off.sort();
    off.dedup();
    (off, breaches)
}

/// A workflow as the sixth rule reads it, among the `workflows` by file name:
/// each leg of its jobs that runs off RunsOn on a run that is no fork's pull
/// request ([`job_off_runs_on`]), and why the check cannot tell of others,
/// jobs the reader cannot read among them.
fn off_runs_on(text: &str, workflows: &[&str]) -> (Vec<OffLeg>, Vec<String>) {
    let (jobs, mut breaches) = jobs(text);
    let mut off = Vec::new();
    for (job, _, lines) in jobs {
        let (legs, unread) = job_off_runs_on(job, &lines, workflows);
        off.extend(legs);
        breaches.extend(unread);
    }
    (off, breaches)
}

/// A leg the page's table of runners off RunsOn lists: its workflow, its
/// job, its check and its runner ([`OffLeg`]).
type Listed = (String, String, String, String);

/// The rows of the table between the page's `off-runs-on` markers
/// ([`page_rows`]): a workflow, a job, a check and a runner, each in a code
/// span, then the issue that ends the exception ([`rows_without_issue`]). A
/// row it cannot read so fails the test, rather than sparing a leg.
fn listed_off_runs_on(page: &str) -> Vec<Listed> {
    page_rows(page, "off-runs-on")
        .into_iter()
        .map(|row| {
            let [workflow, job, check, runner, _] = row.as_slice() else {
                panic!("a row of a workflow, a job, a check, a runner and its issue, not {row:?}");
            };
            let span = |cell: &str| {
                cell.strip_prefix('`')
                    .and_then(|cell| cell.strip_suffix('`'))
                    .filter(|inner| !inner.is_empty() && !inner.contains('`'))
                    .map(str::to_string)
                    .unwrap_or_else(|| panic!("`{cell}` of {row:?} is not a code span"))
            };
            (span(workflow), span(job), span(check), span(runner))
        })
        .collect()
}

/// The rows of the page's table of runners off RunsOn whose last cell names
/// no issue, `QUA-` and its number, that ends the exception: a row that
/// spares a leg names who answers for it.
fn rows_without_issue(page: &str) -> Vec<String> {
    let names_issue = |cell: &str| {
        cell.match_indices("QUA-")
            .any(|(at, mark)| cell[at + mark.len()..].starts_with(|c: char| c.is_ascii_digit()))
    };
    page_rows(page, "off-runs-on")
        .into_iter()
        .filter(|row| !row.last().is_some_and(|until| names_issue(until)))
        .map(|row| {
            format!(
                "docs/ci.md's table of runners off RunsOn names no issue, such as `QUA-684`, in the last cell of | {} |",
                row.join(" | ")
            )
        })
        .collect()
}

/// The breaches of the sixth rule, for the workflows by file name and the
/// legs the page lists: a leg off RunsOn the page does not list, on a runner
/// GitHub hosts ([`github_hosted`]) or on one the check does not know, which
/// a maintainer reviews first; a row of the page that no leg takes, which
/// would spare the next leg to take it; and what the check cannot tell
/// ([`off_runs_on`]).
fn hosted_breaches(workflows: &[(String, String)], listed: &[Listed]) -> Vec<String> {
    let files: Vec<&str> = workflows.iter().map(|(file, _)| file.as_str()).collect();
    let mut found: Vec<Listed> = Vec::new();
    let mut breaches = Vec::new();
    for (file, text) in workflows {
        let (legs, unread) = off_runs_on(text, &files);
        breaches.extend(unread.into_iter().map(|breach| format!("{file}: {breach}")));
        found.extend(
            legs.into_iter()
                .map(|(job, check, runner)| (file.clone(), job, check, runner)),
        );
    }
    for leg @ (file, job, check, runner) in &found {
        if listed.contains(leg) {
            continue;
        }
        let breach = if runner.split(", ").any(github_hosted) {
            format!(
                "{file}: `{check}` of job `{job}` runs on `{runner}`, which GitHub hosts: give it a RunsOn runner, or list it in docs/ci.md's table of runners off RunsOn with the issue that moves it"
            )
        } else {
            format!(
                "{file}: `{check}` of job `{job}` runs on `{runner}`, which the check does not know: a maintainer reviews it before docs/ci.md's table of runners off RunsOn lists it"
            )
        };
        breaches.push(breach);
    }
    for row @ (file, job, check, runner) in listed {
        if !found.contains(row) {
            breaches.push(format!(
                "docs/ci.md lists `{check}` of job `{job}` in {file} on `{runner}`, which no leg takes: its row comes out"
            ));
        }
    }
    breaches
}

#[test]
fn no_job_takes_a_runner_github_hosts_or_one_the_check_does_not_know_but_a_forks_and_the_legs_the_page_lists()
 {
    let Some(workflows) = workflows() else {
        return;
    };
    let page = ci_page();
    let mut breaches = hosted_breaches(&workflows, &listed_off_runs_on(&page));
    breaches.extend(rows_without_issue(&page));
    assert!(breaches.is_empty(), "{}", breaches.join("\n"));
}

#[test]
fn only_a_maintainers_start_runs_a_job_on_macos() {
    let Some(workflows) = workflows() else {
        return;
    };
    let files: Vec<&str> = workflows.iter().map(|(file, _)| file.as_str()).collect();
    let mut on_macos = Vec::new();
    for (file, text) in &workflows {
        let (legs, unread) = off_runs_on(text, &files);
        assert!(unread.is_empty(), "{file}: {unread:?}");
        for (_, check, runner) in legs {
            if runner.contains("macos") {
                assert_eq!(
                    events(text),
                    Some(vec!["workflow_dispatch"]),
                    "{file}: `{check}` runs on `{runner}` on more than a maintainer's start"
                );
                on_macos.push((file.as_str(), check));
            }
        }
    }
    assert_eq!(
        on_macos,
        [
            ("macos.yml", "checks (macos-latest)".to_string()),
            ("macos.yml", "wheel (macos-latest)".to_string()),
        ]
    );
}

#[test]
fn no_dependabot_configuration_starts_updates_on_runners_github_hosts() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    if !root.join(".github").exists() {
        eprintln!("skipping: the packaged crate has no .github/");
        return;
    }
    for name in ["dependabot.yml", "dependabot.yaml"] {
        assert!(
            !root.join(".github").join(name).exists(),
            ".github/{name}: Dependabot runs each update it starts on GitHub's runners unless the repository sends them to its own, so a maintainer decides where they run before it goes in, and this test and docs/ci.md (\"GitHub's runners\") change with it"
        );
    }
}

/// A workflow whose jobs take their runners in each of the ways the
/// repository's own do: a leg beside its `os` and a job sent to RunsOn
/// behind the fork check, a folded `runs-on` that names each leg's value, a
/// pilot whose baseline leg keeps GitHub's runner, a leg's value in a label,
/// a list of RunsOn's, and a call of a workflow of the repository's.
const OFF: &str = r##"name: off

on:
  pull_request:
    branches: [main]
  workflow_dispatch:

permissions:
  contents: read

jobs:
  checks:
    name: checks (${{ matrix.os }})
    strategy:
      matrix:
        os: [ubuntu-latest, macos-latest, windows-latest]
        include:
          - os: ubuntu-latest
            runner: runs-on=${{ github.run_id }}-checks/runner=2cpu-linux-x64
    runs-on: ${{ github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name != github.repository && (matrix.os || 'ubuntu-latest') || matrix.runner || matrix.os }}
    timeout-minutes: 60
    steps:
      - run: cargo test
  package:
    runs-on: ${{ github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name != github.repository && 'ubuntu-latest' || format('runs-on={0}-package/runner=2cpu-linux-x64', github.run_id) }}
    timeout-minutes: 30
    steps:
      - run: cargo package
  postgres:
    name: postgres ${{ matrix.version }}
    strategy:
      matrix:
        version: ["16", "17"]
    runs-on: >-
      ${{ github.event_name == 'pull_request'
      && github.event.pull_request.head.repo.full_name != github.repository
      && 'ubuntu-latest'
      || format('runs-on={0}-postgres-{1}/runner=2cpu-linux-x64', github.run_id, matrix.version) }}
    timeout-minutes: 30
    steps:
      - run: cargo test
  fmt:
    name: fmt (${{ matrix.leg }})
    strategy:
      matrix:
        include:
          - leg: baseline
            os: ubuntu-latest
          - leg: pilot
            os: ubuntu-latest
            runner: runs-on=${{ github.run_id }}/runner=2cpu-linux-x64
    runs-on: ${{ matrix.runner || matrix.os }}
    timeout-minutes: 30
    steps:
      - run: cargo fmt --check
  testnet:
    strategy:
      matrix:
        include:
          - exchange: binance
    runs-on: runs-on=${{ github.run_id }}-testnet-${{ matrix.exchange }}/runner=2cpu-linux-x64/spot=false
    timeout-minutes: 30
    steps:
      - run: cargo test
  listed:
    runs-on: [runs-on, runner=2cpu-linux-x64]
    timeout-minutes: 5
    steps:
      - run: cargo check
  reusable:
    uses: ./.github/workflows/reusable.yml
"##;

/// The workflow that [`OFF`] calls, on RunsOn.
const REUSABLE: &str = r##"name: reusable

on:
  workflow_call:

permissions:
  contents: read

jobs:
  build:
    runs-on: runs-on=${{ github.run_id }}-build/runner=2cpu-linux-x64
    timeout-minutes: 30
    steps:
      - run: cargo build
"##;

#[test]
fn the_hosted_rule_finds_each_leg_off_runs_on_but_a_forks_and_fails_a_runner_it_cannot_read() {
    let files = ["off.yml", "reusable.yml"];
    let leg = |job: &str, check: &str, runner: &str| -> OffLeg {
        (job.to_string(), check.to_string(), runner.to_string())
    };
    // the repository's shapes: each leg that keeps GitHub's runner on a run
    // that is no fork's pull request, and nothing for a fork's runner
    assert_eq!(
        off_runs_on(OFF, &files),
        (
            vec![
                leg("checks", "checks (macos-latest)", "macos-latest"),
                leg("checks", "checks (windows-latest)", "windows-latest"),
                leg("fmt", "fmt (baseline)", "ubuntu-latest"),
            ],
            Vec::new()
        )
    );
    assert_eq!(off_runs_on(REUSABLE, &files), (Vec::new(), Vec::new()));
    // a rollback, of a leg and of a job, puts each back on GitHub's runner
    let leg_back = OFF.replace(
        "            runner: runs-on=${{ github.run_id }}-checks/runner=2cpu-linux-x64\n",
        "",
    );
    assert_ne!(leg_back, OFF);
    let job_back = OFF.replace(
        "    runs-on: ${{ github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name != github.repository && 'ubuntu-latest' || format('runs-on={0}-package/runner=2cpu-linux-x64', github.run_id) }}\n",
        "    runs-on: ubuntu-latest\n",
    );
    assert_ne!(job_back, OFF);
    assert!(off_runs_on(&leg_back, &files).0.contains(&leg(
        "checks",
        "checks (ubuntu-latest)",
        "ubuntu-latest"
    )));
    assert!(
        off_runs_on(&job_back, &files)
            .0
            .contains(&leg("package", "package", "ubuntu-latest"))
    );

    // one job on a schedule, which runs no fork's code
    let nightly = |strategy: &str, runs_on: &str| {
        format!(
            "name: nightly\n\non:\n  schedule:\n    - cron: \"43 4 * * *\"\n\npermissions:\n  contents: read\n\njobs:\n  nightly:\n    timeout-minutes: 30\n{strategy}    runs-on: {runs_on}\n    steps:\n      - run: cargo test\n"
        )
    };
    let one = |runs_on: &str| nightly("", runs_on);
    let two_legs = "    strategy:\n      matrix:\n        os: [ubuntu-latest, macos-latest]\n        include:\n          - os: ubuntu-latest\n            runner: runs-on=${{ github.run_id }}/runner=2cpu-linux-x64\n";
    let runner_given = |value: &str| {
        format!("    strategy:\n      matrix:\n        include:\n          - runner: {value}\n")
    };
    let or_else = |default: &str| format!("${{{{ matrix.runner || '{default}' }}}}");
    let fork = FROM_A_FORK;
    // a runner GitHub hosts, in each form a label takes, in any case, and
    // one of the organization's larger runners; a runner the check does not
    // know; and the default a leg without its own runner takes
    for (workflow, check, runner) in [
        (one("ubuntu-latest"), "nightly", "ubuntu-latest"),
        (one("Ubuntu-Latest"), "nightly", "ubuntu-latest"),
        (one("[ubuntu-latest]"), "nightly", "ubuntu-latest"),
        (one("\n      - windows-2025"), "nightly", "windows-2025"),
        (one("'ubuntu-24.04-arm'"), "nightly", "ubuntu-24.04-arm"),
        (one("${{ 'macos-15' }}"), "nightly", "macos-15"),
        (one("ubuntu-latest-l"), "nightly", "ubuntu-latest-l"),
        (one("windows-latest-l"), "nightly", "windows-latest-l"),
        // a condition other than the fork check's sends a run off RunsOn
        (
            one(
                "${{ github.event_name == 'push' && 'ubuntu-latest' || format('runs-on={0}/runner=2cpu-linux-x64', github.run_id) }}",
            ),
            "nightly",
            "ubuntu-latest",
        ),
        (
            nightly(
                two_legs,
                &format!(
                    "${{{{ {fork} && (matrix.os || 'ubuntu-latest') || matrix.runner || 'ubuntu-24.04' }}}}"
                ),
            ),
            "nightly (macos-latest)",
            "ubuntu-24.04",
        ),
        (
            nightly(two_legs, "${{ matrix.runner || matrix.os }}"),
            "nightly (macos-latest)",
            "macos-latest",
        ),
        // a bare `false` of a matrix is false to GitHub's `||`, which then
        // gives what follows; in quotes it is text, and the label
        (
            nightly(&runner_given("false"), &or_else("ubuntu-latest")),
            "nightly (false)",
            "ubuntu-latest",
        ),
        (
            nightly(
                &runner_given("'false'"),
                &or_else("runs-on/runner=2cpu-linux-x64"),
            ),
            "nightly (false)",
            "false",
        ),
        // `format(…)` writes a bare `false` as `false`, and the last
        // alternative gives it where it is false
        (
            nightly(
                &runner_given("false"),
                "${{ format('{0}runs-on/runner=2cpu-linux-x64', matrix.runner) }}",
            ),
            "nightly (false)",
            "falseruns-on/runner=2cpu-linux-x64",
        ),
        (
            nightly(
                &runner_given("false"),
                "${{ format('{0}runs-on/runner=2cpu-linux-x64', matrix.none || matrix.runner) }}",
            ),
            "nightly (false)",
            "falseruns-on/runner=2cpu-linux-x64",
        ),
        (one("self-hosted"), "nightly", "self-hosted"),
        (
            one("[self-hosted, linux, x64]"),
            "nightly",
            "self-hosted, linux, x64",
        ),
        (one("ubuntu-custom"), "nightly", "ubuntu-custom"),
    ] {
        assert_eq!(
            off_runs_on(&workflow, &files),
            (vec![leg("nightly", check, runner)], Vec::new()),
            "{workflow}"
        );
    }
    // RunsOn's labels in each form, and a fork's runner where the fork check
    // sends the others to RunsOn
    for workflow in [
        one("runs-on=${{ github.run_id }}/runner=2cpu-linux-x64"),
        one("RUNS-ON/runner=2cpu-linux-x64"),
        one("[runs-on, runner=2cpu-linux-x64]"),
        one(&format!(
            "${{{{ {fork} && 'ubuntu-latest' || format('runs-on={{0}}/runner=2cpu-linux-x64', github.run_id) }}}}"
        )),
        nightly(
            two_legs,
            &format!(
                "${{{{ {fork} && (matrix.os || 'ubuntu-latest') || matrix.runner || 'runs-on/runner=2cpu-linux-x64' }}}}"
            ),
        ),
        // a bare `false` or `0`, in an entry or in a variable's list, leaves
        // it to RunsOn's label after it
        nightly(
            &runner_given("false"),
            &or_else("runs-on/runner=2cpu-linux-x64"),
        ),
        nightly(
            &runner_given("0"),
            &or_else("runs-on/runner=2cpu-linux-x64"),
        ),
        nightly(
            "    strategy:\n      matrix:\n        runner: [false]\n",
            &or_else("runs-on/runner=2cpu-linux-x64"),
        ),
    ] {
        assert_eq!(
            off_runs_on(&workflow, &files),
            (Vec::new(), Vec::new()),
            "{workflow}"
        );
    }
    // what the check cannot read, a leg it cannot tell, a leg with no
    // runner, and a call of a workflow it cannot see
    let unread = |part: &str| {
        format!(
            "job `nightly`, as `nightly`, takes a runner from `{part}`, which the check cannot read: a maintainer reviews it"
        )
    };
    let two_variables =
        "    strategy:\n      matrix:\n        os: [ubuntu-latest]\n        version: [\"16\"]\n";
    let unnamed = "    name: nightly ${{ github.ref_name }}\n".to_string();
    let across = |flag: &str| {
        format!(
            "    strategy:\n      matrix:\n        flag: [true]\n        include:\n          - flag: {flag}\n            runner: runs-on/runner=2cpu-linux-x64\n"
        )
    };
    let called = |uses: &str| {
        nightly("", "x").replace(
            "    runs-on: x\n    steps:\n      - run: cargo test\n",
            &format!("    uses: {uses}\n"),
        )
    };
    for (workflow, breach) in [
        (one("${{ vars.RUNNER }}"), unread("vars.RUNNER")),
        (one("${{ inputs.runner }}"), unread("inputs.runner")),
        (one("\n      group: larger"), unread("runs-on:")),
        (
            nightly(two_variables, "${{ matrix.os }}"),
            "job `nightly` can take `ubuntu-latest` off RunsOn on a leg of its matrix that the check cannot work out, and the page could name no leg for it".to_string(),
        ),
        // GitHub does not say whether `'true'` fits the leg of a bare `true`
        (
            nightly(&across("'true'"), &or_else("ubuntu-latest")),
            "job `nightly` can take `ubuntu-latest` off RunsOn on a leg of its matrix that the check cannot work out, and the page could name no leg for it".to_string(),
        ),
        (
            nightly(
                "    strategy:\n      matrix:\n        os: [macos-latest]\n",
                "${{ matrix.runner }}",
            ),
            "job `nightly`, as `nightly (macos-latest)`, names no runner".to_string(),
        ),
        (
            called("octo/ci/.github/workflows/build.yml@v1"),
            "job `nightly` calls `octo/ci/.github/workflows/build.yml@v1`, whose runners the check cannot see: a maintainer reviews it".to_string(),
        ),
        (
            called("./.github/workflows/gone.yml"),
            "job `nightly` calls `./.github/workflows/gone.yml`, whose runners the check cannot see: a maintainer reviews it".to_string(),
        ),
        // a leg off RunsOn under a name the check cannot work out, which the
        // page could not list as GitHub reports it
        (
            nightly(&unnamed, "ubuntu-latest"),
            "job `nightly` takes `ubuntu-latest` off RunsOn on a leg whose name the check cannot work out, and the page could name no check for it: a maintainer reviews it".to_string(),
        ),
    ] {
        assert_eq!(
            off_runs_on(&workflow, &files),
            (Vec::new(), vec![breach]),
            "{workflow}"
        );
    }
    // a number that differs from run to run, or from leg to leg, gives no
    // runner the page could list, and `strategy.job-index` is `0`, which
    // counts as false, on the first leg
    assert_eq!(
        off_runs_on(
            &one("${{ strategy.job-index || 'ubuntu-latest' }}"),
            &files
        ),
        (
            vec![leg("nightly", "nightly", "ubuntu-latest")],
            vec!["job `nightly`, as `nightly`, takes `strategy.job-index` off RunsOn, whose `strategy.job-index` differs from run to run or from leg to leg, and the page could name no runner for it: a maintainer reviews it".to_string()]
        )
    );
    assert_eq!(
        off_runs_on(
            &one("${{ format('{0}-runner', github.run_id) }}"),
            &files
        ),
        (
            Vec::new(),
            vec!["job `nightly`, as `nightly`, takes `github.run_id-runner` off RunsOn, whose `github.run_id` differs from run to run or from leg to leg, and the page could name no runner for it: a maintainer reviews it".to_string()]
        )
    );
    // a run that takes no label names no runner, though another takes RunsOn's
    assert_eq!(
        off_runs_on(
            &one("${{ github.ref == 'refs/heads/main' && 'runs-on/runner=2cpu-linux-x64' || '' }}"),
            &files
        ),
        (
            Vec::new(),
            vec!["job `nightly`, as `nightly`, names no runner".to_string()]
        )
    );
    // a leg on RunsOn needs no name the check can work out
    assert_eq!(
        off_runs_on(&nightly(&unnamed, "runs-on/runner=2cpu-linux-x64"), &files),
        (Vec::new(), Vec::new())
    );
    // an entry bare as the value it fits gives that leg its runner
    assert_eq!(
        off_runs_on(&nightly(&across("true"), &or_else("ubuntu-latest")), &files),
        (Vec::new(), Vec::new())
    );
    // a matrix the check cannot work out passes where each label is RunsOn's
    assert_eq!(
        off_runs_on(
            &nightly(
                two_variables,
                "runs-on=${{ github.run_id }}-${{ matrix.version }}/runner=2cpu-linux-x64"
            ),
            &files
        ),
        (Vec::new(), Vec::new())
    );
    assert_eq!(
        off_runs_on(&called("./.github/workflows/reusable.yml"), &files),
        (Vec::new(), Vec::new())
    );
}

#[test]
fn a_leg_off_runs_on_passes_only_with_its_row_and_a_row_no_leg_takes_is_a_breach() {
    let workflows = [
        ("off.yml".to_string(), OFF.to_string()),
        ("reusable.yml".to_string(), REUSABLE.to_string()),
    ];
    let row = |job: &str, check: &str, runner: &str| -> Listed {
        (
            "off.yml".to_string(),
            job.to_string(),
            check.to_string(),
            runner.to_string(),
        )
    };
    let listed = vec![
        row("checks", "checks (macos-latest)", "macos-latest"),
        row("checks", "checks (windows-latest)", "windows-latest"),
        row("fmt", "fmt (baseline)", "ubuntu-latest"),
    ];
    assert_eq!(hosted_breaches(&workflows, &listed), Vec::<String>::new());
    // a leg the page does not list, on GitHub's runner or on one the check
    // does not know, and a row that no leg takes, as after a move to RunsOn
    let hosted = "off.yml: `fmt (baseline)` of job `fmt` runs on `ubuntu-latest`, which GitHub hosts: give it a RunsOn runner, or list it in docs/ci.md's table of runners off RunsOn with the issue that moves it";
    assert_eq!(hosted_breaches(&workflows, &listed[..2]), [hosted]);
    let unknown = OFF.replace(
        "            os: ubuntu-latest\n          - leg: pilot",
        "            os: self-hosted\n          - leg: pilot",
    );
    assert_ne!(unknown, OFF);
    assert_eq!(
        hosted_breaches(
            &[("off.yml".to_string(), unknown), workflows[1].clone()],
            &listed[..2]
        ),
        [
            "off.yml: `fmt (baseline)` of job `fmt` runs on `self-hosted`, which the check does not know: a maintainer reviews it before docs/ci.md's table of runners off RunsOn lists it"
        ]
    );
    let moved = OFF.replace(
        "          - leg: baseline\n            os: ubuntu-latest\n",
        "",
    );
    assert_ne!(moved, OFF);
    assert_eq!(
        hosted_breaches(
            &[("off.yml".to_string(), moved), workflows[1].clone()],
            &listed
        ),
        [
            "docs/ci.md lists `fmt (baseline)` of job `fmt` in off.yml on `ubuntu-latest`, which no leg takes: its row comes out"
        ]
    );
    // a job of a called workflow is listed under that workflow, with its own
    // check, and its row stands for every call of it
    let called_back = [
        workflows[0].clone(),
        (
            "reusable.yml".to_string(),
            REUSABLE.replace(
                "    runs-on: runs-on=${{ github.run_id }}-build/runner=2cpu-linux-x64\n",
                "    runs-on: ubuntu-latest\n",
            ),
        ),
    ];
    assert_ne!(called_back[1].1, REUSABLE);
    assert_eq!(
        hosted_breaches(&called_back, &listed),
        [
            "reusable.yml: `build` of job `build` runs on `ubuntu-latest`, which GitHub hosts: give it a RunsOn runner, or list it in docs/ci.md's table of runners off RunsOn with the issue that moves it"
        ]
    );
    let mut with_callee = listed.clone();
    with_callee.push((
        "reusable.yml".to_string(),
        "build".to_string(),
        "build".to_string(),
        "ubuntu-latest".to_string(),
    ));
    assert_eq!(
        hosted_breaches(&called_back, &with_callee),
        Vec::<String>::new()
    );
    // a row whose runner is not the leg's spares nothing
    let mut wrong = listed.clone();
    wrong[0].3 = "macos-15".to_string();
    assert_eq!(
        hosted_breaches(&workflows, &wrong),
        [
            "off.yml: `checks (macos-latest)` of job `checks` runs on `macos-latest`, which GitHub hosts: give it a RunsOn runner, or list it in docs/ci.md's table of runners off RunsOn with the issue that moves it",
            "docs/ci.md lists `checks (macos-latest)` of job `checks` in off.yml on `macos-15`, which no leg takes: its row comes out",
        ]
    );
}

#[test]
fn a_row_of_the_table_of_runners_off_runs_on_names_the_issue_that_ends_its_exception() {
    let page = |until: &str| {
        format!(
            "<!-- begin: off-runs-on -->\n| Workflow | Job | Check | Runner | Until |\n| --- | --- | --- | --- | --- |\n| `off.yml` | `fmt` | `fmt (baseline)` | `ubuntu-latest` | {until} |\n<!-- end: off-runs-on -->\n"
        )
    };
    for until in [
        "QUA-685",
        "QUA-703: RunsOn has no macOS runner",
        "the outage of RunsOn's queue, QUA-9",
    ] {
        assert_eq!(
            rows_without_issue(&page(until)),
            Vec::<String>::new(),
            "{until}"
        );
    }
    for until in ["", "the outage", "QUA-", "qua-685", "PR #123"] {
        assert_eq!(
            rows_without_issue(&page(until)),
            [format!(
                "docs/ci.md's table of runners off RunsOn names no issue, such as `QUA-684`, in the last cell of | `off.yml` | `fmt` | `fmt (baseline)` | `ubuntu-latest` | {until} |"
            )],
            "{until}"
        );
    }
}
