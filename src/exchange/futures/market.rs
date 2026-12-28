//! A futures line's candles, every contract held to the line's own listing
//! first: [`FuturesMarketData`] is the [`MarketDataConnector`] data sync
//! reads a futures line through, as it reads Spot through one.
//!
//! A venue's hosts need not tell its lines apart, and a symbol does not say
//! which line it is of: one venue's linear and inverse hosts each answer
//! for the other's contracts. The listing does. So before a candle is asked
//! for, or a stream opened:
//!
//! - the symbol is looked up among the instruments the line itself lists,
//!   and one it does not list is refused as unknown, whatever the venue
//!   would have answered;
//! - universe rule 1 is asked of the instrument's kind and settlement
//!   asset, and a contract outside it, dated or not settled in the linear
//!   family's asset, is refused. Its status is not asked: a perpetual that
//!   stopped trading keeps the history it had;
//! - where the listing states when the contract's history ends
//!   ([`FuturesInstrument::candles_end_ms`]), no candle that opens from
//!   then on is asked for or handed on, though the venue may go on serving
//!   flat bars at the settlement price.
//!
//! A listing is kept for [`RULES_TTL`] and then read again, by a page and
//! by a stream's next candle alike, so that a delisting announced since is
//! learnt of while a sync follows a contract. One announced and carried out
//! within that time, with no word ahead, is learnt of only then.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use tokio::time::Instant;
use tracing::debug;

use crate::exchange::RULES_TTL;
use crate::model::futures::FuturesInstrument;
use crate::model::{
    Candle, ExchangeId, Interval, KlineRequest, Symbol, SymbolRules, TimestampMs, TopOfBook,
};
use crate::ports::futures::InstrumentConnector;
use crate::ports::{
    ExchangeCapabilities, ExchangeConnector, ExchangeError, ExchangeErrorKind, KlineStream,
    MarketDataConnector,
};

/// One futures line's candles and their stream, each contract resolved
/// against the line's listing. From [`super::FuturesGateway::market_data`].
pub struct FuturesMarketData {
    listing: Arc<Listing>,
    candles: Arc<dyn MarketDataConnector>,
}

/// A line's listing, each contract of it kept for a while.
struct Listing {
    exchange: ExchangeId,
    instruments: Arc<dyn InstrumentConnector>,
    /// How long a contract's listing is kept before it is read again.
    kept_for: Duration,
    listed: Mutex<HashMap<Symbol, Kept>>,
}

/// A contract as the line listed it, and when that was read.
struct Kept {
    read: Instant,
    instrument: FuturesInstrument,
}

impl fmt::Debug for FuturesMarketData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FuturesMarketData")
            .field("exchange", &self.listing.exchange)
            .finish_non_exhaustive()
    }
}

impl FuturesMarketData {
    /// The candles `candles` reads for one line, whose listing
    /// `instruments` reads.
    pub(crate) fn new(
        instruments: Arc<dyn InstrumentConnector>,
        candles: Arc<dyn MarketDataConnector>,
    ) -> Self {
        let listing = Listing {
            exchange: candles.exchange_id(),
            instruments,
            kept_for: RULES_TTL,
            listed: Mutex::default(),
        };
        Self {
            listing: Arc::new(listing),
            candles,
        }
    }

    /// The contract `symbol` names on this line, as the line lists it: the
    /// instrument whose candles a series of that symbol holds, with what
    /// they are measured in ([`FuturesInstrument::candle_units`]). Read
    /// from the venue, or kept from a reading no older than [`RULES_TTL`].
    ///
    /// Refused as an unknown symbol where the line lists none of that name,
    /// and as an invalid request where universe rule 1 leaves the
    /// contract's history out.
    pub async fn instrument(&self, symbol: &Symbol) -> Result<FuturesInstrument, ExchangeError> {
        self.listing.instrument(symbol).await
    }
}

