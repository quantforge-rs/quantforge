//! The futures connector ports of ADR 0002 §1, split by what each may do.
//! Only [`EntryConnector`] opens exposure, and [`ProtectionConnector`] can
//! only reduce it, so a profile that is not armed is given no entry port
//! yet keeps its exits, stop repair and protective close.
//!
//! Every method here is required of every futures adapter, on both venues
//! and in both families. [`FuturesCapabilities`] describes how a venue
//! carries the contract; nothing in it marks an operation unsupported, and
//! a missing operation fails its parity cell. The documentation of these
//! traits is the written contract, which the futures conformance matrix
//! checks against each adapter.
//!
//! Every answer is the venue's, normalized into [`crate::model::futures`]:
//! an acknowledgement is never read as a fill, a value the venue did not
//! report stays unknown, and a venue's own fields, such as its position
//! side or index, never leave its adapter.
//!
//! The protection port is in `protection`, with what a stop's replacement
//! fails with, and the port of an account's private stream in `events`.

mod events;
mod protection;

pub use events::PrivateEventConnector;
pub use protection::{ProtectionConnector, StopReplaceError};

use super::{ExchangeError, ExchangeErrorKind};
use crate::model::futures::{
    AccountSnapshot, ClientOrderId, EntryOrder, FeeRates, FuturesFill, FuturesInstrument,
    FuturesOrder, InstrumentSettings, LedgerRecord, LeverageBracket, OrderAck, OrderLookup,
    OrderLookupGuarantee, PositionSnapshot, PriceSnapshot, Rejection, TimeWindow, UsdIndex,
};
use crate::model::{AccountRef, Asset, Environment, ExchangeId, InstrumentId, Leverage};
use async_trait::async_trait;
use std::fmt;
use std::sync::Arc;

/// How a venue replaces a stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StopReplacement {
    /// The stop is changed in place.
    AmendInPlace,
    /// An untriggered stop cannot be changed, so the adapter bridges: it
    /// places a reduce-only stop for the current quantity and verifies it,
    /// cancels the old stop, places and verifies the new one, then cancels
    /// the bridge.
    Bridge,
}

/// Where an account's ID comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AccountIdSource {
    /// The venue reports one for the keys in use.
    Venue,
    /// The venue gives none, so a fingerprint of the API key stands in,
    /// which mainnet refuses.
    KeyFingerprint,
}

/// How a venue orders its private events.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EventOrder {
    /// Each event carries a sequence number.
    Sequence,
    /// Events carry event times, ordered within one kind of event only.
    EventTime,
}

/// How a venue carries the futures contract. It describes and never opts
/// out: no field here can excuse a required operation. [`Default`] is the
/// most conservative description, the one that assumes least of a venue;
/// an adapter starts from it and states what its venue does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FuturesCapabilities {
    pub stop_replacement: StopReplacement,
    /// Whether a stop can be sent with the entry order; otherwise it is
    /// placed after the first fill.
    pub stop_at_entry: bool,
    /// Whether stops carry client IDs; otherwise their ownership comes
    /// from the ledger.
    pub stop_client_ids: bool,
    /// Whether a cancel says who cancelled; otherwise a vanished stop is
    /// repaired.
    pub cancel_attribution: bool,
    pub account_id: AccountIdSource,
    pub event_order: EventOrder,
    /// What a lookup by client ID can prove.
    pub order_lookup: OrderLookupGuarantee,
    /// How far back the venue's own records of an account reach, its fills
    /// and its ledger: a window that starts earlier is refused, since what
    /// it was answered with could not be told from a whole history.
    pub history_kept_ms: i64,
    /// How long after a fill, or a funding time, the venue may still be
    /// writing the ledger entries of it. A cycle's accounting is final
    /// only on a ledger read later than that after its position closed.
    pub ledger_settle_ms: i64,
    /// How long the venue's private stream may bring nothing, its own
    /// keepalives among it, before the connection is taken for lost: what
    /// a [`StreamHealth`](crate::model::futures::StreamHealth) is judged
    /// stale by.
    pub stream_quiet_ms: i64,
}

impl Default for FuturesCapabilities {
    fn default() -> Self {
        Self {
            stop_replacement: StopReplacement::Bridge,
            stop_at_entry: false,
            stop_client_ids: false,
            cancel_attribution: false,
            account_id: AccountIdSource::KeyFingerprint,
            event_order: EventOrder::EventTime,
            order_lookup: OrderLookupGuarantee::default(),
            history_kept_ms: 0,
            ledger_settle_ms: i64::MAX,
            stream_quiet_ms: 0,
        }
    }
}

/// The base every futures connector shares: the product line it trades,
/// the environment it was built for, and how its venue carries the
/// contract.
pub trait FuturesConnector: Send + Sync {
    /// A linear or inverse product line, never Spot.
    fn exchange_id(&self) -> ExchangeId;

    /// The environment the connector was declared for, never read from its
    /// URL. Signed requests go only to that environment's documented hosts.
    fn environment(&self) -> Environment;

