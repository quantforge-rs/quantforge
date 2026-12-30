//! Holds `docs/cli.json`, the command line as data, to the parser it is
//! made from. `docs/configuration.md` ("The command line as data") states
//! the format, and `tests/e2e/snapshot.rs` holds the file to the `--help`
//! that the binary prints. One command refreshes both:
//!
//! ```text
//! UPDATE_SNAPSHOTS=1 cargo test --bins --test e2e snapshot::
//! ```

use clap::builder::StyledStr;
use clap::{Arg, ArgAction, Command};
use serde::Serialize;
use serde_json::json;
use std::ffi::OsStr;
use std::path::Path;

const REFERENCE: &str = "docs/cli.json";
const REFRESH: &str = "UPDATE_SNAPSHOTS=1 cargo test --bins --test e2e snapshot::";
const FORMAT: u32 = 1;

#[derive(Serialize)]
struct Reference {
    format: u32,
    commands: Vec<CommandEntry>,
}

/// The fields are written in the order they have here, as are an argument's.
#[derive(Serialize)]
struct CommandEntry {
    path: String,
    summary: Option<String>,
    usage: Vec<String>,
    arguments: Vec<ArgumentEntry>,
}

#[derive(Serialize)]
struct ArgumentEntry {
    long: Option<String>,
    short: Option<String>,
    value_name: Option<String>,
    env: Option<String>,
    default: Option<String>,
    possible_values: Vec<String>,
    required: bool,
    repeatable: bool,
    value_delimiter: Option<String>,
    global: bool,
    help_heading: Option<String>,
    help: Option<String>,
}

/// `root` and the commands under it, each before its own subcommands, in the
/// order `--help` lists them.
fn reference(root: Command) -> Reference {
    // clap gives every group a `help` command that repeats the tree under it.
    let mut root = root.disable_help_subcommand(true);
    root.build();
    let mut commands = Vec::new();
    describe(&root, "", &[], &mut commands);
    Reference {
        format: FORMAT,
        commands,
    }
}

/// Adds `command` and its subcommands. `inherited` names the global arguments
/// of the commands above, which clap copies into each command under them.
fn describe(command: &Command, above: &str, inherited: &[&str], commands: &mut Vec<CommandEntry>) {
    let path = format!("{above}{}", command.get_name());
    assert_eq!(
        command.get_visible_aliases().count(),
        0,
        "{path} has an alias, which the format of {REFERENCE} has no field for"
    );
    let own = |arg: &&Arg| !inherited.contains(&arg.get_id().as_str());
    commands.push(CommandEntry {
        summary: command.get_about().map(StyledStr::to_string),
        usage: usage(command),
        arguments: command
            .get_arguments()
            .filter(own)
            .filter(|arg| !arg.is_hide_set())
            .map(|arg| argument(arg, &path))
            .collect(),
        path: path.clone(),
    });

    let mut globals = inherited.to_vec();
    globals.extend(
        command
            .get_arguments()
            .filter(|arg| arg.is_global_set())
            .map(|arg| arg.get_id().as_str()),
    );
    for subcommand in command.get_subcommands().filter(|sub| !sub.is_hide_set()) {
        describe(subcommand, &format!("{path} "), &globals, commands);
    }
}

/// The forms a command is typed in, one a line under clap's `Usage:`.
fn usage(command: &Command) -> Vec<String> {
    let rendered = command.clone().render_usage().to_string();
    rendered
        .trim_start_matches("Usage:")
        .lines()
        .map(|line| line.trim().to_string())
        .collect()
}

/// Whether the format says all there is to an argument: one name of each kind,
/// with one value each time it is given or none, and one default or none. One
/// that is given once holds one value; one that may be given again may also
/// hold several at once, apart by its delimiter.
fn fits_the_format(arg: &Arg) -> bool {
    let one_value = || {
        arg.get_num_args() == Some(1.into())
            && arg.get_value_names().is_some_and(|names| names.len() == 1)
    };
    let value = match arg.get_action() {
        ArgAction::Set => one_value() && arg.get_value_delimiter().is_none(),
        ArgAction::Append => one_value(),
        ArgAction::SetTrue | ArgAction::Help | ArgAction::Version => true,
        _ => false,
    };
    value
        && arg.get_default_values().len() <= 1
        && arg
            .get_visible_aliases()
            .is_none_or(|names| names.is_empty())
        && arg
            .get_visible_short_aliases()
            .is_none_or(|names| names.is_empty())
}

