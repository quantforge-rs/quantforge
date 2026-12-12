//! The strategy the crate's tests share: a double, which is compiled into
//! no build but a test's. The integration tests that need a strategy include
//! this file, and so does the program that stands in for a Python worker
//! (`tests/e2e/stand_in/`), so that all of them drive the same one. A test
//! of what an engine hands a strategy keeps one of its own, which notes it.
//! It imports what it needs through the crate root, which is the library's
//! here and the test's own there.

use std::collections::BTreeSet;

use crate::{Candle, Strategy, StrategyContext, StrategyError, TargetPosition};

/// Asks for the position on the bars a test numbers, counted from 1 as it
/// is handed them, a warm-up's among them, and decides nothing on any
/// other. It reads no price: what it trades is written in the test that
/// drives it, and what comes of it is the engine's work alone.
#[derive(Clone, Debug, Default)]
pub(crate) struct OnBars {
    long: BTreeSet<usize>,
    flat: BTreeSet<usize>,
    /// The bar its callback fails on, if it fails.
    pub(crate) fails_on: Option<usize>,
    /// The callbacks it was asked, in order: `start`, `bar` or `finish`.
    pub(crate) asked: Vec<&'static str>,
    bars: usize,
}

impl OnBars {
    /// Asks to be long on the bars `long` numbers, and flat on those `flat`
    /// does.
    pub(crate) fn new(
        long: impl IntoIterator<Item = usize>,
        flat: impl IntoIterator<Item = usize>,
    ) -> Self {
        Self {
            long: long.into_iter().collect(),
            flat: flat.into_iter().collect(),
            ..Self::default()
        }
    }
}

impl Strategy for OnBars {
    fn name(&self) -> &str {
        "on_bars"
    }

    fn on_start(&mut self, _ctx: &StrategyContext) -> Result<(), StrategyError> {
        self.asked.push("start");
        Ok(())
    }

    fn on_bar(
        &mut self,
        _ctx: &StrategyContext,
        _bar: &Candle,
    ) -> Result<Option<TargetPosition>, StrategyError> {
        self.asked.push("bar");
        self.bars += 1;
        if self.fails_on == Some(self.bars) {
            return Err(StrategyError::msg(format!("failed on bar {}", self.bars)));
        }
        if self.long.contains(&self.bars) {
            return Ok(Some(TargetPosition::LongAllIn));
        }
        if self.flat.contains(&self.bars) {
            return Ok(Some(TargetPosition::Flat));
        }
        Ok(None)
    }

    fn on_finish(&mut self, _ctx: &StrategyContext) -> Result<(), StrategyError> {
        self.asked.push("finish");
        Ok(())
    }
}