    fn capabilities(&self) -> FuturesCapabilities;
}

/// Whose account the connector's credentials open: signed, read only. A
/// profile's identity is created from it, and held to it again before the
/// profile is routed, so it comes before [`FuturesConnectors`] and is no
/// part of them.
#[async_trait]
pub trait AccountIdentityConnector: FuturesConnector {
    /// The account in the connector's environment, under the ID the venue
    /// gives it. Outside mainnet, where the venue gives none, a fingerprint
    /// of the API key stands in; on mainnet that is an error.
    async fn account_ref(&self) -> Result<AccountRef, ExchangeError>;
}

/// Instrument metadata and prices: public data, read from the connector's
/// own environment, since rules and books differ between environments.
#[async_trait]
pub trait InstrumentConnector: FuturesConnector {
    /// Every instrument the product line lists, whether universe rule 1
    /// keeps it or not. One whose listing cannot be read, or that the
    /// contract refuses, is left out with a warning and never fails the
    /// list: nothing trades on rules that were not read.
    async fn instruments(&self) -> Result<Vec<FuturesInstrument>, ExchangeError>;

    /// The instrument's mark, index and book prices, fetched now. The mark
    /// and the index carry the venue's own time where it states one, so
    /// that a mark price the venue has stopped computing grows old; the
    /// book carries the time it was read.
    async fn prices(&self, instrument: &InstrumentId) -> Result<PriceSnapshot, ExchangeError>;

    /// What one unit of `asset` is worth in USD by the venue's own index,
    /// fetched now, with the venue's name for that index: what an entry's
    /// margin is measured at where the account's margin is one USD pool.
    async fn usd_index(&self, asset: &Asset) -> Result<UsdIndex, ExchangeError>;
}

/// The account's state: signed, read only.
#[async_trait]
pub trait AccountStateConnector: FuturesConnector {
    /// The account's type, wallets and margin pools.
    async fn account(&self) -> Result<AccountSnapshot, ExchangeError>;

    /// Every open position.
    async fn positions(&self) -> Result<Vec<PositionSnapshot>, ExchangeError>;

    /// One instrument's position, flat or not.
    async fn position(&self, instrument: &InstrumentId) -> Result<PositionSnapshot, ExchangeError>;

    /// The instrument's position mode, margin mode and leverage.
    async fn instrument_settings(
        &self,
        instrument: &InstrumentId,
    ) -> Result<InstrumentSettings, ExchangeError>;

    /// The account's leverage brackets for the instrument.
    async fn leverage_brackets(
        &self,
        instrument: &InstrumentId,
    ) -> Result<Vec<LeverageBracket>, ExchangeError>;

    /// The account's fee rates for the instrument.
    async fn fee_rates(&self, instrument: &InstrumentId) -> Result<FeeRates, ExchangeError>;
}

/// Leverage: a setting that changes margin, never exposure.
#[async_trait]
pub trait LeverageConnector: FuturesConnector {
    /// Sets the instrument's leverage and returns what the venue reads back.
    /// It is set only while the position is flat with no orders open, and
    /// only to a leverage the account's own brackets allow: an adapter
    /// refuses anything else before it asks the venue to change it.
    ///
    /// That is a check made before the change, and a venue may have no way
    /// to make the two one step. So a caller holds the position's lease
    /// while it sets a leverage, which keeps its store's other writers
    /// away; an order sent to the account from elsewhere between the check
    /// and the change is not seen.
    ///
    /// An error of kind [`ExchangeErrorKind::OutcomeUnknown`] says the
    /// change may stand: the venue's answer was lost or could not be read,
    /// or what it then holds could not be read back. The caller reads the
    /// instrument's settings before it relies on either leverage.
    async fn set_leverage(
        &self,
        instrument: &InstrumentId,
        leverage: Leverage,
    ) -> Result<Leverage, ExchangeError>;
}

/// The only port that opens exposure.
#[async_trait]
pub trait EntryConnector: FuturesConnector {
    /// Sends a market entry. The answer is an acknowledgement only: its
    /// fills come from [`OrderQueryConnector`] and
    /// [`PrivateEventConnector`]. After an unknown outcome the entry is
    /// looked up, never sent again.
    ///
    /// The venue's own word on the order is final: its rules, the
    /// account's margin and its leverage are held by the venue as the
    /// order arrives, and what it refuses is refused for good, never sized
    /// again and sent a second time.
    ///
    /// An error of kind [`ExchangeErrorKind::OutcomeUnknown`] says the
    /// order may stand: the venue's answer was lost or could not be read,
    /// or the venue already holds an order under the entry's client ID.
    /// [`ExchangeError::rejection`] is `None` for it, and the caller looks
    /// the order up by that ID before anything else.
    async fn submit_entry(&self, order: &EntryOrder) -> Result<OrderAck, ExchangeError>;
}

/// Orders, fills and the ledger: signed, read only.
#[async_trait]
pub trait OrderQueryConnector: FuturesConnector {
    /// The order sent with `client_order_id`. "Not found" proves nothing
    /// before ADR 0002 §9's propagation delay, nor outside the venue's
    /// retention.
    async fn order(
        &self,
        instrument: &InstrumentId,
        client_order_id: &ClientOrderId,
    ) -> Result<OrderLookup, ExchangeError>;

