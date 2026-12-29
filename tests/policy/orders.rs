//! An entry from the policy to the order, on each backend: sized by the
//! shared rules from what Binance's own adapter reads, held to fresh prices
//! and to the listing's market-order rules, and sent through the profile's
//! route in the unit its line trades in. The venue is played on this
//! machine, with mainnet's own listing as it was recorded
//! (`tests/fixtures/binance_futures_account_cases.json`), and the
//! quantities are the ones ADR 0002's evidence names for the same inputs.
//!
//! One test asks Binance's demo itself, on a run told to twice: it places
//! the smallest market entry each line takes, on both sides, reads the
//! order and its trades back, and closes it reduce-only.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use quantforge::ExchangeErrorKind;
use quantforge::automation::{AssetSettings, PolicyService};
use quantforge::exchange::{FuturesRoute, Lane};
use quantforge::model::futures::{
    ActivationEpoch, ClientOrderId, CloseOrder, EntryOrder, Freshness, FuturesFill,
    FuturesInstrument, FuturesOrder, Observed, OrderLeg, OrderLookup, PROPAGATION_DELAY_MS,
    PolicyChange, RiskPercent, Sizing, SizingRequest, StopFallback, SubmissionCheck, TimeWindow,
};
use quantforge::model::{
    Asset, Category, InstrumentId, Leverage, Money, OperationId, PositionSide, Price, Quantity,
    Symbol,
};
use quantforge::ports::Clock;
use rust_decimal::Decimal;
use serde_json::{Value, json};

use crate::account::{demo_route, route_through, turn};
use crate::routes::{API_KEY, credentials, demo_credentials, gateway, id};
use crate::stand_in::{StandIn, Taken};
use crate::support::{Backend, T, Ticking, on_each_backend};

/// The cases an independent model wrote, of which mainnet's listings are
/// taken.
const CASES: &str = include_str!("../fixtures/binance_futures_account_cases.json");

fn decimal(text: &str) -> Decimal {
    Decimal::from_str_exact(text).expect("a decimal")
}

fn symbol(name: &str) -> Symbol {
    Symbol::new(name).expect("a symbol")
}

/// One entry of ADR 0002's evidence: the contract, the capital and the
/// share of it at risk, the alert's side, expected price and stop, the mark
/// and the book it is sent on, and the quantity the record names for it.
struct Entry {
    line: &'static str,
    category: Category,
    contract: &'static str,
    capital: (&'static str, &'static str),
    risk_percent: &'static str,
    side: PositionSide,
    expected: &'static str,
    stop: &'static str,
    book: (&'static str, &'static str),
    quantity: &'static str,
}

const ENTRIES: [Entry; 4] = [
    // The PRD's p.9 trade: 1 % of 15,000 USDT from 234.23 to 200.00.
    Entry {
        line: "linear",
        category: Category::Linear,
        contract: "SOLUSDT",
        capital: ("15000", "USDT"),
        risk_percent: "1",
        side: PositionSide::Long,
        expected: "234.23",
        stop: "200.00",
        book: ("234.22", "234.25"),
        quantity: "4.38",
    },
    // 1 % of 10,000 USDT, short, stopped 3 % above.
    Entry {
        line: "linear",
        category: Category::Linear,
        contract: "BTCUSDT",
        capital: ("10000", "USDT"),
        risk_percent: "1",
        side: PositionSide::Short,
        expected: "84123.45",
        stop: "86647.20",
        book: ("84123.40", "84123.50"),
        quantity: "0.039",
    },
    // 100 USD contracts: 1 % of 0.5 BTC.
    Entry {
        line: "inverse",
        category: Category::Inverse,
        contract: "BTCUSD_PERP",
        capital: ("0.5", "BTC"),
        risk_percent: "1",
        side: PositionSide::Long,
        expected: "84123.4",
        stop: "81599.6",
        book: ("84123.3", "84123.5"),
        quantity: "135",
    },
    // 10 USD contracts: 0.5 % of 2 ETH, short, the stop rounded away.
    Entry {
        line: "inverse",
        category: Category::Inverse,
        contract: "ETHUSD_PERP",
        capital: ("2", "ETH"),
        risk_percent: "0.5",
        side: PositionSide::Short,
        expected: "3012.34",
        stop: "3105.555",
        book: ("3012.30", "3012.40"),
        quantity: "100",
    },
];

/// The listing mainnet gave `line`, as the cases recorded it.
pub(crate) fn listing(line: &str) -> Value {
    let cases: Value = serde_json::from_str(CASES).expect("the cases");
    let name = format!("{line}-mainnet-instruments");
    let case = cases["cases"]
        .as_array()
        .expect("the cases")
        .iter()
        .find(|case| case["name"] == name.as_str())
        .unwrap_or_else(|| panic!("no case {name}"));
    case["venue"][0]["answer"].clone()
}

/// The value of the parameter `name` of a request's query.
fn param<'a>(taken: &'a Taken, name: &str) -> &'a str {
    let prefix = format!("{name}=");
    taken
        .query
        .split('&')
        .find_map(|pair| pair.strip_prefix(prefix.as_str()))
        .unwrap_or_default()
}

