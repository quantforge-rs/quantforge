//! The gateway against a venue played on this machine: which adapter,
//! environment and address it takes, whose account opens a profile's route,
//! and what is sent before one is refused. `reads` has what a route and the
//! gateway itself read.

use serde_json::json;
use url::Url;

use super::*;
use crate::ExchangeErrorKind;
use crate::model::futures::{OwnerTag, ProfileId};
use crate::model::{AccountRef, ExchangeId};

mod reads;
mod stand_in;
pub(crate) use stand_in::{Answer, StandIn, Taken};

pub(crate) const API_KEY: &str = "key-sentinel";
pub(crate) const SECRET: &str = "secret-sentinel";
const FUTURES: [Category; 2] = [Category::Linear, Category::Inverse];

/// Each futures category beside the line of it [`demo_at`] leads to.
const LINES: [(Category, ExchangeId); 2] = [
    (Category::Linear, ExchangeId::BinanceLinear),
    (Category::Inverse, ExchangeId::BinanceInverse),
];

pub(crate) fn credentials(api_key: &str) -> ApiCredentials {
    ApiCredentials {
        api_key: api_key.to_string(),
        secret: SECRET.to_string(),
    }
}

fn demo_at(stand_in: &StandIn) -> FuturesGateway {
    FuturesGateway::at_stand_in(Venue::Binance, Environment::Demo, &stand_in.url)
        .expect("a gateway")
}

fn profile(
    venue: Venue,
    environment: Environment,
    account: VenueAccountId,
    category: Category,
) -> ProfileIdentity {
    ProfileIdentity::new(
        ProfileId::new("trend").expect("a profile id"),
        AccountRef::new(venue, environment, account).expect("an account"),
        category,
        OwnerTag::generate(),
    )
    .expect("a profile")
}

/// A profile of the venue that [`demo_at`] leads to.
fn on_demo(account: VenueAccountId, category: Category) -> ProfileIdentity {
    profile(Venue::Binance, Environment::Demo, account, category)
}

fn issued(id: &str) -> VenueAccountId {
    VenueAccountId::issued(id).expect("an account id")
}

fn refusal(result: Result<FuturesGateway, ExchangeError>) -> String {
    let error = result.expect_err("a refusal");
    assert_eq!(error.kind(), ExchangeErrorKind::InvalidRequest);
    error.to_string()
}

#[test]
fn a_gateway_needs_an_adapter_and_an_environment_its_venue_has() {
    for environment in [
        Environment::Mainnet,
        Environment::Testnet,
        Environment::Demo,
    ] {
        assert_eq!(
            refusal(FuturesGateway::new(Venue::Bybit, environment)),
            "invalid request: bybit futures have no adapter yet"
        );
    }
    assert_eq!(
        refusal(FuturesGateway::new(Venue::Binance, Environment::Testnet)),
        "invalid request: binance's futures have no testnet beside their demo trading: name the \
         demo environment"
    );
}

// A line and environment has hosts of its own: a request signed for one
// never fits another.
#[test]
fn each_category_and_environment_leads_to_hosts_of_its_own() {
    let mut rest = Vec::new();
    for environment in [Environment::Mainnet, Environment::Demo] {
        let gateway = FuturesGateway::new(Venue::Binance, environment).expect("a gateway");
        assert_eq!(gateway.venue(), Venue::Binance);
        assert_eq!(gateway.environment(), environment);
        for category in FUTURES {
            let endpoints = gateway.endpoints(category).expect("a line's endpoints");
            assert_eq!(endpoints.rest.scheme(), "https");
            rest.push(endpoints.rest.host_str().expect("a host").to_string());
            for socket in [
                &endpoints.public_stream,
                &endpoints.market_stream,
                &endpoints.private_stream,
                &endpoints.order_api,
            ] {
                assert_eq!(socket.scheme(), "wss", "{socket}");
            }
        }
        for error in [
            gateway.endpoints(Category::Spot).expect_err("no spot line"),
            gateway
                .connect(Category::Spot, credentials(API_KEY))
                .map(|_| ())
                .expect_err("no spot line"),
        ] {
            assert_eq!(
                error.to_string(),
                "invalid request: binance spot is not a futures line"
            );
        }
    }
    let count = rest.len();
    rest.sort();
    rest.dedup();
    assert_eq!(rest.len(), count, "two lines share a host: {rest:?}");
}

