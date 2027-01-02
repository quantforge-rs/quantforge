//! What a monitor shows of its account: the read models a status command,
//! a notifier and an orchestrator read, none of which the monitor knows.
//!
//! Every figure is the venue's own, as the reading it came with read it:
//! a quantity in its line's unit, an amount with its asset, a time in UTC
//! milliseconds. What a venue did not report is `None`, and a liquidation
//! price it gave none of says why ([`Liquidation`]). Nothing is computed
//! here that a venue could have said.
//!
//! [`Liquidation`]: crate::model::futures::Liquidation

use crate::automation::ledger::{Accounting, Coverage, Difference, Reconciled};
use crate::automation::readiness::Hold;
use crate::model::futures::{
    AccountSnapshot, PositionCycleId, PositionSnapshot, ProfileId, ProfileIdentity,
    ProtectionState, StopOrder, StreamHealth,
};
use crate::model::{Asset, InstrumentId, ModelError, Money, TimestampMs};

/// Whose a position is, to the monitor that shows it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Ownership {
    /// Nothing is held, and no cycle is open.
    Flat,
    /// An open cycle of the monitor's own profile is of it: the only
    /// positions the profile's executor and protector act on.
    Owned(PositionCycleId),
    /// An open cycle of another profile of the same account is of it.
    /// Read-only here: that profile's own monitor reads it back.
    OtherProfile(ProfileId),
    /// The account holds it, and no cycle of the store's is of it: it was
    /// opened by hand, or by something else. Read-only, and entries on
    /// its instrument wait while it is there (ADR 0002 §10).
    Unowned,
}

impl Ownership {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Flat => "flat",
            Self::Owned(_) => "owned",
            Self::OtherProfile(_) => "other_profile",
            Self::Unowned => "unowned",
        }
    }

    /// Whether the position is shown and nothing more: none of the
    /// monitor's profile to change.
    pub const fn is_read_only(&self) -> bool {
        matches!(self, Self::OtherProfile(_) | Self::Unowned)
    }
}

/// One position as its monitor last read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PositionView {
    pub instrument: InstrumentId,
    pub ownership: Ownership,
    /// The venue's snapshot of it: its side, its size in the line's unit
    /// and its average entry price, its mark price, notional, margin,
    /// leverage and margin mode, its liquidation price or why the venue
    /// gave none, and what it has not realized, observed at
    /// `snapshot.observed_at_ms`. `None` until it was read.
    pub snapshot: Option<PositionSnapshot>,
    /// Where an owned cycle's protection stands in the store.
    pub protection: Option<ProtectionState>,
    /// By whose stop it is covered, or why by none, where a cycle is
    /// held.
    pub coverage: Option<Coverage>,
    /// The stop that covers all that is held, with its trigger price and
    /// the price it triggers on.
    pub stop: Option<StopOrder>,
    /// The ordinary orders open on the instrument, and those of them that
    /// are none of the store's.
    pub open_orders: usize,
    pub unowned_orders: usize,
    /// The stops open on the instrument, and those of them the store did
    /// not record.
    pub open_stops: usize,
    pub unowned_stops: usize,
    /// Where the reading found the account and the store to differ.
    pub differences: Vec<Difference>,
    /// What the cycle made so far, provisional until its ledger settled.
    pub accounting: Option<Accounting>,
    /// When the reading this shows began: `None` until one did.
    pub read_at_ms: Option<TimestampMs>,
    /// Why the last attempt to read it came to nothing, where it did
    /// since the reading shown.
    pub unread: Option<String>,
    /// Why its entries are held back as the view is taken, or `None`
    /// where they may go. Anything but `None` marks the figures above as
    /// possibly behind the account.
    pub hold: Option<Hold>,
}

impl PositionView {
    /// A position nothing was read of yet.
    pub(super) fn unread(instrument: InstrumentId) -> Self {
        Self {
            instrument,
            ownership: Ownership::Flat,
            snapshot: None,
            protection: None,
            coverage: None,
            stop: None,
            open_orders: 0,
            unowned_orders: 0,
            open_stops: 0,
            unowned_stops: 0,
            differences: Vec::new(),
            accounting: None,
            read_at_ms: None,
            unread: None,
            hold: None,
        }
    }

