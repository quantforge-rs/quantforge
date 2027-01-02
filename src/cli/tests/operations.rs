//! Holds `docs/server-operations.md` to the command line: every
//! `quantforge` command of its bash blocks parses, and the server it starts
//! is given a listener for its metrics, on an address of its own.

use clap::Parser;

use super::{bash_lines, shell_words};
use crate::cli::Cli;

const PAGE: &str = include_str!("../../../docs/server-operations.md");

#[test]
fn every_quantforge_command_of_the_operations_page_parses() {
    let mut commands = Vec::new();
    for line in bash_lines(PAGE) {
        let words = shell_words(&line);
        if words.first().map(String::as_str) != Some("quantforge") {
            continue;
        }
        if let Err(refusal) = Cli::try_parse_from(&words) {
            panic!("a command of the page does not parse: {line}\n{refusal}");
        }
        commands.push(words);
    }
    // The server, and the look at a store before a restored one starts,
    // on each backend.
    assert_eq!(commands.len(), 3, "the page's `quantforge` commands");
    let serve = &commands[0];
    let value_of = |flag: &str| {
        let at = serve.iter().position(|word| word == flag);
        at.and_then(|at| serve.get(at + 1)).map(String::as_str)
    };
    assert_eq!(value_of("--listen"), Some("127.0.0.1:9600"));
    assert_eq!(value_of("--metrics-listen"), Some("127.0.0.1:9601"));
    for looked_at in &commands[1..] {
        assert_eq!(looked_at[looked_at.len() - 2..], ["store", "status"]);
    }
    assert_eq!(commands[2][1..3], ["--storage", "postgres"]);
}