#[test]
fn a_stand_in_is_a_loopback_address_in_a_test_environment_and_keeps_every_path() {
    let at = |environment, url: &str| {
        let url = Url::parse(url).expect("a url");
        FuturesGateway::at_stand_in(Venue::Binance, environment, &url)
    };
    for (environment, url) in [
        (Environment::Mainnet, "http://127.0.0.1:8080/"),
        (Environment::Demo, "http://192.0.2.1:8080/"),
        (Environment::Demo, "https://demo-fapi.binance.com/"),
        (Environment::Demo, "https://127.0.0.1:8080/"),
        // A name is resolved by something else, so it proves nothing.
        (Environment::Demo, "http://localhost:8080/"),
    ] {
        let message = refusal(at(environment, url));
        assert!(
            message.contains("plays a test environment at a loopback address"),
            "{message}"
        );
    }
    let documented = FuturesGateway::new(Venue::Binance, Environment::Demo).expect("a gateway");
    for url in ["http://127.0.0.1:8080/", "http://[::1]:8080/"] {
        let gateway = at(Environment::Demo, url).expect("a stand-in");
        for category in FUTURES {
            let played = gateway.endpoints(category).expect("endpoints");
            let endpoints = documented.endpoints(category).expect("endpoints");
            assert_eq!(played.rest.as_str(), url);
            for (played, endpoint) in [
                (&played.public_stream, &endpoints.public_stream),
                (&played.market_stream, &endpoints.market_stream),
                (&played.private_stream, &endpoints.private_stream),
                (&played.order_api, &endpoints.order_api),
            ] {
                assert_eq!(played.scheme(), "ws");
                assert_eq!(played.port(), Some(8080));
                assert_eq!(played.path(), endpoint.path());
            }
        }
    }
}

#[tokio::test]
async fn each_line_says_whose_account_the_credentials_open() {
    let stand_in = StandIn::of(&[(API_KEY, "SgsR")]).await;
    let gateway = demo_at(&stand_in);
    for (category, line) in [
        (Category::Linear, ExchangeId::BinanceLinear),
        (Category::Inverse, ExchangeId::BinanceInverse),
    ] {
        let connector = gateway
            .connect(category, credentials(API_KEY))
            .expect("a connector");
        assert_eq!(connector.exchange_id(), line);
        assert_eq!(connector.environment(), Environment::Demo);
        let account = connector.account_ref().await.expect("an account");
        assert_eq!(
            account,
            AccountRef::new(Venue::Binance, Environment::Demo, issued("SgsR")).expect("a ref")
        );
    }
    assert_eq!(
        stand_in.paths(),
        [
            "GET /fapi/v1/time",
            "GET /fapi/v3/balance",
            "GET /dapi/v1/balance"
        ]
    );
}

#[tokio::test]
async fn a_route_opens_on_the_profiles_own_line_once_its_account_is_proved() {
    for (category, line, asked) in [
        (
            Category::Linear,
            ExchangeId::BinanceLinear,
            ["GET /fapi/v1/time", "GET /fapi/v3/balance"],
        ),
        (
            Category::Inverse,
            ExchangeId::BinanceInverse,
            ["GET /dapi/v1/time", "GET /dapi/v1/balance"],
        ),
    ] {
        let stand_in = StandIn::of(&[(API_KEY, "SgsR")]).await;
        let gateway = demo_at(&stand_in);
        let profile = on_demo(issued("SgsR"), category);
        let route = gateway
            .open(&profile, credentials(API_KEY))
            .await
            .expect("a route");
        assert_eq!(route.profile(), &profile);
        assert_eq!(
            route.endpoints(),
            gateway.endpoints(category).expect("endpoints")
        );
        assert_eq!(route.on(Lane::Ordinary).exchange_id(), line);
        assert_eq!(stand_in.paths(), asked);
    }
}

#[tokio::test]
async fn a_profile_of_another_venue_or_environment_is_refused_before_anything_is_sent() {
    let stand_in = StandIn::of(&[(API_KEY, "SgsR")]).await;
    let gateway = demo_at(&stand_in);
    for (venue, environment) in [
        (Venue::Binance, Environment::Mainnet),
        (Venue::Binance, Environment::Testnet),
        (Venue::Bybit, Environment::Demo),
    ] {
        let profile = profile(venue, environment, issued("SgsR"), Category::Linear);
        let error = gateway
            .open(&profile, credentials(API_KEY))
            .await
            .expect_err("another gateway's");
        assert!(matches!(error, RouteError::WrongGateway { .. }));
        assert_eq!(
            error.to_string(),
            format!(
                "profile trend trades on {venue} {environment}, and this gateway leads to \
                 binance demo"
            )
        );
    }
    assert!(stand_in.taken().is_empty(), "{:?}", stand_in.paths());
}

#[tokio::test]
async fn credentials_that_open_another_account_open_no_route_and_send_reads_alone() {
    let stand_in = StandIn::of(&[(API_KEY, "SgsR"), ("other-key", "FzFz")]).await;
    let gateway = demo_at(&stand_in);
    for category in FUTURES {
        let profile = on_demo(issued("SgsR"), category);
        let error = gateway
            .open(&profile, credentials("other-key"))
            .await
            .expect_err("another account's");
        assert!(matches!(error, RouteError::WrongAccount { .. }));
        assert_eq!(
            error.to_string(),
            "the credentials open account FzFz, and profile trend was created for account SgsR: \
             use the credentials of that account"
        );
        // A key the venue does not know is refused as the venue refuses it.
        let error = gateway
            .open(&profile, credentials("unknown-key"))
            .await
            .expect_err("no account");
        let RouteError::Exchange(error) = error else {
            panic!("not the venue's refusal: {error}");
        };
        assert_eq!(error.kind(), ExchangeErrorKind::Unauthorized);
    }
    for request in stand_in.taken() {
        assert_eq!(request.method, "GET", "{}", request.path);
    }
}

