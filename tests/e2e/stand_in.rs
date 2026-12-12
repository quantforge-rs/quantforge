//! A Python strategy's run where there is no Python: what `--python`,
//! `--strategy`, `--entry` and `--params` are given in the tests that run
//! one to its end. The interpreter is a program of the crate's own
//! (`stand_in/worker.rs`), which the binary cannot tell from an
//! environment's that holds `quantforge-py`, and the strategy a file beside
//! it (`stand_in/on_bars.py`), whose parameters say on which bars it
//! trades: what comes of them is the binary's, the engine's and the store's
//! work.
//!
//! A real interpreter runs a strategy from these same commands in the
//! Python package's suite (`quantforge-py/tests/test_cli_backtest.py` and
//! `test_cli_trade.py`), [`FILE`] among them.

use std::path::{Path, PathBuf};

/// The strategy's file.
pub const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/e2e/stand_in/on_bars.py");

/// The strategy's entry, which is the name its runs are recorded under.
pub const ENTRY: &str = "on_bars.py:OnBars";

/// What names that strategy to the commands that look a run of it up.
pub const NAMED: [&str; 2] = ["--entry", ENTRY];

/// The interpreter: the stand-in, which cargo builds beside the binary
/// under test.
pub fn python() -> String {
    const NAME: &str = "stand-in-worker";
    let built = Path::new(env!("CARGO_BIN_EXE_quantforge"))
        .parent()
        .expect("the binary's directory")
        .join("examples");
    let path: PathBuf = built.join(format!("{NAME}{}", std::env::consts::EXE_SUFFIX));
    assert!(
        path.is_file(),
        "no stand-in for a Python interpreter at {}: a whole `cargo test` builds it, and for \
         one test target alone `cargo build --example {NAME}` does, with the same features",
        path.display()
    );
    path.to_str().expect("a path").to_string()
}

/// The flags of a strategy that is long from the bars `long` numbers and
/// flat from those `flat` does, counted from 1 as it is handed them, a
/// run's warm-up among them, with the interpreter that runs it here.
pub fn strategy(long: &[usize], flat: &[usize]) -> Vec<String> {
    with_params(&params(long, flat))
}

/// The same with the parameters `params`, as `--params` takes them.
pub fn with_params(params: &str) -> Vec<String> {
    let mut flags = bundle(params);
    flags.extend(["--python".to_string(), python()]);
    flags
}

/// The strategy's own flags, without an interpreter: what a run on a server
/// takes.
pub fn bundle(params: &str) -> Vec<String> {
    ["--strategy", FILE, "--entry", ENTRY, "--params", params]
        .map(String::from)
        .to_vec()
}

/// The parameters that number those bars.
pub fn params(long: &[usize], flat: &[usize]) -> String {
    format!("long={long:?}, flat={flat:?}")
}
