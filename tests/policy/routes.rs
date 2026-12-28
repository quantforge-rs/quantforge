//! A profile's way to its account, on each backend. The venue, played on
//! this machine, says whose account the credentials open, and the profile
//! is created on its word. A store opened anew then holds the profile that
//! opens the same line, in the same environment, with the same features,
//! whichever backend kept it. Nothing else opens it, whatever is refused is
//! refused with reads alone sent, and no credential is logged on the way.

use std::sync::Mutex;

use async_trait::async_trait;
use quantforge::ExchangeErrorKind;
use quantforge::automation::{PolicyError, PolicyService};
use quantforge::exchange::{ApiCredentials, FuturesGateway, Lane, RouteError};
use quantforge::model::futures::{OwnerTag, ProfileId, ProfileIdentity};
use quantforge::model::{
    AccountRef, Category, Environment, ExchangeId, Venue as VenueName, VenueAccountId,
};
use quantforge::ports::ExchangeError;
use quantforge::ports::futures::{AccountIdentityConnector, FuturesCapabilities, FuturesConnector};

use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

use crate::docs::read;
use crate::stand_in::StandIn;
use crate::support::{Backend, Sqlite, Ticking, on_each_backend, stored};

pub(crate) const API_KEY: &str = "key-sentinel";
const SECRET: &str = "secret-sentinel";

/// Both futures lines of the venue, and what a gateway asks each for its
/// account: the first of them for the venue's clock as well, which times both.
const LINES: [(&str, Category, ExchangeId, &[&str]); 2] = [
    (
        "linear",
        Category::Linear,
        ExchangeId::BinanceLinear,
        &["GET /fapi/v1/time", "GET /fapi/v3/balance"],
    ),
    (
        "inverse",
        Category::Inverse,
        ExchangeId::BinanceInverse,
        &["GET /dapi/v1/balance"],
    ),
];

pub(crate) fn credentials(api_key: &str) -> ApiCredentials {
    ApiCredentials {
        api_key: api_key.to_string(),
        secret: SECRET.to_string(),
    }
}

pub(crate) fn id(name: &str) -> ProfileId {
    ProfileId::new(name).expect("a profile id")
}

fn account(environment: Environment, account: &str) -> AccountRef {
    let account = VenueAccountId::issued(account).expect("an account id");
    AccountRef::new(VenueName::Binance, environment, account).expect("an account")
}

/// The venue's futures on demo, played by `stand_in`: a gateway of its own,
/// as each process has one.
pub(crate) fn gateway(stand_in: &StandIn) -> FuturesGateway {
    FuturesGateway::at_stand_in(VenueName::Binance, Environment::Demo, &stand_in.url)
        .expect("a gateway")
}

/// Creates a profile of each line in a new store of `backend`, on the word
/// of the venue `stand_in` plays.
async fn created<B: Backend>(backend: &B, stand_in: &StandIn) -> Vec<ProfileIdentity> {
    let store = backend.open();
    let clock = Ticking::default();
    let service = PolicyService::new(&store, &clock);
    let gateway = gateway(stand_in);
    let mut profiles = Vec::new();
    for (name, category, ..) in LINES {
        let venue = gateway
            .connect(category, credentials(API_KEY))
            .expect("a connector");
        let policy = service
            .create_profile_on(id(name), venue.as_ref())
            .await
            .expect("a profile");
        for sentinel in [API_KEY, SECRET] {
            assert!(!stored(&policy).contains(sentinel), "{sentinel} is stored");
        }
        profiles.push(policy.identity().clone());
    }
    profiles
}

async fn a_profile_is_created_on_its_venues_word_and_opens_its_own_line_after_a_restart<
    B: Backend,
>(
    backend: &B,
) {
    let stand_in = StandIn::of(&[(API_KEY, "SgsR")]).await;
    let created = created(backend, &stand_in).await;

    // Another process: a store and a gateway of its own.
    let store = backend.open();
    let clock = Ticking::default();
    let service = PolicyService::new(&store, &clock);
    let gateway = gateway(&stand_in);
    let mut taken = stand_in.taken().len();
    for ((name, category, line, asked), created) in LINES.into_iter().zip(created) {
        let kept = service.policy(&id(name)).expect("the kept policy");
        let profile = kept.identity();
        assert_eq!(profile, &created, "{name}");
        assert_eq!(profile.account_ref(), &account(Environment::Demo, "SgsR"));
        assert_eq!(profile.category(), category);

        let route = gateway
            .open(profile, credentials(API_KEY))
            .await
            .expect("a route");
        assert_eq!(stand_in.paths()[taken..], *asked, "{name}");
        taken += asked.len();
        assert_eq!(route.profile(), profile);
        assert_eq!(
            route.endpoints(),
            gateway.endpoints(category).expect("the line's endpoints")
        );
        let connector = route.on(Lane::Ordinary);
        assert_eq!(connector.exchange_id(), line);
        assert_eq!(connector.environment(), Environment::Demo);
        // What the line can do is the adapter's to say, never the store's.
        let own = gateway
            .connect(category, credentials(API_KEY))
            .expect("a connector");
        assert_eq!(connector.capabilities(), own.capabilities());
    }
}