    /// The position as `read` shows it, after what was shown before.
    /// `other` is the profile whose open cycle is of it, where that is
    /// not the monitor's own.
    pub(super) fn after(&self, read: &Reconciled, other: Option<&ProfileId>) -> Self {
        // A reading that read nothing leaves what was shown, and says why.
        if read.snapshot.is_none() {
            return Self {
                differences: read.differences.clone(),
                unread: None,
                ..self.clone()
            };
        }
        let ownership = match (other, read.cycle, read.closed, read.held) {
            (Some(profile), ..) => Ownership::OtherProfile(profile.clone()),
            (None, Some(cycle), None, _) => Ownership::Owned(cycle),
            (None, _, _, Some(_)) => Ownership::Unowned,
            (None, ..) => Ownership::Flat,
        };
        Self {
            instrument: self.instrument.clone(),
            ownership,
            snapshot: read.snapshot.clone(),
            protection: read.protection.filter(|_| read.closed.is_none()),
            coverage: read.coverage,
            stop: read.stop.clone(),
            open_orders: read.open_orders,
            unowned_orders: read.unowned_orders,
            open_stops: read.open_stops,
            unowned_stops: read.unowned_stops,
            differences: read.differences.clone(),
            accounting: read.accounting.clone(),
            read_at_ms: Some(read.read_at_ms),
            unread: None,
            hold: None,
        }
    }

    /// Whether the snapshot shows anything held.
    pub fn is_held(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|snapshot| !snapshot.is_flat())
    }
}

/// What the held positions of one settlement asset have not realized.
/// Assets are never added to each other (ADR 0002 §12).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unrealized {
    /// The sum of what the venue reported, in the asset.
    pub total: Money,
    /// How many held positions of the asset the venue reported none for:
    /// the total is of the others alone, and never stands for these.
    pub unreported: usize,
}

/// One profile's account as its monitor last read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountView {
    /// Whose account it is: the venue, the environment, the account and
    /// the product line.
    pub profile: ProfileIdentity,
    /// How the account's stream stands, as its connector last knew.
    pub stream: StreamHealth,
    /// Whether the account may have moved unseen: the stream is not up,
    /// its subscription ran out, or it was quiet for too long.
    pub stale: bool,
    /// The account's wallets and margin pools as last read, observed at
    /// `balances.observed_at_ms`. `None` until they were.
    pub balances: Option<AccountSnapshot>,
    /// Every position the monitor follows, by symbol: what the account
    /// holds, whoever opened it, what the store holds a cycle of, and
    /// what the profile may enter.
    pub positions: Vec<PositionView>,
    pub taken_at_ms: TimestampMs,
}

impl AccountView {
    pub fn position(&self, instrument: &InstrumentId) -> Option<&PositionView> {
        self.positions
            .iter()
            .find(|position| &position.instrument == instrument)
    }

    /// The positions that hold something, whoever's they are.
    pub fn held(&self) -> impl Iterator<Item = &PositionView> {
        self.positions.iter().filter(|position| position.is_held())
    }

