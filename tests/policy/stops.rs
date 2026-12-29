//! A position's stop on Binance's futures demo, on a run told to twice, and
//! what cleans up after it, held to a venue played on this machine.
//!
//! The demo test is the evidence ADR 0002 §7 asks of both lines, COIN-M's
//! above all: a stop created through the algo order API, found by its query
//! and in the open list, read back as covering its position, replaced
//! through a bridge, kept where it is a position's only stop, triggered by
//! the mark price with the order it became and that order's trades, and
//! cancelled once its position is gone.

use std::time::{Duration, Instant};

use quantforge::ExchangeErrorKind;
use quantforge::exchange::{FuturesRoute, Lane};
use quantforge::model::futures::{
    ClientOrderId, CoveredStop, EntryOrder, FuturesInstrument, OrderLeg, PROPAGATION_DELAY_MS,
    PriceProtection, RecordedStop, StopLookup, StopOrder, StopPlacement, StopRef, StopRequest,
    StopScope, StopStatus, TimeWindow, TriggerBasis,
};
use quantforge::model::{Category, PositionSide, Price};
use rust_decimal::Decimal;

use crate::account::{demo_route, route_through, turn};
use crate::orders::{
    DEMO_ORDERS, Ids, SETTLES_WITHIN, Unsettled, left_flat, listed, listing, settled, smallest,
};
use crate::routes::{API_KEY, credentials, demo_credentials, gateway};
use crate::stand_in::StandIn;
use crate::support::T;

/// How long the demo test waits for the mark price to reach a stop placed
/// just beside it.
const TRIGGERS_WITHIN: Duration = Duration::from_secs(180);

/// How often a stop is asked for again while the test waits for it.
const ASKS_AGAIN_AFTER: Duration = Duration::from_millis(250);

/// How long the open list may go on showing a stop whose cancel Binance
/// has acknowledged.
const LISTED_WITHIN: Duration = Duration::from_secs(10);

fn decimal(text: &str) -> Decimal {
    Decimal::from_str_exact(text).expect("a decimal")
}

/// A trigger price on `instrument`'s tick, the share `away` of `mark` to
/// the side a stop of a `side` position is on: below a LONG, above a SHORT.
/// It is rounded away from the mark, so that it is never nearer than asked.
fn trigger(instrument: &FuturesInstrument, side: PositionSide, mark: Price, away: &str) -> Price {
    let tick = instrument.spec().tick.value();
    let share = decimal(away);
    let price = match side {
        PositionSide::Long => ((mark.value() * (Decimal::ONE - share)) / tick).floor() * tick,
        PositionSide::Short => ((mark.value() * (Decimal::ONE + share)) / tick).ceil() * tick,
    };
    Price::new(price).expect("a trigger price")
}

fn request(
    instrument: &FuturesInstrument,
    side: PositionSide,
    trigger: Price,
    scope: StopScope,
    id: ClientOrderId,
) -> StopRequest {
    StopRequest::new(
        instrument.id().clone(),
        side,
        trigger,
        TriggerBasis::Mark,
        PriceProtection::Disabled,
        scope,
        id,
    )
    .expect("a stop request")
}

fn recorded(request: &StopRequest) -> RecordedStop {
    RecordedStop {
        trigger_price: request.trigger_price(),
        basis: request.basis(),
        price_protection: request.price_protection(),
    }
}

/// Asks for the stop sent as `id` until Binance knows it, and answers it
/// with how long after `sent` it was first found, counted to the answer
/// that found it.
async fn found(
    route: &FuturesRoute,
    instrument: &FuturesInstrument,
    id: &ClientOrderId,
    sent: Instant,
) -> Result<(StopOrder, Duration), String> {
    let protection = route.protection();
    loop {
        match protection.stop_sent_as(instrument.id(), id).await {
            Ok(StopLookup::Found(stop)) => return Ok((*stop, sent.elapsed())),
            Ok(StopLookup::NotFound { .. }) => {}
            Err(error) => return Err(format!("looking the stop {id} up: {error}")),
        }
        if sent.elapsed().as_millis() > PROPAGATION_DELAY_MS.unsigned_abs().into() {
            return Err(format!(
                "the stop {id} was not found within the propagation delay of \
                 {PROPAGATION_DELAY_MS} ms after it was acknowledged"
            ));
        }
        tokio::time::sleep(ASKS_AGAIN_AFTER).await;
    }
}