async fn other_credentials_open_no_kept_profile_and_only_reads_are_sent<B: Backend>(backend: &B) {
    let stand_in = StandIn::of(&[(API_KEY, "SgsR"), ("other-key", "FzFz")]).await;
    created(backend, &stand_in).await;
    let store = backend.open();
    let clock = Ticking::default();
    let service = PolicyService::new(&store, &clock);
    let gateway = gateway(&stand_in);
    for profile in service.profiles().expect("the profiles") {
        let other = gateway.open(&profile, credentials("other-key")).await;
        assert!(
            matches!(other, Err(RouteError::WrongAccount { .. })),
            "{other:?}"
        );
        let unknown = gateway.open(&profile, credentials("unknown-key")).await;
        let Err(RouteError::Exchange(refused)) = &unknown else {
            panic!("not the venue's refusal: {unknown:?}");
        };
        assert_eq!(refused.kind(), ExchangeErrorKind::Unauthorized);
        for sentinel in ["other-key", "unknown-key", SECRET, "signature"] {
            for refused in [&other, &unknown] {
                let text = format!("{refused:?}");
                assert!(!text.contains(sentinel), "{sentinel} is printed");
            }
        }
    }
    let sent = stand_in.taken();
    assert!(sent.iter().all(|request| request.method == "GET"));
}

// The page quotes both refusals, for a profile called `swing`.
#[tokio::test]
async fn the_doc_quotes_what_a_route_is_refused_with() {
    let doc = read("docs/automation-policy.md");
    let doc = doc.split_whitespace().collect::<Vec<_>>().join(" ");
    let stand_in = StandIn::of(&[("other-key", "FzFz")]).await;
    let gateway = gateway(&stand_in);
    for environment in [Environment::Mainnet, Environment::Demo] {
        let profile = ProfileIdentity::new(
            id("swing"),
            account(environment, "SgsR"),
            Category::Linear,
            OwnerTag::generate(),
        )
        .expect("a profile");
        let refused = gateway.open(&profile, credentials("other-key")).await;
        let refused = refused.expect_err("a refusal").to_string();
        assert!(doc.contains(&format!("`{refused}`")), "{refused}");
    }
}

/// A connector that says it is of `line` in `environment`, and names
/// `account`, or fails where there is none.
#[derive(Debug)]
struct Claimed {
    line: ExchangeId,
    environment: Environment,
    account: Option<AccountRef>,
}

impl FuturesConnector for Claimed {
    fn exchange_id(&self) -> ExchangeId {
        self.line
    }

    fn environment(&self) -> Environment {
        self.environment
    }

    fn capabilities(&self) -> FuturesCapabilities {
        FuturesCapabilities::default()
    }
}

#[async_trait]
impl AccountIdentityConnector for Claimed {
    async fn account_ref(&self) -> Result<AccountRef, ExchangeError> {
        self.account
            .clone()
            .ok_or(ExchangeError::MissingCredentials)
    }
}

async fn a_profile_whose_venue_environment_or_account_does_not_fit_is_not_created<B: Backend>(
    backend: &B,
) {
    let store = backend.open();
    let clock = Ticking::default();
    let service = PolicyService::new(&store, &clock);
    let claim = |line, environment, account| Claimed {
        line,
        environment,
        account,
    };
    let (linear, demo, mainnet) = (
        ExchangeId::BinanceLinear,
        Environment::Demo,
        Environment::Mainnet,
    );
    for (venue, says) in [
        // Asked of nobody: a later release's venue.
        (
            claim(ExchangeId::BybitLinear, demo, None),
            "Bybit is not supported in QuantForge 0.3",
        ),
        // The venue has none to name.
        (claim(linear, demo, None), "missing credentials"),
        // An account of another environment than its connector's.
        (
            claim(linear, demo, Some(account(mainnet, "SgsR"))),
            "a binance linear connector for demo named an account of binance on mainnet",
        ),
        // The store is bound to demo.
        (
            claim(linear, mainnet, Some(account(mainnet, "SgsR"))),
            "profile refused is for mainnet, and the store is bound to demo",
        ),
        // A profile trades futures.
        (
            claim(ExchangeId::BinanceSpot, demo, Some(account(demo, "SgsR"))),
            "a profile trades linear or inverse futures",
        ),
    ] {
        let refused = service
            .create_profile_on(id("refused"), &venue)
            .await
            .expect_err("a refusal");
        let text = refused.to_string();
        assert!(text.contains(says), "{venue:?}: {text}");
        if venue.account.is_none() && venue.line == linear {
            assert!(matches!(refused, PolicyError::Exchange(_)), "{text}");
        }
    }
    assert!(service.profiles().expect("the profiles").is_empty());
}

