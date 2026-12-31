//! Holds `docs/server-deployment.md` to the command line and to the files
//! under `deploy/`: every `quantforge` command of its bash blocks parses,
//! the Compose file it shows is `deploy/compose.yaml` to the letter, that
//! file starts its server with settings `serve run` takes, in the container
//! profile, and the image `deploy/Containerfile` builds has what both name.

use std::collections::BTreeSet;

use clap::Parser;

use super::{bash_lines, defined_settings, shell_words};
use crate::cli::Cli;

const PAGE: &str = include_str!("../../../docs/server-deployment.md");
const COMPOSE: &str = include_str!("../../../deploy/compose.yaml");
const CONTAINERFILE: &str = include_str!("../../../deploy/Containerfile");

/// The variables a flag of the command line reads.
fn known_variables() -> BTreeSet<String> {
    defined_settings()
        .0
        .into_iter()
        .map(|setting| setting.env)
        .filter(|env| env != "—")
        .collect()
}

#[test]
fn every_quantforge_command_of_the_deployment_page_parses() {
    let known = known_variables();
    let mut commands = 0;
    for line in bash_lines(PAGE) {
        let words = shell_words(&line);
        // A command may be given variables first, as a shell takes them.
        let given = words
            .iter()
            .take_while(|word| word.contains('=') && !word.starts_with('-'))
            .count();
        let (variables, command) = words.split_at(given);
        if command.first().map(String::as_str) != Some("quantforge") {
            continue;
        }
        commands += 1;
        for variable in variables {
            let name = variable.split_once('=').map_or("", |(name, _)| name);
            assert!(
                !name.starts_with("QF_") || known.contains(name),
                "the page sets {name}, which no flag reads: {line}"
            );
        }
        if let Err(refusal) = Cli::try_parse_from(command) {
            panic!("a command of the page does not parse: {line}\n{refusal}");
        }
    }
    // One for the profile, and one each for Docker, Podman and gVisor.
    assert_eq!(commands, 4, "the page's `quantforge` commands");
}

#[test]
fn the_compose_file_the_page_shows_is_the_one_under_deploy() {
    let (_, after) = PAGE
        .split_once("<!-- begin: compose -->\n```yaml\n")
        .expect("the page's Compose file");
    let (shown, _) = after
        .split_once("```\n<!-- end: compose -->")
        .expect("its end");
    assert!(
        shown == COMPOSE,
        "docs/server-deployment.md shows another file than deploy/compose.yaml: copy the \
         file into the page"
    );
}

/// What a Compose file makes of `value` where none of its variables is
/// set: each `${NAME:-default}` in it is `default`.
fn unset(value: &str) -> String {
    let mut made = String::new();
    let mut rest = value;
    while let Some((before, variable)) = rest.split_once("${") {
        let (named, after) = variable.split_once('}').expect("a variable's end");
        let (_, default) = named.split_once(":-").expect("a variable with a default");
        made.push_str(before);
        made.push_str(default);
        rest = after;
    }
    made + rest
}

/// The lines under `key` of the Compose file's one service, each without
/// its indentation, its comments left out.
fn under(key: &str) -> Vec<&'static str> {
    let start = format!("    {key}:");
    COMPOSE
        .lines()
        .skip_while(|line| *line != start)
        .skip(1)
        .take_while(|line| line.starts_with("      "))
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .collect()
}

#[test]
fn the_compose_file_starts_its_server_in_the_container_profile_with_settings_serve_run_takes() {
    let command: Vec<String> = under("command")
        .into_iter()
        .map(|item| unset(item.strip_prefix("- ").expect("an item of the command")))
        .collect();
    let command: Vec<&str> = command.iter().map(String::as_str).collect();
    assert_eq!(command[..2], ["serve", "run"], "{command:?}");
    let argv = std::iter::once("quantforge").chain(command.iter().copied());
    if let Err(refusal) = Cli::try_parse_from(argv) {
        panic!("the Compose file's command does not parse: {command:?}\n{refusal}");
    }
    for setting in [
        "--worker-profile=container",
        "--worker-image=quantforge-worker:local",
        "--job-python=/opt/venv/bin/python",
    ] {
        assert!(command.contains(&setting), "{setting} in {command:?}");
    }
    // Every setting it gives by a variable is one a flag reads, and the
    // token is never a flag.
    let known = known_variables();
    let set: Vec<&str> = under("environment")
        .into_iter()
        .filter_map(|line| line.split_once(':').map(|(name, _)| name))
        .collect();
    assert!(set.contains(&"QF_SERVER_TOKEN"), "{set:?}");
    for name in set {
        assert!(
            !name.starts_with("QF_") || known.contains(name),
            "the Compose file sets {name}, which no flag reads"
        );
    }
    assert!(!command.iter().any(|item| item.contains("token")));
}

#[test]
fn the_images_hold_what_the_page_and_the_compose_file_name() {
    // The interpreter `--job-python` names is the worker image's.
    assert!(CONTAINERFILE.contains("python -m venv /opt/venv"));
    assert!(CONTAINERFILE.contains("COPY quantforge /usr/local/bin/quantforge"));
    // The server's user, which the Compose file's scratch directory is
    // made for, and the directories its volumes are mounted at.
    assert!(CONTAINERFILE.contains("--uid 10001"));
    assert!(COMPOSE.contains("sudo install -d -o 10001 -g 10001 -m 0700"));
    for directory in ["/var/lib/quantforge/store", "/var/lib/quantforge/scratch"] {
        assert!(CONTAINERFILE.contains(directory), "{directory}");
        assert!(COMPOSE.contains(directory), "{directory}");
    }
    // The page builds the two targets the file has.
    for target in ["worker", "server"] {
        assert!(CONTAINERFILE.contains(&format!(" AS {target}\n")));
        assert!(PAGE.contains(&format!("--target {target}")));
    }
}
