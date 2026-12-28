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

use crate::account::{demo_route, turn};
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
fn listing(line: &str) -> Value {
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
async fn listed(route: &FuturesRoute, name: &str) -> FuturesInstrument {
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
const DEMO_ORDERS: &str = "QUANTFORGE_TEST_FUTURES_DEMO_ORDERS";

/// How long the demo test waits for an order to end.
const SETTLES_WITHIN: Duration = Duration::from_secs(20);

/// One run's client order IDs, of the route's own profile.
struct Ids<'r> {
    route: &'r FuturesRoute,
    next: u64,
}

impl Ids<'_> {
    fn next(&mut self, leg: OrderLeg) -> ClientOrderId {
        self.next += 1;
        let operation = OperationId::new(self.next).expect("an operation");
        let owner = self.route.profile().owner_tag().clone();
        ClientOrderId::new(owner, ActivationEpoch(1), operation, leg, 1).expect("an id")
    }
}

/// Looks the order `id` up until Binance knows it and it has ended, and
/// answers it with its trades and how long after `sent` it was first found.
async fn settled(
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
                let found_after = *found_after.get_or_insert(waited);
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
fn smallest(instrument: &FuturesInstrument, price: Price) -> Quantity {
    let spec = instrument.spec();
    let (step, least) = (spec.market_step.value(), spec.market_min_qty.value());
    let needed = match &spec.min_notional {
        Some(notional) => notional.amount() * decimal("1.1") / price.value(),
        None => Decimal::ZERO,
    };
    let steps = (needed.max(least) / step).ceil();
    Quantity::for_category(instrument.category(), steps * step).expect("a quantity")
}

/// One side of the demo test on one contract: an entry, found and read
/// back with its trades, the position it opened, and its close.
async fn round_trip(
    route: &FuturesRoute,
    instrument: &FuturesInstrument,
    side: PositionSide,
    ids: &mut Ids<'_>,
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
    let ack = ack.map_err(|error| failed("the entry", &error))?;
    let (order, fills, found_after) =
        settled(route, instrument.id(), &entry_id, sent, sent_at_ms).await?;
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

/// Closes, reduce-only, whatever the account still holds of `instrument`:
/// what a round trip that failed part-way may have left.
async fn left_flat(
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
    let id = ids.next(OrderLeg::Close);
    let close = CloseOrder::new(instrument.id().clone(), exposure.side, exposure.size, id)
        .map_err(|error| error.to_string())?;
    let closed = route.protection().submit_close(&close).await;
    closed
        .map_err(|error| format!("{} {} is still held: {error}", exposure.size, exposure.side))?;
    Err(format!(
        "{} {} was left held, and a close for it was sent: look at the account",
        exposure.size, exposure.side
    ))
}

// Orders on Binance's futures demo, on a run told to twice: the smallest
// market entry each line's reference contract takes, LONG and then SHORT,
// each found by its client ID, read back with its trades, and closed
// reduce-only; a second close, which finds nothing held and sends nothing;
// and a cancel of an order that has ended. It answers item 15 of
// docs/futures-venues.md for the demo: how long after it was sent an order
// was first found, which the test prints. Each contract has to be flat with
// no order open before it runs, and is left flat: a run that fails
// part-way closes what it holds, and says so.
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
            let traded_round = round_trip(&route, &instrument, side, &mut ids).await;
            let left = left_flat(&route, &instrument, &mut ids).await;
            match (traded_round, left) {
                (Ok(told), Ok(())) => eprintln!("the futures demo, {told}"),
                (round, left) => panic!("{traded} {side}: {round:?}; left flat: {left:?}"),
            }
        }
    }
}

on_each_backend!(an_entry_is_sized_from_what_its_line_reads_and_sent_in_the_lines_own_unit);
