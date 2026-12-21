//! Symbol rules kept between reads. The market data [`super::connect`]
//! hands out answers a request for a symbol's rules from the copy it read
//! last, for [`RULES_TTL`], and reads them again after that, or at once
//! when asked to refresh. A failed read is never kept: the next request
//! asks the exchange again. Nor is a read that was under way as a refresh
//! of the same symbol started or ended: its caller has its answer, and what
//! the refresh leaves, its rules or no copy where it failed, stands.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;

use crate::ports::{
    Clock, ExchangeCapabilities, ExchangeConnector, ExchangeError, KlineStream,
    MarketDataConnector, SystemClock,
};
use crate::{
    Candle, ExchangeId, Interval, KlineRequest, Symbol, SymbolRules, TimestampMs, TopOfBook,
};

/// How long a symbol's rules are kept before they are read again.
/// Exchanges change a market's rules rarely, and announce it ahead; a live
/// run reads them afresh when it starts.
pub const RULES_TTL: Duration = Duration::from_secs(15 * 60);

/// Market data that keeps each symbol's rules for a while, and passes
/// everything else through to the connector it wraps.
pub struct RulesCache {
    inner: Arc<dyn MarketDataConnector>,
    ttl: Duration,
    clock: Arc<dyn Clock>,
    entries: Mutex<HashMap<Symbol, Entry>>,
}

/// What the cache holds of a symbol: its rules, where a read kept them,
/// and the count of their refreshes.
#[derive(Default)]
struct Entry {
    kept: Option<Kept>,
    refreshes: Refreshes,
}

/// How many refreshes of a symbol have started, and how many have ended:
/// what a read notes as it starts, and compares as it ends.
#[derive(Clone, Copy, Default, PartialEq)]
struct Refreshes {
    started: u64,
    ended: u64,
}

/// A symbol's rules, and when the read that returned them started.
struct Kept {
    rules: SymbolRules,
    read_at: TimestampMs,
}

impl RulesCache {
    /// Keeps the rules `inner` reads for `ttl`, timed by the system clock.
    pub fn new(inner: Arc<dyn MarketDataConnector>, ttl: Duration) -> Self {
        Self::with_clock(inner, ttl, Arc::new(SystemClock))
    }

    /// Keeps the rules `inner` reads for `ttl`, timed by `clock`.
    pub fn with_clock(
        inner: Arc<dyn MarketDataConnector>,
        ttl: Duration,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            inner,
            ttl,
            clock,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// The rules kept for `symbol`, while they are fresh: read no longer
    /// than the TTL ago, by a clock that has not gone back since.
    fn fresh(&self, symbol: &Symbol) -> Option<SymbolRules> {
        let now = self.clock.now_ms();
        let ttl = i64::try_from(self.ttl.as_millis()).unwrap_or(i64::MAX);
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries
            .get(symbol)
            .and_then(|entry| entry.kept.as_ref())
            .filter(|kept| now >= kept.read_at && now - kept.read_at < ttl)
            .map(|kept| kept.rules.clone())
    }

    /// Notes a read of `symbol`'s rules as it starts: the count of the
    /// symbol's refreshes. A refresh drops the copy and counts itself first.
    fn start(&self, symbol: &Symbol, refresh: bool) -> Refreshes {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = entries.entry(symbol.clone()).or_default();
        if refresh {
            entry.kept = None;
            entry.refreshes.started = entry.refreshes.started.wrapping_add(1);
        }
        entry.refreshes
    }

    /// Ends a read of `symbol`'s rules that noted `noted` as it started,
    /// keeping what it `read`, from `read_at` on, unless a refresh overtook
    /// it: for a refresh, one that started after it; for any other read,
    /// one that started or ended while it was under way. A refresh that
    /// failed leaves no copy, not even one a read kept while it was under
    /// way.
    fn end(
        &self,
        symbol: &Symbol,
        read: Option<&SymbolRules>,
        read_at: TimestampMs,
        noted: Refreshes,
        refresh: bool,
    ) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = entries.entry(symbol.clone()).or_default();
        let overtaken = if refresh {
            entry.refreshes.ended = entry.refreshes.ended.wrapping_add(1);
            entry.refreshes.started != noted.started
        } else {
            entry.refreshes != noted
        };
        if !overtaken {
            entry.kept = read.map(|rules| Kept {
                rules: rules.clone(),
                read_at,
            });
        }
    }
}

/// Names the exchange and the TTL; the rules kept are left out.
impl fmt::Debug for RulesCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RulesCache")
            .field("exchange", &self.inner.exchange_id())
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