fn argument(arg: &Arg, path: &str) -> ArgumentEntry {
    assert!(
        fits_the_format(arg),
        "{path}: the format of {REFERENCE} cannot describe `{arg}`: give it a field for what is new"
    );
    let text = |value: &OsStr| value.to_str().expect("utf-8 argument").to_string();
    ArgumentEntry {
        long: arg.get_long().map(|long| format!("--{long}")),
        short: arg.get_short().map(|short| format!("-{short}")),
        value_name: arg
            .get_value_names()
            .filter(|_| arg.get_action().takes_values())
            .map(|names| names.concat()),
        env: arg.get_env().map(text),
        default: arg.get_default_values().first().map(|value| text(value)),
        possible_values: arg
            .get_possible_values()
            .iter()
            .filter(|value| !value.is_hide_set())
            .map(|value| value.get_name().to_string())
            .collect(),
        required: arg.is_required_set(),
        repeatable: matches!(arg.get_action(), ArgAction::Append),
        value_delimiter: arg.get_value_delimiter().map(String::from),
        global: arg.is_global_set(),
        help_heading: arg.get_help_heading().map(str::to_string),
        help: arg
            .get_long_help()
            .or_else(|| arg.get_help())
            .map(StyledStr::to_string),
    }
}

fn render(reference: &Reference) -> String {
    let mut json = serde_json::to_string_pretty(reference).expect("json");
    json.push('\n');
    json
}

/// Where the committed file and the parser's first part, or `None` where they
/// are the same: the command, the line, and that line in each.
fn difference(committed: &str, parsed: &str) -> Option<String> {
    if committed == parsed {
        return None;
    }
    let (old, new): (Vec<_>, Vec<_>) = (committed.lines().collect(), parsed.lines().collect());
    let at = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let command = new[..new.len().min(at + 1)]
        .iter()
        .rev()
        .find_map(|line| line.trim().strip_prefix("\"path\": "))
        .map_or("no command".to_string(), |path| {
            format!("`{}`", path.trim_matches(['"', ',']))
        });
    let line = |lines: &[&str]| {
        lines
            .get(at)
            .map_or("(no line)", |line| line.trim())
            .to_string()
    };
    Some(format!(
        "line {}, in {command}\n  committed: {}\n  parser:    {}",
        at + 1,
        line(&old),
        line(&new)
    ))
}

// The switch of the help snapshots, by value: a leftover
// `UPDATE_SNAPSHOTS=0` must not turn the comparison off.
fn updating() -> bool {
    matches!(
        std::env::var("UPDATE_SNAPSHOTS").ok().as_deref(),
        Some("1") | Some("true")
    )
}

#[test]
fn the_reference_is_what_the_parser_defines() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(REFERENCE);
    let parsed = render(&reference(crate::cli::command()));
    if updating() {
        std::fs::write(&path, parsed).expect("write reference");
        return;
    }
    let committed = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("cannot read {REFERENCE}: {err}; run `{REFRESH}`"));
    if let Some(difference) = difference(&committed, &parsed) {
        panic!(
            "{REFERENCE} differs from the parser at {difference}\n\
             if the change is intended, run `{REFRESH}` and review the diff"
        );
    }
}

#[test]
fn a_renamed_flag_is_a_difference_named_by_its_command_and_its_line() {
    let tool = |flag: &'static str| {
        let fee = Arg::new("fee").long(flag).value_name("BPS");
        let run = Command::new("run").arg(fee);
        render(&reference(Command::new("tool").subcommand(run)))
    };
    let committed = tool("fee-bps");
    assert_eq!(difference(&committed, &committed), None);

    let at = committed
        .lines()
        .position(|line| line.contains("--fee-bps"))
        .expect("the flag's line");
    assert_eq!(
        difference(&committed, &tool("fee-rate-bps")),
        Some(format!(
            "line {}, in `tool run`\n  \
             committed: \"long\": \"--fee-bps\",\n  \
             parser:    \"long\": \"--fee-rate-bps\",",
            at + 1
        ))
    );
}

