//! The seams every adapter plugs into. An exchange adapter provides
//! [`MarketDataConnector`], [`TradingConnector`] and [`AccountConnector`],
//! all three on the shared [`ExchangeConnector`] base that names the
//! exchange and describes it with [`ExchangeCapabilities`]. A persistence
//! backend provides [`CandleStore`], [`RunJournalStore`], [`SegmentStore`]
//! and [`StoreControl`], the store's own identity and control record; they
//! are in `storage`, re-exported here, and [`JobStore`], a server's bundles
//! and jobs, is in `jobs`; [`PolicyStore`] keeps automation profiles and
//! their policies, and [`ExecutionStore`] the signal inbox, the execution
//! ledger and the event outbox. A transfer between two stores reads
//! a [`TransferSnapshot`] and writes a [`TransferTarget`], both a
//! [`TransferSource`] of rows (`transfer`).
//! [`ExchangeError`] and [`StorageError`] are the two failure channels an
//! engine folds into its own; [`ExchangeErrorKind`] classifies an exchange
//! failure the same way for every exchange.
//!
//! The requests and responses crossing these traits are plain domain types
//! from [`crate::model`]; nothing here names a concrete exchange. Callers
//! obtain connectors from the registry in [`crate::exchange`].
//!
//! The futures contract's connector ports, split by what each may do, are
//! in [`futures`]; [`Clock`] is the time source automation is given;
//! [`KlinePages`] walks a window of candles a page at a time; a
//! [`KlineStream`] brings the candles an exchange pushes as each closes, and
//! a [`UserDataStream`] what moves in an account; and [`submit_once`] looks
//! an order up by its client ID where its request ended with no answer, and
//! never sends it again. A [`Publisher`] is where a market's closed bars go
//! once a store has them: the seam an ingester hands them on through, to a
//! server's sessions or to an adapter written against it (`publisher`). An
//! [`AccessPolicy`] decides who may ask a server for what (`access`), and a
//! [`SignalInbox`] records the deliveries a webhook route takes, each for
//! the profile its [`WebhookRoutes`] selected (`inbox`).

pub mod futures;

mod access;
mod clock;
mod execution;
mod inbox;
mod jobs;
pub(crate) mod klines;
mod policy;
pub(crate) mod publisher;
mod storage;
mod stream;
mod trading;
mod transfer;

pub use access::{
    Access, AccessDenied, AccessPolicy, AllowAll, InvalidAccessToken, JobKind, StaticToken,
};
pub use clock::{Clock, SystemClock};
pub use execution::ExecutionStore;
pub use inbox::{Delivered, InboxError, InvalidWebhookRoute, SignalInbox, WebhookRoutes};
pub use jobs::JobStore;
pub use klines::KlinePages;
pub use policy::PolicyStore;
pub use publisher::{Arrival, CommittedBar, PublishError, Publisher};
pub use storage::{
    CandleQuery, CandleStore, RunJournalStore, SegmentStore, StorageError, StorageErrorKind,
    StoreControl,
};
pub use stream::{KlineStream, StreamEnd, UserDataStream, UserDataUpdate};
pub use trading::{CancelReplaceOutcome, Lookup, ReplaceLeg, submit_once, submit_once_reported};
pub use transfer::{TransferBegun, TransferSnapshot, TransferSource, TransferTarget};

use async_trait::async_trait;
use std::error::Error as StdError;
use std::fmt;
use thiserror::Error;

use crate::model::{
    AccountTrade, AssetBalance, CancelOrderRequest, CancelReplaceRequest, Candle, ExchangeId,
    ExchangeOrder, Interval, KlineRequest, LimitOrderRequest, MarketOrderRequest, ModelError,
    OrderQueryRequest, Symbol, SymbolRules, TimeInForce, TimestampMs, TopOfBook,
};

