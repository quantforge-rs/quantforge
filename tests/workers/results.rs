//! A backtest run in a real worker: the rows it sends its server become
//! exactly the three files a run of the same engine writes in this process,
//! however many frames they took, and a backtest that cannot run fails its
//! job in words a client can act on.

use quantforge::protocol::ErrorCode;
use quantforge::protocol::results::{Metrics, decode_equity, decode_trades};
use quantforge::server::{BacktestOutput, ResultFile, WorkerOutcome};
use quantforge::{BacktestConfig, BacktestEngine, Candle, ExchangeId, Interval, MarketId, Symbol};
use rust_decimal::Decimal;

use crate::double::OnBars;
use crate::support::{Pool, candles, failure, input, roomy};

/// The bars a strategy asks to be long on, and the bars it asks to be flat
/// on, each counted from 1 as it is handed them.
pub(crate) type Bars = (Vec<usize>, Vec<usize>);

/// Twelve trades of twelve bars each, one every twenty bars from the third
/// on: every one closed within 235 bars.
pub(crate) fn twelve_trades() -> Bars {
    let every_twenty = |from: usize| (from..).step_by(20).take(12).collect();
    (every_twenty(3), every_twenty(15))
}

/// The parameters of a `backtest` job whose strategy decides on `bars`.
pub(crate) fn backtest((long, flat): &Bars) -> String {
    format!("workload = \"backtest\"\nlong = {long:?}\nflat = {flat:?}")
}

/// What the strategy that decides on `bars` answers on `candles` in this
/// process, under the settings every job here submits, as the three files
/// it is written as.
pub(crate) fn local_files(candles: &[Candle], (long, flat): &Bars) -> Vec<ResultFile> {
    let market = MarketId::new(
        ExchangeId::BinanceSpot,
        Symbol::new("BTCUSDT").expect("a symbol"),
        Interval::M1,
    );
    let mut strategy = OnBars::new(long.iter().copied(), flat.iter().copied());
    let result = BacktestEngine::new(BacktestConfig {
        initial_cash: Decimal::from(10_000),
        fee_bps: Decimal::from(10),
        close_out_at_end: true,
    })
    .run(&market, candles, &mut strategy)
    .expect("a backtest");
    BacktestOutput::of(&result).files().expect("the files")
}

fn succeeded(outcome: WorkerOutcome) -> Vec<ResultFile> {
    match outcome {
        WorkerOutcome::Succeeded(files) => files,
        other => panic!("a succeeded job, not {other:?}"),
    }
}

#[test]
fn a_backtest_in_a_worker_answers_the_files_a_local_run_writes() {
    let pool = Pool::start(1, roomy());
    // More bars than one frame of rows carries, so the curve comes in three.
    let stored = candles(25_000);
    let bars = twelve_trades();
    let expected = local_files(&stored, &bars);
    let files = succeeded(pool.run(input(&backtest(&bars), stored.clone())).outcome);
    let names: Vec<&str> = files
        .iter()
        .map(|file| file.reference.name.as_str())
        .collect();
    assert_eq!(names, ["metrics", "trades", "equity"]);
    for (file, local) in files.iter().zip(&expected) {
        assert_eq!(file.reference, local.reference, "{}", local.reference.name);
        assert!(file.bytes == local.bytes, "{}", local.reference.name);
    }
    let metrics = Metrics::decode(&files[0].bytes).expect("the metrics");
    let trades = decode_trades(&files[1].bytes).expect("the trades");
    let curve = decode_equity(&files[2].bytes).expect("the curve");
    assert_eq!(trades.len(), 12, "the fixture trades");
    assert_eq!(
        metrics.trade_count,
        u64::try_from(trades.len()).expect("a count")
    );
    assert_eq!(curve.len(), stored.len());

    // Other decisions are another result, from a fresh worker.
    let bars = (vec![5, 20_000], vec![10_000]);
    let slower = succeeded(pool.run(input(&backtest(&bars), stored.clone())).outcome);
    assert_ne!(slower[1].reference.hash, files[1].reference.hash);
    for (file, local) in slower.iter().zip(&local_files(&stored, &bars)) {
        assert_eq!(file.reference, local.reference, "{}", local.reference.name);
    }
}

#[test]
fn a_backtest_of_one_bar_has_a_curve_of_one_row_and_no_trades() {
    let pool = Pool::start(1, roomy());
    let stored = candles(1);
    // It asks for the position on the one bar, and no bar comes to fill at.
    let bars = (vec![1], vec![]);
    let files = succeeded(pool.run(input(&backtest(&bars), stored.clone())).outcome);
    assert!(
        decode_trades(&files[1].bytes)
            .expect("the trades")
            .is_empty()
    );
    assert_eq!(decode_equity(&files[2].bytes).expect("the curve").len(), 1);
    for (file, local) in files.iter().zip(&local_files(&stored, &bars)) {
        assert_eq!(file.reference, local.reference);
    }
}

#[test]
fn a_backtest_that_cannot_run_fails_its_job_as_the_requests_fault() {
    let pool = Pool::start(1, roomy());
    // Parameters its strategy does not take, and a strategy that fails on
    // a bar: its bundle's fault either way, and said as it words it.
    for (params, said) in [
        (
            "unbuilt = \"fast window must be smaller than slow window\"",
            "the strategy cannot be built: fast window must be smaller than slow window",
        ),
        (
            "long = [2]\nfail_at = 4\nmessage = \"ZeroDivisionError: division by zero\"",
            "the strategy failed: ZeroDivisionError: division by zero",
        ),
    ] {
        let params = format!("workload = \"backtest\"\n{params}");
        let (code, message) = failure(&pool.run(input(&params, candles(10))));
        assert_eq!(code, ErrorCode::InvalidRequest, "{params}");
        assert_eq!(message, said);
    }

    // A futures series: a candle strategy runs on Spot only, and the engine
    // refuses the job's market before the strategy is called.
    for category in ["linear", "inverse"] {
        let mut job = input(r#"workload = "backtest""#, candles(10));
        job.submission.data.category = Some(category.to_string());
        let line = format!("{}_{category}", job.submission.data.exchange);
        let (code, message) = failure(&pool.run(job));
        assert_eq!(code, ErrorCode::InvalidRequest, "{category}");
        assert_eq!(
            message,
            format!(
                "candle strategies run on spot markets only, and {line} trades {category} futures"
            )
        );
    }
}