#[test]
fn a_command_or_an_argument_that_is_hidden_is_left_out_and_a_global_one_listed_once() {
    let hidden = |name: &'static str| Arg::new(name).long(name).global(true).hide(true);
    let root = Command::new("tool")
        .about("A tool.")
        .arg(
            Arg::new("level")
                .long("level")
                .short('l')
                .env("TOOL_LEVEL")
                .default_value("low")
                .value_parser(["low", "high"])
                .value_name("LEVEL")
                .global(true)
                .help_heading("Logging"),
        )
        .arg(hidden("old-level"))
        .subcommand(Command::new("secret").hide(true))
        .subcommand(
            Command::new("run")
                .arg(
                    Arg::new("file")
                        .required(true)
                        .value_name("FILE")
                        .help("What to run"),
                )
                .arg(
                    Arg::new("quiet")
                        .long("quiet")
                        .action(ArgAction::SetTrue)
                        .help("Print less"),
                )
                .arg(hidden("old-quiet")),
        );
    let help = json!({
        "long": "--help", "short": "-h", "value_name": null, "env": null, "default": null,
        "possible_values": [], "required": false, "repeatable": false,
        "value_delimiter": null, "global": false, "help_heading": null,
        "help": "Print help",
    });
    assert_eq!(
        serde_json::to_value(reference(root)).expect("json"),
        json!({
            "format": 1,
            "commands": [
                {
                    "path": "tool",
                    "summary": "A tool.",
                    "usage": ["tool [OPTIONS] [COMMAND]"],
                    "arguments": [
                        {
                            "long": "--level", "short": "-l", "value_name": "LEVEL",
                            "env": "TOOL_LEVEL", "default": "low",
                            "possible_values": ["low", "high"], "required": false,
                            "repeatable": false, "value_delimiter": null,
                            "global": true, "help_heading": "Logging", "help": null,
                        },
                        help,
                    ],
                },
                {
                    "path": "tool run",
                    "summary": null,
                    "usage": ["tool run [OPTIONS] <FILE>"],
                    "arguments": [
                        {
                            "long": null, "short": null, "value_name": "FILE", "env": null,
                            "default": null, "possible_values": [], "required": true,
                            "repeatable": false, "value_delimiter": null,
                            "global": false, "help_heading": null, "help": "What to run",
                        },
                        {
                            "long": "--quiet", "short": null, "value_name": null, "env": null,
                            "default": "false", "possible_values": [], "required": false,
                            "repeatable": false, "value_delimiter": null,
                            "global": false, "help_heading": null, "help": "Print less",
                        },
                        help,
                    ],
                },
            ],
        })
    );
}

#[test]
fn an_argument_the_format_has_no_field_for_does_not_fit_it() {
    let file = || Arg::new("file").long("file").value_name("FILE");
    let fits = |arg: Arg| {
        let mut tool = Command::new("tool").arg(arg);
        tool.build();
        fits_the_format(tool.get_arguments().next().expect("the argument"))
    };
    assert!(fits(file().default_value("a")));
    assert!(fits(
        Arg::new("file").long("file").action(ArgAction::SetTrue)
    ));
    // One that may be given again, with several values at once or not.
    assert!(fits(file().action(ArgAction::Append)));
    assert!(fits(file().action(ArgAction::Append).value_delimiter(',')));
    for more in [
        file().num_args(2),
        file().num_args(0..=1),
        file().value_delimiter(','),
        file().action(ArgAction::Append).num_args(1..),
        file().visible_alias("path"),
        file().short('f').visible_short_alias('p'),
        Arg::new("file").short('f').action(ArgAction::Count),
    ] {
        assert!(!fits(more.clone()), "{more:?}");
    }
}

#[test]
fn an_argument_that_may_be_given_again_says_so_and_what_parts_its_values() {
    let root = Command::new("tool").arg(
        Arg::new("market")
            .long("market")
            .value_name("MARKET")
            .action(ArgAction::Append)
            .value_delimiter(','),
    );
    let described = serde_json::to_value(reference(root)).expect("json");
    assert_eq!(
        described["commands"][0]["arguments"][0],
        json!({
            "long": "--market", "short": null, "value_name": "MARKET", "env": null,
            "default": null, "possible_values": [], "required": false, "repeatable": true,
            "value_delimiter": ",", "global": false, "help_heading": null, "help": null,
        })
    );
}