/// Asks for the stop sent as `id` until it no longer waits, and answers it
/// as it ended. A cancel's answer is an acknowledgement, and Binance may go
/// on showing the stop as waiting for a moment after it.
async fn ended(
    route: &FuturesRoute,
    instrument: &FuturesInstrument,
    id: &ClientOrderId,
    since: Instant,
) -> Result<StopOrder, String> {
    loop {
        let (stop, _) = found(route, instrument, id, since).await?;
        if stop.status != StopStatus::Active {
            return Ok(stop);
        }
        if since.elapsed().as_millis() > PROPAGATION_DELAY_MS.unsigned_abs().into() {
            return Err(format!(
                "the stop {id} still waits {PROPAGATION_DELAY_MS} ms after its cancel was sent"
            ));
        }
        tokio::time::sleep(ASKS_AGAIN_AFTER).await;
    }
}

/// Whether a stop is one this run placed: under a client ID of the route's
/// own profile.
fn ours(route: &FuturesRoute, stop: &StopRef) -> bool {
    let StopRef::Algo { client_id, .. } = stop else {
        return false;
    };
    let id = client_id.as_deref().and_then(ClientOrderId::parse_ours);
    id.is_some_and(|id| id.owner() == route.profile().owner_tag())
}

/// A stop the run named before its request, and whether Binance may hold
/// it though nothing says so. Until `known_by`, a lookup that does not find
/// it proves nothing, and after it nothing certain: the stop is unresolved.
/// `None` says that no request for it can have left a stop: Binance refused
/// it, or it was never sent.
struct Named {
    id: ClientOrderId,
    known_by: Option<Instant>,
}

impl Named {
    /// A stop whose request is about to go.
    fn sent(id: &ClientOrderId) -> Self {
        let delay = Duration::from_millis(PROPAGATION_DELAY_MS.unsigned_abs());
        Self {
            id: id.clone(),
            known_by: Some(Instant::now() + delay),
        }
    }
}

/// Marks the stop `id` as one that nothing was placed for.
fn never_stood(placed: &mut [Named], id: &ClientOrderId) {
    for named in placed.iter_mut().filter(|named| named.id == *id) {
        named.known_by = None;
    }
}