// Outside mainnet a venue may give no ID: the key that created the profile
// stands for its account, and is all that is compared.
#[tokio::test]
async fn a_profile_kept_by_its_keys_fingerprint_opens_for_that_key_and_asks_nothing() {
    let stand_in = StandIn::of(&[]).await;
    let gateway = demo_at(&stand_in);
    let account = VenueAccountId::fingerprint(API_KEY);
    let profile = on_demo(account.clone(), Category::Inverse);
    gateway
        .open(&profile, credentials(API_KEY))
        .await
        .expect("a route");
    let error = gateway
        .open(&profile, credentials("other-key"))
        .await
        .expect_err("another key");
    assert_eq!(
        error.to_string(),
        format!(
            "the credentials open the account of the api key with fingerprint {}, and profile \
             trend was created for the account of the api key with fingerprint {}: use the \
             credentials of that account",
            VenueAccountId::fingerprint("other-key").as_str(),
            account.as_str()
        )
    );
    assert!(stand_in.taken().is_empty(), "{:?}", stand_in.paths());
}

// The venue bans the IP, whichever line it answered, so every line of the
// gateway and of its clones keeps quiet.
#[tokio::test]
async fn a_ban_met_on_one_line_holds_back_the_other_and_every_clone() {
    let stand_in = StandIn::answering(|request| {
        if request.path.ends_with("/time") {
            return (
                200,
                Vec::new(),
                json!({ "serverTime": 1_800_000_020_000_i64 }),
            );
        }
        let banned = json!({ "code": -1003, "msg": "Way too many requests." });
        (418, vec![("retry-after", "120")], banned)
    })
    .await;
    let gateway = demo_at(&stand_in);
    let ask = async |gateway: &FuturesGateway, category| {
        let connector = gateway.connect(category, credentials(API_KEY));
        let error = connector.expect("a connector").account_ref().await;
        error.expect_err("banned")
    };
    ask(&gateway, Category::Linear).await;
    let sent = stand_in.paths();
    for held in [gateway.clone(), gateway] {
        for category in FUTURES {
            let error = ask(&held, category).await;
            assert_eq!(error.kind(), ExchangeErrorKind::RateLimited);
            assert!(error.to_string().contains("banned this ip"), "{error}");
        }
    }
    assert_eq!(stand_in.paths(), sent, "something was sent during the ban");
}

#[tokio::test]
async fn a_route_shares_what_monitors_ask_and_sends_every_protective_read() {
    let stand_in = StandIn::of(&[(API_KEY, "SgsR")]).await;
    let gateway = demo_at(&stand_in);
    let profile = on_demo(issued("SgsR"), Category::Linear);
    let route = gateway
        .open(&profile, credentials(API_KEY))
        .await
        .expect("a route");
    let opened = stand_in.taken().len();
    let (one, two) = (route.on(Lane::Monitoring), route.on(Lane::Monitoring));
    let (one, two) = tokio::join!(one.account_ref(), two.account_ref());
    assert_eq!(one.expect("an account"), two.expect("an account"));
    assert_eq!(stand_in.taken().len(), opened + 1, "asked at once");
    for _ in 0..2 {
        let connector = route.on(Lane::Protective);
        connector.account_ref().await.expect("an account");
    }
    assert_eq!(stand_in.taken().len(), opened + 3);
}

#[tokio::test]
async fn nothing_that_is_printed_shows_a_credential() {
    let stand_in = StandIn::of(&[(API_KEY, "SgsR")]).await;
    let gateway = demo_at(&stand_in);
    let of = |account| on_demo(issued(account), Category::Linear);
    let route = gateway
        .open(&of("SgsR"), credentials(API_KEY))
        .await
        .expect("a route");
    let refused = gateway
        .open(&of("FzFz"), credentials(API_KEY))
        .await
        .expect_err("another account");
    let printed = [
        format!("{gateway:?}"),
        format!("{route:?}"),
        format!("{refused:?} {refused}"),
    ];
    assert_eq!(
        printed[0],
        "FuturesGateway { venue: Binance, environment: Demo, .. }"
    );
    assert!(printed[1].contains("SgsR"), "{}", printed[1]);
    for text in printed {
        for sentinel in [API_KEY, SECRET, "signature"] {
            assert!(!text.contains(sentinel), "{sentinel} is printed");
        }
    }
}
