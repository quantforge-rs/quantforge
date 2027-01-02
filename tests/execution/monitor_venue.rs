//! One account on one product line, played in memory for a monitor: what
//! it holds, its open orders and stops, its fills and its ledger, each as
//! a test sets it, and a stream whose events a test pushes. It keeps what
//! it was asked, and anything that would send is kept as sent, so a test
//! can show that nothing was.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use quantforge::automation::MonitorPorts;
use quantforge::model::futures::{
    AccountKind, AccountSnapshot, ClientOrderId, CloseOrder, ConnectionChange, EventMeta, FeeRates,
    FuturesFill, FuturesOrder, InstrumentSettings, LedgerRecord, LeverageBracket, Liquidation,
    LiquidationGap, MarginMode, OrderAck, OrderLookup, PositionSnapshot, PrivateEvent,
    PrivateEventKind, ProfileIdentity, StopLookup, StopOrder, StopPlacement, StopRef, StopRequest,
    StreamHealth, StreamLoss, StreamState, TimeWindow, WalletBalance,
};
use quantforge::model::{Asset, Environment, ExchangeId, InstrumentId, Leverage, Money};
use quantforge::ports::futures::{
    AccountStateConnector, FuturesCapabilities, FuturesConnector, OrderQueryConnector,
    PrivateEventConnector, ProtectionConnector, StopReplaceError,
};
use quantforge::ports::{Clock, ExchangeError, ExchangeErrorKind};
use rust_decimal::Decimal;
use tokio::sync::mpsc;

use crate::support::Manual;

/// How long the played venue keeps a stream quiet before it is stale.
pub(crate) const QUIET_MS: i64 = 540_000;

/// A read of the played venue that a test can leave unanswered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Silent {
    /// The list of every open position.
    Listing,
    /// One instrument's position.
    Position,
}

/// See the module docs.
pub(crate) struct Played {
    identity: ProfileIdentity,
    clock: Arc<Manual>,
    push: mpsc::UnboundedSender<PrivateEvent>,
    stream: tokio::sync::Mutex<mpsc::UnboundedReceiver<PrivateEvent>>,
    health: Mutex<StreamHealth>,
    /// The positions that hold something.
    pub(crate) held: Mutex<Vec<PositionSnapshot>>,
    pub(crate) open_orders: Mutex<Vec<FuturesOrder>>,
    pub(crate) stops: Mutex<Vec<StopOrder>>,
    pub(crate) fills: Mutex<Vec<FuturesFill>>,
    pub(crate) ledger: Mutex<Vec<LedgerRecord>>,
    /// While set, every read fails as a venue that is down.
    down: AtomicBool,
    /// The read that never answers, while one is set.
    silent: Mutex<Option<Silent>>,
    /// While set, the ledger cannot be read.
    ledger_down: AtomicBool,
    /// Whether each of the next reads of the ledger fails, in their
    /// order, whatever `ledger_down` says.
    ledger_next: Mutex<VecDeque<bool>>,
    /// Every request since the venue began, with none taken away.
    seen: Mutex<Vec<String>>,
    asked: Mutex<Vec<String>>,
    sent: Mutex<Vec<String>>,
}

impl Played {
    pub(crate) fn new(identity: &ProfileIdentity, clock: Arc<Manual>) -> Arc<Self> {
        let (push, stream) = mpsc::unbounded_channel();
        let health = StreamHealth::unopened(clock.now_ms());
        Arc::new(Self {
            identity: identity.clone(),
            clock,
            push,
            stream: tokio::sync::Mutex::new(stream),
            health: Mutex::new(health),
            held: Mutex::default(),
            open_orders: Mutex::default(),
            stops: Mutex::default(),
            fills: Mutex::default(),
            ledger: Mutex::default(),
            down: AtomicBool::new(false),
            silent: Mutex::default(),
            ledger_down: AtomicBool::new(false),
            ledger_next: Mutex::default(),
            seen: Mutex::default(),
            asked: Mutex::default(),
            sent: Mutex::default(),
        })
    }

