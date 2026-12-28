//! What a futures instrument's candles are of, and are measured in: the
//! asset of their prices, the unit of their volume, and where the history
//! of a contract that stopped trading ends. A series key
//! ([`crate::model::MarketId`]) carries none of it: the product line says
//! what kind of unit the volume has, and the instrument's listing the rest.
//!
//! A candle's four prices are those of its trades, in the quote asset. A
//! venue's bars of its mark price or of an index are other series, which no
//! candle store holds as one of trades: the mark and the index reach a
//! caller as a [`super::PriceSnapshot`], each with its own time.

use super::{ContractKind, FuturesInstrument, UniverseRefusal};
use crate::model::{Asset, FaceValue, TimestampMs};
use serde::{Deserialize, Serialize};
use std::fmt;

/// What a candle's volume counts. It is the venue's own figure in the unit
/// the product line trades in, and is never converted into another.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VolumeUnit {
    /// The base asset, as Spot and linear candles count it.
    Base(Asset),
    /// Whole contracts, as inverse candles count it, each worth
    /// `face_value` of the quote asset: a count of one instrument is not
    /// that of another, whose contract may be worth ten times less.
    Contracts { face_value: FaceValue, quote: Asset },
}

impl fmt::Display for VolumeUnit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Base(asset) => write!(f, "{asset}"),
            Self::Contracts { face_value, quote } => {
                write!(f, "contracts of {face_value} {quote}")
            }
        }
    }
}

/// What the candles of one instrument are measured in.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CandleUnits {
    /// The asset its prices are in: the quote asset, which an inverse
    /// contract quotes too, though it settles in its base coin.
    pub price: Asset,
    pub volume: VolumeUnit,
}

impl FuturesInstrument {
    /// What this instrument's candles are measured in: prices in its quote
    /// asset, and a volume in base asset for a linear contract and in whole
    /// contracts of its face value for an inverse one.
    pub fn candle_units(&self) -> CandleUnits {
        let spec = self.spec();
        let volume = match &spec.inverse {
            Some(contract) => VolumeUnit::Contracts {
                face_value: contract.face_value,
                quote: spec.quote.clone(),
            },
            None => VolumeUnit::Base(spec.base.clone()),
        };
        CandleUnits {
            price: spec.quote.clone(),
            volume,
        }
    }

    /// Whether universe rule 1 keeps this instrument's history: its kind and
    /// its settlement asset as [`Self::universe`] judges them, whatever its
    /// status, since a perpetual that stopped trading keeps the candles it
    /// had.
    pub fn history_universe(&self) -> Result<(), UniverseRefusal> {
        self.rule_one(false)
    }

