//! An exchange that trades BTCUSDT for one account, in memory and on the
//! test's clock: it takes market orders and answers them, or loses their
//! answers; it fills them and what rests on its books, lists the trades,
//! and pushes each change on the account's stream while one is open. A test
//! says what each stream and each order comes to, and reads back what was
//! asked of it.

use quantforge::{
    AccountConnector, AccountTrade, AssetBalance, CancelOrderRequest, Candle, ExchangeCapabilities,
    ExchangeConnector, ExchangeError, ExchangeErrorKind, ExchangeId, ExchangeOrder, Fill,
    KlineRequest, MarketDataConnector, MarketOrderRequest, OrderQueryRequest, OrderStatus,
    OrderUpdate, Side, StreamEnd, Symbol, SymbolRules, TimestampMs, TradingConnector,
    UserDataEvent, UserDataStream, UserDataUpdate, VenueOrderId, VenueTradeId, now_utc_ms,
};
use rust_decimal::Decimal;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep_until};

pub fn decimal(text: &str) -> Decimal {
    text.parse().expect("a decimal")
}

pub fn symbol(text: &str) -> Symbol {
    Symbol::new(text).expect("a symbol")
}

/// What a request for the account's stream comes to.
pub enum Opening {
    /// A stream, after as long as it says.
    Opens(Duration),
    Fails(ExchangeError),
    /// Nothing: no answer comes.
    Hangs,
}

/// How a market order's request is answered. But for a refusal, the order
/// fills as it arrives, in two trades.
pub enum Answer {
    /// With the filled order and its fills.
    Fills,
    /// The same, after as long as it says.
    Late(Duration),
    /// Never.
    None,
    /// As lost, after as long as it says.
    Lost(Duration),
    /// With the exchange's refusal, which it also reports on the stream.
    Refusal(ExchangeError),
}

/// One request, by what it was, and how long after the exchange was made it
/// came.
pub type Asked = (Duration, String);

pub struct Exchange {
    shared: Arc<Shared>,
    streams_user_data: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Notify,
    made: Instant,
}

#[derive(Default)]
struct State {
    /// The market's candles, each with how long after the exchange was made
    /// it closes.
    bars: Vec<(Duration, Candle)>,
    openings: VecDeque<Opening>,
    answers: VecDeque<Answer>,
    /// Whether a stream is open, and how many were so far.
    open: bool,
    opened: u64,
    /// Whether what moves is pushed at all.
    mute: bool,
    /// How long after it happened a change is pushed.
    pushes_after: Duration,
    /// Whether no lookup of an order is answered.
    loses_lookups: bool,
    /// Until when the next lookup of an order is held up, and when the one
    /// that was came, both by this machine's clock.
    holds_a_lookup_until: Option<TimestampMs>,
    held_up_since: Option<TimestampMs>,
    /// How many of the next requests for the open orders fail.
    loses_open_orders: usize,
    /// How often the report of each of the next fills is pushed; once, of
    /// any after them.
    reported: VecDeque<usize>,
    /// What a market order fills in, before what is left of it.
    parts: Vec<Decimal>,
    /// Whether the fee of a buy is taken from the account's BNB.
    charges_bnb: bool,
    pushed: VecDeque<(Instant, Result<UserDataUpdate, ExchangeError>)>,
    orders: Vec<ExchangeOrder>,
    trades: Vec<AccountTrade>,
    /// When each of `trades` was made, and how long after that it is listed.
    traded: Vec<Instant>,
    lists_after: Duration,
    /// How long a request for the balances takes, and one for the market's
    /// rules.
    balances_after: Duration,
    rules_after: Duration,
    base: Balance,
    quote: Balance,
    asked: Vec<Asked>,
}

#[derive(Clone, Copy, Default)]
struct Balance {
    free: Decimal,
    locked: Decimal,
}