/// One side of the demo test on one contract. Every stop it sends is named
/// in `placed` before its request, whatever the run comes to, and
/// `unsettled` holds the entry while it may still fill.
async fn lifecycle(
    route: &FuturesRoute,
    instrument: &FuturesInstrument,
    side: PositionSide,
    ids: &mut Ids<'_>,
    unsettled: &mut Option<Unsettled>,
    placed: &mut Vec<Named>,
) -> Result<String, String> {
    let name = instrument.id().symbol.clone();
    let failed =
        |what: &str, error: &dyn std::fmt::Display| format!("{name} {side}: {what}: {error}");
    let prices = route.instruments(Lane::Ordinary);
    let account = route.account(Lane::Protective);
    let protection = route.protection();
    let mark = prices.prices(instrument.id()).await;
    let mark = mark.map_err(|error| failed("its prices", &error))?.mark;

    // The entry: the smallest the contract takes, read back as filled.
    let entry_id = ids.next(OrderLeg::Entry);
    let entry = EntryOrder::new(
        instrument,
        side,
        smallest(instrument, mark),
        entry_id.clone(),
        None,
    )
    .map_err(|error| failed("the entry order", &error))?;
    let (sent, sent_at_ms) = (Instant::now(), quantforge::now_utc_ms());
    let ack = route.entry().submit_entry(&entry).await;
    if !matches!(&ack, Err(error) if error.rejection(&entry_id).is_some()) {
        *unsettled = Some(Unsettled {
            id: entry_id.clone(),
            known_by: sent + Duration::from_millis(PROPAGATION_DELAY_MS.unsigned_abs()),
        });
    }
    ack.map_err(|error| failed("the entry", &error))?;
    let (order, ..) = settled(route, instrument.id(), &entry_id, sent, sent_at_ms).await?;
    *unsettled = None;

    // Its stop, 3 % away: created, found, listed, and read back as covering.
    let stop_id = ids.next(OrderLeg::Stop);
    let far = trigger(instrument, side, mark, "0.03");
    let stop = request(
        instrument,
        side,
        far,
        StopScope::WholePosition,
        stop_id.clone(),
    );
    placed.push(Named::sent(&stop_id));
    let sent = Instant::now();
    let held_as = match protection.place_stop(&stop).await {
        Ok(StopPlacement::Placed(held_as)) => held_as,
        Ok(StopPlacement::PriceCrossed) => {
            never_stood(placed, &stop_id);
            return Err(failed("the stop", &"binance says the price has crossed it"));
        }
        Err(error) => {
            // A refusal placed nothing. Any other failure may have.
            if error.rejection(&stop_id).is_some() {
                never_stood(placed, &stop_id);
            }
            return Err(failed("the stop", &error));
        }
    };
    let (read_back, found_after) = found(route, instrument, &stop_id, sent).await?;
    if read_back.stop != held_as {
        return Err(failed("the stop found", &"another than was acknowledged"));
    }
    let position = account.position(instrument.id()).await;
    let position = position.map_err(|error| failed("the position", &error))?;
    CoveredStop::ours(&read_back, &position, &recorded(&stop))
        .map_err(|gap| failed("the stop read back", &gap))?;
    let listed = protection.stops(instrument.id()).await;
    let listed = listed.map_err(|error| failed("the open stops", &error))?;
    if !listed.iter().any(|open| open.stop == held_as) {
        return Err(failed("the open stops", &"the stop is not among them"));
    }
    match protection.stop(instrument.id(), &held_as).await {
        Ok(StopLookup::Found(by_reference)) if *by_reference == read_back => {}
        other => {
            return Err(format!(
                "{name} {side}: the stop by its reference: {other:?}"
            ));
        }
    }
    eprintln!(
        "the futures demo, {name} {side}: {} entered; its stop at {far} was found {} ms after it \
         was sent, by its client id, in the open list and by its reference, and read back as \
         covering",
        order.filled,
        found_after.as_millis()
    );

    // A position's only stop is not cancelled while the position is held.
    match protection.cancel_stop(instrument.id(), &held_as).await {
        Err(error) if error.kind() == ExchangeErrorKind::Rejected => {}
        other => {
            return Err(format!(
                "{name} {side}: a cancel of the only stop: {other:?}"
            ));
        }
    }
    eprintln!("the futures demo, {name} {side}: a cancel of that only stop was refused, unsent");

    // Replaced through a bridge, by one just beside the mark price.
    let mark = prices.prices(instrument.id()).await;
    let mark = mark.map_err(|error| failed("its prices", &error))?.mark;
    let near = trigger(instrument, side, mark, "0.0003");
    let (new_id, bridge_id) = (ids.next(OrderLeg::Stop), ids.next(OrderLeg::Bridge));
    let held = position.exposure.map(|held| held.size);
    let held = held.ok_or_else(|| failed("the position", &"nothing is held"))?;
    let replacement = request(
        instrument,
        side,
        near,
        StopScope::WholePosition,
        new_id.clone(),
    );
    let bridge = request(
        instrument,
        side,
        near,
        StopScope::Quantity(held),
        bridge_id.clone(),
    );
    placed.extend([Named::sent(&new_id), Named::sent(&bridge_id)]);
    let (replaced_at, replaced_at_ms) = (Instant::now(), quantforge::now_utc_ms());
    let replaced = protection
        .replace_stop(&held_as, &replacement, &bridge)
        .await;
    let replaced = match replaced {
        Ok(replaced) => replaced,
        Err(left) => {
            // Where the failure is a refusal, every stop of the replacement
            // that may be open is listed: nothing stands of one that is not.
            if left.source.rejection(&new_id).is_some() {
                for id in [&new_id, &bridge_id] {
                    let named = Some(id.to_string());
                    let listed = |stop: &StopRef| matches!(stop, StopRef::Algo { client_id, .. } if *client_id == named);
                    if !left.remaining.iter().any(listed) {
                        never_stood(placed, id);
                    }
                }
            }
            let remaining = left.remaining.len();
            let said = format!("{} ({remaining} stops left)", left.source);
            return Err(failed("the replacement", &said));
        }
    };
    for (id, what) in [(&stop_id, "the old stop"), (&bridge_id, "the bridge")] {
        let ended = ended(route, instrument, id, replaced_at).await?;
        if !matches!(ended.status, StopStatus::Canceled(_)) {
            return Err(format!("{name} {side}: {what} ended as {:?}", ended.status));
        }
    }
    eprintln!(
        "the futures demo, {name} {side}: replaced through a bridge by a stop at {near}; the old \
         stop and the bridge ended as cancelled"
    );

    // The mark price reaches it: the order it became, and that order's trades.
    let triggered = loop {
        let (stop, _) = found(route, instrument, &new_id, replaced_at).await?;
        if stop.status != StopStatus::Active {
            break stop;
        }
        if replaced_at.elapsed() > TRIGGERS_WITHIN {
            return Err(format!(
                "{name} {side}: the mark price did not reach {near} within {TRIGGERS_WITHIN:?}: \
                 the stop {replaced:?} still waits, and the run is to be made again"
            ));
        }
        tokio::time::sleep(ASKS_AGAIN_AFTER).await;
    };
    let became = triggered.triggered_order.clone();
    let orders = route.orders(Lane::Protective);
    let began = Instant::now();
    let trades = loop {
        let flat = account.position(instrument.id()).await;
        let flat = flat
            .map_err(|error| failed("the position", &error))?
            .is_flat();
        let window = TimeWindow::new(replaced_at_ms - 60_000, quantforge::now_utc_ms() + 60_000);
        let window = window.map_err(|error| failed("the window", &error))?;
        let fills = orders.fills(instrument.id(), window).await;
        let fills = fills.map_err(|error| failed("the trades", &error))?;
        let own = fills
            .iter()
            .filter(|fill| Some(&fill.venue_order_id) == became.as_ref())
            .count();
        if flat && own > 0 {
            let forced = orders.forced_orders(instrument.id(), window).await;
            let forced = forced.map_err(|error| failed("the forced orders", &error))?;
            if !forced.is_empty() {
                return Err(failed(
                    "the forced orders",
                    &"binance lists one, and placed none",
                ));
            }
            break own;
        }
        if began.elapsed() > SETTLES_WITHIN {
            return Err(format!(
                "{name} {side}: the stop ended as {:?}, became {became:?}, and the position is \
                 flat: {flat}, with {own} trades of that order",
                triggered.status
            ));
        }
        tokio::time::sleep(ASKS_AGAIN_AFTER).await;
    };
    let (ended, _) = found(route, instrument, &new_id, replaced_at).await?;
    Ok(format!(
        "{name} {side}: the mark price reached the stop at {near}, which ended as {:?} and became \
         the order {became:?}, with {trades} trades, and binance lists no forced order",
        ended.status
    ))
}

