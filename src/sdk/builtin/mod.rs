//! Strategies that ship with the crate, and the [`BuiltInStrategyConfig`]
//! that names and constructs one. [`SmaCrossStrategy`] is the only entry
//! today, and its module is private.
//!
//! Self-contained on purpose: nothing outside this directory reaches into a
//! built-in strategy's internals, so the whole namespace can be extended or
//! removed as one unit.

mod sma_cross;

use super::{Strategy, StrategyError};
use crate::model::RunStrategy;
use serde::{Deserialize, Serialize};

pub use sma_cross::SmaCrossStrategy;

/// Serializable selection of a strategy that ships with the crate.
///
/// Its serialized form is a storage contract, not just an API one: the
/// variant name is recorded as a run's `strategy_name` and the whole value
/// as its `strategy_config` (`{"kind":"sma_cross","fast":..,"slow":..}`),
/// which a resume compares against the configuration the run started with
/// (see `crate::engine::live`). Renaming the type, the variant, or the
/// fields, or dropping the `serde` attributes, breaks every stored run —
/// and there are no migrations.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BuiltInStrategyConfig {
    SmaCross { fast: usize, slow: usize },
}

impl BuiltInStrategyConfig {
    pub fn strategy_name(&self) -> &'static str {
        match self {
            Self::SmaCross { .. } => "sma_cross",
        }
    }

    pub fn build(&self) -> Result<Box<dyn Strategy>, StrategyError> {
        match self {
            Self::SmaCross { fast, slow } => Ok(Box::new(SmaCrossStrategy::new(*fast, *slow)?)),
        }
    }

    /// What a run records of this strategy: its name, and this value as its
    /// configuration, in the serialized form above.
    pub fn run_strategy(&self) -> Result<RunStrategy, StrategyError> {
        let config = serde_json::to_value(self).map_err(|err| {
            StrategyError::msg(format!("failed to serialize strategy config: {err}"))
        })?;
        Ok(RunStrategy {
            name: self.strategy_name().to_string(),
            config,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The recorded form is what stored runs are resumed by: a change here
    // strands them.
    #[test]
    fn a_built_in_strategy_is_recorded_by_its_name_with_its_windows() {
        let recorded = BuiltInStrategyConfig::SmaCross { fast: 20, slow: 50 }
            .run_strategy()
            .expect("a record");
        assert_eq!(recorded.name, "sma_cross");
        assert_eq!(
            recorded.config.to_string(),
            r#"{"fast":20,"kind":"sma_cross","slow":50}"#
        );
    }
}
