//! Holds every argument that `--help` shows to a help text: it is what an
//! operator reads beside the flag, and what `docs/cli.json` hands on.

use clap::{Arg, Command};
use quantforge::Interval;

/// The arguments `--help` shows, each after the path of its command. The
/// command is walked unbuilt, so a global argument is listed once, with the
/// root it is defined on, and clap's own `--help` and `--version` are not.
fn visible_arguments<'a>(command: &'a Command, above: &str) -> Vec<(String, &'a Arg)> {
    let path = format!("{above}{}", command.get_name());
    let mut arguments: Vec<_> = command
        .get_arguments()
        .filter(|arg| !arg.is_hide_set())
        .map(|arg| (path.clone(), arg))
        .collect();
    for subcommand in command.get_subcommands().filter(|sub| !sub.is_hide_set()) {
        arguments.extend(visible_arguments(subcommand, &format!("{path} ")));
    }
    arguments
}

fn help(arg: &Arg) -> String {
    arg.get_long_help()
        .or_else(|| arg.get_help())
        .map(|text| text.to_string().trim().to_string())
        .unwrap_or_default()
}

/// Each visible argument that has no help text, or a blank one, as
/// `<command>: <argument>`: a flag by its name, a positional one by its ID,
/// since clap prints no argument of a command that is not built.
fn without_help(root: &Command) -> Vec<String> {
    visible_arguments(root, "")
        .into_iter()
        .filter(|(_, arg)| help(arg).is_empty())
        .map(|(path, arg)| match arg.get_long() {
            Some(long) => format!("{path}: --{long}"),
            None => format!("{path}: {}", arg.get_id()),
        })
        .collect()
}

#[test]
fn every_visible_argument_has_a_help_text() {
    let missing = without_help(&crate::cli::command());
    assert!(
        missing.is_empty(),
        "arguments without a help text, which a `///` comment on the field gives:\n  {}",
        missing.join("\n  ")
    );
}

#[test]
fn an_argument_without_a_help_text_is_named_with_its_command() {
    let flag = |name: &'static str| Arg::new(name).long(name);
    let root = Command::new("tool")
        .arg(flag("level").global(true).help("How much to print"))
        .arg(flag("old-level").hide(true))
        .subcommand(Command::new("secret").hide(true).arg(flag("key")))
        .subcommand(
            Command::new("run")
                .arg(Arg::new("file"))
                .arg(flag("fee-bps").help(" "))
                .arg(flag("cash").help("Starting cash")),
        );
    assert_eq!(
        without_help(&root),
        ["tool run: file", "tool run: --fee-bps"]
    );
}

// The parser takes any text for `--interval` and the handler refuses a wrong
// one, so `--help` has no list of its own to show.
#[test]
fn the_help_of_every_interval_flag_names_each_interval_there_is() {
    let names = Interval::ALL.map(|interval| interval.as_str());
    let (last, others) = names.split_last().expect("intervals");
    let expected = format!("Candle interval: {} or {last}", others.join(", "));

    let root = crate::cli::command();
    let flags: Vec<_> = visible_arguments(&root, "")
        .into_iter()
        .filter(|(_, arg)| arg.get_long() == Some("interval"))
        .collect();
    assert!(!flags.is_empty(), "no command takes --interval");
    for (path, arg) in flags {
        assert_eq!(help(arg), expected, "{path}");
    }
}