/// Leaves the account without a stop of this run, once it is flat: each
/// stop the run named is read back, and one that still waits is cancelled,
/// which the adapter does only where nothing is held. A stop that may stand
/// and is not found is asked for again until the propagation delay has
/// passed for it, and is unresolved then: "not found" does not prove that
/// it was never placed. It is `Ok` only where no stop of the route's own
/// profile is left open or unresolved; otherwise the error says which, and
/// how each stands.
async fn left_without_a_stop(
    route: &FuturesRoute,
    instrument: &FuturesInstrument,
    placed: &[Named],
) -> Result<(), String> {
    let protection = route.protection();
    let mut left = Vec::new();
    for Named { id, known_by } in placed {
        let waiting = loop {
            match protection.stop_sent_as(instrument.id(), id).await {
                Ok(StopLookup::Found(stop)) if stop.status == StopStatus::Active => {
                    break Some(stop.stop.clone());
                }
                Ok(StopLookup::Found(_)) => break None,
                Ok(StopLookup::NotFound { .. }) => match known_by {
                    // Nothing was placed for it.
                    None => break None,
                    Some(known_by) if Instant::now() < *known_by => {}
                    Some(_) => {
                        left.push(format!(
                            "the stop {id} may stand: binance did not know it once the \
                             propagation delay had passed, which does not prove that it was \
                             never placed: look at the account"
                        ));
                        break None;
                    }
                },
                Err(error) => {
                    left.push(format!("the stop {id} could not be read: {error}"));
                    break None;
                }
            }
            tokio::time::sleep(ASKS_AGAIN_AFTER).await;
        };
        let Some(waiting) = waiting else {
            continue;
        };
        if let Err(error) = protection.cancel_stop(instrument.id(), &waiting).await {
            left.push(format!(
                "the stop {id} still waits, and its cancel failed: {error}"
            ));
        }
    }
    // Where every cancel was acknowledged, the open list may still show a
    // stop for a moment: it is read again before a stop is said to be left.
    let (acknowledged, began) = (left.is_empty(), Instant::now());
    loop {
        let open = match protection.stops(instrument.id()).await {
            Ok(open) => open,
            Err(error) => {
                left.push(format!("the open stops could not be read: {error}"));
                break;
            }
        };
        let own: Vec<&StopOrder> = open.iter().filter(|stop| ours(route, &stop.stop)).collect();
        if !own.is_empty() && acknowledged && began.elapsed() < LISTED_WITHIN {
            tokio::time::sleep(ASKS_AGAIN_AFTER).await;
            continue;
        }
        let said =
            |stop: &&StopOrder| format!("{:?} is still open: look at the account", stop.stop);
        left.extend(own.iter().map(said));
        break;
    }
    if left.is_empty() {
        Ok(())
    } else {
        Err(left.join("; "))
    }
}

