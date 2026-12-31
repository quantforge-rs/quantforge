//! `--data-source`: another QuantForge instance's server as where a
//! command's bars come from, in the exchange's place, for `trade run` and
//! `data sync` alike. The flag, or `QF_DATA_SOURCE` where it is left out,
//! names the server's URL, which is checked before anything is opened and
//! asked nothing until every other flag is parsed and, for a live run, its
//! gates are passed.
//!
//! A server serves bars and nothing else of an exchange, and is sent no
//! order and no credential of the exchange's: a run still reads its
//! market's rules from the exchange `--base-url` names and trades there,
//! with the credentials of its own command, and the store stays the
//! command's own. What the server is sent of the command is its token,
//! where `--data-source-token` or `QF_DATA_SOURCE_TOKEN` gives one: with
//! every request, as `Authorization: Bearer`, and in the hello of a session
//! of its stream. It is a token of its own, and never `--remote-token`'s:
//! what a backtest's server is sent goes to no other.
//! A user and a password in the URL itself are the server's own, as of a
//! proxy before it, and go with every request as HTTP Basic
//! authentication: a URL that would send them, or the token, in clear text
//! is refused with the others ([`DataSourceArgs::url`]), and the client
//! follows no redirect with them, and uses no proxy over `http`.
//!
//! A server does not say which of an exchange's systems its bars came from,
//! so a store bound to an environment cannot hold them to it. That they are
//! that environment's is the operator's to see to, which a command says
//! where its store is bound ([`warn_unchecked`]). A server that stores no
//! bars of the market yet is said to as well ([`connect`]): a command reads
//! none from it until it does, and would otherwise wait without a word.

use std::fmt;
use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use clap::Args;
use quantforge::net::client::{
    ClientError, RemoteClient, credentials_in_clear, server_url, token_goes,
};
use quantforge::net::source::RemoteMarketDataSource;
use quantforge::protocol::ErrorCode;
use quantforge::protocol::stream::AuthToken;
use quantforge::{ExchangeId, MarketDataConnector, MarketId};
use tracing::warn;
use url::Url;

use super::context::{AppContext, display_url};

/// `--data-source` and `--data-source-token`, for the commands that read a
/// market's bars.
#[derive(Args)]
pub(crate) struct DataSourceArgs {
    /// QuantForge server to read the market's bars from in the exchange's
    /// place, such as http://127.0.0.1:9600; a run's trading rules and a
    /// live run's orders stay with the exchange
    // Read as text and checked by hand: a URL can carry a password, and
    // clap's error for a value it refuses repeats the value.
    #[arg(
        long,
        env = "QF_DATA_SOURCE",
        hide_env_values = true,
        value_name = "URL"
    )]
    data_source: Option<String>,

    /// Token sent to the --data-source server with every request, as
    /// `Authorization: Bearer`, and in the hello of a session of its
    /// stream, only over https or to this machine; unread without
    /// --data-source. Prefer QF_DATA_SOURCE_TOKEN: command-line values can
    /// land in shell history and process listings
    #[arg(
        long,
        env = "QF_DATA_SOURCE_TOKEN",
        hide_env_values = true,
        value_name = "TOKEN"
    )]
    data_source_token: Option<String>,
}

/// Shows only whether a server is named, and a token given: the URL can
/// carry a password.
impl fmt::Debug for DataSourceArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shown = |value: &Option<String>| value.as_ref().map(|_| "<redacted>");
        f.debug_struct("DataSourceArgs")
            .field("data_source", &shown(&self.data_source))
            .field("data_source_token", &shown(&self.data_source_token))
            .finish()
    }
}

impl DataSourceArgs {
    /// Whether the command reads its bars from a server.
    pub(crate) fn is_named(&self) -> bool {
        self.data_source.is_some()
    }

