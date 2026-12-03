//! `quantforge trade` — run or manually close the strategy bot.

use super::context::AppContext;
use anyhow::Result;
use clap::Subcommand;

mod close;
mod run;
mod session;

use close::{TradeCloseArgs, handle_trade_close};
use run::{TradeRunArgs, handle_trade_run};

pub(crate) use run::refuse_stray_python;

#[derive(Subcommand, Debug)]
pub(crate) enum TradeCommand {
    /// Run the polling strategy bot against stored live candles.
    Run(TradeRunArgs),

    /// Close the bot-managed position with a market sell.
    Close(TradeCloseArgs),
}

impl TradeCommand {
    /// Whether it can send an order, and so records what must survive.
    pub(crate) fn is_live(&self) -> bool {
        match self {
            Self::Run(args) => args.is_live(),
            Self::Close(_) => true,
        }
    }

    /// Refuses, before anything is opened, a run it cannot start: a Python
    /// strategy in live mode, or one with no interpreter to run in.
    pub(crate) fn check(&self) -> Result<()> {
        match self {
            Self::Run(args) => args.check(),
            Self::Close(_) => Ok(()),
        }
    }
}

pub(crate) async fn dispatch(ctx: &AppContext, command: TradeCommand) -> Result<()> {
    match command {
        TradeCommand::Run(args) => handle_trade_run(ctx, args).await,
        TradeCommand::Close(args) => handle_trade_close(ctx, args).await,
    }
}