/// Whether the account stands as the run found it: nothing held of
/// `instrument`, no order of it open, and no stop of the run's own profile
/// waiting. `Err` says what is otherwise.
async fn as_found(route: &FuturesRoute, instrument: &FuturesInstrument) -> Result<(), String> {
    let mut left = Vec::new();
    match route
        .account(Lane::Protective)
        .position(instrument.id())
        .await
    {
        Ok(position) if position.is_flat() => {}
        Ok(position) => left.push(format!("{:?} is still held", position.exposure)),
        Err(error) => left.push(format!("the position could not be read: {error}")),
    }
    match route
        .orders(Lane::Protective)
        .open_orders(instrument.id())
        .await
    {
        Ok(open) if open.is_empty() => {}
        Ok(open) => left.push(format!("{} orders are still open", open.len())),
        Err(error) => left.push(format!("the open orders could not be read: {error}")),
    }
    match route.protection().stops(instrument.id()).await {
        Ok(open) => {
            let own = open.iter().filter(|stop| ours(route, &stop.stop)).count();
            if own > 0 {
                left.push(format!("{own} stops of this run still wait"));
            }
        }
        Err(error) => left.push(format!("the open stops could not be read: {error}")),
    }
    if left.is_empty() {
        Ok(())
    } else {
        Err(left.join("; "))
    }
}

/// Whether a side that ended early leaves the next one free to run. Its
/// entry was seen to end, no stop of it is left open or unresolved, and the
/// account reads as the run found it. What the cleanup had to close is not
/// asked: closing it is the recovery, and its report a diagnostic.
fn goes_on(entry_ended: bool, bare: &Result<(), String>, found: &Result<(), String>) -> bool {
    entry_ended && bare.is_ok() && found.is_ok()
}

// A stop on Binance's futures demo, on a run told to twice. On each line's
// reference contract, LONG and then SHORT: the smallest market entry, its
// stop created through the algo order API, found by its query, listed among
// the open stops and read back as covering the position; a cancel of that
// only stop, which is refused; a replacement through a bridge by a stop just
// beside the mark price; and that stop's trigger, with the order it became
// and that order's trades. It answers item 1 of docs/futures-venues.md for
// both lines, COIN-M's above all, and prints what item 32 lacks: how long
// after it was sent a stop was first found. Each contract has to be flat
// with no order and no stop open before it runs, and is left so: a run that
// fails part-way ends its entry, closes what it holds, and cancels the stops
// it placed, and says how the account stands. Each step is said as it is
// reached, and a side that ended early, as where the mark price never came
// to its stop, fails the run only once the other sides have had their turn:
// what they saw is said all the same. An account that was not left flat and
// without a stop of the run's own ends the run at once.
#[tokio::test]
async fn on_the_futures_demo_a_stop_is_created_read_back_replaced_and_triggered() {
    let _turn = turn().await;
    let Some(credentials) = demo_credentials() else {
        return;
    };
    if !std::env::var(DEMO_ORDERS).is_ok_and(|told| told == "1") {
        eprintln!("skipping: {DEMO_ORDERS} is unset");
        return;
    }
    let mut ended_early = Vec::new();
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
        let stops = route.protection().stops(instrument.id()).await;
        assert!(
            open.expect("the open orders").is_empty() && stops.expect("the open stops").is_empty(),
            "{traded} has to have no order and no stop open before this test trades it"
        );
        let mut ids = Ids {
            route: &route,
            next: 0,
        };
        for side in PositionSide::ALL {
            let (mut unsettled, mut placed) = (None, Vec::new());
            let lived = lifecycle(
                &route,
                &instrument,
                side,
                &mut ids,
                &mut unsettled,
                &mut placed,
            )
            .await;
            // An entry nobody saw end may still fill, whatever is read now.
            let entry_ended = unsettled.is_none();
            // The position first: a stop is cancelled only once it is gone.
            let flat = left_flat(&route, &instrument, unsettled, &mut ids).await;
            let bare = left_without_a_stop(&route, &instrument, &placed).await;
            match (lived, flat, bare) {
                (Ok(told), Ok(()), Ok(())) => eprintln!("the futures demo, {told}"),
                (Err(ended), flat, bare) => {
                    // What the cleanup closed is said, and is no reason to
                    // stop: the account as it reads now is.
                    let found = as_found(&route, &instrument).await;
                    let said = format!(
                        "{ended}; what the cleanup closed: {flat:?}; its stops: {bare:?}; the \
                         account: {found:?}"
                    );
                    assert!(
                        goes_on(entry_ended, &bare, &found),
                        "{traded} {side}: the account was not left as it was found: {said}"
                    );
                    eprintln!("the futures demo, ended early: {said}");
                    ended_early.push(said);
                }
                (lived, flat, bare) => {
                    panic!("{traded} {side}: {lived:?}; left flat: {flat:?}; its stops: {bare:?}")
                }
            }
        }
    }
    assert!(
        ended_early.is_empty(),
        "the account is flat and without a stop of this run, and {} of its sides ended early: \
         {ended_early:#?}",
        ended_early.len()
    );
}

