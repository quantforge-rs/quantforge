//! Bot-run state: the desired and actual position, execution mode, run
//! status, the realized-trade record, and the journalled run snapshot that
//! `state_json` round-trips.

use super::{MarketId, Symbol, TimestampMs, VenueOrderId};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TargetPosition {
    Flat,
    LongAllIn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExecutionMode {
    DryRun,
    Live,
}

impl ExecutionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DryRun => "dry_run",
            Self::Live => "live",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunStatus {
    Starting,
    Running,
    Stopped,
    Failed,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
        }
    }
}

/// One closed round trip of a candle strategy on Spot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClosedTrade {
    pub symbol: Symbol,
    pub entry_time_ms: TimestampMs,
    pub exit_time_ms: TimestampMs,
    pub entry_price: Decimal,
    pub exit_price: Decimal,
    pub qty: Decimal,
    /// The trade's PnL in the quote asset, which means two things. In a
    /// backtest it is the change in cash, so both fees are already
    /// deducted; in live trading it is `(exit − entry) × qty`, before fees.
    /// Futures PnL never comes from here: it is
    /// [`RealizedPnl`](super::futures::RealizedPnl), which keeps gross,
    /// fees, funding and net apart.
    pub gross_quote_pnl: Decimal,
    pub entry_order_id: Option<VenueOrderId>,
    pub exit_order_id: Option<VenueOrderId>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PositionState {
    pub qty: Decimal,
    pub entry_price: Option<Decimal>,
    pub entry_time_ms: Option<TimestampMs>,
    pub entry_order_id: Option<VenueOrderId>,
}

impl PositionState {
    pub fn flat() -> Self {
        Self {
            qty: Decimal::ZERO,
            entry_price: None,
            entry_time_ms: None,
            entry_order_id: None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.qty > Decimal::ZERO
    }
}

/// The strategy a run is recorded with: the name the run is found by,
/// [`BotRunState::strategy_name`], and the configuration a resumed run must
/// have been recorded with, [`BotRunState::strategy_config`]. An engine
/// drives whatever strategy it is handed; this is what it writes of it.
///
/// Both are a storage contract: a run resumes only under the name and the
/// configuration it was recorded with, value for value, so a change of
/// either's form strands every stored run.
#[derive(Clone, Debug, PartialEq)]
pub struct RunStrategy {
    pub name: String,
    pub config: serde_json::Value,
}

impl RunStrategy {
    /// A Python strategy bundle: named by its entry, as
    /// `sma_cross.py:SmaCross`, and configured by that entry, its
    /// parameters and its code hash, the SHA-256 of every file it holds,
    /// its manifest among them. As `state_json` holds it:
    ///
    /// ```text
    /// {"code_hash":"sha256:…","entry":"sma_cross.py:SmaCross","kind":"python","params":{"fast":20,"slow":50}}
    /// ```
    ///
    /// So a run is resumed only by the bundle that started it: other code
    /// or other parameters are another configuration.
    pub fn python_bundle(
        entry: &str,
        code_hash: &str,
        params: serde_json::Map<String, serde_json::Value>,
    ) -> Self {
        Self {
            name: entry.to_string(),
            config: serde_json::json!({
                "kind": "python",
                "entry": entry,
                "params": params,
                "code_hash": code_hash,
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BotRunState {
    pub run_id: String,
    pub market: MarketId,
    pub strategy_name: String,
    pub strategy_config: serde_json::Value,
    pub execution_mode: ExecutionMode,
    pub status: RunStatus,
    pub last_processed_open_time_ms: Option<TimestampMs>,
    pub started_at_ms: TimestampMs,
    pub updated_at_ms: TimestampMs,
    pub stopped_at_ms: Option<TimestampMs>,
    pub last_error: Option<String>,
    pub position: PositionState,
}

#[cfg(test)]
mod tests {
    use super::*;

    // `execution_mode` is part of a run's identity: state_json without it is
    // from an unsupported schema generation and must fail to load, never
    // default to a mode.
    #[test]
    fn bot_run_state_without_execution_mode_field_is_rejected() {
        let json = serde_json::json!({
            "run_id": "run-legacy",
            "market": {"exchange": "BinanceSpot", "symbol": "BTCUSDT", "interval": "M1"},
            "strategy_name": "sma_cross",
            "strategy_config": {"kind": "sma_cross", "fast": 20, "slow": 50},
            "status": "Running",
            "last_processed_open_time_ms": null,
            "started_at_ms": 0,
            "updated_at_ms": 0,
            "stopped_at_ms": null,
            "last_error": null,
            "position": {"qty": "0", "entry_price": null, "entry_time_ms": null, "entry_order_id": null}
        });
        let error = serde_json::from_value::<BotRunState>(json)
            .expect_err("state without execution_mode must not load");
        assert!(error.to_string().contains("execution_mode"), "got {error}");
    }

    // What a run records of a Python bundle is a storage contract: the text
    // below is what `state_json` holds of it, and what a resume compares.
    #[test]
    fn a_python_bundle_is_recorded_by_its_entry_with_its_params_and_code_hash() {
        let mut params = serde_json::Map::new();
        params.insert("slow".to_string(), 50.into());
        params.insert("fast".to_string(), 20.into());
        let hash = format!("sha256:{}", "ab".repeat(32));
        let recorded = RunStrategy::python_bundle("sma_cross.py:SmaCross", &hash, params.clone());
        assert_eq!(recorded.name, "sma_cross.py:SmaCross");
        assert_eq!(
            recorded.config.to_string(),
            format!(
                r#"{{"code_hash":"{hash}","entry":"sma_cross.py:SmaCross","kind":"python","params":{{"fast":20,"slow":50}}}}"#
            )
        );
        // Other code under the same entry and parameters is another
        // configuration, and so are other parameters.
        let other_code = format!("sha256:{}", "cd".repeat(32));
        assert_ne!(
            RunStrategy::python_bundle("sma_cross.py:SmaCross", &other_code, params.clone()).config,
            recorded.config
        );
        assert_ne!(
            RunStrategy::python_bundle("sma_cross.py:SmaCross", &hash, serde_json::Map::new())
                .config,
            recorded.config
        );
    }
}