impl ExchangeConnector for RulesCache {
    fn exchange_id(&self) -> ExchangeId {
        self.inner.exchange_id()
    }

    fn capabilities(&self) -> ExchangeCapabilities {
        self.inner.capabilities()
    }

    fn is_production(&self) -> bool {
        self.inner.is_production()
    }
}

#[async_trait]
impl MarketDataConnector for RulesCache {
    async fn fetch_klines(&self, request: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
        self.inner.fetch_klines(request).await
    }

    async fn fetch_symbol_rules(&self, symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
        if let Some(rules) = self.fresh(symbol) {
            return Ok(rules);
        }
        let (read_at, noted) = (self.clock.now_ms(), self.start(symbol, false));
        let rules = self.inner.fetch_symbol_rules(symbol).await?;
        self.end(symbol, Some(&rules), read_at, noted, false);
        Ok(rules)
    }

    /// Drops the copy first, so a failed read leaves none behind to be
    /// served in place of the rules a caller wanted read again, and counts
    /// itself as it starts and as it ends, so that no read under way as it
    /// does either keeps what it reads.
    async fn refresh_symbol_rules(&self, symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
        let (read_at, noted) = (self.clock.now_ms(), self.start(symbol, true));
        let read = self.inner.refresh_symbol_rules(symbol).await;
        self.end(symbol, read.as_ref().ok(), read_at, noted, true);
        read
    }