    /// The open time from which the venue's candles of this instrument are
    /// no history of it: the delisting its listing states, or a dated
    /// contract's delivery. A venue may go on serving bars from there, flat
    /// at the settlement price. It holds whatever the listing says of the
    /// status: a delisting is announced ahead while the contract trades,
    /// and a venue that puts one off states the later time. `None` where
    /// the listing states no such time.
    pub fn candles_end_ms(&self) -> Option<TimestampMs> {
        let spec = self.spec();
        match spec.contract {
            ContractKind::Dated { delivery_ms } => Some(delivery_ms),
            ContractKind::Perpetual | ContractKind::TradFiPerpetual => spec.delist_at_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::futures::{FaceValueSource, InstrumentSpec, InverseContract, TradingStatus};
    use crate::model::{Category, ExchangeId, InstrumentId, Price, Quantity, Symbol};
    use rust_decimal::Decimal;

    fn asset(code: &str) -> Asset {
        Asset::new(code).expect("asset")
    }

    /// A trading perpetual of `exchange`, an inverse one worth `face` USD.
    fn perpetual(exchange: ExchangeId, symbol: &str, base: &str, quote: &str) -> InstrumentSpec {
        let category = exchange.category();
        let qty = |value: i64| {
            Quantity::for_category(category, Decimal::from(value)).expect("a quantity")
        };
        let settle = match category {
            Category::Inverse => base,
            Category::Spot | Category::Linear => quote,
        };
        InstrumentSpec {
            id: InstrumentId::new(
                exchange,
                Symbol::new(symbol).expect("symbol"),
                asset(settle),
            ),
            base: asset(base),
            quote: asset(quote),
            contract: ContractKind::Perpetual,
            status: TradingStatus::Trading,
            delist_at_ms: None,
            inverse: None,
            tick: Price::new(Decimal::new(1, 1)).expect("a tick"),
            step: qty(1),
            market_step: qty(1),
            min_qty: qty(1),
            market_min_qty: qty(1),
            market_max_qty: qty(1_000),
            min_notional: None,
            leverage: None,
            observed_at_ms: 1,
        }
    }

    fn inverse(symbol: &str, base: &str, face: i64) -> InstrumentSpec {
        let mut spec = perpetual(ExchangeId::BinanceInverse, symbol, base, "USD");
        spec.inverse = Some(InverseContract {
            face_value: FaceValue::new(Decimal::from(face)).expect("a face value"),
            source: FaceValueSource::Metadata,
        });
        spec
    }

    fn instrument(spec: InstrumentSpec) -> FuturesInstrument {
        FuturesInstrument::try_from(spec).expect("an instrument")
    }

    #[test]
    fn a_linear_volume_is_base_asset_and_an_inverse_one_contracts_of_its_own_face_value() {
        let linear = instrument(perpetual(
            ExchangeId::BinanceLinear,
            "BTCUSDT",
            "BTC",
            "USDT",
        ));
        let units = linear.candle_units();
        assert_eq!(units.price, asset("USDT"));
        assert_eq!(units.volume, VolumeUnit::Base(asset("BTC")));
        assert_eq!(units.volume.to_string(), "BTC");

        // A hundred dollars a contract for one coin and ten for another: the
        // two counts are in different units.
        let btc = instrument(inverse("BTCUSD_PERP", "BTC", 100)).candle_units();
        let eth = instrument(inverse("ETHUSD_PERP", "ETH", 10)).candle_units();
        assert_eq!((&btc.price, &eth.price), (&asset("USD"), &asset("USD")));
        assert_eq!(btc.volume.to_string(), "contracts of 100 USD");
        assert_eq!(eth.volume.to_string(), "contracts of 10 USD");
        assert_ne!(btc.volume, eth.volume);
    }

    #[test]
    fn a_contracts_history_ends_at_the_delisting_its_listing_states() {
        let delisting = 1_738_314_000_000;
        let mut spec = perpetual(ExchangeId::BinanceLinear, "OMGUSDT", "OMG", "USDT");
        assert_eq!(instrument(spec.clone()).candles_end_ms(), None);
        // Announced ahead, while it trades; and once it has passed, whether
        // the listing's status has caught up with it or not.
        spec.delist_at_ms = Some(delisting);
        for (read_ms, status) in [
            (delisting - 1, TradingStatus::Trading),
            (delisting + 1, TradingStatus::Trading),
            (delisting + 1, TradingStatus::Other("SETTLING".to_string())),
        ] {
            spec.observed_at_ms = read_ms;
            spec.status = status;
            assert_eq!(instrument(spec.clone()).candles_end_ms(), Some(delisting));
        }
        // A halt that states no delisting has no end to its history.
        spec.delist_at_ms = None;
        assert_eq!(instrument(spec.clone()).candles_end_ms(), None);
        spec.contract = ContractKind::Dated { delivery_ms: 77 };
        assert_eq!(instrument(spec).candles_end_ms(), Some(77));
    }

    #[test]
    fn rule_one_keeps_the_history_of_a_perpetual_that_stopped_trading_and_of_no_other_kind() {
        let mut settled = perpetual(ExchangeId::BinanceLinear, "OMGUSDT", "OMG", "USDT");
        settled.status = TradingStatus::Other("SETTLING".to_string());
        let settled = instrument(settled);
        assert!(settled.universe().is_err());
        assert_eq!(settled.history_universe(), Ok(()));

        let mut dated = perpetual(ExchangeId::BinanceLinear, "BTCUSDT_270326", "BTC", "USDT");
        dated.contract = ContractKind::Dated { delivery_ms: 7 };
        let mut tradfi = perpetual(ExchangeId::BinanceLinear, "TSLAUSDT", "TSLA", "USDT");
        tradfi.contract = ContractKind::TradFiPerpetual;
        let mut usdc = perpetual(ExchangeId::BinanceLinear, "BTCUSDC", "BTC", "USDC");
        usdc.status = TradingStatus::Other("SETTLING".to_string());
        for (spec, reason) in [
            (dated, "dated futures are outside the v0.3 universe"),
            (tradfi, "TradFi perpetuals are outside the v0.3 universe"),
            (
                usdc,
                "linear contracts settled in USDC are refused; only USDT is",
            ),
        ] {
            let refusal = instrument(spec).history_universe().expect_err("refused");
            assert_eq!(refusal.to_string(), reason);
        }
    }
}
