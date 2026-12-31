//! Holds `docs/nav.toml`, the documentation's order and grouping, to the
//! pages it names: every Markdown page under `docs/` is listed or excluded
//! with a reason, every file and `README.md` heading it names is there, and
//! none is named twice. The file's own comment states its format, which the
//! docs site reads. The links of `README.md` to the site's pages of `main` are
//! held to the pages it lists.

use serde::Deserialize;
use std::collections::BTreeSet;
use std::path::Path;

const MANIFEST: &str = "docs/nav.toml";
const FORMAT: u32 = 1;
const AUDIENCES: [&str; 3] = ["users", "operators", "contributors"];
/// Where the docs site has the pages of `main`.
const NEXT: &str = "https://docs.quantforge.rs/next/";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: u32,
    sections: Vec<Section>,
    exclude: Vec<Excluded>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Section {
    title: String,
    pages: Vec<Page>,
}

/// One page of a section, named by its file or by its `README.md` heading.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    file: Option<String>,
    heading: Option<String>,
    audience: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Excluded {
    file: String,
    reason: String,
}

/// What a manifest may name. The files are listed rather than looked up, so
/// that a path matches one spelling only, on every file system.
#[derive(Debug)]
struct Sources {
    /// Every file in the repository's root and under `docs/`, by its path from
    /// the root, with `/` on every platform.
    files: BTreeSet<String>,
    /// The headings of `README.md`, in order.
    headings: Vec<String>,
}

impl Sources {
    fn read(root: &Path) -> Self {
        let mut files = BTreeSet::new();
        list_files(root, "", false, &mut files);
        list_files(&root.join("docs"), "docs/", true, &mut files);
        let readme = std::fs::read_to_string(root.join("README.md")).expect("read README.md");
        Self {
            files,
            headings: headings(&readme),
        }
    }

    /// The Markdown pages under `docs/`, which a manifest has to account for.
    fn pages(&self) -> impl Iterator<Item = &str> {
        self.files
            .iter()
            .map(String::as_str)
            .filter(|file| is_page(file))
    }
}

fn is_page(file: &str) -> bool {
    file.starts_with("docs/") && file.ends_with(".md")
}

fn list_files(dir: &Path, prefix: &str, nested: bool, files: &mut BTreeSet<String>) {
    for entry in std::fs::read_dir(dir).expect("read directory") {
        let entry = entry.expect("directory entry");
        let name = entry.file_name().into_string().expect("utf-8 file name");
        let path = format!("{prefix}{name}");
        if !entry.file_type().expect("file type").is_dir() {
            files.insert(path);
        } else if nested {
            list_files(&entry.path(), &format!("{path}/"), nested, files);
        }
    }
}

/// The text of every `#` heading of a Markdown page: all that its line has
/// after the `#`s, any that close it too. What is a heading goes by
/// CommonMark: a `#` line in a fenced block is a comment of its code, and one
/// indented by four spaces is code itself.
fn headings(page: &str) -> Vec<String> {
    // the only blanks CommonMark knows here: no other space ends a fence
    const BLANKS: [char; 2] = [' ', '\t'];
    let mut found = Vec::new();
    // the open fence's character, and how many of it a line needs to close it
    let mut fence = None;
    for line in page.lines() {
        let text = line.trim_start_matches(' ');
        let Some(mark) = text.chars().next().filter(|mark| "`~#".contains(*mark)) else {
            continue;
        };
        if line.len() - text.len() > 3 {
            continue;
        }
        let rest = text.trim_start_matches(mark);
        let run = text.len() - rest.len();
        match fence {
            Some((opened, least)) => {
                if mark == opened && run >= least && rest.trim_matches(BLANKS).is_empty() {
                    fence = None;
                }
            }
            None if mark == '#' => {
                if run <= 6 && rest.starts_with(BLANKS) {
                    found.push(rest.trim_matches(BLANKS).to_string());
                }
            }
            // backticks with another after them are code within a line
            None => {
                if run >= 3 && !(mark == '`' && rest.contains('`')) {
                    fence = Some((mark, run));
                }
            }
        }
    }
    found
}

/// The address the docs site gives a listed file, after the version's: its path
/// without `docs/`, its ending and a last `README`, in lower case.
fn route(file: &str) -> String {
    let path = file.strip_prefix("docs/").unwrap_or(file);
    let path = path.rsplit_once('.').map_or(path, |(path, _)| path);
    path.strip_suffix("/README").unwrap_or(path).to_lowercase()
}

/// Every page of `main` on the docs site that `text` links to, without the
/// heading a link names.
fn linked_routes(text: &str) -> BTreeSet<&str> {
    text.split(NEXT)
        .skip(1)
        .filter_map(|rest| rest.split([')', '#', '>', '"', ' ', '\n']).next())
        .collect()
}