impl Exchange {
    /// An account with 1,000 USDT and no BTC, on an exchange that pushes
    /// its orders and balances. `bars` are the market's candles, each with
    /// how long from now it closes; the first request for them, which is a
    /// run's as it warms up, finds none.
    pub fn new(bars: Vec<(Duration, Candle)>) -> Self {
        let state = State {
            bars,
            parts: vec![decimal("0.004")],
            quote: Balance {
                free: decimal("1000.00000000"),
                locked: decimal("0.00000000"),
            },
            base: Balance {
                free: decimal("0.00000000"),
                locked: decimal("0.00000000"),
            },
            ..State::default()
        };
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(state),
                changed: Notify::new(),
                made: Instant::now(),
            }),
            streams_user_data: true,
        }
    }

    /// The same exchange, which pushes nothing of an account.
    pub fn without_streams(mut self) -> Self {
        self.streams_user_data = false;
        self
    }

    /// The next requests for a stream come to `openings`, and any after them
    /// open one.
    pub fn opening(self, openings: impl IntoIterator<Item = Opening>) -> Self {
        self.state().openings.extend(openings);
        self
    }

    /// The next market orders are answered as `answers` say, and any after
    /// them as filled.
    pub fn answering(self, answers: impl IntoIterator<Item = Answer>) -> Self {
        self.state().answers.extend(answers);
        self
    }

    /// Every change is pushed `after` it happened.
    pub fn pushing_after(self, after: Duration) -> Self {
        self.state().pushes_after = after;
        self
    }

    /// Every lookup of an order fails, once the stream has brought whatever
    /// was due by then.
    pub fn losing_lookups(self) -> Self {
        self.state().loses_lookups = true;
        self
    }

    /// The next lookup of an order finds what is there as it comes, and says
    /// so only once `until_ms` is past by this machine's clock, by which a
    /// run dates its orders and which runs on while the test's stands.
    pub fn holding_a_lookup_until(self, until_ms: TimestampMs) -> Self {
        self.state().holds_a_lookup_until = Some(until_ms);
        self
    }

    /// When the lookup that was held up came, by that clock.
    pub fn held_up_since(&self) -> TimestampMs {
        self.state().held_up_since.expect("a lookup held up")
    }

    /// The next `times` requests for the open orders fail.
    pub fn losing_open_orders(self, times: usize) -> Self {
        self.state().loses_open_orders = times;
        self
    }

    /// A trade is listed among the account's `after` it was made.
    pub fn listing_trades_after(self, after: Duration) -> Self {
        self.state().lists_after = after;
        self
    }

    /// The stream loses the report of each of the next `fills` fills, and
    /// brings the balances they left.
    pub fn losing_reports_of(self, fills: usize) -> Self {
        self.bringing(vec![0; fills])
    }

    /// The stream brings the report of each of the next fills as many times
    /// as `times` says, and the balances it left once.
    pub fn bringing(self, times: impl IntoIterator<Item = usize>) -> Self {
        self.state().reported = times.into_iter().collect();
        self
    }

    /// The fee of a buy comes off nothing it bought: the account pays it in
    /// BNB.
    pub fn charging_bnb(self) -> Self {
        self.state().charges_bnb = true;
        self
    }

    /// A market order fills in `parts`, and then what is left of it.
    pub fn filling_in(self, parts: &[&str]) -> Self {
        self.state().parts = parts.iter().map(|part| decimal(part)).collect();
        self
    }

    /// Pushes no change from here on, or pushes them again.
    pub fn mute(&self, mute: bool) {
        self.state().mute = mute;
    }

    /// A request for the balances is answered `after` it came, from here on.
    pub fn answers_balances_after(&self, after: Duration) {
        self.state().balances_after = after;
    }

    /// A request for the market's rules is answered `after` it came, from
    /// here on.
    pub fn answers_rules_after(&self, after: Duration) {
        self.state().rules_after = after;
    }

    /// Lists none of the account's trades from here on, as an exchange that
    /// lists the latest does of one that has traded much since.
    pub fn lists_no_trades(&self) {
        self.state().lists_after = Duration::from_secs(365 * 86_400);
    }

    /// The account holds `free` BTC from here on, and is told of nothing.
    pub fn holds_base(&self, free: &str) {
        self.state().base.free = decimal(free);
    }

    /// `locked` BTC of the account's is locked from here on, and it is told
    /// of nothing.
    pub fn locks_base(&self, locked: &str) {
        self.state().base.locked = decimal(locked);
    }

    /// Every request so far.
    pub fn asked(&self) -> Vec<Asked> {
        self.state().asked.clone()
    }

    /// How often each request that starts with `what` came.
    pub fn times_asked(&self, what: &str) -> usize {
        let state = self.state();
        let asked = state.asked.iter();
        asked.filter(|(_, asked)| asked.starts_with(what)).count()
    }

    /// Returns once `what` has been asked `times` times, and fails where it
    /// is not within a day.
    pub async fn asked_times(&self, what: &str, times: usize) {
        let asked = async {
            loop {
                let changed = self.shared.changed.notified();
                if self.times_asked(what) >= times {
                    return;
                }
                changed.await;
            }
        };
        let within = Duration::from_secs(86_400);
        if tokio::time::timeout(within, asked).await.is_err() {
            panic!(
                "{what} was asked {} times, not {times}",
                self.times_asked(what)
            );
        }
    }

    /// Ends the open stream as `end`.
    pub fn end_stream(&self, end: StreamEnd) {
        self.over(Ok(UserDataUpdate::Ended(end)));
    }

    /// Breaks the open stream off with `error`.
    pub fn cut_stream(&self, error: ExchangeError) {
        self.over(Err(error));
    }

    fn over(&self, how: Result<UserDataUpdate, ExchangeError>) {
        let mut state = self.state();
        state.open = false;
        state.pushed.push_back((Instant::now(), how));
        drop(state);
        self.shared.changed.notify_waiters();
    }

    /// Pushes `event`, if a stream is open.
    pub fn push(&self, event: UserDataEvent) {
        self.state().push(event);
        self.shared.changed.notify_waiters();
    }

    /// Rests a limit buy of `qty` BTC at 9,000 on the books as `client_id`,
    /// which somebody else sent, and returns its ID.
    pub fn rests(&self, client_id: &str, qty: &str) -> VenueOrderId {
        let mut state = self.state();
        let id = state.place(client_id, Side::Buy, "LIMIT", Some(decimal(qty)), None);
        drop(state);
        self.shared.changed.notify_waiters();
        id
    }

    /// Fills `qty` more of the order `id` at `price`.
    pub fn fills(&self, id: &VenueOrderId, qty: &str, price: &str) {
        self.state().fill(id, decimal(qty), decimal(price));
        self.shared.changed.notify_waiters();
    }

    /// Cancels the order `id`, as whoever sent it does.
    pub fn cancels(&self, id: &VenueOrderId) {
        let mut state = self.state();
        let mut orders = state.orders.iter_mut();
        let order = orders.find(|order| order.order_id.as_ref() == Some(id));
        order.expect("an order placed").status = OrderStatus::Canceled;
        state.report(id, None);
        drop(state);
        self.shared.changed.notify_waiters();
    }

    /// Has the exchange say from now on that the order `id` is `status`,
    /// whatever has executed of it.
    pub fn says(&self, id: &VenueOrderId, status: OrderStatus) {
        let mut state = self.state();
        let mut orders = state.orders.iter_mut();
        let order = orders.find(|order| order.order_id.as_ref() == Some(id));
        order.expect("an order placed").status = status;
    }

    /// The order `id`, as it stands.
    pub fn order(&self, id: &VenueOrderId) -> ExchangeOrder {
        let state = self.state();
        let found = state.find(id).expect("an order placed");
        found.clone()
    }

    /// Fills the order a market order sent as `client_id` is, as if the
    /// exchange had taken its request before now.
    pub fn takes(&self, client_id: &str, side: Side, quote: &str) -> VenueOrderId {
        let mut state = self.state();
        let id = state.place(client_id, side, "MARKET", None, Some(decimal(quote)));
        state.fill_whole(&id);
        drop(state);
        self.shared.changed.notify_waiters();
        id
    }

    /// Sells `qty` BTC at once as `client_id`, which somebody sent, and
    /// returns its ID.
    pub fn sells(&self, client_id: &str, qty: &str) -> VenueOrderId {
        let mut state = self.state();
        let qty = Some(decimal(qty));
        let id = state.place(client_id, Side::Sell, "MARKET", qty, None);
        state.fill_whole(&id);
        drop(state);
        self.shared.changed.notify_waiters();
        id
    }

    /// Reports the order `request` asks for as refused, which reaches no
    /// book, so that nothing finds it.
    fn refuse(&self, client_id: &str, request: &MarketOrderRequest) {
        let mut state = self.state();
        state.place(
            client_id,
            request.side,
            "MARKET",
            request.quantity,
            request.quote_order_qty,
        );
        let mut order = state.orders.pop().expect("an order placed");
        order.status = OrderStatus::Rejected;
        state.pushed.pop_back();
        state.push(UserDataEvent::Order(Box::new(OrderUpdate {
            order,
            trade: None,
        })));
        drop(state);
        self.shared.changed.notify_waiters();
    }

    /// Returns once the stream has brought every update that is due.
    async fn brought(&self) {
        loop {
            let changed = self.shared.changed.notified();
            let now = Instant::now();
            if self.state().pushed.iter().all(|(at, _)| *at > now) {
                return;
            }
            changed.await;
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.shared.state()
    }

    /// Notes a request.
    fn note(&self, what: impl Into<String>) {
        let at = self.shared.made.elapsed();
        self.state().asked.push((at, what.into()));
        self.shared.changed.notify_waiters();
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("the exchange's state")
    }
}

