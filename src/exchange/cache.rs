//! Symbol rules kept between reads. The market data [`super::connect`]
//! hands out answers a request for a symbol's rules from the copy it read
//! last, for [`RULES_TTL`], and reads them again after that, or at once
//! when asked to refresh. A failed read is never kept: the next request
//! asks the exchange again.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;

use crate::ports::{
    Clock, ExchangeCapabilities, ExchangeConnector, ExchangeError, MarketDataConnector, SystemClock,
};
use crate::{Candle, ExchangeId, KlineRequest, Symbol, SymbolRules, TimestampMs};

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
    kept: Mutex<HashMap<Symbol, Kept>>,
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
            kept: Mutex::new(HashMap::new()),
        }
    }

    /// The rules kept for `symbol`, while they are fresh: read no longer
    /// than the TTL ago, by a clock that has not gone back since.
    fn fresh(&self, symbol: &Symbol) -> Option<SymbolRules> {
        let now = self.clock.now_ms();
        let ttl = i64::try_from(self.ttl.as_millis()).unwrap_or(i64::MAX);
        let kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        kept.get(symbol)
            .filter(|kept| now >= kept.read_at && now - kept.read_at < ttl)
            .map(|kept| kept.rules.clone())
    }

    fn keep(&self, symbol: &Symbol, rules: &SymbolRules, read_at: TimestampMs) {
        let kept = Kept {
            rules: rules.clone(),
            read_at,
        };
        self.kept
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(symbol.clone(), kept);
    }

    fn forget(&self, symbol: &Symbol) {
        self.kept
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(symbol);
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
        let read_at = self.clock.now_ms();
        let rules = self.inner.fetch_symbol_rules(symbol).await?;
        self.keep(symbol, &rules, read_at);
        Ok(rules)
    }

    /// Drops the copy first, so a failed read leaves none behind to be
    /// served in place of the rules a caller wanted read again.
    async fn refresh_symbol_rules(&self, symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
        self.forget(symbol);
        let read_at = self.clock.now_ms();
        let rules = self.inner.refresh_symbol_rules(symbol).await?;
        self.keep(symbol, &rules, read_at);
        Ok(rules)
    }

    async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
        self.inner.server_time().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExchangeErrorKind;
    use rust_decimal::Decimal;
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};

    const TTL: Duration = Duration::from_secs(60);

    /// Counts its reads of the rules, and tells them apart: the n-th read
    /// reports a minimum notional of n.
    #[derive(Default)]
    struct Exchange {
        rule_reads: AtomicUsize,
        other_reads: AtomicUsize,
        failing: AtomicBool,
    }

    impl Exchange {
        fn rule_reads(&self) -> usize {
            self.rule_reads.load(Ordering::SeqCst)
        }

        fn fail(&self, failing: bool) {
            self.failing.store(failing, Ordering::SeqCst);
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
            if self.failing.load(Ordering::SeqCst) {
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
        assert_eq!(exchange.other_reads.load(Ordering::SeqCst), 2);
        assert_eq!(exchange.rule_reads(), 0);
    }
}