    async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
        self.inner.server_time().await
    }

    async fn stream_klines(
        &self,
        symbol: &Symbol,
        interval: Interval,
    ) -> Result<Box<dyn KlineStream>, ExchangeError> {
        self.inner.stream_klines(symbol, interval).await
    }

    async fn top_of_book(&self, symbol: &Symbol) -> Result<TopOfBook, ExchangeError> {
        self.inner.top_of_book(symbol).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExchangeErrorKind;
    use rust_decimal::Decimal;
    use std::pin::{Pin, pin};
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
    use std::task::Poll;
    use tokio::sync::Notify;

    const TTL: Duration = Duration::from_secs(60);

    /// Counts its reads of the rules, and tells them apart: the n-th read
    /// reports a minimum notional of n. A read it is told to hold answers
    /// only once let go, as a slow reply does, with what it read as it
    /// started.
    #[derive(Default)]
    struct Exchange {
        rule_reads: AtomicUsize,
        other_reads: AtomicUsize,
        failing: AtomicBool,
        held: Mutex<HashMap<usize, Arc<Notify>>>,
    }

    impl Exchange {
        fn rule_reads(&self) -> usize {
            self.rule_reads.load(Ordering::SeqCst)
        }

        fn fail(&self, failing: bool) {
            self.failing.store(failing, Ordering::SeqCst);
        }

        /// Holds the `read`-th read of the rules until it is let go.
        fn hold(&self, read: usize) {
            let gate = Arc::new(Notify::new());
            self.held.lock().expect("lock").insert(read, gate);
        }

        fn let_go(&self, read: usize) {
            if let Some(gate) = self.held.lock().expect("lock").get(&read) {
                gate.notify_one();
            }
        }
    }

    impl ExchangeConnector for Exchange {
        fn exchange_id(&self) -> ExchangeId {
            ExchangeId::BinanceSpot
        }

        fn capabilities(&self) -> ExchangeCapabilities {
            ExchangeCapabilities::default()
        }

        fn is_production(&self) -> bool {
            true
        }
    }

    #[async_trait]
    impl MarketDataConnector for Exchange {
        async fn fetch_klines(&self, _: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
            self.other_reads.fetch_add(1, Ordering::SeqCst);
            Ok(Vec::new())
        }

        async fn fetch_symbol_rules(&self, symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
            let read = self.rule_reads.fetch_add(1, Ordering::SeqCst) + 1;
            let failing = self.failing.load(Ordering::SeqCst);
            let gate = self.held.lock().expect("lock").get(&read).cloned();
            if let Some(gate) = gate {
                gate.notified().await;
            }
            if failing {
                return Err(ExchangeError::api(
                    ExchangeErrorKind::Unavailable,
                    None,
                    "the exchange is down",
                ));
            }
            Ok(SymbolRules {
                symbol: symbol.clone(),
                base_asset: "BTC".to_string(),
                quote_asset: "USDT".to_string(),
                min_qty: None,
                max_qty: None,
                step_size: None,
                market_min_qty: None,
                market_max_qty: None,
                market_step_size: None,
                min_notional: Some(Decimal::from(read)),
                tick_size: None,
                min_price: None,
                max_price: None,
            })
        }

        async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
            self.other_reads.fetch_add(1, Ordering::SeqCst);
            Ok(42)
        }

        async fn stream_klines(
            &self,
            _: &Symbol,
            _: Interval,
        ) -> Result<Box<dyn KlineStream>, ExchangeError> {
            self.other_reads.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(Ended))
        }
    }

    /// A stream whose connection ends at once.
    struct Ended;

    #[async_trait]
    impl KlineStream for Ended {
        async fn next_closed(&mut self) -> Result<Option<Candle>, ExchangeError> {
            Ok(None)
        }
    }

    #[derive(Default)]
    struct Hands(AtomicI64);

    impl Hands {
        fn set(&self, now: TimestampMs) {
            self.0.store(now, Ordering::SeqCst);
        }
    }

    impl Clock for Hands {
        fn now_ms(&self) -> TimestampMs {
            self.0.load(Ordering::SeqCst)
        }
    }

    fn cache() -> (Arc<Exchange>, Arc<Hands>, RulesCache) {
        let exchange = Arc::new(Exchange::default());
        let hands = Arc::new(Hands::default());
        let cache = RulesCache::with_clock(exchange.clone(), TTL, hands.clone());
        (exchange, hands, cache)
    }

    fn btc() -> Symbol {
        Symbol::new("BTCUSDT").expect("symbol")
    }

    /// Which read the rules came from.
    async fn read(cache: &RulesCache, symbol: &Symbol) -> Option<Decimal> {
        cache
            .fetch_symbol_rules(symbol)
            .await
            .expect("rules")
            .min_notional
    }

    /// Polls `read` once, as far as the request the exchange holds.
    async fn under_way<F: Future>(mut read: Pin<&mut F>) {
        std::future::poll_fn(|cx| {
            assert!(read.as_mut().poll(cx).is_pending(), "the read is held");
            Poll::Ready(())
        })
        .await;
    }

    #[tokio::test]
    async fn rules_are_read_once_and_served_until_the_ttl_runs_out() {
        let (exchange, hands, cache) = cache();
        hands.set(1_000);
        assert_eq!(read(&cache, &btc()).await, Some(Decimal::ONE));
        hands.set(1_000 + 59_999);
        assert_eq!(read(&cache, &btc()).await, Some(Decimal::ONE));
        assert_eq!(exchange.rule_reads(), 1);

        hands.set(1_000 + 60_000);
        assert_eq!(read(&cache, &btc()).await, Some(Decimal::TWO));
        assert_eq!(exchange.rule_reads(), 2);
    }

    #[tokio::test]
    async fn a_clock_gone_back_reads_the_rules_again() {
        let (exchange, hands, cache) = cache();
        hands.set(5_000);
        read(&cache, &btc()).await;
        hands.set(4_999);
        assert_eq!(read(&cache, &btc()).await, Some(Decimal::TWO));
        assert_eq!(exchange.rule_reads(), 2);
    }

    #[tokio::test]
    async fn a_refresh_reads_the_rules_again_and_keeps_what_it_read() {
        let (exchange, _, cache) = cache();
        read(&cache, &btc()).await;
        let refreshed = cache.refresh_symbol_rules(&btc()).await.expect("rules");
        assert_eq!(refreshed.min_notional, Some(Decimal::TWO));
        assert_eq!(read(&cache, &btc()).await, Some(Decimal::TWO));
        assert_eq!(exchange.rule_reads(), 2);
    }

    #[tokio::test]
    async fn a_failed_read_is_not_kept() {
        let (exchange, _, cache) = cache();
        exchange.fail(true);
        assert!(cache.fetch_symbol_rules(&btc()).await.is_err());
        exchange.fail(false);
        assert_eq!(read(&cache, &btc()).await, Some(Decimal::TWO));
        assert_eq!(exchange.rule_reads(), 2);
    }

    #[tokio::test]
    async fn a_failed_refresh_leaves_no_copy_behind() {
        let (exchange, _, cache) = cache();
        read(&cache, &btc()).await;
        exchange.fail(true);
        assert!(cache.refresh_symbol_rules(&btc()).await.is_err());
        exchange.fail(false);
        assert_eq!(read(&cache, &btc()).await, Some(Decimal::from(3)));
        assert_eq!(exchange.rule_reads(), 3);
    }

    #[tokio::test]
    async fn a_read_under_way_as_a_refresh_starts_never_replaces_what_the_refresh_read() {
        let (exchange, _, cache) = cache();
        let btc = btc();
        exchange.hold(1);
        let mut slow = pin!(read(&cache, &btc));
        under_way(slow.as_mut()).await;

        let refreshed = cache.refresh_symbol_rules(&btc).await.expect("rules");
        assert_eq!(refreshed.min_notional, Some(Decimal::TWO));
        exchange.let_go(1);
        // The slow read's caller has its answer; the refresh's stands.
        assert_eq!(slow.await, Some(Decimal::ONE));
        assert_eq!(read(&cache, &btc).await, Some(Decimal::TWO));
        assert_eq!(exchange.rule_reads(), 2);
    }

    #[tokio::test]
    async fn a_read_under_way_as_a_refresh_fails_leaves_no_copy_behind() {
        let (exchange, _, cache) = cache();
        let btc = btc();
        exchange.hold(1);
        let mut slow = pin!(read(&cache, &btc));
        under_way(slow.as_mut()).await;

        exchange.fail(true);
        assert!(cache.refresh_symbol_rules(&btc).await.is_err());
        exchange.fail(false);
        exchange.let_go(1);
        assert_eq!(slow.await, Some(Decimal::ONE));
        assert_eq!(read(&cache, &btc).await, Some(Decimal::from(3)));
        assert_eq!(exchange.rule_reads(), 3);
    }

    #[tokio::test]
    async fn a_read_that_starts_while_a_refresh_is_under_way_never_replaces_what_the_refresh_read()
    {
        let (exchange, _, cache) = cache();
        let btc = btc();
        exchange.hold(1);
        exchange.hold(2);
        let mut refresh = pin!(cache.refresh_symbol_rules(&btc));
        under_way(refresh.as_mut()).await;
        let mut slow = pin!(read(&cache, &btc));
        under_way(slow.as_mut()).await;

        exchange.let_go(1);
        let refreshed = refresh.await.expect("rules");
        assert_eq!(refreshed.min_notional, Some(Decimal::ONE));
        exchange.let_go(2);
        // The read that ends after the refresh has its answer; the
        // refresh's stands.
        assert_eq!(slow.await, Some(Decimal::TWO));
        assert_eq!(read(&cache, &btc).await, Some(Decimal::ONE));
        assert_eq!(exchange.rule_reads(), 2);
    }

    #[tokio::test]
    async fn a_refresh_that_fails_leaves_no_copy_that_a_read_kept_while_it_was_under_way() {
        let (exchange, _, cache) = cache();
        let btc = btc();
        exchange.hold(1);
        exchange.fail(true);
        let mut refresh = pin!(cache.refresh_symbol_rules(&btc));
        under_way(refresh.as_mut()).await;
        exchange.fail(false);
        assert_eq!(read(&cache, &btc).await, Some(Decimal::TWO));

        exchange.let_go(1);
        assert!(refresh.await.is_err());
        assert_eq!(read(&cache, &btc).await, Some(Decimal::from(3)));
        assert_eq!(exchange.rule_reads(), 3);
    }

    #[tokio::test]
    async fn each_symbol_keeps_its_own_rules() {
        let (exchange, _, cache) = cache();
        let eth = Symbol::new("ETHUSDT").expect("symbol");
        let btc_rules = cache.fetch_symbol_rules(&btc()).await.expect("rules");
        let eth_rules = cache.fetch_symbol_rules(&eth).await.expect("rules");
        assert_eq!((btc_rules.symbol, eth_rules.symbol), (btc(), eth.clone()));
        assert_eq!(read(&cache, &btc()).await, Some(Decimal::ONE));
        assert_eq!(read(&cache, &eth).await, Some(Decimal::TWO));
        assert_eq!(exchange.rule_reads(), 2);
    }

    #[tokio::test]
    async fn everything_else_passes_through() {
        let (exchange, _, cache) = cache();
        assert_eq!(cache.exchange_id(), ExchangeId::BinanceSpot);
        assert!(cache.is_production());
        assert_eq!(cache.capabilities(), ExchangeCapabilities::default());
        assert_eq!(cache.server_time().await.expect("time"), 42);
        assert_eq!(cache.server_time().await.expect("time"), 42);
        // The exchange's own stream, not the refusal of one that has none.
        let mut stream = cache
            .stream_klines(&btc(), Interval::M1)
            .await
            .expect("the exchange's stream");
        assert!(stream.next_closed().await.expect("ended").is_none());
        assert_eq!(exchange.other_reads.load(Ordering::SeqCst), 3);
        assert_eq!(exchange.rule_reads(), 0);
    }
}