impl State {
    fn push(&mut self, event: UserDataEvent) {
        if self.open && !self.mute {
            let at = Instant::now() + self.pushes_after;
            self.pushed
                .push_back((at, Ok(UserDataUpdate::Event(event))));
        }
    }

    fn find(&self, id: &VenueOrderId) -> Option<&ExchangeOrder> {
        self.orders
            .iter()
            .find(|order| order.order_id.as_ref() == Some(id))
    }

    fn place(
        &mut self,
        client_id: &str,
        side: Side,
        order_type: &str,
        qty: Option<Decimal>,
        quote: Option<Decimal>,
    ) -> VenueOrderId {
        let id = VenueOrderId::new((100 + self.orders.len()).to_string()).expect("an order id");
        self.orders.push(ExchangeOrder {
            symbol: symbol("BTCUSDT"),
            side,
            order_type: order_type.to_string(),
            status: OrderStatus::New,
            order_id: Some(id.clone()),
            client_order_id: Some(client_id.to_string()),
            requested_qty: qty,
            requested_quote_qty: quote,
            executed_qty: Some(Decimal::ZERO),
            cumulative_quote_qty: Some(Decimal::ZERO),
            avg_price: None,
            transact_time_ms: Some(now_utc_ms()),
            fills: None,
            raw: serde_json::json!({}),
        });
        self.report(&id, None);
        id
    }

