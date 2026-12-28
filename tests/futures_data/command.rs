//! `data sync` and `data validate` with `--category`: what a futures line
//! is refused on before any request, and a sync of each line from a venue
//! played on this machine, through the binary, to the rows it leaves.

use std::time::Duration;

use assert_cmd::Command;
use predicates::prelude::*;
use quantforge::ms_to_rfc3339;
use tempfile::TempDir;

use crate::stand_in::StandIn;
use crate::sync::{Case, cases};

/// An address nothing answers at, which is no production endpoint.
const NOWHERE: &str = "http://127.0.0.1:9/";

/// Longer than any command here takes: one that is still running then has
/// lost its venue's script, and is ended.
const BOUND: Duration = Duration::from_secs(60);

/// The binary with nothing of the shell's environment, and a store of its
/// own.
fn quantforge(directory: &TempDir) -> Command {
    let mut command = Command::cargo_bin("quantforge").expect("the binary");
    command
        .timeout(BOUND)
        .env_clear()
        .arg("--db")
        .arg(directory.path().join("market.sqlite"))
        .args(["--log-level", "error"]);
    command
}

/// A store bound to `environment`, which `base_url` has to agree with.
fn bound_to(environment: &str, base_url: Option<&str>) -> TempDir {
    let directory = tempfile::tempdir().expect("a directory");
    let mut command = quantforge(&directory);
    if let Some(base_url) = base_url {
        command.args(["--base-url", base_url]);
    }
    command
        .args(["store", "bind", "--environment", environment, "--yes"])
        .assert()
        .success();
    directory
}

#[test]
fn a_futures_sync_is_refused_before_any_request_where_the_store_names_no_environment_for_it() {
    let unbound = tempfile::tempdir().expect("a directory");
    quantforge(&unbound)
        .args([
            "data",
            "sync",
            "--category",
            "linear",
            "--symbol",
            "BTCUSDT",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "is not bound to an environment, and binance's linear line is read from the hosts of \
             one; bind it first with `quantforge store bind --environment <mainnet|demo> --yes`",
        ));

    let testnet = bound_to("testnet", Some(NOWHERE));
    quantforge(&testnet)
        .args([
            "data",
            "sync",
            "--category",
            "inverse",
            "--symbol",
            "BTCUSD_PERP",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "is bound to testnet, where binance's inverse line cannot be read; use another --db \
             bound to mainnet or demo",
        ))
        .stderr(predicate::str::contains(
            "binance's futures have no testnet beside their demo trading",
        ));
}

// A futures line is told an environment, never a URL: the one flag that
// names a URL is Spot's, and is taken only for a stand-in on this machine.
#[test]
fn a_futures_sync_refuses_a_base_url_that_is_no_stand_in_for_a_test_environment() {
    let mainnet = bound_to("mainnet", None);
    let demo = bound_to("demo", Some(NOWHERE));
    for (store, base_url, environment) in [
        (&mainnet, NOWHERE, "mainnet"),
        (&mainnet, "https://fapi.binance.com/", "mainnet"),
        (&demo, "https://demo-fapi.binance.com/", "demo"),
        (&demo, "https://testnet.binance.vision/", "demo"),
    ] {
        quantforge(store)
            .args(["--base-url", base_url])
            .args([
                "data",
                "sync",
                "--category",
                "linear",
                "--symbol",
                "BTCUSDT",
            ])
            .assert()
            .failure()
            .stderr(predicate::str::contains(format!(
                "--base-url names a spot endpoint, and binance's linear line is read from the \
                 hosts of the store's environment, {environment}: leave --base-url and \
                 QF_BASE_URL out"
            )));
    }
}

