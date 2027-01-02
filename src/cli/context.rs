//! Shared per-invocation construction: tracing, the store the storage
//! settings select, opened through the library's store factory, and the
//! selected exchange's connectors, built through its registry — once, from
//! the parsed [`Cli`], and handed to the handlers — plus the
//! interactive-session and confirmation helpers.

use super::store::StoreCommand;
use super::{Cli, Command};
use anyhow::{Context, Result, anyhow, bail};
use quantforge::exchange;
use quantforge::{
    AnyStore, ApiCredentials, ConnectorConfig, Durability, ExchangeConnectors, ExchangeId,
    ExecutionMode, OrderIdentity, OrderSubject, RunIdentity, Side, SignedConnectors,
    StorageConfigError, StorageSettings, StoreControl, StoreFactory, StoreIdentity, StoreOpenError,
    StoreOwner, Symbol, TransferRecord, TransferSnapshot, TransferState, VenueAccountId,
    describe_environment, ms_to_rfc3339,
};
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use tracing::{Level, Metadata, info, warn};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::{Directive, filter_fn};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use url::Url;

/// Appended to every missing-credentials error so it names both ways to
/// supply them.
const CREDENTIALS_REMEDY: &str =
    "pass --api-key and --api-secret, or set QF_API_KEY and QF_API_SECRET";

/// Logged when a credential came from the command line of an interactive
/// session. It never includes the value itself.
const SHELL_HISTORY_WARNING: &str = "an API credential was passed on the command line; a \
     literally typed value may be saved in shell history, and command-line values are visible \
     in process listings while quantforge runs; prefer QF_API_KEY/QF_API_SECRET";

/// The same warning for a PostgreSQL URL that carries a password.
const URL_SHELL_HISTORY_WARNING: &str = "a PostgreSQL URL with a password was passed on the \
     command line; a literally typed value may be saved in shell history, and command-line \
     values are visible in process listings while quantforge runs; prefer QF_POSTGRES_URL";

/// Everything a command handler needs, constructed once per invocation.
#[derive(Debug)]
pub(crate) struct AppContext {
    pub(crate) store: AnyStore,
    /// The selection `store` was opened from: which backend, and where.
    pub(crate) storage: StorageSettings,
    /// What the store knows about itself after `init` brought it to the
    /// current schema: its ID, environment and activation.
    pub(crate) identity: StoreIdentity,
    /// The copy of another store this one holds, if it is a transfer's
    /// target (`data migrate`).
    pub(crate) transfer: Option<TransferRecord>,
    pub(crate) base_url: Url,
    /// Whether `base_url` was named, by `--base-url` or its variable.
    pub(crate) base_url_named: bool,
    pub(crate) exchange: ExchangeConnectors,
    credentials: Option<ApiCredentials>,
}