/// What this process logs, from [`start_logging`] on.
static LOGGED: Mutex<Vec<u8>> = Mutex::new(Vec::new());

struct Log;

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        LOGGED.lock().expect("the log").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Logs what the crate and the HTTP client under it say, at every level,
/// as an operator's `--log-level trace` would.
fn start_logging() {
    let said_by = "off,quantforge=trace,reqwest=trace,hyper=trace,hyper_util=trace";
    tracing_subscriber::registry()
        .with(EnvFilter::new(said_by))
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(|| Log),
        )
        .init();
    // A callsite another test reached first was told nobody listens.
    tracing::callsite::rebuild_interest_cache();
}

#[tokio::test]
async fn nothing_logged_on_the_way_to_an_account_shows_a_credential_or_a_signature() {
    start_logging();
    let stand_in = StandIn::of(&[(API_KEY, "SgsR")]).await;
    let gateway = gateway(&stand_in);
    for (_, category, ..) in LINES {
        for api_key in [API_KEY, "unknown-key"] {
            let connector = gateway
                .connect(category, credentials(api_key))
                .expect("a connector");
            let known = connector.account_ref().await.is_ok();
            assert_eq!(known, api_key == API_KEY);
        }
    }
    let logged = LOGGED.lock().expect("the log").clone();
    let logged = String::from_utf8(logged).expect("text");
    for path in ["/fapi/v3/balance", "/dapi/v1/balance"] {
        assert!(logged.contains(path), "the requests are not in {logged}");
    }
    for sentinel in [API_KEY, "unknown-key", SECRET, "signature="] {
        assert!(!logged.contains(sentinel), "{sentinel} is logged");
    }
}

/// Set to `1` beside the keys of a futures demo account, in `QF_API_KEY` and
/// `QF_API_SECRET`, it tells the test below, and those of `account`, to ask
/// Binance's demo.
const FUTURES_DEMO: &str = "QUANTFORGE_TEST_FUTURES_DEMO";

/// The demo account's credentials, where the runner has told the tests to
/// sign with them. Told to and given none, it fails: a check that was asked
/// for never passes by being skipped.
pub(crate) fn demo_credentials() -> Option<ApiCredentials> {
    if !std::env::var(FUTURES_DEMO).is_ok_and(|told| told == "1") {
        eprintln!("skipping: {FUTURES_DEMO} is unset");
        return None;
    }
    let value = |name: &str| std::env::var(name).ok();
    let credentials = ApiCredentials::resolve(value("QF_API_KEY"), value("QF_API_SECRET"));
    Some(credentials.expect("the demo account's QF_API_KEY and QF_API_SECRET"))
}

// The one test here that asks Binance itself: signed reads of its futures'
// demo, on a run told to, and no order. It answers item 3 of
// docs/futures-venues.md for the account of the keys: the two lines give it
// one ID, and the same one each time they are asked.
#[tokio::test]
async fn on_the_futures_demo_both_lines_name_one_account_each_time_and_open_its_profiles() {
    let Some(credentials) = demo_credentials() else {
        return;
    };
    let gateway =
        FuturesGateway::new(VenueName::Binance, Environment::Demo).expect("the demo's gateway");
    let backend = Sqlite::new();
    let store = backend.open();
    let clock = Ticking::default();
    let service = PolicyService::new(&store, &clock);
    let mut accounts = Vec::new();
    for (name, category, line, _) in LINES {
        let venue = gateway
            .connect(category, credentials.clone())
            .expect("a connector");
        let policy = service
            .create_profile_on(id(name), venue.as_ref())
            .await
            .expect("a profile");
        let route = gateway
            .open(policy.identity(), credentials.clone())
            .await
            .expect("a route, the account's ID as it was");
        assert_eq!(route.on(Lane::Ordinary).exchange_id(), line);
        accounts.push(policy.identity().account_ref().clone());
    }
    assert!(
        accounts[0].venue_account_id().is_venue_issued(),
        "the demo names no account"
    );
    assert!(accounts[0] == accounts[1], "the lines name two accounts");
}

on_each_backend!(
    a_profile_is_created_on_its_venues_word_and_opens_its_own_line_after_a_restart,
    other_credentials_open_no_kept_profile_and_only_reads_are_sent,
    a_profile_whose_venue_environment_or_account_does_not_fit_is_not_created,
);