#[test]
fn a_category_is_one_of_three_and_an_argument_is_refused_before_the_store_is_asked_anything() {
    let unbound = tempfile::tempdir().expect("a directory");
    quantforge(&unbound)
        .args([
            "data",
            "sync",
            "--category",
            "futures",
            "--symbol",
            "BTCUSDT",
        ])
        .assert()
        .code(2)
        .stderr(predicate::str::contains(
            "[possible values: spot, linear, inverse]",
        ));
    // The interval is read before the store's environment is looked at.
    quantforge(&unbound)
        .args([
            "data",
            "sync",
            "--category",
            "linear",
            "--symbol",
            "BTCUSDT",
        ])
        .args(["--interval", "7m"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("7m"))
        .stderr(predicate::str::contains("not bound").not());
    quantforge(&unbound)
        .args([
            "data",
            "sync",
            "--category",
            "linear",
            "--symbol",
            "BTCUSDT",
        ])
        .args(["--start", "yesterday"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("failed to parse --start"))
        .stderr(predicate::str::contains("not bound").not());
}

// The same symbol is another market on each line: a store that holds none
// of them says so of each, and never reads one for another.
#[test]
fn data_validate_reads_the_line_its_category_names_and_spot_where_it_names_none() {
    let store = tempfile::tempdir().expect("a directory");
    for (category, market) in [
        (None, "binance_spot BTCUSDT 1m"),
        (Some("spot"), "binance_spot BTCUSDT 1m"),
        (Some("linear"), "binance_linear BTCUSDT 1m"),
        (Some("inverse"), "binance_inverse BTCUSDT 1m"),
    ] {
        let mut command = quantforge(&store);
        command.args(["data", "validate", "--symbol", "btcusdt"]);
        if let Some(category) = category {
            command.args(["--category", category]);
        }
        command
            .assert()
            .success()
            .stdout(format!("market: {market}\ncandles: 0\nissues: 0\n"));
    }
}

/// The first sync case of `line` that reads over `transport` in one run.
fn case_of(line: &str, transport: &str) -> Case {
    let found = cases().into_iter().find(|case| {
        case.line == line && case.runs.len() == 1 && case.runs[0].config.transport == transport
    });
    found.unwrap_or_else(|| panic!("no {line} case over {transport}"))
}

/// Runs `data sync` for `case` against a venue that plays its script, in a
/// store bound to the demo, and returns the store with what it printed.
async fn synced(case: &Case, more: &[&str]) -> (TempDir, String) {
    let venue = StandIn::start().await;
    let run = &case.runs[0];
    venue.expect(run.steps.clone());
    let store = bound_to("demo", Some(NOWHERE));
    let mut command = quantforge(&store);
    command
        .args(["--base-url", venue.url.as_str()])
        .args(["data", "sync", "--category", &case.line])
        .args(["--symbol", &case.symbol, "--interval", &case.interval])
        .args(["--start", &ms_to_rfc3339(run.config.start_ms)])
        .args(["--end", &ms_to_rfc3339(run.config.end_ms)])
        .args(["--limit", &run.config.limit.to_string()])
        .args(more);
    let ran = tokio::task::spawn_blocking(move || command.assert().success());
    let output = ran.await.expect("the command").get_output().clone();
    venue.assert_played(&case.name);
    let printed = String::from_utf8(output.stdout).expect("utf-8");
    (store, printed)
}

fn validated(store: &TempDir, case: &Case) -> String {
    let output = quantforge(store)
        .args(["data", "validate", "--category", &case.line])
        .args(["--symbol", &case.symbol, "--interval", &case.interval])
        .output()
        .expect("the command");
    String::from_utf8(output.stdout).expect("utf-8")
}

#[tokio::test(flavor = "multi_thread")]
async fn data_sync_stores_a_linear_contracts_candles_from_the_hosts_of_the_stores_environment() {
    let case = case_of("linear", "rest");
    let (store, printed) = synced(&case, &[]).await;
    let (first, last) = (case.runs[0].config.start_ms, case.runs[0].config.end_ms);
    assert_eq!(
        printed,
        format!(
            "instrument: binance_linear BTCUSDT\nsettle: USDT\nprice_unit: USDT\nvolume_unit: \
             BTC\ncandles_end: none\niterations: 1\nwritten: 12\nfirst_synced_open_time: \
             {}\nlast_open_time: {}\nsegments_built: 1\n",
            ms_to_rfc3339(first),
            ms_to_rfc3339(last)
        )
    );
    assert_eq!(
        validated(&store, &case),
        "market: binance_linear BTCUSDT 1m\ncandles: 12\nissues: 0\n"
    );
    // Spot's market of the same name holds none of them.
    quantforge(&store)
        .args(["data", "validate", "--symbol", "BTCUSDT"])
        .assert()
        .success()
        .stdout("market: binance_spot BTCUSDT 1m\ncandles: 0\nissues: 0\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn data_sync_follows_an_inverse_contracts_stream_and_says_what_its_volume_counts() {
    let case = case_of("inverse", "ws");
    let (store, printed) = synced(&case, &["--follow", "--transport", "ws"]).await;
    let described = &case.describes;
    assert!(
        printed.starts_with(&format!(
            "instrument: {}\nsettle: {}\nprice_unit: {}\nvolume_unit: {}\ncandles_end: none\n",
            described.instrument, described.settle, described.price_unit, described.volume_unit
        )),
        "{printed}"
    );
    assert!(
        described.volume_unit.starts_with("contracts of "),
        "{printed}"
    );
    let last = ms_to_rfc3339(case.runs[0].config.end_ms);
    assert!(
        printed.contains(&format!("last_open_time: {last}\n")),
        "{printed}"
    );
    assert_eq!(
        validated(&store, &case),
        format!(
            "market: binance_inverse {} 1m\ncandles: 12\nissues: 0\n",
            case.symbol
        )
    );
}
