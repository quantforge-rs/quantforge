//! A Python strategy as `--strategy`, `--entry` and `--params` name it,
//! for `backtest` and for `trade run` alike, made into a bundle by the
//! bundle spec: a directory with a `quantforge.toml` of its own as it is,
//! or a `.py` file or a directory without one, beside the manifest written
//! for it, in the one form every client writes one. Everything is read and
//! checked before any server is asked or any worker started, and the
//! manifest takes its Python version from the runtime that runs it once
//! that is known: a server's, or the one of the worker a run on this
//! machine starts. The interpreter of such a worker is `--python`'s, which
//! is held to its place here too.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::ArgMatches;
use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::parser::ValueSource;
use quantforge::ENGINE_VERSION;
use quantforge::protocol::bundle::{Bundle, BundleLimits, Entry, MANIFEST_FILE, written_manifest};

/// Help section for the flags that name a Python strategy and the
/// interpreter that runs it on this machine.
pub(crate) const STRATEGY_HEADING: &str = "Python strategy";

/// Refuses, before anything is opened, a run of a Python strategy on this
/// machine that names no interpreter, or one that is no file. `otherwise`
/// is what the command offers in an interpreter's place, if anything, as
/// `, or run the strategy on a server with --remote`.
pub(crate) fn check_python(python: Option<&Path>, otherwise: &str) -> Result<()> {
    match python {
        None => bail!(
            "a Python strategy runs here in a Python interpreter with quantforge-py of this \
             release installed beside it, such as a virtualenv's bin/python: name it with \
             --python or QF_PYTHON{otherwise}"
        ),
        Some(python) if !python.is_file() => bail!(
            "the Python interpreter for the strategy, {}, is not a file: set --python or \
             QF_PYTHON to the interpreter of an environment that holds quantforge-py of this \
             release, such as a virtualenv's bin/python",
            python.display()
        ),
        Some(_) => Ok(()),
    }
}

/// What a command says of an interpreter that did not start as a worker
/// of this build, above the worker's own last words.
pub(crate) fn not_a_worker(named: &str) -> String {
    format!(
        "the Python interpreter {named} did not start as a worker of this build: install the \
         quantforge-py of this release, {ENGINE_VERSION}, in its environment, or name the \
         interpreter of an environment that holds it with --python or QF_PYTHON"
    )
}

/// The refusal of `--python` given to `command`, a subcommand of `root`
/// by the path `path`, without the `--strategy` it runs, worded as clap
/// words a missing argument: the built-in strategy would run in the
/// strategy's place unasked. Only the flag is held to this: `QF_PYTHON`,
/// exported for the runs that read it, is left unread by the others.
/// `matches` are `command`'s own.
pub(crate) fn python_without_strategy(
    root: &mut clap::Command,
    path: &[&str],
    matches: &ArgMatches,
) -> Option<clap::Error> {
    if matches.value_source("python") != Some(ValueSource::CommandLine)
        || matches.contains_id("strategy")
    {
        return None;
    }
    root.build();
    let mut command = root;
    for name in path {
        command = command.find_subcommand_mut(name)?;
    }
    let usage = command.render_usage();
    let strategy = command
        .get_arguments()
        .find(|arg| arg.get_id() == "strategy")
        .map(ToString::to_string)?;
    let mut error = clap::Error::new(ErrorKind::MissingRequiredArgument).with_cmd(command);
    error.insert(
        ContextKind::InvalidArg,
        ContextValue::Strings(vec![strategy]),
    );
    error.insert(ContextKind::Usage, ContextValue::StyledStr(usage));
    Some(error)
}

/// The Python version a written manifest is checked with before the
/// server's is known: any does, since only admission reads it.
const PROVISIONAL_PYTHON: &str = "3.11";

/// A strategy read from disk, ready to be bundled for a runtime.
#[derive(Debug)]
pub(crate) enum Draft {
    /// One Python file, at the bundle's root under its own name, beside the
    /// manifest written for it.
    File {
        name: String,
        bytes: Vec<u8>,
        written: Written,
    },
    /// A directory, collected as the bundle spec says, beside the manifest
    /// written for it, or with its own when `written` is `None`.
    Dir {
        root: PathBuf,
        written: Option<Written>,
    },
}

/// Where a strategy is read from, before its manifest is settled.
enum Source {
    File { name: String, bytes: Vec<u8> },
    Dir(PathBuf),
}

#[derive(Debug)]
pub(crate) struct Written {
    entry: Entry,
    params: toml::Table,
}