impl AppContext {
    /// Build the context in startup order: tracing first (so the credential
    /// and store warnings can be emitted), then the storage settings and the
    /// base URL, which are validated before anything is created, then the
    /// store, then the connectors.
    pub(crate) fn init(cli: &Cli) -> Result<Self> {
        init_tracing(&cli.log_level)?;
        if cli.credentials.on_command_line && is_interactive() {
            warn!("{SHELL_HISTORY_WARNING}");
        }
        if cli.storage.password_on_command_line() && is_interactive() {
            warn!("{URL_SHELL_HISTORY_WARNING}");
        }

        let owner = match cli.command {
            Command::Serve { .. } => StoreOwner::Server,
            _ => StoreOwner::Command,
        };
        // A command that records the orders it sends opens a store whose
        // every connection is checked: a live run, a close, a replacement;
        // any other can run on a weaker one, and warns below.
        let mut request = cli.storage.request();
        request.durability = Some(match &cli.command {
            Command::Trade { command } if command.is_live() => Durability::Enforced,
            Command::Monitor { command } if command.records_orders() => Durability::Enforced,
            _ => Durability::Reported,
        });
        let storage = StorageSettings::resolve(request, owner).map_err(storage_refusal)?;
        if let Command::Data { command } = &cli.command {
            command.check(&storage)?;
        }
        if let Command::Serve { command } = &cli.command {
            command.check()?;
        }
        if let Command::Backtest(args) = &cli.command {
            args.check()?;
        }
        if let Command::Trade { command } = &cli.command {
            command.check()?;
        }

        // Without a flag or variable, the exchange's own production
        // endpoint, as its registry entry names it.
        let base_url = match &cli.base_url {
            Some(raw) => Url::parse(raw).context("failed to parse --base-url")?,
            None => {
                let default = exchange::default_base_url(cli.exchange)
                    .context("the selected exchange has no adapter")?;
                Url::parse(default).context("failed to parse the exchange's default base URL")?
            }
        };

        info!(%storage, "using storage");
        // Only a SQLite file can be created by opening it; PostgreSQL warns
        // for itself when it finds an empty database.
        let created = match &storage {
            StorageSettings::Sqlite(sqlite) => (!sqlite.path.exists()).then_some(&sqlite.path),
            _ => None,
        };
        let store = StoreFactory::builtin()
            .open(&storage)
            .map_err(|error| match error {
                StoreOpenError::Storage(error) => anyhow!(error).context(format!(
                    "failed to initialize {} store at {}",
                    storage.backend(),
                    storage.location()
                )),
                StoreOpenError::Config(error) => storage_refusal(error),
                other => anyhow!(other),
            })?;
        let identity = store
            .store_identity()
            .context("failed to read the store's identity")?;
        let transfer = match store.transfer_target() {
            Some(target) => target
                .transfer_record()
                .context("failed to read the store's transfer record")?,
            None => None,
        };
        if let Some(record) = &transfer
            && record.state == TransferState::Copying
            && !opens_an_unfinished_copy(&cli.command)
        {
            bail!(
                "store {} holds an unfinished copy of store {}, begun {}; finish it with \
                     `quantforge data migrate --from <the source>` before using it, or use \
                     another PostgreSQL database",
                identity.store_id,
                record.source_store_id,
                ms_to_rfc3339(record.started_at_ms)
            );
        }
        let durability = store
            .durability()
            .context("failed to read the store's commit settings")?;
        if let Some(problem) = durability.problem() {
            warn!(
                %problem,
                "this store's commits may not survive a crash, and live trading refuses it"
            );
        }
        if let Some(path) = created {
            warn!(
                db_path = %path.display(),
                "database did not exist and was created empty; if you expected existing data \
                 (run state, candles), check the --db path or QF_DB"
            );
        }

        info!(
            exchange = exchange::name(cli.exchange),
            base_url = %display_url(&base_url),
            "using exchange base URL"
        );
        let credentials = ApiCredentials::resolve(
            cli.credentials.api_key.clone(),
            cli.credentials.api_secret.clone(),
        );
        let exchange = exchange::connect(
            cli.exchange,
            ConnectorConfig {
                base_url: base_url.clone(),
                credentials: credentials.clone(),
            },
        )
        .context("failed to build the exchange connectors")?;

        Ok(Self {
            store,
            storage,
            identity,
            transfer,
            base_url,
            base_url_named: cli.base_url.is_some(),
            exchange,
            credentials,
        })
    }

    /// A store bound to an environment is used only with connectors that
    /// reach it: mainnet means a production endpoint and nothing else does.
    /// Called before any command that talks to the exchange, so a testnet
    /// store never records production orders and the other way round.
    pub(crate) fn verify_environment(&self) -> Result<()> {
        let Some(environment) = self.identity.environment else {
            return Ok(());
        };
        let production = self.exchange.market_data.is_production();
        if production != environment.is_production() {
            let endpoint = if production { "production" } else { "test" };
            return Err(anyhow!(
                "store {} is bound to {environment}, but {} is a {endpoint} endpoint; refusing \
                 before any request (pass the {environment} base URL, or use {})",
                self.identity.store_id,
                display_url(&self.base_url),
                self.another_store()
            ));
        }
        Ok(())
    }