#[derive(Error, Debug)]
pub enum ExchangeError {
    #[error("transport error")]
    Transport(#[source] Box<dyn StdError + Send + Sync>),

    /// An error the exchange reported: `kind` is the adapter's
    /// classification of it, `code` the exchange's own error code when it
    /// sent one, and `message` its text. Built with [`ExchangeError::api`],
    /// so a field added later breaks no adapter outside this crate.
    #[error("api error: code={code:?} message={message}")]
    #[non_exhaustive]
    Api {
        kind: ExchangeErrorKind,
        code: Option<i64>,
        message: String,
    },

    #[error("missing credentials")]
    MissingCredentials,

    #[error("invalid response: {message}")]
    InvalidResponse { message: String },

    #[error("invalid request: {message}")]
    InvalidRequest { message: String },
}

impl ExchangeError {
    pub fn transport<E>(err: E) -> Self
    where
        E: StdError + Send + Sync + 'static,
    {
        Self::Transport(Box::new(err))
    }

    /// An error the exchange reported, classified as `kind`.
    pub fn api(kind: ExchangeErrorKind, code: Option<i64>, message: impl Into<String>) -> Self {
        Self::Api {
            kind,
            code,
            message: message.into(),
        }
    }

    /// What kind of failure this is, in the terms every exchange shares.
    pub fn kind(&self) -> ExchangeErrorKind {
        match self {
            Self::Transport(_) => ExchangeErrorKind::Transport,
            Self::Api { kind, .. } => *kind,
            Self::MissingCredentials => ExchangeErrorKind::MissingCredentials,
            Self::InvalidResponse { .. } => ExchangeErrorKind::InvalidResponse,
            Self::InvalidRequest { .. } => ExchangeErrorKind::InvalidRequest,
        }
    }
}

/// What kind of failure an [`ExchangeError`] is, in terms every exchange
/// shares, so a caller reacts the same way whichever exchange failed. Each
/// adapter maps its own error codes onto these kinds, and the conformance
/// suite in [`crate::exchange::conformance`] checks the mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ExchangeErrorKind {
    /// No response arrived: connecting, TLS, or the transfer failed. An
    /// order or a cancel that may have reached the exchange is
    /// [`Self::OutcomeUnknown`] instead, so one fails this way only where
    /// its connection was never made.
    Transport,
    /// The exchange answered with something the connector could not read.
    InvalidResponse,
    /// The request was malformed: refused before it was sent, or rejected
    /// by the exchange for its parameters.
    InvalidRequest,
    /// A signed request was attempted without credentials.
    MissingCredentials,
    /// The exchange rejected the credentials, the signature, or their
    /// permissions.
    Unauthorized,
    /// The request's timestamp fell outside the exchange's window: the
    /// local clock disagrees with the exchange's.
    ClockSkew,
    /// Too many requests or too much request weight; back off before
    /// sending more.
    RateLimited,
    /// The exchange refused the request without processing it, because it
    /// is overloaded or shutting down; sending it again is safe. Reported
    /// only when the exchange guarantees nothing was done, so for a server
    /// error only where its documentation says that error did nothing.
    Unavailable,
    /// The exchange failed while handling the request, or no answer came
    /// back to an order or a cancel that may have reached it: the request
    /// may still have taken effect, so look an order up before sending it
    /// again, or it may be placed twice.
    OutcomeUnknown,
    /// The exchange does not list the symbol.
    UnknownSymbol,
    /// No order matches: it never existed, or a cancel found it no longer
    /// open.
    UnknownOrder,
    /// The account lacks the funds for the order.
    InsufficientBalance,
    /// The order breaks the symbol's trading rules: the quantity step or
    /// limits, the price tick, the minimum notional, or the precision.
    RuleViolation,
    /// The exchange refused the request for another reason, such as a
    /// closed market or a duplicate client order id.
    Rejected,
    /// An exchange error the adapter does not classify.
    Other,
}