    /// Fills a market order: of a buy's 100 USDT, 0.004 BTC at 10,000 and
    /// 0.006 at 10,001, unless a test names other parts, each with a tenth
    /// of a percent of it as the fee; a sell whole, at the same prices, with
    /// its fee in USDT.
    fn fill_whole(&mut self, id: &VenueOrderId) {
        let order = self.find(id).expect("an order placed").clone();
        let mut left = order.requested_qty.unwrap_or(decimal("0.010"));
        let mut price = decimal("10000");
        for part in self.parts.clone().into_iter().chain([left]) {
            let part = part.min(left);
            if part.is_zero() {
                break;
            }
            self.fill(id, part, price);
            left -= part;
            price = decimal("10001");
        }
    }

    fn fill(&mut self, id: &VenueOrderId, qty: Decimal, price: Decimal) {
        // One time for the order and its trade: a clock read for each would
        // date them apart where a millisecond ends in between.
        let at_ms = now_utc_ms();
        let trade_id = VenueTradeId::new((1 + self.trades.len()).to_string()).expect("a trade id");
        let order = self
            .orders
            .iter_mut()
            .find(|order| order.order_id.as_ref() == Some(id))
            .expect("an order placed");
        let quote = qty * price;
        let executed = order.executed_qty.unwrap_or_default() + qty;
        order.executed_qty = Some(executed);
        order.cumulative_quote_qty = Some(order.cumulative_quote_qty.unwrap_or_default() + quote);
        order.transact_time_ms = Some(at_ms);
        // A market buy by a quote amount fills 0.01 BTC.
        let whole = order.requested_qty.unwrap_or(decimal("0.010"));
        order.status = if executed >= whole {
            OrderStatus::Filled
        } else {
            OrderStatus::PartiallyFilled
        };
        let rate = decimal("0.001");
        let (fee, asset) = match order.side {
            Side::Buy if self.charges_bnb => {
                self.base.free += qty;
                self.quote.free -= quote;
                (quote * decimal("0.00001"), "BNB")
            }
            Side::Buy => {
                self.base.free += qty * (Decimal::ONE - rate);
                self.quote.free -= quote;
                (qty * rate, "BTC")
            }
            Side::Sell => {
                self.base.free -= qty;
                self.quote.free += quote * (Decimal::ONE - rate);
                (quote * rate, "USDT")
            }
        };
        let trade = AccountTrade {
            symbol: order.symbol.clone(),
            trade_id,
            order_id: id.clone(),
            side: order.side,
            price,
            qty,
            quote_qty: quote,
            commission: fee,
            commission_asset: Some(asset.to_string()),
            time_ms: at_ms,
        };
        self.trades.push(trade.clone());
        self.traded.push(Instant::now());
        for _ in 0..self.reported.pop_front().unwrap_or(1) {
            self.report(id, Some(trade.clone()));
        }
        let balances = self.balances();
        self.push(UserDataEvent::Balances {
            balances,
            time_ms: at_ms,
        });
    }