    /// The SQLite store at `path`, opened read-only as the source of a
    /// transfer, beside the selected store.
    pub(crate) fn open_snapshot(&self, path: &Path) -> Result<Box<dyn TransferSnapshot>> {
        let snapshot = StoreFactory::builtin().open_snapshot(path);
        snapshot.with_context(|| format!("failed to open the source {}", path.display()))
    }

    /// What an operator selects instead of this store, for a remedy.
    pub(crate) fn another_store(&self) -> &'static str {
        match self.storage {
            StorageSettings::Sqlite(_) => "another --db",
            _ => "another PostgreSQL database",
        }
    }

    /// The identity a run started by this invocation records: the store's
    /// environment and, for a live run, the fingerprint of the API key in
    /// use. A dry run has no account.
    pub(crate) fn run_identity(&self, mode: ExecutionMode) -> RunIdentity {
        let account = match mode {
            ExecutionMode::Live => self.venue_account(),
            ExecutionMode::DryRun => None,
        };
        RunIdentity::recorded(self.identity.environment, account)
    }

    /// The account the credentials in use reach, by their key's
    /// fingerprint: what a command's operations are recorded under.
    pub(crate) fn venue_account(&self) -> Option<VenueAccountId> {
        self.credentials
            .as_ref()
            .map(|credentials| VenueAccountId::KeyFingerprint(credentials.key_fingerprint()))
    }

    /// The order this invocation sends on `symbol` as `client_order_id`, as
    /// the order journal records it: on the exchange in use, in the store's
    /// environment, under the account the credentials reach, and for run
    /// `run_id`, or for none where an operator's command sends it.
    pub(crate) fn order_subject(
        &self,
        run_id: Option<&str>,
        symbol: &Symbol,
        side: Side,
        order_type: &str,
        client_order_id: &str,
    ) -> OrderSubject {
        OrderSubject {
            exchange: self.exchange_id(),
            environment: self.identity.environment,
            account: self.venue_account(),
            run_id: run_id.map(str::to_string),
            symbol: symbol.clone(),
            side,
            order_type: order_type.to_string(),
            client_order_id: client_order_id.to_string(),
        }
    }

    /// The order the order journal holds as `client_order_id` on `symbol`,
    /// where this invocation would have sent it.
    pub(crate) fn order_identity(&self, symbol: &Symbol, client_order_id: &str) -> OrderIdentity {
        OrderIdentity {
            exchange: self.exchange_id(),
            environment: self.identity.environment,
            account: self.venue_account(),
            symbol: symbol.clone(),
            client_order_id: client_order_id.to_string(),
        }
    }

    /// `mainnet`, `testnet`, `demo`, or `undeclared`.
    pub(crate) fn environment_text(&self) -> String {
        describe_environment(self.identity.environment)
    }

    /// The exchange the connectors talk to: the exchange of every market a
    /// command keys candles and runs by.
    pub(crate) fn exchange_id(&self) -> ExchangeId {
        self.exchange.market_data.exchange_id()
    }

    /// The signed connectors, or an error that opens with `subject` (the
    /// command's tested wording) and names both ways to supply credentials.
    pub(crate) fn require_signed(&self, subject: &'static str) -> Result<SignedConnectors<'_>> {
        self.exchange
            .signed()
            .ok_or_else(|| anyhow!("{subject}: {CREDENTIALS_REMEDY}"))
    }
}

/// Whether `command` may open a store holding an unfinished copy: the copy
/// itself, to finish it, and `store status`, to show it.
fn opens_an_unfinished_copy(command: &Command) -> bool {
    match command {
        Command::Data { command } => command.opens_an_unfinished_copy(),
        Command::Store { command } => matches!(command, StoreCommand::Status(_)),
        _ => false,
    }
}