/// What the venue played below holds of SOLUSDT's conditional orders: each
/// by its client ID, with whether it still waits, whether it takes a
/// cancel, and a stop it comes to know, as one that waits, only once it has
/// been asked for that many times more.
struct Played {
    waiting: Vec<(String, bool)>,
    cancels: bool,
    late: Option<(String, u32)>,
}

/// Binance's USDⓈ-M played on this machine for an account, `SgsR`, that
/// holds nothing of SOLUSDT and whatever conditional orders `book` says.
async fn played(book: std::sync::Arc<std::sync::Mutex<Played>>) -> StandIn {
    use serde_json::json;
    let linear = listing("linear");
    StandIn::answering(move |taken| {
        let mut book = book.lock().expect("the book");
        let named = taken
            .query
            .split('&')
            .find_map(|pair| pair.strip_prefix("clientAlgoId="))
            .unwrap_or_default()
            .to_string();
        let row = |id: &str, waits: bool| {
            json!({
                "algoId": 2_146_760 + id.len(), "clientAlgoId": id, "algoType": "CONDITIONAL",
                "orderType": "STOP_MARKET", "symbol": "SOLUSDT", "side": "SELL",
                "positionSide": "BOTH", "quantity": "4.38",
                "algoStatus": if waits { "NEW" } else { "CANCELED" }, "actualOrderId": "",
                "triggerPrice": "200.00", "workingType": "MARK_PRICE", "closePosition": false,
                "priceProtect": false, "reduceOnly": true, "updateTime": T,
            })
        };
        let refused =
            |code: i64, said: &str| (400, Vec::new(), json!({ "code": code, "msg": said }));
        // A stop Binance took and does not show yet: it shows once it has
        // been asked for often enough.
        if taken.path == "/fapi/v1/algoOrder" && taken.method == "GET" {
            let shows = match &mut book.late {
                Some((id, asks)) if *id == named => {
                    *asks = asks.saturating_sub(1);
                    *asks == 0
                }
                _ => false,
            };
            if shows {
                book.late = None;
                book.waiting.push((named.clone(), true));
            }
        }
        let body = match (taken.method.as_str(), taken.path.as_str()) {
            ("GET", "/fapi/v1/time") => json!({ "serverTime": T }),
            ("GET", "/fapi/v1/openOrders") => json!([]),
            ("GET", "/fapi/v1/exchangeInfo") => linear.clone(),
            ("GET", "/fapi/v3/balance") => json!([{
                "accountAlias": "SgsR", "asset": "USDT", "balance": "15000.00000000",
                "availableBalance": "15000.00000000",
            }]),
            ("GET", "/fapi/v1/symbolConfig") => json!([{
                "symbol": "SOLUSDT", "marginType": "CROSSED", "isAutoAddMargin": false,
                "leverage": 5, "maxNotionalValue": "1000000",
            }]),
            ("GET", "/fapi/v3/positionRisk") => json!([]),
            ("GET", "/fapi/v1/openAlgoOrders") => {
                let open = book.waiting.iter().filter(|(_, waits)| *waits);
                serde_json::Value::Array(open.map(|(id, _)| row(id, true)).collect())
            }
            ("GET", "/fapi/v1/algoOrder") => match book.waiting.iter().find(|(id, _)| *id == named) {
                Some((id, waits)) => row(id, *waits),
                None => return refused(-2013, "Order does not exist."),
            },
            ("DELETE", "/fapi/v1/algoOrder") if book.cancels => {
                let held = book.waiting.iter_mut().find(|(id, waits)| *id == named && *waits);
                let Some(held) = held else {
                    return refused(-2011, "Unknown order sent.");
                };
                held.1 = false;
                json!({ "algoId": 2_146_760 + named.len(), "clientAlgoId": named, "code": "200", "msg": "success" })
            }
            ("DELETE", "/fapi/v1/algoOrder") => return refused(-2011, "CANCEL_REJECTED"),
            _ => return (404, Vec::new(), json!({ "code": -5000, "msg": "no such path" })),
        };
        (200, Vec::new(), body)
    })
    .await
}