impl ExchangeErrorKind {
    /// The kind's name as reports print it, such as `rate_limited`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Transport => "transport",
            Self::InvalidResponse => "invalid_response",
            Self::InvalidRequest => "invalid_request",
            Self::MissingCredentials => "missing_credentials",
            Self::Unauthorized => "unauthorized",
            Self::ClockSkew => "clock_skew",
            Self::RateLimited => "rate_limited",
            Self::Unavailable => "unavailable",
            Self::OutcomeUnknown => "outcome_unknown",
            Self::UnknownSymbol => "unknown_symbol",
            Self::UnknownOrder => "unknown_order",
            Self::InsufficientBalance => "insufficient_balance",
            Self::RuleViolation => "rule_violation",
            Self::Rejected => "rejected",
            Self::Other => "other",
        }
    }
}

impl fmt::Display for ExchangeErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<ModelError> for ExchangeError {
    fn from(err: ModelError) -> Self {
        Self::InvalidResponse {
            message: err.to_string(),
        }
    }
}

/// What an exchange supports. Each connector reports the capabilities of
/// the exchange behind it, and callers branch on these — never on
/// [`ExchangeId`] — so a second exchange slots in without touching them.
///
/// A capability that is `false` describes a request the connector rejects
/// or cannot serve. [`Default`] is the empty descriptor, supporting
/// nothing; the structs are `#[non_exhaustive]`, so a connector written
/// outside this crate starts from it and switches on what it supports, and
/// a capability added later cannot break it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ExchangeCapabilities {
    pub orders: OrderCapabilities,
    pub market_data: MarketDataCapabilities,
    pub streams: StreamCapabilities,
}

/// The orders [`TradingConnector`] can place, and how it identifies them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct OrderCapabilities {
    /// Market orders sized in the base asset:
    /// [`MarketOrderRequest::quantity`].
    pub market_by_base_quantity: bool,
    /// Market orders sized in the quote asset:
    /// [`MarketOrderRequest::quote_order_qty`].
    pub market_by_quote_quantity: bool,
    /// Caller-chosen client order ids on new orders, and cancelling or
    /// querying an order by one.
    pub client_order_ids: bool,
    /// Limit orders: [`TradingConnector::submit_limit_order`], with each
    /// time in force the three flags below allow.
    pub limit: bool,
    /// A limit order that rests until it is cancelled: [`TimeInForce::Gtc`].
    pub time_in_force_gtc: bool,
    /// A limit order whose unfilled rest expires at once:
    /// [`TimeInForce::Ioc`].
    pub time_in_force_ioc: bool,
    /// A limit order that fills whole at once or not at all:
    /// [`TimeInForce::Fok`].
    pub time_in_force_fok: bool,
    /// A resting order cancelled and a limit order placed in its stead in
    /// one request, each half answered:
    /// [`TradingConnector::cancel_replace_order`].
    pub cancel_replace: bool,
}

impl OrderCapabilities {
    /// Whether a limit order may rest as `time_in_force` says.
    pub const fn time_in_force(&self, time_in_force: TimeInForce) -> bool {
        self.limit
            && match time_in_force {
                TimeInForce::Gtc => self.time_in_force_gtc,
                TimeInForce::Ioc => self.time_in_force_ioc,
                TimeInForce::Fok => self.time_in_force_fok,
            }
    }
}

/// What [`MarketDataConnector`] can serve.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct MarketDataCapabilities {
    /// The most candles one [`MarketDataConnector::fetch_klines`] call
    /// returns; a larger [`KlineRequest::limit`] is capped to it.
    pub max_klines_per_request: u16,
    /// [`MarketDataConnector::fetch_symbol_rules`]: the exchange's trading
    /// rules for a symbol.
    pub symbol_rules: bool,
    /// [`MarketDataConnector::server_time`]: the exchange's clock.
    pub server_time: bool,
    /// [`MarketDataConnector::top_of_book`]: a market's best bid and ask.
    pub top_of_book: bool,
    /// How long after a candle's close the exchange's pages may still
    /// change its row, in milliseconds, where that is longer than the
    /// second every sync waits before it stores a candle; 0 where the pages
    /// hold a candle's last row as it closes. A pass over the pages stores
    /// no candle sooner after its close, since a stored candle is final.
    ///
    /// A sync that follows the exchange's stream reads the candles before
    /// one the stream closes from the pages on the stream's word, each at
    /// least one interval after its own close and however long this says.
    /// So a connector states no longer a time than the shortest interval it
    /// streams: the wait then holds on both paths.
    pub klines_settle_ms: u32,
}