/// The pages `text` links to that `nav`, a manifest's text, lists no file for.
/// The page of a `README.md` heading counts as none: a link within the file
/// does for it.
fn dead_links<'a>(text: &'a str, nav: &str) -> Vec<&'a str> {
    let manifest: Manifest = toml::from_str(nav).expect("a manifest");
    let routes: BTreeSet<String> = manifest
        .sections
        .iter()
        .flat_map(|section| &section.pages)
        .filter_map(|page| page.file.as_deref())
        .map(route)
        .collect();
    linked_routes(text)
        .into_iter()
        .filter(|linked| !routes.contains(*linked))
        .collect()
}

/// Everything `nav`, a manifest's text, has wrong, each in a line that says
/// what to do about it.
fn problems(nav: &str, sources: &Sources) -> Vec<String> {
    let manifest: Manifest = match toml::from_str(nav) {
        Ok(manifest) => manifest,
        Err(err) => return vec![format!("does not parse: {err}")],
    };
    let mut problems = Vec::new();
    if manifest.format != FORMAT {
        problems.push(format!(
            "is format {}, and this test reads format {FORMAT}",
            manifest.format
        ));
    }

    let mut titles = BTreeSet::new();
    let mut files = BTreeSet::new();
    let mut listed_headings = BTreeSet::new();
    for section in &manifest.sections {
        let title = section.title.as_str();
        if title.trim().is_empty() {
            problems.push("has a section without a title".to_string());
        } else if !titles.insert(title) {
            problems.push(format!("has two sections titled \"{title}\""));
        }
        if section.pages.is_empty() {
            problems.push(format!("section \"{title}\" lists no page"));
        }
        for page in &section.pages {
            let name = match (page.file.as_deref(), page.heading.as_deref()) {
                (Some(file), None) => {
                    if file == "README.md" {
                        problems.push("lists README.md whole: list its headings".to_string());
                    } else if !sources.files.contains(file) {
                        problems.push(format!(
                            "lists {file}, which is no file under docs/ or in the root"
                        ));
                    }
                    if !files.insert(file) {
                        problems.push(format!("lists {file} twice"));
                    }
                    file.to_string()
                }
                (None, Some(heading)) => {
                    match sources.headings.iter().filter(|h| *h == heading).count() {
                        0 => problems.push(format!(
                            "lists the heading \"{heading}\", which README.md does not have"
                        )),
                        1 => {}
                        _ => problems.push(format!(
                            "lists the heading \"{heading}\", which README.md has more than once"
                        )),
                    }
                    if !listed_headings.insert(heading) {
                        problems.push(format!("lists the heading \"{heading}\" twice"));
                    }
                    format!("the heading \"{heading}\"")
                }
                _ => {
                    problems.push(format!(
                        "has a page in section \"{title}\" that names not one of `file` and `heading`"
                    ));
                    continue;
                }
            };
            if !AUDIENCES.contains(&page.audience.as_str()) {
                problems.push(format!(
                    "says {name} is for \"{}\": it is one of {}",
                    page.audience,
                    AUDIENCES.join(", ")
                ));
            }
        }
    }

    let mut excluded = BTreeSet::new();
    for Excluded { file, reason } in &manifest.exclude {
        let file = file.as_str();
        if !is_page(file) || !sources.files.contains(file) {
            problems.push(format!(
                "excludes {file}, which is no Markdown page under docs/"
            ));
        }
        if reason.trim().is_empty() {
            problems.push(format!("excludes {file} without a reason"));
        }
        if !excluded.insert(file) {
            problems.push(format!("excludes {file} twice"));
        }
        if files.contains(file) {
            problems.push(format!("lists {file} and excludes it too"));
        }
    }

    for page in sources.pages() {
        if !files.contains(page) && !excluded.contains(page) {
            problems.push(format!(
                "leaves out {page}: list it in a section, or under `exclude` with a reason"
            ));
        }
    }
    problems
}

#[test]
fn the_manifest_accounts_for_every_page_under_docs_and_names_nothing_that_is_not_there() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let sources = Sources::read(root);
    assert!(
        sources.pages().any(|page| page.matches('/').count() > 1),
        "expected pages under docs/ and its directories: {sources:?}"
    );
    let nav = std::fs::read_to_string(root.join(MANIFEST)).expect("read docs/nav.toml");
    let problems = problems(&nav, &sources);
    assert!(
        problems.is_empty(),
        "{MANIFEST}\n  {}",
        problems.join("\n  ")
    );
}

