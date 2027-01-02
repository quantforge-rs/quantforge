//! The controlled receiver: the webhook route on a loopback port of its
//! own, over the inbox service and a store of one backend, with the
//! profiles of the shared signal cases set up as an operator would and an
//! address for each. A test delivers to it as the edge forwards a
//! delivery, and reads the store behind it.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use quantforge::automation::{InboxService, PolicyService, SignalVenues};
use quantforge::model::execution::{ExecutionScope, SignalRecord};
use quantforge::model::futures::{
    FuturesInstrument, PriceSnapshot, ProfileId, ProfilePolicy, SignalId, UsdIndex,
};
use quantforge::model::{Asset, Environment, ExchangeId, InstrumentId, TimestampMs};
use quantforge::ports::futures::{FuturesCapabilities, FuturesConnector, InstrumentConnector};
use quantforge::ports::{Clock, ExchangeError, WebhookRoutes};
use quantforge::server::{EdgeRule, WebhookLimits, Webhooks, serve_webhooks};
use quantforge::{AnyStore, ExecutionStore, PolicyStore, SqliteStore};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::Notify;

use crate::cases::{Fixture, fixture};
use crate::faulty::{Faults, Faulty};
use crate::support::{Backend, Ticking, Venue};

/// When the cases' alerts are delivered: two seconds after they fired.
pub(crate) const DELIVERED_MS: TimestampMs = 1_792_455_302_000;

/// The subject of the certificate TradingView presents, as an edge
/// forwards it.
pub(crate) const SUBJECT: &str =
    "CN=TradingView Webhooks,O=TradingView\\, Inc.,L=Westerville,ST=Ohio,C=US";

/// What every call outside a delivery is held to.
const BUDGET: Duration = Duration::from_secs(5);

/// A backend's store as the one a command holds.
pub(crate) trait Opened {
    fn any(self) -> AnyStore;
}

impl Opened for SqliteStore {
    fn any(self) -> AnyStore {
        AnyStore::Sqlite(self)
    }
}

#[cfg(feature = "postgres")]
impl Opened for quantforge::storage::postgres::PostgresStore {
    fn any(self) -> AnyStore {
        AnyStore::Postgres(self)
    }
}

/// A clock a test sets, and may have move on by itself each time it is
/// read.
#[derive(Debug)]
pub(crate) struct Manual {
    now_ms: AtomicI64,
    step_ms: AtomicI64,
}

impl Manual {
    pub(crate) fn set(&self, now_ms: TimestampMs) {
        self.now_ms.store(now_ms, Ordering::SeqCst);
    }

    /// From now on, each reading is `step_ms` later than the one before.
    pub(crate) fn step(&self, step_ms: i64) {
        self.step_ms.store(step_ms, Ordering::SeqCst);
    }
}

impl Clock for Manual {
    fn now_ms(&self) -> TimestampMs {
        let step_ms = self.step_ms.load(Ordering::SeqCst);
        self.now_ms.fetch_add(step_ms, Ordering::SeqCst)
    }
}

/// How a test's venue answers a request for its list.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Pace {
    /// After this long.
    After(Duration),
    /// Never.
    Never,
}

/// What a test's venues were asked: how often, and a word each time.
#[derive(Debug, Default)]
pub(crate) struct Asked {
    times: AtomicUsize,
    pub(crate) now: Notify,
}

impl Asked {
    pub(crate) fn times(&self) -> usize {
        self.times.load(Ordering::SeqCst)
    }
}

/// A venue that answers at its test's pace, and tells its test of every
/// request for its list.
#[derive(Debug)]
pub(crate) struct Paced {
    pub(crate) venue: Venue,
    pub(crate) pace: Pace,
    pub(crate) asked: Arc<Asked>,
}

impl FuturesConnector for Paced {
    fn exchange_id(&self) -> ExchangeId {
        self.venue.exchange
    }

    fn environment(&self) -> Environment {
        self.venue.environment
    }

    fn capabilities(&self) -> FuturesCapabilities {
        FuturesCapabilities::default()
    }
}

#[async_trait]
impl InstrumentConnector for Paced {
    async fn instruments(&self) -> Result<Vec<FuturesInstrument>, ExchangeError> {
        self.asked.times.fetch_add(1, Ordering::SeqCst);
        self.asked.now.notify_one();
        match self.pace {
            Pace::After(wait) => tokio::time::sleep(wait).await,
            Pace::Never => std::future::pending().await,
        }
        self.venue.instruments().await
    }

    async fn prices(&self, instrument: &InstrumentId) -> Result<PriceSnapshot, ExchangeError> {
        self.venue.prices(instrument).await
    }

