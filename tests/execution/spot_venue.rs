//! A Spot venue a test scripts: what each lookup, cancel-replace, cancel
//! and limit order answers, and the account's balances. It keeps every
//! request it took, and whether the new order's client ID was already in
//! the store when a change that places it was sent.

use std::collections::{HashMap, VecDeque};
use std::str::FromStr;
use std::sync::Mutex;

use async_trait::async_trait;
use quantforge::model::execution::ExecutionScope;
use quantforge::ports::{
    AccountConnector, CancelReplaceOutcome, ExchangeCapabilities, ExchangeConnector, ExchangeError,
    ExchangeErrorKind, OrderCapabilities, TradingConnector,
};
use quantforge::{
    AccountTrade, AssetBalance, CancelOrderRequest, CancelReplaceRequest, ExchangeId,
    ExchangeOrder, ExecutionStore, LimitOrderRequest, MarketOrderRequest, OrderQueryRequest,
    OrderStatus, Side, Symbol, VenueOrderId,
};
use rust_decimal::Decimal;

use crate::support::Manual;

pub(crate) type Answer<T> = Result<T, ExchangeErrorKind>;

#[derive(Default)]
struct Script {
    /// Lookups by `venue:<id>` or `client:<id>`, answered in turn; the last
    /// answer stands.
    queries: HashMap<String, VecDeque<Answer<ExchangeOrder>>>,
    cancel_replaces: VecDeque<Answer<CancelReplaceOutcome>>,
    cancels: VecDeque<Answer<ExchangeOrder>>,
    limits: VecDeque<Answer<ExchangeOrder>>,
    balances: Vec<AssetBalance>,
    sent: Vec<String>,
    limit_orders: Vec<LimitOrderRequest>,
    recorded_first: Vec<bool>,
    /// Whether a cancel-replace never answers.
    stalls: bool,
}

pub(crate) struct SpotVenue<'s> {
    store: &'s dyn ExecutionStore,
    scope: ExecutionScope,
    script: Mutex<Script>,
    /// The clock each cancel moves on, and by how much.
    slow_cancels: Mutex<Option<(&'s Manual, i64)>>,
}

pub(crate) fn d(text: &str) -> Decimal {
    Decimal::from_str(text).expect("a decimal")
}

/// A limit order on BTCUSDT as the venue reports it.
pub(crate) fn limit_order(
    venue_id: &str,
    client_id: &str,
    side: Side,
    status: OrderStatus,
    executed: &str,
) -> ExchangeOrder {
    ExchangeOrder {
        symbol: Symbol::new("BTCUSDT").expect("a symbol"),
        side,
        order_type: "LIMIT".to_string(),
        status,
        order_id: Some(VenueOrderId::new(venue_id).expect("an id")),
        client_order_id: Some(client_id.to_string()),
        requested_qty: Some(d("1.00000")),
        requested_quote_qty: None,
        executed_qty: Some(d(executed)),
        cumulative_quote_qty: Some(Decimal::ZERO),
        avg_price: None,
        transact_time_ms: Some(1),
        fills: Some(Vec::new()),
        raw: serde_json::json!({}),
    }
}

fn failed(kind: ExchangeErrorKind) -> ExchangeError {
    ExchangeError::api(kind, None, format!("scripted {kind}"))
}

impl<'s> SpotVenue<'s> {
    pub(crate) fn new(store: &'s dyn ExecutionStore, scope: &ExecutionScope) -> Self {
        let venue = Self {
            store,
            scope: scope.clone(),
            script: Mutex::new(Script::default()),
            slow_cancels: Mutex::new(None),
        };
        venue.holds(&[("USDT", "100000", "0"), ("BTC", "10", "0")]);
        venue
    }