/// Pushed updates, as opposed to polling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct StreamCapabilities {
    /// Candles pushed as each one closes:
    /// [`MarketDataConnector::stream_klines`].
    pub klines: bool,
    /// An account's orders and balances pushed as they move:
    /// [`AccountConnector::stream_user_data`].
    pub user_data: bool,
}

/// The base every exchange connector shares: which exchange it talks to,
/// what that exchange supports, and whether its endpoint moves real funds.
pub trait ExchangeConnector: Send + Sync {
    fn exchange_id(&self) -> ExchangeId;

    fn capabilities(&self) -> ExchangeCapabilities;

    /// Whether the endpoint is the exchange's production system, where
    /// orders trade real funds — as opposed to a testnet.
    fn is_production(&self) -> bool;
}

/// Public market data: candles, trading rules, and the exchange clock. No
/// credentials needed.
#[async_trait]
pub trait MarketDataConnector: ExchangeConnector {
    async fn fetch_klines(&self, request: &KlineRequest) -> Result<Vec<Candle>, ExchangeError>;

    /// The symbol's trading rules. The market data [`crate::exchange::connect`]
    /// hands out keeps them a while, in a [`crate::exchange::RulesCache`], so
    /// this may answer from the copy it read last without a request.
    async fn fetch_symbol_rules(&self, symbol: &Symbol) -> Result<SymbolRules, ExchangeError>;

    /// The symbol's trading rules as the exchange reports them now: read
    /// past any copy kept, which the read replaces. A connector that keeps
    /// no copy reads them as [`Self::fetch_symbol_rules`] does.
    async fn refresh_symbol_rules(&self, symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
        self.fetch_symbol_rules(symbol).await
    }

    async fn server_time(&self) -> Result<TimestampMs, ExchangeError>;

    /// `symbol`'s `interval` candles as the exchange pushes each one that
    /// closes, over a connection opened now ([`KlineStream`]), where
    /// [`StreamCapabilities::klines`] says the exchange pushes them. A
    /// connector whose exchange does not refuses it as an invalid request,
    /// which is what this method does unless a connector says otherwise.
    async fn stream_klines(
        &self,
        symbol: &Symbol,
        interval: Interval,
    ) -> Result<Box<dyn KlineStream>, ExchangeError> {
        Err(ExchangeError::InvalidRequest {
            message: format!(
                "{} pushes no candles, so {symbol} {interval} cannot be followed by a stream: \
                 poll its pages instead",
                self.exchange_id()
            ),
        })
    }

    /// `symbol`'s best bid and ask as the exchange reports them now, where
    /// [`MarketDataCapabilities::top_of_book`] says it reports them. A
    /// connector whose exchange does not refuses it as an invalid request,
    /// which is what this method does unless a connector says otherwise.
    async fn top_of_book(&self, symbol: &Symbol) -> Result<TopOfBook, ExchangeError> {
        Err(ExchangeError::InvalidRequest {
            message: format!(
                "{} reports no best bid and ask through this connector, so {symbol}'s were not \
                 read",
                self.exchange_id()
            ),
        })
    }
}