    /// The server's URL, where one is named. One that is no server's URL
    /// is refused without being repeated, an empty one among them: a
    /// variable that is set and empty never leaves the exchange's own bars
    /// in charge. So is one whose user or password would go with every
    /// request in clear text: over `http`, to another machine than this.
    /// A token that would go so is refused too, and one that cannot travel
    /// in a header, neither repeated.
    pub(crate) fn url(&self) -> Result<Option<Url>> {
        let Some(text) = self.data_source.as_deref() else {
            return Ok(None);
        };
        let url = server_url(text).map_err(|error| anyhow!("--data-source: {error}"))?;
        if credentials_in_clear(&url) {
            bail!(
                "--data-source: a server's URL carries a user or a password only over https, or \
                 over http to this machine: they would go with every request in clear text"
            );
        }
        if let Some(token) = self.token() {
            token_goes(&url, &token).map_err(|error| anyhow!("--data-source-token: {error}"))?;
        }
        Ok(Some(url))
    }

    /// The token the server is sent, if one was given; an empty one counts
    /// as none, and never falls back to the variable, as `--remote-token`
    /// reads its own.
    pub(crate) fn token(&self) -> Option<AuthToken> {
        self.data_source_token
            .as_deref()
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(AuthToken::new)
    }
}

/// What a live run's preview and question say of the bars it would trade
/// on, after `on` or by itself.
pub(crate) fn described(url: &Url) -> String {
    format!(
        "bars from the QuantForge server at {}, which nothing checks against the exchange's",
        display_url(url)
    )
}

/// Says, where the store is bound to an environment, that nothing holds
/// the bars of the server at `url` to it.
pub(crate) fn warn_unchecked(ctx: &AppContext, url: &Url) {
    let Some(environment) = ctx.identity.environment else {
        return;
    };
    warn!(
        data_source = %display_url(url),
        %environment,
        "the store is bound to {environment}, and a QuantForge server does not say which of the \
         exchange's systems its bars came from: nothing checks that the bars read from it are \
         {environment}'s, so make sure the server takes them in from there"
    );
}

/// Connects to the server at `url`, with `token` where the command has
/// one, and says which one answered, and where it stores no bars of
/// `market` yet.
pub(crate) async fn connect(
    url: Url,
    token: Option<AuthToken>,
    market: &MarketId,
) -> Result<RemoteClient> {
    let client = RemoteClient::connect(url, token).await.map_err(reach)?;
    println!(
        "data_source: {} (QuantForge {}, protocol {})",
        client.url(),
        client.release(),
        client.version().path_segment()
    );
    let (venue, category) = (market.exchange.venue(), market.exchange.category());
    let index = client.markets().await.map_err(reach)?;
    let stored = index.markets.iter().any(|entry| {
        entry.exchange == venue.as_str()
            && entry.category == category.as_str()
            && entry.symbol == market.symbol.as_str()
            && entry.interval == market.interval.as_str()
    });
    if !stored {
        warn!(
            data_source = %client.url(),
            "the server stores no bars of {} {} {} {} yet, so none is read from it until it \
             does: have it take the market in with `serve run --ingest`, or sync the market into \
             its store",
            venue.as_str(),
            category.as_str(),
            market.symbol.as_str(),
            market.interval.as_str()
        );
    }
    Ok(client)
}

/// The bars of `line` as the server `client` is connected to stores them,
/// with what a server does not serve read from `venue`, the exchange's own
/// market data: a run's source.
pub(crate) fn beside(
    client: RemoteClient,
    line: ExchangeId,
    venue: &Arc<dyn MarketDataConnector>,
) -> Result<RemoteMarketDataSource> {
    Ok(RemoteMarketDataSource::new(client, line).beside(Arc::clone(venue))?)
}

/// A client failure, with what to check where the server was not reached,
/// or did not know the command's token.
fn reach(error: ClientError) -> anyhow::Error {
    match error {
        ClientError::Unreachable { .. } => {
            anyhow!("{error}; check --data-source, and that `quantforge serve run` listens there")
        }
        refused if refused.code() == Some(ErrorCode::Unauthorized) => anyhow!(
            "{refused}; give the server's token with --data-source-token or \
             QF_DATA_SOURCE_TOKEN"
        ),
        other => anyhow!(other),
    }
}

#[cfg(test)]
mod tests;