/// A refused storage setting, with the flags and variables that fix it
/// where the library's message cannot name them.
fn storage_refusal(error: StorageConfigError) -> anyhow::Error {
    match error {
        StorageConfigError::MissingPostgresUrl => anyhow!(
            "{error}; set QF_POSTGRES_URL, or pass --postgres-url (the variable keeps a password \
             out of shell history)"
        ),
        StorageConfigError::PostgresSettingWithoutBackend { .. } => {
            anyhow!("{error}: pass --storage postgres or --storage sqlite, or set QF_STORAGE")
        }
        other => anyhow!(other),
    }
}

pub(crate) fn init_tracing(level: &str) -> Result<()> {
    // The filter comes only from --log-level/QF_LOG: `try_new` never reads
    // RUST_LOG, unlike `EnvFilter::from_default_env`.
    let env_filter = EnvFilter::try_new(level)
        .with_context(|| format!("invalid log level/filter expression: {level}"))?;
    // Whatever the filter says, the spans that name a job, its worker and a
    // session stay on: a line it shows without them names nothing, and they
    // write no line of their own, so nothing more is shown for it.
    let named: Directive = format!("{}=error", quantforge::server::SPANS_TARGET)
        .parse()
        .context("failed to keep the server's log spans on")?;
    let env_filter = env_filter.add_directive(named);
    let lines = tracing_subscriber::fmt::layer()
        .with_target(false)
        .compact();
    // Colour is for a terminal. A log kept in a file, a journal or a
    // container's is searched for its fields, `job_id=` and the like, which
    // the escape codes would split. On a terminal the layer's own choice
    // stays: it honors NO_COLOR, an output convention rather than a setting.
    let lines = if io::stdout().is_terminal() {
        lines
    } else {
        lines.with_ansi(false)
    };

    tracing_subscriber::registry()
        .with(env_filter)
        .with(filter_fn(|metadata| !shows_a_frame(metadata)))
        .with(lines)
        .init();
    Ok(())
}

/// Whether a record may show what a WebSocket connection carried: its
/// library logs each frame at trace level, whole, and the request that
/// subscribes to an account's stream carries the API key and a signature.
/// No level or filter an operator asks for lets those through.
fn shows_a_frame(metadata: &Metadata<'_>) -> bool {
    *metadata.level() == Level::TRACE && metadata.target().starts_with("tungstenite")
}

/// Both stdin and stdout are terminals: an operator at a shell, as opposed
/// to a script, supervisor, or test harness driving piped stdio.
pub(crate) fn is_interactive() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// Prints `prompt`, reads one stdin line, and applies the strict `yes`
/// check. The caller decides whether the session is interactive and what
/// preview text precedes the prompt.
pub(crate) fn prompt_confirmation(prompt: &str) -> Result<bool> {
    print!("{prompt}");
    io::stdout()
        .flush()
        .context("failed to flush confirmation prompt")?;
    let mut input = String::new();
    io::stdin()
        .read_line(&mut input)
        .context("failed to read live-trading confirmation")?;
    Ok(confirmation_is_yes(&input))
}

pub(crate) fn display_url(url: &Url) -> Url {
    let mut redacted = url.clone();
    let _ = redacted.set_username("");
    let _ = redacted.set_password(None);
    redacted
}

fn confirmation_is_yes(input: &str) -> bool {
    input.trim().eq_ignore_ascii_case("yes")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_url_strips_userinfo() {
        let url = Url::parse("https://user:secret@api.binance.com/").expect("url");
        assert_eq!(display_url(&url).as_str(), "https://api.binance.com/");
    }

    #[test]
    fn live_confirmation_accepts_only_yes() {
        for input in ["yes", "YES", " yes \n", "Yes"] {
            assert!(confirmation_is_yes(input), "for input {input:?}");
        }
        for input in ["", "y", "no", "live", "yes please"] {
            assert!(!confirmation_is_yes(input), "for input {input:?}");
        }
    }
}