    /// What the held positions have not realized, one figure for each
    /// settlement asset, in the order the assets first appear.
    pub fn unrealized(&self) -> Result<Vec<Unrealized>, ModelError> {
        let mut by_asset: Vec<(Asset, Option<Money>, usize)> = Vec::new();
        for position in self.held() {
            let settle = &position.instrument.settle;
            let at = match by_asset.iter().position(|(asset, _, _)| asset == settle) {
                Some(at) => at,
                None => {
                    by_asset.push((settle.clone(), None, 0));
                    by_asset.len() - 1
                }
            };
            let Some((_, total, unreported)) = by_asset.get_mut(at) else {
                continue;
            };
            let reported = position
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot.unrealized_pnl.as_ref());
            match (reported, total.as_ref()) {
                (None, _) => *unreported += 1,
                (Some(amount), None) => *total = Some(amount.clone().in_asset(settle)?),
                (Some(amount), Some(sum)) => *total = Some(sum.checked_add(amount)?),
            }
        }
        Ok(by_asset
            .into_iter()
            .map(|(asset, total, unreported)| Unrealized {
                total: total.unwrap_or_else(|| Money::new(rust_decimal::Decimal::ZERO, asset)),
                unreported,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::futures::{
        Exposure, Liquidation, LiquidationGap, MarginMode, OwnerTag, StreamHealth,
    };
    use crate::model::{
        AccountRef, Category, Environment, ExchangeId, Leverage, PositionSide, Price, Quantity,
        Symbol, Venue, VenueAccountId,
    };
    use rust_decimal::Decimal;

    fn money(amount: &str, asset: &str) -> Money {
        let amount = Decimal::from_str_exact(amount).expect("a decimal");
        Money::new(amount, Asset::new(asset).expect("an asset"))
    }

    /// A held position of `symbol`, settled in `settle`, with what its
    /// venue says it has not realized.
    fn held(symbol: &str, settle: &str, unrealized: Option<&str>) -> PositionView {
        let exchange = if settle == "USDT" {
            ExchangeId::BinanceLinear
        } else {
            ExchangeId::BinanceInverse
        };
        let instrument = InstrumentId::new(
            exchange,
            Symbol::new(symbol).expect("a symbol"),
            Asset::new(settle).expect("an asset"),
        );
        let size = Quantity::for_category(exchange.category(), Decimal::ONE).expect("a size");
        let snapshot = PositionSnapshot {
            instrument: instrument.clone(),
            exposure: Some(Exposure {
                side: PositionSide::Long,
                size,
                entry_price: Price::new(Decimal::from(200)).expect("a price"),
            }),
            notional: None,
            leverage: Leverage::new(Decimal::from(5)).expect("a leverage"),
            margin_mode: MarginMode::Cross,
            mark_price: None,
            liquidation: Liquidation::Unavailable(LiquidationGap::ReportedEmpty),
            unrealized_pnl: unrealized.map(|amount| money(amount, settle)),
            margin: None,
            observed_at_ms: 1,
        };
        PositionView {
            ownership: Ownership::Unowned,
            snapshot: Some(snapshot),
            ..PositionView::unread(instrument)
        }
    }

    fn account(positions: Vec<PositionView>) -> AccountView {
        let id = VenueAccountId::issued("9001234").expect("an account id");
        let account = AccountRef::new(Venue::Binance, Environment::Demo, id).expect("an account");
        let profile = ProfileIdentity::new(
            ProfileId::new("main").expect("a profile id"),
            account,
            Category::Linear,
            OwnerTag::new("k3x9p2").expect("an owner tag"),
        );
        AccountView {
            profile: profile.expect("a profile"),
            stream: StreamHealth::unopened(0),
            stale: true,
            balances: None,
            positions,
            taken_at_ms: 2,
        }
    }

    #[test]
    fn what_is_not_realized_is_totalled_for_each_settlement_asset_and_never_across_them() {
        let unread = {
            let sol = held("SOLUSDT", "USDT", None);
            PositionView::unread(sol.instrument)
        };
        let view = account(vec![
            held("BTCUSDT", "USDT", Some("12.5")),
            held("BTCUSD_PERP", "BTC", Some("-0.00012")),
            held("ETHUSDT", "USDT", Some("-2.25")),
            held("XRPUSDT", "USDT", None),
            unread,
        ]);
        assert_eq!(view.held().count(), 4, "what was never read holds nothing");
        let totals = view.unrealized().expect("a total for each asset");
        let shown: Vec<(String, usize)> = totals
            .iter()
            .map(|total| (total.total.to_string(), total.unreported))
            .collect();
        // A position whose venue reported none is counted, never added as
        // nothing.
        assert_eq!(
            shown,
            [
                ("10.25 USDT".to_string(), 1),
                ("-0.00012 BTC".to_string(), 0)
            ]
        );
        // Where the venue reported none at all, the total says so.
        let silent = account(vec![held("XRPUSDT", "USDT", None)]);
        let totals = silent.unrealized().expect("a total");
        assert_eq!(
            (totals[0].total.to_string(), totals[0].unreported),
            ("0 USDT".to_string(), 1)
        );
    }

    #[test]
    fn a_position_that_is_nobodys_or_another_profiles_is_read_only() {
        let other = ProfileId::new("second").expect("a profile id");
        let cycle = PositionCycleId::new(1).expect("a cycle id");
        let read_only = [
            (Ownership::Flat, false, "flat"),
            (Ownership::Owned(cycle), false, "owned"),
            (Ownership::OtherProfile(other), true, "other_profile"),
            (Ownership::Unowned, true, "unowned"),
        ];
        for (ownership, expected, word) in read_only {
            assert_eq!(ownership.is_read_only(), expected, "{word}");
            assert_eq!(ownership.as_str(), word);
        }
    }
}