#[test]
fn the_readme_links_to_no_page_of_main_that_the_docs_site_does_not_have() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let readme = std::fs::read_to_string(root.join("README.md")).expect("read README.md");
    let nav = std::fs::read_to_string(root.join(MANIFEST)).expect("read docs/nav.toml");
    assert!(
        linked_routes(&readme).contains("configuration"),
        "expected README.md to link to pages under {NEXT}"
    );
    assert_eq!(
        dead_links(&readme, &nav),
        Vec::<&str>::new(),
        "README.md links to these pages under {NEXT}, and {MANIFEST} lists no file for them"
    );
}

#[test]
fn a_link_to_a_page_the_manifest_lists_no_file_for_is_named() {
    let page = "[a](https://docs.quantforge.rs/next/a), <https://docs.quantforge.rs/next/changelog>\n\
                [a](https://docs.quantforge.rs/next/a#part), [next](https://docs.quantforge.rs/next)\n\
                [b](https://docs.quantforge.rs/next/adr/b), [B](https://docs.quantforge.rs/next/A#part)\n\
                [start](https://docs.quantforge.rs/next/guide/start)\n";
    // `docs/adr/b.md` is excluded, and an address is in lower case
    assert_eq!(dead_links(page, SOUND), ["A", "adr/b", "guide/start"]);
}

#[test]
fn a_files_address_is_its_path_in_lower_case_without_docs_readme_or_an_ending() {
    let routes = [
        ("CHANGELOG.md", "changelog"),
        ("docs/cli.json", "cli"),
        ("docs/adr/README.md", "adr"),
        (
            "docs/security/remote-execution.md",
            "security/remote-execution",
        ),
    ];
    for (file, address) in routes {
        assert_eq!(route(file), address, "{file}");
    }
}

/// The repository of the cases below: two pages, one of them in a directory,
/// a schema that is no page, and a README with a heading it repeats.
fn sources() -> Sources {
    Sources {
        files: [
            "CHANGELOG.md",
            "README.md",
            "docs/a.md",
            "docs/adr/b.md",
            "docs/schema.json",
        ]
        .map(String::from)
        .into(),
        headings: ["Title", "🚀 Start", "Again", "Again"]
            .map(String::from)
            .into(),
    }
}

/// A manifest of `sources()` with nothing wrong.
const SOUND: &str = r#"
format = 1

[[sections]]
title = "One"
pages = [
  { heading = "🚀 Start", audience = "users" },
  { file = "docs/a.md", audience = "operators" },
  { file = "CHANGELOG.md", audience = "contributors" },
]

[[exclude]]
file = "docs/adr/b.md"
reason = "a plan"
"#;

/// The problems of `SOUND` with one passage of it replaced.
fn problems_with(passage: &str, replacement: &str) -> Vec<String> {
    assert_eq!(SOUND.matches(passage).count(), 1, "{passage}");
    problems(&SOUND.replace(passage, replacement), &sources())
}

#[test]
fn a_manifest_that_lists_or_excludes_every_page_once_has_no_problem() {
    assert_eq!(problems(SOUND, &sources()), Vec::<String>::new());
}

