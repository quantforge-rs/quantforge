//! A Python strategy as `--strategy`, `--entry` and `--params` name it,
//! for `backtest` and for `trade run` alike, made into a bundle by the
//! bundle spec: a directory with a `quantforge.toml` of its own as it is,
//! or a `.py` file or a directory without one, beside the manifest written
//! for it, in the one form every client writes one. Everything is read and
//! checked before any server is asked or any worker started, and read once:
//! the files a run is handed are the ones that were checked, and named to
//! whoever confirmed the run, whatever has become of the path since. The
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

/// A strategy read from disk, ready to be bundled for a runtime: every file
/// as it was when it was read. A bundle made of it later holds those files,
/// never what the path holds by then, so that the strategy a run is handed
/// is the one that was checked, and the one a live run's confirmation
/// named.
#[derive(Debug)]
pub(crate) struct Draft {
    /// The bundle's files, each by its path in the bundle, but for the
    /// manifest where `written` writes it.
    files: Vec<(String, Vec<u8>)>,
    /// The manifest to write for the runtime that runs the bundle, or
    /// `None` where the strategy's directory holds its own, among `files`.
    written: Option<Written>,
    /// The strategy's entry, as its manifest names it.
    entry: String,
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
    /// bundle they make against the spec. A directory is collected here,
    /// once.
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
        let limits = BundleLimits::default();
        let provisional = written
            .as_ref()
            .map(|written| manifest(written, PROVISIONAL_PYTHON));
        // The one read of the strategy, checked as the bundle it makes.
        let checked = match (source, provisional) {
            (Source::File { name, bytes }, Some(manifest)) => Bundle::from_files(
                [
                    (name, bytes),
                    (MANIFEST_FILE.to_string(), manifest.into_bytes()),
                ],
                &limits,
            )?,
            (Source::Dir(root), Some(manifest)) => {
                Bundle::from_dir_with(&root, [(MANIFEST_FILE, manifest)], &limits)?
            }
            (Source::Dir(root), None) => Bundle::from_dir(&root, &limits)?,
            (Source::File { .. }, None) => bail!("--strategy {shown} has no manifest to write"),
        };
        let files = checked
            .files()
            .iter()
            .map(|file| (file.path().to_string(), file.contents().to_vec()))
            .filter(|(path, _)| written.is_none() || path != MANIFEST_FILE)
            .collect();
        Ok(Self {
            files,
            written,
            entry: checked.manifest().entry().to_string(),
        })
    }

    /// The strategy's entry, as `sma_cross.py:SmaCross`: the one the flags
    /// gave, or the one a directory's own manifest named when it was read.
    /// It is the name a run of the strategy is recorded under, known before
    /// any runtime is.
    pub(crate) fn entry(&self) -> &str {
        &self.entry
    }

    /// The bundle of the files as they were read, a written manifest naming
    /// `python`, which must be the Python of the runtime that runs it.
    pub(crate) fn bundle(&self, python: &str) -> Result<Bundle> {
        let written = self.written.as_ref().map(|written| {
            (
                MANIFEST_FILE.to_string(),
                manifest(written, python).into_bytes(),
            )
        });
        let files = self.files.iter().cloned().chain(written);
        Ok(Bundle::from_files(files, &BundleLimits::default())?)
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
mod tests;