    async fn usd_index(&self, asset: &Asset) -> Result<UsdIndex, ExchangeError> {
        self.venue.usd_index(asset).await
    }
}

pub(crate) struct Receiver {
    pub(crate) address: SocketAddr,
    pub(crate) webhooks: Webhooks,
    pub(crate) inbox: Arc<InboxService<Faulty>>,
    pub(crate) faults: Arc<Faults>,
    pub(crate) clock: Arc<Manual>,
    pub(crate) fixture: Fixture,
    /// The store itself, for what a test reads of it.
    pub(crate) store: AnyStore,
}

/// The address token of `profile`: letters and hyphens, as long as a
/// token has to be.
pub(crate) fn token(profile: &str) -> String {
    format!("the-address-of-{profile}-{}", "x".repeat(32))
}

/// A client that never routes loopback requests through a proxy from the
/// environment.
pub(crate) fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        // Far past any budget a test gives a listener: one that stops
        // answering fails its test, and holds up no other.
        .timeout(Duration::from_secs(30))
        .build()
        .expect("an HTTP client")
}

/// The operator's session: each line's profile, and its policy change by
/// change. A line on a venue this release does not trade on is written to
/// the store as its revisions stand, since the service saves none.
fn set_up(store: &impl PolicyStore, fixture: &Fixture) {
    let clock = Ticking::default();
    let service = PolicyService::new(store, &clock);
    for line in &fixture.lines {
        let identity = &line.identity;
        if identity.account_ref().venue().supported().is_err() {
            let mut policy = ProfilePolicy::new(identity.clone());
            store
                .create_profile(&policy, clock.now_ms())
                .unwrap_or_else(|error| panic!("{}: {error}", line.name));
            for change in line.changes() {
                let next = policy.apply(&change);
                policy = next
                    .unwrap_or_else(|error| panic!("{}: {error}", line.name))
                    .unwrap_or_else(|| panic!("{}: {change:?} changes nothing", line.name));
                let saved = store.save_policy(&policy, clock.now_ms());
                assert!(saved.expect("a revision"), "{}", line.name);
            }
            continue;
        }
        service
            .create_profile(
                identity.id().clone(),
                identity.account_ref().clone(),
                identity.category(),
            )
            .unwrap_or_else(|error| panic!("{}: {error}", line.name));
        for change in line.changes() {
            let made = service.change(identity.id(), None, &change);
            let made = made.unwrap_or_else(|error| panic!("{}: {error}", line.name));
            assert!(made.changed, "{}", line.name);
        }
    }
}

impl Receiver {
    /// A receiver on a store that holds nothing yet, within the default
    /// limits.
    pub(crate) async fn start<B: Backend>(backend: &B) -> Self
    where
        B::Store: Opened,
    {
        Self::start_with(backend, WebhookLimits::default(), true).await
    }

    /// A receiver on the store of an earlier one: what a process that
    /// starts again serves.
    pub(crate) async fn restart<B: Backend>(backend: &B) -> Self
    where
        B::Store: Opened,
    {
        Self::start_with(backend, WebhookLimits::default(), false).await
    }