    fn report(&mut self, id: &VenueOrderId, trade: Option<AccountTrade>) {
        let order = self.find(id).expect("an order placed").clone();
        self.push(UserDataEvent::Order(Box::new(OrderUpdate { order, trade })));
    }

    fn balances(&self) -> Vec<AssetBalance> {
        [
            ("USDT", self.quote),
            ("BNB", Balance::default()),
            ("BTC", self.base),
        ]
        .map(|(asset, balance)| AssetBalance {
            asset: asset.to_string(),
            free: balance.free,
            locked: balance.locked,
        })
        .to_vec()
    }
}

/// One subscription to the account.
struct Stream {
    shared: Arc<Shared>,
    name: String,
}

#[async_trait::async_trait]
impl UserDataStream for Stream {
    fn subscription(&self) -> &str {
        &self.name
    }

    async fn next_update(&mut self) -> Result<UserDataUpdate, ExchangeError> {
        loop {
            let changed = self.shared.changed.notified();
            let due = {
                let mut state = self.shared.state();
                match state.pushed.front() {
                    Some((at, _)) if *at > Instant::now() => Some(*at),
                    Some(_) => {
                        let (_, update) = state.pushed.pop_front().expect("an update");
                        self.shared.changed.notify_waiters();
                        return update;
                    }
                    None => None,
                }
            };
            match due {
                Some(at) => tokio::select! {
                    () = sleep_until(at) => {}
                    () = changed => {}
                },
                None => changed.await,
            }
        }
    }
}

impl ExchangeConnector for Exchange {
    fn exchange_id(&self) -> ExchangeId {
        ExchangeId::BinanceSpot
    }

    fn capabilities(&self) -> ExchangeCapabilities {
        let mut capabilities = ExchangeCapabilities::default();
        capabilities.streams.user_data = self.streams_user_data;
        capabilities
    }

    fn is_production(&self) -> bool {
        false
    }
}

#[async_trait::async_trait]
impl MarketDataConnector for Exchange {
    async fn fetch_klines(&self, request: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
        self.note("klines");
        // The first request is the run's as it warms up, which is to end on
        // the bars its store holds: the exchange's are for it to decide on.
        let warming_up = self.times_asked("klines") == 1;
        let now = self.shared.made.elapsed();
        let state = self.state();
        let closed = state.bars.iter().filter(|(closes, bar)| {
            !warming_up
                && *closes <= now
                && request
                    .start_time_ms
                    .is_none_or(|start| bar.open_time_ms >= start)
                && request
                    .end_time_ms
                    .is_none_or(|end| bar.open_time_ms <= end)
        });
        Ok(closed.map(|(_, bar)| bar.clone()).collect())
    }

    async fn fetch_symbol_rules(&self, symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
        let after = self.state().rules_after;
        if !after.is_zero() {
            tokio::time::sleep(after).await;
        }
        let step = Some(decimal("0.001"));
        Ok(SymbolRules {
            symbol: symbol.clone(),
            base_asset: "BTC".to_string(),
            quote_asset: "USDT".to_string(),
            min_qty: step,
            max_qty: None,
            step_size: step,
            market_min_qty: step,
            market_max_qty: None,
            market_step_size: step,
            min_notional: Some(Decimal::from(10)),
            tick_size: Some(decimal("0.01")),
            min_price: Some(decimal("0.01")),
            max_price: None,
        })
    }

    async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
        unreachable!("no run asks for the exchange's clock")
    }
}

#[async_trait::async_trait]
impl AccountConnector for Exchange {
    async fn account_balances(&self) -> Result<Vec<AssetBalance>, ExchangeError> {
        self.note("balances");
        let after = self.state().balances_after;
        if !after.is_zero() {
            tokio::time::sleep(after).await;
        }
        Ok(self.state().balances())
    }

    async fn recent_trades(
        &self,
        symbol: &Symbol,
        limit: usize,
    ) -> Result<Vec<AccountTrade>, ExchangeError> {
        assert_eq!(symbol.as_str(), "BTCUSDT");
        self.note("trades");
        let state = self.state();
        let now = Instant::now();
        let made = state.trades.iter().zip(&state.traded);
        let listed: Vec<AccountTrade> = made
            .filter(|(_, made)| **made + state.lists_after <= now)
            .map(|(trade, _)| trade.clone())
            .collect();
        let from = listed.len().saturating_sub(limit);
        Ok(listed[from..].to_vec())
    }