impl Draft {
    /// Reads `--strategy`, with `--entry` and `--params`, and checks the
    /// bundle they make against the spec.
    pub(crate) fn read(path: &Path, entry: Option<&str>, params: Option<&str>) -> Result<Self> {
        let shown = path.display();
        let metadata =
            fs::metadata(path).with_context(|| format!("cannot read --strategy {shown}"))?;
        let (source, own_manifest) = if metadata.is_dir() {
            let own = fs::symlink_metadata(path.join(MANIFEST_FILE)).is_ok();
            (Source::Dir(path.to_path_buf()), own)
        } else {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .with_context(|| format!("--strategy {shown} has no file name a bundle can hold"))?
                .to_string();
            let bytes =
                fs::read(path).with_context(|| format!("cannot read --strategy {shown}"))?;
            (Source::File { name, bytes }, false)
        };
        let written = if own_manifest {
            if entry.is_some() || params.is_some() {
                bail!(
                    "{} names the strategy's entry and params; leave out --entry and --params, \
                     or remove the file to have it written from them",
                    path.join(MANIFEST_FILE).display()
                );
            }
            None
        } else {
            let example = match &source {
                Source::File { name, .. } => format!("{name}:MyStrategy"),
                Source::Dir(_) => "strategy.py:MyStrategy".to_string(),
            };
            let Some(entry) = entry else {
                bail!(
                    "--entry must name the strategy, as in --entry {example}: {shown} holds no \
                     {MANIFEST_FILE} that names it"
                );
            };
            let entry: Entry = entry
                .parse()
                .map_err(|error| anyhow::anyhow!("--entry: {error}"))?;
            let params = params.map(parse_params).transpose()?.unwrap_or_default();
            Some(Written { entry, params })
        };
        let draft = match (source, written) {
            (Source::File { name, bytes }, Some(written)) => Self::File {
                name,
                bytes,
                written,
            },
            (Source::Dir(root), written) => Self::Dir { root, written },
            (Source::File { .. }, None) => bail!("--strategy {shown} has no manifest to write"),
        };
        draft.bundle(PROVISIONAL_PYTHON)?;
        Ok(draft)
    }

    /// The strategy's entry, as `sma_cross.py:SmaCross`: the one the flags
    /// gave, or the one a directory's own manifest names. It is the name a
    /// run of the strategy is recorded under, known before any runtime is.
    pub(crate) fn entry(&self) -> Result<String> {
        match self {
            Self::File { written, .. }
            | Self::Dir {
                written: Some(written),
                ..
            } => Ok(written.entry.to_string()),
            Self::Dir { written: None, .. } => Ok(self
                .bundle(PROVISIONAL_PYTHON)?
                .manifest()
                .entry()
                .to_string()),
        }
    }

    /// The bundle, a written manifest naming `python`, which must be the
    /// Python of the runtime that runs it.
    pub(crate) fn bundle(&self, python: &str) -> Result<Bundle> {
        let limits = BundleLimits::default();
        let bundle = match self {
            Self::File {
                name,
                bytes,
                written,
            } => Bundle::from_files(
                [
                    (name.clone(), bytes.clone()),
                    (
                        MANIFEST_FILE.to_string(),
                        manifest(written, python).into_bytes(),
                    ),
                ],
                &limits,
            ),
            Self::Dir {
                root,
                written: Some(written),
            } => Bundle::from_dir_with(root, [(MANIFEST_FILE, manifest(written, python))], &limits),
            Self::Dir {
                root,
                written: None,
            } => Bundle::from_dir(root, &limits),
        };
        Ok(bundle?)
    }
}

/// `--params`: the body of a TOML inline table, such as `fast=20,slow=50`
/// or `name="sma", levels=[1, 2]`, read as TOML 1.0 reads one.
pub(crate) fn parse_params(text: &str) -> Result<toml::Table> {
    let refuse = |reason: String| {
        anyhow::anyhow!(
            "--params must be TOML key = value pairs separated by commas, as in fast=20,slow=50 \
             or name=\"sma\": {reason}"
        )
    };
    let document: toml::Table = format!("params = {{{text}}}")
        .parse()
        .map_err(|error: toml::de::Error| refuse(error.message().trim().replace('\n', "; ")))?;
    match (document.len(), document.get("params")) {
        (1, Some(toml::Value::Table(params))) => Ok(params.clone()),
        _ => Err(refuse("it closes the table it belongs in".to_string())),
    }
}