/// Binance's futures played on this machine: mainnet's listings as they
/// were recorded, the account `SgsR`, one-way and in single-asset mode, with
/// its wallets, brackets and fee rates, each contract's prices as `books`
/// has them, and every order taken.
async fn venue(books: Arc<Mutex<HashMap<&'static str, (String, String)>>>) -> StandIn {
    let (linear, inverse) = (listing("linear"), listing("inverse"));
    StandIn::answering(move |taken| {
        let named = param(taken, "symbol").to_string();
        let wallet = |asset: &str, held: &str| {
            json!({ "accountAlias": "SgsR", "asset": asset, "balance": held,
                    "availableBalance": held })
        };
        let book = || {
            let books = books.lock().expect("the books");
            let (bid, ask) = books.get(named.as_str()).expect("a book").clone();
            let mark = json!({ "symbol": named, "markPrice": bid, "indexPrice": bid, "time": T });
            let top = json!({ "symbol": named, "bidPrice": bid, "askPrice": ask, "time": T });
            (mark, top)
        };
        let tier = |cap: &str| {
            json!([{ "symbol": named, "brackets": [
                { "bracket": 1, "initialLeverage": 50, cap: 50_000, "notionalFloor": 0 }
            ] }])
        };
        let fees = json!({ "symbol": named, "makerCommissionRate": "0.000200",
                           "takerCommissionRate": "0.000500" });
        let body = match (taken.method.as_str(), taken.path.as_str()) {
            (_, "/fapi/v1/time" | "/dapi/v1/time") => json!({ "serverTime": T }),
            (_, "/fapi/v1/exchangeInfo") => linear.clone(),
            (_, "/dapi/v1/exchangeInfo") => inverse.clone(),
            (_, "/fapi/v3/balance") => json!([wallet("USDT", "15000.00000000")]),
            (_, "/dapi/v1/balance") => {
                json!([wallet("BTC", "0.50000000"), wallet("ETH", "2.00000000")])
            }
            (_, "/fapi/v1/accountConfig") => {
                json!({ "dualSidePosition": false, "multiAssetsMargin": false })
            }
            (_, "/fapi/v1/leverageBracket") => tier("notionalCap"),
            (_, "/dapi/v2/leverageBracket") => tier("qtyCap"),
            (_, "/fapi/v1/commissionRate" | "/dapi/v1/commissionRate") => fees,
            (_, "/fapi/v1/premiumIndex") => book().0,
            (_, "/dapi/v1/premiumIndex") => json!([book().0]),
            (_, "/fapi/v1/ticker/bookTicker") => book().1,
            (_, "/dapi/v1/ticker/bookTicker") => json!([book().1]),
            ("POST", "/fapi/v1/order" | "/dapi/v1/order") => json!({
                "symbol": named, "orderId": 8_389_765_519_u64,
                "clientOrderId": param(taken, "newClientOrderId"), "status": "NEW",
            }),
            _ => {
                return (
                    404,
                    Vec::new(),
                    json!({ "code": -5000, "msg": "no such path" }),
                );
            }
        };
        (200, Vec::new(), body)
    })
    .await
}

/// The orders `venue` was sent: each one's symbol, side, quantity and
/// whether it was reduce-only.
fn orders(venue: &StandIn) -> Vec<[String; 4]> {
    venue
        .taken()
        .iter()
        .filter(|taken| taken.method == "POST")
        .map(|taken| {
            ["symbol", "side", "quantity", "reduceOnly"].map(|name| param(taken, name).to_string())
        })
        .collect()
}

/// The contract `name` as the line lists it now.
pub(crate) async fn listed(route: &FuturesRoute, name: &str) -> FuturesInstrument {
    let instruments = route.instruments(Lane::Ordinary);
    let listed = instruments.instruments().await.expect("the listing");
    let found = listed
        .into_iter()
        .find(|instrument| instrument.id().symbol == symbol(name));
    found.unwrap_or_else(|| panic!("the line lists no {name}"))
}