#[test]
fn a_page_that_is_neither_listed_nor_excluded_is_named() {
    assert_eq!(
        problems_with(r#"  { file = "docs/a.md", audience = "operators" },"#, ""),
        ["leaves out docs/a.md: list it in a section, or under `exclude` with a reason"]
    );
    let mut sources = sources();
    sources.files.insert("docs/adr/new.md".to_string());
    assert_eq!(
        problems(SOUND, &sources),
        ["leaves out docs/adr/new.md: list it in a section, or under `exclude` with a reason"]
    );
}

#[test]
fn a_listed_file_or_heading_that_does_not_exist_is_named() {
    assert_eq!(
        problems_with("CHANGELOG.md", "HISTORY.md"),
        ["lists HISTORY.md, which is no file under docs/ or in the root"]
    );
    // the same file by another spelling, which only some file systems find
    assert_eq!(
        problems_with("CHANGELOG.md", "./changelog.md"),
        ["lists ./changelog.md, which is no file under docs/ or in the root"]
    );
    assert_eq!(
        problems_with("🚀 Start", "Start"),
        [r#"lists the heading "Start", which README.md does not have"#]
    );
}

#[test]
fn a_page_listed_twice_is_named_in_one_section_or_across_two() {
    assert_eq!(
        problems_with("CHANGELOG.md", "docs/a.md"),
        ["lists docs/a.md twice"]
    );
    let second = r#"
[[sections]]
title = "Two"
pages = [
  { file = "docs/a.md", audience = "users" },
  { heading = "🚀 Start", audience = "users" },
]

[[exclude]]"#;
    assert_eq!(
        problems_with("\n[[exclude]]", second),
        [
            "lists docs/a.md twice",
            r#"lists the heading "🚀 Start" twice"#
        ]
    );
}

#[test]
fn an_exclusion_needs_a_reason_and_a_page_that_is_there_and_not_listed() {
    assert_eq!(
        problems_with("a plan", " "),
        ["excludes docs/adr/b.md without a reason"]
    );
    assert_eq!(
        problems_with("docs/adr/b.md", "docs/a.md"),
        [
            "lists docs/a.md and excludes it too",
            "leaves out docs/adr/b.md: list it in a section, or under `exclude` with a reason"
        ]
    );
    let another = |file: &str| {
        let more = format!("[[exclude]]\nfile = \"{file}\"\nreason = \"old\"\n\n[[exclude]]");
        problems_with("[[exclude]]", &more)
    };
    assert_eq!(
        another("docs/gone.md"),
        ["excludes docs/gone.md, which is no Markdown page under docs/"]
    );
    assert_eq!(
        another("docs/schema.json"),
        ["excludes docs/schema.json, which is no Markdown page under docs/"]
    );
    assert_eq!(another("docs/adr/b.md"), ["excludes docs/adr/b.md twice"]);
}

#[test]
fn a_heading_the_readme_repeats_and_the_readme_whole_are_refused() {
    assert_eq!(
        problems_with("🚀 Start", "Again"),
        [r#"lists the heading "Again", which README.md has more than once"#]
    );
    assert_eq!(
        problems_with("CHANGELOG.md", "README.md"),
        ["lists README.md whole: list its headings"]
    );
}

#[test]
fn a_section_needs_a_title_of_its_own_and_a_page() {
    let empty = |title: &str| {
        let section = format!("[[sections]]\ntitle = \"{title}\"\npages = []\n\n[[exclude]]");
        problems_with("[[exclude]]", &section)
    };
    assert_eq!(empty("Two"), [r#"section "Two" lists no page"#]);
    assert_eq!(
        empty("One"),
        [
            r#"has two sections titled "One""#,
            r#"section "One" lists no page"#
        ]
    );
    assert_eq!(
        empty(""),
        [
            "has a section without a title",
            r#"section "" lists no page"#
        ]
    );
}

#[test]
fn a_manifest_outside_its_format_is_refused() {
    assert_eq!(
        problems_with("format = 1", "format = 2"),
        ["is format 2, and this test reads format 1"]
    );
    assert_eq!(
        problems_with(r#""users""#, r#""everyone""#),
        [
            r#"says the heading "🚀 Start" is for "everyone": it is one of users, operators, contributors"#
        ]
    );
    let neither_or_both = [
        problems_with(r#"file = "CHANGELOG.md", "#, ""),
        problems_with(
            r#"file = "CHANGELOG.md", "#,
            r#"file = "CHANGELOG.md", heading = "Title", "#,
        ),
    ];
    for found in neither_or_both {
        assert_eq!(
            found,
            [r#"has a page in section "One" that names not one of `file` and `heading`"#]
        );
    }
    for (passage, replacement) in [
        // a page that says nobody it is for, and a key the format does not have
        (r#", audience = "operators""#, ""),
        (r#"title = "One""#, "title = \"One\"\nicon = \"book\""),
        ("format = 1", ""),
    ] {
        let found = problems_with(passage, replacement);
        assert!(
            matches!(found.as_slice(), [one] if one.starts_with("does not parse: ")),
            "{found:?}"
        );
    }
}

#[test]
fn a_heading_is_read_outside_of_code_alone() {
    let page = "# One\n\n## 🛰️ Two words \n\n```bash\n# a comment\n~~~\n## another\n```\n\n\
                ~~~text\n# more\n```\n~~~\n\n#[attribute]\n#hashtag\n### Three\n";
    assert_eq!(headings(page), ["One", "🛰️ Two words", "Three"]);
}

#[test]
fn a_fence_ends_at_a_bare_line_of_its_own_character_at_least_as_long() {
    for page in [
        "````markdown\n```\n# Example\n````\n# Actual\n",
        "```text\n# Example\n```rust\n# Example\n`````\n# Actual\n",
        "~~~\n# Example\n```\n# Example\n    ~~~\n# Example\n   ~~~ \n# Actual\n",
        "```\n# Example\n```\u{a0}\n# Example\n``` \t\n# Actual\n",
        "```code``` in a line\n# Actual\n",
    ] {
        assert_eq!(headings(page), ["Actual"], "{page}");
    }
}

#[test]
fn a_heading_is_indented_by_three_spaces_at_most() {
    assert_eq!(
        headings(" # One\n   ##\tThree\n    # Four\n\t# A tab\n"),
        ["One", "Three"]
    );
}