    /// The instrument's open ordinary orders, anyone's.
    async fn open_orders(
        &self,
        instrument: &InstrumentId,
    ) -> Result<Vec<FuturesOrder>, ExchangeError>;

    /// The account's fills on the instrument within `window`, oldest
    /// first: every one of them, however many requests that takes. A fill
    /// names its order by the venue's own ID; where the venue's trade
    /// records carry no client ID, it has none.
    async fn fills(
        &self,
        instrument: &InstrumentId,
        window: TimeWindow,
    ) -> Result<Vec<FuturesFill>, ExchangeError>;

    /// The orders the venue itself placed on the instrument within
    /// `window`, to liquidate its position or to deleverage it, oldest
    /// first: every one of them. Each is read as an order is, and its
    /// origin says which of the two it is.
    ///
    /// Their fills are among [`Self::fills`], under the venue's order ID.
    /// Where a venue's trade records do not say who placed a fill's order,
    /// which a fill without a client ID shows, the fill is read as an
    /// account holder's, and
    /// [`FuturesFill::told_by`](crate::model::futures::FuturesFill::told_by)
    /// tells it by these orders.
    async fn forced_orders(
        &self,
        instrument: &InstrumentId,
        window: TimeWindow,
    ) -> Result<Vec<FuturesOrder>, ExchangeError>;

    /// The account's ledger of the instrument within `window`, oldest
    /// first: every entry the venue booked against it, however many
    /// requests that takes, each once. Funding, fees, realized PnL and
    /// whatever else the venue charged or returned are entries, and a
    /// venue's summary of a close is a record of its own, never added to
    /// the entries it sums.
    ///
    /// An entry is told from another by its product line, its kind and the
    /// venue's ID together
    /// ([`LedgerEntry::key`](crate::model::futures::LedgerEntry::key)): a
    /// venue's IDs are unique within one kind of record alone. What the
    /// venue lists twice is one entry, and two that differ under one key
    /// are an answer that cannot be read.
    ///
    /// A venue writes an entry a while after what it is of
    /// ([`FuturesCapabilities::ledger_settle_ms`]), so a caller that reads
    /// on from where it last read to starts a little before that, and
    /// tells what it already holds by the key.
    ///
    /// A window that starts before what the venue still keeps
    /// ([`FuturesCapabilities::history_kept_ms`]) is refused, unasked, and
    /// so is one of [`Self::fills`] or of [`Self::forced_orders`]: a caller
    /// asks for what can still be read, and holds what came before as
    /// history that is no longer the venue's to give.
    async fn ledger(
        &self,
        instrument: &InstrumentId,
        window: TimeWindow,
    ) -> Result<Vec<LedgerRecord>, ExchangeError>;
}

/// Every port of one product line on one account. All are required; which
/// of them a profile may use, such as no entry port while it is not armed,
/// is decided where profiles are routed.
#[derive(Clone)]
pub struct FuturesConnectors {
    pub instruments: Arc<dyn InstrumentConnector>,
    pub account: Arc<dyn AccountStateConnector>,
    pub leverage: Arc<dyn LeverageConnector>,
    pub entry: Arc<dyn EntryConnector>,
    pub protection: Arc<dyn ProtectionConnector>,
    pub orders: Arc<dyn OrderQueryConnector>,
    pub events: Arc<dyn PrivateEventConnector>,
}

impl fmt::Debug for FuturesConnectors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FuturesConnectors")
            .field("exchange", &self.entry.exchange_id())
            .field("environment", &self.entry.environment())
            .finish_non_exhaustive()
    }
}

impl ExchangeError {
    /// The venue's definitive refusal of the order sent as `refused`, when
    /// this error is one: the venue answered and executed nothing. `None`
    /// for a failed transport, an unreadable answer, an unknown outcome or
    /// an unclassified error, any of which may have executed.
    pub fn rejection(&self, refused: &ClientOrderId) -> Option<Rejection> {
        let kind = self.kind();
        match kind {
            ExchangeErrorKind::InvalidRequest
            | ExchangeErrorKind::MissingCredentials
            | ExchangeErrorKind::Unauthorized
            | ExchangeErrorKind::ClockSkew
            | ExchangeErrorKind::RateLimited
            | ExchangeErrorKind::Unavailable
            | ExchangeErrorKind::UnknownSymbol
            | ExchangeErrorKind::UnknownOrder
            | ExchangeErrorKind::InsufficientBalance
            | ExchangeErrorKind::RuleViolation
            | ExchangeErrorKind::Rejected => Some(Rejection::new(
                refused.clone(),
                kind.as_str(),
                self.to_string(),
            )),
            ExchangeErrorKind::Transport
            | ExchangeErrorKind::InvalidResponse
            | ExchangeErrorKind::OutcomeUnknown
            | ExchangeErrorKind::Other => None,
        }
    }
}