// The demo's own failures cannot be asked for, so its cleanup is run here,
// on a venue played on this machine. Once the position is gone, a stop of
// the run that still waits is cancelled, by the client ID the run wrote; an
// operator's stop beside it is neither cancelled nor counted; and a stop
// that stays open is said to, never passed over.
#[tokio::test]
async fn the_demo_tests_cleanup_cancels_its_own_waiting_stops_and_says_what_is_left() {
    let book = std::sync::Arc::new(std::sync::Mutex::new(Played {
        waiting: Vec::new(),
        cancels: true,
        late: None,
    }));
    let venue = played(book.clone()).await;
    let route = route_through(&gateway(&venue), &credentials(API_KEY), Category::Linear).await;
    let instrument = listed(&route, "SOLUSDT").await;
    let mut ids = Ids {
        route: &route,
        next: 0,
    };
    let (old, bridge, never) = (
        ids.next(OrderLeg::Stop),
        ids.next(OrderLeg::Bridge),
        ids.next(OrderLeg::Stop),
    );
    // The last was refused, or never sent: nothing stands of it.
    let mut placed = vec![Named::sent(&old), Named::sent(&bridge), Named::sent(&never)];
    never_stood(&mut placed, &never);
    book.lock().expect("the book").waiting = vec![
        (old.to_string(), false),
        (bridge.to_string(), true),
        ("web_Zr8pQ1x7".to_string(), true),
    ];
    let wrote = |venue: &StandIn, from: usize| -> Vec<String> {
        let taken = &venue.taken()[from..];
        let wrote = taken.iter().filter(|taken| taken.method != "GET");
        wrote
            .map(|taken| format!("{} {}", taken.method, taken.query))
            .collect()
    };

    // The bridge still waits, and nothing is held: it is cancelled, and the
    // operator's stop stays where it is. The stop nothing was placed for is
    // asked for once, and not again while a delay passes.
    let asked = venue.taken().len();
    let left = left_without_a_stop(&route, &instrument, &placed).await;
    assert_eq!(left, Ok(()));
    let of_never = format!("clientAlgoId={never}");
    let lookups = venue.taken()[asked..]
        .iter()
        .filter(|taken| taken.method == "GET" && taken.query.starts_with(&of_never))
        .count();
    assert_eq!(
        lookups, 1,
        "a stop nothing was placed for is asked for once"
    );
    let sent = wrote(&venue, asked);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        sent[0].starts_with(&format!("DELETE clientAlgoId={bridge}")),
        "{sent:?}"
    );
    let still: Vec<(String, bool)> = book.lock().expect("the book").waiting.clone();
    assert_eq!(
        still[1..],
        [
            (bridge.to_string(), false),
            ("web_Zr8pQ1x7".to_string(), true)
        ]
    );
    // The account reads as the run found it, an operator's stop and all.
    assert_eq!(as_found(&route, &instrument).await, Ok(()));

    // A stop Binance does not cancel is still open, and the cleanup says so.
    {
        let mut book = book.lock().expect("the book");
        book.waiting[1].1 = true;
        book.cancels = false;
    }
    let left = left_without_a_stop(&route, &instrument, &placed).await;
    let left = left.expect_err("a stop that is still open");
    assert!(
        left.contains(&format!(
            "the stop {bridge} still waits, and its cancel failed"
        )) && left.contains("is still open: look at the account")
            && !left.contains("web_Zr8pQ1x7"),
        "{left}"
    );
    let found = as_found(&route, &instrument).await;
    let found = found.expect_err("a stop of the run that still waits");
    assert_eq!(found, "1 stops of this run still wait");
}