    /// The ports a host hands the account's monitor.
    pub(crate) fn ports(self: &Arc<Self>) -> MonitorPorts {
        MonitorPorts {
            events: self.clone(),
            account: self.clone(),
            orders: self.clone(),
            protection: self.clone(),
        }
    }

    /// Puts `kind` on the stream, received now.
    pub(crate) fn push(&self, kind: PrivateEventKind) {
        let now_ms = self.clock.now_ms();
        {
            let mut health = self.health.lock().expect("the health");
            match kind {
                PrivateEventKind::Connection(ConnectionChange::Lost) => {
                    health.state = StreamState::Lost;
                    health.since_ms = now_ms;
                    health.losses += 1;
                    health.last_loss = Some(StreamLoss::Broken);
                }
                PrivateEventKind::Connection(_) => {
                    health.state = StreamState::Connected;
                    health.since_ms = now_ms;
                    health.last_frame_ms = Some(now_ms);
                }
                _ => {
                    health.last_frame_ms = Some(now_ms);
                    health.last_event_ms = Some(now_ms);
                }
            }
        }
        let event = PrivateEvent {
            meta: EventMeta {
                received_at_ms: now_ms,
                venue_time_ms: Some(now_ms),
                sequence: None,
            },
            kind,
        };
        self.push.send(event).expect("a stream that takes an event");
    }

    /// From now on every read fails, or answers again.
    pub(crate) fn down(&self, down: bool) {
        self.down.store(down, Ordering::SeqCst);
    }

    /// From now on `read` never answers, or every read answers again.
    pub(crate) fn silent(&self, read: Option<Silent>) {
        *self.silent.lock().expect("the silence") = read;
    }

    /// From now on the ledger cannot be read, or can be again.
    pub(crate) fn ledger_down(&self, down: bool) {
        self.ledger_down.store(down, Ordering::SeqCst);
    }

    /// The next reads of the ledger fail or answer as `fails` says, one
    /// after another, and those after them as before.
    pub(crate) fn ledger_next(&self, fails: &[bool]) {
        let mut next = self.ledger_next.lock().expect("the plan");
        *next = fails.iter().copied().collect();
    }

    /// Every request the venue was ever sent, in the order it came.
    pub(crate) fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("what was seen").clone()
    }

    /// Never answers while the venue is silent on `read`.
    async fn answers(&self, read: Silent) {
        let silent = *self.silent.lock().expect("the silence") == Some(read);
        if silent {
            std::future::pending::<()>().await;
        }
    }

    /// What `instrument` holds from now on: `None` is flat.
    pub(crate) fn holds(&self, instrument: &InstrumentId, snapshot: Option<PositionSnapshot>) {
        let mut held = self.held.lock().expect("the positions");
        held.retain(|position| &position.instrument != instrument);
        held.extend(snapshot);
    }

    /// Every request since the last call, in the order it came.
    pub(crate) fn asked(&self) -> Vec<String> {
        std::mem::take(&mut *self.asked.lock().expect("what was asked"))
    }

    /// Everything that would have sent or cancelled something.
    pub(crate) fn sent(&self) -> Vec<String> {
        self.sent.lock().expect("what was sent").clone()
    }

    fn read(&self, what: String) -> Result<(), ExchangeError> {
        self.seen.lock().expect("what was seen").push(what.clone());
        self.asked.lock().expect("what was asked").push(what);
        if self.down.load(Ordering::SeqCst) {
            let kind = ExchangeErrorKind::Unavailable;
            return Err(ExchangeError::api(kind, None, "the played venue is down"));
        }
        Ok(())
    }

    fn sends(&self, what: &str) -> ExchangeError {
        self.sent.lock().expect("what was sent").push(what.into());
        ExchangeError::InvalidRequest {
            message: format!("the played venue takes no order: {what}"),
        }
    }

    fn no_test_asks(what: &str) -> ExchangeError {
        ExchangeError::InvalidRequest {
            message: format!("no test asks {what}"),
        }
    }

    fn flat(&self, instrument: &InstrumentId) -> PositionSnapshot {
        PositionSnapshot {
            instrument: instrument.clone(),
            exposure: None,
            notional: None,
            leverage: Leverage::new(Decimal::from(5)).expect("a leverage"),
            margin_mode: MarginMode::Cross,
            mark_price: None,
            liquidation: Liquidation::Unavailable(LiquidationGap::NoPosition),
            unrealized_pnl: None,
            margin: None,
            observed_at_ms: self.clock.now_ms(),
        }
    }
}