async fn an_entry_is_sized_from_what_its_line_reads_and_sent_in_the_lines_own_unit<B: Backend>(
    backend: &B,
) {
    let books: Arc<Mutex<HashMap<&'static str, (String, String)>>> = Arc::default();
    let venue = venue(books.clone()).await;
    let clock = Arc::new(Ticking::default());
    let store = backend.open();
    let service = PolicyService::new(&store, clock.as_ref());
    let gateway = gateway(&venue).timed_by(clock.clone());
    let mut sent = Vec::new();
    for (number, entry) in ENTRIES.iter().enumerate() {
        let name = entry.contract;
        let (bid, ask) = entry.book;
        books
            .lock()
            .expect("the books")
            .insert(name, (bid.to_string(), ask.to_string()));
        // The operator's side: a profile on the venue's word, the contract
        // as its line lists it, and capital in what it settles in.
        let profile = id(entry.line);
        if service.policy(&profile).is_err() {
            let venue = gateway
                .connect(entry.category, credentials(API_KEY))
                .expect("a connector");
            let created = service.create_profile_on(profile.clone(), venue.as_ref());
            created.await.expect("a profile");
        }
        let kept = service.policy(&profile).expect("the kept policy");
        let route = gateway
            .open(kept.identity(), credentials(API_KEY))
            .await
            .expect("a route");
        let settings = AssetSettings {
            enabled: true,
            risk_percent: Some(RiskPercent::new(decimal(entry.risk_percent)).expect("a risk")),
            stop: StopFallback::Off,
            leverage: Some(Leverage::new(Decimal::from(5)).expect("a leverage")),
        };
        let instruments = route.instruments(Lane::Ordinary);
        service
            .add_asset(
                &profile,
                None,
                &symbol(name),
                settings,
                instruments.as_ref(),
            )
            .await
            .expect("a contract the line lists");
        let (amount, asset) = entry.capital;
        let capital = Money::new(decimal(amount), Asset::new(asset).expect("an asset"));
        service
            .change(&profile, None, &PolicyChange::SetCapital(capital))
            .expect("capital");

        // The executor's side: everything sizing reads, from the line.
        let instrument = listed(&route, name).await;
        let policy = service.entry(&profile, &instrument).expect("a snapshot");
        let account = route.account(Lane::Ordinary);
        let snapshot = account.account().await.expect("the account");
        let brackets = account.leverage_brackets(instrument.id()).await;
        let brackets = brackets.expect("the brackets");
        let fees = account.fee_rates(instrument.id()).await.expect("the fees");
        let settle = instrument.id().settle.clone();
        let request = SizingRequest {
            policy: &policy,
            side: entry.side,
            expected_price: Price::new(decimal(entry.expected)).expect("a price"),
            signal_stop: Some(Price::new(decimal(entry.stop)).expect("a stop")),
            instrument: &instrument,
            brackets: Observed {
                value: brackets.as_slice(),
                at_ms: clock.now_ms(),
            },
            fees: Observed {
                value: fees,
                at_ms: clock.now_ms(),
            },
            account: &snapshot,
            reserved: &Money::new(Decimal::ZERO, settle),
            usd_index: None,
            now_ms: clock.now_ms(),
            freshness: Freshness::default(),
        };
        let sized = match request.size().expect("inputs sizing trusts") {
            Sizing::Sized(sized) => sized,
            Sizing::Refused(refusal) => panic!("{name}: {refusal}"),
        };
        assert_eq!(
            sized.quantity().value().to_string(),
            entry.quantity,
            "{name}"
        );
        assert_eq!(
            matches!(sized.quantity(), Quantity::Contracts(_)),
            entry.category == Category::Inverse,
            "{name}: its line's unit"
        );

        // Just before it is sent: fresh prices, and the listing's own
        // market-order rules.
        let prices = instruments.prices(instrument.id()).await.expect("prices");
        let check = sized.at_submission(&prices, clock.now_ms(), &Freshness::default());
        let check = check.expect("prices sizing trusts");
        assert!(
            matches!(check, SubmissionCheck::Clear(_)),
            "{name}: {check:?}"
        );
        let operation = OperationId::new(7 + number as u64).expect("an operation");
        let order_id = ClientOrderId::new(
            kept.identity().owner_tag().clone(),
            ActivationEpoch(1),
            operation,
            OrderLeg::Entry,
            1,
        )
        .expect("a client order id");
        let order = EntryOrder::new(
            &instrument,
            sized.side(),
            sized.quantity(),
            order_id.clone(),
            None,
        )
        .expect("an order its listing takes");
        let ack = route.entry().submit_entry(&order).await.expect("an ack");
        assert_eq!(ack.client_order_id, order_id);
        let side = if entry.side == PositionSide::Long {
            "BUY"
        } else {
            "SELL"
        };
        sent.push([name, side, entry.quantity, ""].map(str::to_string));
        assert_eq!(orders(&venue), sent, "{name}");

        // A stop the touch has reached refuses the entry, and so does a
        // quantity the listing's market orders no longer take: nothing is
        // sent for either.
        let stop = sized.stop().price.to_string();
        let crossed = if entry.side == PositionSide::Long {
            (stop, entry.expected.to_string())
        } else {
            (entry.expected.to_string(), stop)
        };
        books.lock().expect("the books").insert(name, crossed);
        let prices = instruments.prices(instrument.id()).await.expect("prices");
        let check = sized.at_submission(&prices, clock.now_ms(), &Freshness::default());
        assert!(
            matches!(check, Ok(SubmissionCheck::Refused(_))),
            "{name}: {check:?}"
        );
        let coarser = Quantity::for_category(entry.category, decimal(entry.quantity))
            .and_then(|quantity| quantity.checked_add(quantity))
            .expect("a step");
        let mut spec = instrument.spec().clone();
        spec.market_step = coarser;
        let relisted = FuturesInstrument::try_from(spec).expect("a listing read again");
        let refused = EntryOrder::new(&relisted, sized.side(), sized.quantity(), order_id, None);
        let refused = refused.expect_err("a quantity off the listing's step");
        assert!(
            refused
                .to_string()
                .contains("must be a whole number of steps"),
            "{name}: {refused}"
        );
        assert_eq!(orders(&venue), sent, "{name}: nothing more was sent");
    }
}

/// Set to `1` beside `QUANTFORGE_TEST_FUTURES_DEMO`, it tells the test
/// below to place orders on the demo account: a market entry of the
/// smallest size each line takes, on both sides, each closed again.
pub(crate) const DEMO_ORDERS: &str = "QUANTFORGE_TEST_FUTURES_DEMO_ORDERS";

/// How long the demo test waits for an order to end.
pub(crate) const SETTLES_WITHIN: Duration = Duration::from_secs(20);

/// One run's client order IDs, of the route's own profile.
pub(crate) struct Ids<'r> {
    pub(crate) route: &'r FuturesRoute,
    pub(crate) next: u64,
}

impl Ids<'_> {
    pub(crate) fn next(&mut self, leg: OrderLeg) -> ClientOrderId {
        self.next += 1;
        let operation = OperationId::new(self.next).expect("an operation");
        let owner = self.route.profile().owner_tag().clone();
        ClientOrderId::new(owner, ActivationEpoch(1), operation, leg, 1).expect("an id")
    }
}