// A stop whose request may have left one is not gone because Binance does
// not find it: its answer was lost, or Binance does not show it yet. The
// cleanup asks again until the propagation delay has passed for it. One
// that shows by then is cancelled; one that does not is unresolved, and
// said to be, where an empty open list would have passed for a clean
// account.
#[tokio::test]
async fn the_demo_tests_cleanup_takes_no_stop_that_may_stand_for_gone_because_it_is_not_found() {
    let book = std::sync::Arc::new(std::sync::Mutex::new(Played {
        waiting: Vec::new(),
        cancels: true,
        late: None,
    }));
    let venue = played(book.clone()).await;
    let route = route_through(&gateway(&venue), &credentials(API_KEY), Category::Linear).await;
    let instrument = listed(&route, "SOLUSDT").await;
    let mut ids = Ids {
        route: &route,
        next: 0,
    };
    let within = |millis: u64| Some(Instant::now() + Duration::from_millis(millis));
    let cancels = |venue: &StandIn, from: usize| -> usize {
        let taken = &venue.taken()[from..];
        taken
            .iter()
            .filter(|taken| taken.method == "DELETE")
            .count()
    };

    // Binance comes to show the stop on the third lookup: it is found
    // waiting, and cancelled.
    let late = ids.next(OrderLeg::Stop);
    book.lock().expect("the book").late = Some((late.to_string(), 3));
    let placed = [Named {
        id: late.clone(),
        known_by: within(30_000),
    }];
    let asked = venue.taken().len();
    let left = left_without_a_stop(&route, &instrument, &placed).await;
    assert_eq!(left, Ok(()));
    assert_eq!(cancels(&venue, asked), 1);
    let held = book.lock().expect("the book").waiting.clone();
    assert_eq!(held, [(late.to_string(), false)]);

    // Binance never comes to show the stop: once the delay has passed for
    // it, it is unresolved, though no stop is open and none was cancelled.
    let lost = ids.next(OrderLeg::Bridge);
    let known_by = Instant::now() + Duration::from_millis(600);
    let placed = [Named {
        id: lost.clone(),
        known_by: Some(known_by),
    }];
    let asked = venue.taken().len();
    let left = left_without_a_stop(&route, &instrument, &placed).await;
    let left = left.expect_err("a stop that may stand");
    // It was given up on only once the moment it was to be known by had
    // passed: the very moment the cleanup was handed, read from no other
    // clock.
    assert!(
        Instant::now() >= known_by,
        "the stop was said to be unresolved before its delay had passed"
    );
    assert!(
        left.contains(&format!("the stop {lost} may stand"))
            && left.contains("does not prove that it was never placed"),
        "{left}"
    );
    assert_eq!(cancels(&venue, asked), 0);
    let lookups = venue.taken()[asked..]
        .iter()
        .filter(|taken| taken.path == "/fapi/v1/algoOrder")
        .count();
    assert!(lookups >= 2, "{lookups} lookups of a stop that may stand");

    // The same stop, where nothing was placed for it: not found is final.
    let mut placed = [Named::sent(&lost)];
    never_stood(&mut placed, &lost);
    assert_eq!(
        left_without_a_stop(&route, &instrument, &placed).await,
        Ok(())
    );
}

// A side that ended early, as where the mark price never reached its stop,
// leaves the next one free to run once its entry was seen to end, no stop
// of it is open or unresolved, and the account reads as it was found. That
// the cleanup had a position to close is the recovery itself, and stops
// nothing.
#[test]
fn a_side_that_ended_early_lets_the_next_run_only_once_the_account_is_as_it_was_found() {
    let (clean, left): (Result<(), String>, Result<(), String>) =
        (Ok(()), Err("0.002 Long was left held".to_string()));
    assert!(goes_on(true, &clean, &clean));
    // An entry that may still fill, a stop left open or unresolved, and an
    // account that does not read as it was found each stop the run.
    assert!(!goes_on(false, &clean, &clean));
    assert!(!goes_on(true, &left, &clean));
    assert!(!goes_on(true, &clean, &left));
}