impl FuturesConnector for Played {
    fn exchange_id(&self) -> ExchangeId {
        let account = self.identity.account_ref();
        ExchangeId::from_parts(account.venue(), self.identity.category())
    }

    fn environment(&self) -> Environment {
        self.identity.account_ref().environment()
    }

    fn capabilities(&self) -> FuturesCapabilities {
        let mut capabilities = FuturesCapabilities::default();
        capabilities.history_kept_ms = 88 * 86_400_000;
        capabilities.ledger_settle_ms = 60_000;
        capabilities.stream_quiet_ms = QUIET_MS;
        capabilities
    }
}

#[async_trait]
impl PrivateEventConnector for Played {
    async fn next_event(&self) -> Result<PrivateEvent, ExchangeError> {
        let mut stream = self.stream.lock().await;
        stream
            .recv()
            .await
            .ok_or_else(|| ExchangeError::InvalidResponse {
                message: "the played stream is gone".to_string(),
            })
    }

    fn health(&self) -> StreamHealth {
        *self.health.lock().expect("the health")
    }
}

#[async_trait]
impl AccountStateConnector for Played {
    async fn account(&self) -> Result<AccountSnapshot, ExchangeError> {
        self.read("account".to_string())?;
        let usdt = |amount: i64| {
            let asset = Asset::new("USDT").expect("an asset");
            Money::new(Decimal::from(amount), asset)
        };
        Ok(AccountSnapshot {
            account: self.identity.account_ref().clone(),
            kind: AccountKind::Standard,
            multi_asset_margin: Some(false),
            wallets: vec![WalletBalance {
                balance: usdt(15_000),
                available: usdt(14_000),
            }],
            pools: Vec::new(),
            observed_at_ms: self.clock.now_ms(),
        })
    }

    async fn positions(&self) -> Result<Vec<PositionSnapshot>, ExchangeError> {
        self.read("positions".to_string())?;
        self.answers(Silent::Listing).await;
        Ok(self.held.lock().expect("the positions").clone())
    }

    async fn position(&self, instrument: &InstrumentId) -> Result<PositionSnapshot, ExchangeError> {
        self.read(format!("position {}", instrument.symbol))?;
        self.answers(Silent::Position).await;
        let held = self.held.lock().expect("the positions");
        let found = held
            .iter()
            .find(|position| &position.instrument == instrument);
        Ok(found.map_or_else(
            || self.flat(instrument),
            |position| PositionSnapshot {
                observed_at_ms: self.clock.now_ms(),
                ..position.clone()
            },
        ))
    }

    async fn instrument_settings(
        &self,
        _instrument: &InstrumentId,
    ) -> Result<InstrumentSettings, ExchangeError> {
        Err(Self::no_test_asks("the instrument's settings"))
    }

    async fn leverage_brackets(
        &self,
        _instrument: &InstrumentId,
    ) -> Result<Vec<LeverageBracket>, ExchangeError> {
        Err(Self::no_test_asks("the leverage brackets"))
    }

    async fn fee_rates(&self, _instrument: &InstrumentId) -> Result<FeeRates, ExchangeError> {
        Err(Self::no_test_asks("the fee rates"))
    }
}

#[async_trait]
impl OrderQueryConnector for Played {
    async fn order(
        &self,
        _instrument: &InstrumentId,
        _client_order_id: &ClientOrderId,
    ) -> Result<OrderLookup, ExchangeError> {
        Err(Self::no_test_asks("an order by its client id"))
    }

    async fn open_orders(
        &self,
        instrument: &InstrumentId,
    ) -> Result<Vec<FuturesOrder>, ExchangeError> {
        self.read(format!("open orders {}", instrument.symbol))?;
        let orders = self.open_orders.lock().expect("the open orders");
        Ok(orders
            .iter()
            .filter(|order| &order.instrument == instrument)
            .cloned()
            .collect())
    }