impl Listing {
    async fn instrument(&self, symbol: &Symbol) -> Result<FuturesInstrument, ExchangeError> {
        if let Some(instrument) = self.kept(symbol) {
            return Ok(instrument);
        }
        let (venue, category) = (self.exchange.venue(), self.exchange.category());
        let listed = self.instruments.instruments().await?;
        let read = Instant::now();
        let instrument = listed
            .into_iter()
            .find(|instrument| instrument.id().symbol == *symbol)
            .ok_or_else(|| {
                ExchangeError::api(
                    ExchangeErrorKind::UnknownSymbol,
                    None,
                    format!(
                        "{venue} {category} lists no {symbol}: a line's candles are read only \
                         for a contract its own listing holds"
                    ),
                )
            })?;
        if let Err(refusal) = instrument.history_universe() {
            return Err(ExchangeError::InvalidRequest {
                message: format!(
                    "{venue} {category} {symbol} is outside the universe whose candles are \
                     read: {refusal}"
                ),
            });
        }
        let kept = Kept {
            read,
            instrument: instrument.clone(),
        };
        self.listed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(symbol.clone(), kept);
        Ok(instrument)
    }

    /// The contract as it was listed last, where that is still kept.
    fn kept(&self, symbol: &Symbol) -> Option<FuturesInstrument> {
        let listed = self.listed.lock().unwrap_or_else(PoisonError::into_inner);
        listed
            .get(symbol)
            .filter(|kept| kept.read.elapsed() < self.kept_for)
            .map(|kept| kept.instrument.clone())
    }
}

impl ExchangeConnector for FuturesMarketData {
    fn exchange_id(&self) -> ExchangeId {
        self.candles.exchange_id()
    }

    fn capabilities(&self) -> ExchangeCapabilities {
        self.candles.capabilities()
    }

    fn is_production(&self) -> bool {
        self.candles.is_production()
    }
}

#[async_trait]
impl MarketDataConnector for FuturesMarketData {
    async fn fetch_klines(&self, request: &KlineRequest) -> Result<Vec<Candle>, ExchangeError> {
        let instrument = self.instrument(&request.symbol).await?;
        let Some(ends_ms) = instrument.candles_end_ms() else {
            return self.candles.fetch_klines(request).await;
        };
        // The last millisecond a candle of its history may open at: none
        // where the history ended before any time a venue counts from.
        let Some(last_ms) = ends_ms.checked_sub(1).filter(|last_ms| *last_ms >= 0) else {
            return Ok(Vec::new());
        };
        if request
            .start_time_ms
            .is_some_and(|start_ms| start_ms > last_ms)
        {
            return Ok(Vec::new());
        }
        let mut capped = request.clone();
        capped.end_time_ms = Some(
            request
                .end_time_ms
                .map_or(last_ms, |end_ms| end_ms.min(last_ms)),
        );
        self.candles.fetch_klines(&capped).await
    }

    async fn fetch_symbol_rules(&self, symbol: &Symbol) -> Result<SymbolRules, ExchangeError> {
        self.candles.fetch_symbol_rules(symbol).await
    }

    async fn server_time(&self) -> Result<TimestampMs, ExchangeError> {
        self.candles.server_time().await
    }

    async fn stream_klines(
        &self,
        symbol: &Symbol,
        interval: Interval,
    ) -> Result<Box<dyn KlineStream>, ExchangeError> {
        self.instrument(symbol).await?;
        let stream = self.candles.stream_klines(symbol, interval).await?;
        Ok(Box::new(Listed {
            stream,
            listing: self.listing.clone(),
            symbol: symbol.clone(),
        }))
    }

    async fn top_of_book(&self, symbol: &Symbol) -> Result<TopOfBook, ExchangeError> {
        self.candles.top_of_book(symbol).await
    }
}

/// A contract's stream held to its listing as each candle comes: the
/// candles that open before its history ends, and none from then on. The
/// listing is asked for each, so that one read again since the connection
/// opened, with a delisting it did not state then, ends the series too.
struct Listed {
    stream: Box<dyn KlineStream>,
    listing: Arc<Listing>,
    symbol: Symbol,
}

#[async_trait]
impl KlineStream for Listed {
    async fn next_closed(&mut self) -> Result<Option<Candle>, ExchangeError> {
        loop {
            let Some(candle) = self.stream.next_closed().await? else {
                return Ok(None);
            };
            let instrument = self.listing.instrument(&self.symbol).await?;
            match instrument.candles_end_ms() {
                Some(ends_ms) if candle.open_time_ms >= ends_ms => debug!(
                    open_time_ms = candle.open_time_ms,
                    ends_ms,
                    "a candle that opens after its contract's history ended is passed over"
                ),
                _ => return Ok(Some(candle)),
            }
        }
    }
}

#[cfg(test)]
mod tests;
