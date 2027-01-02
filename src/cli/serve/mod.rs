//! `quantforge serve` — the server other QuantForge instances connect to.

use super::context::AppContext;
use anyhow::Result;
use clap::Subcommand;

mod access;
mod ingest;
mod limits;
mod metrics;
mod run;
mod workers;

use run::{ServeRunArgs, handle_serve_run};

#[derive(Subcommand, Debug)]
pub(crate) enum ServeCommand {
    /// Answer HTTP requests until Ctrl-C or SIGTERM, then finish the ones in progress.
    Run(ServeRunArgs),
}

impl ServeCommand {
    /// Refuses settings that name what is not there, before the store is
    /// opened.
    pub(crate) fn check(&self) -> Result<()> {
        match self {
            Self::Run(args) => args.check(),
        }
    }
}

pub(crate) async fn dispatch(ctx: &AppContext, command: ServeCommand) -> Result<()> {
    match command {
        ServeCommand::Run(args) => {
            // The base URL is Spot's, so only a server that takes Spot in
            // is held to it, as a sync is: a futures line reads the store's
            // environment itself, and a server that takes nothing in asks
            // no exchange anything.
            if args.ingests_spot() {
                ctx.verify_environment()?;
            }
            handle_serve_run(ctx, args).await
        }
    }
}