/// Looks the order `id` up until Binance knows it and it has ended, and
/// answers it with its trades and how long after `sent` it was first found:
/// counted to the answer that found it, since the order had until then to
/// show, the lookup's own way there and back included.
pub(crate) async fn settled(
    route: &FuturesRoute,
    instrument: &InstrumentId,
    id: &ClientOrderId,
    sent: Instant,
    sent_at_ms: i64,
) -> Result<(FuturesOrder, Vec<FuturesFill>, Duration), String> {
    let orders = route.orders(Lane::Protective);
    let mut found_after = None;
    loop {
        let waited = sent.elapsed();
        match orders.order(instrument, id).await {
            Ok(OrderLookup::Found(order)) => {
                let found_after = *found_after.get_or_insert_with(|| sent.elapsed());
                if order.status.is_final() {
                    let now_ms = quantforge::now_utc_ms();
                    // A minute on each side: the test's clock and Binance's
                    // need not agree to the millisecond.
                    let window = TimeWindow::new(sent_at_ms - 60_000, now_ms + 60_000);
                    let window = window.map_err(|error| error.to_string())?;
                    let fills = orders.fills(instrument, window).await;
                    let fills = fills.map_err(|error| format!("its trades: {error}"))?;
                    let own = fills
                        .into_iter()
                        .filter(|fill| fill.venue_order_id == order.venue_order_id)
                        .collect();
                    return Ok((*order, own, found_after));
                }
            }
            Ok(OrderLookup::NotFound { .. }) => {
                if found_after.is_some() {
                    return Err(format!("{id} was found and then was not"));
                }
                if waited.as_millis() > PROPAGATION_DELAY_MS.unsigned_abs().into() {
                    return Err(format!(
                        "{id} was not found within the propagation delay of {PROPAGATION_DELAY_MS} \
                         ms after it was acknowledged"
                    ));
                }
            }
            Err(error) => return Err(format!("looking {id} up: {error}")),
        }
        if waited > SETTLES_WITHIN + Duration::from_millis(PROPAGATION_DELAY_MS.unsigned_abs()) {
            return Err(format!("{id} did not end within {SETTLES_WITHIN:?}"));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The smallest quantity `instrument`'s market orders take that is worth
/// its minimum notional at `price`, with a tenth to spare.
pub(crate) fn smallest(instrument: &FuturesInstrument, price: Price) -> Quantity {
    let spec = instrument.spec();
    let (step, least) = (spec.market_step.value(), spec.market_min_qty.value());
    let needed = match &spec.min_notional {
        Some(notional) => notional.amount() * decimal("1.1") / price.value(),
        None => Decimal::ZERO,
    };
    let steps = (needed.max(least) / step).ceil();
    Quantity::for_category(instrument.category(), steps * step).expect("a quantity")
}

/// An entry from the moment it is sent until it is read back as ended: its
/// client ID, and the moment the propagation delay has passed for it. A
/// position read as flat says nothing of an order that may still fill, so
/// what cleans up after a round trip ends such an entry before it reads the
/// position.
pub(crate) struct Unsettled {
    pub(crate) id: ClientOrderId,
    pub(crate) known_by: Instant,
}

/// One side of the demo test on one contract: an entry, found and read
/// back with its trades, the position it opened, and its close. `unsettled`
/// holds the entry while it may still fill, whatever the round trip comes
/// to.
pub(crate) async fn round_trip(
    route: &FuturesRoute,
    instrument: &FuturesInstrument,
    side: PositionSide,
    ids: &mut Ids<'_>,
    unsettled: &mut Option<Unsettled>,
) -> Result<String, String> {
    let name = instrument.id().symbol.clone();
    let failed =
        |what: &str, error: &dyn std::fmt::Display| format!("{name} {side}: {what}: {error}");
    let prices = route
        .instruments(Lane::Ordinary)
        .prices(instrument.id())
        .await;
    let prices = prices.map_err(|error| failed("its prices", &error))?;
    let quantity = smallest(instrument, prices.mark);
    let entry_id = ids.next(OrderLeg::Entry);
    let entry = EntryOrder::new(instrument, side, quantity, entry_id.clone(), None)
        .map_err(|error| failed("the entry order", &error))?;
    let (sent, sent_at_ms) = (Instant::now(), quantforge::now_utc_ms());
    let ack = route.entry().submit_entry(&entry).await;
    // Unless Binance refused it, the entry may fill until it is read back
    // as ended: an answer that is lost leaves it as open as an ack does.
    if !matches!(&ack, Err(error) if error.rejection(&entry_id).is_some()) {
        *unsettled = Some(Unsettled {
            id: entry_id.clone(),
            known_by: sent + Duration::from_millis(PROPAGATION_DELAY_MS.unsigned_abs()),
        });
    }
    let ack = ack.map_err(|error| failed("the entry", &error))?;
    let (order, fills, found_after) =
        settled(route, instrument.id(), &entry_id, sent, sent_at_ms).await?;
    *unsettled = None;
    if ack.venue_order_id.as_ref() != Some(&order.venue_order_id) {
        return Err(failed("the order found", &"another than was acknowledged"));
    }
    let filled: Decimal = fills.iter().map(|fill| fill.quantity.value()).sum();
    if order.filled.is_zero() || filled != order.filled.value() {
        return Err(format!(
            "{name} {side}: the order reports {} filled, and its trades {filled}",
            order.filled
        ));
    }
    let account = route.account(Lane::Protective);
    let held = account.position(instrument.id()).await;
    let held = held.map_err(|error| failed("the position", &error))?;
    let exposure = held.exposure.filter(|held| held.side == side);
    let Some(exposure) = exposure.filter(|held| held.size == order.filled) else {
        return Err(format!(
            "{name} {side}: {} was filled, and the account holds {:?}",
            order.filled, held.exposure
        ));
    };

    // The close, for what is held; then one more, which finds nothing.
    let close_id = ids.next(OrderLeg::Close);
    let close = CloseOrder::new(
        instrument.id().clone(),
        side,
        exposure.size,
        close_id.clone(),
    )
    .map_err(|error| failed("the close order", &error))?;
    let (sent, sent_at_ms) = (Instant::now(), quantforge::now_utc_ms());
    let protection = route.protection();
    let closed = protection.submit_close(&close).await;
    closed.map_err(|error| failed("the close", &error))?;
    let (closing, closing_fills, _) =
        settled(route, instrument.id(), &close_id, sent, sent_at_ms).await?;
    if !closing.reduce_only || closing.filled != exposure.size {
        return Err(format!(
            "{name} {side}: the close reports {} filled, reduce-only: {}",
            closing.filled, closing.reduce_only
        ));
    }
    let flat = account.position(instrument.id()).await;
    let flat = flat.map_err(|error| failed("the position", &error))?;
    if !flat.is_flat() {
        return Err(format!(
            "{name} {side}: {:?} is held after the close",
            flat.exposure
        ));
    }
    let again = CloseOrder::new(
        instrument.id().clone(),
        side,
        exposure.size,
        ids.next(OrderLeg::Close),
    )
    .map_err(|error| failed("the second close order", &error))?;
    match protection.submit_close(&again).await {
        Err(error) if error.kind() == ExchangeErrorKind::Rejected => {}
        other => {
            return Err(format!(
                "{name} {side}: a close of nothing came to {other:?}"
            ));
        }
    }
    match protection.cancel_order(instrument.id(), &entry_id).await {
        Err(error) if error.kind() == ExchangeErrorKind::UnknownOrder => {}
        other => {
            return Err(format!(
                "{name} {side}: a cancel of an ended order: {other:?}"
            ));
        }
    }
    Ok(format!(
        "{name} {side}: {} filled at {:?} in {} trades, found {} ms after it was sent; closed in \
         {} trades",
        order.filled,
        order.average_price,
        fills.len(),
        found_after.as_millis(),
        closing_fills.len()
    ))
}

/// How often the cleanup asks again for an entry it is ending.
const ASKS_AGAIN_AFTER: Duration = Duration::from_millis(250);

/// Ends an entry that nobody saw end: it is looked up until it has ended,
/// and cancelled where it is still open. One that Binance still does not
/// know once the propagation delay has passed is an error, and so is one
/// that cannot be looked up: neither proves that it was never placed
/// (item 15 of docs/futures-venues.md).
async fn ended(
    route: &FuturesRoute,
    instrument: &InstrumentId,
    entry: &Unsettled,
) -> Result<(), String> {
    let Unsettled { id, known_by } = entry;
    let orders = route.orders(Lane::Protective);
    let patience = Duration::from_millis(PROPAGATION_DELAY_MS.unsigned_abs()) + SETTLES_WITHIN;
    let began = Instant::now();
    let mut cancelled = false;
    loop {
        match orders.order(instrument, id).await {
            Ok(OrderLookup::Found(order)) if order.status.is_final() => return Ok(()),
            Ok(OrderLookup::Found(_)) if cancelled => {}
            Ok(OrderLookup::Found(_)) => {
                match route.protection().cancel_order(instrument, id).await {
                    Ok(()) => {}
                    // It ended between the lookup and the cancel.
                    Err(error) if error.kind() == ExchangeErrorKind::UnknownOrder => {}
                    Err(error) => {
                        return Err(format!(
                            "the entry {id} is still open, and its cancel failed: {error}"
                        ));
                    }
                }
                cancelled = true;
            }
            Ok(OrderLookup::NotFound { .. }) if Instant::now() >= *known_by => {
                return Err(format!(
                    "the entry {id} may stand: binance did not know it {PROPAGATION_DELAY_MS} ms \
                     after it was sent, which does not prove that it was never placed"
                ));
            }
            Ok(OrderLookup::NotFound { .. }) => {}
            Err(error) => {
                return Err(format!(
                    "the entry {id} may stand: it could not be looked up: {error}"
                ));
            }
        }
        if began.elapsed() > patience {
            return Err(format!(
                "the entry {id} may stand: it was not seen to end within {patience:?}"
            ));
        }
        tokio::time::sleep(ASKS_AGAIN_AFTER).await;
    }
}

/// Closes, reduce-only, whatever the account holds of `instrument`, waits
/// for that close to end, and reads the position again. Where something was
/// held, the error says what, how its close ended, and what is held now.
async fn closed_out(
    route: &FuturesRoute,
    instrument: &FuturesInstrument,
    ids: &mut Ids<'_>,
) -> Result<(), String> {
    let account = route.account(Lane::Protective);
    let held = account.position(instrument.id()).await;
    let held = held.map_err(|error| format!("the position could not be read: {error}"))?;
    let Some(exposure) = held.exposure.filter(|held| !held.size.is_zero()) else {
        return Ok(());
    };
    let left = format!("{} {} was left held", exposure.size, exposure.side);
    let id = ids.next(OrderLeg::Close);
    let close = CloseOrder::new(
        instrument.id().clone(),
        exposure.side,
        exposure.size,
        id.clone(),
    )
    .map_err(|error| format!("{left}: {error}"))?;
    let (sent, sent_at_ms) = (Instant::now(), quantforge::now_utc_ms());
    let close = match route.protection().submit_close(&close).await {
        Err(error) if error.rejection(&id).is_some() => format!("was refused: {error}"),
        // Acknowledged, or its answer lost: it is looked up either way.
        _ => match settled(route, instrument.id(), &id, sent, sent_at_ms).await {
            Ok((order, ..)) => format!("filled {}", order.filled),
            Err(error) => format!("was not seen to end: {error}"),
        },
    };
    let now = match account.position(instrument.id()).await {
        Ok(now) => match now.exposure.filter(|held| !held.size.is_zero()) {
            None => "the account is flat now".to_string(),
            Some(still) => format!(
                "{} {} is still held: look at the account",
                still.size, still.side
            ),
        },
        Err(error) => {
            format!("the position could not be read again: look at the account: {error}")
        }
    };
    Err(format!("{left}: its close {id} {close}; {now}"))
}

/// Leaves the account flat of `instrument` after a round trip, whatever the
/// round trip came to: the entry it did not see end is ended first, and
/// what the account then holds is closed, reduce-only, and read to be gone.
/// It is `Ok` only where nothing was left; otherwise the error says what
/// was, and how the account stands now.
pub(crate) async fn left_flat(
    route: &FuturesRoute,
    instrument: &FuturesInstrument,
    unsettled: Option<Unsettled>,
    ids: &mut Ids<'_>,
) -> Result<(), String> {
    let entry = match &unsettled {
        Some(entry) => ended(route, instrument.id(), entry).await,
        None => Ok(()),
    };
    let position = closed_out(route, instrument, ids).await;
    let left: Vec<String> = [entry, position]
        .into_iter()
        .filter_map(Result::err)
        .collect();
    if left.is_empty() {
        Ok(())
    } else {
        Err(left.join("; "))
    }
}

/// What the venue played below holds of SOLUSDT: the position, each order
/// it knows by its client ID, as `GET /fapi/v1/order` gives it, whether a
/// reduce-only order takes away what is held, as Binance's does, and how
/// long its next answer to a lookup takes.
struct Played {
    held: &'static str,
    orders: HashMap<String, Value>,
    closes: bool,
    slow: Duration,
}

/// One market order of SOLUSDT as Binance reads it back.
fn order_row(id: &str, number: u64, side: &str, asked: &str, filled: &str, status: &str) -> Value {
    let price = if filled == "0" { "0.00000" } else { "234.2300" };
    json!({
        "avgPrice": price, "clientOrderId": id, "executedQty": filled, "orderId": number,
        "origQty": asked, "origType": "MARKET", "price": "0", "reduceOnly": side == "SELL",
        "side": side, "positionSide": "BOTH", "status": status, "stopPrice": "0",
        "closePosition": false, "symbol": "SOLUSDT", "time": T, "timeInForce": "GTC",
        "type": "MARKET", "updateTime": T, "workingType": "CONTRACT_PRICE",
        "priceProtect": false, "priceMatch": "NONE",
        "selfTradePreventionMode": "EXPIRE_MAKER", "cumQuote": "0", "goodTillDate": 0,
    })
}

/// Binance's USDⓈ-M played on this machine for one LONG of SOLUSDT, with
/// mainnet's listing as it was recorded: the account `SgsR`, one-way, what
/// `book` holds, its orders looked up and cancelled by client ID, a
/// reduce-only order taken, and one trade for each order that filled.
async fn played(book: Arc<Mutex<Played>>) -> StandIn {
    let linear = listing("linear");
    StandIn::answering(move |taken| {
        let mut book = book.lock().expect("the book");
        let named = param(taken, "origClientOrderId").to_string();
        let refused =
            |code: i64, said: &str| (400, Vec::new(), json!({ "code": code, "msg": said }));
        let body = match (taken.method.as_str(), taken.path.as_str()) {
            ("GET", "/fapi/v1/time") => json!({ "serverTime": T }),
            ("GET", "/fapi/v1/exchangeInfo") => linear.clone(),
            ("GET", "/fapi/v3/balance") => json!([{
                "accountAlias": "SgsR", "asset": "USDT", "balance": "15000.00000000",
                "availableBalance": "15000.00000000",
            }]),
            ("GET", "/fapi/v1/symbolConfig") => json!([{
                "symbol": "SOLUSDT", "marginType": "CROSSED", "isAutoAddMargin": false,
                "leverage": 5, "maxNotionalValue": "1000000",
            }]),
            ("GET", "/fapi/v3/positionRisk") if book.held == "0" => json!([]),
            ("GET", "/fapi/v3/positionRisk") => json!([{
                "symbol": "SOLUSDT", "positionSide": "BOTH", "positionAmt": book.held,
                "entryPrice": "234.2300", "breakEvenPrice": "234.2300",
                "markPrice": "236.10000000", "unRealizedProfit": "8.19060000",
                "liquidationPrice": "0", "isolatedMargin": "0", "notional": "1034.11800000",
                "marginAsset": "USDT", "isolatedWallet": "0", "initialMargin": "206.82360000",
                "maintMargin": "4.13647200", "positionInitialMargin": "206.82360000",
                "openOrderInitialMargin": "0", "adl": 2, "bidNotional": "0",
                "askNotional": "0", "updateTime": T,
            }]),
            ("GET", "/fapi/v1/order") => {
                std::thread::sleep(std::mem::take(&mut book.slow));
                match book.orders.get(&named) {
                    Some(row) => row.clone(),
                    None => return refused(-2013, "Order does not exist."),
                }
            }
            ("DELETE", "/fapi/v1/order") => match book.orders.get_mut(&named) {
                Some(row) if row["status"] == "PARTIALLY_FILLED" => {
                    row["status"] = json!("CANCELED");
                    row.clone()
                }
                _ => return refused(-2011, "Unknown order sent."),
            },
            ("POST", "/fapi/v1/order") => {
                let (id, asked) = (param(taken, "newClientOrderId"), param(taken, "quantity"));
                let (filled, status) = if book.closes {
                    book.held = "0";
                    (asked, "FILLED")
                } else {
                    ("0", "EXPIRED")
                };
                let row = order_row(id, 8_389_765_600, "SELL", asked, filled, status);
                book.orders.insert(id.to_string(), row.clone());
                row
            }
            ("GET", "/fapi/v1/userTrades") => {
                let from: i64 = param(taken, "startTime").parse().expect("a start");
                let filled = book.orders.values().filter(|row| row["executedQty"] != "0");
                let trades = filled.map(|row| {
                    json!({
                        "symbol": "SOLUSDT", "id": row["orderId"], "orderId": row["orderId"],
                        "pair": "SOLUSDT", "side": row["side"], "price": "234.2300",
                        "qty": row["executedQty"], "realizedPnl": "0", "marginAsset": "USDT",
                        "commission": "0.23423000", "commissionAsset": "USDT",
                        "time": from + 60_000, "positionSide": "BOTH",
                        "buyer": row["side"] == "BUY", "maker": false, "quoteQty": "468.46000",
                        "baseQty": "0",
                    })
                });
                Value::Array(trades.collect())
            }
            _ => {
                return (
                    404,
                    Vec::new(),
                    json!({ "code": -5000, "msg": "no such path" }),
                );
            }
        };
        (200, Vec::new(), body)
    })
    .await
}

/// The venue played above holding `held` of SOLUSDT, and a route to it.
async fn played_route(held: &'static str) -> (Arc<Mutex<Played>>, StandIn, FuturesRoute) {
    let book = Arc::new(Mutex::new(Played {
        held,
        orders: HashMap::new(),
        closes: true,
        slow: Duration::ZERO,
    }));
    let venue = played(book.clone()).await;
    let route = route_through(&gateway(&venue), &credentials(API_KEY), Category::Linear).await;
    (book, venue, route)
}

/// What `venue` took since its first `skipped` requests that was no read,
/// each with its client ID, and where the first of them stands among the
/// requests.
fn written(venue: &StandIn, skipped: usize) -> (Vec<String>, Option<usize>) {
    let taken = &venue.taken()[skipped..];
    let wrote = |taken: &&Taken| taken.method != "GET";
    let said = taken.iter().filter(wrote).map(|taken| {
        let id = ["origClientOrderId", "newClientOrderId"].map(|name| param(taken, name));
        format!("{} {}", taken.method, id.concat())
    });
    (said.collect(), taken.iter().position(|taken| wrote(&taken)))
}

// The demo's own failures cannot be asked for, so its cleanup is run here,
// on a venue played on this machine. A position read as flat says nothing
// of an entry that may still fill, and a close that was sent says nothing of
// what it left: the cleanup says flat only once it has seen both end.
#[tokio::test]
async fn the_demo_tests_cleanup_ends_an_entry_nobody_saw_end_and_reads_what_its_close_left() {
    let (book, venue, route) = played_route("0").await;
    let instrument = listed(&route, "SOLUSDT").await;
    let mut ids = Ids {
        route: &route,
        next: 0,
    };

    // Nothing left: reads alone, and nothing to say.
    let mut asked = venue.taken().len();
    let nothing = left_flat(&route, &instrument, None, &mut ids).await;
    assert_eq!(nothing, Ok(()));
    assert_eq!(written(&venue, asked), (Vec::new(), None));

    // An entry Binance does not know once the propagation delay has passed
    // may stand all the same: the account reads flat, and is not said to be.
    let entry = ids.next(OrderLeg::Entry);
    let unknown = Unsettled {
        id: entry.clone(),
        known_by: Instant::now(),
    };
    asked = venue.taken().len();
    let left = left_flat(&route, &instrument, Some(unknown), &mut ids).await;
    let left = left.expect_err("an entry that may stand");
    assert!(
        left.contains(&format!("the entry {entry} may stand"))
            && left.contains("does not prove that it was never placed"),
        "{left}"
    );
    assert_eq!(written(&venue, asked), (Vec::new(), None));

    // An entry found open, with part of it filled: it is cancelled and seen
    // to end before the position is read, and what it left is closed,
    // reduce-only, the close seen to end and the position read again.
    {
        let (name, mut book) = (entry.to_string(), book.lock().expect("the book"));
        let open = order_row(
            &name,
            8_389_765_519,
            "BUY",
            "4.38",
            "2.00",
            "PARTIALLY_FILLED",
        );
        book.orders.insert(name, open);
        book.held = "2.00";
    }
    let unsettled = Unsettled {
        id: entry.clone(),
        known_by: Instant::now(),
    };
    // The ID the cleanup's close will carry: the next one.
    let close = Ids {
        route: &route,
        next: ids.next,
    }
    .next(OrderLeg::Close);
    asked = venue.taken().len();
    let left = left_flat(&route, &instrument, Some(unsettled), &mut ids).await;
    let left = left.expect_err("a position that was left");
    assert_eq!(
        left,
        format!("2.00 long was left held: its close {close} filled 2.00; the account is flat now")
    );
    let (wrote, first) = written(&venue, asked);
    assert_eq!(wrote, [format!("DELETE {entry}"), format!("POST {close}")]);
    let paths = venue.paths()[asked..].to_vec();
    let read = "GET /fapi/v3/positionRisk";
    assert!(
        first < paths.iter().position(|path| path == read),
        "the entry is ended before the position is read: {paths:?}"
    );
    let closed = paths.iter().rposition(|path| path == "POST /fapi/v1/order");
    let looked = paths.iter().rposition(|path| path == "GET /fapi/v1/order");
    assert!(
        closed < looked && looked < paths.iter().rposition(|path| path == read),
        "the close is seen to end, and then the position is read: {paths:?}"
    );

    // A close that fills nothing leaves the position, and the cleanup says
    // what is still held instead of taking the close for its effect.
    {
        let mut book = book.lock().expect("the book");
        book.held = "4.38";
        book.closes = false;
    }
    let left = left_flat(&route, &instrument, None, &mut ids).await;
    let left = left.expect_err("a position that is still held");
    assert!(
        left.starts_with("4.38 long was left held: its close ")
            && left.ends_with(" filled 0; 4.38 long is still held: look at the account"),
        "{left}"
    );
}

// How long an order took to show is counted to the answer that first found
// it: a lookup that is on its way while the order appears has not found it
// any sooner than it answers.
#[tokio::test]
async fn an_order_is_first_found_when_the_lookup_that_finds_it_answers() {
    let (book, _venue, route) = played_route("0").await;
    let instrument = listed(&route, "SOLUSDT").await;
    let id = Ids {
        route: &route,
        next: 0,
    }
    .next(OrderLeg::Entry);
    let slow = Duration::from_millis(200);
    {
        let (name, mut book) = (id.to_string(), book.lock().expect("the book"));
        let filled = order_row(&name, 8_389_765_519, "BUY", "4.38", "4.38", "FILLED");
        book.orders.insert(name, filled);
        book.slow = slow;
    }
    let (sent, sent_at_ms) = (Instant::now(), quantforge::now_utc_ms());
    let found = settled(&route, instrument.id(), &id, sent, sent_at_ms).await;
    let (order, fills, found_after) = found.expect("an order that has ended");
    assert_eq!(order.client_id, Some(id.to_string()));
    assert_eq!(fills.len(), 1);
    assert!(found_after >= slow, "found after {found_after:?}");
}

// Orders on Binance's futures demo, on a run told to twice: the smallest
// market entry each line's reference contract takes, LONG and then SHORT,
// each found by its client ID, read back with its trades, and closed
// reduce-only; a second close, which finds nothing held and sends nothing;
// and a cancel of an order that has ended. It answers item 15 of
// docs/futures-venues.md for the demo: how long after it was sent an order
// was first found, which the test prints. Each contract has to be flat with
// no order open before it runs, and is left flat: a run that fails
// part-way ends the entry it did not see end, closes what it holds, reads
// that the close left nothing, and says so.
#[tokio::test]
async fn on_the_futures_demo_an_entry_is_found_read_back_and_closed_reduce_only() {
    let _turn = turn().await;
    let Some(credentials) = demo_credentials() else {
        return;
    };
    if !std::env::var(DEMO_ORDERS).is_ok_and(|told| told == "1") {
        eprintln!("skipping: {DEMO_ORDERS} is unset");
        return;
    }
    for (category, traded) in [
        (Category::Linear, "BTCUSDT"),
        (Category::Inverse, "BTCUSD_PERP"),
    ] {
        let (_gateway, route) = demo_route(&credentials, category).await;
        let instrument = listed(&route, traded).await;
        let before = route
            .account(Lane::Protective)
            .position(instrument.id())
            .await;
        assert!(
            before.expect("the position").is_flat(),
            "{traded} has to be flat before this test trades it"
        );
        let open = route
            .orders(Lane::Protective)
            .open_orders(instrument.id())
            .await;
        assert!(
            open.expect("the open orders").is_empty(),
            "{traded} has to have no order open before this test trades it"
        );
        let unknown = ClientOrderId::new(
            route.profile().owner_tag().clone(),
            ActivationEpoch(1),
            OperationId::new(999_999).expect("an operation"),
            OrderLeg::Entry,
            1,
        )
        .expect("an id");
        let never_sent = route
            .orders(Lane::Protective)
            .order(instrument.id(), &unknown)
            .await;
        assert!(
            matches!(never_sent, Ok(OrderLookup::NotFound { .. })),
            "{traded}: an order that was never sent: {never_sent:?}"
        );
        let mut ids = Ids {
            route: &route,
            next: 0,
        };
        for side in PositionSide::ALL {
            let mut unsettled = None;
            let traded_round =
                round_trip(&route, &instrument, side, &mut ids, &mut unsettled).await;
            let left = left_flat(&route, &instrument, unsettled, &mut ids).await;
            match (traded_round, left) {
                (Ok(told), Ok(())) => eprintln!("the futures demo, {told}"),
                (round, left) => panic!("{traded} {side}: {round:?}; left flat: {left:?}"),
            }
        }
    }
}

on_each_backend!(an_entry_is_sized_from_what_its_line_reads_and_sent_in_the_lines_own_unit);