    pub(crate) async fn start_with<B: Backend>(
        backend: &B,
        limits: WebhookLimits,
        new: bool,
    ) -> Self
    where
        B::Store: Opened,
    {
        let fixture = fixture();
        if new {
            set_up(&backend.open(), &fixture);
        }
        let store = backend.open().any();
        let faults = Arc::new(Faults::default());
        let faulty = Faulty::new(store.within(BUDGET), Arc::clone(&faults));
        let clock = Arc::new(Manual {
            now_ms: AtomicI64::new(DELIVERED_MS),
            step_ms: AtomicI64::new(0),
        });
        let within = move |left: Duration| faulty.within(left);
        let inbox = InboxService::open(within, Arc::clone(&clock) as Arc<dyn Clock>, BUDGET);
        let inbox = Arc::new(inbox.expect("an inbox"));
        let mut routes = WebhookRoutes::new();
        for line in &fixture.lines {
            let profile = line.profile();
            routes = routes
                .with(profile.clone(), &token(profile.as_str()))
                .expect("a route");
        }
        inbox.check_routes(&routes).expect("every routed profile");
        let webhooks = Webhooks::new(
            Arc::clone(&inbox) as Arc<dyn quantforge::ports::SignalInbox>,
            routes,
            EdgeRule::tradingview(),
            limits,
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a listener");
        let address = listener.local_addr().expect("its address");
        tokio::spawn(serve_webhooks(
            listener,
            webhooks.clone(),
            std::future::pending(),
        ));
        Self {
            address,
            webhooks,
            inbox,
            faults,
            clock,
            fixture,
            store,
        }
    }

    /// A delivery of `body` to `profile`'s address, as the edge forwards
    /// one, and as TradingView sends a message that is JSON.
    pub(crate) fn deliver(
        &self,
        profile: &str,
        body: impl Into<Vec<u8>>,
    ) -> reqwest::RequestBuilder {
        client()
            .post(format!("http://{}/hooks/{}", self.address, token(profile)))
            .header(EdgeRule::SUBJECT_HEADER, SUBJECT)
            .header("content-type", "application/json")
            .body(body.into())
    }

    /// The status and the body of the answer to such a delivery.
    pub(crate) async fn delivered(&self, profile: &str, body: impl Into<Vec<u8>>) -> (u16, Value) {
        let response = self.deliver(profile, body).send().await.expect("an answer");
        let status = response.status().as_u16();
        (status, response.json().await.expect("a JSON body"))
    }

    /// The answer to a delivery of the fixture's payload `id`.
    pub(crate) async fn payload(&self, profile: &str, id: &str) -> (u16, Value) {
        self.delivered(profile, self.fixture.payload(id).bytes())
            .await
    }

    /// Every profile's venue, listing what the fixture says it lists.
    pub(crate) fn venues(&self) -> Box<SignalVenues> {
        self.venues_but(&[])
    }

    /// The same, with no connector for the venues of `down`'s profiles.
    pub(crate) fn venues_but(&self, down: &[&str]) -> Box<SignalVenues> {
        self.venues_with(down, &[], Pace::Never).0
    }

    /// The same, with venues that never answer for `hung`'s profiles, and
    /// what they were asked.
    pub(crate) fn venues_hung(&self, hung: &[&str]) -> (Box<SignalVenues>, Arc<Asked>) {
        self.venues_with(&[], hung, Pace::Never)
    }

    /// The same, with `counted`'s profiles' venues answering at once, and
    /// what they were asked.
    pub(crate) fn venues_counted(&self, counted: &[&str]) -> (Box<SignalVenues>, Arc<Asked>) {
        self.venues_with(&[], counted, Pace::After(Duration::ZERO))
    }

    /// What `line`'s venue lists, with every other product's instruments.
    pub(crate) fn venue_of(&self, line: &crate::cases::Line) -> Venue {
        Venue {
            exchange: line.policy().exchange(),
            environment: line.identity.account_ref().environment(),
            instruments: self.fixture.listed_with_others(line),
        }
    }

    fn venues_with(
        &self,
        down: &[&str],
        paced: &[&str],
        pace: Pace,
    ) -> (Box<SignalVenues>, Arc<Asked>) {
        let asked = Arc::new(Asked::default());
        let mut listed: Vec<(ProfileId, Arc<dyn InstrumentConnector>)> = Vec::new();
        for line in &self.fixture.lines {
            let profile = line.profile();
            let venue = self.venue_of(line);
            if paced.contains(&profile.as_str()) {
                let asked = Arc::clone(&asked);
                let venue = Paced { venue, pace, asked };
                listed.push((profile.clone(), Arc::new(venue)));
            } else if !down.contains(&profile.as_str()) {
                listed.push((profile.clone(), Arc::new(venue)));
            }
        }
        let venues: Box<SignalVenues> = Box::new(move |identity| {
            let found = listed.iter().find(|(profile, _)| profile == identity.id());
            found.map(|(_, venue)| Arc::clone(venue))
        });
        (venues, asked)
    }

    /// The scope of everything `profile` does.
    pub(crate) fn scope(&self, profile: &str) -> ExecutionScope {
        ExecutionScope::of_profile(&self.fixture.line_of(profile).identity)
    }

    /// The signal `profile`'s inbox holds under `signal_id`.
    pub(crate) fn recorded(&self, profile: &str, signal_id: &str) -> Option<SignalRecord> {
        let id = SignalId::new(signal_id).expect("a signal id");
        let held = self.store.signal(&self.scope(profile), &id);
        held.expect("the inbox").map(|held| held.record)
    }

    /// How many deliveries of `signal_id` `profile`'s inbox noted.
    pub(crate) fn noted(&self, profile: &str, signal_id: &str) -> usize {
        let id = SignalId::new(signal_id).expect("a signal id");
        let noted = self.store.deliveries(&self.scope(profile), &id);
        noted.expect("the deliveries").len()
    }
}

/// A receipt's state and, where it has one, its refusal.
pub(crate) fn said(receipt: &Value) -> (&str, Option<&str>) {
    (
        receipt["state"]
            .as_str()
            .unwrap_or_else(|| panic!("a receipt: {receipt}")),
        receipt["refusal"].as_str(),
    )
}
