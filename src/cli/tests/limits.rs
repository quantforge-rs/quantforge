//! Holds the table of limits in `docs/configuration.md` to the protocol
//! and the parser: every limit the protocol names, in its order, each
//! beside the `serve run` flag that sets it and the default that flag has.
//! And the protocol's own table, in its rustdoc, to the same names: the
//! protocol reads no file, so the check of its page is here.

use clap::Command;
use quantforge::protocol::Limit;

/// The cells of each row of the page's table of limits, between its
/// markers, without the backticks around a cell.
fn documented() -> Vec<Vec<String>> {
    let page = include_str!("../../../docs/configuration.md");
    let rows: Vec<&str> = page
        .lines()
        .skip_while(|line| line.trim() != "<!-- begin: limits -->")
        .skip(1)
        .take_while(|line| line.trim() != "<!-- end: limits -->")
        .collect();
    assert!(rows.len() > 2, "the table of limits has its markers");
    rows.into_iter()
        .skip(2)
        .map(|row| {
            row.trim()
                .trim_matches('|')
                .split('|')
                .map(|cell| cell.trim().trim_matches('`').to_string())
                .collect()
        })
        .collect()
}

/// The default `serve run` gives the flag `--{long}`, or `None` where it
/// has no such flag or the flag no default.
fn default_of(root: &Command, long: &str) -> Option<String> {
    let serve = root.find_subcommand("serve")?.find_subcommand("run")?;
    let arg = serve
        .get_arguments()
        .find(|arg| arg.get_long() == Some(long))?;
    let default = arg.get_default_values().first()?;
    Some(default.to_string_lossy().into_owned())
}

// The table is the specification a client's author reads.
#[test]
fn the_protocols_table_of_limits_lists_each_name_once_in_their_order() {
    let listed: Vec<&str> = include_str!("../../protocol/errors.rs")
        .lines()
        .filter_map(|line| line.strip_prefix("/// | `"))
        .filter_map(|row| row.split_once('`'))
        .map(|(name, _)| name)
        .collect();
    assert_eq!(listed, Limit::NAMES);
}

#[test]
fn the_documented_limits_are_the_protocols_each_with_its_flag_and_its_default() {
    let root = crate::cli::command();
    let rows = documented();
    let names: Vec<&str> = rows.iter().map(|row| row[0].as_str()).collect();
    assert_eq!(names, Limit::NAMES);
    for row in &rows {
        let (name, flag, default) = (&row[0], &row[1], &row[2]);
        // A flag is its limit's name, written as a flag.
        assert_eq!(flag, &format!("--{}", name.replace('_', "-")), "{name}");
        let long = flag.trim_start_matches("--");
        assert_eq!(default_of(&root, long).as_ref(), Some(default), "{flag}");
    }
}
