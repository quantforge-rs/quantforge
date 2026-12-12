//! Strategy SDK: the boundary a strategy is written against. The work is
//! split across sibling modules: [`strategy`] owns the [`Strategy`] trait
//! and the plain-data [`StrategyContext`] snapshot it is called with, and
//! [`indicators`] holds the reusable indicator math. No strategy ships
//! with the crate: the command line runs the ones its users write in
//! Python, which answer through the same trait from a worker process.
//! [`StrategyError`] stays here: both report failures through it.

pub mod indicators;
pub mod strategy;

use thiserror::Error;

pub use indicators::{Indicator, Sma};
pub use strategy::{Strategy, StrategyContext};

/// Error reported across the strategy boundary: by a [`Strategy`] callback,
/// and by the indicator constructors a strategy is built from.
///
/// Deliberately a plain message string: a foreign strategy implementation
/// (for example a Python strategy behind an FFI boundary) can produce it
/// without constructing any Rust-only error type.
#[derive(Error, Debug)]
pub enum StrategyError {
    #[error("{0}")]
    Message(String),
}

impl StrategyError {
    pub fn msg(message: impl Into<String>) -> Self {
        Self::Message(message.into())
    }
}

#[cfg(test)]
pub(crate) mod double;