    async fn stream_user_data(&self) -> Result<Box<dyn UserDataStream>, ExchangeError> {
        self.note("stream");
        let opening = self.state().openings.pop_front();
        match opening {
            Some(Opening::Hangs) => std::future::pending().await,
            Some(Opening::Fails(error)) => return Err(error),
            Some(Opening::Opens(after)) => tokio::time::sleep(after).await,
            None => {}
        }
        let mut state = self.state();
        state.opened += 1;
        state.open = true;
        state.pushed.clear();
        Ok(Box::new(Stream {
            shared: Arc::clone(&self.shared),
            name: (state.opened - 1).to_string(),
        }))
    }
}

#[async_trait::async_trait]
impl TradingConnector for Exchange {
    async fn open_orders(
        &self,
        symbol: Option<&Symbol>,
    ) -> Result<Vec<ExchangeOrder>, ExchangeError> {
        assert_eq!(symbol.map(Symbol::as_str), Some("BTCUSDT"));
        self.note("open orders");
        let mut state = self.state();
        if let Some(left) = state.loses_open_orders.checked_sub(1) {
            state.loses_open_orders = left;
            return Err(ExchangeError::transport(std::io::Error::other(
                "the connection broke off",
            )));
        }
        let orders = state.orders.iter();
        Ok(orders
            .filter(|order| !order.status.is_terminal())
            .cloned()
            .collect())
    }

    async fn submit_market_order(
        &self,
        request: &MarketOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        let client_id = request.new_client_order_id.as_deref().expect("a client id");
        self.note(format!("order {client_id}"));
        let answer = self.state().answers.pop_front().unwrap_or(Answer::Fills);
        if let Answer::Refusal(error) = answer {
            self.refuse(client_id, request);
            // Late, so that the report comes first.
            tokio::time::sleep(Duration::from_secs(1)).await;
            return Err(error);
        }
        let (order, fills) = {
            let mut state = self.state();
            let id = state.place(
                client_id,
                request.side,
                "MARKET",
                request.quantity,
                request.quote_order_qty,
            );
            state.fill_whole(&id);
            let trades = state.trades.iter().filter(|trade| trade.order_id == id);
            let fills: Vec<Fill> = trades
                .map(|trade| Fill {
                    price: trade.price,
                    qty: trade.qty,
                    commission: trade.commission,
                    commission_asset: trade.commission_asset.clone(),
                    trade_id: Some(trade.trade_id.clone()),
                })
                .collect();
            (state.find(&id).expect("the order").clone(), fills)
        };
        self.shared.changed.notify_waiters();
        let filled = ExchangeOrder {
            fills: Some(fills),
            ..order
        };
        match answer {
            Answer::Fills => Ok(filled),
            Answer::Late(after) => {
                tokio::time::sleep(after).await;
                Ok(filled)
            }
            Answer::Lost(after) => {
                tokio::time::sleep(after).await;
                Err(ExchangeError::api(
                    ExchangeErrorKind::OutcomeUnknown,
                    None,
                    "no answer came back",
                ))
            }
            Answer::None | Answer::Refusal(_) => std::future::pending().await,
        }
    }

    async fn cancel_order(
        &self,
        _request: &CancelOrderRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        unreachable!("no run cancels an order")
    }

    async fn query_order(
        &self,
        request: &OrderQueryRequest,
    ) -> Result<ExchangeOrder, ExchangeError> {
        let by = match (&request.order_id, &request.client_order_id) {
            (Some(id), None) => id.to_string(),
            (None, Some(id)) => id.clone(),
            both => unreachable!("a lookup names an order once: {both:?}"),
        };
        self.note(format!("query {by}"));
        if self.state().loses_lookups {
            self.brought().await;
            return Err(ExchangeError::transport(std::io::Error::other(
                "the connection broke off",
            )));
        }
        let mut state = self.state();
        let found = state.orders.iter().rev().find(|order| {
            order.order_id.as_ref().map(ToString::to_string).as_ref() == Some(&by)
                || order.client_order_id.as_ref() == Some(&by)
        });
        let found = found.cloned();
        if let Some(until_ms) = state.holds_a_lookup_until.take() {
            state.held_up_since = Some(now_utc_ms());
            while now_utc_ms() <= until_ms {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        found.ok_or_else(|| {
            ExchangeError::api(
                ExchangeErrorKind::UnknownOrder,
                Some(-2013),
                "Order does not exist.",
            )
        })
    }
}