    async fn fills(
        &self,
        instrument: &InstrumentId,
        window: TimeWindow,
    ) -> Result<Vec<FuturesFill>, ExchangeError> {
        self.read(format!("fills {}", instrument.symbol))?;
        let fills = self.fills.lock().expect("the fills");
        Ok(fills
            .iter()
            .filter(|fill| {
                &fill.instrument == instrument
                    && (window.start_ms()..=window.end_ms()).contains(&fill.time_ms)
            })
            .cloned()
            .collect())
    }

    async fn forced_orders(
        &self,
        instrument: &InstrumentId,
        _window: TimeWindow,
    ) -> Result<Vec<FuturesOrder>, ExchangeError> {
        self.read(format!("forced orders {}", instrument.symbol))?;
        Ok(Vec::new())
    }

    async fn ledger(
        &self,
        instrument: &InstrumentId,
        window: TimeWindow,
    ) -> Result<Vec<LedgerRecord>, ExchangeError> {
        self.read(format!("ledger {}", instrument.symbol))?;
        let planned = self.ledger_next.lock().expect("the plan").pop_front();
        if planned.unwrap_or_else(|| self.ledger_down.load(Ordering::SeqCst)) {
            let kind = ExchangeErrorKind::Unavailable;
            return Err(ExchangeError::api(kind, None, "the played ledger is down"));
        }
        let ledger = self.ledger.lock().expect("the ledger");
        Ok(ledger
            .iter()
            .filter(|record| match record {
                LedgerRecord::Entry(entry) => {
                    entry.instrument.as_ref() == Some(instrument)
                        && (window.start_ms()..=window.end_ms()).contains(&entry.time_ms)
                }
                LedgerRecord::ClosedPnl(_) => false,
            })
            .cloned()
            .collect())
    }
}

#[async_trait]
impl ProtectionConnector for Played {
    async fn submit_close(&self, _order: &CloseOrder) -> Result<OrderAck, ExchangeError> {
        Err(self.sends("a close"))
    }

    async fn cancel_order(
        &self,
        _instrument: &InstrumentId,
        _client_order_id: &ClientOrderId,
    ) -> Result<(), ExchangeError> {
        Err(self.sends("an order's cancel"))
    }

    async fn place_stop(&self, _stop: &StopRequest) -> Result<StopPlacement, ExchangeError> {
        Err(self.sends("a stop"))
    }

    async fn stops(&self, instrument: &InstrumentId) -> Result<Vec<StopOrder>, ExchangeError> {
        self.read(format!("stops {}", instrument.symbol))?;
        let stops = self.stops.lock().expect("the stops");
        Ok(stops
            .iter()
            .filter(|stop| &stop.instrument == instrument)
            .cloned()
            .collect())
    }

    async fn stop(
        &self,
        _instrument: &InstrumentId,
        _stop: &StopRef,
    ) -> Result<StopLookup, ExchangeError> {
        Err(Self::no_test_asks("a stop by its reference"))
    }

    async fn stop_sent_as(
        &self,
        instrument: &InstrumentId,
        _client_order_id: &ClientOrderId,
    ) -> Result<StopLookup, ExchangeError> {
        self.read(format!("stop sent as {}", instrument.symbol))?;
        Ok(StopLookup::NotFound {
            queried_at_ms: self.clock.now_ms(),
        })
    }

    async fn replace_stop(
        &self,
        current: &StopRef,
        _replacement: &StopRequest,
        _bridge: &StopRequest,
    ) -> Result<StopRef, StopReplaceError> {
        Err(StopReplaceError {
            remaining: vec![current.clone()],
            source: self.sends("a stop's replacement"),
        })
    }

    async fn cancel_stop(
        &self,
        _instrument: &InstrumentId,
        _stop: &StopRef,
    ) -> Result<(), ExchangeError> {
        Err(self.sends("a stop's cancel"))
    }
}