/// The manifest written for `written`, in the one canonical form every
/// client writes (`written_manifest`), so that the same flags make the same
/// bundle, here or on a server. Its engine is this build's own version, so
/// a server runs the engine a local run would, and it declares no package.
fn manifest(written: &Written, python: &str) -> String {
    written_manifest(
        &written.entry.to_string(),
        &format!("=={ENGINE_VERSION}"),
        python,
        &written.params,
        &BTreeMap::new(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn written(entry: &str, params: &str) -> Written {
        Written {
            entry: entry.parse().expect("an entry"),
            params: parse_params(params).expect("params"),
        }
    }

    #[test]
    fn the_same_params_in_any_spelling_write_the_same_manifest() {
        let one = manifest(&written("sma.py:Sma", "fast=20,slow=50"), "3.11");
        let two = manifest(&written("sma.py:Sma", " slow = 50 , fast=20 "), "3.11");
        assert_eq!(one, two);
        assert_eq!(
            one,
            format!(
                "format = 1\nentry = \"sma.py:Sma\"\nengine = \"=={ENGINE_VERSION}\"\npython = \
                 \"3.11\"\n\n[params]\nfast = 20\nslow = 50\n"
            )
        );
        assert!(!manifest(&written("sma.py:Sma", ""), "3.11").contains("[params]"));
    }

    #[test]
    fn every_value_a_manifest_holds_reads_back_as_the_bundle_takes_it() {
        let params = r#"n=-7, ratio=0.1, big=1e20, tiny=1e-7, whole=2.0, on=true, name="a \"q\" \\ é	tab", levels=[1, 2.5, "x"], window={size=5, kind="ema"}, "odd key"=1, empty={}"#;
        let text = manifest(&written("sma.py:Sma", params), "3.11");
        let bundle = Bundle::from_files(
            [
                ("sma.py", "class Sma:\n    pass\n"),
                ("quantforge.toml", &text),
            ],
            &BundleLimits::default(),
        )
        .expect("a bundle");
        let read = serde_json::to_value(bundle.manifest().params()).expect("json");
        assert_eq!(
            read,
            json!({
                "n": -7, "ratio": 0.1, "big": 1e20, "tiny": 1e-7, "whole": 2.0, "on": true,
                "name": "a \"q\" \\ é\ttab", "levels": [1, 2.5, "x"],
                "window": {"size": 5, "kind": "ema"}, "odd key": 1, "empty": {}
            })
        );
    }

    #[test]
    fn params_that_are_no_table_are_refused_saying_how_to_write_them() {
        for (text, reason) in [
            ("fast", "fast=20,slow=50"),
            ("fast=20,", "fast=20,slow=50"),
            ("a=1}\nb={", "it closes the table it belongs in"),
            ("name=sma", "fast=20,slow=50"),
            ("a=1,a=2", "fast=20,slow=50"),
        ] {
            let error = parse_params(text).expect_err("refused");
            assert!(error.to_string().contains(reason), "{text}: {error}");
        }
    }

    #[test]
    fn a_value_no_manifest_holds_is_refused_by_the_bundle_check() {
        let root = tempfile::tempdir().expect("a directory");
        let file = root.path().join("sma.py");
        fs::write(&file, "class Sma:\n    pass\n").expect("a file");
        let error = Draft::read(&file, Some("sma.py:Sma"), Some("x=inf")).expect_err("refused");
        assert!(
            error
                .to_string()
                .contains("a manifest's numbers are finite"),
            "{error}"
        );
        let error =
            Draft::read(&file, Some("sma.py:Sma"), Some("at=1979-05-27")).expect_err("refused");
        assert!(error.to_string().contains("TOML date or time"), "{error}");
    }

    #[test]
    fn a_directory_with_a_manifest_is_bundled_as_it_is_and_takes_no_flags() {
        let root = tempfile::tempdir().expect("a directory");
        fs::write(root.path().join("sma.py"), "class Sma:\n    pass\n").expect("a file");
        let own = "format = 1\nentry = \"sma.py:Sma\"\nengine = \">=0.1.0\"\npython = \"3.12\"\n";
        fs::write(root.path().join(MANIFEST_FILE), own).expect("a manifest");
        let draft = Draft::read(root.path(), None, None).expect("a draft");
        assert_eq!(draft.entry().expect("its manifest's entry"), "sma.py:Sma");
        let bundle = draft.bundle("3.99").expect("a bundle");
        assert_eq!(bundle.manifest().entry().to_string(), "sma.py:Sma");
        assert_eq!(bundle.manifest().python().to_string(), "3.12");
        let error =
            Draft::read(root.path(), Some("sma.py:Sma"), None).expect_err("an entry beside it");
        assert!(
            error.to_string().contains("leave out --entry and --params"),
            "{error}"
        );
    }

    #[test]
    fn a_strategy_without_a_manifest_needs_an_entry_that_names_its_file() {
        let root = tempfile::tempdir().expect("a directory");
        let file = root.path().join("sma.py");
        fs::write(&file, "class Sma:\n    pass\n").expect("a file");
        let error = Draft::read(&file, None, None).expect_err("no entry");
        assert!(
            error
                .to_string()
                .starts_with("--entry must name the strategy, as in --entry sma.py:MyStrategy"),
            "{error}"
        );
        let error = Draft::read(&file, Some("other.py:Sma"), None).expect_err("another file");
        assert!(error.to_string().contains("other.py"), "{error}");
        let error = Draft::read(&file, Some("sma:Sma"), None).expect_err("no file");
        assert!(
            error.to_string().starts_with("--entry: invalid entry"),
            "{error}"
        );
        let draft = Draft::read(&file, Some("sma.py:Sma"), Some("fast=2")).expect("a draft");
        assert_eq!(draft.entry().expect("the flag's entry"), "sma.py:Sma");
        let bundle = draft.bundle("3.12").expect("a bundle");
        assert_eq!(bundle.manifest().python().to_string(), "3.12");
        assert_eq!(
            bundle.manifest().engine().to_string(),
            format!("=={ENGINE_VERSION}")
        );
    }
}