/// Placing, cancelling, and looking up orders. Needs credentials.
///
/// An order or a cancel whose request ends with no answer fails as
/// [`ExchangeErrorKind::OutcomeUnknown`], and is never sent again by the
/// connector: its caller looks the order up by its client ID instead
/// ([`submit_once`]).
#[async_trait]
pub trait TradingConnector: ExchangeConnector {
    async fn submit_market_order(
        &self,
        request: &MarketOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError>;

    /// Places a limit order, where [`OrderCapabilities::limit`] and the
    /// order's time in force say the exchange takes one. A connector whose
    /// exchange does not refuses it as an invalid request, which is what
    /// this method does unless a connector says otherwise.
    async fn submit_limit_order(
        &self,
        request: &LimitOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        Err(ExchangeError::InvalidRequest {
            message: format!(
                "{} takes no limit order through this connector, so {} {} {} at {} was not sent",
                self.exchange_id(),
                request.side,
                request.quantity,
                request.symbol,
                request.price
            ),
        })
    }

    async fn cancel_order(
        &self,
        request: &CancelOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError>;

    /// Cancels a resting order and places a limit order in its stead, in
    /// one request, where [`OrderCapabilities::cancel_replace`] says the
    /// exchange takes one. Each half is answered on its own, so `Ok` holds
    /// a cancel that took effect beside a new order that was refused; an
    /// `Err` is a request that no half answered for, an
    /// [`ExchangeErrorKind::OutcomeUnknown`] among them. A connector whose
    /// exchange takes none refuses it as an invalid request, which is what
    /// this method does unless a connector says otherwise.
    async fn cancel_replace_order(
        &self,
        request: &CancelReplaceRequest,
    ) -> Result<CancelReplaceOutcome, ExchangeError> {
        Err(ExchangeError::InvalidRequest {
            message: format!(
                "{} cancels and replaces no order in one request through this connector, so \
                 nothing was sent for {}",
                self.exchange_id(),
                request.cancel.symbol
            ),
        })
    }
    async fn query_order(
        &self,
        request: &OrderQueryRequest,
    ) -> Result<ExchangeOrder, ExchangeError>;
    async fn open_orders(
        &self,
        symbol: Option<&Symbol>,
    ) -> Result<Vec<ExchangeOrder>, ExchangeError>;
}

/// The account: balances and the trade history. Needs credentials.
#[async_trait]
pub trait AccountConnector: ExchangeConnector {
    async fn account_balances(&self) -> Result<Vec<AssetBalance>, ExchangeError>;
    async fn recent_trades(
        &self,
        symbol: &Symbol,
        limit: usize,
    ) -> Result<Vec<AccountTrade>, ExchangeError>;

    /// The account's orders and balances as the exchange pushes each one
    /// that moves, over a connection opened and subscribed now
    /// ([`UserDataStream`]), where [`StreamCapabilities::user_data`] says
    /// the exchange pushes them. A connector whose exchange does not refuses
    /// it as an invalid request, which is what this method does unless a
    /// connector says otherwise.
    ///
    /// A connector may subscribe by a request that carries the API key and
    /// a signature, and every frame after it is the account's. The
    /// WebSocket library, `tungstenite`, logs each frame whole at trace
    /// level: a program that calls this keeps those records out of its
    /// logs, as the `quantforge` binary does at every `--log-level`.
    async fn stream_user_data(&self) -> Result<Box<dyn UserDataStream>, ExchangeError> {
        Err(ExchangeError::InvalidRequest {
            message: format!(
                "{} pushes no account updates, so its orders and balances cannot be followed by a \
                 stream: ask for them instead",
                self.exchange_id()
            ),
        })
    }
}

/// The signed half of an exchange, which needs credentials: the live
/// engine and the operator commands both place orders and read the account.
#[derive(Clone, Copy)]
pub struct SignedConnectors<'a> {
    pub trading: &'a dyn TradingConnector,
    pub account: &'a dyn AccountConnector,
}

impl fmt::Debug for SignedConnectors<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignedConnectors")
            .field("exchange", &self.trading.exchange_id())
            .finish_non_exhaustive()
    }
}