    fn script(&self) -> std::sync::MutexGuard<'_, Script> {
        self.script.lock().expect("the script")
    }

    /// The balances: asset, free, locked.
    pub(crate) fn holds(&self, balances: &[(&str, &str, &str)]) {
        self.script().balances = balances
            .iter()
            .map(|(asset, free, locked)| AssetBalance {
                asset: asset.to_string(),
                free: d(free),
                locked: d(locked),
            })
            .collect();
    }

    /// A lookup by `key`, `venue:<id>` or `client:<id>`, answers these in
    /// turn.
    pub(crate) fn answers(&self, key: &str, answers: Vec<Answer<ExchangeOrder>>) {
        self.script()
            .queries
            .entry(key.to_string())
            .or_default()
            .extend(answers);
    }

    pub(crate) fn on_cancel_replace(&self, answer: Answer<CancelReplaceOutcome>) {
        self.script().cancel_replaces.push_back(answer);
    }

    /// A cancel-replace is taken and never answered.
    pub(crate) fn stalls(&self) {
        self.script().stalls = true;
    }

    pub(crate) fn on_cancel(&self, answer: Answer<ExchangeOrder>) {
        self.script().cancels.push_back(answer);
    }

    /// Each cancel takes `ms` of `clock`'s time to answer.
    pub(crate) fn cancels_take(&self, clock: &'s Manual, ms: i64) {
        *self.slow_cancels.lock().expect("the slow cancels") = Some((clock, ms));
    }

    pub(crate) fn on_limit(&self, answer: Answer<ExchangeOrder>) {
        self.script().limits.push_back(answer);
    }

    /// Every change sent, by name: `cancel_replace`, `cancel`, `limit`.
    pub(crate) fn sent(&self) -> Vec<String> {
        self.script().sent.clone()
    }

    pub(crate) fn limit_orders(&self) -> Vec<LimitOrderRequest> {
        self.script().limit_orders.clone()
    }

    /// For each change that places an order, whether its client ID was in
    /// the store when it was sent.
    pub(crate) fn recorded_first(&self) -> Vec<bool> {
        self.script().recorded_first.clone()
    }

    fn placing(&self, name: &str, client_id: Option<&str>) {
        let recorded = client_id
            .is_some_and(|id| self.store.order(&self.scope, id).expect("a read").is_some());
        let mut script = self.script();
        script.sent.push(name.to_string());
        script.recorded_first.push(recorded);
    }
}

impl ExchangeConnector for SpotVenue<'_> {
    fn exchange_id(&self) -> ExchangeId {
        self.scope.exchange()
    }

    fn capabilities(&self) -> ExchangeCapabilities {
        let mut capabilities = ExchangeCapabilities::default();
        let mut orders = OrderCapabilities::default();
        orders.limit = true;
        orders.time_in_force_gtc = true;
        orders.cancel_replace = true;
        orders.client_order_ids = true;
        capabilities.orders = orders;
        capabilities
    }

    fn is_production(&self) -> bool {
        false
    }
}

#[async_trait]
impl TradingConnector for SpotVenue<'_> {
    async fn submit_market_order(
        &self,
        _request: &MarketOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        Err(failed(ExchangeErrorKind::InvalidRequest))
    }

    async fn submit_limit_order(
        &self,
        request: &LimitOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        self.placing("limit", request.new_client_order_id.as_deref());
        let mut script = self.script();
        script.limit_orders.push(request.clone());
        script
            .limits
            .pop_front()
            .unwrap_or(Err(ExchangeErrorKind::InvalidRequest))
            .map_err(failed)
    }

    async fn cancel_order(
        &self,
        _request: &CancelOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        self.script().sent.push("cancel".to_string());
        if let Some((clock, ms)) = *self.slow_cancels.lock().expect("the slow cancels") {
            clock.advance(ms);
        }
        self.script()
            .cancels
            .pop_front()
            .unwrap_or(Err(ExchangeErrorKind::UnknownOrder))
            .map_err(failed)
    }

    async fn cancel_replace_order(
        &self,
        request: &CancelReplaceRequest,
    ) -> Result<CancelReplaceOutcome, ExchangeError> {
        self.placing(
            "cancel_replace",
            request.replacement.new_client_order_id.as_deref(),
        );
        let stalls = self.script().stalls;
        if stalls {
            std::future::pending::<()>().await;
        }
        let mut script = self.script();
        script.limit_orders.push(request.replacement.clone());
        script
            .cancel_replaces
            .pop_front()
            .unwrap_or(Err(ExchangeErrorKind::InvalidRequest))
            .map_err(failed)
    }

    async fn query_order(
        &self,
        request: &OrderQueryRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        let key = match (&request.order_id, &request.client_order_id) {
            (Some(venue), _) => format!("venue:{venue}"),
            (None, Some(client)) => format!("client:{client}"),
            (None, None) => return Err(failed(ExchangeErrorKind::InvalidRequest)),
        };
        let mut script = self.script();
        let Some(answers) = script.queries.get_mut(&key) else {
            return Err(failed(ExchangeErrorKind::UnknownOrder));
        };
        let answer = if answers.len() > 1 {
            answers.pop_front()
        } else {
            answers.front().cloned()
        };
        answer
            .unwrap_or(Err(ExchangeErrorKind::UnknownOrder))
            .map_err(failed)
    }

    async fn open_orders(
        &self,
        _symbol: Option<&Symbol>,
    ) -> Result<Vec<ExchangeOrder>, ExchangeError> {
        Ok(Vec::new())
    }
}

#[async_trait]
impl AccountConnector for SpotVenue<'_> {
    async fn account_balances(&self) -> Result<Vec<AssetBalance>, ExchangeError> {
        Ok(self.script().balances.clone())
    }

    async fn recent_trades(
        &self,
        _symbol: &Symbol,
        _limit: usize,
    ) -> Result<Vec<AccountTrade>, ExchangeError> {
        Ok(Vec::new())
    }
}
